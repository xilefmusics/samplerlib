use std::collections::VecDeque;

use super::spectrum::{bin_frequency, bin_index, interpolate_log_peak, pitch_bin, SPECTRUM_BINS};
use super::types::{ChordCandidate, ChordEvent, TonalFrame, TuningEstimate};

const MIDI_FIRST: usize = 24;
const MIDI_LAST: usize = 96;
const NNLS_PASSES: usize = 7;

#[derive(Clone, Copy, Default)]
struct SpectralPeak {
    frequency: f64,
    magnitude: f32,
}

pub fn add_tuning_evidence(spectrum: &[f32], histogram: &mut [f64; 100]) {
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

pub fn estimate_tuning(histogram: &[f64; 100]) -> TuningEstimate {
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

pub fn wrap_cents(cents: f64) -> f64 {
    (cents + 50.0).rem_euclid(100.0) - 50.0
}

pub fn compress_chord_events(events: &[ChordEvent], samples_per_second: usize) -> Vec<ChordEvent> {
    if events.is_empty() || samples_per_second == 0 {
        return Vec::new();
    }
    let bucket_count = events
        .last()
        .map(|event| event.sample_position / samples_per_second + 1)
        .unwrap_or(0);
    let mut compressed = Vec::with_capacity(bucket_count);
    for bucket in 0..bucket_count {
        let start = bucket * samples_per_second;
        let end = start.saturating_add(samples_per_second);
        let mut votes = [[0.0f32; 11]; 12];
        let mut bass_votes = [0.0f32; 12];
        let mut total = 0.0f32;
        let mut confidence_sum = 0.0f32;
        let mut count = 0usize;
        for event in events
            .iter()
            .filter(|event| event.sample_position >= start && event.sample_position < end)
        {
            let weight = event.confidence.max(0.0);
            if weight < 0.025 {
                continue;
            }
            for candidate in event.candidates {
                if candidate.likelihood > 0.0 {
                    votes[candidate.root as usize][candidate.quality as usize] +=
                        weight * candidate.likelihood;
                }
            }
            bass_votes[event.bass_root as usize] += weight;
            total += weight;
            confidence_sum += weight;
            count += 1;
        }
        if total <= 1.0e-8 || count == 0 {
            continue;
        }
        let mut top = [(0usize, 0usize, 0.0f32); 3];
        for (root, qualities) in votes.iter().enumerate() {
            for (quality, score) in qualities.iter().enumerate() {
                if *score > top[0].2 {
                    top[2] = top[1];
                    top[1] = top[0];
                    top[0] = (root, quality, *score);
                } else if *score > top[1].2 {
                    top[2] = top[1];
                    top[1] = (root, quality, *score);
                } else if *score > top[2].2 {
                    top[2] = (root, quality, *score);
                }
            }
        }
        let bass_root = bass_votes
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(root, _)| root)
            .unwrap_or(top[0].0);
        let purity = top[0].2 / total;
        let average_confidence = confidence_sum / count as f32;
        let confidence = (average_confidence * (0.4 + 0.6 * purity)).clamp(0.0, 1.0);
        let candidate_total = top.iter().map(|candidate| candidate.2).sum::<f32>();
        let candidates = if candidate_total > 0.0 {
            top.map(|(root, quality, score)| ChordCandidate {
                root: root as u8,
                quality: quality as u8,
                likelihood: score / candidate_total,
            })
        } else {
            [ChordCandidate::default(); 3]
        };
        if confidence >= 0.04 {
            compressed.push(ChordEvent {
                sample_position: start.saturating_add(samples_per_second / 2),
                confidence,
                bass_root: bass_root as u8,
                candidates,
            });
        }
    }
    compressed
}

pub struct FeatureExtractor {
    dictionary: Vec<Vec<(usize, f32)>>,
    gram: Vec<Vec<f32>>,
    activations: Vec<f32>,
    correlations: Vec<f32>,
    reconstruction: Vec<f32>,
    whitening_input: Vec<f32>,
    whitened: Vec<f32>,
    scratch_chroma: [f32; 12],
    scratch_bass: [f32; 12],
    scratch_treble: [f32; 12],
    nnls_enabled: bool,
}

impl FeatureExtractor {
    pub fn new(nnls_enabled: bool) -> Self {
        let dictionary = build_dictionary();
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
            reconstruction: vec![0.0; SPECTRUM_BINS],
            whitening_input: vec![0.0; SPECTRUM_BINS],
            whitened: vec![0.0; SPECTRUM_BINS],
            scratch_chroma: [0.0; 12],
            scratch_bass: [0.0; 12],
            scratch_treble: [0.0; 12],
            dictionary,
            gram,
            nnls_enabled,
        }
    }

    pub fn reset_warm_start(&mut self) {
        self.activations.fill(0.0);
    }

    pub fn frame(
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
        let hpcp = extract_hpcp(&self.whitened, tuning_cents);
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
        normalize_12(&mut chroma);
        let (bass_chroma, treble_chroma) = if self.nnls_enabled {
            self.activation_octaves();
            let mut bass = self.scratch_bass;
            let mut treble = self.scratch_treble;
            normalize_12(&mut bass);
            normalize_12(&mut treble);
            (bass, treble)
        } else {
            ([0.0; 12], [0.0; 12])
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
        for (index, output) in self.whitened.iter_mut().enumerate() {
            let low = index.saturating_sub(10);
            let high = (index + 10).min(SPECTRUM_BINS - 1);
            let local = input[low..=high].iter().sum::<f32>() / (high - low + 1) as f32;
            *output = (input[index] / local.max(floor)).clamp(0.0, 5.0);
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
        for _ in 0..NNLS_PASSES {
            for note in 0..self.activations.len() {
                let explained = self.gram[note]
                    .iter()
                    .zip(&self.activations)
                    .map(|(gram, activation)| gram * activation)
                    .sum::<f32>();
                let diagonal = self.gram[note][note].max(1.0e-6);
                let next = (self.activations[note]
                    + (self.correlations[note] - explained - regularization) / diagonal)
                    .max(0.0);
                self.activations[note] = next;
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
        normalize_12(&mut chroma);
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

fn build_dictionary() -> Vec<Vec<(usize, f32)>> {
    let mut dictionary = Vec::with_capacity(MIDI_LAST - MIDI_FIRST + 1);
    for midi in MIDI_FIRST..=MIDI_LAST {
        let fundamental = 440.0 * 2.0_f64.powf((midi as f64 - 69.0) / 12.0);
        let mut dense = vec![0.0f32; SPECTRUM_BINS];
        for harmonic in 1..=20 {
            let frequency = fundamental * harmonic as f64;
            if frequency > 5_000.0 {
                break;
            }
            if frequency < 30.0 {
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

fn extract_hpcp(spectrum: &[f32], tuning_cents: f64) -> [f32; 12] {
    let mut high_resolution = [0.0f32; 36];
    if spectrum.len() < 5 {
        return [0.0; 12];
    }
    let maximum = spectrum.iter().copied().fold(0.0f32, f32::max);
    if maximum <= 1.0e-8 {
        return [0.0; 12];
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
    }
    let mut chroma = [0.0f32; 12];
    for pitch in 0..12 {
        chroma[pitch] = high_resolution[pitch * 3..pitch * 3 + 3].iter().sum();
    }
    normalize_12(&mut chroma);
    chroma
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
            if score > top[1].2 {
                top[2] = top[1];
                top[1] = top[0];
                top[0] = (root as u8, quality as u8, score);
            } else if score > top[2].2 {
                top[2] = (root as u8, quality as u8, score);
            }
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
        confidence,
        bass_root,
        candidates,
    }
}

fn normalize_12(values: &mut [f32; 12]) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
                let chroma = extract_hpcp(&spectrum, 0.0);
                let expected = midi.round() as usize % 12;

                assert!(chroma[expected] > 0.5, "MIDI {midi}: {chroma:?}");
            }
        }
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

        let mut extractor = FeatureExtractor::new(false);
        let (unmasked, _) = extractor.frame(&spectra[2], &spectra, 0.0, 0, false, 0.0);
        let (masked, _) = extractor.frame(&spectra[2], &spectra, 0.0, 0, true, 0.0);

        assert!(masked.chroma[0] > unmasked.chroma[0] + 0.1);
        assert!(masked.chroma[3] < unmasked.chroma[3] - 0.1);
    }
}
