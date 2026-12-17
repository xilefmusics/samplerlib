use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum MusicalKey {
    C = 0,
    CSharp = 1,
    D = 2,
    DSharp = 3,
    E = 4,
    F = 5,
    FSharp = 6,
    G = 7,
    GSharp = 8,
    A = 9,
    ASharp = 10,
    B = 11,
}

impl MusicalKey {
    const ALL: [Self; 12] = [
        Self::C,
        Self::CSharp,
        Self::D,
        Self::DSharp,
        Self::E,
        Self::F,
        Self::FSharp,
        Self::G,
        Self::GSharp,
        Self::A,
        Self::ASharp,
        Self::B,
    ];

    pub fn from_pitch_class(pitch_class: usize) -> Self {
        Self::ALL[pitch_class % 12]
    }

    pub fn pitch_class(self) -> u8 {
        self as u8
    }
}

impl std::fmt::Display for MusicalKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::C => "C",
            Self::CSharp => "C#",
            Self::D => "D",
            Self::DSharp => "D#",
            Self::E => "E",
            Self::F => "F",
            Self::FSharp => "F#",
            Self::G => "G",
            Self::GSharp => "G#",
            Self::A => "A",
            Self::ASharp => "A#",
            Self::B => "B",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyScoringWeights {
    pub multi_profile: f64,
    pub diatonic: f64,
    pub chord_compatibility: f64,
    pub harmonic_progression: f64,
    pub bass: f64,
    pub temporal: f64,
}

impl Default for KeyScoringWeights {
    fn default() -> Self {
        Self {
            multi_profile: 0.25,
            diatonic: 0.25,
            chord_compatibility: 0.20,
            harmonic_progression: 0.10,
            bass: 0.10,
            temporal: 0.10,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectMusicalKeyConfig {
    pub analysis_sample_rate: u32,
    pub hop_ms: f64,
    pub tuning_correction: bool,
    pub harmonic_separation: bool,
    pub nnls_enabled: bool,
    pub spectral_whitening_strength: f64,
    pub use_multiple_key_profiles: bool,
    pub detect_key_changes: bool,
    pub local_window_seconds: f64,
    pub local_hop_seconds: f64,
    pub minimum_key_segment_seconds: f64,
    pub minimum_confidence: f64,
    pub maximum_candidates: usize,
    pub weights: KeyScoringWeights,
}

impl Default for DetectMusicalKeyConfig {
    fn default() -> Self {
        Self {
            analysis_sample_rate: 22_050,
            hop_ms: 46.0,
            tuning_correction: true,
            harmonic_separation: true,
            nnls_enabled: true,
            spectral_whitening_strength: 0.65,
            use_multiple_key_profiles: true,
            detect_key_changes: true,
            local_window_seconds: 12.0,
            local_hop_seconds: 2.0,
            minimum_key_segment_seconds: 8.0,
            minimum_confidence: 0.12,
            maximum_candidates: 5,
            weights: KeyScoringWeights::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectMusicalKeyError {
    InvalidSampleRate,
    InvalidAnalysisConfig,
    InsufficientAudio,
    InvalidAudio,
    AnalysisFailed,
    SampleCountOverflow,
    AllocationFailed,
}

impl std::fmt::Display for DetectMusicalKeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSampleRate => {
                formatter.write_str("sample rate must be between 8000 and 192000 Hz")
            }
            Self::InvalidAnalysisConfig => {
                formatter.write_str("musical key analysis config is outside supported limits")
            }
            Self::InsufficientAudio => {
                formatter.write_str("audio must contain at least one second of samples")
            }
            Self::InvalidAudio => formatter.write_str("audio samples must be finite"),
            Self::AnalysisFailed => formatter.write_str("musical key analysis failed"),
            Self::SampleCountOverflow => formatter.write_str("audio sample count overflowed"),
            Self::AllocationFailed => formatter.write_str("could not allocate analysis storage"),
        }
    }
}

impl std::error::Error for DetectMusicalKeyError {}

#[derive(Debug, Clone)]
pub struct DetectMusicalKeyResult {
    pub key: Option<MusicalKey>,
    pub confidence: Option<f64>,
    pub alternative_key: Option<MusicalKey>,
    pub candidates: Vec<MusicalKeyCandidate>,
    pub initial_key: Option<MusicalKey>,
    pub final_key: Option<MusicalKey>,
    pub tuning_frequency: Option<f64>,
    pub tuning_offset_cents: Option<f64>,
    pub tuning_confidence: Option<f64>,
    pub tonal_consistency: f64,
    pub harmonicity: f64,
    pub key_segments: Vec<MusicalKeySegment>,
}

#[derive(Debug, Clone)]
pub struct MusicalKeyCandidate {
    pub key: MusicalKey,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct MusicalKeySegment {
    pub start_sample: u64,
    pub end_sample: u64,
    pub key: MusicalKey,
    pub confidence: f64,
}

#[derive(Clone, Copy, Default)]
struct TonalFrame {
    sample_position: usize,
    hpcp: [f32; 12],
    chroma: [f32; 12],
    bass_chroma: [f32; 12],
    treble_chroma: [f32; 12],
    energy: f32,
    harmonicity: f32,
    spectral_reliability: f32,
    nnls_reliability: f32,
}

#[derive(Clone, Copy, Default)]
struct ChordCandidate {
    root: u8,
    quality: u8,
    likelihood: f32,
}

#[derive(Clone, Copy, Default)]
struct ChordEvent {
    sample_position: usize,
    duration_seconds: f32,
    confidence: f32,
    bass_root: u8,
    candidates: [ChordCandidate; 3],
}

#[derive(Clone, Copy, Default)]
struct TuningEstimate {
    offset_cents: f64,
    confidence: f64,
}

const RESAMPLER_CHUNK_SIZE: usize = 4_096;

struct StreamingResampler {
    resampler: SincFixedIn<f32>,
    pending: Vec<f32>,
    input_rate: u32,
    output_rate: u32,
    delay: usize,
    raw_output_count: usize,
    emitted_count: usize,
}

impl StreamingResampler {
    fn new(input_rate: u32, output_rate: u32) -> Result<Self, DetectMusicalKeyError> {
        let parameters = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: 0.95,
            oversampling_factor: 128,
            interpolation: SincInterpolationType::Cubic,
            window: WindowFunction::BlackmanHarris2,
        };
        let ratio = f64::from(output_rate) / f64::from(input_rate);
        let resampler = SincFixedIn::<f32>::new(ratio, 8.0, parameters, RESAMPLER_CHUNK_SIZE, 1)
            .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
        let delay = resampler.output_delay();
        let mut pending = Vec::new();
        pending
            .try_reserve_exact(RESAMPLER_CHUNK_SIZE)
            .map_err(|_| DetectMusicalKeyError::AllocationFailed)?;
        Ok(Self {
            resampler,
            pending,
            input_rate,
            output_rate,
            delay,
            raw_output_count: 0,
            emitted_count: 0,
        })
    }

    fn push_sample(
        &mut self,
        sample: f32,
        input_count: usize,
    ) -> Result<Vec<f32>, DetectMusicalKeyError> {
        let limit = ((input_count as u128 * u128::from(self.output_rate))
            / u128::from(self.input_rate))
        .min(usize::MAX as u128) as usize;
        self.pending.push(sample);
        if self.pending.len() < RESAMPLER_CHUNK_SIZE {
            return Ok(Vec::new());
        }
        let channel = [&self.pending[..]];
        let chunk = self
            .resampler
            .process(&channel, None)
            .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
        self.pending.clear();
        let mut output = Vec::new();
        self.collect(&chunk[0], limit, &mut output)?;
        Ok(output)
    }

    fn finalize(&mut self, desired_count: usize) -> Result<Vec<f32>, DetectMusicalKeyError> {
        let mut output = Vec::new();
        if !self.pending.is_empty() {
            let channel = [&self.pending[..]];
            let chunk = self
                .resampler
                .process_partial(Some(&channel), None)
                .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
            self.pending.clear();
            self.collect(&chunk[0], desired_count, &mut output)?;
        }
        while self.emitted_count < desired_count {
            let before = self.emitted_count;
            let chunk = self
                .resampler
                .process_partial::<&[f32]>(None, None)
                .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
            self.collect(&chunk[0], desired_count, &mut output)?;
            if self.emitted_count == before {
                break;
            }
        }
        if self.emitted_count < desired_count {
            return Err(DetectMusicalKeyError::AnalysisFailed);
        }
        Ok(output)
    }

    fn collect(
        &mut self,
        input: &[f32],
        limit: usize,
        output: &mut Vec<f32>,
    ) -> Result<(), DetectMusicalKeyError> {
        let available = input
            .len()
            .saturating_sub(self.delay.saturating_sub(self.raw_output_count));
        output
            .try_reserve(available.min(limit.saturating_sub(self.emitted_count)))
            .map_err(|_| DetectMusicalKeyError::AllocationFailed)?;
        for sample in input {
            if self.raw_output_count >= self.delay && self.emitted_count < limit {
                output.push(*sample);
                self.emitted_count += 1;
            }
            self.raw_output_count = self.raw_output_count.saturating_add(1);
        }
        Ok(())
    }
}

struct StreamingSpectrum {
    spectrum: MultiResolutionSpectrum,
    samples: VecDeque<f32>,
    sample_start: usize,
    sample_count: usize,
    next_frame: usize,
    maximum_window: usize,
    frames: Vec<f32>,
}

impl StreamingSpectrum {
    fn new(sample_rate: u32, hop_ms: f64) -> Result<Self, DetectMusicalKeyError> {
        let spectrum = MultiResolutionSpectrum::new(sample_rate, hop_ms);
        let maximum_window = spectrum.maximum_window_size();
        let mut samples = VecDeque::new();
        samples
            .try_reserve(maximum_window.saturating_add(spectrum.hop_samples()))
            .map_err(|_| DetectMusicalKeyError::AllocationFailed)?;
        Ok(Self {
            spectrum,
            samples,
            sample_start: 0,
            sample_count: 0,
            next_frame: 0,
            maximum_window,
            frames: Vec::new(),
        })
    }

    fn push(&mut self, sample: f32) -> Result<(), DetectMusicalKeyError> {
        self.samples.push_back(sample.clamp(-1.0e6, 1.0e6));
        self.sample_count = self
            .sample_count
            .checked_add(1)
            .ok_or(DetectMusicalKeyError::SampleCountOverflow)?;
        self.process_ready_frames()
    }

    fn process_ready_frames(&mut self) -> Result<(), DetectMusicalKeyError> {
        let half_window = self.maximum_window / 2;
        loop {
            let center = self.spectrum.sample_position(self.next_frame);
            if center.saturating_add(half_window) > self.sample_count {
                break;
            }
            self.analyze_next_frame()?;
        }
        Ok(())
    }

    fn analyze_next_frame(&mut self) -> Result<(), DetectMusicalKeyError> {
        self.frames
            .try_reserve(SPECTRUM_BINS)
            .map_err(|_| DetectMusicalKeyError::AllocationFailed)?;
        let mut frame = [0.0; SPECTRUM_BINS];
        let samples = &self.samples;
        let sample_start = self.sample_start;
        self.spectrum
            .analyze_frame_from(self.next_frame, &mut frame, |position| {
                position
                    .checked_sub(sample_start)
                    .and_then(|index| samples.get(index).copied())
                    .unwrap_or(0.0)
            })
            .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
        self.frames.extend_from_slice(&frame);
        self.next_frame += 1;
        let keep_from = self
            .spectrum
            .sample_position(self.next_frame)
            .saturating_sub(self.maximum_window / 2);
        while self.sample_start < keep_from {
            if self.samples.pop_front().is_none() {
                break;
            }
            self.sample_start += 1;
        }
        Ok(())
    }

    fn finalize(mut self) -> Result<(Vec<f32>, usize, usize), DetectMusicalKeyError> {
        let frame_count = self.spectrum.frame_count(self.sample_count);
        while self.next_frame < frame_count {
            self.analyze_next_frame()?;
        }
        Ok((self.frames, frame_count, self.sample_count))
    }
}

pub struct MusicalKeyStreamAnalyzer {
    sample_rate: u32,
    analysis_rate: u32,
    config: DetectMusicalKeyConfig,
    sample_count: usize,
    running_mean: f64,
    squared_deviation: f64,
    clipped_samples: usize,
    resampler: Option<StreamingResampler>,
    spectrum: StreamingSpectrum,
}

impl MusicalKeyStreamAnalyzer {
    pub fn new(
        sample_rate: u32,
        config: &DetectMusicalKeyConfig,
    ) -> Result<Self, DetectMusicalKeyError> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(DetectMusicalKeyError::InvalidSampleRate);
        }
        validate_config(config)?;
        let analysis_rate = sample_rate.min(config.analysis_sample_rate);
        let resampler = (analysis_rate != sample_rate)
            .then(|| StreamingResampler::new(sample_rate, analysis_rate))
            .transpose()?;
        Ok(Self {
            sample_rate,
            analysis_rate,
            config: config.clone(),
            sample_count: 0,
            running_mean: 0.0,
            squared_deviation: 0.0,
            clipped_samples: 0,
            resampler,
            spectrum: StreamingSpectrum::new(analysis_rate, config.hop_ms)?,
        })
    }

    pub fn process_chunk(&mut self, samples: &[f32]) -> Result<(), DetectMusicalKeyError> {
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(DetectMusicalKeyError::InvalidAudio);
        }
        let final_count = self
            .sample_count
            .checked_add(samples.len())
            .ok_or(DetectMusicalKeyError::SampleCountOverflow)?;
        for sample in samples {
            let value = f64::from(*sample);
            let count = self.sample_count as f64 + 1.0;
            let delta = value - self.running_mean;
            self.running_mean += delta / count;
            self.squared_deviation += delta * (value - self.running_mean);
            self.clipped_samples += usize::from(sample.abs() >= 0.999);
            self.sample_count += 1;
            let centered = (value - self.running_mean).clamp(-1.0e6, 1.0e6) as f32;
            if let Some(resampler) = &mut self.resampler {
                for output in resampler.push_sample(centered, self.sample_count)? {
                    self.spectrum.push(output)?;
                }
            } else {
                self.spectrum.push(centered)?;
            }
        }
        if self.sample_count != final_count {
            return Err(DetectMusicalKeyError::SampleCountOverflow);
        }
        Ok(())
    }

