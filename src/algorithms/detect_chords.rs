use std::collections::VecDeque;
use std::fmt;

const MIDI_MIN: usize = 23;
const MIDI_MAX: usize = 96;
const BASS_MIDI_MAX: usize = 52;
const NOTE_COUNT: usize = MIDI_MAX - MIDI_MIN + 1;
const DEFAULT_BASS_WEIGHT: f32 = 1.35;
const EMISSION_SCALE: f64 = 3.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Chord {
    One,
    TwoMinor,
    ThreeMinor,
    Four,
    Five,
    SixMinor,
}

impl Chord {
    pub const ALL: [Self; 6] = [
        Self::One,
        Self::TwoMinor,
        Self::ThreeMinor,
        Self::Four,
        Self::Five,
        Self::SixMinor,
    ];

    pub const fn degree(self) -> u8 {
        match self {
            Self::One => 1,
            Self::TwoMinor => 2,
            Self::ThreeMinor => 3,
            Self::Four => 4,
            Self::Five => 5,
            Self::SixMinor => 6,
        }
    }

    pub const fn semitone_offset(self) -> u8 {
        match self {
            Self::One => 0,
            Self::TwoMinor => 2,
            Self::ThreeMinor => 4,
            Self::Four => 5,
            Self::Five => 7,
            Self::SixMinor => 9,
        }
    }

    pub const fn is_minor(self) -> bool {
        matches!(self, Self::TwoMinor | Self::ThreeMinor | Self::SixMinor)
    }

    pub const fn root(self, key: u8) -> u8 {
        (key + self.semitone_offset()) % 12
    }

    pub const fn intervals(self) -> [u8; 3] {
        if self.is_minor() {
            [0, 3, 7]
        } else {
            [0, 4, 7]
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::TwoMinor => "2m",
            Self::ThreeMinor => "3m",
            Self::Four => "4",
            Self::Five => "5",
            Self::SixMinor => "6m",
        }
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeatObservation {
    Chord,
    UncertainChord,
    Silence,
    NonHarmonic,
}

#[derive(Debug, Clone)]
pub struct BeatChord {
    pub beat_index: usize,
    pub start_sample: u64,
    pub end_sample: u64,
    pub chord: Option<Chord>,
    pub confidence: f32,
    pub acoustic_confidence: f32,
    pub alternative_chord: Option<Chord>,
    pub alternative_score: Option<f32>,
    pub is_chord_change: bool,
    pub is_uncertain: bool,
    pub observation: BeatObservation,
}

#[derive(Debug, Clone)]
pub struct ChordSegment {
    pub start_beat: usize,
    pub end_beat: usize,
    pub start_sample: u64,
    pub end_sample: u64,
    pub chord: Option<Chord>,
    pub confidence: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepetitionRefinementStats {
    pub eligible_source_beats: usize,
    pub eligible_source_passages: usize,
    pub supported_target_beats: usize,
    pub changed_labels: usize,
}

#[derive(Debug, Clone)]
pub struct DetectChordsResult {
    pub beats: Vec<BeatChord>,
    pub segments: Vec<ChordSegment>,
    pub confidence: f32,
    pub tuning_offset_cents: f32,
    pub tuning_confidence: f32,
    pub pre_beat_samples: u64,
    pub repetition_refinement: Option<RepetitionRefinementStats>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectChordsConfig {
    pub analysis_sample_rate: u32,
    pub frame_hop_ms: f32,
    pub tuning_correction: bool,
    pub tuning_offset_cents: Option<f32>,
    pub harmonic_separation: bool,
    pub harmonic_separation_strength: f32,
    pub nnls_enabled: bool,
    pub nnls_lambda: f32,
    pub nnls_iterations: usize,
    pub spectral_whitening_strength: f32,
    pub bass_weight: f32,
    pub duration_prior_strength: f32,
    pub transition_prior_strength: f32,
    pub boundary_evidence_strength: f32,
    pub beats_per_bar: u8,
    pub downbeat_position: u8,
    pub downbeat_prior_strength: f32,
    pub repetition_refinement: bool,
    pub minimum_confidence: f32,
    pub maximum_duration_beats: usize,
    pub maximum_computational_effort: usize,
}

impl Default for DetectChordsConfig {
    fn default() -> Self {
        Self {
            analysis_sample_rate: 22_050,
            frame_hop_ms: 50.0,
            tuning_correction: true,
            tuning_offset_cents: None,
            harmonic_separation: true,
            harmonic_separation_strength: 0.25,
            nnls_enabled: true,
            nnls_lambda: 0.015,
            nnls_iterations: 4,
            spectral_whitening_strength: 0.65,
            bass_weight: DEFAULT_BASS_WEIGHT,
            duration_prior_strength: 0.16,
            transition_prior_strength: 0.6,
            boundary_evidence_strength: 0.3,
            beats_per_bar: 4,
            downbeat_position: 0,
            downbeat_prior_strength: 0.0,
            repetition_refinement: false,
            minimum_confidence: 0.18,
            maximum_duration_beats: 16,
            maximum_computational_effort: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectChordsError {
    InvalidSampleRate,
    InvalidConfiguration,
    InvalidKey,
    InvalidBpm,
    InvalidBeatOffset,
    InvalidAudio,
    InsufficientAudio,
    SampleCountOverflow,
    AllocationFailed,
    AnalysisFailed,
}

impl fmt::Display for DetectChordsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidSampleRate => "sample rate must be between 8000 and 192000 Hz",
            Self::InvalidConfiguration => "chord analysis configuration is invalid",
            Self::InvalidKey => "key must be a major-key pitch class from 0 to 11",
            Self::InvalidBpm => "tempo must be between 20 and 400 BPM",
            Self::InvalidBeatOffset => "beat offset must be less than one beat period",
            Self::InvalidAudio => "audio samples must all be finite",
            Self::InsufficientAudio => "audio does not reach the first supplied beat",
            Self::SampleCountOverflow => "audio sample count exceeds the supported range",
            Self::AllocationFailed => "could not allocate chord analysis state",
            Self::AnalysisFailed => "chord analysis failed",
        })
    }
}

impl std::error::Error for DetectChordsError {}

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f64,
    im: f64,
}

struct FftPlan {
    twiddles: Vec<Complex>,
    bit_reverse: Vec<usize>,
}

impl FftPlan {
    fn new(size: usize) -> Self {
        let twiddles = (0..size / 2)
            .map(|index| {
                let angle = -2.0 * std::f64::consts::PI * index as f64 / size as f64;
                Complex {
                    re: angle.cos(),
                    im: angle.sin(),
                }
            })
            .collect();
        let bits = size.trailing_zeros();
        let bit_reverse = (0..size)
            .map(|value| value.reverse_bits() >> (usize::BITS - bits))
            .collect();
        Self {
            twiddles,
            bit_reverse,
        }
    }

    fn transform(&self, values: &mut [Complex]) {
        let size = values.len();
        for (index, reverse) in self.bit_reverse.iter().copied().enumerate() {
            if reverse > index {
                values.swap(index, reverse);
            }
        }
        let mut width = 2;
        while width <= size {
            let half = width / 2;
            let stride = size / width;
            for start in (0..size).step_by(width) {
                for offset in 0..half {
                    let twiddle = self.twiddles[offset * stride];
                    let odd = values[start + offset + half];
                    let product = Complex {
                        re: odd.re * twiddle.re - odd.im * twiddle.im,
                        im: odd.re * twiddle.im + odd.im * twiddle.re,
                    };
                    let even = values[start + offset];
                    values[start + offset] = Complex {
                        re: even.re + product.re,
                        im: even.im + product.im,
                    };
                    values[start + offset + half] = Complex {
                        re: even.re - product.re,
                        im: even.im - product.im,
                    };
                }
            }
            width *= 2;
        }
    }
}

fn interpolated_spectral_peak(magnitudes: &[f32], position: f64) -> f64 {
    if magnitudes.len() < 3
        || !position.is_finite()
        || position < 1.0
        || position >= (magnitudes.len() - 1) as f64
    {
        return 0.0;
    }
    let first = (position.floor() as usize).saturating_sub(2).max(1);
    let last = ((position.ceil() as usize) + 2).min(magnitudes.len() - 2);
    let mut matched = 0.0f64;
    for bin in first..=last {
        let left = magnitudes[bin - 1] as f64;
        let center = magnitudes[bin] as f64;
        let right = magnitudes[bin + 1] as f64;
        if !center.is_finite()
            || center <= 0.0
            || center < left
            || center < right
            || (center == left && center == right)
        {
            continue;
        }
        let log_left = left.max(1e-20).ln();
        let log_center = center.max(1e-20).ln();
        let log_right = right.max(1e-20).ln();
        let curvature = log_left - 2.0 * log_center + log_right;
        if !curvature.is_finite() || curvature >= -1e-12 {
            continue;
        }
        let offset = (0.5 * (log_left - log_right) / curvature).clamp(-0.5, 0.5);
        let peak_bin = bin as f64 + offset;
        let peak_magnitude = (log_center - 0.25 * (log_left - log_right) * offset).exp();
        let distance_bins = (position - peak_bin).abs();
        let frequency_match = (-0.5 * (distance_bins / 0.65).powi(2)).exp();
        matched = matched.max(peak_magnitude * frequency_match);
    }
    matched
}

fn valid_window_weight(window: &[f64], timeline_samples: u64, valid_samples: u64) -> f64 {
    let start = i128::from(timeline_samples) - window.len() as i128;
    let end = start + window.len() as i128;
    let valid_end = i128::from(valid_samples.min(timeline_samples));
    if start >= 0 && end <= valid_end {
        return 1.0;
    }
    let first_valid = start.max(0);
    let end_valid = end.min(valid_end);
    if first_valid >= end_valid {
        return 0.0;
    }
    let total = window.iter().sum::<f64>();
    if total <= 1e-12 {
        return 0.0;
    }
    let valid = (first_valid..end_valid)
        .map(|sample| window[(sample - start) as usize])
        .sum::<f64>();
    (valid / total).clamp(0.0, 1.0)
}

fn window_overlap_weight(
    window: &[f64],
    total_weight: f64,
    window_start: i128,
    valid_end: u64,
    beat_start: f64,
    beat_end: f64,
    samples_per_input_sample: f64,
) -> f64 {
    if window.is_empty() || total_weight <= 1e-12 {
        return 0.0;
    }
    let window_end = window_start + window.len() as i128;
    let start = (beat_start * samples_per_input_sample)
        .max(window_start as f64)
        .max(0.0);
    let end = (beat_end * samples_per_input_sample)
        .min(window_end as f64)
        .min(valid_end as f64);
    if start >= end {
        return 0.0;
    }
    let first = (start - window_start as f64).ceil().max(0.0) as usize;
    let last = (end - window_start as f64).ceil().max(0.0) as usize;
    let first = first.min(window.len());
    let last = last.min(window.len());
    if first >= last {
        return 0.0;
    }
    (window[first..last].iter().sum::<f64>() / total_weight).clamp(0.0, 1.0)
}

fn build_resample_kernel(input_rate: u32, output_rate: u32) -> (Vec<f64>, i64, usize) {
    if input_rate == output_rate {
        return (Vec::new(), 0, 1);
    }
    let cutoff = (output_rate as f64 / input_rate as f64).min(1.0) * 0.94;
    let radius = (8.0 / cutoff).ceil().max(8.0) as i64;
    let phase_count = 512usize;
    let tap_count = radius as usize * 2 + 1;
    let mut kernel = Vec::with_capacity(phase_count * tap_count);
    for phase in 0..phase_count {
        let fraction = phase as f64 / phase_count as f64;
        let start = kernel.len();
        let mut sum = 0.0;
        for tap in 0..tap_count {
            let distance = tap as f64 - radius as f64 - fraction;
            let normalized = distance / radius as f64;
            let window = 0.5 + 0.5 * (std::f64::consts::PI * normalized).cos();
            let argument = std::f64::consts::PI * distance * cutoff;
            let sinc = if argument.abs() < 1e-12 {
                1.0
            } else {
                argument.sin() / argument
            };
            let weight = cutoff * sinc * window;
            kernel.push(weight);
            sum += weight;
        }
        if sum.abs() > 1e-12 {
            for weight in &mut kernel[start..start + tap_count] {
                *weight /= sum;
            }
        }
    }
    (kernel, radius, phase_count)
}

struct SparseTemplate {
    bins: Vec<(usize, f32)>,
    norm: f32,
}

#[derive(Clone)]
struct BeatFeatures {
    chroma: [f64; 12],
    quality_chroma: [f64; 12],
    bass: [f64; 12],
    deep_bass: [f64; 12],
    spectral_bass: [f64; 12],
    spectral_bass_reliability: f64,
    spectral_bass_weight: f64,
    energy: f64,
    harmonicity: f64,
    bass_reliability: f64,
    audio_energy: f64,
    audio_samples: u64,
    deep_bass_frames: u32,
    spectral_bass_frames: u32,
    frames: u32,
}

struct FrameFeatures {
    chroma: [f64; 12],
    quality_chroma: [f64; 12],
    bass: [f64; 12],
    deep_bass: [f64; 12],
    energy: f64,
    harmonicity: f64,
    bass_reliability: f64,
    has_deep_bass: bool,
    window_validity: f64,
}

impl Default for BeatFeatures {
    fn default() -> Self {
        Self {
            chroma: [0.0; 12],
            quality_chroma: [0.0; 12],
            bass: [0.0; 12],
            deep_bass: [0.0; 12],
            spectral_bass: [0.0; 12],
            spectral_bass_reliability: 0.0,
            spectral_bass_weight: 0.0,
            energy: 0.0,
            harmonicity: 0.0,
            bass_reliability: 0.0,
            audio_energy: 0.0,
            audio_samples: 0,
            deep_bass_frames: 0,
            spectral_bass_frames: 0,
            frames: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    chord: Option<Chord>,
    root: u8,
    tones: [u8; 3],
    extensions: [u8; 3],
    competing_third: u8,
}

#[derive(Clone)]
struct SegmentRhythmPriors {
    phases: Vec<f64>,
    durations: Vec<f64>,
}

impl SegmentRhythmPriors {
    fn score(
        &self,
        start: usize,
        duration: usize,
        censored_duration: bool,
        config: &DetectChordsConfig,
    ) -> f64 {
        let meter = config.beats_per_bar as usize;
        let phase = (start + meter - config.downbeat_position as usize) % meter;
        self.phases.get(start % meter).copied().unwrap_or(0.0)
            + if censored_duration {
                0.0
            } else {
                self.durations.get(duration).copied().unwrap_or(0.0)
            }
            + if phase == 0 {
                config.downbeat_prior_strength as f64 * 0.3
            } else {
                0.0
            }
    }
}

fn estimate_segment_rhythm_priors(
    beats: &[BeatFeatures],
    boundaries: &[f64],
    candidates: &[Candidate],
    config: &DetectChordsConfig,
) -> Option<SegmentRhythmPriors> {
    let meter = config.beats_per_bar as usize;
    if beats.len() < meter.saturating_mul(4) {
        return None;
    }
    let mut winners = vec![None; beats.len()];
    let mut strengths = vec![0.0; beats.len()];
    for (beat_index, features) in beats.iter().enumerate() {
        if is_confirmed_silence(features) {
            continue;
        }
        let mut scores = candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.chord.is_some())
            .map(|(index, candidate)| {
                (
                    index,
                    candidate_fit(
                        candidate,
                        features,
                        config,
                        boundaries.get(beat_index).copied().unwrap_or(0.0),
                    ),
                )
            })
            .collect::<Vec<_>>();
        scores.sort_by(|left, right| right.1.total_cmp(&left.1));
        if scores.len() < 2 || scores[0].1 < 0.3 {
            continue;
        }
        let margin = scores[0].1 - scores[1].1;
        let tone_coverage = candidate_tone_coverage(&candidates[scores[0].0], features);
        let strength =
            (margin * 5.0).clamp(0.0, 1.0) * ((scores[0].1 - 0.25) / 0.55).clamp(0.0, 1.0);
        if strength >= 0.12 && tone_coverage >= 0.66 {
            winners[beat_index] = Some(scores[0].0);
            strengths[beat_index] = strength;
        }
    }
    let mut events = Vec::new();
    for beat in 1..beats.len() {
        let (Some(previous), Some(current)) = (winners[beat - 1], winners[beat]) else {
            continue;
        };
        let boundary = boundaries.get(beat).copied().unwrap_or(0.0);
        if previous != current && boundary >= 0.08 {
            let weight =
                strengths[beat - 1].min(strengths[beat]) * (boundary / 0.45).clamp(0.0, 1.0);
            if weight >= 0.08 {
                events.push((beat, weight));
            }
        }
    }
    if events.len() < 4 {
        return None;
    }
    let mut phases = vec![0.0; meter];
    for (beat, weight) in &events {
        phases[beat % meter] += weight;
    }
    let phase_total = phases.iter().sum::<f64>();
    let mean_phase = phase_total / meter as f64;
    let peak_phase = phases.iter().copied().fold(0.0, f64::max);
    if mean_phase > 1e-9 && peak_phase >= mean_phase * 1.3 {
        for score in &mut phases {
            let probability = (*score + 0.15) / (phase_total + 0.15 * meter as f64);
            *score = (0.04 * (probability * meter as f64).ln()).clamp(-0.06, 0.06);
        }
    } else {
        phases.fill(0.0);
    }
    let max_duration = config.maximum_duration_beats;
    let mut durations = vec![0.0; max_duration + 1];
    let mut duration_total = 0.0;
    for pair in events.windows(2) {
        let duration = pair[1].0 - pair[0].0;
        if (1..=max_duration).contains(&duration) {
            let weight = pair[0].1.min(pair[1].1);
            durations[duration] += weight;
            duration_total += weight;
        }
    }
    if duration_total >= 1.0 {
        let smoothing = 0.12;
        let mut scores = vec![0.0; max_duration + 1];
        for (duration, score) in scores.iter_mut().enumerate().skip(1) {
            let probability = (durations[duration] + smoothing)
                / (duration_total + smoothing * max_duration as f64);
            *score = (0.025 * (probability * max_duration as f64).ln()).clamp(-0.07, 0.07);
        }
        durations = scores;
    } else {
        durations.fill(0.0);
    }
    Some(SegmentRhythmPriors { phases, durations })
}

pub struct ChordStreamAnalyzer {
    sample_rate: u32,
    analysis_rate: u32,
    beat_offset: u32,
    samples_per_beat: f64,
    beat_positions: Vec<u64>,
    key: u8,
    config: DetectChordsConfig,
    input_samples: u64,
    valid_analysis_samples: u64,
    tuning_adjusted: bool,
    applied_tuning_offset_cents: f32,
    dc_estimate: f64,
    resample_base: u64,
    resample_buffer: VecDeque<f32>,
    resample_kernel: Vec<f64>,
    resample_radius: i64,
    resample_phase_count: usize,
    next_analysis_sample: u64,
    analysis_timeline_samples: u64,
    analysis_ring: VecDeque<f32>,
    frame_hop: usize,
    fft_size: usize,
    frame_counter: usize,
    fft_plan: FftPlan,
    window: Vec<f64>,
    spectrum: Vec<Complex>,
    magnitudes: Vec<f32>,
    whitened: Vec<f32>,
    residual: Vec<f32>,
    bass_fft_size: usize,
    bass_frame_hop: usize,
    bass_frame_counter: usize,
    bass_fft_plan: FftPlan,
    bass_window: Vec<f64>,
    bass_spectrum: Vec<Complex>,
    bass_magnitudes: Vec<f32>,
    bass_ring: VecDeque<f32>,
    previous_spectral_bass_pc: Option<u8>,
    spectral_bass_stability: u8,
    spectrogram_history: Vec<Vec<f32>>,
    spectrogram_history_len: usize,
    spectrogram_history_next: usize,
    templates: Vec<SparseTemplate>,
    previous_activations: Vec<f32>,
    activations: Vec<f32>,
    note_history: [[f32; NOTE_COUNT]; 5],
    note_history_len: usize,
    note_history_next: usize,
    beats: Vec<BeatFeatures>,
    tuning_histogram: [f64; 201],
    tuning_samples: u64,
    tuning_evidence_frames: u64,
    #[cfg(test)]
    first_analysis_center: Option<u64>,
    #[cfg(test)]
    last_analysis_center: Option<u64>,
    #[cfg(test)]
    analysis_frame_centers_monotonic: bool,
    #[cfg(test)]
    analysis_frame_centers_within_audio: bool,
    #[cfg(test)]
    last_bass_frame_center: Option<u64>,
    #[cfg(test)]
    bass_frame_centers_monotonic: bool,
    #[cfg(test)]
    bass_frame_centers_within_audio: bool,
}

impl ChordStreamAnalyzer {
    pub fn new(
        sample_rate: u32,
        bpm: f64,
        beat_offset_samples: u32,
        key: u8,
        config: &DetectChordsConfig,
    ) -> Result<Self, DetectChordsError> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(DetectChordsError::InvalidSampleRate);
        }
        if key > 11 {
            return Err(DetectChordsError::InvalidKey);
        }
        if !bpm.is_finite() || !(20.0..=400.0).contains(&bpm) {
            return Err(DetectChordsError::InvalidBpm);
        }
        validate_config(config)?;
        let samples_per_beat = sample_rate as f64 * 60.0 / bpm;
        if beat_offset_samples as f64 >= samples_per_beat {
            return Err(DetectChordsError::InvalidBeatOffset);
        }
        let analysis_rate = config.analysis_sample_rate;
        let mut fft_size = ((analysis_rate as f64 * 0.186).round() as usize)
            .next_power_of_two()
            .clamp(2048, 16384);
        let maximum_local_window = analysis_rate as f64 * 60.0 / bpm * 0.75;
        while fft_size > 2048 && fft_size as f64 > maximum_local_window {
            fft_size /= 2;
        }
        let bass_fft_size = ((analysis_rate as f64 * 0.743).round() as usize)
            .next_power_of_two()
            .clamp(8192, 32768);
        let frame_hop =
            ((analysis_rate as f64 * config.frame_hop_ms as f64 / 1000.0).round() as usize).max(1);
        let bass_frame_stride = (16 / config.maximum_computational_effort).clamp(1, 16);
        let bass_frame_hop = frame_hop.saturating_mul(bass_frame_stride);
        let initial_frame_counter = frame_hop.saturating_sub(fft_size / 2);
        let initial_bass_frame_counter = bass_frame_hop.saturating_sub(bass_fft_size / 2);
        let fft_plan = FftPlan::new(fft_size);
        let bass_fft_plan = FftPlan::new(bass_fft_size);
        let (resample_kernel, resample_radius, resample_phase_count) =
            build_resample_kernel(sample_rate, analysis_rate);
        let window = (0..fft_size)
            .map(|index| {
                0.5 - 0.5
                    * (2.0 * std::f64::consts::PI * index as f64 / (fft_size - 1) as f64).cos()
            })
            .collect();
        let bass_window = (0..bass_fft_size)
            .map(|index| {
                0.5 - 0.5
                    * (2.0 * std::f64::consts::PI * index as f64 / (bass_fft_size - 1) as f64).cos()
            })
            .collect();
        let bin_count = fft_size / 2 + 1;
        let mut analysis_ring = VecDeque::with_capacity(fft_size);
        analysis_ring.resize(fft_size / 2, 0.0);
        let mut bass_ring = VecDeque::with_capacity(bass_fft_size);
        bass_ring.resize(bass_fft_size / 2, 0.0);
        let tuning = config.tuning_offset_cents.unwrap_or(0.0) as f64;
        let templates = build_templates(fft_size, analysis_rate, tuning);
        Ok(Self {
            sample_rate,
            analysis_rate,
            beat_offset: beat_offset_samples,
            samples_per_beat,
            beat_positions: Vec::new(),
            key,
            config: config.clone(),
            input_samples: 0,
            valid_analysis_samples: u64::MAX,
            tuning_adjusted: config.tuning_offset_cents.is_some() || !config.tuning_correction,
            applied_tuning_offset_cents: config.tuning_offset_cents.unwrap_or(0.0),
            dc_estimate: 0.0,
            resample_base: 0,
            resample_buffer: VecDeque::new(),
            resample_kernel,
            resample_radius,
            resample_phase_count,
            next_analysis_sample: 0,
            analysis_timeline_samples: 0,
            analysis_ring,
            frame_hop,
            fft_size,
            frame_counter: initial_frame_counter,
            fft_plan,
            window,
            spectrum: vec![Complex::default(); fft_size],
            magnitudes: vec![0.0; bin_count],
            whitened: vec![0.0; bin_count],
            residual: vec![0.0; bin_count],
            bass_fft_size,
            bass_frame_hop,
            bass_frame_counter: initial_bass_frame_counter,
            bass_fft_plan,
            bass_window,
            bass_spectrum: vec![Complex::default(); bass_fft_size],
            bass_magnitudes: vec![0.0; bass_fft_size / 2 + 1],
            bass_ring,
            previous_spectral_bass_pc: None,
            spectral_bass_stability: 0,
            spectrogram_history: (0..4).map(|_| vec![0.0; bin_count]).collect(),
            spectrogram_history_len: 0,
            spectrogram_history_next: 0,
            templates,
            previous_activations: vec![0.0; NOTE_COUNT],
            activations: vec![0.0; NOTE_COUNT],
            note_history: [[0.0; NOTE_COUNT]; 5],
            note_history_len: 0,
            note_history_next: 0,
            beats: Vec::new(),
            tuning_histogram: [0.0; 201],
            tuning_samples: 0,
            tuning_evidence_frames: 0,
            #[cfg(test)]
            first_analysis_center: None,
            #[cfg(test)]
            last_analysis_center: None,
            #[cfg(test)]
            analysis_frame_centers_monotonic: true,
            #[cfg(test)]
            analysis_frame_centers_within_audio: true,
            #[cfg(test)]
            last_bass_frame_center: None,
            #[cfg(test)]
            bass_frame_centers_monotonic: true,
            #[cfg(test)]
            bass_frame_centers_within_audio: true,
        })
    }

    pub fn process_chunk(&mut self, samples: &[f32]) -> Result<(), DetectChordsError> {
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(DetectChordsError::InvalidAudio);
        }
        let next = self
            .input_samples
            .checked_add(samples.len() as u64)
            .ok_or(DetectChordsError::SampleCountOverflow)?;
        self.add_beats_before(next)?;
        let alpha = 1.0 - (-2.0 * std::f64::consts::PI * 8.0 / self.sample_rate as f64).exp();
        for sample in samples {
            let input_index = self.input_samples;
            let value = (*sample as f64).clamp(-8.0, 8.0);
            self.add_audio_sample(input_index, value);
            self.dc_estimate += alpha * (value - self.dc_estimate);
            let filtered = (value - self.dc_estimate) as f32;
            self.input_samples += 1;
            if self.sample_rate == self.analysis_rate {
                self.push_analysis_sample(filtered, true)?;
                self.next_analysis_sample = self
                    .next_analysis_sample
                    .checked_add(1)
                    .ok_or(DetectChordsError::SampleCountOverflow)?;
            } else {
                self.resample_buffer.push_back(filtered);
                self.resample_ready(false)?;
                if self.resample_base == input_index && self.resample_buffer.is_empty() {
                    return Err(DetectChordsError::AnalysisFailed);
                }
            }
        }
        self.input_samples = next;
        Ok(())
    }

