use std::sync::Arc;

use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};

const MIN_HZ: f64 = 30.0;
const MAX_HZ: f64 = 5_000.0;
const BINS_PER_OCTAVE: usize = 36;

pub const SPECTRUM_BINS: usize = 267;

struct FftBank {
    forward: Arc<dyn RealToComplex<f32>>,
    size: usize,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    window: Vec<f32>,
    window_sum: f32,
    range: (f64, f64),
    magnitudes: Vec<f32>,
}

impl FftBank {
    fn new(size: usize, range: (f64, f64), planner: &mut RealFftPlanner<f32>) -> Self {
        let forward = planner.plan_fft_forward(size);
        let mut window = Vec::with_capacity(size);
        for index in 0..size {
            let phase = std::f64::consts::TAU * index as f64 / (size - 1) as f64;
            window.push((0.5 - 0.5 * phase.cos()) as f32);
        }
        let window_sum = window.iter().sum();
        let input = forward.make_input_vec();
        let output = forward.make_output_vec();
        let scratch = vec![Complex::default(); forward.get_scratch_len()];
        Self {
            forward,
            size,
            input,
            output,
            scratch,
            window,
            window_sum,
            range,
            magnitudes: vec![0.0; size / 2 + 1],
        }
    }

    fn analyze(&mut self, audio: &[f32], center: usize, sample_rate: u32) -> Result<(), ()> {
        let start = center as isize - self.size as isize / 2;
        for index in 0..self.size {
            let source_index = start + index as isize;
            let sample = if source_index < 0 || source_index as usize >= audio.len() {
                0.0
            } else {
                audio[source_index as usize]
            };
            self.input[index] = sample * self.window[index];
        }
        self.forward
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .map_err(|_| ())?;
        let scale = 2.0 / self.window_sum.max(f32::MIN_POSITIVE);
        for (index, value) in self.output.iter().enumerate() {
            let frequency = index as f64 * f64::from(sample_rate) / self.size as f64;
            self.magnitudes[index] = if frequency < self.range.0 || frequency > self.range.1 {
                0.0
            } else {
                value.norm() * scale
            };
        }
        Ok(())
    }

    fn magnitude_at(&self, frequency: f64, sample_rate: u32) -> f32 {
        let position = frequency * self.size as f64 / f64::from(sample_rate);
        let lower = position.floor() as usize;
        if lower + 1 >= self.magnitudes.len() {
            return self.magnitudes.get(lower).copied().unwrap_or(0.0);
        }
        let fraction = (position - lower as f64) as f32;
        self.magnitudes[lower] * (1.0 - fraction) + self.magnitudes[lower + 1] * fraction
    }
}

pub struct MultiResolutionSpectrum {
    banks: Vec<FftBank>,
    sample_rate: u32,
    hop_samples: usize,
    bin_frequencies: Vec<f64>,
    blend_weights: Vec<[f32; 4]>,
}

impl MultiResolutionSpectrum {
    pub fn new(sample_rate: u32, hop_ms: f64) -> Self {
        let scale = f64::from(sample_rate) / 22_050.0;
        let nominal = [16_384.0, 8_192.0, 4_096.0, 2_048.0];
        let ranges = [
            (30.0, 201.6),
            (158.4, 560.0),
            (440.0, 1_680.0),
            (1_320.0, 5_000.0),
        ];
        let mut planner = RealFftPlanner::<f32>::new();
        let banks = nominal
            .iter()
            .zip(ranges)
            .map(|(size, range)| {
                let requested = (size * scale).round().max(512.0) as usize;
                let fft_size = requested.next_power_of_two();
                FftBank::new(fft_size, range, &mut planner)
            })
            .collect();
        let bin_frequencies = (0..SPECTRUM_BINS)
            .map(|index| MIN_HZ * 2.0_f64.powf(index as f64 / BINS_PER_OCTAVE as f64))
            .collect::<Vec<_>>();
        let blend_weights = bin_frequencies
            .iter()
            .map(|frequency| bank_weights(*frequency))
            .collect();
        let hop_samples = ((f64::from(sample_rate) * hop_ms / 1_000.0).round() as usize).max(1);
        Self {
            banks,
            sample_rate,
            hop_samples,
            bin_frequencies,
            blend_weights,
        }
    }

    pub fn frame_count(&self, audio_len: usize) -> usize {
        audio_len.div_ceil(self.hop_samples).max(1)
    }

    pub fn analyze_frame_into(
        &mut self,
        audio: &[f32],
        frame_index: usize,
        spectrum: &mut [f32],
    ) -> Result<(), ()> {
        let center = frame_index.saturating_mul(self.hop_samples);
        for bank in &mut self.banks {
            bank.analyze(audio, center, self.sample_rate)?;
        }
        for (index, output) in spectrum.iter_mut().enumerate() {
            let frequency = self.bin_frequencies[index];
            if frequency > MAX_HZ || frequency >= f64::from(self.sample_rate) * 0.5 {
                *output = 0.0;
                continue;
            }
            *output = self
                .banks
                .iter()
                .zip(self.blend_weights[index])
                .map(|(bank, weight)| weight * bank.magnitude_at(frequency, self.sample_rate))
                .sum();
        }
        Ok(())
    }

    pub fn sample_position(&self, frame_index: usize) -> usize {
        frame_index.saturating_mul(self.hop_samples)
    }
}

fn bank_weights(frequency: f64) -> [f32; 4] {
    let boundaries = [180.0, 500.0, 1_500.0];
    let mut result = [0.0f32; 4];
    for (index, boundary) in boundaries.iter().enumerate() {
        let low = boundary * 0.88;
        let high = boundary * 1.12;
        if (low..=high).contains(&frequency) {
            let position = ((frequency / low).ln() / (high / low).ln()).clamp(0.0, 1.0);
            let blend = (position * position * (3.0 - 2.0 * position)) as f32;
            result[index] = 1.0 - blend;
            result[index + 1] = blend;
            return result;
        }
    }
    result[if frequency < boundaries[0] {
        0
    } else if frequency < boundaries[1] {
        1
    } else if frequency < boundaries[2] {
        2
    } else {
        3
    }] = 1.0;
    result
}

pub fn interpolate_log_peak(spectrum: &[f32], index: usize) -> (f64, f32) {
    let center = f64::from(spectrum[index].max(f32::MIN_POSITIVE)).ln();
    let left = f64::from(spectrum[index - 1].max(f32::MIN_POSITIVE)).ln();
    let right = f64::from(spectrum[index + 1].max(f32::MIN_POSITIVE)).ln();
    let denominator = left - 2.0 * center + right;
    let shift = if denominator.abs() > 1.0e-12 {
        (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let magnitude = (center - 0.25 * (left - right) * shift).exp() as f32;
    (index as f64 + shift, magnitude)
}

pub fn bin_frequency(index: f64) -> f64 {
    MIN_HZ * 2.0_f64.powf(index / BINS_PER_OCTAVE as f64)
}

pub fn pitch_bin(frequency: f64, tuning_cents: f64) -> f64 {
    69.0 + 12.0 * (frequency / 440.0).log2() - tuning_cents / 100.0
}

pub fn bin_index(frequency: f64) -> f64 {
    (frequency / MIN_HZ).log2() * BINS_PER_OCTAVE as f64
}