    pub fn finalize(mut self) -> Result<DetectMusicalKeyResult, DetectMusicalKeyError> {
        if self.sample_count < self.sample_rate as usize {
            return Err(DetectMusicalKeyError::InsufficientAudio);
        }
        let desired_analysis_count = ((self.sample_count as u128 * u128::from(self.analysis_rate)
            + u128::from(self.sample_rate) / 2)
            / u128::from(self.sample_rate)) as usize;
        if let Some(resampler) = &mut self.resampler {
            let output = resampler.finalize(desired_analysis_count)?;
            for sample in output {
                self.spectrum.push(sample)?;
            }
        }
        if self.squared_deviation <= 0.0 || !self.squared_deviation.is_finite() {
            return Ok(empty_result());
        }
        let gain = 0.12 * (self.sample_count as f64 / self.squared_deviation).sqrt();
        let (mut spectra, frame_count, analysis_count) = self.spectrum.finalize()?;
        if analysis_count != desired_analysis_count {
            return Err(DetectMusicalKeyError::AnalysisFailed);
        }
        for value in &mut spectra {
            *value = (f64::from(*value) * gain) as f32;
        }
        let mut tuning_histogram = [0.0f64; 100];
        for frame_index in tuning_frame_indices(frame_count) {
            let start = frame_index * SPECTRUM_BINS;
            add_tuning_evidence(
                &spectra[start..start + SPECTRUM_BINS],
                &mut tuning_histogram,
            );
        }
        let detected_tuning = estimate_tuning(&tuning_histogram);
        let reported_tuning = if detected_tuning.confidence >= 0.08 {
            detected_tuning
        } else {
            TuningEstimate::default()
        };
        let applied_tuning = if self.config.tuning_correction {
            reported_tuning.offset_cents
        } else {
            0.0
        };
        let mut extractor = FeatureExtractor::new(
            self.config.nnls_enabled,
            applied_tuning,
            self.config.spectral_whitening_strength as f32,
        );
        let mut queue = VecDeque::with_capacity(5);
        let first = spectra[..SPECTRUM_BINS].to_vec();
        queue.push_back(first.clone());
        queue.push_back(first);
        let mut tonal_frames = Vec::with_capacity(frame_count);
        let mut chord_frames = Vec::with_capacity(frame_count);
        let mut output_index = 0usize;
        for frame_index in 0..frame_count {
            let start = frame_index * SPECTRUM_BINS;
            queue.push_back(spectra[start..start + SPECTRUM_BINS].to_vec());
            if queue.len() == 5 {
                let (frame, chord) = extractor.frame(
                    &queue[2],
                    &queue,
                    applied_tuning,
                    output_index.saturating_mul(
                        ((f64::from(self.analysis_rate) * self.config.hop_ms / 1_000.0).round()
                            as usize)
                            .max(1),
                    ),
                    self.config.harmonic_separation,
                    self.clipped_samples as f32 / self.sample_count as f32,
                );
                tonal_frames.push(frame);
                chord_frames.push(chord);
                output_index += 1;
                queue.pop_front();
            }
        }
        while output_index < frame_count {
            let last = queue.back().ok_or(DetectMusicalKeyError::AnalysisFailed)?;
            queue.push_back(last.clone());
            if queue.len() == 5 {
                let (frame, chord) = extractor.frame(
                    &queue[2],
                    &queue,
                    applied_tuning,
                    output_index.saturating_mul(
                        ((f64::from(self.analysis_rate) * self.config.hop_ms / 1_000.0).round()
                            as usize)
                            .max(1),
                    ),
                    self.config.harmonic_separation,
                    self.clipped_samples as f32 / self.sample_count as f32,
                );
                tonal_frames.push(frame);
                chord_frames.push(chord);
                output_index += 1;
                queue.pop_front();
            }
        }
        let stable_chords = compress_chord_events(&chord_frames, self.analysis_rate as usize);
        let scores = score_recording(
            &tonal_frames,
            &stable_chords,
            &self.config,
            self.analysis_rate,
            self.sample_rate,
            self.sample_count,
        );
        let tuning_frequency = (reported_tuning.confidence >= 0.08)
            .then_some(440.0 * 2.0_f64.powf(reported_tuning.offset_cents / 1_200.0));
        Ok(DetectMusicalKeyResult {
            key: scores.key,
            confidence: scores.confidence,
            alternative_key: scores.alternative_key,
            candidates: scores.candidates,
            initial_key: scores.initial_key,
            final_key: scores.final_key,
            tuning_frequency,
            tuning_offset_cents: (reported_tuning.confidence >= 0.08)
                .then_some(reported_tuning.offset_cents),
            tuning_confidence: (reported_tuning.confidence >= 0.08)
                .then_some(reported_tuning.confidence),
            tonal_consistency: scores.tonal_consistency,
            harmonicity: scores.harmonicity,
            key_segments: scores.key_segments,
        })
    }
}

fn empty_result() -> DetectMusicalKeyResult {
    DetectMusicalKeyResult {
        key: None,
        confidence: None,
        alternative_key: None,
        candidates: Vec::new(),
        initial_key: None,
        final_key: None,
        tuning_frequency: None,
        tuning_offset_cents: None,
        tuning_confidence: None,
        tonal_consistency: 0.0,
        harmonicity: 0.0,
        key_segments: Vec::new(),
    }
}

fn validate_config(config: &DetectMusicalKeyConfig) -> Result<(), DetectMusicalKeyError> {
    let weights = [
        config.weights.multi_profile,
        config.weights.diatonic,
        config.weights.chord_compatibility,
        config.weights.harmonic_progression,
        config.weights.bass,
        config.weights.temporal,
    ];
    if !(8_000..=48_000).contains(&config.analysis_sample_rate)
        || !config.hop_ms.is_finite()
        || !(20.0..=100.0).contains(&config.hop_ms)
        || !config.local_window_seconds.is_finite()
        || !(4.0..=60.0).contains(&config.local_window_seconds)
        || !config.local_hop_seconds.is_finite()
        || !(0.5..=config.local_window_seconds).contains(&config.local_hop_seconds)
        || !config.minimum_key_segment_seconds.is_finite()
        || !(2.0..=600.0).contains(&config.minimum_key_segment_seconds)
        || !config.minimum_confidence.is_finite()
        || !(0.0..=1.0).contains(&config.minimum_confidence)
        || !config.spectral_whitening_strength.is_finite()
        || !(0.0..=1.0).contains(&config.spectral_whitening_strength)
        || !(1..=12).contains(&config.maximum_candidates)
        || weights
            .iter()
            .any(|weight| !weight.is_finite() || *weight < 0.0)
        || weights.iter().sum::<f64>() <= 0.0
    {
        return Err(DetectMusicalKeyError::InvalidAnalysisConfig);
    }
    Ok(())
}

fn tuning_frame_indices(frame_count: usize) -> Vec<usize> {
    const MAX_TUNING_FRAMES: usize = 128;
    let selected = frame_count.min(MAX_TUNING_FRAMES);
    if selected <= 1 {
        return (0..selected).collect();
    }
    (0..selected)
        .map(|index| index * (frame_count - 1) / (selected - 1))
        .collect()
}

const MIN_HZ: f64 = 27.5;
const MAX_HZ: f64 = 5_000.0;
const BINS_PER_OCTAVE: usize = 36;