    pub fn finalize(mut self) -> Result<DetectChordsResult, DetectChordsError> {
        if self.input_samples == 0 {
            return Err(DetectChordsError::InsufficientAudio);
        }
        if self.beat_positions.is_empty() {
            return Err(DetectChordsError::InsufficientAudio);
        }
        self.resample_ready(true)?;
        self.valid_analysis_samples = self.analysis_sample_count()?;
        for _ in 0..self.fft_size / 2 {
            self.push_analysis_sample(0.0, false)?;
        }
        for _ in 0..self.bass_fft_size.saturating_sub(self.fft_size) / 2 {
            self.push_bass_padding_sample()?;
        }
        build_result(self)
    }

    fn add_beats_before(&mut self, end_sample: u64) -> Result<(), DetectChordsError> {
        loop {
            let beat_index = self.beat_positions.len() as f64;
            let position = self.beat_offset as f64 + beat_index * self.samples_per_beat;
            if !position.is_finite() || position > u64::MAX as f64 {
                return Err(DetectChordsError::SampleCountOverflow);
            }
            let position = position.round() as u64;
            if position >= end_sample {
                break;
            }
            if self
                .beat_positions
                .last()
                .is_some_and(|previous| position <= *previous)
            {
                return Err(DetectChordsError::AnalysisFailed);
            }
            self.beat_positions.push(position);
            self.beats.push(BeatFeatures::default());
        }
        Ok(())
    }

    fn add_audio_sample(&mut self, sample_index: u64, sample: f64) {
        let insertion = self
            .beat_positions
            .partition_point(|position| *position <= sample_index);
        if insertion > 0 {
            let features = &mut self.beats[insertion - 1];
            features.audio_energy += sample * sample;
            features.audio_samples = features.audio_samples.saturating_add(1);
        }
    }

    fn resample_ready(&mut self, final_input: bool) -> Result<(), DetectChordsError> {
        let target_count = if final_input {
            self.analysis_sample_count()?
        } else {
            u64::MAX
        };
        loop {
            if self.next_analysis_sample >= target_count {
                break;
            }
            let position = self.next_analysis_sample as f64 * self.sample_rate as f64
                / self.analysis_rate as f64;
            let mut center = position.floor() as i64;
            let mut value = 0.0f64;
            let mut weight_sum = 0.0f64;
            let mut phase =
                ((position - center as f64) * self.resample_phase_count as f64).round() as usize;
            if phase == self.resample_phase_count {
                phase = 0;
                center += 1;
            }
            if !final_input && center + self.resample_radius >= self.input_samples as i64 {
                break;
            }
            let tap_count = self.resample_radius as usize * 2 + 1;
            let kernel_start = phase * tap_count;
            for tap in 0..tap_count {
                let source = center + tap as i64 - self.resample_radius;
                if source < 0 || source >= self.input_samples as i64 {
                    continue;
                }
                let weight = self.resample_kernel[kernel_start + tap];
                value += self.resample_sample(source) as f64 * weight;
                weight_sum += weight;
            }
            let output = if weight_sum.abs() > 1e-9 {
                (value / weight_sum) as f32
            } else {
                0.0
            };
            self.push_analysis_sample(output, true)?;
            self.next_analysis_sample = self
                .next_analysis_sample
                .checked_add(1)
                .ok_or(DetectChordsError::SampleCountOverflow)?;
            self.trim_resampler();
        }
        Ok(())
    }

    fn resample_sample(&self, index: i64) -> f32 {
        if index < 0 || index >= self.input_samples as i64 || index < self.resample_base as i64 {
            return 0.0;
        }
        let offset = (index as u64 - self.resample_base) as usize;
        self.resample_buffer.get(offset).copied().unwrap_or(0.0)
    }

    fn trim_resampler(&mut self) {
        let next_position =
            self.next_analysis_sample as f64 * self.sample_rate as f64 / self.analysis_rate as f64;
        let keep_from = (next_position.floor() as i64 - self.resample_radius).max(0) as u64;
        while self.resample_base < keep_from && !self.resample_buffer.is_empty() {
            self.resample_buffer.pop_front();
            self.resample_base += 1;
        }
    }

    fn push_analysis_sample(
        &mut self,
        sample: f32,
        count_toward_audio: bool,
    ) -> Result<(), DetectChordsError> {
        let next_timeline_samples = self
            .analysis_timeline_samples
            .checked_add(1)
            .ok_or(DetectChordsError::SampleCountOverflow)?;
        self.analysis_ring.push_back(sample);
        if self.analysis_ring.len() > self.fft_size {
            self.analysis_ring.pop_front();
        }
        self.bass_ring.push_back(sample);
        if self.bass_ring.len() > self.bass_fft_size {
            self.bass_ring.pop_front();
        }
        self.analysis_timeline_samples = next_timeline_samples;
        if count_toward_audio {
            self.tuning_samples += 1;
        }
        self.frame_counter += 1;
        if self.analysis_ring.len() == self.fft_size && self.frame_counter >= self.frame_hop {
            self.frame_counter = 0;
            self.analyze_frame()?;
        }
        self.bass_frame_counter += 1;
        if self.bass_ring.len() == self.bass_fft_size
            && self.bass_frame_counter >= self.bass_frame_hop
        {
            self.bass_frame_counter = 0;
            self.analyze_bass_frame()?;
        }
        Ok(())
    }

    fn push_bass_padding_sample(&mut self) -> Result<(), DetectChordsError> {
        let next_timeline_samples = self
            .analysis_timeline_samples
            .checked_add(1)
            .ok_or(DetectChordsError::SampleCountOverflow)?;
        self.bass_ring.push_back(0.0);
        if self.bass_ring.len() > self.bass_fft_size {
            self.bass_ring.pop_front();
        }
        self.analysis_timeline_samples = next_timeline_samples;
        self.bass_frame_counter += 1;
        if self.bass_ring.len() == self.bass_fft_size
            && self.bass_frame_counter >= self.bass_frame_hop
        {
            self.bass_frame_counter = 0;
            self.analyze_bass_frame()?;
        }
        Ok(())
    }

    fn analysis_sample_count(&self) -> Result<u64, DetectChordsError> {
        let count = (self.input_samples as u128 * self.analysis_rate as u128)
            .div_ceil(self.sample_rate as u128);
        u64::try_from(count).map_err(|_| DetectChordsError::SampleCountOverflow)
    }

    fn analyze_frame(&mut self) -> Result<(), DetectChordsError> {
        let analysis_center = self
            .analysis_timeline_samples
            .saturating_sub(1)
            .saturating_sub(self.fft_size as u64 / 2);
        let window_validity = valid_window_weight(
            &self.window,
            self.analysis_timeline_samples,
            self.valid_analysis_samples,
        );
        #[cfg(test)]
        {
            self.first_analysis_center.get_or_insert(analysis_center);
            if self
                .last_analysis_center
                .is_some_and(|previous| analysis_center <= previous)
            {
                self.analysis_frame_centers_monotonic = false;
            }
            if self.valid_analysis_samples != u64::MAX
                && analysis_center >= self.valid_analysis_samples
            {
                self.analysis_frame_centers_within_audio = false;
            }
            self.last_analysis_center = Some(analysis_center);
        }
        if self.valid_analysis_samples != u64::MAX && analysis_center >= self.valid_analysis_samples
        {
            return Ok(());
        }
        let scale = 2.0 / self.fft_size as f64;
        for (index, sample) in self.analysis_ring.iter().enumerate() {
            self.spectrum[index] = Complex {
                re: *sample as f64 * self.window[index],
                im: 0.0,
            };
        }
        self.fft_plan.transform(&mut self.spectrum);
        let half = self.fft_size / 2;
        let mut max_magnitude = 0.0f32;
        for bin in 0..=half {
            let value = self.spectrum[bin];
            let magnitude = ((value.re * value.re + value.im * value.im).sqrt() * scale) as f32;
            self.magnitudes[bin] = magnitude;
            max_magnitude = max_magnitude.max(magnitude);
        }
        if self.collect_tuning_peaks() {
            self.tuning_evidence_frames = self.tuning_evidence_frames.saturating_add(1);
        }
        if !self.tuning_adjusted
            && self.tuning_samples >= self.analysis_rate as u64 * 2
            && self.tuning_evidence_frames >= 12
        {
            self.tuning_adjusted = true;
            if let Some((cents, _)) = estimate_tuning_cents(&self.tuning_histogram) {
                self.templates = build_templates(self.fft_size, self.analysis_rate, cents);
                self.applied_tuning_offset_cents = cents as f32;
                self.previous_activations.fill(0.0);
                self.activations.fill(0.0);
                self.note_history = [[0.0; NOTE_COUNT]; 5];
                self.note_history_len = 0;
                self.note_history_next = 0;
            }
        }
        if self.config.harmonic_separation {
            self.apply_harmonic_separation();
        }
        if max_magnitude <= 1e-10 {
            self.previous_activations.fill(0.0);
            self.activations.fill(0.0);
            self.note_history = [[0.0; NOTE_COUNT]; 5];
            self.note_history_len = 0;
            self.note_history_next = 0;
            for history in &mut self.spectrogram_history {
                history.fill(0.0);
            }
            self.spectrogram_history_len = 0;
            self.spectrogram_history_next = 0;
            return Ok(());
        }
        let radius = 8usize;
        let mut local_sum = 0.0f64;
        let mut added_through = 0usize;
        let mut removed_through = 0usize;
        for bin in 0..=half {
            let low = bin.saturating_sub(radius);
            let high = (bin + radius).min(half);
            while added_through <= high {
                local_sum += self.magnitudes[added_through] as f64;
                added_through += 1;
            }
            while removed_through < low {
                local_sum -= self.magnitudes[removed_through] as f64;
                removed_through += 1;
            }
            let local = (local_sum / (high - low + 1) as f64) as f32;
            let whitened =
                (self.magnitudes[bin] - self.config.spectral_whitening_strength * local).max(0.0);
            self.whitened[bin] = if self.config.spectral_whitening_strength > 0.0 {
                whitened / (local.sqrt() + 1e-6)
            } else {
                self.magnitudes[bin]
            };
        }
        let maximum = self
            .whitened
            .iter()
            .copied()
            .fold(0.0f32, f32::max)
            .max(1e-8);
        for value in &mut self.whitened {
            *value /= maximum;
        }
        self.residual.copy_from_slice(&self.whitened);
        self.activations.copy_from_slice(&self.previous_activations);
        if self.config.nnls_enabled {
            self.solve_nnls();
        } else {
            self.direct_note_activations();
        }
        for (index, activation) in self.activations.iter().enumerate() {
            self.note_history[self.note_history_next][index] = *activation;
        }
        self.note_history_len = (self.note_history_len + 1).min(5);
        self.note_history_next = (self.note_history_next + 1) % 5;
        let mut frame_notes = [0.0f64; NOTE_COUNT];
        for note in 0..NOTE_COUNT {
            let instant = self.activations[note];
            let mut history = [0.0f32; 5];
            for (slot, value) in history.iter_mut().take(self.note_history_len).enumerate() {
                let index = (self.note_history_next + 5 - 1 - slot) % 5;
                *value = self.note_history[index][note];
            }
            history[..self.note_history_len].sort_by(|a, b| a.total_cmp(b));
            let median = history[self.note_history_len / 2];
            let separated = if self.config.harmonic_separation {
                instant * (1.0 - self.config.harmonic_separation_strength * 0.35)
                    + median * self.config.harmonic_separation_strength * 0.35
            } else {
                instant
            };
            frame_notes[note] = separated.max(0.0) as f64;
        }
        let total: f64 = frame_notes.iter().sum();
        if total <= 1e-9 {
            return Ok(());
        }
        let mut chroma = [0.0f64; 12];
        let mut quality_chroma = [0.0f64; 12];
        let mut quality_mass = 0.0;
        let mut bass = [0.0f64; 12];
        let mut deep_bass = [0.0f64; 12];
        let mut strongest = [0.0f64; 3];
        let mut low_register_mass = 0.0;
        let mut deep_bass_mass = 0.0;
        for (index, activation) in frame_notes.iter().enumerate() {
            let midi = MIDI_MIN + index;
            let pc = midi % 12;
            chroma[pc] += *activation;
            if (36..=72).contains(&midi) {
                quality_chroma[pc] += *activation;
                quality_mass += *activation;
            }
            if *activation > strongest[0] {
                strongest[0] = *activation;
                strongest.sort_by(|a, b| b.total_cmp(a));
            } else if *activation > strongest[1] {
                strongest[1] = *activation;
                strongest.sort_by(|a, b| b.total_cmp(a));
            } else if *activation > strongest[2] {
                strongest[2] = *activation;
            }
            if midi <= 52 {
                low_register_mass += *activation;
                bass[pc] += *activation * (1.0 + (52 - midi) as f64 / 48.0);
            }
            if midi <= 48 {
                deep_bass_mass += *activation;
                deep_bass[pc] += *activation;
            }
        }
        let norm: f64 = chroma.iter().sum::<f64>().max(1e-12);
        for value in &mut chroma {
            *value /= norm;
        }
        if quality_mass > 1e-12 {
            for value in &mut quality_chroma {
                *value /= quality_mass;
            }
        }
        let bass_norm: f64 = bass.iter().sum::<f64>().max(1e-12);
        for value in &mut bass {
            *value /= bass_norm;
        }
        if deep_bass_mass > 1e-12 {
            for value in &mut deep_bass {
                *value /= deep_bass_mass;
            }
        }
        let frame = FrameFeatures {
            chroma,
            quality_chroma,
            bass,
            deep_bass,
            energy: total,
            harmonicity: strongest.iter().sum::<f64>() / total,
            bass_reliability: low_register_mass / total,
            has_deep_bass: deep_bass_mass > 1e-12,
            window_validity,
        };
        let original_center = (analysis_center as u128 * self.sample_rate as u128
            / self.analysis_rate as u128) as u64;
        if let Ok(beat) = self.beat_positions.binary_search(&original_center) {
            self.add_frame_to_beat(beat, &frame);
        } else {
            let insertion = self
                .beat_positions
                .partition_point(|position| *position < original_center);
            if insertion > 0 {
                let beat = insertion - 1;
                if beat < self.beats.len() {
                    self.add_frame_to_beat(beat, &frame);
                }
            }
        }
        Ok(())
    }