const SPECTRUM_BINS: usize = 271;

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

    fn analyze_from(
        &mut self,
        center: usize,
        sample_rate: u32,
        sample_at: &mut impl FnMut(usize) -> f32,
    ) -> Result<(), ()> {
        let start = center as isize - self.size as isize / 2;
        for index in 0..self.size {
            let source_index = start + index as isize;
            let sample = if source_index < 0 {
                0.0
            } else {
                sample_at(source_index as usize)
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

struct MultiResolutionSpectrum {
    banks: Vec<FftBank>,
    sample_rate: u32,
    hop_samples: usize,
    bin_frequencies: Vec<f64>,
    blend_weights: Vec<[f32; 4]>,
}

impl MultiResolutionSpectrum {
    fn new(sample_rate: u32, hop_ms: f64) -> Self {
        let scale = f64::from(sample_rate) / 22_050.0;
        let nominal = [16_384.0, 8_192.0, 4_096.0, 2_048.0];
        let ranges = [
            (27.5, 201.6),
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

    fn frame_count(&self, audio_len: usize) -> usize {
        audio_len.div_ceil(self.hop_samples).max(1)
    }

    fn analyze_frame_from(
        &mut self,
        frame_index: usize,
        spectrum: &mut [f32],
        mut sample_at: impl FnMut(usize) -> f32,
    ) -> Result<(), ()> {
        let center = frame_index.saturating_mul(self.hop_samples);
        for bank in &mut self.banks {
            bank.analyze_from(center, self.sample_rate, &mut sample_at)?;
        }
        self.combine_banks(spectrum);
        Ok(())
    }

    fn combine_banks(&self, spectrum: &mut [f32]) {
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
    }

    fn sample_position(&self, frame_index: usize) -> usize {
        frame_index.saturating_mul(self.hop_samples)
    }

    fn hop_samples(&self) -> usize {
        self.hop_samples
    }

    fn maximum_window_size(&self) -> usize {
        self.banks.iter().map(|bank| bank.size).max().unwrap_or(0)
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

fn interpolate_log_peak(spectrum: &[f32], index: usize) -> (f64, f32) {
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

fn bin_frequency(index: f64) -> f64 {
    MIN_HZ * 2.0_f64.powf(index / BINS_PER_OCTAVE as f64)
}

fn pitch_bin(frequency: f64, tuning_cents: f64) -> f64 {
    69.0 + 12.0 * (frequency / 440.0).log2() - tuning_cents / 100.0
}

fn bin_index(frequency: f64) -> f64 {
    (frequency / MIN_HZ).log2() * BINS_PER_OCTAVE as f64
}

const MIDI_FIRST: usize = 23;
const MIDI_LAST: usize = 96;
const NNLS_PASSES: usize = 7;

#[derive(Clone, Copy, Default)]
struct SpectralPeak {
    frequency: f64,
    magnitude: f32,
}

fn add_tuning_evidence(spectrum: &[f32], histogram: &mut [f64; 100]) {
    if spectrum.len() < 5 {
        return;
    }
    let maximum = spectrum.iter().copied().fold(0.0f32, f32::max);
    if maximum <= 1.0e-8 {
        return;
    }
    let mut peaks = [SpectralPeak::default(); SPECTRUM_BINS];
    let mut peak_count = 0usize;
    for index in 2..spectrum.len() - 2 {
        let value = spectrum[index];
        if value < maximum * 0.025 || value <= spectrum[index - 1] || value < spectrum[index + 1] {
            continue;
        }
        let (position, peak) = interpolate_log_peak(spectrum, index);
        let frequency = bin_frequency(position);
        if !(35.0..=4_000.0).contains(&frequency) {
            continue;
        }
        let prominence = (peak - 0.5 * (spectrum[index - 1] + spectrum[index + 1])).max(0.0);
        if prominence <= maximum * 0.003 {
            continue;
        }
        peaks[peak_count] = SpectralPeak {
            frequency,
            magnitude: prominence,
        };
        peak_count += 1;
    }
    if peak_count == 0 {
        return;
    }
    let frame_weight = peaks[..peak_count]
        .iter()
        .map(|peak| f64::from(peak.magnitude).sqrt())
        .sum::<f64>();
    if frame_weight <= 0.0 {
        return;
    }
    for peak in peaks[..peak_count].iter().copied() {
        let midi = 69.0 + 12.0 * (peak.frequency / 440.0).log2();
        let cents = wrap_cents(100.0 * (midi - midi.round()));
        let position = cents + 50.0;
        let lower = position.floor() as usize % 100;
        let fraction = position - position.floor();
        let weight = f64::from(peak.magnitude).sqrt() / frame_weight;
        histogram[lower] += weight * (1.0 - fraction);
        histogram[(lower + 1) % 100] += weight * fraction;
    }
}

fn estimate_tuning(histogram: &[f64; 100]) -> TuningEstimate {
    let total = histogram.iter().sum::<f64>();
    if total < 0.25 {
        return TuningEstimate::default();
    }
    let mut smooth = [0.0f64; 100];
    for (index, value) in smooth.iter_mut().enumerate() {
        for offset in -3isize..=3 {
            let source = (index as isize + offset).rem_euclid(100) as usize;
            let weight = (-(offset * offset) as f64 / 4.5).exp();
            *value += histogram[source] * weight;
        }
    }
    let peak_index = smooth
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map(|(index, _)| index)
        .unwrap_or(50);
    let left = smooth[(peak_index + 99) % 100];
    let center = smooth[peak_index];
    let right = smooth[(peak_index + 1) % 100];
    let denominator = left - 2.0 * center + right;
    let fractional = if denominator.abs() > 1.0e-12 {
        (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let offset_cents = wrap_cents(peak_index as f64 + fractional - 50.0);
    let mean = smooth.iter().sum::<f64>() / smooth.len() as f64;
    let prominence = if mean > 0.0 { center / mean } else { 0.0 };
    let near_peak = (-6isize..=6)
        .map(|offset| smooth[(peak_index as isize + offset).rem_euclid(100) as usize])
        .sum::<f64>()
        / smooth.iter().sum::<f64>().max(f64::MIN_POSITIVE);
    let confidence =
        ((prominence - 1.0) / 10.0).clamp(0.0, 1.0) * (near_peak / 0.75).clamp(0.0, 1.0);
    TuningEstimate {
        offset_cents: if confidence >= 0.08 {
            offset_cents
        } else {
            0.0
        },
        confidence,
    }
}

fn wrap_cents(cents: f64) -> f64 {
    (cents + 50.0).rem_euclid(100.0) - 50.0
}

fn compress_chord_events(events: &[ChordEvent], samples_per_second: usize) -> Vec<ChordEvent> {
    if events.is_empty() || samples_per_second == 0 {
        return Vec::new();
    }
    let mut spacings = events
        .windows(2)
        .map(|pair| {
            pair[1]
                .sample_position
                .saturating_sub(pair[0].sample_position)
        })
        .filter(|spacing| *spacing > 0)
        .collect::<Vec<_>>();
    spacings.sort_unstable();
    let hop = spacings
        .get(spacings.len() / 2)
        .copied()
        .unwrap_or((samples_per_second / 20).max(1));
    let minimum_duration = (samples_per_second / 4).max(hop.saturating_mul(2));
    let mut labels = events
        .iter()
        .map(|event| {
            (event.confidence >= 0.04 && event.candidates[0].likelihood > 0.0)
                .then_some((event.candidates[0].root, event.candidates[0].quality))
        })
        .collect::<Vec<_>>();
    for _ in 0..events.len() {
        let mut changed = false;
        let mut start = 0;
        while start < events.len() {
            let mut end = start + 1;
            while end < events.len() && labels[end] == labels[start] {
                end += 1;
            }
            let duration = event_run_duration(events, start, end, hop);
            if labels[start].is_some() && duration < minimum_duration {
                let left = start.checked_sub(1).and_then(|index| labels[index]);
                let right = labels.get(end).copied().flatten();
                if left.is_some() && left == right {
                    let run_confidence = mean_event_confidence(events, start, end);
                    let neighbor_confidence = (events[start - 1].confidence
                        + events.get(end).map(|event| event.confidence).unwrap_or(0.0))
                        * 0.5;
                    if run_confidence < neighbor_confidence * 0.9 {
                        labels[start..end].fill(left);
                        changed = true;
                    }
                }
            }
            start = end;
        }
        if !changed {
            break;
        }
    }
    let mut compressed = Vec::new();
    let mut start = 0;
    while start < events.len() {
        let mut end = start + 1;
        while end < events.len() && labels[end] == labels[start] {
            end += 1;
        }
        if labels[start].is_some() {
            let mut votes = [[0.0f32; 11]; 12];
            let mut bass_votes = [0.0f32; 12];
            let mut confidence_sum = 0.0f32;
            let mut vote_total = 0.0f32;
            for event in &events[start..end] {
                let weight = event.confidence.max(0.0);
                confidence_sum += weight;
                for candidate in event.candidates {
                    if candidate.likelihood > 0.0
                        && candidate.root < 12
                        && usize::from(candidate.quality) < votes[0].len()
                    {
                        votes[candidate.root as usize][candidate.quality as usize] +=
                            weight * candidate.likelihood;
                    }
                }
                if event.bass_root < 12 {
                    bass_votes[event.bass_root as usize] += weight;
                }
                vote_total += weight;
            }
            let mut top = [(0u8, 0u8, 0.0f32); 3];
            for (root, qualities) in votes.iter().enumerate() {
                for (quality, score) in qualities.iter().enumerate() {
                    if *score > 0.0 {
                        insert_chord_candidate(&mut top, (root as u8, quality as u8, *score));
                    }
                }
            }
            let bass_root = bass_votes
                .iter()
                .enumerate()
                .max_by(|left, right| left.1.total_cmp(right.1).then_with(|| right.0.cmp(&left.0)))
                .map(|(root, _)| root)
                .unwrap_or(top[0].0 as usize);
            let purity = top[0].2 / vote_total.max(1.0e-8);
            let average_confidence = confidence_sum / (end - start) as f32;
            let confidence = (average_confidence * (0.4 + 0.6 * purity)).clamp(0.0, 1.0);
            let candidate_total = top.iter().map(|candidate| candidate.2).sum::<f32>();
            if confidence >= 0.04 && candidate_total > 0.0 {
                let candidates = top.map(|(root, quality, score)| ChordCandidate {
                    root,
                    quality,
                    likelihood: score / candidate_total,
                });
                let duration_samples = event_run_duration(events, start, end, hop);
                compressed.push(ChordEvent {
                    sample_position: (events[start].sample_position
                        + events[end - 1].sample_position)
                        / 2,
                    duration_seconds: duration_samples as f32 / samples_per_second as f32,
                    confidence,
                    bass_root: bass_root as u8,
                    candidates,
                });
            }
        }
        start = end;
    }
    compressed
}

fn event_run_duration(events: &[ChordEvent], start: usize, end: usize, hop: usize) -> usize {
    events[end - 1]
        .sample_position
        .saturating_sub(events[start].sample_position)
        .saturating_add(hop)
}

fn mean_event_confidence(events: &[ChordEvent], start: usize, end: usize) -> f32 {
    events[start..end]
        .iter()
        .map(|event| event.confidence.max(0.0))
        .sum::<f32>()
        / (end - start) as f32
}

struct FeatureExtractor {
    dictionary: Vec<Vec<(usize, f32)>>,
    gram: Vec<Vec<f32>>,
    activations: Vec<f32>,
    correlations: Vec<f32>,
    gradients: Vec<f32>,
    reconstruction: Vec<f32>,
    whitening_input: Vec<f32>,
    whitened: Vec<f32>,
    whitening_prefix: Vec<f32>,
    scratch_chroma: [f32; 12],
    scratch_bass: [f32; 12],
    scratch_treble: [f32; 12],
    nnls_enabled: bool,
    whitening_strength: f32,
}

impl FeatureExtractor {
    fn new(nnls_enabled: bool, tuning_cents: f64, whitening_strength: f32) -> Self {
        let dictionary = if nnls_enabled {
            build_dictionary(tuning_cents)
        } else {
            Vec::new()
        };
        let mut gram = vec![vec![0.0; dictionary.len()]; dictionary.len()];
        for row in 0..dictionary.len() {
            for column in 0..=row {
                let value = sparse_dot(&dictionary[row], &dictionary[column]);
                gram[row][column] = value;
                gram[column][row] = value;
            }
        }
        Self {
            activations: vec![0.0; dictionary.len()],
            correlations: vec![0.0; dictionary.len()],
            gradients: vec![0.0; dictionary.len()],
            reconstruction: vec![0.0; SPECTRUM_BINS],
            whitening_input: vec![0.0; SPECTRUM_BINS],
            whitened: vec![0.0; SPECTRUM_BINS],
            whitening_prefix: vec![0.0; SPECTRUM_BINS + 1],
            scratch_chroma: [0.0; 12],
            scratch_bass: [0.0; 12],
            scratch_treble: [0.0; 12],
            dictionary,
            gram,
            nnls_enabled,
            whitening_strength,
        }
    }

    fn reset_warm_start(&mut self) {
        self.activations.fill(0.0);
    }

    fn frame(
        &mut self,
        spectrum: &[f32],
        time_spectra: &VecDeque<Vec<f32>>,
        tuning_cents: f64,
        sample_position: usize,
        do_hpss: bool,
        clipped: f32,
    ) -> (TonalFrame, ChordEvent) {
        let mut harmonicity = 0.0f32;
        let mut source_energy = 0.0f32;
        for index in 0..SPECTRUM_BINS {
            let value = spectrum[index].max(0.0);
            source_energy += value;
            let enhanced = if do_hpss {
                let mut temporal = [0.0f32; 5];
                for (offset, past) in time_spectra.iter().enumerate() {
                    temporal[offset] = past[index];
                }
                let harmonic = median_f32(&mut temporal);
                let low = index.saturating_sub(3);
                let high = (index + 3).min(SPECTRUM_BINS - 1);
                let mut frequency_values = [0.0f32; 7];
                let count = high - low + 1;
                frequency_values[..count].copy_from_slice(&spectrum[low..=high]);
                let percussive = median_f32(&mut frequency_values[..count]);
                let harmonic_power = harmonic * harmonic;
                let percussive_power = percussive * percussive;
                let mask = harmonic_power / (harmonic_power + percussive_power + 1.0e-10);
                harmonicity += value * mask;
                value * (0.15 + 0.85 * mask)
            } else {
                harmonicity += value;
                value
            };
            self.whitening_input[index] = enhanced;
        }
        let mut harmonicity = (harmonicity / source_energy.max(1.0e-10)).clamp(0.0, 1.0);
        self.apply_whitening();
        let (hpcp, hpcp_bass, hpcp_treble) = extract_hpcp(&self.whitened, tuning_cents);
        self.scratch_chroma.fill(0.0);
        self.scratch_bass.fill(0.0);
        self.scratch_treble.fill(0.0);
        let (nnls_reliability, note_chroma) = if self.nnls_enabled {
            let reliability = self.solve_nnls();
            let chroma = self.activation_chroma();
            (reliability, chroma)
        } else {
            (0.0, [0.0; 12])
        };
        let nnls_mix = if self.nnls_enabled {
            0.15 + 0.65 * nnls_reliability
        } else {
            0.0
        };
        let mut chroma = [0.0f32; 12];
        for pitch in 0..12 {
            chroma[pitch] = nnls_mix * note_chroma[pitch] + (1.0 - nnls_mix) * hpcp[pitch];
        }
        normalize_chroma_f32(&mut chroma);
        let (bass_chroma, treble_chroma) = if self.nnls_enabled {
            self.activation_octaves();
            let mut bass = self.scratch_bass;
            let mut treble = self.scratch_treble;
            normalize_chroma_f32(&mut bass);
            normalize_chroma_f32(&mut treble);
            (bass, treble)
        } else {
            (hpcp_bass, hpcp_treble)
        };
        let spectral_reliability = spectral_reliability(&self.whitened);
        if !do_hpss {
            harmonicity = spectral_reliability;
        }
        let energy = source_energy.sqrt().min(1.0e4);
        let frame = TonalFrame {
            sample_position,
            hpcp,
            chroma,
            bass_chroma,
            treble_chroma,
            energy,
            harmonicity,
            spectral_reliability: (spectral_reliability * (1.0 - 0.45 * clipped)).clamp(0.0, 1.0),
            nnls_reliability,
        };
        let chord = best_chord(&chroma, &bass_chroma, sample_position);
        (frame, chord)
    }

    fn apply_whitening(&mut self) {
        let input = &self.whitening_input;
        let average = input.iter().sum::<f32>() / SPECTRUM_BINS as f32;
        let maximum = input.iter().copied().fold(0.0f32, f32::max);
        let floor = (average * 0.12).max(maximum * 0.002).max(1.0e-8);
        self.whitening_prefix[0] = 0.0;
        for (index, value) in input.iter().enumerate() {
            self.whitening_prefix[index + 1] = self.whitening_prefix[index] + *value;
        }
        for (index, output) in self.whitened.iter_mut().enumerate() {
            let low = index.saturating_sub(10);
            let high = (index + 10).min(SPECTRUM_BINS - 1);
            let local = (self.whitening_prefix[high + 1] - self.whitening_prefix[low])
                / (high - low + 1) as f32;
            *output = input[index]
                / local
                    .max(floor)
                    .powf(self.whitening_strength.clamp(0.0, 1.0));
        }
    }

    fn solve_nnls(&mut self) -> f32 {
        self.correlations.fill(0.0);
        let mut observed_energy = 0.0f32;
        for value in &self.whitened {
            let transformed = value.sqrt();
            observed_energy += transformed * transformed;
        }
        for (note, template) in self.dictionary.iter().enumerate() {
            self.correlations[note] = template
                .iter()
                .map(|(bin, weight)| weight * self.whitened[*bin].sqrt())
                .sum();
        }
        if observed_energy <= 1.0e-10 {
            self.reset_warm_start();
            return 0.0;
        }
        let regularization = self.correlations.iter().copied().fold(0.0f32, f32::max) * 0.012;
        for note in 0..self.activations.len() {
            self.gradients[note] = self.correlations[note]
                - regularization
                - self.gram[note]
                    .iter()
                    .zip(&self.activations)
                    .map(|(gram, activation)| gram * activation)
                    .sum::<f32>();
        }
        for _ in 0..NNLS_PASSES {
            let mut maximum_change = 0.0f32;
            for note in 0..self.activations.len() {
                let diagonal = self.gram[note][note].max(1.0e-6);
                let previous = self.activations[note];
                let next = (previous + self.gradients[note] / diagonal).max(0.0);
                let change = next - previous;
                if change != 0.0 {
                    self.activations[note] = next;
                    for target in 0..self.gradients.len() {
                        self.gradients[target] -= self.gram[target][note] * change;
                    }
                    maximum_change = maximum_change.max(change.abs());
                }
            }
            if maximum_change <= 1.0e-4 {
                break;
            }
        }
        self.reconstruction.fill(0.0);
        for (activation, template) in self.activations.iter().zip(&self.dictionary) {
            if *activation > 0.0 {
                for (bin, value) in template {
                    self.reconstruction[*bin] += activation * value;
                }
            }
        }
        let residual = self
            .whitened
            .iter()
            .zip(&self.reconstruction)
            .map(|(value, fitted)| {
                let difference = value.sqrt() - fitted;
                difference * difference
            })
            .sum::<f32>();
        (1.0 - (residual / observed_energy).sqrt()).clamp(0.0, 1.0)
    }

    fn activation_chroma(&self) -> [f32; 12] {
        let mut chroma = [0.0f32; 12];
        for (index, activation) in self.activations.iter().enumerate() {
            let midi = MIDI_FIRST + index;
            chroma[midi % 12] += *activation;
        }
        normalize_chroma_f32(&mut chroma);
        chroma
    }

    fn activation_octaves(&mut self) {
        for (index, activation) in self.activations.iter().enumerate() {
            let midi = MIDI_FIRST + index;
            let pitch = midi % 12;
            let bass_weight = smooth_fade_down(midi as f32, 48.0, 60.0);
            let treble_weight = 1.0 - bass_weight;
            self.scratch_bass[pitch] += activation * bass_weight;
            self.scratch_treble[pitch] += activation * treble_weight;
        }
    }
}

fn build_dictionary(tuning_cents: f64) -> Vec<Vec<(usize, f32)>> {
    let mut dictionary = Vec::with_capacity(MIDI_LAST - MIDI_FIRST + 1);
    for midi in MIDI_FIRST..=MIDI_LAST {
        let fundamental = 440.0 * 2.0_f64.powf((midi as f64 - 69.0 + tuning_cents / 100.0) / 12.0);
        let mut dense = vec![0.0f32; SPECTRUM_BINS];
        for harmonic in 1..=20 {
            let frequency = fundamental * harmonic as f64;
            if frequency > 5_000.0 {
                break;
            }
            if frequency < 27.5 {
                continue;
            }
            let position = bin_index(frequency);
            let lower = position.floor() as usize;
            let fraction = (position - lower as f64) as f32;
            let amplitude = 0.7f32.powi(harmonic - 1);
            if lower < SPECTRUM_BINS {
                dense[lower] += amplitude * (1.0 - fraction);
            }
            if lower + 1 < SPECTRUM_BINS {
                dense[lower + 1] += amplitude * fraction;
            }
        }
        let norm = dense.iter().map(|value| value * value).sum::<f32>().sqrt();
        let column = dense
            .into_iter()
            .enumerate()
            .filter_map(|(index, value)| (value > 0.0).then_some((index, value / norm.max(1.0e-8))))
            .collect();
        dictionary.push(column);
    }
    dictionary
}

fn sparse_dot(left: &[(usize, f32)], right: &[(usize, f32)]) -> f32 {
    let (mut left_index, mut right_index, mut result) = (0, 0, 0.0f32);
    while left_index < left.len() && right_index < right.len() {
        match left[left_index].0.cmp(&right[right_index].0) {
            std::cmp::Ordering::Less => left_index += 1,
            std::cmp::Ordering::Greater => right_index += 1,
            std::cmp::Ordering::Equal => {
                result += left[left_index].1 * right[right_index].1;
                left_index += 1;
                right_index += 1;
            }
        }
    }
    result
}

fn extract_hpcp(spectrum: &[f32], tuning_cents: f64) -> ([f32; 12], [f32; 12], [f32; 12]) {
    let mut high_resolution = [0.0f32; 36];
    let mut bass_high_resolution = [0.0f32; 36];
    let mut treble_high_resolution = [0.0f32; 36];
    if spectrum.len() < 5 {
        return ([0.0; 12], [0.0; 12], [0.0; 12]);
    }
    let maximum = spectrum.iter().copied().fold(0.0f32, f32::max);
    if maximum <= 1.0e-8 {
        return ([0.0; 12], [0.0; 12], [0.0; 12]);
    }
    let mut peaks = [SpectralPeak::default(); SPECTRUM_BINS];
    let mut peak_count = 0usize;
    for index in 1..spectrum.len() - 1 {
        if spectrum[index] >= spectrum[index - 1] && spectrum[index] > spectrum[index + 1] {
            let (position, magnitude) = interpolate_log_peak(spectrum, index);
            let frequency = bin_frequency(position);
            if (35.0..=4_500.0).contains(&frequency) && magnitude >= maximum * 0.035 {
                peaks[peak_count] = SpectralPeak {
                    frequency,
                    magnitude,
                };
                peak_count += 1;
            }
        }
    }
    for (index, peak) in peaks[..peak_count].iter().enumerate() {
        let pitch = pitch_bin(peak.frequency, tuning_cents);
        let class_position = pitch.rem_euclid(12.0) * 3.0 + 1.0;
        let lower = class_position.floor() as usize % 36;
        let fraction = (class_position - class_position.floor()) as f32;
        let harmonic_discount = peaks[..index]
            .iter()
            .filter_map(|lower_peak| {
                let ratio = peak.frequency / lower_peak.frequency;
                let harmonic = ratio.round() as usize;
                ((2..=8).contains(&harmonic) && (ratio - harmonic as f64).abs() < 0.025)
                    .then_some(1.0 / (harmonic as f32).sqrt())
            })
            .fold(1.0f32, f32::min);
        let frequency_weight = (440.0 / peak.frequency).sqrt().clamp(0.35, 1.5) as f32;
        let weight = peak.magnitude.sqrt() * frequency_weight * harmonic_discount;
        high_resolution[lower] += weight * (1.0 - fraction);
        high_resolution[(lower + 1) % 36] += weight * fraction;
        let band = if peak.frequency < 260.0 {
            &mut bass_high_resolution
        } else {
            &mut treble_high_resolution
        };
        band[lower] += weight * (1.0 - fraction);
        band[(lower + 1) % 36] += weight * fraction;
    }
    let mut chroma = [0.0f32; 12];
    let mut bass = [0.0f32; 12];
    let mut treble = [0.0f32; 12];
    for pitch in 0..12 {
        chroma[pitch] = high_resolution[pitch * 3..pitch * 3 + 3].iter().sum();
        bass[pitch] = bass_high_resolution[pitch * 3..pitch * 3 + 3].iter().sum();
        treble[pitch] = treble_high_resolution[pitch * 3..pitch * 3 + 3]
            .iter()
            .sum();
    }
    normalize_chroma_f32(&mut chroma);
    normalize_chroma_f32(&mut bass);
    normalize_chroma_f32(&mut treble);
    (chroma, bass, treble)
}

fn spectral_reliability(spectrum: &[f32]) -> f32 {
    let arithmetic =
        spectrum.iter().map(|value| f64::from(*value)).sum::<f64>() / spectrum.len() as f64;
    if arithmetic <= 1.0e-12 {
        return 0.0;
    }
    let geometric = (spectrum
        .iter()
        .map(|value| f64::from((*value).max(1.0e-8)).ln())
        .sum::<f64>()
        / spectrum.len() as f64)
        .exp();
    (1.0 - geometric / arithmetic).clamp(0.0, 1.0).sqrt() as f32
}

fn best_chord(chroma: &[f32; 12], bass: &[f32; 12], sample_position: usize) -> ChordEvent {
    const INTERVALS: [&[usize]; 11] = [
        &[0, 4, 7],
        &[0, 3, 7],
        &[0, 3, 6],
        &[0, 4, 8],
        &[0, 2, 7],
        &[0, 5, 7],
        &[0, 4, 7, 10],
        &[0, 4, 7, 11],
        &[0, 3, 7, 10],
        &[0, 2, 4, 7],
        &[0, 7],
    ];
    let total = chroma.iter().sum::<f32>().max(1.0e-8);
    let max = chroma.iter().copied().fold(0.0f32, f32::max);
    let minimum = chroma.iter().copied().fold(f32::INFINITY, f32::min);
    if max <= 0.14 || max - minimum < 0.025 {
        return ChordEvent {
            sample_position,
            duration_seconds: 0.0,
            confidence: 0.0,
            bass_root: 0,
            candidates: [ChordCandidate::default(); 3],
        };
    }
    let mut top = [(0u8, 0u8, f32::NEG_INFINITY); 3];
    for root in 0..12 {
        for (quality, intervals) in INTERVALS.iter().enumerate() {
            let mut in_chord = 0.0f32;
            let mut template_norm = 0.0f32;
            for interval in *intervals {
                let weight = if *interval == 0 { 1.0 } else { 0.85 };
                in_chord += chroma[(root + interval) % 12] * weight;
                template_norm += weight * weight;
            }
            let score = in_chord / template_norm.sqrt() - 0.20 * (total - in_chord).max(0.0);
            insert_chord_candidate(&mut top, (root as u8, quality as u8, score));
        }
    }
    let bass_root = bass
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map(|(index, value)| if *value > 0.05 { index as u8 } else { top[0].0 })
        .unwrap_or(top[0].0);
    let confidence = ((top[0].2 - top[1].2).max(0.0) * 5.0).clamp(0.0, 1.0)
        * (max / total.max(1.0e-8)).clamp(0.0, 1.0);
    let candidate_total = top
        .iter()
        .map(|candidate| ((candidate.2 - top[0].2) * 8.0).exp())
        .sum::<f32>();
    let candidates = top.map(|(root, quality, score)| ChordCandidate {
        root,
        quality,
        likelihood: ((score - top[0].2) * 8.0).exp() / candidate_total.max(1.0e-8),
    });
    ChordEvent {
        sample_position,
        duration_seconds: 0.0,
        confidence,
        bass_root,
        candidates,
    }
}

fn insert_chord_candidate(top: &mut [(u8, u8, f32); 3], candidate: (u8, u8, f32)) {
    if !candidate.2.is_finite() {
        return;
    }
    let insertion = top.iter().position(|current| {
        candidate.2 > current.2
            || (candidate.2 == current.2 && (candidate.0, candidate.1) < (current.0, current.1))
    });
    if let Some(index) = insertion {
        for slot in (index + 1..top.len()).rev() {
            top[slot] = top[slot - 1];
        }
        top[index] = candidate;
    }
}

fn normalize_chroma_f32(values: &mut [f32; 12]) {
    let sum = values.iter().sum::<f32>();
    if sum > 1.0e-10 {
        for value in values {
            *value /= sum;
        }
    }
}

fn median_f32(values: &mut [f32]) -> f32 {
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

fn smooth_fade_down(value: f32, full_until: f32, empty_after: f32) -> f32 {
    if value <= full_until {
        1.0
    } else if value >= empty_after {
        0.0
    } else {
        let position = (value - full_until) / (empty_after - full_until);
        1.0 - position * position * (3.0 - 2.0 * position)
    }
}

const KS_MAJOR: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const KS_MINOR: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];
const TEMPERLEY_MAJOR: [f64; 12] = [
    0.18, 0.0, 0.16, 0.0, 0.19, 0.11, 0.01, 0.21, 0.0, 0.08, 0.0, 0.06,
];
const TEMPERLEY_MINOR: [f64; 12] = [
    0.19, 0.01, 0.15, 0.18, 0.0, 0.14, 0.0, 0.20, 0.04, 0.01, 0.05, 0.02,
];
const SHAATH_MAJOR: [f64; 12] = [6.6, 2.0, 3.5, 2.3, 4.6, 4.0, 2.5, 5.2, 2.4, 3.7, 2.3, 3.4];
const SHAATH_MINOR: [f64; 12] = [6.5, 2.7, 3.5, 5.4, 2.6, 3.5, 2.5, 5.2, 4.0, 2.7, 4.3, 3.2];
const MAJOR_SCALE: [usize; 7] = [0, 2, 4, 5, 7, 9, 11];
const MINOR_SCALE: [usize; 7] = [0, 2, 3, 5, 7, 8, 10];
const DIATONIC_MAJOR: [f64; 12] = [
    1.0, 0.08, 1.0, 0.08, 1.0, 1.0, 0.08, 1.0, 0.08, 1.0, 0.08, 1.0,
];
const DIATONIC_MINOR: [f64; 12] = [
    1.0, 0.08, 1.0, 1.0, 0.08, 1.0, 0.08, 1.0, 1.0, 0.08, 1.0, 0.08,
];
const MAJOR_TRIADS: [u8; 7] = [0, 1, 1, 0, 0, 1, 2];
const MINOR_TRIADS: [u8; 7] = [1, 2, 0, 1, 1, 0, 0];
const CHORD_INTERVALS: [&[usize]; 11] = [
    &[0, 4, 7],
    &[0, 3, 7],
    &[0, 3, 6],
    &[0, 4, 8],
    &[0, 2, 7],
    &[0, 5, 7],
    &[0, 4, 7, 10],
    &[0, 4, 7, 11],
    &[0, 3, 7, 10],
    &[0, 2, 4, 7],
    &[0, 7],
];

#[derive(Clone)]
struct LocalWindow {
    start_sample: usize,
    end_sample: usize,
    scores: [f64; 12],
    reliability: f64,
    harmonicity: f64,
    consistency: f64,
}

#[derive(Clone, Copy)]
struct RotatedProfile {
    values: [f64; 12],
    mean: f64,
    energy: f64,
}

impl RotatedProfile {
    fn new(profile: &[f64; 12], tonic: usize) -> Self {
        let values = std::array::from_fn(|pitch| profile[(pitch + 12 - tonic) % 12]);
        let mean = values.iter().sum::<f64>() / 12.0;
        let energy = values
            .iter()
            .map(|value| (value - mean).powi(2))
            .sum::<f64>();
        Self {
            values,
            mean,
            energy,
        }
    }
}

struct ScoringResult {
    key: Option<MusicalKey>,
    confidence: Option<f64>,
    alternative_key: Option<MusicalKey>,
    candidates: Vec<MusicalKeyCandidate>,
    initial_key: Option<MusicalKey>,
    final_key: Option<MusicalKey>,
    tonal_consistency: f64,
    harmonicity: f64,
    key_segments: Vec<MusicalKeySegment>,
}

fn score_recording(
    frames: &[TonalFrame],
    chord_frames: &[ChordEvent],
    config: &DetectMusicalKeyConfig,
    analysis_rate: u32,
    original_rate: u32,
    original_len: usize,
) -> ScoringResult {
    if frames.is_empty() {
        return empty_scoring_result();
    }
    let duration = frames
        .last()
        .map(|frame| frame.sample_position as f64 / f64::from(analysis_rate))
        .unwrap_or(0.0)
        .max(original_len as f64 / f64::from(original_rate));
    let recording_samples = ((original_len as u128 * u128::from(analysis_rate)
        + u128::from(original_rate) / 2)
        / u128::from(original_rate)) as usize;
    let local_length = config.local_window_seconds * f64::from(analysis_rate);
    let local_hop = config.local_hop_seconds * f64::from(analysis_rate);
    let mut starts = Vec::new();
    if duration <= config.local_window_seconds {
        starts.push(0usize);
    } else {
        let last_start =
            ((duration - config.local_window_seconds) * f64::from(analysis_rate)).round() as usize;
        let hop = local_hop.round().max(1.0) as usize;
        let mut start = 0usize;
        while start < last_start {
            starts.push(start);
            start = start.saturating_add(hop);
        }
        if starts.last().copied() != Some(last_start) {
            starts.push(last_start);
        }
    }
    let mut windows = starts
        .into_iter()
        .map(|start| {
            let end = start
                .saturating_add(local_length.round() as usize)
                .min(recording_samples);
            score_window(frames, chord_frames, start, end, config)
        })
        .collect::<Vec<_>>();
    if windows.is_empty() {
        windows.push(score_window(
            frames,
            chord_frames,
            0,
            recording_samples,
            config,
        ));
    }
    let states = viterbi_states(&windows, config.detect_key_changes);
    let mut smoothed_states = states.clone();
    if config.detect_key_changes {
        suppress_short_segments(
            &mut smoothed_states,
            &windows,
            config.minimum_key_segment_seconds * f64::from(analysis_rate),
        );
    }
    let global_scores = aggregate_scores(&windows);
    let candidates = candidate_list(&global_scores, config.maximum_candidates);
    let best_index = rank(&global_scores)[0];
    let second_index = rank(&global_scores)[1];
    let evidence =
        windows.iter().map(|window| window.reliability).sum::<f64>() / windows.len().max(1) as f64;
    let (independent_window_count, consistency) =
        independent_window_statistics(&windows, best_index);
    let tonal_concentration = key_tonal_concentration(frames, best_index);
    let margin = (global_scores[best_index] - global_scores[second_index]).max(0.0);
    let margin_strength = (margin * 6.0).clamp(0.0, 1.0);
    let independent_support = independent_evidence_strength(evidence, independent_window_count);
    let candidate_certainty = 0.25 + 0.75 * margin_strength;
    let tonal_certainty = 0.5 + 0.5 * tonal_concentration;
    let harmonic_context =
        harmonic_context_strength(chord_frames).max(temporal_chroma_diversity(frames));
    let raw_confidence = independent_support
        * candidate_certainty
        * tonal_certainty
        * (0.35 + 0.65 * consistency)
        * (0.4 + 0.6 * harmonic_context);
    let confidence = raw_confidence.clamp(0.0, 1.0);
    let detected = if evidence >= 0.12 && confidence >= config.minimum_confidence {
        Some(MusicalKey::from_pitch_class(best_index))
    } else {
        None
    };
    let initial_index = first_known_state(&smoothed_states);
    let final_index = last_known_state(&smoothed_states);
    let key_segments = if config.detect_key_changes {
        build_segments(
            &windows,
            &smoothed_states,
            original_rate,
            analysis_rate,
            original_len,
            recording_samples,
        )
    } else {
        Vec::new()
    };
    let harmonicity = windows
        .iter()
        .map(|window| window.harmonicity * window.reliability)
        .sum::<f64>()
        / windows
            .iter()
            .map(|window| window.reliability)
            .sum::<f64>()
            .max(1.0e-8);
    ScoringResult {
        key: detected,
        confidence: detected.map(|_| confidence),
        alternative_key: detected.and_then(|_| {
            (global_scores[second_index] > 0.0)
                .then_some(MusicalKey::from_pitch_class(second_index))
        }),
        candidates,
        initial_key: initial_index.map(MusicalKey::from_pitch_class),
        final_key: final_index.map(MusicalKey::from_pitch_class),
        tonal_consistency: consistency.clamp(0.0, 1.0),
        harmonicity: harmonicity.clamp(0.0, 1.0),
        key_segments,
    }
}

fn score_window(
    frames: &[TonalFrame],
    chord_frames: &[ChordEvent],
    start: usize,
    end: usize,
    config: &DetectMusicalKeyConfig,
) -> LocalWindow {
    let selected = frames
        .iter()
        .filter(|frame| frame.sample_position >= start && frame.sample_position < end)
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return LocalWindow {
            start_sample: start,
            end_sample: end,
            scores: [0.5; 12],
            reliability: 0.0,
            harmonicity: 0.0,
            consistency: 0.0,
        };
    }
    let mut chroma = [0.0f64; 12];
    let mut hpcp = [0.0f64; 12];
    let mut bass = [0.0f64; 12];
    let mut treble = [0.0f64; 12];
    let mut reliability_sum = 0.0;
    let mut harmonicity_sum = 0.0;
    let mut frame_weights = Vec::with_capacity(selected.len());
    for frame in &selected {
        let energy_weight = (f64::from(frame.energy).ln_1p() / 2.0).clamp(0.2, 1.0);
        let nnls_weight = 0.75 + 0.25 * f64::from(frame.nnls_reliability);
        let harmonic_weight = 0.45 + 0.55 * f64::from(frame.harmonicity);
        let weight = (f64::from(frame.spectral_reliability) * harmonic_weight).sqrt()
            * energy_weight
            * nnls_weight;
        frame_weights.push(weight);
        reliability_sum += weight;
        harmonicity_sum += weight * f64::from(frame.harmonicity);
        for pitch in 0..12 {
            chroma[pitch] += f64::from(frame.chroma[pitch]) * weight;
            hpcp[pitch] += f64::from(frame.hpcp[pitch]) * weight;
            bass[pitch] += f64::from(frame.bass_chroma[pitch]) * weight;
            treble[pitch] += f64::from(frame.treble_chroma[pitch]) * weight;
        }
    }
    normalize_chroma_f64(&mut chroma);
    normalize_chroma_f64(&mut hpcp);
    normalize_chroma_f64(&mut bass);
    normalize_chroma_f64(&mut treble);
    let profile = multi_profile(&chroma, &hpcp, &treble, config.use_multiple_key_profiles);
    let diatonic = diatonic_scores(&chroma);
    let event_slice = chord_frames
        .iter()
        .filter(|event| event.sample_position >= start && event.sample_position < end)
        .copied()
        .collect::<Vec<_>>();
    let chord_scores = chord_scores(&event_slice);
    let progression = progression_scores(&event_slice);
    let bass_scores = bass_scores(&bass);
    let temporal = temporal_scores(&selected, &frame_weights, config.use_multiple_key_profiles);
    let profile_reliability = reliability_sum / selected.len() as f64;
    let chord_reliability = if event_slice.is_empty() {
        0.0
    } else {
        let duration_weight_sum = event_slice.iter().map(chord_duration_weight).sum::<f64>();
        let event_quality = event_slice
            .iter()
            .map(|event| f64::from(event.confidence) * chord_duration_weight(event))
            .sum::<f64>()
            / duration_weight_sum.max(1.0e-8);
        let tonal_duration = event_slice
            .iter()
            .map(|event| f64::from(event.duration_seconds.max(0.0)))
            .sum::<f64>();
        event_quality * (tonal_duration / 3.0).clamp(0.0, 1.0)
    };
    let transition_count = event_slice
        .windows(2)
        .filter(|pair| pair[0].candidates[0].root != pair[1].candidates[0].root)
        .count();
    let progression_reliability = chord_reliability * (transition_count as f64 / 3.0).min(1.0);
    let bass_classes = bass.iter().filter(|value| **value > 0.08).count();
    let bass_reliability =
        profile_reliability * ((bass_classes as f64 - 1.0) / 4.0).clamp(0.0, 1.0);
    let tonal_consistency = frame_consistency(&selected, &frame_weights, &chroma);
    let temporal_reliability = profile_reliability * temporal.1;
    let evidence_sets = [
        (bounded_evidence(&profile, 0.0, 1.0), profile_reliability),
        (bounded_evidence(&diatonic, 0.42, 0.58), profile_reliability),
        (
            bounded_evidence(&chord_scores, 0.45, 0.55),
            chord_reliability,
        ),
        (
            bounded_evidence(&progression, 0.45, 0.55),
            progression_reliability,
        ),
        (bounded_evidence(&bass_scores, 0.42, 0.58), bass_reliability),
        (
            bounded_evidence(&temporal.0, 0.0, 1.0),
            temporal_reliability,
        ),
    ];
    let weights = [
        config.weights.multi_profile,
        config.weights.diatonic,
        config.weights.chord_compatibility,
        config.weights.harmonic_progression,
        config.weights.bass,
        config.weights.temporal,
    ];
    let mut hypothesis_scores = [0.5; 24];
    for hypothesis in 0..24 {
        let mut weighted_score = 0.0;
        let mut effective_weight = 0.0;
        for (index, configured) in weights.iter().enumerate() {
            let (values, reliability) = &evidence_sets[index];
            let weight = configured * reliability.clamp(0.0, 1.0);
            weighted_score += values[hypothesis] * weight;
            effective_weight += weight;
        }
        if effective_weight > 1.0e-8 {
            hypothesis_scores[hypothesis] = weighted_score / effective_weight;
        }
    }
    let scores = collapse_modes(&hypothesis_scores);
    LocalWindow {
        start_sample: start,
        end_sample: end,
        scores,
        reliability: (profile_reliability * 1.6).clamp(0.0, 1.0),
        harmonicity: harmonicity_sum / reliability_sum.max(1.0e-8),
        consistency: tonal_consistency,
    }
}

fn multi_profile(
    chroma: &[f64; 12],
    hpcp: &[f64; 12],
    treble: &[f64; 12],
    use_multiple_profiles: bool,
) -> [f64; 24] {
    let mut result = [0.0; 24];
    let feature = blend_profiles(chroma, hpcp, treble);
    let profiles = rotated_profiles();
    let feature_mean = feature.iter().sum::<f64>() / 12.0;
    let feature_energy = feature
        .iter()
        .map(|value| (value - feature_mean).powi(2))
        .sum::<f64>();
    if !use_multiple_profiles {
        for tonic in 0..12 {
            result[tonic] =
                profile_correlation(&feature, feature_mean, feature_energy, &profiles[0][tonic]);
            result[12 + tonic] =
                profile_correlation(&feature, feature_mean, feature_energy, &profiles[1][tonic]);
        }
        return result;
    }
    let profile_pairs = [(0, 1, 0.35), (2, 3, 0.30), (4, 5, 0.25), (6, 7, 0.10)];
    for tonic in 0..12 {
        for (major, minor, weight) in profile_pairs {
            result[tonic] += profile_correlation(
                &feature,
                feature_mean,
                feature_energy,
                &profiles[major][tonic],
            ) * weight;
            result[12 + tonic] += profile_correlation(
                &feature,
                feature_mean,
                feature_energy,
                &profiles[minor][tonic],
            ) * weight;
        }
    }
    result
}

fn blend_profiles(chroma: &[f64; 12], hpcp: &[f64; 12], treble: &[f64; 12]) -> [f64; 12] {
    let mut feature = [0.0; 12];
    for (pitch, value) in feature.iter_mut().enumerate() {
        *value = 0.65 * chroma[pitch] + 0.25 * hpcp[pitch] + 0.10 * treble[pitch];
    }
    normalize_chroma_f64(&mut feature);
    feature
}

fn rotated_profiles() -> &'static [[RotatedProfile; 12]; 8] {
    static PROFILES: OnceLock<[[RotatedProfile; 12]; 8]> = OnceLock::new();
    PROFILES.get_or_init(|| {
        let base = [
            KS_MAJOR,
            KS_MINOR,
            SHAATH_MAJOR,
            SHAATH_MINOR,
            TEMPERLEY_MAJOR,
            TEMPERLEY_MINOR,
            DIATONIC_MAJOR,
            DIATONIC_MINOR,
        ];
        std::array::from_fn(|profile_index| {
            std::array::from_fn(|tonic| RotatedProfile::new(&base[profile_index], tonic))
        })
    })
}

fn profile_correlation(
    observed: &[f64; 12],
    observed_mean: f64,
    observed_energy: f64,
    profile: &RotatedProfile,
) -> f64 {
    let mut numerator = 0.0;
    for (pitch, &value) in observed.iter().enumerate() {
        let left = value - observed_mean;
        numerator += left * (profile.values[pitch] - profile.mean);
    }
    numerator / (observed_energy * profile.energy).sqrt().max(1.0e-10)
}

fn diatonic_scores(chroma: &[f64; 12]) -> [f64; 24] {
    let total = chroma.iter().sum::<f64>().max(1.0e-8);
    let mut scores = [0.0; 24];
    for tonic in 0..12 {
        let mut inside = 0.0;
        let mut coverage = 0.0;
        for interval in MAJOR_SCALE {
            let value = chroma[(tonic + interval) % 12];
            inside += value;
            coverage += f64::from(value > 0.035);
        }
        scores[tonic] = inside / total - 0.55 * (1.0 - inside / total) + 0.10 * coverage / 7.0;
        let mut minor_inside = 0.0;
        let mut minor_coverage = 0.0;
        for interval in MINOR_SCALE {
            let value = chroma[(tonic + interval) % 12];
            minor_inside += value;
            minor_coverage += f64::from(value > 0.035);
        }
        let raised_leading = chroma[(tonic + 11) % 12];
        minor_inside += 0.45 * raised_leading;
        minor_coverage += f64::from(raised_leading > 0.035) * 0.45;
        let minor_concentration = (minor_inside / total).clamp(0.0, 1.0);
        scores[12 + tonic] =
            minor_concentration - 0.55 * (1.0 - minor_concentration) + 0.10 * minor_coverage / 7.0;
    }
    scores
}

fn chord_scores(events: &[ChordEvent]) -> [f64; 24] {
    let mut result = [0.0; 24];
    let mut weight_sum = 0.0;
    for event in events {
        let weight = f64::from(event.confidence).max(0.0) * chord_duration_weight(event);
        if weight <= 0.0 {
            continue;
        }
        for (hypothesis, score) in result.iter_mut().enumerate() {
            let minor = hypothesis >= 12;
            let tonic = if minor { hypothesis - 12 } else { hypothesis };
            let evidence = event
                .candidates
                .iter()
                .map(|candidate| {
                    f64::from(candidate.likelihood)
                        * chord_fit_candidate(tonic, minor, candidate, event.bass_root)
                })
                .sum::<f64>();
            *score += weight * evidence;
        }
        weight_sum += weight;
    }
    if weight_sum > 0.0 {
        for score in &mut result {
            *score /= weight_sum;
        }
    }
    result
}

fn progression_scores(events: &[ChordEvent]) -> [f64; 24] {
    let mut result = [0.0; 24];
    let mut weight_sum = 0.0;
    for pair in events.windows(2) {
        if pair[0].candidates[0].root == pair[1].candidates[0].root
            && pair[0].candidates[1].root == pair[1].candidates[1].root
        {
            continue;
        }
        let confidence = f64::from(pair[0].confidence.min(pair[1].confidence))
            * (chord_duration_weight(&pair[0]) * chord_duration_weight(&pair[1])).sqrt();
        if confidence <= 0.0 {
            continue;
        }
        for (hypothesis, score) in result.iter_mut().enumerate() {
            let minor = hypothesis >= 12;
            let tonic = if minor { hypothesis - 12 } else { hypothesis };
            *score += confidence * transition_fit(tonic, minor, &pair[0], &pair[1]);
        }
        weight_sum += confidence;
    }
    if weight_sum > 0.0 {
        for score in &mut result {
            *score /= weight_sum;
        }
    }
    result
}

fn chord_duration_weight(event: &ChordEvent) -> f64 {
    f64::from(event.duration_seconds.max(0.0))
        .sqrt()
        .clamp(0.35, 1.35)
}

fn chord_fit_candidate(tonic: usize, minor: bool, chord: &ChordCandidate, bass_root: u8) -> f64 {
    let scale = if minor { MINOR_SCALE } else { MAJOR_SCALE };
    let tonic = if minor { (tonic + 12) % 12 } else { tonic };
    let degree = (chord.root as usize + 12 - tonic) % 12;
    let degree_index = scale.iter().position(|interval| *interval == degree);
    let mut in_scale = 0.0;
    for interval in CHORD_INTERVALS[chord.quality as usize] {
        let pitch = (chord.root as usize + interval) % 12;
        if scale
            .iter()
            .any(|scale_tone| (tonic + scale_tone) % 12 == pitch)
        {
            in_scale += 1.0;
        }
    }
    let note_fit = in_scale / CHORD_INTERVALS[chord.quality as usize].len() as f64;
    let mut score = 0.50 * note_fit + if degree_index.is_some() { 0.20 } else { 0.0 };
    if let Some(degree_index) = degree_index {
        let expected = if minor {
            MINOR_TRIADS[degree_index]
        } else {
            MAJOR_TRIADS[degree_index]
        };
        let triad_quality = match chord.quality {
            0 | 6 | 7 | 9 => 0,
            1 | 8 => 1,
            2 => 2,
            3 => 3,
            4 | 5 => expected,
            _ => 6,
        };
        if triad_quality == expected {
            score += 0.30;
        } else if minor && degree_index == 4 && chord.quality == 0 {
            score += 0.27;
        } else if matches!(chord.quality, 4 | 5 | 9 | 10) {
            score += 0.17;
        } else if chord.quality == 6 && degree_index == 4 {
            score += 0.26;
        } else {
            score += 0.05;
        }
        if bass_root == chord.root {
            score += 0.04;
        }
    }
    score.clamp(0.0, 1.0)
}

fn transition_fit(tonic: usize, minor: bool, from: &ChordEvent, to: &ChordEvent) -> f64 {
    let mut total_score = 0.0;
    let mut total_weight = 0.0;
    for from_candidate in from.candidates {
        for to_candidate in to.candidates {
            let weight = f64::from(from_candidate.likelihood * to_candidate.likelihood);
            if weight <= 0.0 {
                continue;
            }
            total_score += weight
                * transition_fit_candidates(
                    tonic,
                    minor,
                    &from_candidate,
                    &to_candidate,
                    from.bass_root,
                    to.bass_root,
                );
            total_weight += weight;
        }
    }
    if total_weight > 0.0 {
        total_score / total_weight
    } else {
        0.0
    }
}

fn transition_fit_candidates(
    tonic: usize,
    minor: bool,
    from: &ChordCandidate,
    to: &ChordCandidate,
    from_bass: u8,
    to_bass: u8,
) -> f64 {
    let from_fit = chord_fit_candidate(tonic, minor, from, from_bass);
    let to_fit = chord_fit_candidate(tonic, minor, to, to_bass);
    let from_interval = (from.root as usize + 12 - tonic) % 12;
    let to_interval = (to.root as usize + 12 - tonic) % 12;
    let function = if minor {
        match (from_interval, to_interval) {
            (7, 0) => 0.35,
            (5, 7) => 0.22,
            (8, 3) => 0.16,
            (3, 10) => 0.12,
            (10, 0) => 0.20,
            (0, 5) => 0.10,
            _ => 0.0,
        }
    } else {
        match (from_interval, to_interval) {
            (7, 0) => 0.35,
            (5, 0) => 0.25,
            (2, 7) => 0.22,
            (7, 9) => 0.20,
            (9, 5) => 0.15,
            (0, 7) => 0.10,
            _ => 0.0,
        }
    };
    0.45 * (from_fit + to_fit) + function
}

fn bass_scores(bass: &[f64; 12]) -> [f64; 24] {
    let total = bass.iter().sum::<f64>().max(1.0e-8);
    let mut result = [0.0; 24];
    for tonic in 0..12 {
        let major_inside = MAJOR_SCALE
            .iter()
            .map(|interval| bass[(tonic + interval) % 12])
            .sum::<f64>();
        result[tonic] = major_inside / total - 0.4 * (1.0 - major_inside / total);
        let minor_inside = MINOR_SCALE
            .iter()
            .map(|interval| bass[(tonic + interval) % 12])
            .sum::<f64>()
            + 0.35 * bass[(tonic + 11) % 12];
        result[12 + tonic] = minor_inside / total - 0.4 * (1.0 - minor_inside / total);
    }
    result
}

fn temporal_scores(
    frames: &[&TonalFrame],
    frame_weights: &[f64],
    use_multiple_profiles: bool,
) -> ([f64; 24], f64) {
    if frames.len() < 3 {
        return ([0.5; 24], 0.0);
    }
    let block = (frames.len() / 3).max(1);
    let mut result = [0.0; 24];
    let mut active_blocks = 0;
    for block_index in 0..3 {
        let start = block_index * block;
        let end = if block_index == 2 {
            frames.len()
        } else {
            (start + block).min(frames.len())
        };
        if start >= end {
            continue;
        }
        let mut chroma = [0.0; 12];
        let mut weight_sum = 0.0;
        for index in start..end {
            let weight = frame_weights[index];
            weight_sum += weight;
            for (pitch, value) in chroma.iter_mut().enumerate() {
                *value += f64::from(frames[index].chroma[pitch]) * weight;
            }
        }
        if weight_sum <= 1.0e-8 {
            continue;
        }
        normalize_chroma_f64(&mut chroma);
        let profile = multi_profile(&chroma, &chroma, &chroma, use_multiple_profiles);
        for (score, profile_score) in result.iter_mut().zip(profile) {
            *score += profile_score;
        }
        active_blocks += 1;
    }
    if active_blocks == 0 {
        return ([0.5; 24], 0.0);
    }
    for score in &mut result {
        *score /= active_blocks as f64;
    }
    let max = result.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min = result.iter().copied().fold(f64::INFINITY, f64::min);
    let reliability = (active_blocks as f64 / 3.0) * (max - min).clamp(0.0, 1.0);
    (result, reliability)
}

fn frame_consistency(frames: &[&TonalFrame], weights: &[f64], mean: &[f64; 12]) -> f64 {
    let mut agreement = 0.0;
    let mut total = 0.0;
    for (frame, weight) in frames.iter().zip(weights) {
        if *weight <= 0.0 {
            continue;
        }
        let mut dot = 0.0;
        let mut left = 0.0;
        let mut right = 0.0;
        for (pitch, mean_value) in mean.iter().enumerate() {
            let value = f64::from(frame.chroma[pitch]);
            dot += value * mean_value;
            left += value * value;
            right += mean_value * mean_value;
        }
        agreement += weight * dot / (left * right).sqrt().max(1.0e-8);
        total += weight;
    }
    if total > 0.0 {
        agreement / total
    } else {
        0.0
    }
}

fn bounded_evidence<const N: usize>(scores: &[f64; N], center: f64, spread: f64) -> [f64; N] {
    std::array::from_fn(|index| {
        (0.5 + (scores[index] - center) / (2.0 * spread.max(1.0e-6))).clamp(0.0, 1.0)
    })
}

fn collapse_modes(hypotheses: &[f64; 24]) -> [f64; 12] {
    std::array::from_fn(|key| {
        let major = hypotheses[key];
        let minor = hypotheses[12 + (key + 9) % 12];
        let maximum = major.max(minor);
        maximum + (((major - maximum) * 8.0).exp() + ((minor - maximum) * 8.0).exp()).ln() / 8.0
            - 2.0f64.ln() / 8.0
    })
}

fn normalize_chroma_f64(values: &mut [f64; 12]) {
    let sum = values.iter().sum::<f64>();
    if sum > 1.0e-12 {
        for value in values {
            *value /= sum;
        }
    }
}

fn aggregate_scores(windows: &[LocalWindow]) -> [f64; 12] {
    let mut result = [0.0; 12];
    let mut weight_sum = 0.0;
    let boundaries = window_boundaries(windows);
    for (index, window) in windows.iter().enumerate() {
        let width = boundaries[index + 1].saturating_sub(boundaries[index]) as f64;
        let weight = window.reliability * width.max(1.0).sqrt();
        for (score, local_score) in result.iter_mut().zip(window.scores) {
            *score += local_score * weight;
        }
        weight_sum += weight;
    }
    if weight_sum > 0.0 {
        for score in &mut result {
            *score /= weight_sum;
        }
    } else {
        result.fill(0.5);
    }
    result
}

fn candidate_list(scores: &[f64; 12], maximum: usize) -> Vec<MusicalKeyCandidate> {
    let ordered = rank(scores);
    let maximum_score = scores[ordered[0]];
    let exponentials = ordered
        .iter()
        .map(|index| ((scores[*index] - maximum_score) * 6.0).exp())
        .collect::<Vec<_>>();
    let total = exponentials.iter().sum::<f64>().max(1.0e-12);
    ordered
        .into_iter()
        .zip(exponentials)
        .take(maximum)
        .map(|(key, score)| MusicalKeyCandidate {
            key: MusicalKey::from_pitch_class(key),
            score: score / total,
        })
        .collect()
}

fn rank(scores: &[f64; 12]) -> [usize; 12] {
    let mut indices = std::array::from_fn(|index| index);
    indices.sort_by(|left, right| {
        scores[*right]
            .total_cmp(&scores[*left])
            .then_with(|| left.cmp(right))
    });
    indices
}

fn viterbi_states(windows: &[LocalWindow], detect_changes: bool) -> Vec<Option<usize>> {
    if !detect_changes || windows.len() <= 1 {
        return windows
            .iter()
            .map(|window| (window.reliability >= 0.12).then(|| rank(&window.scores)[0]))
            .collect();
    }
    const UNKNOWN: usize = 12;
    let mut dynamic = vec![[f64::NEG_INFINITY; 13]; windows.len()];
    let mut previous = vec![[UNKNOWN; 13]; windows.len()];
    for (state, score) in dynamic[0].iter_mut().enumerate() {
        *score = emission(&windows[0], state);
    }
    for frame in 1..windows.len() {
        let (before, current) = dynamic.split_at_mut(frame);
        let previous_row = &before[frame - 1];
        let current_row = &mut current[0];
        for (state, dynamic_state) in current_row.iter_mut().enumerate() {
            let emission_score = emission(&windows[frame], state);
            let mut best = f64::NEG_INFINITY;
            let mut best_previous = 0;
            for (old_state, previous_score) in previous_row.iter().enumerate() {
                let transition = if old_state == state {
                    0.0
                } else if old_state == UNKNOWN || state == UNKNOWN {
                    -0.30
                } else {
                    -0.55
                };
                let candidate = previous_score + transition + emission_score;
                if candidate > best {
                    best = candidate;
                    best_previous = old_state;
                }
            }
            *dynamic_state = best;
            previous[frame][state] = best_previous;
        }
    }
    let mut state = (0..13)
        .max_by(|left, right| {
            dynamic[windows.len() - 1][*left].total_cmp(&dynamic[windows.len() - 1][*right])
        })
        .unwrap_or(UNKNOWN);
    let mut path = vec![None; windows.len()];
    for frame in (0..windows.len()).rev() {
        path[frame] = (state < UNKNOWN).then_some(state);
        if frame > 0 {
            state = previous[frame][state];
        }
    }
    path
}

fn emission(window: &LocalWindow, state: usize) -> f64 {
    if state == 12 {
        return 0.12 - 0.35 * window.reliability;
    }
    (window.scores[state] - 0.5) * 4.0 * window.reliability + 0.12 * window.reliability
}

fn suppress_short_segments(states: &mut [Option<usize>], windows: &[LocalWindow], minimum: f64) {
    if states.len() < 2 {
        return;
    }
    let boundaries = window_boundaries(windows);
    for _ in 0..states.len() {
        let mut changed = false;
        let mut start = 0;
        while start < states.len() {
            let mut end = start + 1;
            while end < states.len() && states[end] == states[start] {
                end += 1;
            }
            let width = boundaries[end].saturating_sub(boundaries[start]) as f64;
            if states[start].is_some() && width < minimum {
                let assigned = states[start].unwrap_or_default();
                let assigned_score = mean_state_score(windows, start, end, assigned);
                let mut replacement = None;
                for neighbor in [
                    start.checked_sub(1).and_then(|index| states[index]),
                    states.get(end).copied().flatten(),
                ]
                .into_iter()
                .flatten()
                {
                    let score = mean_state_score(windows, start, end, neighbor);
                    if score > assigned_score + 0.025
                        && replacement
                            .map(|(_, current_score)| score > current_score)
                            .unwrap_or(true)
                    {
                        replacement = Some((neighbor, score));
                    }
                }
                if let Some((replacement, _)) = replacement {
                    states[start..end].fill(Some(replacement));
                    changed = true;
                }
            }
            start = end;
        }
        if !changed {
            break;
        }
    }
}

fn mean_state_score(windows: &[LocalWindow], start: usize, end: usize, state: usize) -> f64 {
    windows[start..end]
        .iter()
        .map(|window| window.scores[state] * window.reliability)
        .sum::<f64>()
        / windows[start..end]
            .iter()
            .map(|window| window.reliability)
            .sum::<f64>()
            .max(1.0e-8)
}

fn first_known_state(states: &[Option<usize>]) -> Option<usize> {
    states.iter().find_map(|state| *state)
}

fn last_known_state(states: &[Option<usize>]) -> Option<usize> {
    states.iter().rev().find_map(|state| *state)
}

fn independent_window_statistics(windows: &[LocalWindow], key: usize) -> (usize, f64) {
    let mut count = 0;
    let mut last_end = None;
    let mut support = 0.0;
    let mut total = 0.0;
    let mut local_consistency = 0.0;
    for window in windows {
        let is_independent = match last_end {
            Some(end) => window.start_sample >= end,
            None => true,
        };
        if is_independent {
            count += 1;
            last_end = Some(window.end_sample);
            let weight = window.reliability;
            total += weight;
            local_consistency += weight * window.consistency;
            if rank(&window.scores)[0] == key {
                support += weight;
            }
        }
    }
    let consistency = if total > 0.0 {
        0.7 * support / total + 0.3 * local_consistency / total
    } else {
        0.0
    };
    (count, consistency)
}

fn independent_evidence_strength(evidence: f64, independent_window_count: usize) -> f64 {
    let effective_count = independent_window_count.min(9) as f64;
    (1.0 - (-evidence.clamp(0.0, 1.0) * effective_count.sqrt()).exp()).clamp(0.0, 1.0)
}

fn harmonic_context_strength(events: &[ChordEvent]) -> f64 {
    let transitions = events
        .windows(2)
        .filter(|pair| {
            let left = pair[0].candidates[0];
            let right = pair[1].candidates[0];
            f64::from(pair[0].confidence.min(pair[1].confidence)) >= 0.04
                && (left.root != right.root || left.quality != right.quality)
        })
        .count();
    (transitions as f64 / 2.0).clamp(0.0, 1.0)
}

fn temporal_chroma_diversity(frames: &[TonalFrame]) -> f64 {
    if frames.len() < 4 {
        return 0.0;
    }
    let mut total_chroma = [0.0f64; 12];
    let mut total_weight = 0.0;
    let mut blocks = [[0.0f64; 12]; 4];
    let mut block_count = 0;
    for block_index in 0..4 {
        let start = block_index * frames.len() / 4;
        let end = (block_index + 1) * frames.len() / 4;
        let mut chroma = [0.0f64; 12];
        let mut weight_sum = 0.0;
        for frame in &frames[start..end] {
            let weight = f64::from(frame.spectral_reliability);
            weight_sum += weight;
            for (pitch, value) in chroma.iter_mut().enumerate() {
                *value += f64::from(frame.chroma[pitch]) * weight;
                total_chroma[pitch] += f64::from(frame.chroma[pitch]) * weight;
            }
        }
        if weight_sum > 1.0e-8 {
            normalize_chroma_f64(&mut chroma);
            blocks[block_count] = chroma;
            block_count += 1;
            total_weight += weight_sum;
        }
    }
    if block_count < 2 || total_weight <= 1.0e-8 {
        return 0.0;
    }
    normalize_chroma_f64(&mut total_chroma);
    let mean_distance = blocks[..block_count]
        .iter()
        .map(|chroma| {
            chroma
                .iter()
                .zip(total_chroma)
                .map(|(left, right)| (left - right).abs())
                .sum::<f64>()
                * 0.5
        })
        .sum::<f64>()
        / block_count as f64;
    ((mean_distance - 0.03) / 0.25).clamp(0.0, 1.0)
}

fn key_tonal_concentration(frames: &[TonalFrame], key: usize) -> f64 {
    let mut chroma = [0.0; 12];
    for frame in frames {
        let weight = f64::from(frame.spectral_reliability);
        for (pitch, value) in chroma.iter_mut().enumerate() {
            *value += f64::from(frame.chroma[pitch]) * weight;
        }
    }
    let total = chroma.iter().sum::<f64>();
    if total <= 1.0e-10 {
        return 0.0;
    }
    let major_share = MAJOR_SCALE
        .iter()
        .map(|interval| chroma[(key + interval) % 12])
        .sum::<f64>()
        / total;
    let minor_tonic = (key + 9) % 12;
    let minor_share = MINOR_SCALE
        .iter()
        .map(|interval| chroma[(minor_tonic + interval) % 12])
        .sum::<f64>()
        / total;
    (((major_share.max(minor_share)) - 7.0 / 12.0) / (5.0 / 12.0)).clamp(0.0, 1.0)
}

fn build_segments(
    windows: &[LocalWindow],
    states: &[Option<usize>],
    original_rate: u32,
    analysis_rate: u32,
    original_len: usize,
    recording_samples: usize,
) -> Vec<MusicalKeySegment> {
    if windows.is_empty() {
        return Vec::new();
    }
    let boundaries = window_boundaries(windows);
    let mut boundaries = boundaries;
    if let Some(last) = boundaries.last_mut() {
        *last = recording_samples;
    }
    let mut result = Vec::new();
    let mut start = 0;
    while start < states.len() {
        let mut end = start + 1;
        while end < states.len() && states[end] == states[start] {
            end += 1;
        }
        if let Some(key) = states[start] {
            let start_internal = boundaries[start];
            let end_internal = boundaries[end].min(recording_samples);
            let start_sample =
                scale_sample(start_internal, original_rate, analysis_rate, original_len);
            let end_sample = scale_sample(end_internal, original_rate, analysis_rate, original_len);
            let mean_reliability = windows[start..end]
                .iter()
                .map(|window| window.reliability)
                .sum::<f64>()
                / (end - start) as f64;
            let mut assigned_evidence = 0.0;
            let mut assigned_margin = 0.0;
            let mut local_stability = 0.0;
            for window in &windows[start..end] {
                let competing = window
                    .scores
                    .iter()
                    .enumerate()
                    .filter(|(candidate, _)| *candidate != key)
                    .map(|(_, score)| *score)
                    .fold(f64::NEG_INFINITY, f64::max);
                assigned_evidence += window.scores[key];
                assigned_margin += window.scores[key] - competing;
                local_stability += window.consistency;
            }
            let segment_len = (end - start) as f64;
            let evidence_strength = ((assigned_evidence / segment_len - 0.5) * 2.0).clamp(0.0, 1.0);
            let margin_strength = ((assigned_margin / segment_len) * 6.0).clamp(0.0, 1.0);
            let stability = (local_stability / segment_len).clamp(0.0, 1.0);
            result.push(MusicalKeySegment {
                start_sample: start_sample as u64,
                end_sample: end_sample.max(start_sample + 1).min(original_len) as u64,
                key: MusicalKey::from_pitch_class(key),
                confidence: (mean_reliability
                    * (0.25 + 0.75 * evidence_strength)
                    * (0.20 + 0.80 * margin_strength)
                    * (0.65 + 0.35 * stability))
                    .clamp(0.0, 1.0),
            });
        }
        start = end;
    }
    result
}

fn window_boundaries(windows: &[LocalWindow]) -> Vec<usize> {
    if windows.is_empty() {
        return vec![0];
    }
    let mut boundaries = Vec::with_capacity(windows.len() + 1);
    boundaries.push(windows[0].start_sample);
    for pair in windows.windows(2) {
        let left_center = (pair[0].start_sample + pair[0].end_sample) / 2;
        let right_center = (pair[1].start_sample + pair[1].end_sample) / 2;
        boundaries.push((left_center + right_center) / 2);
    }
    boundaries.push(windows.last().map(|window| window.end_sample).unwrap_or(0));
    boundaries
}

fn scale_sample(
    sample: usize,
    original_rate: u32,
    analysis_rate: u32,
    original_len: usize,
) -> usize {
    ((sample as u128 * u128::from(original_rate) + u128::from(analysis_rate) / 2)
        / u128::from(analysis_rate))
    .min(original_len as u128) as usize
}

fn empty_scoring_result() -> ScoringResult {
    ScoringResult {
        key: None,
        confidence: None,
        alternative_key: None,
        candidates: Vec::new(),
        initial_key: None,
        final_key: None,
        tonal_consistency: 0.0,
        harmonicity: 0.0,
        key_segments: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_sample_rate_and_config() {
        let config = DetectMusicalKeyConfig::default();
        assert!(matches!(
            MusicalKeyStreamAnalyzer::new(7_999, &config),
            Err(DetectMusicalKeyError::InvalidSampleRate)
        ));
        let invalid = DetectMusicalKeyConfig {
            hop_ms: f64::NAN,
            ..config
        };
        assert!(matches!(
            MusicalKeyStreamAnalyzer::new(8_000, &invalid),
            Err(DetectMusicalKeyError::InvalidAnalysisConfig)
        ));
    }

    #[test]
    fn silence_returns_no_key() {
        let mut analyzer =
            MusicalKeyStreamAnalyzer::new(8_000, &DetectMusicalKeyConfig::default()).unwrap();
        analyzer.process_chunk(&[0.0; 8_000]).unwrap();
        let result = analyzer.finalize().unwrap();
        assert_eq!(result.key, None);
        assert!(result.candidates.is_empty());
        assert!(result.key_segments.is_empty());
    }

    #[test]
    fn rejects_invalid_samples_and_short_streams() {
        let config = DetectMusicalKeyConfig::default();
        let mut analyzer = MusicalKeyStreamAnalyzer::new(8_000, &config).unwrap();
        assert_eq!(
            analyzer.process_chunk(&[0.0, f32::NAN]),
            Err(DetectMusicalKeyError::InvalidAudio)
        );
        let mut short = MusicalKeyStreamAnalyzer::new(8_000, &config).unwrap();
        short.process_chunk(&vec![0.0; 7_999]).unwrap();
        assert_eq!(
            short.finalize().unwrap_err(),
            DetectMusicalKeyError::InsufficientAudio
        );
    }

    #[test]
    fn resampling_preserves_length_across_partial_and_exact_chunks() {
        for input_len in [4_095usize, 4_096, 8_192, 8_193] {
            let input = (0..input_len)
                .map(|index| {
                    if index == 0 || index + 1 == input_len {
                        1.0
                    } else {
                        (std::f32::consts::TAU * 440.0 * index as f32 / 44_100.0).sin() * 0.1
                    }
                })
                .collect::<Vec<_>>();
            let expected_len = input_len.div_ceil(2);
            let mut resampler = StreamingResampler::new(44_100, 22_050).unwrap();
            let mut output = Vec::new();
            for (index, sample) in input.into_iter().enumerate() {
                output.extend(resampler.push_sample(sample, index + 1).unwrap());
            }
            output.extend(resampler.finalize(expected_len).unwrap());
            let edge_rms = |samples: &[f32]| {
                (samples.iter().map(|value| value * value).sum::<f32>() / samples.len() as f32)
                    .sqrt()
            };
            assert_eq!(output.len(), expected_len);
            assert!(edge_rms(&output[..128]) > 0.02);
            assert!(edge_rms(&output[expected_len - 128..]) > 0.02);
        }
    }

    #[test]
    fn tuning_estimation_uses_evenly_distributed_bounded_frames() {
        let short = tuning_frame_indices(12);
        assert_eq!(short, (0..12).collect::<Vec<_>>());

        let long = tuning_frame_indices(10_000);
        assert_eq!(long.len(), 128);
        assert_eq!(long.first(), Some(&0));
        assert_eq!(long.last(), Some(&9_999));
        assert!(long.windows(2).all(|pair| pair[0] < pair[1]));
    }

    fn raw_chord_event(position: usize, root: u8, confidence: f32) -> ChordEvent {
        ChordEvent {
            sample_position: position,
            confidence,
            bass_root: root,
            candidates: [
                ChordCandidate {
                    root,
                    quality: 0,
                    likelihood: 1.0,
                },
                ChordCandidate::default(),
                ChordCandidate::default(),
            ],
            ..ChordEvent::default()
        }
    }

    fn note_position(midi: f64) -> f64 {
        bin_index(440.0 * 2.0_f64.powf((midi - 69.0) / 12.0))
    }

    fn spectral_peak(bin: usize, position: f64, width: f64) -> f32 {
        (-0.5 * ((bin as f64 - position) / width).powi(2)).exp() as f32
    }

    #[test]
    fn chroma_bins_are_centered_on_each_semitone() {
        for pitch_class in 0..12 {
            for detuning in [-0.55, -0.45, -0.25, 0.25, 0.45, 0.55] {
                let midi = 60.0 + pitch_class as f64 + detuning;
                let position = note_position(midi);
                let spectrum: [f32; SPECTRUM_BINS] =
                    std::array::from_fn(|bin| spectral_peak(bin, position, 1.0));
                let chroma = extract_hpcp(&spectrum, 0.0).0;
                let expected = midi.round() as usize % 12;

                assert!(chroma[expected] > 0.5, "MIDI {midi}: {chroma:?}");
            }
        }
    }

    #[test]
    fn tuning_correction_tracks_each_pitch_class_across_detuning_range() {
        for cents in [-40.0, -25.0, -10.0, 0.0, 10.0, 25.0, 40.0] {
            for pitch_class in 0..12 {
                let midi = 48.0 + pitch_class as f64 + cents / 100.0;
                let position = note_position(midi);
                let spectrum: [f32; SPECTRUM_BINS] =
                    std::array::from_fn(|bin| spectral_peak(bin, position, 1.0));
                let chroma = extract_hpcp(&spectrum, cents).0;
                let expected = pitch_class;

                assert!(
                    chroma[expected] > 0.5,
                    "pitch class {pitch_class}, tuning {cents}: {chroma:?}"
                );
            }
        }
    }

    #[test]
    fn nnls_templates_follow_the_estimated_tuning_reference() {
        for cents in [-40.0, -25.0, -10.0, 0.0, 10.0, 25.0, 40.0] {
            for pitch_class in 0..12 {
                let midi = 48 + pitch_class;
                let template = &build_dictionary(cents)[midi - MIDI_FIRST];
                let target =
                    bin_index(440.0 * 2.0_f64.powf((midi as f64 - 69.0 + cents / 100.0) / 12.0));
                let lower = target.floor() as usize;
                let fundamental = template
                    .iter()
                    .filter(|(bin, _)| *bin == lower || *bin == lower + 1)
                    .collect::<Vec<_>>();
                let total = fundamental.iter().map(|(_, value)| value).sum::<f32>();
                let centroid = fundamental
                    .iter()
                    .map(|(bin, value)| *bin as f64 * f64::from(*value))
                    .sum::<f64>()
                    / f64::from(total);

                assert!((centroid - target).abs() < 1.0e-4);
            }
        }
    }

    #[test]
    fn chord_candidate_insertion_keeps_the_best_three_in_order() {
        let mut top = [(0, 0, f32::NEG_INFINITY); 3];
        for candidate in [(0, 0, 10.0), (1, 0, 5.0), (2, 0, 8.0), (3, 0, 6.0)] {
            insert_chord_candidate(&mut top, candidate);
        }

        assert_eq!(top, [(0, 0, 10.0), (2, 0, 8.0), (3, 0, 6.0)]);
        insert_chord_candidate(&mut top, (4, 0, 8.0));
        assert_eq!(top, [(0, 0, 10.0), (2, 0, 8.0), (4, 0, 8.0)]);
    }

    #[test]
    fn chord_candidates_are_ranked_with_finite_normalized_likelihoods() {
        let mut chroma = [0.0; 12];
        chroma[0] = 1.0 / 3.0;
        chroma[4] = 1.0 / 3.0;
        chroma[7] = 1.0 / 3.0;
        let event = best_chord(&chroma, &[0.0; 12], 0);
        let likelihood_sum = event
            .candidates
            .iter()
            .map(|candidate| candidate.likelihood)
            .sum::<f32>();

        assert_eq!(event.candidates[0].root, 0);
        assert_eq!(event.candidates[0].quality, 0);
        assert!(event
            .candidates
            .windows(2)
            .all(|pair| pair[0].likelihood >= pair[1].likelihood));
        assert!(event
            .candidates
            .iter()
            .all(|candidate| candidate.likelihood.is_finite()));
        assert!((likelihood_sum - 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn chord_segmentation_preserves_transitions_faster_than_one_second() {
        let events = (0..12)
            .map(|index| raw_chord_event(index * 100, [0, 5, 7][index / 4], 0.8))
            .collect::<Vec<_>>();

        let compressed = compress_chord_events(&events, 1_000);

        assert_eq!(compressed.len(), 3);
        assert_eq!(
            compressed
                .iter()
                .map(|event| event.candidates[0].root)
                .collect::<Vec<_>>(),
            vec![0, 5, 7]
        );
        assert!(compressed
            .iter()
            .all(|event| (event.duration_seconds - 0.4).abs() < 1.0e-6));
    }

    #[test]
    fn chord_segmentation_smooths_weak_blips_and_keeps_strong_short_chords() {
        let weak_blip = (0..12)
            .map(|index| {
                if index == 5 {
                    raw_chord_event(index * 100, 5, 0.2)
                } else {
                    raw_chord_event(index * 100, 0, 0.8)
                }
            })
            .collect::<Vec<_>>();
        let smoothed = compress_chord_events(&weak_blip, 1_000);
        assert_eq!(smoothed.len(), 1);
        assert_eq!(smoothed[0].candidates[0].root, 0);

        let strong_short = (0..13)
            .map(|index| {
                if (5..7).contains(&index) {
                    raw_chord_event(index * 100, 5, 0.98)
                } else {
                    raw_chord_event(index * 100, 0, 0.8)
                }
            })
            .collect::<Vec<_>>();
        let retained = compress_chord_events(&strong_short, 1_000);
        assert_eq!(retained.len(), 3);
        assert_eq!(retained[1].candidates[0].root, 5);
        assert!(retained[1].duration_seconds < 0.25);
    }

    #[test]
    fn harmonic_separation_preserves_more_tone_evidence_through_whitening() {
        let tone_position = note_position(60.0);
        let transient_position = note_position(63.0);
        let tone: Vec<_> = (0..SPECTRUM_BINS)
            .map(|bin| spectral_peak(bin, tone_position, 1.0))
            .collect();
        let mixed: Vec<_> = tone
            .iter()
            .enumerate()
            .map(|(bin, &value)| value + 1.5 * spectral_peak(bin, transient_position, 3.0))
            .collect();
        let mut spectra = VecDeque::from(vec![tone; 5]);
        spectra[2] = mixed;

        let mut extractor = FeatureExtractor::new(false, 0.0, 0.65);
        let (unmasked, _) = extractor.frame(&spectra[2], &spectra, 0.0, 0, false, 0.0);
        let (masked, _) = extractor.frame(&spectra[2], &spectra, 0.0, 0, true, 0.0);

        assert!(masked.chroma[0] > unmasked.chroma[0] + 0.1);
        assert!(masked.chroma[3] < unmasked.chroma[3] - 0.1);
    }

    #[test]
    fn direct_spectral_features_retain_bass_and_treble_when_nnls_is_disabled() {
        let spectrum: Vec<_> = (0..SPECTRUM_BINS)
            .map(|bin| {
                spectral_peak(bin, note_position(43.0), 1.0)
                    + spectral_peak(bin, note_position(67.0), 1.0)
            })
            .collect();
        let spectra = VecDeque::from(vec![spectrum.clone(); 5]);
        let mut extractor = FeatureExtractor::new(false, 0.0, 0.65);
        let (frame, _) = extractor.frame(&spectrum, &spectra, 0.0, 0, false, 0.0);

        assert!(frame.bass_chroma[7] > 0.8);
        assert!(frame.treble_chroma[7] > 0.8);
    }

    #[test]
    fn relative_minor_hypothesis_collapses_to_its_major_key_class() {
        let mut hypotheses = [0.0; 24];
        hypotheses[12 + 9] = 0.9;
        hypotheses[0] = 0.2;

        let collapsed = collapse_modes(&hypotheses);

        assert!(collapsed[0] > 0.8);
        assert!(collapsed[0] < 0.9);
        assert!(collapsed[9] < 0.1);
    }

    #[test]
    fn minor_hypothesis_supports_raised_leading_tone_and_major_dominant() {
        let mut chroma = [0.0; 12];
        for pitch in [4, 6, 7, 9, 11, 0, 3] {
            chroma[pitch] = 1.0 / 7.0;
        }
        let diatonic = diatonic_scores(&chroma);
        let dominant = ChordCandidate {
            root: 11,
            quality: 0,
            likelihood: 1.0,
        };
        let dominant_seventh = ChordCandidate {
            quality: 6,
            ..dominant
        };

        assert!(diatonic[12 + 4] > diatonic[7]);
        assert!(chord_fit_candidate(4, true, &dominant, 11) > 0.75);
        assert!(chord_fit_candidate(4, true, &dominant_seventh, 11) > 0.75);
    }

    #[test]
    fn segment_confidence_uses_the_viterbi_assigned_key_evidence() {
        let mut contradictory_scores = [0.1; 12];
        contradictory_scores[0] = 0.9;
        let contradictory = LocalWindow {
            start_sample: 0,
            end_sample: 1_000,
            scores: contradictory_scores,
            reliability: 1.0,
            harmonicity: 1.0,
            consistency: 1.0,
        };
        let mut supported_scores = [0.1; 12];
        supported_scores[2] = 0.9;
        supported_scores[0] = 0.6;
        let supported = LocalWindow {
            scores: supported_scores,
            ..contradictory.clone()
        };
        let low =
            build_segments(&[contradictory], &[Some(2)], 1_000, 1_000, 1_000, 1_000)[0].confidence;
        let high =
            build_segments(&[supported], &[Some(2)], 1_000, 1_000, 1_000, 1_000)[0].confidence;

        assert!(low < 0.1);
        assert!(high > low);
    }

    #[test]
    fn independent_window_statistics_ignore_overlapping_windows() {
        let windows = [(0, 12), (2, 14), (4, 16), (12, 24), (14, 26), (24, 36)].map(
            |(start_sample, end_sample)| {
                let mut scores = [0.1; 12];
                scores[0] = if start_sample == 2 || start_sample == 4 || start_sample == 14 {
                    0.9
                } else {
                    0.8
                };
                if scores[0] == 0.9 {
                    scores[1] = 1.0;
                }
                LocalWindow {
                    start_sample,
                    end_sample,
                    scores,
                    reliability: 1.0,
                    harmonicity: 0.0,
                    consistency: 1.0,
                }
            },
        );

        let (count, consistency) = independent_window_statistics(&windows, 0);

        assert_eq!(count, 3);
        assert!((consistency - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn independent_evidence_strength_saturates_for_long_recordings() {
        assert_eq!(independent_evidence_strength(0.0, 9), 0.0);
        assert!(independent_evidence_strength(0.3, 4) > independent_evidence_strength(0.3, 1));
        assert_eq!(
            independent_evidence_strength(0.3, 9),
            independent_evidence_strength(0.3, 100)
        );
    }

    #[test]
    fn harmonic_context_requires_confident_chord_change() {
        let event = |root, quality, confidence| ChordEvent {
            confidence,
            candidates: [
                ChordCandidate {
                    root,
                    quality,
                    likelihood: 1.0,
                },
                ChordCandidate::default(),
                ChordCandidate::default(),
            ],
            ..ChordEvent::default()
        };
        let static_chord = [event(0, 0, 0.9), event(0, 0, 0.9)];
        let one_change = [event(0, 0, 0.9), event(7, 0, 0.9)];
        let two_changes = [event(0, 0, 0.9), event(7, 0, 0.9), event(5, 0, 0.9)];
        let uncertain_change = [event(0, 0, 0.02), event(7, 0, 0.9)];

        assert_eq!(harmonic_context_strength(&static_chord), 0.0);
        assert_eq!(harmonic_context_strength(&one_change), 0.5);
        assert_eq!(harmonic_context_strength(&two_changes), 1.0);
        assert_eq!(harmonic_context_strength(&uncertain_change), 0.0);
    }

    #[test]
    fn temporal_chroma_diversity_distinguishes_progressions_from_static_chords() {
        let static_frame = TonalFrame {
            chroma: std::array::from_fn(|pitch| {
                if [0, 4, 7].contains(&pitch) {
                    1.0 / 3.0
                } else {
                    0.0
                }
            }),
            spectral_reliability: 1.0,
            ..TonalFrame::default()
        };
        let static_chord = [static_frame; 8];
        let progression = [[0, 4, 7], [7, 11, 2], [5, 9, 0], [9, 0, 4]]
            .into_iter()
            .flat_map(|chord| {
                let chroma = std::array::from_fn(|pitch| {
                    if chord.contains(&pitch) {
                        1.0 / 3.0
                    } else {
                        0.0
                    }
                });
                [TonalFrame {
                    chroma,
                    spectral_reliability: 1.0,
                    ..TonalFrame::default()
                }; 2]
            })
            .collect::<Vec<_>>();

        assert_eq!(temporal_chroma_diversity(&static_chord), 0.0);
        assert!(temporal_chroma_diversity(&progression) > 0.2);
    }

    #[test]
    fn short_segments_with_strong_local_support_survive_suppression() {
        let mut left = [0.1; 12];
        left[0] = 0.8;
        let mut middle = [0.1; 12];
        middle[1] = 0.95;
        let windows = [
            LocalWindow {
                start_sample: 0,
                end_sample: 100,
                scores: left,
                reliability: 1.0,
                harmonicity: 1.0,
                consistency: 1.0,
            },
            LocalWindow {
                start_sample: 100,
                end_sample: 200,
                scores: middle,
                reliability: 1.0,
                harmonicity: 1.0,
                consistency: 1.0,
            },
            LocalWindow {
                start_sample: 200,
                end_sample: 300,
                scores: left,
                reliability: 1.0,
                harmonicity: 1.0,
                consistency: 1.0,
            },
        ];
        let mut states = [Some(0), Some(1), Some(0)];

        suppress_short_segments(&mut states, &windows, 200.0);

        assert_eq!(states, [Some(0), Some(1), Some(0)]);
    }

    #[test]
    fn chromatic_pitch_coverage_does_not_increase_key_confidence() {
        let chromatic = TonalFrame {
            chroma: [1.0 / 12.0; 12],
            spectral_reliability: 1.0,
            ..TonalFrame::default()
        };
        let mut diatonic_chroma = [0.0; 12];
        for interval in MAJOR_SCALE {
            diatonic_chroma[interval] = 1.0 / 7.0;
        }
        let diatonic = TonalFrame {
            chroma: diatonic_chroma.map(|value| value as f32),
            spectral_reliability: 1.0,
            ..TonalFrame::default()
        };

        assert_eq!(key_tonal_concentration(&[chromatic], 0), 0.0);
        assert!(key_tonal_concentration(&[diatonic], 0) > 0.99);
    }

    #[test]
    fn progression_rewards_tonic_relative_semitone_intervals() {
        let major = [
            (7, 0, 0.35),
            (5, 0, 0.25),
            (2, 7, 0.22),
            (7, 9, 0.20),
            (9, 5, 0.15),
            (0, 7, 0.10),
            (4, 0, 0.0),
        ];
        let minor = [
            (7, 0, 0.35),
            (5, 7, 0.22),
            (8, 3, 0.16),
            (3, 10, 0.12),
            (10, 0, 0.20),
            (0, 5, 0.10),
            (4, 0, 0.0),
        ];

        for tonic in 0..12 {
            for (minor, transitions) in [(false, major), (true, minor)] {
                for (from, to, expected_bonus) in transitions {
                    let from_chord = ChordCandidate {
                        root: ((tonic + from) % 12) as u8,
                        ..ChordCandidate::default()
                    };
                    let to_chord = ChordCandidate {
                        root: ((tonic + to) % 12) as u8,
                        quality: u8::from(minor),
                        ..ChordCandidate::default()
                    };
                    let chord_fit = chord_fit_candidate(tonic, minor, &from_chord, from_chord.root)
                        + chord_fit_candidate(tonic, minor, &to_chord, to_chord.root);
                    let score = transition_fit_candidates(
                        tonic,
                        minor,
                        &from_chord,
                        &to_chord,
                        from_chord.root,
                        to_chord.root,
                    );
                    let bonus = score - 0.45 * chord_fit;

                    assert!(
                        (bonus - expected_bonus).abs() < 1e-10,
                        "tonic={tonic}, minor={minor}, {from}->{to}: expected {expected_bonus}, got {bonus}"
                    );
                }
            }
        }
    }
}