    fn apply_harmonic_separation(&mut self) {
        let half = self.fft_size / 2;
        let strength = self.config.harmonic_separation_strength;
        for bin in 0..=half {
            let mut temporal = [0.0f32; 5];
            temporal[0] = self.magnitudes[bin];
            for slot in 0..self.spectrogram_history_len {
                let history_index =
                    (self.spectrogram_history_next + self.spectrogram_history.len() - 1 - slot)
                        % self.spectrogram_history.len();
                temporal[slot + 1] = self.spectrogram_history[history_index][bin];
            }
            let temporal_len = self.spectrogram_history_len + 1;
            temporal[..temporal_len].sort_unstable_by(f32::total_cmp);
            let harmonic = temporal[temporal_len / 2] as f64;

            let mut frequency = [0.0f32; 9];
            for (slot, value) in frequency.iter_mut().enumerate() {
                let offset = slot as isize - 4;
                let neighbor = (bin as isize + offset).clamp(0, half as isize) as usize;
                *value = self.magnitudes[neighbor];
            }
            frequency.sort_unstable_by(f32::total_cmp);
            let percussive = frequency[frequency.len() / 2] as f64;
            let harmonic_mask = (harmonic * harmonic
                / (harmonic * harmonic + percussive * percussive + 1e-12))
                .clamp(0.0, 1.0);
            let retained = 1.0 - strength as f64 * (1.0 - harmonic_mask);
            self.residual[bin] = (self.magnitudes[bin] as f64 * retained) as f32;
            self.spectrogram_history[self.spectrogram_history_next][bin] = self.magnitudes[bin];
        }
        self.magnitudes.copy_from_slice(&self.residual);
        self.spectrogram_history_len =
            (self.spectrogram_history_len + 1).min(self.spectrogram_history.len());
        self.spectrogram_history_next =
            (self.spectrogram_history_next + 1) % self.spectrogram_history.len();
    }

    fn analyze_bass_frame(&mut self) -> Result<(), DetectChordsError> {
        let analysis_center = self
            .analysis_timeline_samples
            .saturating_sub(1)
            .saturating_sub(self.bass_fft_size as u64 / 2);
        #[cfg(test)]
        {
            if self
                .last_bass_frame_center
                .is_some_and(|previous| analysis_center <= previous)
            {
                self.bass_frame_centers_monotonic = false;
            }
            if self.valid_analysis_samples != u64::MAX
                && analysis_center >= self.valid_analysis_samples
            {
                self.bass_frame_centers_within_audio = false;
            }
            self.last_bass_frame_center = Some(analysis_center);
        }
        if self.valid_analysis_samples != u64::MAX && analysis_center >= self.valid_analysis_samples
        {
            return Ok(());
        }
        for (index, sample) in self.bass_ring.iter().enumerate() {
            self.bass_spectrum[index] = Complex {
                re: *sample as f64 * self.bass_window[index],
                im: 0.0,
            };
        }
        self.bass_fft_plan.transform(&mut self.bass_spectrum);
        let scale = 2.0 / self.bass_fft_size as f64;
        let half = self.bass_fft_size / 2;
        for bin in 0..=half {
            let value = self.bass_spectrum[bin];
            self.bass_magnitudes[bin] =
                ((value.re * value.re + value.im * value.im).sqrt() * scale) as f32;
        }
        let bin_width = self.analysis_rate as f64 / self.bass_fft_size as f64;
        let low_start = (25.0 / bin_width).floor() as usize;
        let low_end = (500.0 / bin_width).ceil() as usize;
        let low_spectrum = &self.bass_magnitudes[low_start..=low_end.min(half)];
        let mean_low = low_spectrum.iter().map(|value| *value as f64).sum::<f64>()
            / low_spectrum.len().max(1) as f64;
        let peak_low = low_spectrum.iter().copied().fold(0.0f32, f32::max) as f64;
        let concentration = ((peak_low / mean_low.max(1e-12) - 1.0) / 10.0).clamp(0.0, 1.0);
        let mut pitch_salience = [0.0f64; 12];
        for midi in MIDI_MIN..=BASS_MIDI_MAX {
            let fundamental = 440.0
                * 2.0f64.powf(
                    (midi as f64 - 69.0 + self.applied_tuning_offset_cents as f64 / 100.0) / 12.0,
                );
            let mut salience = 0.0;
            for harmonic in 1..=12 {
                let frequency = fundamental * harmonic as f64;
                if frequency >= (self.analysis_rate as f64 * 0.45).min(1_200.0) {
                    break;
                }
                let position = frequency / bin_width;
                let peak = interpolated_spectral_peak(&self.bass_magnitudes, position);
                salience += peak / (harmonic as f64).powf(0.8);
            }
            let pitch = midi % 12;
            pitch_salience[pitch] = pitch_salience[pitch].max(salience);
        }
        let total_salience = pitch_salience.iter().sum::<f64>();
        let Some((best_pitch, best_salience)) = pitch_salience
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
        else {
            return Ok(());
        };
        if total_salience <= 1e-12 || *best_salience <= 1e-12 {
            self.previous_spectral_bass_pc = None;
            self.spectral_bass_stability = 0;
            return Ok(());
        }
        let distribution = pitch_salience.map(|value| value / total_salience);
        let pitch_class = best_pitch as u8;
        if self.previous_spectral_bass_pc == Some(pitch_class) {
            self.spectral_bass_stability = self.spectral_bass_stability.saturating_add(1);
        } else {
            self.previous_spectral_bass_pc = Some(pitch_class);
            self.spectral_bass_stability = 1;
        }
        let stability = 0.4 + 0.6 * (self.spectral_bass_stability.min(4) as f64 / 4.0);
        let reliability = (concentration
            * (0.5 + 0.5 * (*best_salience / total_salience).clamp(0.0, 1.0))
            * stability)
            .clamp(0.0, 1.0);
        let window_start = i128::from(self.analysis_timeline_samples) - self.bass_fft_size as i128;
        let window_start_input =
            window_start as f64 * self.sample_rate as f64 / self.analysis_rate as f64;
        let window_end_input = (window_start + self.bass_fft_size as i128) as f64
            * self.sample_rate as f64
            / self.analysis_rate as f64;
        let valid_end = self
            .valid_analysis_samples
            .min(self.analysis_timeline_samples);
        let total_window_weight = self.bass_window.iter().sum::<f64>();
        let samples_per_input_sample = self.analysis_rate as f64 / self.sample_rate as f64;
        let first_beat = self
            .beat_positions
            .partition_point(|position| *position as f64 <= window_start_input)
            .saturating_sub(1);
        for beat in first_beat..self.beat_positions.len() {
            let beat_start = self.beat_positions[beat] as f64;
            if beat_start >= window_end_input {
                break;
            }
            let beat_end = self
                .beat_positions
                .get(beat + 1)
                .map(|position| *position as f64)
                .unwrap_or_else(|| {
                    self.beat_offset as f64 + (beat + 1) as f64 * self.samples_per_beat
                });
            let overlap_weight = window_overlap_weight(
                &self.bass_window,
                total_window_weight,
                window_start,
                valid_end,
                beat_start,
                beat_end,
                samples_per_input_sample,
            );
            if overlap_weight <= 0.0 {
                continue;
            }
            if let Some(features) = self.beats.get_mut(beat) {
                for pitch in 0..12 {
                    features.spectral_bass[pitch] += distribution[pitch] * overlap_weight;
                }
                features.spectral_bass_reliability += reliability * overlap_weight * overlap_weight;
                features.spectral_bass_weight += overlap_weight;
                features.spectral_bass_frames = features.spectral_bass_frames.saturating_add(1);
            }
        }
        Ok(())
    }

    fn add_frame_to_beat(&mut self, beat: usize, frame: &FrameFeatures) {
        if let Some(features) = self.beats.get_mut(beat) {
            let weight = frame.window_validity.clamp(0.0, 1.0);
            for pc in 0..12 {
                features.chroma[pc] += frame.chroma[pc] * weight;
                features.quality_chroma[pc] += frame.quality_chroma[pc] * weight;
                features.bass[pc] += frame.bass[pc] * weight;
                features.deep_bass[pc] += frame.deep_bass[pc] * weight;
            }
            features.energy += frame.energy * weight;
            features.harmonicity += frame.harmonicity.min(5.0) * weight;
            features.bass_reliability += frame.bass_reliability.clamp(0.0, 1.0) * weight;
            if frame.has_deep_bass {
                features.deep_bass_frames = features.deep_bass_frames.saturating_add(1);
            }
            features.frames = features.frames.saturating_add(1);
        }
    }

    fn solve_nnls(&mut self) {
        let max_value = self.whitened.iter().copied().fold(0.0f32, f32::max);
        let lambda = self.config.nnls_lambda * max_value;
        for note in 0..NOTE_COUNT {
            let activation = self.activations[note];
            for (bin, weight) in &self.templates[note].bins {
                self.residual[*bin] -= activation * *weight;
            }
        }
        for _ in 0..self
            .config
            .nnls_iterations
            .min(self.config.maximum_computational_effort)
        {
            for note in 0..NOTE_COUNT {
                let template = &self.templates[note];
                if template.norm <= 1e-12 {
                    continue;
                }
                let old = self.activations[note];
                let mut correlation = 0.0f32;
                for (bin, weight) in &template.bins {
                    self.residual[*bin] += old * *weight;
                    correlation += self.residual[*bin] * *weight;
                }
                let updated = ((correlation - lambda).max(0.0) / template.norm).max(0.0);
                self.activations[note] = updated;
                for (bin, weight) in &template.bins {
                    self.residual[*bin] -= updated * *weight;
                }
            }
        }
        self.previous_activations.copy_from_slice(&self.activations);
    }

    fn direct_note_activations(&mut self) {
        for note in 0..NOTE_COUNT {
            let mut value = 0.0f32;
            for (bin, weight) in &self.templates[note].bins {
                value += self.whitened[*bin] * *weight;
            }
            self.activations[note] = value;
        }
        self.previous_activations.copy_from_slice(&self.activations);
    }

    fn collect_tuning_peaks(&mut self) -> bool {
        if self.tuning_adjusted
            || !self.config.tuning_correction
            || self.config.tuning_offset_cents.is_some()
        {
            return false;
        }
        let rate = self.analysis_rate as f64;
        let bin_width = rate / self.fft_size as f64;
        let maximum = self.magnitudes.iter().copied().fold(0.0f32, f32::max) as f64;
        if maximum <= 1e-8 {
            return false;
        }
        let mut peak_weight = 0.0;
        let mut peak_count = 0;
        let mut pitch_classes = 0u16;
        for bin in 2..self.fft_size / 2 {
            let left = self.magnitudes[bin - 1] as f64;
            let center = self.magnitudes[bin] as f64;
            let right = self.magnitudes[bin + 1] as f64;
            if center <= left
                || center <= right
                || center < maximum * 0.035
                || center / (0.5 * (left + right) + 1e-12) < 1.5
            {
                continue;
            }
            let log_left = left.max(1e-20).ln();
            let log_center = center.max(1e-20).ln();
            let log_right = right.max(1e-20).ln();
            let curvature = log_left - 2.0 * log_center + log_right;
            if curvature >= -1e-12 {
                continue;
            }
            let offset = (0.5 * (log_left - log_right) / curvature).clamp(-0.5, 0.5);
            let frequency = (bin as f64 + offset) * bin_width;
            if frequency < 45.0 {
                continue;
            }
            let midi = 69.0 + 12.0 * (frequency / 440.0).log2();
            let deviation = (midi - midi.round()) * 100.0;
            if deviation.abs() <= 50.0 {
                peak_weight += center;
                peak_count += 1;
                pitch_classes |= 1 << (midi.round() as i32).rem_euclid(12);
            }
        }
        if peak_count < 3 || pitch_classes.count_ones() < 2 || peak_weight <= 0.0 {
            return false;
        }
        for bin in 2..self.fft_size / 2 {
            let left = self.magnitudes[bin - 1] as f64;
            let center = self.magnitudes[bin] as f64;
            let right = self.magnitudes[bin + 1] as f64;
            if center <= left
                || center <= right
                || center < maximum * 0.035
                || center / (0.5 * (left + right) + 1e-12) < 1.5
            {
                continue;
            }
            let log_left = left.max(1e-20).ln();
            let log_center = center.max(1e-20).ln();
            let log_right = right.max(1e-20).ln();
            let curvature = log_left - 2.0 * log_center + log_right;
            if curvature >= -1e-12 {
                continue;
            }
            let offset = (0.5 * (log_left - log_right) / curvature).clamp(-0.5, 0.5);
            let frequency = (bin as f64 + offset) * bin_width;
            if frequency < 45.0 {
                continue;
            }
            let midi = 69.0 + 12.0 * (frequency / 440.0).log2();
            let deviation = (midi - midi.round()) * 100.0;
            if deviation.abs() <= 50.0 {
                let index = (deviation.round() as i32 + 100).clamp(0, 200) as usize;
                self.tuning_histogram[index] += center / peak_weight;
            }
        }
        true
    }
}

fn estimate_tuning_cents(histogram: &[f64; 201]) -> Option<(f64, f64)> {
    let total = histogram.iter().sum::<f64>();
    let (mode_index, _) = histogram
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))?;
    let mode = mode_index as f64 - 100.0;
    let mut neighborhood = histogram
        .iter()
        .enumerate()
        .filter_map(|(index, weight)| {
            if *weight <= 0.0 {
                return None;
            }
            let cents = index as f64 - 100.0;
            let wrapped = (cents - mode + 50.0).rem_euclid(100.0) - 50.0;
            (wrapped.abs() <= 15.0).then_some((mode + wrapped, *weight))
        })
        .collect::<Vec<_>>();
    if total <= 0.0 || neighborhood.is_empty() {
        return None;
    }
    let neighborhood_weight = neighborhood.iter().map(|(_, weight)| weight).sum::<f64>();
    if neighborhood_weight / total < 0.08 {
        return None;
    }
    neighborhood.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut cumulative = 0.0;
    let mut median = mode;
    for (cents, weight) in neighborhood {
        cumulative += weight;
        if cumulative >= neighborhood_weight * 0.5 {
            median = cents;
            break;
        }
    }
    let cents = (median + 50.0).rem_euclid(100.0) - 50.0;
    let rounded = (cents / 5.0).round() * 5.0;
    Some((
        rounded.clamp(-50.0, 50.0),
        (neighborhood_weight / total).clamp(0.0, 1.0),
    ))
}

fn validate_config(config: &DetectChordsConfig) -> Result<(), DetectChordsError> {
    let finite_unit = |value: f32| value.is_finite() && (0.0..=1.0).contains(&value);
    if !(8_000..=48_000).contains(&config.analysis_sample_rate)
        || !config.frame_hop_ms.is_finite()
        || !(10.0..=150.0).contains(&config.frame_hop_ms)
        || config
            .tuning_offset_cents
            .is_some_and(|value| !value.is_finite() || value.abs() > 100.0)
        || !finite_unit(config.harmonic_separation_strength)
        || !config.nnls_lambda.is_finite()
        || !(0.0..=1.0).contains(&config.nnls_lambda)
        || !(1..=16).contains(&config.nnls_iterations)
        || !finite_unit(config.spectral_whitening_strength)
        || !config.bass_weight.is_finite()
        || !(0.0..=4.0).contains(&config.bass_weight)
        || !config.duration_prior_strength.is_finite()
        || !(0.0..=2.0).contains(&config.duration_prior_strength)
        || !config.transition_prior_strength.is_finite()
        || !(0.0..=2.0).contains(&config.transition_prior_strength)
        || !config.boundary_evidence_strength.is_finite()
        || !(0.0..=1.0).contains(&config.boundary_evidence_strength)
        || config.beats_per_bar == 0
        || config.downbeat_position >= config.beats_per_bar
        || !finite_unit(config.downbeat_prior_strength)
        || !finite_unit(config.minimum_confidence)
        || !(1..=64).contains(&config.maximum_duration_beats)
        || !(1..=32).contains(&config.maximum_computational_effort)
    {
        return Err(DetectChordsError::InvalidConfiguration);
    }
    Ok(())
}

fn build_templates(fft_size: usize, sample_rate: u32, tuning_cents: f64) -> Vec<SparseTemplate> {
    let mut result = Vec::with_capacity(NOTE_COUNT);
    let bin_width = sample_rate as f64 / fft_size as f64;
    for midi in MIDI_MIN..=MIDI_MAX {
        let frequency = 440.0 * 2.0f64.powf((midi as f64 - 69.0 + tuning_cents / 100.0) / 12.0);
        let mut dense = vec![0.0f32; fft_size / 2 + 1];
        for harmonic in 1..=10 {
            let partial = frequency * harmonic as f64;
            if partial >= sample_rate as f64 * 0.49 {
                break;
            }
            let center = partial / bin_width;
            let base = center.floor() as i32;
            for bin in (base - 2).max(1)..=(base + 2).min((fft_size / 2) as i32) {
                let distance = bin as f64 - center;
                let coefficient =
                    (-0.5 * (distance / 0.85).powi(2)).exp() as f32 / (harmonic as f32).powf(0.8);
                if coefficient > 1e-5 {
                    dense[bin as usize] += coefficient;
                }
            }
        }
        let norm: f32 = dense.iter().map(|value| value * value).sum();
        let divisor = norm.sqrt().max(1e-8);
        let bins = dense
            .into_iter()
            .enumerate()
            .filter_map(|(bin, value)| {
                if value > 1e-8 {
                    Some((bin, value / divisor))
                } else {
                    None
                }
            })
            .collect();
        result.push(SparseTemplate {
            bins,
            norm: if norm > 1e-12 { 1.0 } else { 0.0 },
        });
    }
    result
}

fn make_candidates(key: u8) -> [Candidate; 7] {
    std::array::from_fn(|index| {
        if let Some(chord) = Chord::ALL.get(index).copied() {
            let root = (key + chord.semitone_offset()) % 12;
            let extension_intervals = match chord {
                Chord::One => [2, 9, 11],
                Chord::TwoMinor => [2, 5, 10],
                Chord::ThreeMinor => [2, 5, 10],
                Chord::Four => [2, 9, 11],
                Chord::Five => [2, 5, 10],
                Chord::SixMinor => [2, 5, 10],
            };
            Candidate {
                chord: Some(chord),
                root,
                tones: chord.intervals().map(|interval| (root + interval) % 12),
                extensions: extension_intervals.map(|interval| (root + interval) % 12),
                competing_third: (root + if chord.is_minor() { 4 } else { 3 }) % 12,
            }
        } else {
            Candidate {
                chord: None,
                root: 0,
                tones: [0; 3],
                extensions: [0; 3],
                competing_third: 0,
            }
        }
    })
}

fn candidate_fit(
    candidate: &Candidate,
    features: &BeatFeatures,
    config: &DetectChordsConfig,
    boundary_likelihood: f64,
) -> f64 {
    let frames = features.frames.max(1) as f64;
    let harmonicity = features.harmonicity / frames;
    if candidate.chord.is_none() {
        let mut pitch_classes = features.chroma.map(|value| value / frames).to_vec();
        pitch_classes.sort_by(f64::total_cmp);
        let concentration = pitch_classes.iter().rev().take(3).sum::<f64>();
        let harmonic_evidence = ((harmonicity - 0.18) / 0.62).clamp(0.0, 1.0)
            * ((concentration - 0.25) / 0.55).clamp(0.0, 1.0);
        let tonal = pitch_classes.last().copied().unwrap_or(0.0);
        let energy = features.energy / frames;
        let baseline = 0.64 - tonal * 0.7 - energy.min(1.0) * 0.08
            + (1.0 - harmonicity.clamp(0.0, 1.0)) * 0.15;
        return (baseline - harmonic_evidence * 0.3).clamp(0.0, 0.7);
    }
    let root = candidate.root as usize;
    let third = candidate.tones[1] as usize;
    let fifth = candidate.tones[2] as usize;
    let root_weight = f64::from(DEFAULT_BASS_WEIGHT);
    let bass_scale = config.bass_weight as f64 / f64::from(DEFAULT_BASS_WEIGHT);
    let root_chroma = features.chroma[root] / frames;
    let third_chroma = features.chroma[third] / frames;
    let fifth_chroma = features.chroma[fifth] / frames;
    let core_coverage =
        (root_chroma * root_weight + third_chroma + fifth_chroma) / (root_weight + 2.0);
    let extension_evidence = candidate
        .extensions
        .iter()
        .map(|pitch| features.chroma[*pitch as usize] / frames)
        .fold(0.0, f64::max);
    let covered = core_coverage.max(core_coverage * 0.9 + extension_evidence * 0.1);
    let nnls_bass =
        (features.bass[root] + features.bass[third] * 0.55 + features.bass[fifth] * 0.4) / frames
            * (features.bass_reliability / frames);
    let spectral_bass = if features.spectral_bass_frames == 0 {
        0.0
    } else {
        let bass_weight = features.spectral_bass_weight.max(1e-12);
        (features.spectral_bass[root]
            + features.spectral_bass[third] * 0.55
            + features.spectral_bass[fifth] * 0.4)
            / bass_weight
            * (features.spectral_bass_reliability / bass_weight)
    };
    let spectral_bass_weight = 0.45 * (1.0 - boundary_likelihood.clamp(0.0, 1.0) * 0.7);
    let bass = nnls_bass * (1.0 - spectral_bass_weight) + spectral_bass * spectral_bass_weight;
    let deep_bass = if features.deep_bass_frames == 0 {
        0.0
    } else {
        (features.deep_bass[root]
            + features.deep_bass[third] * 0.45
            + features.deep_bass[fifth] * 0.3)
            / frames
    };
    let quality = quality_support(candidate, features);
    let core_presence = (root_chroma + third_chroma + fifth_chroma).clamp(0.0, 1.0);
    let root_contrast = root_chroma;
    let quality_confidence = if third_chroma < 0.035 {
        0.72
    } else {
        0.72 + quality * 0.28
    };
    ((covered * 1.65
        + root_contrast * 0.18
        + bass * 0.12 * bass_scale
        + deep_bass * 0.08 * bass_scale
        + harmonicity * 0.12
        + core_presence * 0.12)
        * quality_confidence)
        .clamp(0.0, 1.4)
}

fn feature_prefix(beats: &[BeatFeatures]) -> Vec<BeatFeatures> {
    let mut prefix = Vec::with_capacity(beats.len() + 1);
    prefix.push(BeatFeatures::default());
    for beat in beats {
        let mut total = prefix.last().cloned().unwrap_or_default();
        for pitch in 0..12 {
            total.chroma[pitch] += beat.chroma[pitch];
            total.quality_chroma[pitch] += beat.quality_chroma[pitch];
            total.bass[pitch] += beat.bass[pitch];
            total.deep_bass[pitch] += beat.deep_bass[pitch];
            total.spectral_bass[pitch] += beat.spectral_bass[pitch];
        }
        total.spectral_bass_reliability += beat.spectral_bass_reliability;
        total.spectral_bass_weight += beat.spectral_bass_weight;
        total.energy += beat.energy;
        total.harmonicity += beat.harmonicity;
        total.bass_reliability += beat.bass_reliability;
        total.audio_energy += beat.audio_energy;
        total.audio_samples = total.audio_samples.saturating_add(beat.audio_samples);
        total.deep_bass_frames = total.deep_bass_frames.saturating_add(beat.deep_bass_frames);
        total.spectral_bass_frames = total
            .spectral_bass_frames
            .saturating_add(beat.spectral_bass_frames);
        total.frames = total.frames.saturating_add(beat.frames);
        prefix.push(total);
    }
    prefix
}

fn feature_range(prefix: &[BeatFeatures], start: usize, end: usize) -> BeatFeatures {
    let before = &prefix[start];
    let after = &prefix[end];
    let mut result = BeatFeatures::default();
    for pitch in 0..12 {
        result.chroma[pitch] = after.chroma[pitch] - before.chroma[pitch];
        result.quality_chroma[pitch] = after.quality_chroma[pitch] - before.quality_chroma[pitch];
        result.bass[pitch] = after.bass[pitch] - before.bass[pitch];
        result.deep_bass[pitch] = after.deep_bass[pitch] - before.deep_bass[pitch];
        result.spectral_bass[pitch] = after.spectral_bass[pitch] - before.spectral_bass[pitch];
    }
    result.spectral_bass_reliability =
        after.spectral_bass_reliability - before.spectral_bass_reliability;
    result.spectral_bass_weight = after.spectral_bass_weight - before.spectral_bass_weight;
    result.energy = after.energy - before.energy;
    result.harmonicity = after.harmonicity - before.harmonicity;
    result.bass_reliability = after.bass_reliability - before.bass_reliability;
    result.audio_energy = after.audio_energy - before.audio_energy;
    result.audio_samples = after.audio_samples.saturating_sub(before.audio_samples);
    result.deep_bass_frames = after
        .deep_bass_frames
        .saturating_sub(before.deep_bass_frames);
    result.spectral_bass_frames = after
        .spectral_bass_frames
        .saturating_sub(before.spectral_bass_frames);
    result.frames = after.frames.saturating_sub(before.frames);
    result
}

fn candidate_tone_coverage(candidate: &Candidate, features: &BeatFeatures) -> f64 {
    if features.frames == 0 {
        return 0.0;
    }
    let frames = features.frames as f64;
    let strongest = features.chroma.iter().copied().fold(0.0, f64::max) / frames;
    let threshold = (strongest * 0.07).max(0.035);
    candidate
        .tones
        .iter()
        .filter(|pitch| features.chroma[**pitch as usize] / frames >= threshold)
        .count() as f64
        / candidate.tones.len() as f64
}

struct SegmentEvidenceContext<'a> {
    emissions_scale: f64,
    boundary_likelihoods: &'a [f64],
    feature_prefix: Option<&'a [BeatFeatures]>,
    config: &'a DetectChordsConfig,
}

impl SegmentEvidenceContext<'_> {
    fn bonus(&self, candidate: &Candidate, start: usize, end: usize, local_emission: f64) -> f64 {
        if candidate.chord.is_none() || end <= start + 1 {
            return 0.0;
        }
        let Some(features) = self.feature_prefix else {
            return 0.0;
        };
        let pooled = feature_range(features, start, end);
        let internal_boundaries = &self.boundary_likelihoods[start + 1..end];
        let boundary_strength = if internal_boundaries.is_empty() {
            0.0
        } else {
            internal_boundaries.iter().sum::<f64>() / internal_boundaries.len() as f64
        };
        let pooled_fit = candidate_fit(candidate, &pooled, self.config, boundary_strength);
        let local_fit = local_emission / (end - start) as f64 / self.emissions_scale;
        let pooled_gain = (pooled_fit - local_fit).max(0.0);
        let start_coverage =
            candidate_tone_coverage(candidate, &feature_range(features, start, start + 1));
        let end_coverage =
            candidate_tone_coverage(candidate, &feature_range(features, end - 1, end));
        let coverage_gain = (candidate_tone_coverage(candidate, &pooled)
            - start_coverage.max(end_coverage))
        .max(0.0);
        let consistency = (1.0 - boundary_strength * 0.25).clamp(0.0, 1.0);
        let harmonic_agreement = harmonic_agreement_bonus(
            candidate,
            start,
            end,
            features,
            self.config,
            pooled_fit,
            boundary_strength,
        );
        (pooled_gain * (end - start) as f64 * 0.5 * self.emissions_scale
            + coverage_gain * 3.0
            + harmonic_agreement)
            .clamp(0.0, 2.0)
            * consistency
    }
}

fn harmonic_agreement_bonus(
    candidate: &Candidate,
    start: usize,
    end: usize,
    feature_prefix: &[BeatFeatures],
    config: &DetectChordsConfig,
    pooled_fit: f64,
    boundary_strength: f64,
) -> f64 {
    let Some(chord) = candidate.chord else {
        return 0.0;
    };
    if end < start + 3 {
        return 0.0;
    }
    let key = (candidate.root + 12 - chord.semitone_offset()) % 12;
    let candidates = make_candidates(key);
    let mut agreement = 0.0;
    let mut harmonicity = 0.0;
    let mut local_tone_coverage = 0.0;
    let mut observed = 0usize;
    for beat in start..end {
        let features = feature_range(feature_prefix, beat, beat + 1);
        if features.frames == 0 {
            continue;
        }
        let fit = candidate_fit(candidate, &features, config, 0.0);
        let strongest_other = candidates
            .iter()
            .filter(|other| other.chord.is_some() && other.chord != Some(chord))
            .map(|other| candidate_fit(other, &features, config, 0.0))
            .fold(0.0, f64::max);
        agreement += (fit + 0.025 >= strongest_other) as u8 as f64;
        harmonicity += features.harmonicity / features.frames as f64;
        local_tone_coverage += candidate_tone_coverage(candidate, &features);
        observed += 1;
    }
    if observed < 2 {
        return 0.0;
    }
    let pooled = feature_range(feature_prefix, start, end);
    let none_fit = candidate_fit(candidates.last().unwrap(), &pooled, config, 0.0);
    let agreement = agreement / observed as f64;
    let harmonicity = harmonicity / observed as f64;
    let local_tone_coverage = local_tone_coverage / observed as f64;
    let tone_coverage = candidate_tone_coverage(candidate, &pooled);
    let tonal_support = ((harmonicity - 0.25) / 0.55).clamp(0.0, 1.0);
    let tone_support = ((tone_coverage.min(local_tone_coverage) - 0.4) / 0.6).clamp(0.0, 1.0);
    let relative_support = ((pooled_fit - none_fit + 0.15) / 0.30).clamp(0.0, 1.0);
    let duration_support = ((end - start) as f64 / 4.0).sqrt().clamp(0.5, 1.5);
    let boundary_support = (1.0 - boundary_strength).clamp(0.0, 1.0);
    0.8 * agreement
        * tonal_support
        * tone_support
        * relative_support
        * duration_support
        * boundary_support
}

fn is_confirmed_silence(features: &BeatFeatures) -> bool {
    features.audio_samples > 0 && features.audio_energy / features.audio_samples as f64 <= 1e-12
}

fn has_tonal_evidence(features: &BeatFeatures) -> bool {
    if features.frames == 0 {
        return false;
    }
    let frames = features.frames as f64;
    let strongest_chroma = features.chroma.iter().copied().fold(0.0, f64::max) / frames;
    let harmonicity = features.harmonicity / frames;
    strongest_chroma >= 0.18 && harmonicity >= 0.35
}

fn boundary_likelihood(previous: &BeatFeatures, current: &BeatFeatures) -> f64 {
    if previous.frames == 0 || current.frames == 0 {
        return 0.0;
    }
    let previous_frames = previous.frames as f64;
    let current_frames = current.frames as f64;
    let chroma_distance = (0..12)
        .map(|pitch| {
            (previous.chroma[pitch] / previous_frames - current.chroma[pitch] / current_frames)
                .abs()
        })
        .sum::<f64>()
        * 0.5;
    let bass_distance = (0..12)
        .map(|pitch| {
            (previous.bass[pitch] / previous_frames - current.bass[pitch] / current_frames).abs()
        })
        .sum::<f64>()
        * 0.5;
    let nnls_bass_reliability = ((previous.bass_reliability / previous_frames
        + current.bass_reliability / current_frames)
        * 0.5)
        .clamp(0.0, 1.0);
    let previous_spectral_reliability = if previous.spectral_bass_weight > 1e-12 {
        previous.spectral_bass_reliability / previous.spectral_bass_weight
    } else {
        0.0
    };
    let current_spectral_reliability = if current.spectral_bass_weight > 1e-12 {
        current.spectral_bass_reliability / current.spectral_bass_weight
    } else {
        0.0
    };
    let spectral_bass_reliability =
        ((previous_spectral_reliability + current_spectral_reliability) * 0.5).clamp(0.0, 1.0);
    if spectral_bass_reliability > 0.15 {
        let previous_spectral = if previous.spectral_bass_weight > 1e-12 {
            previous
                .spectral_bass
                .map(|value| value / previous.spectral_bass_weight)
        } else {
            [0.0; 12]
        };
        let current_spectral = if current.spectral_bass_weight > 1e-12 {
            current
                .spectral_bass
                .map(|value| value / current.spectral_bass_weight)
        } else {
            [0.0; 12]
        };
        let spectral_distance = previous_spectral
            .iter()
            .zip(current_spectral.iter())
            .map(|(left, right)| (left - right).abs())
            .sum::<f64>()
            * 0.5;
        (chroma_distance * (0.75 - 0.25 * spectral_bass_reliability)
            + spectral_distance * 0.25 * spectral_bass_reliability
            + bass_distance * nnls_bass_reliability * 0.1)
            .clamp(0.0, 1.0)
    } else {
        (chroma_distance * 0.75 + bass_distance * nnls_bass_reliability * 0.25).clamp(0.0, 1.0)
    }
}

fn boundary_transition_adjustment(
    previous: &Candidate,
    current: &Candidate,
    likelihood: f64,
    config: &DetectChordsConfig,
) -> f64 {
    if previous.chord == current.chord {
        0.0
    } else {
        (likelihood.clamp(0.0, 1.0) * 2.0 - 1.0) * config.boundary_evidence_strength as f64 * 0.3
    }
}

fn segment_prior(
    start: usize,
    duration: usize,
    beat_count: usize,
    config: &DetectChordsConfig,
    rhythm: Option<&SegmentRhythmPriors>,
) -> f64 {
    let censored_duration = start == 0 || start + duration == beat_count;
    let duration_prior = if censored_duration {
        0.0
    } else {
        -config.duration_prior_strength as f64
            * (duration as f64 / config.beats_per_bar as f64).ln().abs()
            * 0.35
    };
    duration_prior
        + rhythm.map_or(0.0, |priors| {
            priors.score(start, duration, censored_duration, config)
        })
}

fn transition_with_boundary(
    previous: &Candidate,
    current: &Candidate,
    boundary: f64,
    config: &DetectChordsConfig,
) -> f64 {
    transition_score(previous, current, config)
        + boundary_transition_adjustment(previous, current, boundary, config)
}

fn transition_with_feature_evidence(
    previous: &Candidate,
    current: &Candidate,
    boundary: f64,
    beat: usize,
    candidates: &[Candidate],
    feature_prefix: Option<&[BeatFeatures]>,
    config: &DetectChordsConfig,
) -> f64 {
    if previous.chord == current.chord {
        return transition_with_boundary(previous, current, boundary, config);
    }
    let Some(prefix) = feature_prefix else {
        return transition_with_boundary(previous, current, boundary, config);
    };
    let features = feature_range(prefix, beat, beat + 1);
    if previous.chord.is_some() && current.chord.is_some() {
        if features.frames == 0 {
            return transition_with_boundary(previous, current, boundary, config);
        }
        let (previous_bass, previous_reliability) = candidate_bass_evidence(previous, &features);
        let (current_bass, current_reliability) = candidate_bass_evidence(current, &features);
        if previous_reliability.max(current_reliability) < 0.1 {
            return transition_with_boundary(previous, current, boundary, config);
        }
        if boundary >= 0.35 || current_bass >= previous_bass {
            return transition_with_boundary(previous, current, boundary, config);
        }
        let local_change_evidence =
            ((current_bass - previous_bass) * EMISSION_SCALE * 1.5).clamp(-0.6, 0.0);
        return transition_with_boundary(previous, current, boundary, config)
            + local_change_evidence;
    }
    let Some(none_index) = candidates
        .iter()
        .position(|candidate| candidate.chord.is_none())
    else {
        return transition_with_boundary(previous, current, boundary, config);
    };
    let no_chord_fit = candidate_fit(&candidates[none_index], &features, config, boundary);
    let chord_candidate = if current.chord.is_some() {
        current
    } else {
        previous
    };
    let chord_fit = candidate_fit(chord_candidate, &features, config, boundary);
    let evidence = if current.chord.is_some() {
        chord_fit - no_chord_fit
    } else {
        no_chord_fit - chord_fit
    };
    let support = 1.0 / (1.0 + (-evidence * 8.0).exp());
    let crossing_penalty = -(0.25 - 0.21 * support) * config.transition_prior_strength as f64;
    crossing_penalty + boundary_transition_adjustment(previous, current, boundary, config)
}

fn candidate_bass_evidence(candidate: &Candidate, features: &BeatFeatures) -> (f64, f64) {
    let Some(_) = candidate.chord else {
        return (0.0, 0.0);
    };
    let frames = features.frames.max(1) as f64;
    let nnls_reliability = (features.bass_reliability / frames).clamp(0.0, 1.0);
    let nnls = (features.bass[candidate.root as usize]
        + features.bass[candidate.tones[1] as usize] * 0.55
        + features.bass[candidate.tones[2] as usize] * 0.4)
        / frames;
    let spectral_reliability = if features.spectral_bass_weight > 1e-12 {
        (features.spectral_bass_reliability / features.spectral_bass_weight).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let spectral = if features.spectral_bass_weight > 1e-12 {
        (features.spectral_bass[candidate.root as usize]
            + features.spectral_bass[candidate.tones[1] as usize] * 0.55
            + features.spectral_bass[candidate.tones[2] as usize] * 0.4)
            / features.spectral_bass_weight
    } else {
        0.0
    };
    (
        nnls * nnls_reliability + spectral * spectral_reliability,
        nnls_reliability.max(spectral_reliability),
    )
}

fn log_add_exp(left: f64, right: f64) -> f64 {
    if left == f64::NEG_INFINITY {
        return right;
    }
    if right == f64::NEG_INFINITY {
        return left;
    }
    let maximum = left.max(right);
    maximum + ((left - maximum).exp() + (right - maximum).exp()).ln()
}

fn below_minimum_confidence(contextual: f32, acoustic: f32, minimum: f32) -> bool {
    contextual < minimum || acoustic < minimum
}

fn quality_support(candidate: &Candidate, features: &BeatFeatures) -> f64 {
    let Some(_) = candidate.chord else {
        return 1.0;
    };
    let frames = features.frames.max(1) as f64;
    let correct = features.quality_chroma[candidate.tones[1] as usize] / frames;
    let competing = features.quality_chroma[candidate.competing_third as usize] / frames;
    if correct + competing < 0.07 {
        0.55
    } else {
        correct / (correct + competing + 0.05)
    }
}

fn chord_tone_reliability(candidate: &Candidate, features: &BeatFeatures) -> f64 {
    if candidate.chord.is_none() {
        return 1.0;
    }
    let frames = features.frames.max(1) as f64;
    let threshold =
        (features.chroma.iter().copied().fold(0.0, f64::max) / frames * 0.07).max(0.035);
    let present = candidate
        .tones
        .iter()
        .filter(|pitch| features.chroma[**pitch as usize] / frames >= threshold)
        .count();
    match present {
        0 => 0.25,
        1 => 0.25,
        2 => 0.6,
        _ => 1.0,
    }
}

fn transition_score(previous: &Candidate, current: &Candidate, config: &DetectChordsConfig) -> f64 {
    let (Some(a), Some(b)) = (previous.chord, current.chord) else {
        return if previous.chord.is_none() && current.chord.is_none() {
            0.0
        } else {
            -0.3 * config.transition_prior_strength as f64
        };
    };
    if a == b {
        return 0.0;
    }
    let movement = (b.semitone_offset() + 12 - a.semitone_offset()) % 12;
    let progression = if movement == 5 || movement == 7 {
        0.22
    } else if movement == 2 || movement == 9 {
        0.12
    } else {
        0.0
    };
    let cadence = a == Chord::Five && b == Chord::One;
    (-0.3 + progression + if cadence { 0.18 } else { 0.0 })
        * config.transition_prior_strength as f64
}

#[cfg(test)]
fn decode_semi_markov(
    emissions: &[f64],
    boundary_likelihoods: &[f64],
    beat_count: usize,
    candidates: &[Candidate],
    config: &DetectChordsConfig,
) -> Result<(Vec<usize>, f64), DetectChordsError> {
    decode_semi_markov_with_context(
        emissions,
        boundary_likelihoods,
        beat_count,
        candidates,
        config,
        None,
        None,
    )
}

fn decode_semi_markov_with_context(
    emissions: &[f64],
    boundary_likelihoods: &[f64],
    beat_count: usize,
    candidates: &[Candidate],
    config: &DetectChordsConfig,
    feature_prefix: Option<&[BeatFeatures]>,
    rhythm: Option<&SegmentRhythmPriors>,
) -> Result<(Vec<usize>, f64), DetectChordsError> {
    let candidate_count = candidates.len();
    let max_duration = config.maximum_duration_beats.min(beat_count.max(1));
    let mut prefix = vec![0.0f64; candidate_count * (beat_count + 1)];
    for candidate in 0..candidate_count {
        for beat in 0..beat_count {
            let index = candidate * (beat_count + 1) + beat;
            prefix[index + 1] = prefix[index] + emissions[beat * candidate_count + candidate];
        }
    }
    let segment_evidence = SegmentEvidenceContext {
        emissions_scale: EMISSION_SCALE,
        boundary_likelihoods,
        feature_prefix,
        config,
    };
    let mut dp = vec![f64::NEG_INFINITY; (beat_count + 1) * candidate_count];
    let mut back_duration = vec![0u16; (beat_count + 1) * candidate_count];
    let mut back_previous = vec![usize::MAX; (beat_count + 1) * candidate_count];
    let mut incoming = vec![f64::NEG_INFINITY; (beat_count + 1) * candidate_count];
    let mut incoming_previous = vec![usize::MAX; (beat_count + 1) * candidate_count];
    for score in dp.iter_mut().take(candidate_count) {
        *score = 0.0;
    }
    for end in 1..=beat_count {
        for current in 0..candidate_count {
            let mut best = f64::NEG_INFINITY;
            let mut best_duration = 1usize;
            let mut best_previous = usize::MAX;
            for duration in 1..=max_duration.min(end) {
                let start = end - duration;
                let emission_index = current * (beat_count + 1);
                let segment_emission =
                    prefix[emission_index + end] - prefix[emission_index + start];
                let duration_prior = segment_prior(start, duration, beat_count, config, rhythm);
                let contextual_evidence =
                    segment_evidence.bonus(&candidates[current], start, end, segment_emission);
                let score = if start == 0 {
                    segment_emission + duration_prior + contextual_evidence
                } else {
                    incoming[start * candidate_count + current]
                        + segment_emission
                        + duration_prior
                        + contextual_evidence
                };
                if score > best {
                    best = score;
                    best_duration = duration;
                    best_previous = if start == 0 {
                        usize::MAX
                    } else {
                        incoming_previous[start * candidate_count + current]
                    };
                }
            }
            let index = end * candidate_count + current;
            dp[index] = best;
            back_duration[index] = best_duration as u16;
            back_previous[index] = best_previous;
        }
        for current in 0..candidate_count {
            let mut best = f64::NEG_INFINITY;
            let mut best_previous = usize::MAX;
            let row = end * candidate_count;
            for previous in 0..candidate_count {
                let boundary = boundary_likelihoods.get(end).copied().unwrap_or(0.0);
                let score = dp[row + previous]
                    + transition_with_feature_evidence(
                        &candidates[previous],
                        &candidates[current],
                        boundary,
                        end.min(beat_count.saturating_sub(1)),
                        candidates,
                        feature_prefix,
                        config,
                    );
                if score > best {
                    best = score;
                    best_previous = previous;
                }
            }
            incoming[row + current] = best;
            incoming_previous[row + current] = best_previous;
        }
    }
    let final_row = beat_count * candidate_count;
    let mut state = (0..candidate_count)
        .max_by(|a, b| {
            dp[final_row + *a]
                .total_cmp(&dp[final_row + *b])
                .then_with(|| b.cmp(a))
        })
        .ok_or(DetectChordsError::AnalysisFailed)?;
    let objective = dp[final_row + state];
    let mut decoded = vec![0usize; beat_count];
    let mut end = beat_count;
    while end > 0 {
        let index = end * candidate_count + state;
        let duration = (back_duration[index] as usize).max(1).min(end);
        let start = end - duration;
        for item in &mut decoded[start..end] {
            *item = state;
        }
        let previous = back_previous[index];
        end = start;
        if end > 0 {
            state = if previous == usize::MAX {
                state
            } else {
                previous
            };
        }
    }
    Ok((decoded, objective))
}

#[cfg(test)]
fn semi_markov_marginals(
    emissions: &[f64],
    boundary_likelihoods: &[f64],
    beat_count: usize,
    candidates: &[Candidate],
    config: &DetectChordsConfig,
) -> Result<Vec<f64>, DetectChordsError> {
    semi_markov_marginals_with_context(
        emissions,
        boundary_likelihoods,
        beat_count,
        candidates,
        config,
        None,
        None,
    )
}

fn semi_markov_marginals_with_context(
    emissions: &[f64],
    boundary_likelihoods: &[f64],
    beat_count: usize,
    candidates: &[Candidate],
    config: &DetectChordsConfig,
    feature_prefix: Option<&[BeatFeatures]>,
    rhythm: Option<&SegmentRhythmPriors>,
) -> Result<Vec<f64>, DetectChordsError> {
    let candidate_count = candidates.len();
    if beat_count == 0 || emissions.len() != beat_count * candidate_count {
        return Err(DetectChordsError::AnalysisFailed);
    }
    let max_duration = config.maximum_duration_beats.min(beat_count);
    let stride = candidate_count;
    let mut prefix = vec![0.0f64; candidate_count * (beat_count + 1)];
    for candidate in 0..candidate_count {
        for beat in 0..beat_count {
            let index = candidate * (beat_count + 1) + beat;
            prefix[index + 1] = prefix[index] + emissions[beat * candidate_count + candidate];
        }
    }
    let segment_evidence = SegmentEvidenceContext {
        emissions_scale: EMISSION_SCALE,
        boundary_likelihoods,
        feature_prefix,
        config,
    };
    let mut forward = vec![f64::NEG_INFINITY; (beat_count + 1) * stride];
    let mut start_scores = vec![f64::NEG_INFINITY; candidate_count];
    for start in 0..beat_count {
        start_scores.fill(f64::NEG_INFINITY);
        for current in 0..candidate_count {
            if start == 0 {
                start_scores[current] = 0.0;
            } else {
                let boundary = boundary_likelihoods.get(start).copied().unwrap_or(0.0);
                for previous in 0..candidate_count {
                    let score = forward[start * stride + previous]
                        + transition_with_feature_evidence(
                            &candidates[previous],
                            &candidates[current],
                            boundary,
                            start,
                            candidates,
                            feature_prefix,
                            config,
                        );
                    start_scores[current] = log_add_exp(start_scores[current], score);
                }
            }
            let max_length = max_duration.min(beat_count - start);
            for duration in 1..=max_length {
                let end = start + duration;
                let emission_index = current * (beat_count + 1);
                let emission = prefix[emission_index + end] - prefix[emission_index + start];
                let evidence = segment_evidence.bonus(&candidates[current], start, end, emission);
                let score = start_scores[current]
                    + emission
                    + segment_prior(start, duration, beat_count, config, rhythm)
                    + evidence;
                let index = end * stride + current;
                forward[index] = log_add_exp(forward[index], score);
            }
        }
    }
    let partition = (0..candidate_count)
        .map(|candidate| forward[beat_count * stride + candidate])
        .fold(f64::NEG_INFINITY, log_add_exp);
    if !partition.is_finite() {
        return Err(DetectChordsError::AnalysisFailed);
    }
    let mut backward = vec![f64::NEG_INFINITY; (beat_count + 1) * stride];
    for candidate in 0..candidate_count {
        backward[beat_count * stride + candidate] = 0.0;
    }
    for start in (0..beat_count).rev() {
        let max_length = max_duration.min(beat_count - start);
        for previous in 0..candidate_count {
            let boundary = boundary_likelihoods.get(start).copied().unwrap_or(0.0);
            let mut total = f64::NEG_INFINITY;
            for current in 0..candidate_count {
                let transition = if start == 0 {
                    0.0
                } else {
                    transition_with_feature_evidence(
                        &candidates[previous],
                        &candidates[current],
                        boundary,
                        start,
                        candidates,
                        feature_prefix,
                        config,
                    )
                };
                for duration in 1..=max_length {
                    let end = start + duration;
                    let emission_index = current * (beat_count + 1);
                    let emission = prefix[emission_index + end] - prefix[emission_index + start];
                    let score = transition
                        + emission
                        + segment_prior(start, duration, beat_count, config, rhythm)
                        + segment_evidence.bonus(&candidates[current], start, end, emission)
                        + backward[end * stride + current];
                    total = log_add_exp(total, score);
                }
            }
            backward[start * stride + previous] = total;
        }
    }
    let mut differences = vec![0.0f64; candidate_count * (beat_count + 1)];
    start_scores.fill(f64::NEG_INFINITY);
    for start in 0..beat_count {
        start_scores.fill(f64::NEG_INFINITY);
        for current in 0..candidate_count {
            if start == 0 {
                start_scores[current] = 0.0;
            } else {
                let boundary = boundary_likelihoods.get(start).copied().unwrap_or(0.0);
                for previous in 0..candidate_count {
                    let score = forward[start * stride + previous]
                        + transition_with_feature_evidence(
                            &candidates[previous],
                            &candidates[current],
                            boundary,
                            start,
                            candidates,
                            feature_prefix,
                            config,
                        );
                    start_scores[current] = log_add_exp(start_scores[current], score);
                }
            }
            for duration in 1..=max_duration.min(beat_count - start) {
                let end = start + duration;
                let emission_index = current * (beat_count + 1);
                let emission = prefix[emission_index + end] - prefix[emission_index + start];
                let log_probability = start_scores[current]
                    + emission
                    + segment_prior(start, duration, beat_count, config, rhythm)
                    + segment_evidence.bonus(&candidates[current], start, end, emission)
                    + backward[end * stride + current]
                    - partition;
                let probability = log_probability.exp().clamp(0.0, 1.0);
                let difference = &mut differences[current * (beat_count + 1)..];
                difference[start] += probability;
                difference[end] -= probability;
            }
        }
    }
    let mut marginals = vec![0.0f64; beat_count * candidate_count];
    for candidate in 0..candidate_count {
        let difference = &differences[candidate * (beat_count + 1)..];
        let mut probability = 0.0;
        for beat in 0..beat_count {
            probability += difference[beat];
            marginals[beat * candidate_count + candidate] = probability.clamp(0.0, 1.0);
        }
    }
    Ok(marginals)
}

fn chroma_similarity(left: &BeatFeatures, right: &BeatFeatures) -> f64 {
    if left.frames == 0 || right.frames == 0 {
        return 0.0;
    }
    let left_norm = left
        .chroma
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    let right_norm = right
        .chroma
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    if left_norm <= 1e-12 || right_norm <= 1e-12 {
        return 0.0;
    }
    (left
        .chroma
        .iter()
        .zip(right.chroma.iter())
        .map(|(a, b)| a * b)
        .sum::<f64>()
        / (left_norm * right_norm))
        .clamp(0.0, 1.0)
}

fn repeated_passage_similarity(beats: &[BeatFeatures], left: usize, right: usize) -> f64 {
    let mut weighted_similarity = 0.0;
    let mut total_weight = 0.0;
    for (offset, weight) in [(-2isize, 0.1), (-1isize, 0.2), (0, 0.4), (1, 0.2), (2, 0.1)] {
        let left_index = left as isize + offset;
        let right_index = right as isize + offset;
        if left_index < 0
            || right_index < 0
            || left_index as usize >= beats.len()
            || right_index as usize >= beats.len()
        {
            continue;
        }
        weighted_similarity +=
            weight * chroma_similarity(&beats[left_index as usize], &beats[right_index as usize]);
        total_weight += weight;
    }
    if total_weight <= 0.0 {
        0.0
    } else {
        weighted_similarity / total_weight
    }
}

fn repetition_refined_emissions(
    emissions: &[f64],
    contextual_marginals: &[f64],
    decoded: &[usize],
    beats: &[BeatFeatures],
    candidates: &[Candidate],
    computational_effort: usize,
    beats_per_bar: u8,
) -> (Vec<f64>, RepetitionRefinementStats) {
    let candidate_count = candidates.len();
    let mut refined = emissions.to_vec();
    let horizon = computational_effort.saturating_mul(64).clamp(64, 512);
    let passage_span = usize::from(beats_per_bar).saturating_mul(2).max(4);
    let minimum_separation = passage_span;
    let passage_count = beats.len().div_ceil(passage_span);
    let mut transfer = vec![0.0f64; candidate_count * passage_count];
    let mut support_by_candidate = vec![0.0f64; candidate_count];
    let mut eligible_sources = vec![false; beats.len()];
    let mut supported_target_beats = 0usize;
    for target in 0..beats.len() {
        if is_confirmed_silence(&beats[target]) || !has_tonal_evidence(&beats[target]) {
            continue;
        }
        let row = target * candidate_count;
        let mut local_scores = (0..candidate_count)
            .filter(|candidate| candidates[*candidate].chord.is_some())
            .map(|candidate| emissions[row + candidate])
            .collect::<Vec<_>>();
        local_scores.sort_by(f64::total_cmp);
        let local_margin = if local_scores.len() >= 2 {
            (local_scores[local_scores.len() - 1] - local_scores[local_scores.len() - 2])
                / EMISSION_SCALE
        } else {
            0.0
        };
        if local_margin >= 0.2 {
            continue;
        }
        transfer.fill(0.0);
        let first = target.saturating_sub(horizon);
        let last = (target + horizon).min(beats.len() - 1);
        let mut source = first;
        while source <= last {
            if source.abs_diff(target) >= minimum_separation {
                let state = decoded[source];
                if candidates[state].chord.is_some() && has_tonal_evidence(&beats[source]) {
                    let source_probability = contextual_marginals[source * candidate_count + state];
                    if source_probability >= 0.12 {
                        let source_row = source * candidate_count;
                        let source_fit = emissions[source_row + state] / EMISSION_SCALE;
                        let source_alternative = (0..candidate_count)
                            .filter(|candidate| *candidate != state)
                            .map(|candidate| emissions[source_row + candidate] / EMISSION_SCALE)
                            .fold(0.0f64, f64::max);
                        let source_margin = source_fit - source_alternative;
                        if source_fit >= 0.3 && source_margin >= 0.025 {
                            let similarity = repeated_passage_similarity(beats, target, source);
                            if similarity >= 0.76 {
                                let certainty = (0.35 + source_probability * 0.65)
                                    * ((source_margin - 0.015) / 0.22).clamp(0.0, 1.0);
                                let evidence =
                                    ((similarity - 0.70) / 0.30).clamp(0.0, 1.0) * certainty * 0.55;
                                let passage = source / passage_span;
                                let slot = state * passage_count + passage;
                                transfer[slot] = transfer[slot].max(evidence);
                                eligible_sources[source] = true;
                            }
                        }
                    }
                }
            }
            source += 1;
        }
        support_by_candidate.fill(0.0);
        for (candidate, support) in support_by_candidate.iter_mut().enumerate() {
            let start = candidate * passage_count;
            let candidate_transfer = &transfer[start..start + passage_count];
            let mut strongest = 0.0f64;
            let mut second = 0.0f64;
            for value in candidate_transfer.iter().copied() {
                if value > strongest {
                    second = strongest;
                    strongest = value;
                } else if value > second {
                    second = value;
                }
            }
            *support = (strongest + second * 0.35).min(0.65);
        }
        let mut strongest = None;
        let mut strongest_value = 0.0;
        let mut second_value = 0.0;
        for (candidate, value) in support_by_candidate.iter().copied().enumerate() {
            if value > strongest_value {
                second_value = strongest_value;
                strongest_value = value;
                strongest = Some(candidate);
            } else if value > second_value {
                second_value = value;
            }
        }
        if let Some(candidate) = strongest.filter(|_| strongest_value - second_value >= 0.08) {
            refined[row + candidate] += strongest_value;
            supported_target_beats += 1;
        }
    }
    let eligible_source_beats = eligible_sources
        .iter()
        .filter(|eligible| **eligible)
        .count();
    let eligible_source_passages = eligible_sources
        .iter()
        .enumerate()
        .filter(|(index, eligible)| **eligible && (*index == 0 || !eligible_sources[*index - 1]))
        .count();
    (
        refined,
        RepetitionRefinementStats {
            eligible_source_beats,
            eligible_source_passages,
            supported_target_beats,
            changed_labels: 0,
        },
    )
}

fn build_result(analyzer: ChordStreamAnalyzer) -> Result<DetectChordsResult, DetectChordsError> {
    let ChordStreamAnalyzer {
        beat_positions,
        key,
        config,
        input_samples,
        beats,
        tuning_adjusted,
        tuning_histogram,
        tuning_evidence_frames,
        applied_tuning_offset_cents,
        ..
    } = analyzer;
    let candidates = make_candidates(key);
    let beat_count = beats.len();
    let candidate_count = candidates.len();
    let mut boundary_likelihoods = vec![0.0; beat_count];
    for beat in 1..beat_count {
        boundary_likelihoods[beat] = boundary_likelihood(&beats[beat - 1], &beats[beat]);
    }
    let mut emissions = vec![0.0f64; beat_count * candidate_count];
    for beat in 0..beat_count {
        for (candidate_index, candidate) in candidates.iter().enumerate() {
            let fit = candidate_fit(candidate, &beats[beat], &config, boundary_likelihoods[beat]);
            let score = if is_confirmed_silence(&beats[beat]) {
                if candidate.chord.is_none() {
                    0.0
                } else {
                    -10.0
                }
            } else {
                fit * EMISSION_SCALE
            };
            emissions[beat * candidate_count + candidate_index] = score;
        }
    }
    let feature_prefix = feature_prefix(&beats);
    let rhythm =
        estimate_segment_rhythm_priors(&beats, &boundary_likelihoods, &candidates, &config);
    let (mut decoded, _) = decode_semi_markov_with_context(
        &emissions,
        &boundary_likelihoods,
        beat_count,
        &candidates,
        &config,
        Some(&feature_prefix),
        rhythm.as_ref(),
    )?;
    let mut contextual_marginals = semi_markov_marginals_with_context(
        &emissions,
        &boundary_likelihoods,
        beat_count,
        &candidates,
        &config,
        Some(&feature_prefix),
        rhythm.as_ref(),
    )?;
    let mut repetition_refinement = None;
    if config.repetition_refinement {
        let initial_decoded = decoded.clone();
        let (refined_emissions, mut stats) = repetition_refined_emissions(
            &emissions,
            &contextual_marginals,
            &decoded,
            &beats,
            &candidates,
            config.maximum_computational_effort,
            config.beats_per_bar,
        );
        emissions = refined_emissions;
        decoded = decode_semi_markov_with_context(
            &emissions,
            &boundary_likelihoods,
            beat_count,
            &candidates,
            &config,
            Some(&feature_prefix),
            rhythm.as_ref(),
        )?
        .0;
        contextual_marginals = semi_markov_marginals_with_context(
            &emissions,
            &boundary_likelihoods,
            beat_count,
            &candidates,
            &config,
            Some(&feature_prefix),
            rhythm.as_ref(),
        )?;
        stats.changed_labels = decoded
            .iter()
            .zip(initial_decoded.iter())
            .filter(|(refined, initial)| refined != initial)
            .count();
        repetition_refinement = Some(stats);
    }
    let mut output_beats = Vec::with_capacity(beat_count);
    let mut previous_chord: Option<Chord> = None;
    for beat in 0..beat_count {
        let selected_index = decoded[beat];
        let candidate = &candidates[selected_index];
        let selected_emission = emissions[beat * candidate_count + selected_index];
        let selected_fit = (selected_emission / EMISSION_SCALE) as f32;
        let acoustic_alternative_fit = (0..candidate_count)
            .filter(|candidate_index| *candidate_index != selected_index)
            .map(|candidate_index| {
                (emissions[beat * candidate_count + candidate_index] / EMISSION_SCALE) as f32
            })
            .fold(0.0f32, f32::max);
        let contextual_confidence =
            contextual_marginals[beat * candidate_count + selected_index].clamp(0.0, 1.0) as f32;
        let acoustic_confidence = (sigmoid((selected_fit - acoustic_alternative_fit) * 1.15)
            * selected_fit.clamp(0.0, 1.0)
            * quality_support(candidate, &beats[beat]) as f32
            * chord_tone_reliability(candidate, &beats[beat]) as f32)
            .clamp(0.0, 1.0);
        let contextual_alternative_index = (0..candidate_count)
            .filter(|candidate_index| *candidate_index != selected_index)
            .max_by(|left, right| {
                contextual_marginals[beat * candidate_count + *left]
                    .total_cmp(&contextual_marginals[beat * candidate_count + *right])
            })
            .unwrap_or(selected_index);
        let chord = candidate.chord;
        let next_sample = beat_positions
            .get(beat + 1)
            .copied()
            .unwrap_or(input_samples);
        let observation = if is_confirmed_silence(&beats[beat]) {
            BeatObservation::Silence
        } else if chord.is_none() {
            if has_tonal_evidence(&beats[beat]) {
                BeatObservation::UncertainChord
            } else {
                BeatObservation::NonHarmonic
            }
        } else if below_minimum_confidence(
            contextual_confidence,
            acoustic_confidence,
            config.minimum_confidence,
        ) {
            BeatObservation::UncertainChord
        } else {
            BeatObservation::Chord
        };
        let is_silence = observation == BeatObservation::Silence;
        let confidence = if is_silence {
            0.0
        } else {
            (contextual_confidence
                * acoustic_confidence
                * if observation == BeatObservation::Chord {
                    0.92
                } else {
                    0.55
                })
            .clamp(0.0, 1.0)
        };
        let is_change = beat == 0 || chord != previous_chord;
        output_beats.push(BeatChord {
            beat_index: beat,
            start_sample: beat_positions[beat],
            end_sample: next_sample,
            chord,
            confidence,
            acoustic_confidence: if is_silence { 0.0 } else { acoustic_confidence },
            alternative_chord: if is_silence {
                None
            } else {
                candidates[contextual_alternative_index].chord
            },
            alternative_score: if is_silence {
                None
            } else {
                Some(
                    contextual_marginals[beat * candidate_count + contextual_alternative_index]
                        .clamp(0.0, 1.0) as f32,
                )
            },
            is_chord_change: is_change,
            is_uncertain: observation == BeatObservation::UncertainChord,
            observation,
        });
        previous_chord = chord;
    }
    let mut segments: Vec<ChordSegment> = Vec::new();
    for beat in &output_beats {
        let same = segments
            .last()
            .is_some_and(|segment| segment.chord == beat.chord);
        if same {
            let segment = segments.last_mut().unwrap();
            segment.end_beat = beat.beat_index + 1;
            segment.end_sample = beat.end_sample;
            segment.confidence = ((segment.confidence
                * (segment.end_beat - segment.start_beat - 1) as f32)
                + beat.confidence)
                / (segment.end_beat - segment.start_beat) as f32;
        } else {
            segments.push(ChordSegment {
                start_beat: beat.beat_index,
                end_beat: beat.beat_index + 1,
                start_sample: beat.start_sample,
                end_sample: beat.end_sample,
                chord: beat.chord,
                confidence: beat.confidence,
            });
        }
    }
    let confidence = if output_beats.is_empty() {
        0.0
    } else {
        output_beats
            .iter()
            .map(|beat| beat.confidence as f64)
            .sum::<f64>() as f32
            / output_beats.len() as f32
    };
    let tuning_offset_cents = applied_tuning_offset_cents;
    let tuning_confidence = if config.tuning_offset_cents.is_some() {
        1.0
    } else if tuning_adjusted {
        estimate_tuning_cents(&tuning_histogram)
            .filter(|(estimate, _)| *estimate == applied_tuning_offset_cents as f64)
            .map(|(_, consistency)| {
                (consistency * (tuning_evidence_frames as f64 / 24.0).min(1.0)) as f32
            })
            .unwrap_or(0.0)
    } else {
        0.0
    };
    Ok(DetectChordsResult {
        beats: output_beats,
        segments,
        confidence: confidence.clamp(0.0, 1.0),
        tuning_offset_cents,
        tuning_confidence: tuning_confidence.clamp(0.0, 1.0),
        pre_beat_samples: beat_positions[0],
        repetition_refinement,
    })
}

fn sigmoid(value: f32) -> f32 {
    if value >= 0.0 {
        1.0 / (1.0 + (-value).exp())
    } else {
        let exp = value.exp();
        exp / (1.0 + exp)
    }
}

pub fn detect_chords(
    samples: &[f32],
    sample_rate: u32,
    bpm: f64,
    beat_offset_samples: u32,
    key: u8,
    config: &DetectChordsConfig,
) -> Result<DetectChordsResult, DetectChordsError> {
    let mut analyzer =
        ChordStreamAnalyzer::new(sample_rate, bpm, beat_offset_samples, key, config)?;
    analyzer.process_chunk(samples)?;
    analyzer.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_voicing(
        root: u8,
        intervals: &[u8],
        bass: u8,
        extras: &[u8],
        sample_rate: u32,
        seconds: f32,
    ) -> Vec<f32> {
        let count = (sample_rate as f32 * seconds) as usize;
        let mut notes = Vec::with_capacity(intervals.len() + extras.len() + 1);
        notes.push((36 + bass as i32, 0.32));
        notes.extend(
            intervals
                .iter()
                .map(|interval| (48 + ((root + *interval) % 12) as i32, 0.16)),
        );
        notes.extend(
            extras
                .iter()
                .map(|interval| (60 + ((root + *interval) % 12) as i32, 0.08)),
        );
        (0..count)
            .map(|index| {
                let time = index as f32 / sample_rate as f32;
                let envelope = (1.0 - (-time * 38.0).exp()) * (0.85 + 0.15 * (-time * 0.4).exp());
                let value = notes
                    .iter()
                    .enumerate()
                    .map(|(voice, (midi, amplitude))| {
                        let frequency = 440.0f32 * 2.0f32.powf((*midi as f32 - 69.0) / 12.0);
                        (1..=5)
                            .map(|harmonic| {
                                (2.0 * std::f32::consts::PI * frequency * harmonic as f32 * time)
                                    .sin()
                                    * amplitude
                                    / (harmonic as f32).powf(0.82)
                                    / (1.0 + voice as f32 * 0.08)
                            })
                            .sum::<f32>()
                    })
                    .sum::<f32>();
                value * envelope * 0.35
            })
            .collect()
    }

    fn synth_chord(chord: Chord, key: u8, sample_rate: u32, seconds: f32) -> Vec<f32> {
        let root = chord.root(key);
        synth_voicing(root, &chord.intervals(), root, &[], sample_rate, seconds)
    }

    fn synth_midi_notes(notes: &[(i32, f32)], sample_rate: u32, seconds: f32) -> Vec<f32> {
        (0..(sample_rate as f32 * seconds) as usize)
            .map(|index| {
                let time = index as f32 / sample_rate as f32;
                notes
                    .iter()
                    .map(|(midi, amplitude)| {
                        let frequency = 440.0 * 2.0f32.powf((*midi as f32 - 69.0) / 12.0);
                        (1..=8)
                            .map(|harmonic| {
                                (2.0 * std::f32::consts::PI * frequency * harmonic as f32 * time)
                                    .sin()
                                    * amplitude
                                    / (harmonic as f32).powf(0.82)
                            })
                            .sum::<f32>()
                    })
                    .sum::<f32>()
                    * 0.3
            })
            .collect()
    }

    fn add_dense_percussion(samples: &mut [f32], sample_rate: u32) {
        let pulse_interval = (sample_rate / 4).max(1) as usize;
        let pulse_length = (sample_rate / 180).max(1) as usize;
        let mut random = 0x517c_c1b7u32;
        for pulse in (0..samples.len()).step_by(pulse_interval) {
            for offset in 0..pulse_length.min(samples.len() - pulse) {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let noise = random as i32 as f32 / i32::MAX as f32;
                let envelope = 1.0 - offset as f32 / pulse_length as f32;
                samples[pulse + offset] += noise * envelope * 0.42;
            }
        }
    }

    fn synth_inharmonic_piano_chord(chord: Chord, key: u8, sample_rate: u32) -> Vec<f32> {
        let root = i32::from(chord.root(key));
        let mut notes = vec![(36 + root, 0.24, 0.00018)];
        notes.extend(chord.intervals().map(|interval| {
            let midi = 48 + root + i32::from(interval);
            (midi, if interval == 0 { 0.15 } else { 0.12 }, 0.00024)
        }));
        let count = sample_rate as usize / 2;
        (0..count)
            .map(|index| {
                let time = index as f64 / sample_rate as f64;
                notes
                    .iter()
                    .enumerate()
                    .map(|(voice, (midi, amplitude, inharmonicity))| {
                        let fundamental = 440.0 * 2.0f64.powf((*midi as f64 - 69.0) / 12.0);
                        let envelope = (1.0 - (-time * 100.0).exp())
                            * (-time * (0.35 + voice as f64 * 0.12)).exp();
                        (1..=9)
                            .map(|harmonic| {
                                let harmonic = harmonic as f64;
                                let frequency = fundamental
                                    * harmonic
                                    * (1.0 + inharmonicity * harmonic * harmonic).sqrt();
                                let phase = 2.0 * std::f64::consts::PI * frequency * time
                                    + voice as f64 * 0.37;
                                phase.sin() * *amplitude as f64 * envelope / harmonic.powf(1.35)
                            })
                            .sum::<f64>()
                    })
                    .sum::<f64>() as f32
                    * 0.3
            })
            .collect()
    }

    fn synth_tuned_triad(sample_rate: u32, seconds: f32, cents: f32) -> Vec<f32> {
        let frequencies = [60u8, 64, 67]
            .map(|midi| 440.0f32 * 2.0f32.powf((midi as f32 - 69.0 + cents / 100.0) / 12.0));
        (0..(sample_rate as f32 * seconds) as usize)
            .map(|index| {
                let time = index as f32 / sample_rate as f32;
                frequencies
                    .iter()
                    .map(|frequency| (2.0 * std::f32::consts::PI * frequency * time).sin())
                    .sum::<f32>()
                    * 0.1
            })
            .collect()
    }

    fn synth_arranged_chord(
        root: u8,
        chord: Chord,
        sample_rate: u32,
        seconds: f32,
        seed: u32,
        with_melody: bool,
    ) -> Vec<f32> {
        let third = if chord.is_minor() { 3 } else { 4 };
        let voices = [
            (root as i32 + 36, 0.24),
            (root as i32 + 48, 0.13 + (seed % 3) as f32 * 0.025),
            (root as i32 + 48 + third, 0.12),
            (root as i32 + 55, 0.11 + (seed % 2) as f32 * 0.04),
        ];
        let count = (sample_rate as f32 * seconds) as usize;
        let mut random = seed.wrapping_add(1).max(1);
        (0..count)
            .map(|index| {
                let time = index as f32 / sample_rate as f32;
                let attack = (1.0 - (-time * 55.0).exp()).min(1.0);
                let decay = 0.42 + 0.58 * (-time * (0.25 + seed as f32 % 4.0 * 0.08)).exp();
                let mut value = 0.0f32;
                for (voice_index, (midi, amplitude)) in voices.iter().copied().enumerate() {
                    let frequency = 440.0 * 2.0f32.powf((midi as f32 - 69.0) / 12.0);
                    let inharmonicity = 1.0 + voice_index as f32 * 0.000015;
                    for harmonic in 1..=6 {
                        let overtone = 1.0 / (harmonic as f32).powf(0.82);
                        let phase = 2.0
                            * std::f32::consts::PI
                            * frequency
                            * harmonic as f32
                            * inharmonicity
                            * time;
                        value += phase.sin() * amplitude * overtone;
                    }
                }
                if with_melody {
                    let melody_midi = root as i32 + 74;
                    let melody_frequency = 440.0 * 2.0f32.powf((melody_midi as f32 - 69.0) / 12.0);
                    value += (2.0 * std::f32::consts::PI * melody_frequency * time).sin()
                        * (0.20 + 0.04 * (time * 5.0).sin());
                }
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (random as i32 as f32 / i32::MAX as f32) * 0.008;
                (value * attack * decay + noise) * 0.3
            })
            .collect()
    }

    fn reference_decode(
        emissions: &[f64],
        boundary_likelihoods: &[f64],
        beat_count: usize,
        candidates: &[Candidate],
        config: &DetectChordsConfig,
    ) -> (Vec<usize>, f64) {
        let candidate_count = candidates.len();
        let max_duration = config.maximum_duration_beats.min(beat_count.max(1));
        let mut prefix = vec![0.0f64; candidate_count * (beat_count + 1)];
        for candidate in 0..candidate_count {
            for beat in 0..beat_count {
                let index = candidate * (beat_count + 1) + beat;
                prefix[index + 1] = prefix[index] + emissions[beat * candidate_count + candidate];
            }
        }
        let mut dp = vec![f64::NEG_INFINITY; (beat_count + 1) * candidate_count];
        let mut back_duration = vec![0u16; (beat_count + 1) * candidate_count];
        let mut back_previous = vec![usize::MAX; (beat_count + 1) * candidate_count];
        for score in dp.iter_mut().take(candidate_count) {
            *score = 0.0;
        }
        for end in 1..=beat_count {
            for current in 0..candidate_count {
                let mut best = f64::NEG_INFINITY;
                let mut best_duration = 1usize;
                let mut best_previous = usize::MAX;
                for duration in 1..=max_duration.min(end) {
                    let start = end - duration;
                    let emission_index = current * (beat_count + 1);
                    let segment_emission =
                        prefix[emission_index + end] - prefix[emission_index + start];
                    let duration_prior = segment_prior(start, duration, beat_count, config, None);
                    if start == 0 {
                        let score = segment_emission + duration_prior;
                        if score > best {
                            best = score;
                            best_duration = duration;
                            best_previous = usize::MAX;
                        }
                    } else {
                        let row = start * candidate_count;
                        for previous in 0..candidate_count {
                            let score = dp[row + previous]
                                + transition_score(
                                    &candidates[previous],
                                    &candidates[current],
                                    config,
                                )
                                + boundary_transition_adjustment(
                                    &candidates[previous],
                                    &candidates[current],
                                    boundary_likelihoods.get(start).copied().unwrap_or(0.0),
                                    config,
                                )
                                + segment_emission
                                + duration_prior;
                            if score > best {
                                best = score;
                                best_duration = duration;
                                best_previous = previous;
                            }
                        }
                    }
                }
                let index = end * candidate_count + current;
                dp[index] = best;
                back_duration[index] = best_duration as u16;
                back_previous[index] = best_previous;
            }
        }
        let final_row = beat_count * candidate_count;
        let mut state = (0..candidate_count)
            .max_by(|a, b| {
                dp[final_row + *a]
                    .total_cmp(&dp[final_row + *b])
                    .then_with(|| b.cmp(a))
            })
            .unwrap();
        let objective = dp[final_row + state];
        let mut decoded = vec![0usize; beat_count];
        let mut end = beat_count;
        while end > 0 {
            let index = end * candidate_count + state;
            let duration = (back_duration[index] as usize).max(1).min(end);
            let start = end - duration;
            decoded[start..end].fill(state);
            let previous = back_previous[index];
            end = start;
            if end > 0 && previous != usize::MAX {
                state = previous;
            }
        }
        (decoded, objective)
    }

    #[test]
    fn nashville_chords_have_exact_symbols_and_key_independent_properties() {
        let expected = ["1", "2m", "3m", "4", "5", "6m"];
        let offsets = [0, 2, 4, 5, 7, 9];
        for (index, chord) in Chord::ALL.into_iter().enumerate() {
            assert_eq!(chord.as_str(), expected[index]);
            assert_eq!(chord.to_string(), expected[index]);
            assert_eq!(chord.degree(), index as u8 + 1);
            assert_eq!(chord.semitone_offset(), offsets[index]);
            assert_eq!(chord.root(0), offsets[index]);
            assert_eq!(chord.root(7), (7 + offsets[index]) % 12);
            assert_eq!(
                chord.is_minor(),
                matches!(chord, Chord::TwoMinor | Chord::ThreeMinor | Chord::SixMinor)
            );
            assert_eq!(
                chord.intervals(),
                if chord.is_minor() {
                    [0, 3, 7]
                } else {
                    [0, 4, 7]
                }
            );
        }
    }

    #[test]
    fn configured_downbeat_adds_a_soft_bar_start_prior() {
        let rhythm = SegmentRhythmPriors {
            phases: vec![0.0; 4],
            durations: vec![0.0; 5],
        };
        let aligned = DetectChordsConfig {
            downbeat_prior_strength: 1.0,
            ..DetectChordsConfig::default()
        };
        let shifted = DetectChordsConfig {
            downbeat_position: 1,
            downbeat_prior_strength: 1.0,
            ..DetectChordsConfig::default()
        };
        assert!(rhythm.score(0, 1, false, &aligned) > rhythm.score(0, 1, false, &shifted));
        assert!(rhythm.score(1, 1, false, &shifted) > rhythm.score(1, 1, false, &aligned));
        assert!(
            (rhythm.score(2, 1, false, &aligned) - rhythm.score(2, 1, false, &shifted)).abs()
                < 1e-12
        );
    }

    #[test]
    fn candidate_generation_has_exactly_six_chords_and_none_for_every_key() {
        for key in 0..12u8 {
            let candidates = make_candidates(key);
            assert_eq!(candidates.len(), 7);
            assert_eq!(
                candidates
                    .iter()
                    .map(|candidate| candidate.chord)
                    .collect::<Vec<_>>(),
                [
                    Some(Chord::One),
                    Some(Chord::TwoMinor),
                    Some(Chord::ThreeMinor),
                    Some(Chord::Four),
                    Some(Chord::Five),
                    Some(Chord::SixMinor),
                    None,
                ]
            );
            for chord in Chord::ALL {
                let candidate = candidates
                    .iter()
                    .find(|candidate| candidate.chord == Some(chord))
                    .unwrap();
                assert_eq!(candidate.root, (key + chord.semitone_offset()) % 12);
                assert_eq!(
                    candidate.tones,
                    chord
                        .intervals()
                        .map(|interval| (candidate.root + interval) % 12)
                );
            }
        }
    }

    #[test]
    fn bass_weight_scales_low_register_evidence() {
        let candidate = make_candidates(0)[0];
        let mut features = BeatFeatures {
            frames: 1,
            bass_reliability: 1.0,
            deep_bass_frames: 1,
            ..BeatFeatures::default()
        };
        features.chroma[0] = 0.4;
        features.chroma[4] = 0.35;
        features.chroma[7] = 0.25;
        features.bass[0] = 1.0;
        features.deep_bass[0] = 1.0;
        let score = |bass_weight| {
            candidate_fit(
                &candidate,
                &features,
                &DetectChordsConfig {
                    bass_weight,
                    ..DetectChordsConfig::default()
                },
                0.0,
            )
        };
        assert!(score(0.0) < score(DEFAULT_BASS_WEIGHT));
        assert!(score(DEFAULT_BASS_WEIGHT) < score(2.7));
    }

    #[test]
    fn no_chord_score_responds_to_positive_harmonic_evidence() {
        let candidate = *make_candidates(0).last().unwrap();
        let diffuse = BeatFeatures {
            frames: 1,
            ..BeatFeatures::default()
        };
        let mut harmonic = BeatFeatures {
            frames: 1,
            harmonicity: 0.9,
            ..BeatFeatures::default()
        };
        harmonic.chroma[0] = 0.34;
        harmonic.chroma[4] = 0.33;
        harmonic.chroma[7] = 0.33;
        let config = DetectChordsConfig::default();
        assert!(
            candidate_fit(&candidate, &harmonic, &config, 0.0)
                < candidate_fit(&candidate, &diffuse, &config, 0.0)
        );
    }

    #[test]
    fn pooled_segment_evidence_rewards_arpeggiation_without_crossing_boundaries() {
        let candidate = make_candidates(0)[0];
        let mut beats = vec![BeatFeatures::default(); 4];
        for (index, pitch) in [0usize, 4, 7, 0].into_iter().enumerate() {
            beats[index].frames = 1;
            beats[index].harmonicity = 0.9;
            beats[index].chroma[pitch] = 1.0;
        }
        let config = DetectChordsConfig::default();
        let local = beats
            .iter()
            .map(|features| candidate_fit(&candidate, features, &config, 0.0) * EMISSION_SCALE)
            .sum::<f64>();
        let prefix = feature_prefix(&beats);
        let no_boundary = vec![0.0; beats.len()];
        let clear_internal_boundary = vec![0.0, 0.9, 0.9, 0.0];
        let pooled = SegmentEvidenceContext {
            emissions_scale: EMISSION_SCALE,
            boundary_likelihoods: &no_boundary,
            feature_prefix: Some(&prefix),
            config: &config,
        }
        .bonus(&candidate, 0, beats.len(), local);
        let split = SegmentEvidenceContext {
            emissions_scale: EMISSION_SCALE,
            boundary_likelihoods: &clear_internal_boundary,
            feature_prefix: Some(&prefix),
            config: &config,
        }
        .bonus(&candidate, 0, beats.len(), local);
        assert!(pooled > 0.0);
        assert!(split < pooled, "pooled {pooled}, split {split}");
    }

    #[test]
    fn harmonic_agreement_rewards_consistent_weak_segment_evidence() {
        let candidate = make_candidates(0)[0];
        let mut consistent = vec![BeatFeatures::default(); 4];
        for features in &mut consistent {
            features.frames = 1;
            features.harmonicity = 0.55;
            features.chroma[0] = 0.34;
            features.chroma[4] = 0.33;
            features.chroma[7] = 0.33;
        }
        let mut inconsistent = consistent.clone();
        for (index, chord) in [Chord::One, Chord::Four, Chord::SixMinor, Chord::TwoMinor]
            .into_iter()
            .enumerate()
        {
            inconsistent[index].chroma = [0.0; 12];
            for tone in chord.intervals() {
                inconsistent[index].chroma[((chord.root(0) + tone) % 12) as usize] = 1.0 / 3.0;
            }
        }
        let consistent_prefix = feature_prefix(&consistent);
        let inconsistent_prefix = feature_prefix(&inconsistent);
        let consistent_fit = candidate_fit(
            &candidate,
            &feature_range(&consistent_prefix, 0, 4),
            &DetectChordsConfig::default(),
            0.0,
        );
        let inconsistent_fit = candidate_fit(
            &candidate,
            &feature_range(&inconsistent_prefix, 0, 4),
            &DetectChordsConfig::default(),
            0.0,
        );
        let consistent_bonus = harmonic_agreement_bonus(
            &candidate,
            0,
            4,
            &consistent_prefix,
            &DetectChordsConfig::default(),
            consistent_fit,
            0.0,
        );
        let inconsistent_bonus = harmonic_agreement_bonus(
            &candidate,
            0,
            4,
            &inconsistent_prefix,
            &DetectChordsConfig::default(),
            inconsistent_fit,
            0.0,
        );
        assert!(consistent_bonus > inconsistent_bonus);
    }

    #[test]
    fn rhythm_priors_follow_observed_boundary_phase_and_durations() {
        let candidates = make_candidates(0);
        let progression = [Chord::SixMinor, Chord::Four, Chord::One, Chord::Five];
        let mut beats = Vec::new();
        let mut boundaries = vec![0.0; 32];
        for beat in 0..32 {
            let chord = progression[((beat + 1) / 4) % progression.len()];
            let mut features = BeatFeatures {
                frames: 1,
                harmonicity: 0.9,
                ..BeatFeatures::default()
            };
            for tone in chord.intervals() {
                features.chroma[((chord.root(0) + tone) % 12) as usize] = 1.0 / 3.0;
            }
            beats.push(features);
            if beat % 4 == 2 {
                boundaries[beat + 1] = 0.9;
            }
        }
        let priors = estimate_segment_rhythm_priors(
            &beats,
            &boundaries,
            &candidates,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert!(priors.phases[3] > priors.phases[0]);
        assert!(priors.durations[4] > priors.durations[1]);
    }

    #[test]
    fn opening_and_ending_segments_use_censored_duration_priors() {
        let config = DetectChordsConfig {
            downbeat_prior_strength: 0.0,
            ..DetectChordsConfig::default()
        };
        let priors = SegmentRhythmPriors {
            phases: vec![0.0; 4],
            durations: vec![0.0, -0.5, 0.0, 0.0, 0.0],
        };
        assert_eq!(segment_prior(0, 1, 16, &config, Some(&priors)), 0.0);
        assert_eq!(segment_prior(15, 1, 16, &config, Some(&priors)), 0.0);
        assert!(segment_prior(4, 1, 16, &config, Some(&priors)) < -0.5);
    }

    #[test]
    fn repetition_refinement_transfers_only_from_confident_similar_passages() {
        let candidates = make_candidates(0);
        let mut beats = vec![BeatFeatures::default(); 16];
        for index in [0usize, 1, 2, 8, 9, 10] {
            beats[index].frames = 1;
            beats[index].harmonicity = 0.9;
            beats[index].chroma[0] = 0.34;
            beats[index].chroma[4] = 0.33;
            beats[index].chroma[7] = 0.33;
        }
        let candidate_count = candidates.len();
        let mut emissions = vec![0.0; beats.len() * candidate_count];
        let mut marginals = vec![0.0; emissions.len()];
        let one = 0;
        let none = candidate_count - 1;
        emissions[one] = 3.0;
        emissions[8 * candidate_count..9 * candidate_count - 1].fill(0.98);
        emissions[8 * candidate_count + one] = 1.0;
        emissions[8 * candidate_count + none] = 0.98;
        let mut decoded = vec![none; beats.len()];
        decoded[0] = one;
        marginals[one] = 0.9;
        let (refined, stats) = repetition_refined_emissions(
            &emissions,
            &marginals,
            &decoded,
            &beats,
            &candidates,
            DetectChordsConfig::default().maximum_computational_effort,
            DetectChordsConfig::default().beats_per_bar,
        );
        assert!(refined[8 * candidate_count + one] > emissions[8 * candidate_count + one]);
        assert_eq!(
            refined[8 * candidate_count + none],
            emissions[8 * candidate_count + none]
        );
        assert!(stats.eligible_source_beats > 0);
        assert!(stats.supported_target_beats > 0);
    }

    #[test]
    fn repetition_refinement_combines_independent_meter_relative_passages() {
        let candidates = make_candidates(0);
        let candidate_count = candidates.len();
        let one = 0;
        let none = candidate_count - 1;
        let mut beats = vec![BeatFeatures::default(); 24];
        for index in [0usize, 1, 2, 6, 7, 8, 9, 10, 14, 15, 16, 17, 18] {
            beats[index].frames = 1;
            beats[index].harmonicity = 0.9;
            beats[index].chroma[0] = 0.34;
            beats[index].chroma[4] = 0.33;
            beats[index].chroma[7] = 0.33;
        }
        let mut emissions = vec![0.0; beats.len() * candidate_count];
        let mut marginals = vec![0.0; emissions.len()];
        let mut decoded = vec![none; beats.len()];
        for source in [0usize, 16] {
            emissions[source * candidate_count + one] = 3.0;
            marginals[source * candidate_count + one] = 0.9;
            decoded[source] = one;
        }
        for target in [8usize, 9, 10] {
            let row = target * candidate_count;
            emissions[row..row + candidate_count - 1].fill(0.98);
            emissions[row + one] = 1.0;
            emissions[row + none] = 0.98;
        }
        assert!(repeated_passage_similarity(&beats, 8, 0) > 0.76);
        assert!(repeated_passage_similarity(&beats, 8, 16) > 0.76);
        decoded[16] = none;
        let (single_passage, _) = repetition_refined_emissions(
            &emissions,
            &marginals,
            &decoded,
            &beats,
            &candidates,
            DetectChordsConfig::default().maximum_computational_effort,
            DetectChordsConfig::default().beats_per_bar,
        );
        decoded[16] = one;
        let (multiple_passages, stats) = repetition_refined_emissions(
            &emissions,
            &marginals,
            &decoded,
            &beats,
            &candidates,
            DetectChordsConfig::default().maximum_computational_effort,
            DetectChordsConfig::default().beats_per_bar,
        );
        assert!(stats.eligible_source_passages >= 2, "{stats:?}");
        assert!(
            multiple_passages[8 * candidate_count + one]
                > single_passage[8 * candidate_count + one],
            "single {}, multiple {}, {stats:?}",
            single_passage[8 * candidate_count + one],
            multiple_passages[8 * candidate_count + one]
        );
    }

    #[test]
    fn boundary_evidence_tracks_harmonic_change_and_changes_transition_score() {
        let mut tonic = BeatFeatures {
            chroma: [0.0; 12],
            bass: [0.0; 12],
            frames: 1,
            ..BeatFeatures::default()
        };
        tonic.chroma[0] = 1.0;
        tonic.bass[0] = 1.0;
        let mut dominant = BeatFeatures {
            chroma: [0.0; 12],
            bass: [0.0; 12],
            bass_reliability: 1.0,
            frames: 1,
            ..BeatFeatures::default()
        };
        dominant.chroma[7] = 1.0;
        dominant.bass[7] = 1.0;
        assert_eq!(boundary_likelihood(&tonic, &tonic), 0.0);
        assert!((boundary_likelihood(&tonic, &dominant) - 0.875).abs() < 1e-12);

        let candidates = make_candidates(0);
        let one = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::One))
            .unwrap();
        let five = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::Five))
            .unwrap();
        let config = DetectChordsConfig::default();
        let no_boundary = boundary_transition_adjustment(one, five, 0.0, &config);
        let strong_boundary = boundary_transition_adjustment(one, five, 1.0, &config);
        assert!(no_boundary < 0.0);
        assert!(strong_boundary > 0.0);
        assert_eq!(boundary_transition_adjustment(one, one, 1.0, &config), 0.0);

        let mut stable_bass_previous = tonic.clone();
        let mut stable_bass_current = dominant.clone();
        stable_bass_previous.spectral_bass[0] = 1.0;
        stable_bass_current.spectral_bass[0] = 1.0;
        stable_bass_previous.spectral_bass_reliability = 1.0;
        stable_bass_current.spectral_bass_reliability = 1.0;
        stable_bass_previous.spectral_bass_weight = 1.0;
        stable_bass_current.spectral_bass_weight = 1.0;
        let stable_bass_boundary = boundary_likelihood(&stable_bass_previous, &stable_bass_current);
        assert!(stable_bass_boundary < boundary_likelihood(&tonic, &dominant));

        let mut moved_bass_current = stable_bass_current.clone();
        moved_bass_current.spectral_bass = [0.0; 12];
        moved_bass_current.spectral_bass[7] = 1.0;
        let moved_bass_boundary = boundary_likelihood(&stable_bass_previous, &moved_bass_current);
        assert!(moved_bass_boundary > stable_bass_boundary);

        let four = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::Four))
            .unwrap();
        let mut tonic_with_bass = tonic.clone();
        tonic_with_bass.bass_reliability = 1.0;
        let tonic_prefix = feature_prefix(&[tonic_with_bass]);
        let mut four_features = BeatFeatures {
            frames: 1,
            harmonicity: 0.9,
            bass_reliability: 1.0,
            ..BeatFeatures::default()
        };
        four_features.chroma[0] = 0.33;
        four_features.chroma[5] = 0.34;
        four_features.chroma[9] = 0.33;
        four_features.bass[5] = 1.0;
        let four_prefix = feature_prefix(&[four_features]);
        let unsupported_change = transition_with_feature_evidence(
            one,
            four,
            0.0,
            0,
            &candidates,
            Some(&tonic_prefix),
            &config,
        );
        let supported_change = transition_with_feature_evidence(
            one,
            four,
            0.0,
            0,
            &candidates,
            Some(&four_prefix),
            &config,
        );
        assert!(supported_change > unsupported_change);
    }

    #[test]
    fn no_chord_transitions_follow_local_harmonic_evidence() {
        let candidates = make_candidates(0);
        let one = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::One))
            .unwrap();
        let none = candidates
            .iter()
            .find(|candidate| candidate.chord.is_none())
            .unwrap();
        let config = DetectChordsConfig::default();
        let diffuse = BeatFeatures {
            frames: 1,
            ..BeatFeatures::default()
        };
        let mut harmonic = BeatFeatures {
            frames: 1,
            harmonicity: 0.9,
            ..BeatFeatures::default()
        };
        harmonic.chroma[0] = 0.34;
        harmonic.chroma[4] = 0.33;
        harmonic.chroma[7] = 0.33;
        let diffuse_prefix = feature_prefix(&[diffuse]);
        let harmonic_prefix = feature_prefix(&[harmonic]);
        let diffuse_entry = transition_with_feature_evidence(
            none,
            one,
            0.0,
            0,
            &candidates,
            Some(&diffuse_prefix),
            &config,
        );
        let harmonic_entry = transition_with_feature_evidence(
            none,
            one,
            0.0,
            0,
            &candidates,
            Some(&harmonic_prefix),
            &config,
        );
        assert!(harmonic_entry > diffuse_entry);
        let diffuse_exit = transition_with_feature_evidence(
            one,
            none,
            0.0,
            0,
            &candidates,
            Some(&diffuse_prefix),
            &config,
        );
        let harmonic_exit = transition_with_feature_evidence(
            one,
            none,
            0.0,
            0,
            &candidates,
            Some(&harmonic_prefix),
            &config,
        );
        assert!(harmonic_exit < diffuse_exit);
    }

    #[test]
    fn soft_spectrogram_mask_preserves_stable_partials_and_reduces_broadband_attacks() {
        let config = DetectChordsConfig {
            harmonic_separation_strength: 1.0,
            ..DetectChordsConfig::default()
        };
        let mut analyzer = ChordStreamAnalyzer::new(22_050, 60.0, 0, 0, &config).unwrap();
        analyzer.spectrogram_history_len = analyzer.spectrogram_history.len();
        for history in &mut analyzer.spectrogram_history {
            history[20] = 1.0;
        }
        analyzer.magnitudes[20] = 1.0;
        analyzer.magnitudes[100..=108].fill(1.0);
        analyzer.apply_harmonic_separation();
        assert!(analyzer.magnitudes[20] > 0.99);
        assert!(analyzer.magnitudes[104] < 0.01);
    }

    #[test]
    fn computational_effort_budgets_long_window_bass_analysis_rate() {
        let low_effort = DetectChordsConfig {
            maximum_computational_effort: 1,
            ..DetectChordsConfig::default()
        };
        let high_effort = DetectChordsConfig {
            maximum_computational_effort: 16,
            ..DetectChordsConfig::default()
        };
        let low = ChordStreamAnalyzer::new(22_050, 60.0, 0, 0, &low_effort).unwrap();
        let standard =
            ChordStreamAnalyzer::new(22_050, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        let high = ChordStreamAnalyzer::new(22_050, 60.0, 0, 0, &high_effort).unwrap();
        assert!(low.bass_frame_hop > standard.bass_frame_hop);
        assert!(high.bass_frame_hop < standard.bass_frame_hop);
    }

    #[test]
    fn minimum_confidence_uses_the_configured_threshold_without_a_floor() {
        assert!(!below_minimum_confidence(0.15, 0.12, 0.10));
        assert!(below_minimum_confidence(0.15, 0.12, 0.18));
        assert!(!below_minimum_confidence(0.30, 0.24, 0.24));
    }

    #[test]
    fn all_six_chords_are_recognized_transposition_invariantly_in_all_major_keys() {
        let rate = 22_050;
        for key in 0..12u8 {
            for chord in Chord::ALL {
                let samples = synth_chord(chord, key, rate, 1.0);
                let result =
                    detect_chords(&samples, rate, 60.0, 0, key, &DetectChordsConfig::default())
                        .unwrap();
                assert_eq!(
                    result.beats[0].chord,
                    Some(chord),
                    "key {key}, chord {chord}"
                );
                assert_eq!(result.beats[0].start_sample, 0);
                assert_eq!(result.beats[0].end_sample, samples.len() as u64);
            }
        }
    }

    #[test]
    fn varied_arrangements_and_melody_preserve_exact_nashville_predictions() {
        let rate = 22_050;
        let mut correct = 0usize;
        let mut cases = 0usize;
        for (key_index, key) in [0u8, 3, 5, 7, 10].into_iter().enumerate() {
            for (chord_index, chord) in Chord::ALL.into_iter().enumerate() {
                let samples = synth_arranged_chord(
                    chord.root(key),
                    chord,
                    rate,
                    1.5,
                    (key_index * Chord::ALL.len() + chord_index) as u32,
                    (key_index + chord_index) % 2 == 0,
                );
                let result =
                    detect_chords(&samples, rate, 40.0, 0, key, &DetectChordsConfig::default())
                        .unwrap();
                correct += usize::from(result.beats[0].chord == Some(chord));
                cases += 1;
            }
        }
        assert_eq!(correct, cases);
    }

    #[test]
    fn common_worship_progressions_have_expected_nashville_changes() {
        let rate = 22_050;
        for progression in [
            [Chord::One, Chord::Five, Chord::SixMinor, Chord::Four],
            [Chord::SixMinor, Chord::Four, Chord::One, Chord::Five],
            [Chord::Four, Chord::One, Chord::Five, Chord::SixMinor],
        ] {
            let mut samples = Vec::new();
            for chord in progression {
                samples.extend(synth_chord(chord, 0, rate, 1.0));
            }
            let result =
                detect_chords(&samples, rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
            assert_eq!(
                result
                    .beats
                    .iter()
                    .map(|beat| beat.chord)
                    .collect::<Vec<_>>(),
                progression.map(Some)
            );
            assert_eq!(
                result
                    .beats
                    .iter()
                    .filter(|beat| beat.is_chord_change)
                    .count(),
                4
            );
            assert_eq!(
                result
                    .segments
                    .iter()
                    .map(|segment| segment.chord)
                    .collect::<Vec<_>>(),
                progression.map(Some)
            );
            assert!(result
                .beats
                .iter()
                .all(|beat| beat.confidence.is_finite() && beat.acoustic_confidence.is_finite()));
        }
    }

    #[test]
    fn dense_percussion_does_not_hide_supported_chord_changes() {
        let rate = 22_050;
        let progression = [Chord::One, Chord::Five, Chord::SixMinor, Chord::Four];
        let mut samples = progression
            .into_iter()
            .flat_map(|chord| synth_chord(chord, 0, rate, 1.0))
            .collect::<Vec<_>>();
        add_dense_percussion(&mut samples, rate);
        let result =
            detect_chords(&samples, rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(
            result
                .beats
                .iter()
                .map(|beat| beat.chord)
                .collect::<Vec<_>>(),
            progression.map(Some)
        );
    }

    #[test]
    fn arpeggiated_tones_are_combined_over_the_chord_segment() {
        let rate = 22_050;
        let progression = [Chord::One, Chord::Five, Chord::SixMinor, Chord::Four];
        let mut samples = Vec::new();
        for chord in progression {
            let root = i32::from(chord.root(0));
            let third = if chord.is_minor() { 3 } else { 4 };
            for midi in [48 + root, 48 + root + third, 55 + root, 60 + root] {
                samples.extend(synth_midi_notes(&[(midi, 0.3)], rate, 1.0));
            }
        }
        let result =
            detect_chords(&samples, rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        let expected = progression
            .into_iter()
            .flat_map(|chord| std::iter::repeat_n(Some(chord), 4))
            .collect::<Vec<_>>();
        let correct = result
            .beats
            .iter()
            .zip(&expected)
            .filter(|(beat, expected)| beat.chord == **expected)
            .count();
        assert!(correct as f64 / expected.len() as f64 >= 0.93);
    }

    #[test]
    fn irregular_chord_durations_and_meter_are_preserved() {
        let rate = 22_050;
        let config = DetectChordsConfig {
            beats_per_bar: 3,
            downbeat_position: 1,
            ..DetectChordsConfig::default()
        };
        let durations = [
            (Chord::One, 1),
            (Chord::Five, 2),
            (Chord::Four, 3),
            (Chord::SixMinor, 1),
        ];
        let mut samples = Vec::new();
        let mut expected = Vec::new();
        for (chord, duration) in durations {
            for _ in 0..duration {
                samples.extend(synth_chord(chord, 0, rate, 1.0));
                expected.push(Some(chord));
            }
        }
        let result = detect_chords(&samples, rate, 60.0, 0, 0, &config).unwrap();
        assert_eq!(
            result
                .beats
                .iter()
                .map(|beat| beat.chord)
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn extensions_suspensions_and_inversions_resolve_to_supported_harmonic_functions() {
        let rate = 22_050;
        let cases = [
            (0, &[0, 4, 7][..], 0, &[11][..], Chord::One),
            (0, &[0, 4, 7][..], 0, &[2][..], Chord::One),
            (0, &[0, 4, 7][..], 0, &[9][..], Chord::One),
            (2, &[0, 3, 7][..], 2, &[10][..], Chord::TwoMinor),
            (4, &[0, 3, 7][..], 4, &[10][..], Chord::ThreeMinor),
            (5, &[0, 4, 7][..], 5, &[11][..], Chord::Four),
            (5, &[0, 4, 7][..], 5, &[2][..], Chord::Four),
            (7, &[0, 4, 7][..], 7, &[10][..], Chord::Five),
            (7, &[0, 5, 7][..], 7, &[][..], Chord::Five),
            (7, &[0, 4, 7][..], 11, &[][..], Chord::Five),
            (9, &[0, 3, 7][..], 9, &[10][..], Chord::SixMinor),
            (2, &[0, 3, 7][..], 2, &[10, 2][..], Chord::TwoMinor),
            (9, &[0, 3, 7][..], 0, &[][..], Chord::SixMinor),
        ];
        for (root, intervals, bass, extras, expected) in cases {
            let samples = synth_voicing(root, intervals, bass, extras, rate, 1.5);
            let result =
                detect_chords(&samples, rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
            assert_eq!(
                result.beats[0].chord,
                Some(expected),
                "{expected} with root {root}, bass {bass}, extras {extras:?}"
            );
        }
    }

    #[test]
    fn adjacent_five_string_bass_notes_remain_available_to_chord_analysis() {
        let rate = 22_050;
        let low_b_g_major =
            synth_midi_notes(&[(23, 0.45), (43, 0.18), (47, 0.18), (50, 0.18)], rate, 1.5);
        let low_c_c_major =
            synth_midi_notes(&[(24, 0.45), (36, 0.18), (40, 0.18), (43, 0.18)], rate, 1.5);
        let g_result = detect_chords(
            &low_b_g_major,
            rate,
            40.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        let c_result = detect_chords(
            &low_c_c_major,
            rate,
            40.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert_eq!(MIDI_MIN, 23);
        assert_eq!(g_result.beats[0].chord, Some(Chord::Five));
        assert_eq!(c_result.beats[0].chord, Some(Chord::One));

        for (midi, expected_pitch) in [(23, 11), (24, 0), (25, 1), (26, 2)] {
            let samples = synth_midi_notes(&[(midi, 0.45)], rate, 1.5);
            let mut analyzer =
                ChordStreamAnalyzer::new(rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
            analyzer.process_chunk(&samples).unwrap();
            let features = &analyzer.beats[0];
            assert!(features.spectral_bass_frames > 0);
            let detected_pitch = features
                .spectral_bass
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(pitch, _)| pitch)
                .unwrap();
            assert_eq!(detected_pitch, expected_pitch, "MIDI {midi}");
        }
    }

    #[test]
    fn bass_and_extension_changes_do_not_create_chord_changes_or_segments() {
        let rate = 22_050;
        let voicings = [
            synth_voicing(0, &[0, 4, 7], 0, &[], rate, 1.0),
            synth_voicing(0, &[0, 4, 7], 4, &[11], rate, 1.0),
            synth_voicing(0, &[0, 4, 7], 7, &[2], rate, 1.0),
            synth_voicing(0, &[0, 4, 7], 0, &[11], rate, 1.0),
        ];
        let samples = voicings.into_iter().flatten().collect::<Vec<_>>();
        let result =
            detect_chords(&samples, rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(
            result
                .beats
                .iter()
                .map(|beat| beat.chord)
                .collect::<Vec<_>>(),
            [Some(Chord::One); 4]
        );
        assert_eq!(
            result
                .beats
                .iter()
                .map(|beat| beat.is_chord_change)
                .collect::<Vec<_>>(),
            [true, false, false, false]
        );
        assert_eq!(result.segments.len(), 1);
        assert_eq!(result.segments[0].chord, Some(Chord::One));
        assert_eq!(result.segments[0].end_beat, 4);
    }

    #[test]
    fn missing_thirds_reduce_confidence_without_rejecting_supported_root_and_fifth() {
        let rate = 22_050;
        let full = synth_voicing(0, &[0, 4, 7], 0, &[], rate, 1.5);
        let incomplete = synth_voicing(0, &[0, 7], 0, &[], rate, 1.5);
        let full_result =
            detect_chords(&full, rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        let incomplete_result = detect_chords(
            &incomplete,
            rate,
            40.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert_eq!(full_result.beats[0].chord, Some(Chord::One));
        assert_eq!(incomplete_result.beats[0].chord, Some(Chord::One));
        assert!(
            incomplete_result.beats[0].acoustic_confidence
                < full_result.beats[0].acoustic_confidence
        );
    }

    #[test]
    fn melodic_notes_outside_the_chord_do_not_create_new_classes() {
        let rate = 22_050;
        let samples = synth_voicing(0, &[0, 4, 7], 0, &[1, 9], rate, 1.5);
        let result =
            detect_chords(&samples, rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(result.beats[0].chord, Some(Chord::One));
    }

    #[test]
    fn silence_single_notes_and_unsupported_harmony_do_not_claim_clear_chords() {
        let rate = 22_050;
        let silence = vec![0.0; rate as usize * 2];
        let silent =
            detect_chords(&silence, rate, 30.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert!(silent
            .beats
            .iter()
            .all(|beat| beat.observation == BeatObservation::Silence
                && beat.chord.is_none()
                && beat.confidence == 0.0));
        assert!(silent
            .segments
            .iter()
            .all(|segment| segment.chord.is_none()));

        let single_note = synth_voicing(0, &[0], 0, &[], rate, 1.5);
        let single = detect_chords(
            &single_note,
            rate,
            40.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert!(
            single.beats[0].is_uncertain || single.beats[0].chord.is_none(),
            "{:?}",
            single.beats[0]
        );
        assert!(single.beats[0].confidence < 0.6);

        let chromatic = synth_voicing(1, &[0, 4, 7], 1, &[], rate, 1.5);
        let unsupported =
            detect_chords(&chromatic, rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert!(unsupported.beats[0].chord.is_none() || unsupported.beats[0].is_uncertain);
        assert!(unsupported.beats[0].confidence < 0.6);
    }

    #[test]
    fn unsupported_tonal_harmony_is_reported_as_uncertain_not_non_harmonic() {
        let rate = 22_050;
        let chromatic = synth_voicing(1, &[0, 4, 7], 1, &[], rate, 1.5);
        let result =
            detect_chords(&chromatic, rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(result.beats[0].observation, BeatObservation::UncertainChord);
    }

    #[test]
    fn percussive_noise_remains_non_harmonic_or_uncertain() {
        let rate = 22_050;
        let mut random = 0x7f4a_7c15u32;
        let noise = (0..rate as usize * 2)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                (random as i32 as f32 / i32::MAX as f32) * 0.2
            })
            .collect::<Vec<_>>();
        let result =
            detect_chords(&noise, rate, 30.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert!(result
            .beats
            .iter()
            .all(|beat| beat.observation != BeatObservation::Chord));

        let mut mixed = synth_chord(Chord::One, 0, rate, 1.5);
        for (index, sample) in mixed.iter_mut().enumerate() {
            if index % (rate as usize / 2) < 128 {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                *sample += (random as i32 as f32 / i32::MAX as f32) * 0.4;
            }
        }
        let mixed_result =
            detect_chords(&mixed, rate, 40.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(mixed_result.beats[0].chord, Some(Chord::One));
    }

    #[test]
    fn streaming_chunk_size_does_not_change_results_and_boundaries_remain_exact() {
        let rate = 16_000;
        let mut samples = synth_chord(Chord::One, 0, rate, 1.0);
        samples.extend(synth_chord(Chord::Five, 0, rate, 1.0));
        let expected =
            detect_chords(&samples, rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        for chunk_size in [1, 137, 4096] {
            let mut analyzer =
                ChordStreamAnalyzer::new(rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
            for chunk in samples.chunks(chunk_size) {
                analyzer.process_chunk(chunk).unwrap();
            }
            let actual = analyzer.finalize().unwrap();
            assert_eq!(
                actual
                    .beats
                    .iter()
                    .map(|beat| beat.chord)
                    .collect::<Vec<_>>(),
                expected
                    .beats
                    .iter()
                    .map(|beat| beat.chord)
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                actual
                    .beats
                    .iter()
                    .map(|beat| (beat.start_sample, beat.end_sample))
                    .collect::<Vec<_>>(),
                expected
                    .beats
                    .iter()
                    .map(|beat| (beat.start_sample, beat.end_sample))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                actual
                    .segments
                    .iter()
                    .map(|segment| (segment.start_beat, segment.end_beat, segment.chord))
                    .collect::<Vec<_>>(),
                expected
                    .segments
                    .iter()
                    .map(|segment| (segment.start_beat, segment.end_beat, segment.chord))
                    .collect::<Vec<_>>()
            );
            for (left, right) in actual.beats.iter().zip(&expected.beats) {
                assert!((left.confidence - right.confidence).abs() < 1e-6);
                assert!((left.acoustic_confidence - right.acoustic_confidence).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn fractional_tempo_and_offset_keep_sample_and_segment_boundaries_accurate() {
        let rate = 22_050;
        let bpm = 123.45;
        let offset = 113u32;
        let samples = synth_chord(Chord::One, 0, rate, 2.0);
        let result = detect_chords(
            &samples,
            rate,
            bpm,
            offset,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        let period = rate as f64 * 60.0 / bpm;
        for (index, beat) in result.beats.iter().enumerate() {
            assert_eq!(beat.beat_index, index);
            assert_eq!(
                beat.start_sample,
                (offset as f64 + index as f64 * period).round() as u64
            );
        }
        assert_eq!(result.pre_beat_samples, u64::from(offset));
        assert_eq!(result.segments.len(), 1);
        assert_eq!(result.segments[0].start_sample, u64::from(offset));
        assert_eq!(result.segments[0].end_sample, samples.len() as u64);
    }

    #[test]
    fn final_padding_advances_frame_centers_without_extending_valid_audio() {
        let rate = 22_050;
        let mut samples = synth_chord(Chord::One, 0, rate, 2.0);
        samples.extend(std::iter::repeat_n(0.0, 500));
        let mut analyzer =
            ChordStreamAnalyzer::new(rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        analyzer.process_chunk(&samples).unwrap();
        analyzer.resample_ready(true).unwrap();
        analyzer.valid_analysis_samples = analyzer.analysis_sample_count().unwrap();
        for _ in 0..analyzer.fft_size / 2 {
            analyzer.push_analysis_sample(0.0, false).unwrap();
        }
        for _ in 0..analyzer.bass_fft_size.saturating_sub(analyzer.fft_size) / 2 {
            analyzer.push_bass_padding_sample().unwrap();
        }
        assert!(analyzer.analysis_frame_centers_monotonic);
        assert!(analyzer.analysis_frame_centers_within_audio);
        assert!(analyzer.bass_frame_centers_monotonic);
        assert!(analyzer.bass_frame_centers_within_audio);
    }

    #[test]
    fn centered_analysis_starts_at_the_audio_origin() {
        let rate = 22_050;
        let samples = synth_chord(Chord::One, 0, rate, 1.0);
        let mut analyzer =
            ChordStreamAnalyzer::new(rate, 400.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        analyzer.process_chunk(&samples).unwrap();
        assert_eq!(analyzer.first_analysis_center, Some(0));
    }

    #[test]
    fn short_high_tempo_audio_is_recognized() {
        let rate = 22_050;
        let short = synth_chord(Chord::One, 0, rate, 0.12);
        let short_result =
            detect_chords(&short, rate, 400.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(short_result.beats[0].chord, Some(Chord::One));
    }

    #[test]
    fn one_beat_changes_at_high_tempos_are_recognized() {
        let rate = 22_050;
        let expected = [Chord::One, Chord::Five, Chord::SixMinor, Chord::Four];
        let samples = expected
            .into_iter()
            .flat_map(|chord| synth_chord(chord, 0, rate, 0.15))
            .collect::<Vec<_>>();
        let result =
            detect_chords(&samples, rate, 400.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        let actual = result
            .beats
            .iter()
            .map(|beat| beat.chord)
            .collect::<Vec<_>>();
        assert_eq!(actual, expected.into_iter().map(Some).collect::<Vec<_>>());
        for key in 0..12u8 {
            for chord in Chord::ALL {
                let samples = synth_chord(chord, key, rate, 0.15);
                let result = detect_chords(
                    &samples,
                    rate,
                    400.0,
                    0,
                    key,
                    &DetectChordsConfig::default(),
                )
                .unwrap();
                assert_eq!(
                    result.beats[0].chord,
                    Some(chord),
                    "key {key}, chord {chord} at 400 BPM"
                );
            }
        }
    }

    #[test]
    fn inharmonic_piano_profiles_keep_supported_chords_transposition_invariant() {
        let rate = 22_050;
        for key in [0u8, 3, 5, 7, 10] {
            for chord in Chord::ALL {
                let samples = synth_inharmonic_piano_chord(chord, key, rate);
                let result = detect_chords(
                    &samples,
                    rate,
                    120.0,
                    0,
                    key,
                    &DetectChordsConfig::default(),
                )
                .unwrap();
                assert_eq!(
                    result.beats[0].chord,
                    Some(chord),
                    "key {key}, chord {chord} in inharmonic piano fixture"
                );
            }
        }
    }

    #[test]
    fn centered_window_validity_is_symmetric_at_both_audio_edges() {
        let window = [
            0.0, 0.188255, 0.61126, 0.950484, 0.950484, 0.61126, 0.188255, 0.0,
        ];
        let first = valid_window_weight(&window, 4, 8);
        let last = valid_window_weight(&window, 12, 8);
        assert!(first > 0.0 && first < 1.0);
        assert!((first - last).abs() < 1e-12);
    }

    #[test]
    fn bass_window_evidence_is_weighted_by_temporal_overlap() {
        let window = [
            0.0, 0.188255, 0.61126, 0.950484, 0.950484, 0.61126, 0.188255, 0.0,
        ];
        let total = window.iter().sum::<f64>();
        let first = window_overlap_weight(&window, total, 0, 8, 0.0, 2.0, 1.0);
        let second = window_overlap_weight(&window, total, 0, 8, 2.0, 8.0, 1.0);
        assert!(first > 0.0 && first < second);
        assert!((first + second - 1.0).abs() < 1e-12);
    }

    #[test]
    fn decoder_matches_reference_and_prefers_dominant_to_tonic_cadence() {
        let candidates = make_candidates(3);
        let config = DetectChordsConfig::default();
        let mut random = 0x9e37_79b9_7f4a_7c15u64;
        for beat_count in 1..=16 {
            for _ in 0..8 {
                let mut emissions = Vec::with_capacity(beat_count * candidates.len());
                for _ in 0..beat_count * candidates.len() {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    emissions.push((random as i64 as f64 / i64::MAX as f64) * 2.0);
                }
                let boundaries = vec![0.0; beat_count];
                let reference =
                    reference_decode(&emissions, &boundaries, beat_count, &candidates, &config);
                let actual =
                    decode_semi_markov(&emissions, &boundaries, beat_count, &candidates, &config)
                        .unwrap();
                assert_eq!(actual.0, reference.0);
                assert!((actual.1 - reference.1).abs() < 1e-10);
            }
        }
        let tonic = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::One))
            .unwrap();
        let dominant = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::Five))
            .unwrap();
        let subdominant = candidates
            .iter()
            .find(|candidate| candidate.chord == Some(Chord::Four))
            .unwrap();
        assert!(
            transition_score(dominant, tonic, &config)
                > transition_score(subdominant, tonic, &config)
        );
    }

    #[test]
    fn semi_markov_marginals_match_exhaustive_path_enumeration() {
        fn enumerate(
            start: usize,
            previous: Option<usize>,
            score: f64,
            path: &mut Vec<usize>,
            emissions: &[f64],
            boundaries: &[f64],
            beat_count: usize,
            candidates: &[Candidate],
            config: &DetectChordsConfig,
            partition: &mut f64,
            beat_masses: &mut [f64],
        ) {
            if start == beat_count {
                let weight = score.exp();
                *partition += weight;
                for (beat, candidate) in path.iter().copied().enumerate() {
                    beat_masses[beat * candidates.len() + candidate] += weight;
                }
                return;
            }
            for duration in 1..=config.maximum_duration_beats.min(beat_count - start) {
                for current in 0..candidates.len() {
                    let emission = (start..start + duration)
                        .map(|beat| emissions[beat * candidates.len() + current])
                        .sum::<f64>();
                    let transition = previous.map_or(0.0, |previous| {
                        transition_with_boundary(
                            &candidates[previous],
                            &candidates[current],
                            boundaries[start],
                            config,
                        )
                    });
                    let segment_score = score
                        + transition
                        + emission
                        + segment_prior(start, duration, beat_count, config, None);
                    path.extend(std::iter::repeat_n(current, duration));
                    enumerate(
                        start + duration,
                        Some(current),
                        segment_score,
                        path,
                        emissions,
                        boundaries,
                        beat_count,
                        candidates,
                        config,
                        partition,
                        beat_masses,
                    );
                    path.truncate(path.len() - duration);
                }
            }
        }

        let candidates = make_candidates(8);
        let config = DetectChordsConfig {
            maximum_duration_beats: 4,
            ..DetectChordsConfig::default()
        };
        for beat_count in 1..=4 {
            let emissions = (0..beat_count * candidates.len())
                .map(|index| ((index * 17 % 23) as f64 - 11.0) / 9.0)
                .collect::<Vec<_>>();
            let boundaries = (0..beat_count)
                .map(|index| (index as f64 * 0.31).fract())
                .collect::<Vec<_>>();
            let mut partition = 0.0;
            let mut expected = vec![0.0; beat_count * candidates.len()];
            enumerate(
                0,
                None,
                0.0,
                &mut Vec::new(),
                &emissions,
                &boundaries,
                beat_count,
                &candidates,
                &config,
                &mut partition,
                &mut expected,
            );
            for probability in &mut expected {
                *probability /= partition;
            }
            let actual =
                semi_markov_marginals(&emissions, &boundaries, beat_count, &candidates, &config)
                    .unwrap();
            for (actual, expected) in actual.iter().zip(expected) {
                assert!((actual - expected).abs() < 1e-10, "{actual} vs {expected}");
            }
            for beat in 0..beat_count {
                let sum = actual[beat * candidates.len()..(beat + 1) * candidates.len()]
                    .iter()
                    .sum::<f64>();
                assert!((sum - 1.0).abs() < 1e-10, "beat {beat} sums to {sum}");
            }
        }
    }

    #[test]
    fn fractional_spectral_peaks_match_frequency_and_reject_slopes() {
        let mut magnitudes = vec![0.0f32; 64];
        for (center, amplitude) in [(20.22, 1.0), (20.78, 0.8), (31.35, 0.6)] {
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let distance = (bin as f64 - center) / 0.72;
                *magnitude += (amplitude * (-0.5 * distance * distance).exp()) as f32;
            }
        }
        let first = interpolated_spectral_peak(&magnitudes, 20.22);
        let second = interpolated_spectral_peak(&magnitudes, 20.78);
        assert!(first > second, "first {first}, second {second}");
        assert!(first > 0.75);
        assert!(interpolated_spectral_peak(&magnitudes, 31.35) > 0.4);
        assert_eq!(interpolated_spectral_peak(&[], 2.0), 0.0);

        let slope = (0..32).map(|bin| bin as f32).collect::<Vec<_>>();
        assert_eq!(interpolated_spectral_peak(&slope, 12.4), 0.0);
        let weak = vec![0.0f32; 32];
        assert_eq!(interpolated_spectral_peak(&weak, 12.4), 0.0);
    }

    #[test]
    fn resampler_kernel_has_unit_gain_and_rejects_downsampled_aliases() {
        let (kernel, radius, phases) = build_resample_kernel(192_000, 8_000);
        let tap_count = radius as usize * 2 + 1;
        assert!(radius > 8);
        for phase in 0..phases {
            let weights = &kernel[phase * tap_count..(phase + 1) * tap_count];
            assert!((weights.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        }
        let weights = &kernel[..tap_count];
        let response = |cycles_per_sample: f64| {
            let real = weights
                .iter()
                .enumerate()
                .map(|(index, weight)| {
                    let offset = index as f64 - radius as f64;
                    weight * (2.0 * std::f64::consts::PI * cycles_per_sample * offset).cos()
                })
                .sum::<f64>();
            let imaginary = weights
                .iter()
                .enumerate()
                .map(|(index, weight)| {
                    let offset = index as f64 - radius as f64;
                    weight * (2.0 * std::f64::consts::PI * cycles_per_sample * offset).sin()
                })
                .sum::<f64>();
            real.hypot(imaginary)
        };
        assert!(response(1_000.0 / 192_000.0) > 0.9);
        assert!(response(20_000.0 / 192_000.0) < 0.01);

        let (same_rate, same_radius, same_phases) = build_resample_kernel(22_050, 22_050);
        assert!(same_rate.is_empty());
        assert_eq!(same_radius, 0);
        assert_eq!(same_phases, 1);

        let mut analyzer = ChordStreamAnalyzer::new(
            192_000,
            120.0,
            0,
            0,
            &DetectChordsConfig {
                analysis_sample_rate: 8_000,
                ..DetectChordsConfig::default()
            },
        )
        .unwrap();
        analyzer.process_chunk(&[0.0; 127]).unwrap();
        analyzer.resample_ready(true).unwrap();
        assert_eq!(analyzer.next_analysis_sample, 6);
        assert!(analyzer.resample_buffer.len() <= radius as usize * 2 + 1);

        let samples = (0..4_800)
            .map(|index| (2.0 * std::f32::consts::PI * 997.0 * index as f32 / 48_000.0).sin())
            .collect::<Vec<_>>();
        let config = DetectChordsConfig {
            analysis_sample_rate: 8_000,
            ..DetectChordsConfig::default()
        };
        let mut whole = ChordStreamAnalyzer::new(48_000, 120.0, 0, 0, &config).unwrap();
        whole.process_chunk(&samples).unwrap();
        whole.resample_ready(true).unwrap();
        let mut chunked = ChordStreamAnalyzer::new(48_000, 120.0, 0, 0, &config).unwrap();
        for chunk in samples.chunks(17) {
            chunked.process_chunk(chunk).unwrap();
        }
        chunked.resample_ready(true).unwrap();
        assert_eq!(whole.next_analysis_sample, chunked.next_analysis_sample);
        assert_eq!(whole.analysis_ring, chunked.analysis_ring);
    }

    #[test]
    fn invalid_inputs_return_typed_errors() {
        assert_eq!(
            detect_chords(
                &[f32::NAN],
                22_050,
                30.0,
                0,
                0,
                &DetectChordsConfig::default()
            )
            .unwrap_err(),
            DetectChordsError::InvalidAudio
        );
        assert!(matches!(
            ChordStreamAnalyzer::new(22_050, 0.0, 0, 0, &DetectChordsConfig::default()),
            Err(DetectChordsError::InvalidBpm)
        ));
        assert!(matches!(
            ChordStreamAnalyzer::new(22_050, 120.0, 11_025, 0, &DetectChordsConfig::default()),
            Err(DetectChordsError::InvalidBeatOffset)
        ));
        assert!(matches!(
            ChordStreamAnalyzer::new(22_050, 120.0, 0, 12, &DetectChordsConfig::default()),
            Err(DetectChordsError::InvalidKey)
        ));
        let supported_repetition = DetectChordsConfig {
            repetition_refinement: true,
            ..DetectChordsConfig::default()
        };
        assert!(ChordStreamAnalyzer::new(22_050, 120.0, 0, 0, &supported_repetition).is_ok());
    }

    #[test]
    fn extreme_finite_audio_keeps_confidence_values_finite_and_bounded() {
        let rate = 22_050;
        let samples = (0..rate as usize)
            .map(|index| if index % 2 == 0 { f32::MAX } else { f32::MIN })
            .collect::<Vec<_>>();
        let result =
            detect_chords(&samples, rate, 60.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert!(result.beats.iter().all(|beat| {
            beat.confidence.is_finite()
                && (0.0..=1.0).contains(&beat.confidence)
                && beat.acoustic_confidence.is_finite()
                && (0.0..=1.0).contains(&beat.acoustic_confidence)
        }));
    }

    #[test]
    fn tuning_report_matches_the_applied_dictionary_offset() {
        let rate = 22_050;
        let silence = vec![0.0; rate as usize * 2];
        let automatic_silence =
            detect_chords(&silence, rate, 30.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(automatic_silence.tuning_offset_cents, 0.0);
        assert_eq!(automatic_silence.tuning_confidence, 0.0);

        let disabled = DetectChordsConfig {
            tuning_correction: false,
            ..DetectChordsConfig::default()
        };
        let disabled_result = detect_chords(&silence, rate, 30.0, 0, 0, &disabled).unwrap();
        assert_eq!(disabled_result.tuning_offset_cents, 0.0);

        let explicit = DetectChordsConfig {
            tuning_offset_cents: Some(65.0),
            ..DetectChordsConfig::default()
        };
        let explicit_result = detect_chords(
            &synth_chord(Chord::One, 0, rate, 2.0),
            rate,
            30.0,
            0,
            0,
            &explicit,
        )
        .unwrap();
        assert_eq!(explicit_result.tuning_offset_cents, 65.0);
        assert_eq!(explicit_result.tuning_confidence, 1.0);

        let tuned = synth_tuned_triad(rate, 4.0, 25.0);
        let automatic =
            detect_chords(&tuned, rate, 30.0, 0, 0, &DetectChordsConfig::default()).unwrap();
        assert_eq!(automatic.tuning_offset_cents, 25.0);

        let finely_tuned = synth_tuned_triad(rate, 4.0, 13.0);
        let fine_result = detect_chords(
            &finely_tuned,
            rate,
            30.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert!((fine_result.tuning_offset_cents - 13.0).abs() <= 5.0);
        assert!(fine_result.tuning_confidence > 0.0);

        let short_tuned = synth_tuned_triad(rate, 1.5, 25.0);
        let short_result = detect_chords(
            &short_tuned,
            rate,
            30.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert_eq!(short_result.tuning_offset_cents, 0.0);
        assert_eq!(short_result.tuning_confidence, 0.0);

        let mut delayed_entrance = vec![0.0; rate as usize * 3];
        delayed_entrance.extend(synth_tuned_triad(rate, 3.0, -20.0));
        let delayed_result = detect_chords(
            &delayed_entrance,
            rate,
            30.0,
            0,
            0,
            &DetectChordsConfig::default(),
        )
        .unwrap();
        assert_eq!(delayed_result.tuning_offset_cents, -20.0);
        assert!(delayed_result.tuning_confidence > 0.0);
    }
}
