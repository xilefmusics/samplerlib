use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
use std::f64::consts::TAU;
use std::sync::Arc;

const TARGET_RATE: u32 = 24_000;
const RHYTHM_RATE: f64 = 100.0;
const BAND_COUNT: usize = 5;
const FEATURE_RESERVE_BLOCK: usize = 256;
const BAND_EDGES: [(f64, f64); BAND_COUNT] = [
    (30.0, 150.0),
    (150.0, 500.0),
    (500.0, 2_000.0),
    (2_000.0, 6_000.0),
    (6_000.0, 12_000.0),
];
const FAMILY_FACTORS: [f64; 7] = [1.0 / 3.0, 0.5, 2.0 / 3.0, 1.0, 1.5, 2.0, 3.0];
type RawFeatureFrames = Vec<Vec<Vec<u16>>>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectBpmConfig {
    #[doc = "Lowest permitted tempo candidate in beats per minute. This is a hard output bound."]
    pub min_bpm: f64,
    #[doc = "Highest permitted tempo candidate in beats per minute. This is a hard output bound."]
    pub max_bpm: f64,
    #[doc = "Optional soft preference for a tempo interval; evidence can override this preference."]
    pub preferred_bpm_range: Option<(f64, f64)>,
    #[doc = "Hop duration in milliseconds used to sample onset features."]
    pub fft_hop_ms: f64,
    #[doc = "Enables phase-coherence and robust grid regression to refine candidate tempos."]
    pub refine_tempo: bool,
    #[doc = "Enables local tempo tracking and tempo segment output."]
    pub detect_tempo_changes: bool,
    #[doc = "Maximum number of tempo hypotheses returned, including the selected tempo."]
    pub max_candidates: usize,
}

impl Default for DetectBpmConfig {
    fn default() -> Self {
        Self {
            min_bpm: 30.0,
            max_bpm: 300.0,
            preferred_bpm_range: None,
            fft_hop_ms: 5.0,
            refine_tempo: true,
            detect_tempo_changes: true,
            max_candidates: 5,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectBpmResult {
    #[doc = "Selected representative tempo in beats per minute, without integer rounding."]
    pub bpm: f64,
    #[doc = "Heuristic evidence quality for the selected tempo family; this is not a probability."]
    pub confidence: f64,
    #[doc = "Heuristic evidence that distinguishes the selected beat level from related metrical levels."]
    pub metrical_confidence: f64,
    #[doc = "Heuristic suitability of the recording for one constant tempo, from section agreement and grid fit."]
    pub tempo_stability: f64,
    #[doc = "True only when available section and grid evidence supports a stable single tempo; unavailable evidence is not treated as stability."]
    pub is_constant_tempo: bool,
    pub tempo_behavior: TempoBehavior,
    pub beat_grid: Option<BeatGridEstimate>,
    #[doc = "Empirical BPM error scale estimated from robust timing residuals and temporal span; not a calibrated confidence interval."]
    pub bpm_uncertainty: Option<f64>,
    #[doc = "Median absolute observed onset-to-grid residual in milliseconds; absent for a variable or unsupported global grid."]
    pub grid_residual_ms: Option<f64>,
    #[doc = "Tempo hypotheses sorted by descending normalized heuristic score, with the selected tempo first."]
    pub candidates: Vec<TempoCandidate>,
    #[doc = "Locally supported tempo spans in original input sample coordinates; empty when tracking is disabled or unsupported."]
    pub tempo_segments: Vec<TempoSegment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TempoBehavior {
    Constant,
    Variable,
    Undetermined,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatGridEstimate {
    pub bpm: f64,
    pub phase_samples: f64,
    pub period_samples: f64,
    pub residual_ms: f64,
    pub coverage: f64,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct TempoCandidate {
    #[doc = "Candidate tempo in beats per minute."]
    pub bpm: f64,
    #[doc = "Normalized heuristic candidate score in the range from zero to one."]
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct TempoSegment {
    #[doc = "Inclusive start position in samples of the original input audio."]
    pub start_sample: u64,
    #[doc = "Exclusive end position in samples of the original input audio."]
    pub end_sample: u64,
    #[doc = "Representative local tempo in beats per minute."]
    pub bpm: f64,
    #[doc = "Heuristic evidence quality for this local tempo, not a probability."]
    pub confidence: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectBpmError {
    InvalidSampleRate,
    InvalidAnalysisConfig,
    InsufficientAudio,
    TempoNotFound,
    SampleCountOverflow,
    AllocationFailed,
    FftFailure,
    InvalidAnalysisState,
}

impl std::fmt::Display for DetectBpmError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSampleRate => {
                formatter.write_str("sample rate must be between 8000 and 192000 Hz")
            }
            Self::InvalidAnalysisConfig => {
                formatter.write_str("BPM analysis config is outside supported limits")
            }
            Self::InsufficientAudio => {
                formatter.write_str("audio is too short for reliable tempo analysis")
            }
            Self::TempoNotFound => {
                formatter.write_str("no sufficiently periodic tempo evidence was found")
            }
            Self::SampleCountOverflow => formatter.write_str("audio sample count overflowed"),
            Self::AllocationFailed => formatter.write_str("could not allocate analysis storage"),
            Self::FftFailure => formatter.write_str("FFT processing failed"),
            Self::InvalidAnalysisState => formatter.write_str("invalid BPM analysis state"),
        }
    }
}

impl std::error::Error for DetectBpmError {}

#[derive(Clone, Copy, Default)]
struct OnsetEvent {
    time: f64,
    strength: f64,
    bands: [f64; BAND_COUNT],
}

struct Features {
    rate: f64,
    rhythm_envelopes: Vec<Vec<f32>>,
    combined: Vec<f32>,
    rhythm: Vec<f32>,
    autocorrelations: Vec<Vec<f64>>,
    local_autocorrelations: Vec<Vec<f64>>,
    fourier: Vec<FourierCurve>,
    events: Vec<OnsetEvent>,
    intervals: Vec<EventInterval>,
    event_quality: f64,
    duration: f64,
}

struct FourierCurve {
    bins: Vec<f64>,
    size: usize,
    rate: f64,
    energy_norm: f64,
}

#[derive(Clone, Copy)]
struct EventInterval {
    interval: f64,
    weight: f64,
}

#[derive(Clone, Copy, Default)]
struct CandidateEvidence {
    bpm: f64,
    autocorrelation: f64,
    fourier: f64,
    intervals: f64,
    local_section: f64,
    observations: usize,
    strength: f64,
    provenance: u8,
}

#[derive(Clone, Copy, Default)]
struct ScoreParts {
    family: f64,
    beat_level: f64,
    section: f64,
    accent: f64,
    reliability: f64,
    total: f64,
}

#[derive(Clone, Copy)]
struct GridFit {
    bpm: f64,
    phase_seconds: f64,
    residual_ms: f64,
    coverage: f64,
    support: usize,
    span: f64,
    beat_occupancy: f64,
    subdivision_occupancy: f64,
    timing_score: f64,
    subdivision_count: usize,
    swing_model: bool,
    swing_ratio: Option<f64>,
}

#[derive(Clone)]
struct LocalTempo {
    start: f64,
    end: f64,
    support_start: f64,
    support_end: f64,
    bpm: f64,
    raw_bpm: f64,
    confidence: f64,
    autocorrelation: Vec<f64>,
    hypotheses: Vec<(f64, f64)>,
}

struct SpectralOnsetResolution {
    fft: Arc<dyn RealToComplex<f32>>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    window: Vec<f32>,
    bins_by_band: Vec<Option<usize>>,
    previous: Vec<f32>,
    current_log: Vec<f32>,
    magnitude: Vec<f32>,
    previous_band_energy: [f64; BAND_COUNT],
    previous_wide_energy: f64,
}

struct SpectralOnsetStream {
    resolutions: Vec<SpectralOnsetResolution>,
    raw_features: Vec<Vec<Vec<u16>>>,
    activity: Vec<f32>,
    pcm_ring: Vec<f32>,
    hop: usize,
    lookahead: u64,
    next_center: u64,
    sample_count: u64,
    frame_count: usize,
}

struct StreamingResampler {
    source_rate: u32,
    target_rate: u32,
    radius: usize,
    taps: usize,
    phases: usize,
    coefficients: Vec<f64>,
    ring: Vec<f32>,
    input_count: u64,
    next_output: u64,
}

pub struct BpmStreamAnalyzer {
    sample_rate: u32,
    analysis_rate: u32,
    config: DetectBpmConfig,
    received_samples: u64,
    dc_estimate: f64,
    dc_initialized: bool,
    dc_alpha: f64,
    gain_power: f64,
    failed: bool,
    resampler: Option<StreamingResampler>,
    spectral: SpectralOnsetStream,
}

fn filled_vec<T: Clone>(length: usize, value: T) -> Result<Vec<T>, DetectBpmError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| DetectBpmError::AllocationFailed)?;
    values.resize(length, value);
    Ok(values)
}

fn push_feature_value(values: &mut Vec<f32>, value: f32) -> Result<(), DetectBpmError> {
    if values.len() == values.capacity() {
        values
            .try_reserve_exact(FEATURE_RESERVE_BLOCK)
            .map_err(|_| DetectBpmError::AllocationFailed)?;
    }
    values.push(value);
    Ok(())
}

fn encode_feature(value: f32) -> u16 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    (f64::from(value).ln_1p() * 4_096.0)
        .round()
        .clamp(0.0, f64::from(u16::MAX)) as u16
}

fn decode_feature(value: u16) -> f32 {
    (f64::from(value) / 4_096.0).exp_m1() as f32
}

fn push_raw_feature(values: &mut Vec<u16>, value: f32) -> Result<(), DetectBpmError> {
    if values.len() == values.capacity() {
        values
            .try_reserve_exact(FEATURE_RESERVE_BLOCK)
            .map_err(|_| DetectBpmError::AllocationFailed)?;
    }
    values.push(encode_feature(value));
    Ok(())
}

impl SpectralOnsetResolution {
    fn new(
        fft_size: usize,
        sample_rate: u32,
        planner: &mut RealFftPlanner<f32>,
    ) -> Result<Self, DetectBpmError> {
        let fft = planner.plan_fft_forward(fft_size);
        let input = fft.make_input_vec();
        let output = fft.make_output_vec();
        let scratch = fft.make_scratch_vec();
        let mut window = Vec::new();
        window
            .try_reserve_exact(fft_size)
            .map_err(|_| DetectBpmError::AllocationFailed)?;
        window.extend(
            (0..fft_size).map(|index| {
                (0.5 - 0.5 * (TAU * index as f64 / (fft_size - 1) as f64).cos()) as f32
            }),
        );
        let mut bins_by_band = Vec::new();
        bins_by_band
            .try_reserve_exact(output.len())
            .map_err(|_| DetectBpmError::AllocationFailed)?;
        for bin in 0..output.len() {
            let frequency = bin as f64 * f64::from(sample_rate) / fft_size as f64;
            bins_by_band.push(BAND_EDGES.iter().position(|(low, high)| {
                frequency >= *low && frequency < high.min(f64::from(sample_rate) / 2.0)
            }));
        }
        Ok(Self {
            fft,
            input,
            output,
            scratch,
            window,
            bins_by_band,
            previous: filled_vec(fft_size / 2 + 1, 0.0)?,
            current_log: filled_vec(fft_size / 2 + 1, 0.0)?,
            magnitude: filled_vec(fft_size / 2 + 1, 0.0)?,
            previous_band_energy: [0.0; BAND_COUNT],
            previous_wide_energy: 0.0,
        })
    }

    fn process_frame(
        &mut self,
        center: u64,
        sample_count: u64,
        pcm_ring: &[f32],
    ) -> Result<[f32; BAND_COUNT + 3], DetectBpmError> {
        let half = self.input.len() / 2;
        let center = i128::from(center);
        for (destination, sample) in self.input.iter_mut().enumerate() {
            let source = center - half as i128 + destination as i128;
            *sample = if source >= 0 && source < i128::from(sample_count) {
                let source = usize::try_from(source as u64 % pcm_ring.len() as u64)
                    .map_err(|_| DetectBpmError::SampleCountOverflow)?;
                pcm_ring[source]
            } else {
                0.0
            } * self.window[destination];
        }
        self.fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .map_err(|_| DetectBpmError::FftFailure)?;
        self.current_log.fill(0.0);
        let mut band_energy = [0.0_f64; BAND_COUNT];
        let mut wide_energy = 0.0_f64;
        for (bin, value) in self.output.iter().enumerate() {
            let magnitude = value.norm();
            self.magnitude[bin] = magnitude;
            if let Some(band) = self.bins_by_band[bin] {
                band_energy[band] += f64::from(magnitude) * f64::from(magnitude);
                wide_energy += f64::from(magnitude) * f64::from(magnitude);
            }
        }
        let mut band_flux = [0.0_f64; BAND_COUNT];
        for (bin, current_magnitude) in self.magnitude.iter().enumerate() {
            let Some(band) = self.bins_by_band[bin] else {
                continue;
            };
            let current = f64::from(*current_magnitude).ln_1p() as f32;
            self.current_log[bin] = current;
            let left = self.previous[bin.saturating_sub(1)];
            let right = self.previous[(bin + 1).min(self.previous.len() - 1)];
            let reference = self.previous[bin].max(left).max(right);
            band_flux[band] += f64::from((current - reference).max(0.0));
        }
        let mut feature_values = [0.0_f32; BAND_COUNT + 3];
        for (feature, flux) in feature_values.iter_mut().take(BAND_COUNT).zip(band_flux) {
            *feature = flux as f32;
        }
        if center > 0 {
            feature_values[BAND_COUNT] = (band_energy[0].sqrt().ln_1p()
                - self.previous_band_energy[0].sqrt().ln_1p())
            .max(0.0) as f32;
            feature_values[BAND_COUNT + 1] = (wide_energy.sqrt().ln_1p()
                - self.previous_wide_energy.sqrt().ln_1p())
            .max(0.0) as f32;
        }
        feature_values[BAND_COUNT + 2] = (wide_energy / self.input.len() as f64).sqrt() as f32;
        self.previous_band_energy = band_energy;
        self.previous_wide_energy = wide_energy;
        self.previous.copy_from_slice(&self.current_log);
        Ok(feature_values)
    }
}

impl SpectralOnsetStream {
    fn new(sample_rate: u32, hop_ms: f64) -> Result<Self, DetectBpmError> {
        let hop = ((f64::from(sample_rate) * hop_ms / 1_000.0).round() as usize).max(1);
        let sizes = [512usize, 1_024, 2_048].map(|size| {
            ((size as f64 * f64::from(sample_rate) / f64::from(TARGET_RATE)).round() as usize)
                .clamp(128, 2_048)
                .next_power_of_two()
        });
        let maximum_size = *sizes
            .iter()
            .max()
            .ok_or(DetectBpmError::InvalidAnalysisState)?;
        let mut planner = RealFftPlanner::<f32>::new();
        let mut resolutions = Vec::new();
        resolutions
            .try_reserve_exact(sizes.len())
            .map_err(|_| DetectBpmError::AllocationFailed)?;
        for size in sizes {
            resolutions.push(SpectralOnsetResolution::new(
                size,
                sample_rate,
                &mut planner,
            )?);
        }
        let mut raw_features = Vec::new();
        raw_features
            .try_reserve_exact(resolutions.len())
            .map_err(|_| DetectBpmError::AllocationFailed)?;
        for _ in &resolutions {
            let mut channels = Vec::new();
            channels
                .try_reserve_exact(BAND_COUNT + 2)
                .map_err(|_| DetectBpmError::AllocationFailed)?;
            channels.resize_with(BAND_COUNT + 2, Vec::new);
            raw_features.push(channels);
        }
        Ok(Self {
            resolutions,
            raw_features,
            activity: Vec::new(),
            pcm_ring: filled_vec(maximum_size, 0.0)?,
            hop,
            lookahead: (maximum_size / 2) as u64,
            next_center: 0,
            sample_count: 0,
            frame_count: 0,
        })
    }

    fn push_sample(&mut self, sample: f32) -> Result<(), DetectBpmError> {
        let current = self.sample_count;
        let next_count = current
            .checked_add(1)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        let ring_index = usize::try_from(current % self.pcm_ring.len() as u64)
            .map_err(|_| DetectBpmError::SampleCountOverflow)?;
        self.pcm_ring[ring_index] = sample;
        self.sample_count = next_count;
        self.process_ready_frames()
    }

    fn process_ready_frames(&mut self) -> Result<(), DetectBpmError> {
        while self
            .next_center
            .checked_add(self.lookahead)
            .is_some_and(|required| required <= self.sample_count)
        {
            self.process_next_frame()?;
        }
        Ok(())
    }

    fn process_next_frame(&mut self) -> Result<(), DetectBpmError> {
        let mut outputs = [[0.0_f32; BAND_COUNT + 3]; 3];
        for (index, resolution) in self.resolutions.iter_mut().enumerate() {
            outputs[index] =
                resolution.process_frame(self.next_center, self.sample_count, &self.pcm_ring)?;
        }
        for (resolution_index, output) in outputs.iter().enumerate() {
            for (feature, value) in output.iter().take(BAND_COUNT + 2).enumerate() {
                push_raw_feature(&mut self.raw_features[resolution_index][feature], *value)?;
            }
        }
        let mut activity = 0.0_f32;
        for output in &outputs {
            activity += output[7] / 3.0;
        }
        push_feature_value(&mut self.activity, activity)?;
        self.frame_count = self
            .frame_count
            .checked_add(1)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        self.next_center = self
            .next_center
            .checked_add(self.hop as u64)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        Ok(())
    }

    fn finish(mut self) -> Result<(RawFeatureFrames, Vec<f32>, u64), DetectBpmError> {
        while self.next_center < self.sample_count {
            self.process_next_frame()?;
        }
        let expected_frames = if self.sample_count == 0 {
            0
        } else {
            usize::try_from((self.sample_count - 1) / self.hop as u64 + 1)
                .map_err(|_| DetectBpmError::SampleCountOverflow)?
        };
        if self.frame_count != expected_frames
            || self.activity.len() != expected_frames
            || self.raw_features.iter().any(|resolution| {
                resolution
                    .iter()
                    .any(|channel| channel.len() != expected_frames)
            })
        {
            return Err(DetectBpmError::InvalidAnalysisState);
        }
        Ok((self.raw_features, self.activity, self.sample_count))
    }
}

impl StreamingResampler {
    fn new(source_rate: u32, target_rate: u32) -> Result<Self, DetectBpmError> {
        let ratio = f64::from(target_rate) / f64::from(source_rate);
        let cutoff = ratio.min(1.0) * 0.94;
        let radius = (20.0 / cutoff).ceil() as usize;
        let taps = radius
            .checked_mul(2)
            .and_then(|value| value.checked_add(1))
            .ok_or(DetectBpmError::AllocationFailed)?;
        let phases = 1_024usize;
        let coefficient_count = phases
            .checked_mul(taps)
            .ok_or(DetectBpmError::AllocationFailed)?;
        let mut coefficients = Vec::new();
        coefficients
            .try_reserve_exact(coefficient_count)
            .map_err(|_| DetectBpmError::AllocationFailed)?;
        for phase in 0..phases {
            let fraction = phase as f64 / phases as f64;
            for offset in -(radius as isize)..=radius as isize {
                let distance = fraction - offset as f64;
                let scaled = distance * cutoff;
                let sinc = if scaled.abs() < 1.0e-12 {
                    1.0
                } else {
                    (std::f64::consts::PI * scaled).sin() / (std::f64::consts::PI * scaled)
                };
                let normalized = distance / radius as f64;
                let window = if normalized.abs() <= 1.0 {
                    0.42 + 0.5 * (std::f64::consts::PI * normalized).cos()
                        + 0.08 * (2.0 * std::f64::consts::PI * normalized).cos()
                } else {
                    0.0
                };
                coefficients.push(cutoff * sinc * window);
            }
        }
        let ring_length = radius
            .checked_mul(2)
            .and_then(|value| value.checked_add(3))
            .ok_or(DetectBpmError::AllocationFailed)?;
        Ok(Self {
            source_rate,
            target_rate,
            radius,
            taps,
            phases,
            coefficients,
            ring: filled_vec(ring_length, 0.0)?,
            input_count: 0,
            next_output: 0,
        })
    }

    fn position(&self, output_index: u64) -> Result<(i128, usize), DetectBpmError> {
        let numerator = u128::from(output_index)
            .checked_mul(u128::from(self.source_rate))
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        let denominator = u128::from(self.target_rate);
        let mut center = numerator / denominator;
        let remainder = numerator % denominator;
        let phase_numerator = remainder
            .checked_mul(self.phases as u128)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        let mut phase = ((phase_numerator * 2 + denominator) / (denominator * 2)) as usize;
        if phase == self.phases {
            center = center
                .checked_add(1)
                .ok_or(DetectBpmError::SampleCountOverflow)?;
            phase = 0;
        }
        Ok((center as i128, phase))
    }

    fn push_sample(&mut self, sample: f32) -> Result<(), DetectBpmError> {
        let index = self.input_count;
        self.input_count = self
            .input_count
            .checked_add(1)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        let ring_index = usize::try_from(index % self.ring.len() as u64)
            .map_err(|_| DetectBpmError::SampleCountOverflow)?;
        self.ring[ring_index] = sample;
        Ok(())
    }

    fn next_ready(&mut self) -> Result<Option<f32>, DetectBpmError> {
        let (center, _) = self.position(self.next_output)?;
        if center + self.radius as i128 >= i128::from(self.input_count) {
            return Ok(None);
        }
        self.make_output()
    }

    fn next_final(&mut self) -> Result<Option<f32>, DetectBpmError> {
        let output_count = (u128::from(self.input_count) * u128::from(self.target_rate))
            / u128::from(self.source_rate);
        if u128::from(self.next_output) >= output_count {
            return Ok(None);
        }
        self.make_output()
    }

    fn make_output(&mut self) -> Result<Option<f32>, DetectBpmError> {
        let (center, phase) = self.position(self.next_output)?;
        let mut sum = 0.0_f64;
        let mut weight_sum = 0.0_f64;
        for (tap, offset) in (-(self.radius as isize)..=self.radius as isize).enumerate() {
            let source = center + offset as i128;
            if source < 0 || source >= i128::from(self.input_count) {
                continue;
            }
            let source = usize::try_from(source as u64 % self.ring.len() as u64)
                .map_err(|_| DetectBpmError::SampleCountOverflow)?;
            let weight = self.coefficients[phase * self.taps + tap];
            sum += f64::from(self.ring[source]) * weight;
            weight_sum += weight;
        }
        let output = (sum / weight_sum.abs().max(1.0e-12) * weight_sum.signum()) as f32;
        self.next_output = self
            .next_output
            .checked_add(1)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        Ok(Some(output))
    }
}

impl BpmStreamAnalyzer {
    pub fn new(sample_rate: u32, config: &DetectBpmConfig) -> Result<Self, DetectBpmError> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(DetectBpmError::InvalidSampleRate);
        }
        if !valid_config(config) {
            return Err(DetectBpmError::InvalidAnalysisConfig);
        }
        let analysis_rate = sample_rate.min(TARGET_RATE);
        let resampler = if sample_rate > TARGET_RATE {
            Some(StreamingResampler::new(sample_rate, TARGET_RATE)?)
        } else {
            None
        };
        let spectral = SpectralOnsetStream::new(analysis_rate, config.fft_hop_ms)?;
        Ok(Self {
            sample_rate,
            analysis_rate,
            config: *config,
            received_samples: 0,
            dc_estimate: 0.0,
            dc_initialized: false,
            dc_alpha: (-TAU * 5.0 / f64::from(sample_rate)).exp(),
            gain_power: 0.0,
            failed: false,
            resampler,
            spectral,
        })
    }

    pub fn process_chunk(&mut self, samples: &[f32]) -> Result<(), DetectBpmError> {
        if self.failed {
            return Err(DetectBpmError::InvalidAnalysisState);
        }
        let chunk_length =
            u64::try_from(samples.len()).map_err(|_| DetectBpmError::SampleCountOverflow)?;
        let final_count = self
            .received_samples
            .checked_add(chunk_length)
            .ok_or(DetectBpmError::SampleCountOverflow)?;
        let result = (|| {
            for sample in samples.iter().copied() {
                let sample = if sample.is_finite() {
                    f64::from(sample.clamp(-8.0, 8.0))
                } else {
                    0.0
                };
                if !self.dc_initialized {
                    self.dc_estimate = sample;
                    self.dc_initialized = true;
                }
                let centered = sample - self.dc_estimate;
                self.dc_estimate += (1.0 - self.dc_alpha) * centered;
                let power = centered * centered;
                let time_constant = if power > self.gain_power { 0.015 } else { 0.5 };
                let gain_alpha = (-1.0 / (time_constant * f64::from(self.sample_rate))).exp();
                self.gain_power = gain_alpha * self.gain_power + (1.0 - gain_alpha) * power;
                let level = self.gain_power.sqrt();
                let gain = if level > 1.0e-8 {
                    (0.1 / level).clamp(0.01, 1_000.0)
                } else {
                    1.0
                };
                let centered = (centered * gain) as f32;
                if let Some(resampler) = &mut self.resampler {
                    resampler.push_sample(centered)?;
                    while let Some(output) = resampler.next_ready()? {
                        self.spectral.push_sample(output)?;
                    }
                } else {
                    self.spectral.push_sample(centered)?;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            self.failed = true;
            return result;
        }
        self.received_samples = final_count;
        result
    }

    pub fn finalize(self) -> Result<DetectBpmResult, DetectBpmError> {
        if self.failed {
            return Err(DetectBpmError::InvalidAnalysisState);
        }
        let sample_rate = self.sample_rate;
        let config = self.config;
        let (features, input_sample_count) = self.finish_features()?;
        analyze_features(features, sample_rate, input_sample_count, &config)
    }

    fn finish_features(mut self) -> Result<(Features, usize), DetectBpmError> {
        if self.received_samples < u64::from(self.sample_rate) * 2 {
            return Err(DetectBpmError::InsufficientAudio);
        }
        if let Some(resampler) = &mut self.resampler {
            while let Some(output) = resampler.next_final()? {
                self.spectral.push_sample(output)?;
            }
        }
        let input_sample_count = usize::try_from(self.received_samples)
            .map_err(|_| DetectBpmError::SampleCountOverflow)?;
        let hop = self.spectral.hop;
        let (raw, activity, analysis_sample_count) = self.spectral.finish()?;
        let frame_count = if analysis_sample_count == 0 {
            0
        } else {
            usize::try_from((analysis_sample_count - 1) / hop as u64 + 1)
                .map_err(|_| DetectBpmError::SampleCountOverflow)?
        };
        if frame_count < 100 {
            return Err(DetectBpmError::InsufficientAudio);
        }
        let analysis_sample_count = usize::try_from(analysis_sample_count)
            .map_err(|_| DetectBpmError::SampleCountOverflow)?;
        let features = features_from_raw(
            raw,
            activity,
            self.analysis_rate,
            hop,
            analysis_sample_count,
        )?;
        Ok((features, input_sample_count))
    }
}

pub fn detect_bpm(
    samples: &[f32],
    sample_rate: u32,
    config: &DetectBpmConfig,
) -> Result<DetectBpmResult, DetectBpmError> {
    let mut analyzer = BpmStreamAnalyzer::new(sample_rate, config)?;
    analyzer.process_chunk(samples)?;
    analyzer.finalize()
}

fn analyze_features(
    features: Features,
    sample_rate: u32,
    sample_count: usize,
    config: &DetectBpmConfig,
) -> Result<DetectBpmResult, DetectBpmError> {
    let minimum_evidence_duration = (240.0 / config.max_bpm).max(2.0);
    if features.events.len() < 4 || features.duration < minimum_evidence_duration {
        return Err(DetectBpmError::TempoNotFound);
    }
    let candidates = generate_candidates(&features, config);
    if candidates.is_empty() {
        return Err(DetectBpmError::TempoNotFound);
    }
    let mut scored: Vec<(f64, ScoreParts, Option<GridFit>)> = candidates
        .iter()
        .map(|bpm| {
            let parts = score_candidate(*bpm, &features, config);
            (*bpm, parts, None)
        })
        .collect();
    if config.refine_tempo {
        let mut rank: Vec<usize> = (0..scored.len()).collect();
        rank.sort_by(|left, right| scored[*right].1.total.total_cmp(&scored[*left].1.total));
        for index in rank.into_iter().take(16) {
            let Some(fit) = refine_candidate(scored[index].0, &features, config) else {
                continue;
            };
            let refined_parts = score_candidate(fit.bpm, &features, config);
            if refined_parts.total + 0.02 < scored[index].1.total {
                continue;
            }
            scored[index] = (fit.bpm, refined_parts, Some(fit));
        }
    }
    merge_scored(&mut scored);
    scored.sort_by(|left, right| right.1.total.total_cmp(&left.1.total));
    let selected = *scored.first().ok_or(DetectBpmError::TempoNotFound)?;
    if selected.1.total < 0.07 || selected.1.reliability < 0.04 || selected.1.family < 0.10 {
        return Err(DetectBpmError::TempoNotFound);
    }
    let local_tempos = local_tempos(&features, config, selected.0);
    let stability = estimate_stability(
        &local_tempos,
        &features.events,
        selected.0,
        selected.2,
        features.duration,
    );
    let behavior_segments =
        make_segments(&local_tempos, &features.events, sample_rate, sample_count);
    let local_drift = local_tempo_drift(&local_tempos, selected.0)
        .max(tempo_segment_drift(&behavior_segments, selected.0));
    let tempo_behavior = if local_tempos.len() >= 2 && stability >= 0.62 && local_drift <= 0.0035 {
        TempoBehavior::Constant
    } else if local_tempos.len() >= 2 && (stability < 0.62 || local_drift > 0.0035) {
        TempoBehavior::Variable
    } else {
        TempoBehavior::Undetermined
    };
    let evidence = (selected.1.total * 1.8 * (0.65 + 0.35 * selected.1.family)).clamp(0.0, 1.0);
    let section_support = if local_tempos.is_empty() {
        0.45
    } else {
        (local_tempos.len() as f64 / (features.duration / 8.0).max(1.0)).clamp(0.2, 1.0)
    };
    let coverage = (selected.2.map_or(0.25, |fit| fit.coverage) * 0.55
        + selected.1.section * 0.25
        + section_support * 0.20)
        .clamp(0.0, 1.0);
    let confidence =
        (evidence * (0.50 + 0.28 * selected.1.reliability + 0.22 * coverage)).clamp(0.0, 1.0);
    let related_score = scored
        .iter()
        .skip(1)
        .filter(|item| is_related_tempo(item.0, selected.0))
        .map(|item| item.1.total)
        .fold(0.0_f64, f64::max);
    let metrical_margin = ((selected.1.total - related_score) / selected.1.total.max(1.0e-9))
        .clamp(0.0, 1.0)
        * (0.55 + selected.1.accent * 0.45);
    let metrical_confidence = metrical_margin
        * (0.25 + selected.1.beat_level * 0.75)
        * selected.2.map_or(0.75, |fit| {
            if fit.swing_model {
                0.92 - (fit.swing_ratio.unwrap_or(0.625) - 0.625).abs() * 0.24
            } else {
                match fit.subdivision_count {
                    1 => 1.0,
                    2 => 0.92,
                    3 => 0.84,
                    _ => 0.78,
                }
            }
        });
    let unrelated_score = scored
        .iter()
        .skip(1)
        .filter(|item| !is_related_tempo(item.0, selected.0))
        .map(|item| item.1.total)
        .fold(0.0_f64, f64::max);
    let separation =
        ((selected.1.total - unrelated_score) / selected.1.total.max(1.0e-9)).clamp(0.0, 1.0);
    let confidence = finite_unit(confidence * (0.70 + 0.30 * separation));
    let grid_fit = selected
        .2
        .filter(|_| tempo_behavior == TempoBehavior::Constant);
    let uncertainty = grid_fit.and_then(|fit| {
        (fit.span >= 8.0 && fit.support >= 5).then(|| {
            let timing = (fit.residual_ms * 1.4826 / 1_000.0).max(config.fft_hop_ms / 2_000.0);
            let independent_support = fit.support as f64 / fit.subdivision_count.max(1) as f64;
            let sampling = (12.0 / independent_support.max(1.0)).sqrt();
            (fit.bpm * timing * sampling / fit.span).max(0.000_02)
        })
    });
    let candidates_out = make_public_candidates(&scored, selected.0, config.max_candidates);
    let beat_grid = grid_fit.and_then(|fit| {
        let period_seconds = 60.0 / fit.bpm;
        let grid_confidence = finite_unit(
            grid_fit_quality(fit)
                * (0.45 + 0.55 * metrical_confidence)
                * (0.60 + 0.40 * fit.coverage),
        );
        if fit.support < 8 || fit.span < 8.0 || fit.coverage < 0.2 || grid_confidence < 0.28 {
            return None;
        }
        let period_samples = period_seconds * f64::from(sample_rate);
        let phase_samples = (fit.phase_seconds * f64::from(sample_rate)).rem_euclid(period_samples);
        (period_samples.is_finite() && phase_samples.is_finite()).then_some(BeatGridEstimate {
            bpm: fit.bpm,
            phase_samples,
            period_samples,
            residual_ms: fit.residual_ms,
            coverage: fit.coverage.clamp(0.0, 1.0),
            confidence: grid_confidence,
        })
    });
    let segments = if config.detect_tempo_changes {
        behavior_segments
    } else {
        Vec::new()
    };
    Ok(DetectBpmResult {
        bpm: selected.0,
        confidence: finite_unit(confidence),
        metrical_confidence: finite_unit(metrical_confidence),
        tempo_stability: finite_unit(stability),
        is_constant_tempo: tempo_behavior == TempoBehavior::Constant,
        tempo_behavior,
        beat_grid,
        bpm_uncertainty: uncertainty.filter(|value| value.is_finite()),
        grid_residual_ms: grid_fit
            .map(|fit| fit.residual_ms)
            .filter(|value| value.is_finite()),
        candidates: candidates_out,
        tempo_segments: segments,
    })
}

fn valid_config(config: &DetectBpmConfig) -> bool {
    config.min_bpm.is_finite()
        && config.max_bpm.is_finite()
        && (20.0..=400.0).contains(&config.min_bpm)
        && (20.0..=400.0).contains(&config.max_bpm)
        && config.min_bpm < config.max_bpm
        && config.fft_hop_ms.is_finite()
        && (1.0..=20.0).contains(&config.fft_hop_ms)
        && (1..=20).contains(&config.max_candidates)
        && config.preferred_bpm_range.is_none_or(|(low, high)| {
            low.is_finite() && high.is_finite() && low >= 20.0 && high <= 400.0 && low < high
        })
}

#[cfg(test)]
fn resample_bandlimited(
    input: &[f32],
    dc: f64,
    scale: f64,
    source_rate: u32,
    target_rate: u32,
) -> Option<Vec<f32>> {
    let output_len = ((input.len() as u128 * u128::from(target_rate)) / u128::from(source_rate))
        .try_into()
        .ok()?;
    let mut output = Vec::new();
    output.try_reserve_exact(output_len).ok()?;
    let ratio = f64::from(target_rate) / f64::from(source_rate);
    let cutoff = ratio.min(1.0) * 0.94;
    let radius = (20.0 / cutoff).ceil() as isize;
    let phases = 1_024usize;
    let mut coefficients = Vec::with_capacity(phases * (radius as usize * 2 + 1));
    for phase in 0..phases {
        let fraction = phase as f64 / phases as f64;
        for offset in -radius..=radius {
            let distance = fraction - offset as f64;
            let scaled = distance * cutoff;
            let sinc = if scaled.abs() < 1.0e-12 {
                1.0
            } else {
                (std::f64::consts::PI * scaled).sin() / (std::f64::consts::PI * scaled)
            };
            let normalized = distance / radius as f64;
            let window = if normalized.abs() <= 1.0 {
                0.42 + 0.5 * (std::f64::consts::PI * normalized).cos()
                    + 0.08 * (2.0 * std::f64::consts::PI * normalized).cos()
            } else {
                0.0
            };
            coefficients.push(cutoff * sinc * window);
        }
    }
    let taps = radius as usize * 2 + 1;
    for index in 0..output_len {
        let position = index as f64 / ratio;
        let mut center = position.floor() as isize;
        let mut phase = ((position - center as f64) * phases as f64).round() as usize;
        if phase == phases {
            center += 1;
            phase = 0;
        }
        let mut sum = 0.0_f64;
        let mut weight_sum = 0.0_f64;
        for (tap, offset) in (-radius..=radius).enumerate() {
            let source = center + offset;
            if source < 0 || source >= input.len() as isize {
                continue;
            }
            let weight = coefficients[phase * taps + tap];
            let sample = input[source as usize];
            let value = if sample.is_finite() {
                (f64::from(sample.clamp(-8.0, 8.0)) - dc) * scale
            } else {
                0.0
            };
            sum += value * weight;
            weight_sum += weight;
        }
        output.push((sum / weight_sum.abs().max(1.0e-12) * weight_sum.signum()) as f32);
    }
    Some(output)
}

fn features_from_raw(
    raw: RawFeatureFrames,
    activity: Vec<f32>,
    sample_rate: u32,
    hop: usize,
    audio_len: usize,
) -> Result<Features, DetectBpmError> {
    let frame_count = raw
        .first()
        .and_then(|resolution| resolution.first())
        .map(Vec::len)
        .ok_or(DetectBpmError::InvalidAnalysisState)?;
    if raw.len() != 3
        || raw
            .iter()
            .any(|resolution| resolution.len() != BAND_COUNT + 2)
    {
        return Err(DetectBpmError::InvalidAnalysisState);
    }
    if activity.len() != frame_count {
        return Err(DetectBpmError::InvalidAnalysisState);
    }
    let mut accum = vec![vec![0.0_f32; frame_count]; BAND_COUNT + 2];
    for mut resolution in raw {
        if resolution
            .iter()
            .any(|feature| feature.len() != frame_count)
        {
            return Err(DetectBpmError::InvalidAnalysisState);
        }
        for feature in 0..accum.len() {
            let compressed = std::mem::take(&mut resolution[feature]);
            let mut values = Vec::new();
            values
                .try_reserve_exact(frame_count)
                .map_err(|_| DetectBpmError::AllocationFailed)?;
            values.extend(compressed.into_iter().map(decode_feature));
            let reliability = normalize_envelope_with_floor(&mut values, 0.0);
            if reliability > 0.0 {
                for (destination, source) in accum[feature].iter_mut().zip(values) {
                    *destination += (source * reliability as f32) / 3.0;
                }
            }
        }
    }
    let envelopes: Vec<Vec<f32>> = accum
        .into_iter()
        .map(|mut envelope| {
            normalize_envelope_with_floor(&mut envelope, 0.0);
            envelope
        })
        .collect();
    let rhythm_envelopes: Vec<Vec<f32>> = envelopes
        .iter()
        .map(|envelope| downsample(envelope, f64::from(sample_rate) / hop as f64, RHYTHM_RATE))
        .collect();
    let mut combined = vec![0.0_f32; frame_count];
    let weights = [1.35_f32, 1.0, 0.8, 0.9, 0.55, 0.45, 0.35];
    let weight_sum: f32 = weights.iter().sum();
    for frame in 0..frame_count {
        combined[frame] = envelopes
            .iter()
            .zip(weights)
            .map(|(envelope, weight)| envelope[frame] * weight)
            .sum::<f32>()
            / weight_sum;
    }
    let rhythm = downsample(&combined, f64::from(sample_rate) / hop as f64, RHYTHM_RATE);
    let mut planner = RealFftPlanner::<f32>::new();
    let autocorrelations = rhythm_envelopes
        .iter()
        .map(|values| normalized_autocorrelation(values, &mut planner))
        .collect();
    let local_autocorrelations = rhythm_sections(&rhythm)
        .into_iter()
        .map(|section| normalized_autocorrelation(section, &mut planner))
        .collect();
    let mut fourier_planner = RealFftPlanner::<f32>::new();
    let fourier = rhythm_envelopes
        .iter()
        .map(|values| fourier_curve(values, RHYTHM_RATE, &mut fourier_planner))
        .collect();
    let activity_peak = activity.iter().copied().fold(0.0_f32, f32::max);
    let activity_threshold = if activity_peak > 0.0 {
        let mut relative_activity: Vec<f32> = activity
            .iter()
            .copied()
            .filter(|value| *value > 0.0)
            .map(|value| value / activity_peak)
            .collect();
        quantile_f32(&mut relative_activity, 0.25).unwrap_or(0.0) * 0.02
    } else {
        f32::INFINITY
    };
    let activity_mask: Vec<bool> = activity
        .iter()
        .map(|energy| activity_peak > 0.0 && *energy / activity_peak >= activity_threshold)
        .collect();
    let events = extract_events(&combined, &envelopes, &activity_mask, hop, sample_rate);
    let intervals = neighboring_intervals(&events);
    let duration = audio_len as f64 / f64::from(sample_rate);
    let event_quality = event_quality(&events, duration);
    Ok(Features {
        rate: f64::from(sample_rate) / hop as f64,
        rhythm_envelopes,
        combined,
        rhythm,
        autocorrelations,
        local_autocorrelations,
        fourier,
        events,
        intervals,
        event_quality,
        duration,
    })
}

#[cfg(test)]
fn stft_onsets(
    audio: &[f32],
    sample_rate: u32,
    hop: usize,
    frame_count: usize,
    fft_size: usize,
    planner: &mut RealFftPlanner<f32>,
) -> Result<Vec<Vec<f32>>, DetectBpmError> {
    let fft = planner.plan_fft_forward(fft_size);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let window: Vec<f32> = (0..fft_size)
        .map(|index| (0.5 - 0.5 * (TAU * index as f64 / (fft_size - 1) as f64).cos()) as f32)
        .collect();
    let mut bins_by_band = vec![None; output.len()];
    for (bin, band) in bins_by_band.iter_mut().enumerate() {
        let frequency = bin as f64 * f64::from(sample_rate) / fft_size as f64;
        *band = BAND_EDGES.iter().position(|(low, high)| {
            frequency >= *low && frequency < high.min(f64::from(sample_rate) / 2.0)
        });
    }
    let mut previous = vec![0.0_f32; output.len()];
    let mut current_log = vec![0.0_f32; output.len()];
    let mut magnitude = vec![0.0_f32; output.len()];
    let mut previous_band_energy = [0.0_f64; BAND_COUNT];
    let mut previous_wide_energy = 0.0_f64;
    let mut features: Vec<Vec<f32>> = (0..BAND_COUNT + 3)
        .map(|_| Vec::with_capacity(frame_count))
        .collect();
    for frame in 0..frame_count {
        let mut feature_values = [0.0_f32; BAND_COUNT + 3];
        let center = frame * hop;
        let half = fft_size / 2;
        let start = center.saturating_sub(half);
        let end = (center + fft_size - half).min(audio.len());
        input.fill(0.0);
        for (source, sample) in audio.iter().enumerate().take(end).skip(start) {
            let destination = source + half - center;
            input[destination] = *sample * window[destination];
        }
        fft.process_with_scratch(&mut input, &mut output, &mut scratch)
            .map_err(|_| DetectBpmError::TempoNotFound)?;
        current_log.fill(0.0);
        let mut band_energy = [0.0_f64; BAND_COUNT];
        let mut wide_energy = 0.0_f64;
        for (bin, value) in output.iter().enumerate() {
            let mag = value.norm();
            magnitude[bin] = mag;
            if let Some(band) = bins_by_band[bin] {
                band_energy[band] += f64::from(mag) * f64::from(mag);
                wide_energy += f64::from(mag) * f64::from(mag);
            }
        }
        let mut band_flux = [0.0_f64; BAND_COUNT];
        for (bin, current_magnitude) in magnitude.iter().enumerate() {
            let Some(band) = bins_by_band[bin] else {
                continue;
            };
            let current = f64::from(*current_magnitude).ln_1p() as f32;
            current_log[bin] = current;
            let left = previous[bin.saturating_sub(1)];
            let right = previous[(bin + 1).min(previous.len() - 1)];
            let reference = previous[bin].max(left).max(right);
            band_flux[band] += f64::from((current - reference).max(0.0));
        }
        for (band, value) in feature_values.iter_mut().take(BAND_COUNT).enumerate() {
            *value = band_flux[band] as f32;
        }
        if frame > 0 {
            feature_values[BAND_COUNT] = (band_energy[0].sqrt().ln_1p()
                - previous_band_energy[0].sqrt().ln_1p())
            .max(0.0) as f32;
            feature_values[BAND_COUNT + 1] =
                (wide_energy.sqrt().ln_1p() - previous_wide_energy.sqrt().ln_1p()).max(0.0) as f32;
        }
        feature_values[BAND_COUNT + 2] = (wide_energy / fft_size as f64).sqrt() as f32;
        previous_band_energy = band_energy;
        previous_wide_energy = wide_energy;
        previous.copy_from_slice(&current_log);
        for (feature, value) in features.iter_mut().zip(feature_values) {
            feature.push(value);
        }
    }
    Ok(features)
}

fn normalize_envelope_with_floor(values: &mut [f32], minimum: f32) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let med = percentile_f32(values, 0.5);
    let mut positive: Vec<f32> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value > minimum)
        .collect();
    if positive.is_empty() {
        values.fill(0.0);
        return 0.0;
    }
    let p90 = quantile_f32(&mut positive, 0.9).unwrap_or(0.0);
    let p99 = quantile_f32(&mut positive, 0.99).unwrap_or(0.0);
    let scale = (p90 - med).max((p99 - med) * 0.45);
    if !scale.is_finite() || scale <= minimum {
        values.fill(0.0);
        return 0.0;
    }
    let reliability =
        f64::from(((p90 - med) / p99.max(minimum.max(f32::MIN_POSITIVE))).clamp(0.0, 1.0));
    for value in values {
        *value = ((*value - med).max(0.0) / scale).clamp(0.0, 4.0);
    }
    reliability
}

fn extract_events(
    combined: &[f32],
    envelopes: &[Vec<f32>],
    activity: &[bool],
    hop: usize,
    sample_rate: u32,
) -> Vec<OnsetEvent> {
    let mut positive: Vec<f32> = combined
        .iter()
        .copied()
        .filter(|value| *value > 0.05)
        .collect();
    let global_threshold = (quantile_f32(&mut positive, 0.60).unwrap_or(0.2) * 0.55).max(0.12);
    let block = (0.5 * f64::from(sample_rate) / hop as f64).round().max(1.0) as usize;
    let radius = block.saturating_mul(2);
    let mut thresholds = vec![global_threshold; combined.len()];
    for start in (0..combined.len()).step_by(block) {
        let lower = start.saturating_sub(radius);
        let upper = (start + block + radius).min(combined.len());
        let mut local: Vec<f32> = combined[lower..upper]
            .iter()
            .copied()
            .filter(|value| *value > 0.02)
            .collect();
        let threshold = (quantile_f32(&mut local, 0.60).unwrap_or(global_threshold) * 0.55)
            .max(0.08)
            .min(global_threshold);
        thresholds[start..(start + block).min(combined.len())].fill(threshold);
    }
    let mut events = Vec::new();
    let min_gap = (0.045 * f64::from(sample_rate) / hop as f64).round() as usize;
    let mut last = 0usize;
    for index in 1..combined.len().saturating_sub(1) {
        if !activity.get(index).copied().unwrap_or(false)
            || combined[index] < thresholds[index]
            || combined[index] < combined[index - 1]
            || combined[index] < combined[index + 1]
        {
            continue;
        }
        if !events.is_empty() && index.saturating_sub(last) < min_gap {
            if combined[index]
                > events
                    .last()
                    .map_or(0.0, |event: &OnsetEvent| event.strength as f32)
            {
                events.pop();
            } else {
                continue;
            }
        }
        let left = f64::from(combined[index - 1]);
        let center = f64::from(combined[index]);
        let right = f64::from(combined[index + 1]);
        let denominator = left - 2.0 * center + right;
        let delta = if denominator.abs() > 1.0e-12 {
            (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let bands = std::array::from_fn(|band| f64::from(envelopes[band][index]));
        let strength = f64::from(combined[index]).clamp(0.0, 4.0);
        events.push(OnsetEvent {
            time: (index as f64 + delta) * hop as f64 / f64::from(sample_rate),
            strength,
            bands,
        });
        last = index;
    }
    events
}

fn generate_candidates(features: &Features, config: &DetectBpmConfig) -> Vec<f64> {
    let mut observations = Vec::new();
    let min_bpm = (config.min_bpm / 3.0).max(5.0);
    let max_bpm = (config.max_bpm * 3.0).min(1_200.0);
    for (index, curve) in features.autocorrelations.iter().enumerate() {
        for (bpm, strength) in autocorrelation_peaks(curve, min_bpm, max_bpm, 10) {
            append_evidence_family(&mut observations, bpm, strength, 1, config);
        }
        if let Some(curve) = features.fourier.get(index) {
            for (bpm, strength) in fourier_peaks(curve, min_bpm, max_bpm, 12) {
                append_evidence_family(&mut observations, bpm, strength, 2, config);
            }
        }
    }
    for event_interval in &features.intervals {
        let interval = event_interval.interval;
        if !(0.12..=4.0).contains(&interval) {
            continue;
        }
        let base = 60.0 / interval;
        append_evidence_family(&mut observations, base, event_interval.weight, 4, config);
    }
    for curve in &features.local_autocorrelations {
        for (bpm, strength) in autocorrelation_peaks(curve, min_bpm, max_bpm, 4) {
            append_evidence_family(&mut observations, bpm, strength, 8, config);
        }
    }
    if observations.is_empty() {
        return Vec::new();
    }
    normalize_candidate_observations(&mut observations);
    observations.sort_by(|left, right| left.bpm.total_cmp(&right.bpm));
    let mut clusters: Vec<CandidateEvidence> = Vec::new();
    let mut cluster_start = 0usize;
    while cluster_start < observations.len() {
        let anchor = observations[cluster_start].bpm;
        let mut cluster_end = cluster_start + 1;
        while cluster_end < observations.len()
            && (observations[cluster_end].bpm / anchor).ln().abs() <= 0.006
        {
            cluster_end += 1;
        }
        clusters.push(combine_candidate_cluster(
            &observations[cluster_start..cluster_end],
        ));
        cluster_start = cluster_end;
    }
    clusters.sort_by(|left, right| right.strength.total_cmp(&left.strength));
    let mut selected = Vec::new();
    for primary in clusters
        .iter()
        .take(12)
        .filter(|candidate| candidate.observations > 0 && candidate.provenance != 0)
    {
        push_distinct_candidate(&mut selected, primary.bpm);
        for factor in FAMILY_FACTORS {
            let related_bpm = primary.bpm * factor;
            if !(config.min_bpm..=config.max_bpm).contains(&related_bpm) {
                continue;
            }
            if let Some(related) = clusters.iter().find(|candidate| {
                (candidate.bpm / related_bpm).ln().abs() <= 0.01
                    && candidate.observations > 0
                    && candidate.provenance != 0
            }) {
                push_distinct_candidate(&mut selected, related.bpm);
            }
        }
    }
    for candidate in clusters
        .iter()
        .filter(|candidate| candidate.observations > 0 && candidate.provenance != 0)
    {
        if selected.len() >= 64 {
            break;
        }
        push_distinct_candidate(&mut selected, candidate.bpm);
    }
    selected
}

fn rhythm_sections(values: &[f32]) -> Vec<&[f32]> {
    let window = (12.0 * RHYTHM_RATE) as usize;
    let step = (6.0 * RHYTHM_RATE) as usize;
    let mut sections = Vec::new();
    for start in (0..values.len().saturating_sub(window / 2)).step_by(step.max(1)) {
        let end = (start + window).min(values.len());
        if end.saturating_sub(start) >= window / 2 {
            sections.push(&values[start..end]);
        }
    }
    sections
}

fn push_distinct_candidate(candidates: &mut Vec<f64>, bpm: f64) {
    if candidates
        .iter()
        .all(|candidate| (bpm / candidate).ln().abs() > 0.003)
    {
        candidates.push(bpm);
    }
}

fn append_evidence_family(
    observations: &mut Vec<CandidateEvidence>,
    bpm: f64,
    strength: f64,
    source: u8,
    config: &DetectBpmConfig,
) {
    if !bpm.is_finite() || strength <= 0.0 || !strength.is_finite() {
        return;
    }
    for factor in FAMILY_FACTORS {
        let transformed_bpm = bpm * factor;
        if !(config.min_bpm..=config.max_bpm).contains(&transformed_bpm) {
            continue;
        }
        let transform_weight = if (factor - 1.0).abs() < f64::EPSILON {
            1.0
        } else {
            0.72
        };
        let value = strength * transform_weight;
        let mut evidence = CandidateEvidence {
            bpm: transformed_bpm,
            observations: 1,
            provenance: source,
            ..CandidateEvidence::default()
        };
        match source {
            1 => evidence.autocorrelation = value,
            2 => evidence.fourier = value,
            4 => evidence.intervals = value,
            8 => evidence.local_section = value,
            _ => {}
        }
        observations.push(evidence);
    }
}

fn normalize_candidate_observations(observations: &mut [CandidateEvidence]) {
    let mut maxima = [0.0_f64; 4];
    for item in observations.iter() {
        maxima[0] = maxima[0].max(item.autocorrelation);
        maxima[1] = maxima[1].max(item.fourier);
        maxima[2] = maxima[2].max(item.intervals);
        maxima[3] = maxima[3].max(item.local_section);
    }
    for item in observations {
        for (value, maximum) in [
            &mut item.autocorrelation,
            &mut item.fourier,
            &mut item.intervals,
            &mut item.local_section,
        ]
        .into_iter()
        .zip(maxima)
        {
            if maximum > 0.0 {
                *value = (*value / maximum).clamp(0.0, 1.0);
            }
        }
    }
}

fn combine_candidate_cluster(items: &[CandidateEvidence]) -> CandidateEvidence {
    let mut sums = [0.0_f64; 4];
    let mut log_sums = [0.0_f64; 4];
    let mut counts = [0usize; 4];
    let mut provenance = 0u8;
    for item in items {
        let channels = [
            item.autocorrelation,
            item.fourier,
            item.intervals,
            item.local_section,
        ];
        for (index, value) in channels.into_iter().enumerate() {
            if value > 0.0 {
                sums[index] += value;
                log_sums[index] += item.bpm.ln() * value;
                counts[index] += 1;
            }
        }
        provenance |= item.provenance;
    }
    let support = |index: usize| {
        if counts[index] == 0 {
            0.0
        } else {
            (sums[index] / (counts[index] as f64).sqrt()).clamp(0.0, 1.0)
        }
    };
    let autocorrelation = support(0);
    let fourier = support(1);
    let intervals = support(2);
    let local_section = support(3);
    let source_weights = [0.30, 0.25, 0.15, 0.30];
    let source_strengths = [autocorrelation, fourier, intervals, local_section];
    let weighted_log_bpm = source_strengths
        .iter()
        .enumerate()
        .filter(|(index, strength)| counts[*index] > 0 && **strength > 0.0)
        .map(|(index, strength)| {
            source_weights[index] * strength * log_sums[index] / sums[index].max(1.0e-12)
        })
        .sum::<f64>();
    let center_weight = source_weights
        .iter()
        .zip(source_strengths)
        .map(|(weight, strength)| weight * strength)
        .sum::<f64>()
        .max(1.0e-12);
    let strength =
        0.30 * autocorrelation + 0.25 * fourier + 0.15 * intervals + 0.30 * local_section;
    CandidateEvidence {
        bpm: (weighted_log_bpm / center_weight).exp(),
        autocorrelation,
        fourier,
        intervals,
        local_section,
        observations: counts.into_iter().sum(),
        strength,
        provenance,
    }
}

fn normalized_autocorrelation(values: &[f32], planner: &mut RealFftPlanner<f32>) -> Vec<f64> {
    let n = values.len();
    if n < 32 {
        return Vec::new();
    }
    let mean = values.iter().map(|value| f64::from(*value)).sum::<f64>() / n as f64;
    let variance = values
        .iter()
        .map(|value| (f64::from(*value) - mean).powi(2))
        .sum::<f64>();
    if variance <= 1.0e-15 || !variance.is_finite() {
        return Vec::new();
    }
    let fft_size = n.saturating_mul(2).next_power_of_two();
    let fft = planner.plan_fft_forward(fft_size);
    let inverse = planner.plan_fft_inverse(fft_size);
    let mut input = fft.make_input_vec();
    let mut spectrum = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let mut prefix = vec![0.0_f64; n + 1];
    for (index, value) in values.iter().enumerate() {
        let centered = f64::from(*value) - mean;
        input[index] = centered as f32;
        prefix[index + 1] = prefix[index] + centered * centered;
    }
    if fft
        .process_with_scratch(&mut input, &mut spectrum, &mut scratch)
        .is_err()
    {
        return Vec::new();
    }
    for bin in &mut spectrum {
        *bin *= bin.conj();
    }
    let mut correlation = inverse.make_output_vec();
    let mut inverse_scratch = inverse.make_scratch_vec();
    if inverse
        .process_with_scratch(&mut spectrum, &mut correlation, &mut inverse_scratch)
        .is_err()
    {
        return Vec::new();
    }
    let mut output = vec![0.0; n / 3 + 1];
    for lag in 0..output.len() {
        let overlap = n - lag;
        let left_energy = prefix[overlap];
        let right_energy = prefix[n] - prefix[lag];
        let denominator = (left_energy * right_energy).sqrt();
        if denominator > 1.0e-15 {
            output[lag] =
                (f64::from(correlation[lag]) / fft_size as f64 / denominator).clamp(-1.0, 1.0);
        }
    }
    output
}

fn autocorrelation_at(curve: &[f64], lag: f64) -> f64 {
    if !lag.is_finite() || lag < 2.0 || lag + 1.0 >= curve.len() as f64 {
        return 0.0;
    }
    let lower = lag.floor() as usize;
    let fraction = lag - lower as f64;
    (curve[lower] * (1.0 - fraction) + curve[lower + 1] * fraction).clamp(0.0, 1.0)
}

fn autocorrelation_peaks(
    curve: &[f64],
    min_bpm: f64,
    max_bpm: f64,
    count: usize,
) -> Vec<(f64, f64)> {
    if curve.len() < 8 {
        return Vec::new();
    }
    let min_lag = (RHYTHM_RATE * 60.0 / max_bpm).floor().max(2.0) as usize;
    let max_lag = (RHYTHM_RATE * 60.0 / min_bpm)
        .ceil()
        .min((curve.len() - 1) as f64) as usize;
    let mut peaks = Vec::new();
    for lag in min_lag.saturating_add(1)..max_lag {
        if curve[lag] >= curve[lag - 1] && curve[lag] >= curve[lag + 1] && curve[lag] > 0.025 {
            let refined = (lag as f64 + peak_offset(curve[lag - 1], curve[lag], curve[lag + 1]))
                .clamp(min_lag as f64, max_lag as f64);
            peaks.push((RHYTHM_RATE * 60.0 / refined, curve[lag]));
        }
    }
    peaks.sort_by(|left, right| right.1.total_cmp(&left.1));
    peaks.truncate(count);
    peaks
}

fn peak_offset(left: f64, center: f64, right: f64) -> f64 {
    let divisor = left - 2.0 * center + right;
    if divisor.abs() > 1.0e-12 {
        (0.5 * (left - right) / divisor).clamp(-0.5, 0.5)
    } else {
        0.0
    }
}

fn fourier_curve(values: &[f32], rate: f64, planner: &mut RealFftPlanner<f32>) -> FourierCurve {
    let size = values.len().max(2).next_power_of_two();
    let fft = planner.plan_fft_forward(size);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let mean =
        values.iter().map(|value| f64::from(*value)).sum::<f64>() / values.len().max(1) as f64;
    let mut window_sum = 0.0;
    input.fill(0.0);
    for (index, value) in values.iter().enumerate() {
        let window = 0.5 - 0.5 * (TAU * index as f64 / values.len().max(2) as f64).cos();
        input[index] = ((f64::from(*value) - mean) * window) as f32;
        window_sum += window;
    }
    let _ = fft.process_with_scratch(&mut input, &mut output, &mut scratch);
    let normalization = (2.0 / window_sum.max(1.0)).min(1.0);
    let bins: Vec<f64> = output
        .iter()
        .map(|value| f64::from(value.norm()) * normalization)
        .collect();
    let energy_limit =
        ((10.0_f64.min(rate / 2.0) * size as f64 / rate).floor() as usize).min(bins.len());
    let energy_norm = bins
        .iter()
        .take(energy_limit)
        .skip(1)
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    FourierCurve {
        bins,
        size,
        rate,
        energy_norm,
    }
}

fn fourier_peak_support(curve: &FourierCurve, frequency: f64) -> f64 {
    let bin = frequency * curve.size as f64 / curve.rate;
    if !bin.is_finite() || bin < 1.0 || bin >= (curve.bins.len() - 2) as f64 {
        return 0.0;
    }
    let index = bin.floor() as usize;
    let fraction = bin - index as f64;
    let peak = curve.bins[index] * (1.0 - fraction) + curve.bins[index + 1] * fraction;
    let floor_start = index.saturating_sub(4).max(1);
    let floor_end = (index + 5).min(curve.bins.len() - 1);
    let mut floor_sum = 0.0;
    let mut floor_count = 0usize;
    for (candidate, value) in curve
        .bins
        .iter()
        .enumerate()
        .take(floor_end)
        .skip(floor_start)
    {
        if candidate.abs_diff(index) > 1 {
            floor_sum += *value;
            floor_count += 1;
        }
    }
    let floor = floor_sum / floor_count.max(1) as f64;
    let contrast = ((peak - floor).max(0.0) / (peak + floor + 1.0e-12)).clamp(0.0, 1.0);
    let relative_energy = (peak / curve.energy_norm.max(1.0e-12) * 2.5).clamp(0.0, 1.0);
    (0.55 * contrast + 0.45 * relative_energy).clamp(0.0, 1.0)
}

fn fourier_value_at(curve: &FourierCurve, bpm: f64) -> f64 {
    if !bpm.is_finite() || bpm <= 0.0 {
        return 0.0;
    }
    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for harmonic in 1..=4 {
        let frequency = bpm / 60.0 * harmonic as f64;
        if frequency >= curve.rate / 2.0 {
            break;
        }
        let weight = 1.0 / (harmonic as f64).sqrt();
        numerator += weight * fourier_peak_support(curve, frequency);
        denominator += weight;
    }
    if denominator <= 0.0 {
        0.0
    } else {
        numerator / denominator
    }
}

fn fourier_peaks(
    curve: &FourierCurve,
    min_bpm: f64,
    max_bpm: f64,
    count: usize,
) -> Vec<(f64, f64)> {
    let min_bin = (min_bpm / 60.0 * curve.size as f64 / curve.rate)
        .ceil()
        .max(1.0) as usize;
    let max_bin = (max_bpm / 60.0 * curve.size as f64 / curve.rate)
        .floor()
        .min((curve.bins.len() - 1) as f64) as usize;
    let mut peaks = Vec::new();
    for bin in min_bin.saturating_add(1)..max_bin {
        let value = curve.bins[bin];
        if value > curve.bins[bin - 1] && value >= curve.bins[bin + 1] {
            let offset = peak_offset(curve.bins[bin - 1], value, curve.bins[bin + 1]);
            let frequency = (bin as f64 + offset) * curve.rate / curve.size as f64;
            let strength = fourier_value_at(curve, frequency * 60.0);
            peaks.push((frequency * 60.0, strength));
        }
    }
    peaks.sort_by(|left, right| right.1.total_cmp(&left.1));
    peaks.truncate(count);
    peaks
}

fn score_candidate(bpm: f64, features: &Features, config: &DetectBpmConfig) -> ScoreParts {
    let mut ac = Vec::new();
    let mut spectral = Vec::new();
    for (index, curve) in features.autocorrelations.iter().enumerate() {
        if features
            .rhythm_envelopes
            .get(index)
            .is_none_or(Vec::is_empty)
        {
            continue;
        }
        let peaks = autocorrelation_curve_value(curve, bpm);
        if peaks > 0.0 {
            ac.push(peaks);
        }
    }
    for curve in &features.fourier {
        let fourier = fourier_value_at(curve, bpm);
        if fourier > 0.0 {
            spectral.push(fourier);
        }
    }
    let autocorrelation = trimmed_mean(&mut ac).unwrap_or(0.0).clamp(0.0, 1.0);
    let fourier = trimmed_mean(&mut spectral).unwrap_or(0.0).clamp(0.0, 1.0);
    let intervals = ioi_support(bpm, &features.intervals);
    let phase = phase_support(bpm, &features.events, features.duration);
    let plp = plp_support(bpm, &features.rhythm, RHYTHM_RATE, &features.events);
    let section = section_support(
        bpm,
        &features.local_autocorrelations,
        config.min_bpm,
        config.max_bpm,
    );
    let accent = accent_support(bpm, &features.events);
    let quality = features.event_quality;
    let prior = config.preferred_bpm_range.map_or(1.0, |(low, high)| {
        if (low..=high).contains(&bpm) {
            1.04
        } else {
            0.98
        }
    });
    let family = (0.50 * autocorrelation + 0.32 * fourier + 0.18 * section).clamp(0.0, 1.0);
    let beat_level = (0.43 * phase + 0.27 * intervals + 0.18 * plp + 0.12 * accent).clamp(0.0, 1.0);
    let total =
        ((0.62 * family + 0.38 * beat_level) * (0.35 + 0.65 * quality) * prior).clamp(0.0, 1.0);
    ScoreParts {
        family,
        beat_level,
        section,
        accent,
        reliability: quality,
        total,
    }
}

fn autocorrelation_curve_value(curve: &[f64], bpm: f64) -> f64 {
    if curve.is_empty() || bpm <= 0.0 {
        return 0.0;
    }
    autocorrelation_at(curve, RHYTHM_RATE * 60.0 / bpm)
}

fn ioi_support(bpm: f64, events: &[EventInterval]) -> f64 {
    if events.len() < 4 {
        return 0.0;
    }
    let period = 60.0 / bpm;
    let mut score = 0.0;
    let mut total = 0.0;
    for event in events {
        let interval = event.interval;
        if !(0.12..=4.0).contains(&interval) {
            continue;
        }
        let ratio = interval / period;
        let models = [
            (1.0, 1.0),
            (2.0, 0.82),
            (3.0, 0.68),
            (0.5, 0.52),
            (1.0 / 3.0, 0.38),
            (2.0 / 3.0, 0.44),
            (1.5, 0.55),
        ];
        let best = models
            .iter()
            .map(|(multiple, weight)| {
                let error = (ratio / multiple).ln().abs();
                weight * (-error * error / 0.02).exp()
            })
            .fold(0.0_f64, f64::max);
        let weight = event.weight / (1.0 + interval * 0.2);
        score += weight * best;
        total += weight;
    }
    if total <= 1.0e-12 {
        0.0
    } else {
        (score / total).clamp(0.0, 1.0)
    }
}

fn phase_support(bpm: f64, events: &[OnsetEvent], duration: f64) -> f64 {
    if events.len() < 3 {
        return 0.0;
    }
    let base = 60.0 / bpm;
    let section_count = (duration / 12.0).ceil().max(1.0) as usize;
    let mut section_scores = Vec::new();
    for section in 0..section_count {
        let start = section as f64 * duration / section_count as f64;
        let end = (section + 1) as f64 * duration / section_count as f64;
        let first = events.partition_point(|event| event.time < start);
        let last = events.partition_point(|event| event.time < end);
        let selected = &events[first..last];
        if selected.len() < 3 {
            continue;
        }
        let mut scores = [0.0_f64; 3];
        for (index, subdivision) in [1.0, 2.0, 3.0].into_iter().enumerate() {
            let period = base / subdivision;
            let (re, im, weight) =
                selected
                    .iter()
                    .fold((0.0, 0.0, 0.0), |(re, im, total), event| {
                        let angle = TAU * event.time / period;
                        let w = event.strength.sqrt();
                        (re + w * angle.cos(), im + w * angle.sin(), total + w)
                    });
            if weight > 0.0 {
                scores[index] = (re.hypot(im) / weight).clamp(0.0, 1.0);
            }
        }
        section_scores.push(0.68 * scores[0] + 0.22 * scores[1] + 0.10 * scores[2]);
    }
    trimmed_mean(&mut section_scores)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
}

fn plp_support(bpm: f64, rhythm: &[f32], rate: f64, events: &[OnsetEvent]) -> f64 {
    if rhythm.len() < 100 || events.len() < 4 {
        return 0.0;
    }
    let period = 60.0 / bpm;
    let window = (12.0 * rate).round() as usize;
    let step = (3.0 * rate).round() as usize;
    let window_taper: Vec<f64> = (0..window)
        .map(|offset| 0.5 - 0.5 * (TAU * offset as f64 / window.max(2) as f64).cos())
        .collect();
    let mut pulse = vec![0.0_f64; events.len()];
    let mut norm = vec![0.0_f64; events.len()];
    let mut reliability = vec![0.0_f64; events.len()];
    for start in (0..rhythm.len()).step_by(step.max(1)) {
        let end = (start + window).min(rhythm.len());
        if end.saturating_sub(start) < (period * rate * 2.0) as usize {
            continue;
        }
        let mut re = 0.0;
        let mut im = 0.0;
        let mut mean = 0.0;
        for value in &rhythm[start..end] {
            mean += f64::from(*value);
        }
        mean /= (end - start) as f64;
        let mut absolute_sum = 0.0;
        let angular_step = TAU / (rate * period);
        let step_re = angular_step.cos();
        let step_im = angular_step.sin();
        let mut angle_re = 1.0;
        let mut angle_im = 0.0;
        let length = end - start;
        for (offset, value) in rhythm[start..end].iter().enumerate() {
            let taper = if length == window {
                window_taper[offset]
            } else {
                0.5 - 0.5 * (TAU * offset as f64 / length.max(2) as f64).cos()
            };
            let value = (f64::from(*value) - mean) * taper;
            re += value * angle_re;
            im += value * angle_im;
            absolute_sum += value.abs();
            let next_re = angle_re * step_re - angle_im * step_im;
            angle_im = angle_re * step_im + angle_im * step_re;
            angle_re = next_re;
        }
        let start_time = start as f64 / rate;
        let end_time = end as f64 / rate;
        let first_event = events.partition_point(|event| event.time < start_time);
        let last_event = events.partition_point(|event| event.time < end_time);
        let event_count = last_event.saturating_sub(first_event);
        let periodicity = (2.0 * re.hypot(im) / absolute_sum.max(1.0e-12)).clamp(0.0, 1.0);
        let activity = (event_count as f64 / 3.0).clamp(0.0, 1.0);
        let window_weight = periodicity * activity;
        if window_weight < 0.015 {
            continue;
        }
        let phase = im.atan2(re);
        for event_index in first_event..last_event {
            let index = (events[event_index].time * rate).round() as usize;
            if index < start || index >= end {
                continue;
            }
            let offset = (index - start) as f64;
            let taper = if length == window {
                window_taper[offset as usize]
            } else {
                0.5 - 0.5 * (TAU * offset / length.max(2) as f64).cos()
            };
            let angle = TAU * offset / rate / period - phase;
            pulse[event_index] += window_weight * taper * angle.cos();
            norm[event_index] += window_weight * taper;
            reliability[event_index] = reliability[event_index].max(window_weight);
        }
    }
    let mut aligned = 0.0;
    let mut weight = 0.0;
    for (index, event) in events.iter().enumerate() {
        if norm[index] > 1.0e-6 {
            let event_weight = event.strength.sqrt() * reliability[index];
            aligned += event_weight * ((pulse[index] / norm[index] + 1.0) * 0.5).clamp(0.0, 1.0);
            weight += event_weight;
        }
    }
    if weight <= 0.0 {
        0.0
    } else {
        (aligned / weight).clamp(0.0, 1.0)
    }
}

fn section_support(bpm: f64, sections: &[Vec<f64>], min_bpm: f64, max_bpm: f64) -> f64 {
    if sections.is_empty() {
        return 0.0;
    }
    let mut scores = Vec::new();
    for section in sections {
        let mut best: f64 = 0.0;
        for related in [bpm, bpm * 0.5, bpm * 2.0, bpm * 2.0 / 3.0, bpm * 1.5] {
            if related < min_bpm / 2.0 || related > max_bpm * 2.0 {
                continue;
            }
            best = best.max(autocorrelation_curve_value(section, related));
        }
        scores.push(best);
    }
    trimmed_mean(&mut scores).unwrap_or(0.0).clamp(0.0, 1.0)
}

fn accent_support(bpm: f64, events: &[OnsetEvent]) -> f64 {
    let period = 60.0 / bpm;
    let mut phase_re = 0.0;
    let mut phase_im = 0.0;
    for event in events {
        let weight = event.strength.sqrt();
        let angle = TAU * event.time / period;
        phase_re += weight * angle.cos();
        phase_im += weight * angle.sin();
    }
    if phase_re.hypot(phase_im) <= 1.0e-12 {
        return 0.0;
    }
    let phase = phase_im.atan2(phase_re).rem_euclid(TAU) * period / TAU;
    let mut re = [0.0; 2];
    let mut im = [0.0; 2];
    let mut total = [0.0; 2];
    for event in events {
        let beat = ((event.time - phase) / period).round() as i64;
        let parity = beat.rem_euclid(2) as usize;
        let bass = event.bands[0] + event.bands[1] * 0.5;
        let weight = bass.max(0.0) * event.strength.sqrt();
        let angle = TAU * (event.time - phase) / period;
        re[parity] += weight * angle.cos();
        im[parity] += weight * angle.sin();
        total[parity] += weight;
    }
    let total_weight = total[0] + total[1];
    if total_weight <= 1.0e-9 {
        return 0.0;
    }
    let contrast = (total[0] - total[1]).abs() / total_weight;
    let alignment = (re[0].hypot(im[0]) + re[1].hypot(im[1])) / total_weight;
    (0.35 * contrast + 0.65 * alignment).clamp(0.0, 1.0)
}

fn event_quality(events: &[OnsetEvent], duration: f64) -> f64 {
    if events.len() < 4 {
        return 0.0;
    }
    let span = (events.last().unwrap().time - events[0].time).max(0.0);
    let coverage = (span / duration.max(1.0)).clamp(0.0, 1.0);
    let count = (events.len() as f64 / (duration * 0.5).max(1.0)).clamp(0.0, 1.0);
    let spacing: Vec<f64> = events
        .windows(2)
        .map(|pair| pair[1].time - pair[0].time)
        .collect();
    let median_gap = median_f64(&spacing).unwrap_or(1.0);
    (0.55 * coverage + 0.45 * count) * (1.0 - (median_gap / 1.5).clamp(0.0, 0.6))
}

fn refine_candidate(bpm: f64, features: &Features, config: &DetectBpmConfig) -> Option<GridFit> {
    let events = &features.events;
    if events.len() < 5 || features.duration < 8.0 {
        return None;
    }
    let span = events.last()?.time - events.first()?.time;
    if span < 6.0 {
        return None;
    }
    if !(config.min_bpm..=config.max_bpm).contains(&bpm) {
        return None;
    }
    let center = (bpm / 60.0).ln();
    let local_width = 0.035_f64;
    let low = (center - local_width).max((config.min_bpm / 60.0).ln());
    let high = (center + local_width).min((config.max_bpm / 60.0).ln());
    if high <= low {
        return None;
    }
    let steps = (((high - low) * bpm * span / 30.0).ceil() as usize).clamp(80, 2_048);
    let mut best = (bpm, f64::NEG_INFINITY);
    for index in 0..=steps {
        let log_bpm = low + (high - low) * index as f64 / steps as f64;
        let candidate = log_bpm.exp() * 60.0;
        let score = phase_objective(candidate, events);
        if score > best.1 {
            best = (candidate, score);
        }
    }
    let step = (high - low) / steps as f64;
    let mut low = ((best.0 / 60.0).ln() - step).max(low);
    let mut high = ((best.0 / 60.0).ln() + step).min(high);
    for _ in 0..28 {
        let x1 = low + (high - low) * 0.381_966_011_250_105_1;
        let x2 = low + (high - low) * 0.618_033_988_749_894_9;
        let f1 = phase_objective(x1.exp() * 60.0, events);
        let f2 = phase_objective(x2.exp() * 60.0, events);
        if f1 < f2 {
            low = x1;
        } else {
            high = x2;
        }
    }
    let refined_bpm = ((low + high) * 0.5).exp() * 60.0;
    if !(config.min_bpm..=config.max_bpm).contains(&refined_bpm)
        || (refined_bpm / bpm).ln().abs() > local_width
    {
        return None;
    }
    let fit = robust_grid_fit(refined_bpm, events, config)?;
    if fit.coverage < 0.12 || fit.support < 5 || fit.span < 6.0 || fit.residual_ms > 80.0 {
        return None;
    }
    let original_fit = robust_grid_fit(bpm, events, config)?;
    if (fit.residual_ms > original_fit.residual_ms * 1.15 && original_fit.residual_ms > 1.0)
        || fit.coverage + 0.05 < original_fit.coverage
        || grid_fit_quality(fit) + 0.08 < grid_fit_quality(original_fit)
    {
        return None;
    }
    Some(fit)
}

fn phase_objective(bpm: f64, events: &[OnsetEvent]) -> f64 {
    let frequency = bpm / 60.0;
    if !frequency.is_finite() || frequency <= 0.0 {
        return 0.0;
    }
    let total: f64 = events.iter().map(|event| event.strength.sqrt()).sum();
    if total <= 0.0 {
        return 0.0;
    }
    let (first_re, first_im) = events.iter().fold((0.0, 0.0), |(re, im), event| {
        let weight = event.strength.sqrt();
        let phase = TAU * event.time * frequency;
        (re + weight * phase.cos(), im + weight * phase.sin())
    });
    let first = first_re.hypot(first_im) / total;
    if first >= 0.35 {
        return first.clamp(0.0, 1.0);
    }
    let (second_re, second_im) = events.iter().fold((0.0, 0.0), |(re, im), event| {
        let weight = event.strength.sqrt();
        let phase = TAU * event.time * frequency * 2.0;
        (re + weight * phase.cos(), im + weight * phase.sin())
    });
    (0.72 * first + 0.28 * second_re.hypot(second_im) / total).clamp(0.0, 1.0)
}

fn robust_grid_fit(bpm: f64, events: &[OnsetEvent], config: &DetectBpmConfig) -> Option<GridFit> {
    if !bpm.is_finite() || !(config.min_bpm..=config.max_bpm).contains(&bpm) {
        return None;
    }
    let period = 60.0 / bpm;
    let phase_grid = 120usize;
    let mut phase_histogram = vec![0.0; phase_grid];
    for event in events {
        let fraction = (event.time / period).rem_euclid(1.0);
        let bin = (fraction * phase_grid as f64).floor() as usize % phase_grid;
        phase_histogram[bin] += event.strength.sqrt();
    }
    let phase_bin = phase_histogram
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map_or(0, |item| item.0);
    let best_phase = period * phase_bin as f64 / phase_grid as f64;
    let mut models = vec![
        (vec![0.0], false, false),
        (vec![0.0, 0.5], false, false),
        (vec![0.0, 1.0 / 3.0, 2.0 / 3.0], false, false),
    ];
    if has_swing_interval_evidence(events, period) {
        for index in 0..=10 {
            let ratio = 0.5 + index as f64 * 0.025;
            models.push((vec![0.0, ratio], true, true));
        }
    }
    let minimum_spacing = |positions: &[f64]| {
        let mut points = positions.to_vec();
        points.sort_by(f64::total_cmp);
        points
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .chain(std::iter::once(1.0 - points[points.len() - 1] + points[0]))
            .fold(1.0_f64, f64::min)
            * period
    };
    let mut best_fit: Option<(GridFit, f64)> = None;
    for (positions, swing_model, fitted_position) in models {
        let tolerance = grid_tolerance(period, minimum_spacing(&positions), config.fft_hop_ms);
        let mut fit_phase = best_phase;
        let mut fit_period = period;
        let mut assignments;
        for _ in 0..24 {
            assignments = grid_assignments(events, fit_phase, fit_period, &positions, tolerance);
            if assignments.len() < 5 {
                break;
            }
            let residuals: Vec<f64> = assignments
                .iter()
                .map(|(time, beat, _)| time - (fit_phase + fit_period * beat))
                .collect();
            let residual_center = median_f64(&residuals).unwrap_or(0.0);
            let deviations: Vec<f64> = residuals
                .iter()
                .map(|residual| (residual - residual_center).abs())
                .collect();
            let robust_scale = (median_f64(&deviations).unwrap_or(0.0) * 1.4826).max(0.002);
            let robust_weights: Vec<f64> = assignments
                .iter()
                .zip(&residuals)
                .map(|(item, residual)| {
                    let absolute = (residual - residual_center).abs();
                    let huber = if absolute <= 1.345 * robust_scale {
                        1.0
                    } else {
                        1.345 * robust_scale / absolute
                    };
                    item.2 * huber
                })
                .collect();
            let center_x = weighted_mean(
                assignments
                    .iter()
                    .zip(&robust_weights)
                    .map(|(item, weight)| (item.1, *weight)),
            )?;
            let center_y = weighted_mean(
                assignments
                    .iter()
                    .zip(&robust_weights)
                    .map(|(item, weight)| (item.0, *weight)),
            )?;
            let mut covariance = 0.0;
            let mut variance = 0.0;
            for (item, weight) in assignments.iter().zip(&robust_weights) {
                covariance += weight * (item.1 - center_x) * (item.0 - center_y);
                variance += weight * (item.1 - center_x).powi(2);
            }
            if variance <= 1.0e-12 || !variance.is_finite() {
                break;
            }
            let next_period = covariance / variance;
            let minimum_period = (period * 0.965).max(60.0 / config.max_bpm);
            let maximum_period = (period * 1.035).min(60.0 / config.min_bpm);
            if !next_period.is_finite()
                || next_period < minimum_period
                || next_period > maximum_period
            {
                break;
            }
            let next_phase = center_y - next_period * center_x;
            let converged = (next_period - fit_period).abs() <= 1.0e-11
                && (next_phase - fit_phase).abs() <= 1.0e-8;
            fit_period = next_period;
            fit_phase = next_phase;
            if converged {
                break;
            }
        }
        assignments = grid_assignments(events, fit_phase, fit_period, &positions, tolerance);
        if assignments.len() < 5 {
            continue;
        }
        let residuals: Vec<f64> = assignments
            .iter()
            .map(|item| (item.0 - (fit_phase + fit_period * item.1)).abs())
            .collect();
        let residual = median_f64(&residuals)? * 1_000.0;
        let mean_residual = residuals.iter().sum::<f64>() / residuals.len().max(1) as f64;
        let span = assignments
            .iter()
            .map(|item| item.0)
            .fold(f64::NEG_INFINITY, f64::max)
            - assignments
                .iter()
                .map(|item| item.0)
                .fold(f64::INFINITY, f64::min);
        let coverage = assignments.len() as f64 / events.len().max(1) as f64;
        let first_beat = assignments
            .iter()
            .map(|item| item.1.floor() as i64)
            .min()
            .unwrap_or(0);
        let last_beat = assignments
            .iter()
            .map(|item| item.1.floor() as i64)
            .max()
            .unwrap_or(first_beat);
        let beat_count = (last_beat - first_beat + 1).max(1) as usize;
        let occupied_beats = assignments
            .iter()
            .map(|item| item.1.floor() as i64)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let beat_occupancy = occupied_beats as f64 / beat_count as f64;
        let subdivision_occupancy = (assignments.len() as f64
            / (beat_count * positions.len()).max(1) as f64)
            .clamp(0.0, 1.0);
        let timing_score = (1.0 - mean_residual / tolerance.max(1.0e-9)).clamp(0.0, 1.0);
        let fit = GridFit {
            bpm: 60.0 / fit_period,
            phase_seconds: fit_phase.rem_euclid(fit_period),
            residual_ms: residual,
            coverage,
            support: assignments.len(),
            span: span.max(0.0),
            beat_occupancy,
            subdivision_occupancy,
            timing_score,
            subdivision_count: positions.len(),
            swing_model,
            swing_ratio: if swing_model {
                Some(positions[1])
            } else {
                None
            },
        };
        if !(config.min_bpm..=config.max_bpm).contains(&fit.bpm) {
            continue;
        }
        let chance = (2.0 * tolerance / minimum_spacing(&positions)).clamp(0.0, 0.95);
        let corrected_coverage = ((coverage - chance) / (1.0 - chance)).clamp(0.0, 1.0);
        let effective_count = assignments.len().max(2) as f64;
        let added_parameters =
            positions.len().saturating_sub(1) as f64 + if fitted_position { 1.0 } else { 0.0 };
        let complexity_penalty = 0.5 * effective_count.ln() * added_parameters / effective_count;
        let objective = 0.55 * corrected_coverage + 0.25 * beat_occupancy + 0.20 * timing_score
            - complexity_penalty;
        if best_fit.is_none_or(|(_, best_objective)| objective > best_objective) {
            best_fit = Some((fit, objective));
        }
    }
    best_fit.map(|(fit, _)| fit)
}

fn grid_tolerance(period: f64, spacing: f64, hop_ms: f64) -> f64 {
    (0.025 + 2.0 * hop_ms / 1_000.0)
        .min(spacing * 0.18)
        .min(period * 0.18)
}

fn grid_fit_quality(fit: GridFit) -> f64 {
    (0.40 * fit.coverage
        + 0.25 * fit.beat_occupancy
        + 0.15 * fit.subdivision_occupancy
        + 0.20 * fit.timing_score)
        .clamp(0.0, 1.0)
}

fn grid_assignments(
    events: &[OnsetEvent],
    phase: f64,
    period: f64,
    positions: &[f64],
    tolerance: f64,
) -> Vec<(f64, f64, f64)> {
    let mut assignments = Vec::with_capacity(events.len());
    let mut previous_slot = None;
    let mut previous_residual = f64::INFINITY;
    for event in events {
        if let Some((grid_index, residual)) =
            nearest_grid_position(event.time, phase, period, positions)
        {
            if residual <= tolerance {
                let slot = (grid_index * positions.len() as f64).round() as i64;
                let weight = event.strength.sqrt();
                if previous_slot == Some(slot) {
                    if residual < previous_residual {
                        if let Some(last) = assignments.last_mut() {
                            *last = (event.time, grid_index, weight);
                        }
                        previous_residual = residual;
                    }
                } else {
                    assignments.push((event.time, grid_index, weight));
                    previous_slot = Some(slot);
                    previous_residual = residual;
                }
            }
        }
    }
    assignments
}

fn has_swing_interval_evidence(events: &[OnsetEvent], period: f64) -> bool {
    let mut pairs = 0usize;
    let mut swing_pairs = 0usize;
    for triple in events.windows(3) {
        let first = triple[1].time - triple[0].time;
        let second = triple[2].time - triple[1].time;
        let span = first + second;
        if (span / period - 1.0).abs() <= 0.12 {
            pairs += 1;
            let ratio = first / span;
            if (0.52..=0.75).contains(&ratio) {
                swing_pairs += 1;
            }
        }
    }
    swing_pairs >= 4 && swing_pairs as f64 / pairs.max(1) as f64 >= 0.12
}

fn nearest_grid_position(
    time: f64,
    phase: f64,
    period: f64,
    positions: &[f64],
) -> Option<(f64, f64)> {
    if !time.is_finite() || !phase.is_finite() || !period.is_finite() || period <= 0.0 {
        return None;
    }
    let approximate = ((time - phase) / period).floor() as i64;
    let mut best = None;
    for beat in approximate.saturating_sub(1)..=approximate.saturating_add(1) {
        for position in positions {
            let grid_index = beat as f64 + *position;
            let residual = time - (phase + period * grid_index);
            if best.is_none_or(|(_, distance): (f64, f64)| residual.abs() < distance) {
                best = Some((grid_index, residual.abs()));
            }
        }
    }
    best
}

fn local_tempos(features: &Features, config: &DetectBpmConfig, global_bpm: f64) -> Vec<LocalTempo> {
    let rhythm = downsample(&features.combined, features.rate, RHYTHM_RATE);
    if rhythm.len() < 500 {
        return Vec::new();
    }
    let window_seconds = if features.duration >= 48.0 {
        24.0
    } else if features.duration >= 24.0 {
        12.0
    } else {
        6.0
    };
    let hop_seconds = if window_seconds >= 24.0 {
        6.0
    } else if window_seconds >= 12.0 {
        3.0
    } else {
        1.0
    };
    let window = (window_seconds * RHYTHM_RATE) as usize;
    let hop = (hop_seconds * RHYTHM_RATE) as usize;
    local_tempo_windows(
        &rhythm,
        &features.events,
        window,
        hop,
        features.duration,
        config,
        global_bpm,
    )
}

fn local_tempo_windows(
    rhythm: &[f32],
    events: &[OnsetEvent],
    window: usize,
    hop: usize,
    duration: f64,
    config: &DetectBpmConfig,
    global_bpm: f64,
) -> Vec<LocalTempo> {
    let mut output = Vec::new();
    let mut starts: Vec<usize> = if rhythm.len() <= window {
        vec![0]
    } else {
        (0..=rhythm.len() - window).step_by(hop.max(1)).collect()
    };
    if let Some(last_start) = rhythm.len().checked_sub(window) {
        if starts.last().copied() != Some(last_start) {
            starts.push(last_start);
        }
    }
    let mut autocorrelation_planner = RealFftPlanner::<f32>::new();
    let mut fourier_planner = RealFftPlanner::<f32>::new();
    for start in starts {
        let end = (start + window).min(rhythm.len());
        let values = &rhythm[start..end];
        if values.len() < 200 {
            continue;
        }
        let window_start = start as f64 / RHYTHM_RATE;
        let window_end = end as f64 / RHYTHM_RATE;
        let first_event = events.partition_point(|event| event.time < window_start);
        let last_event = events.partition_point(|event| event.time < window_end);
        if last_event.saturating_sub(first_event) < 3 {
            continue;
        }
        let correlation = normalized_autocorrelation(values, &mut autocorrelation_planner);
        let mut hypotheses =
            autocorrelation_peaks(&correlation, config.min_bpm, config.max_bpm, 12);
        if hypotheses.is_empty() {
            continue;
        }
        let spectrum = fourier_curve(values, RHYTHM_RATE, &mut fourier_planner);
        for (bpm, strength) in fourier_peaks(&spectrum, config.min_bpm, config.max_bpm, 8) {
            hypotheses.push((bpm, strength * 0.75));
        }
        let local_events = &events[first_event..last_event];
        let mut scored_hypotheses: Vec<(f64, f64)> = Vec::new();
        for (bpm, strength) in hypotheses {
            if !bpm.is_finite()
                || !(config.min_bpm..=config.max_bpm).contains(&bpm)
                || scored_hypotheses
                    .iter()
                    .any(|(candidate, _)| (bpm / candidate).ln().abs() < 0.002)
            {
                continue;
            }
            let correlation_score = autocorrelation_curve_value(&correlation, bpm);
            let phase_score = phase_objective(bpm, local_events);
            let source_score = (strength / 1.75).clamp(0.0, 1.0);
            let score = (0.38 * correlation_score + 0.52 * phase_score + 0.10 * source_score)
                .clamp(0.0, 1.0);
            scored_hypotheses.push((bpm, score));
        }
        scored_hypotheses.sort_by(|left, right| right.1.total_cmp(&left.1));
        scored_hypotheses.truncate(12);
        let refinements: Vec<(f64, f64)> = scored_hypotheses
            .iter()
            .take(4)
            .filter_map(|(candidate, score)| {
                robust_grid_fit(*candidate, local_events, config)
                    .filter(|fit| fit.support >= 5 && fit.span >= 4.0 && fit.residual_ms <= 80.0)
                    .map(|fit| {
                        (
                            fit.bpm,
                            (0.55 * score + 0.45 * grid_fit_quality(fit)).clamp(0.0, 1.0),
                        )
                    })
            })
            .collect();
        for refined in refinements {
            if !scored_hypotheses
                .iter()
                .any(|(candidate, _)| (refined.0 / candidate).ln().abs() < 0.002)
            {
                scored_hypotheses.push(refined);
            }
        }
        scored_hypotheses.sort_by(|left, right| right.1.total_cmp(&left.1));
        scored_hypotheses.truncate(12);
        let Some((bpm, strength)) = scored_hypotheses.first().copied() else {
            continue;
        };
        if strength < 0.06 {
            continue;
        }
        let local_fit = if config.refine_tempo {
            robust_grid_fit(bpm, local_events, config).filter(|fit| {
                fit.support >= 5
                    && fit.span >= 4.0
                    && fit.coverage >= 0.12
                    && fit.residual_ms <= 80.0
            })
        } else {
            None
        };
        let raw_bpm = local_fit.map_or(bpm, |fit| fit.bpm);
        let fit_quality = local_fit.map_or(0.65, |fit| {
            fit.coverage.sqrt() * (-fit.residual_ms / 80.0).exp()
        });
        output.push(LocalTempo {
            start: window_start,
            end: window_end.min(duration),
            support_start: events[first_event].time,
            support_end: (events[last_event - 1].time + 60.0 / raw_bpm)
                .min(window_end)
                .min(duration),
            bpm: raw_bpm,
            raw_bpm,
            confidence: (strength * (0.65 + 0.35 * fit_quality)).clamp(0.0, 1.0),
            autocorrelation: correlation,
            hypotheses: scored_hypotheses,
        });
    }
    viterbi_local_track(output, events, config, global_bpm)
}

fn viterbi_local_track(
    windows: Vec<LocalTempo>,
    events: &[OnsetEvent],
    config: &DetectBpmConfig,
    global_bpm: f64,
) -> Vec<LocalTempo> {
    if windows.len() < 2 {
        return windows;
    }
    let mut states: Vec<Vec<(f64, f64)>> = Vec::with_capacity(windows.len());
    for window in &windows {
        let first_event = events.partition_point(|event| event.time < window.start);
        let last_event = events.partition_point(|event| event.time < window.end);
        let section_events = &events[first_event..last_event];
        let mut candidates = window.hypotheses.clone();
        candidates.push((global_bpm, 0.0));
        for reference in [window.bpm, global_bpm] {
            for factor in [0.5, 2.0, 2.0 / 3.0, 1.5, 1.0 / 3.0, 3.0] {
                let related = reference * factor;
                if (config.min_bpm..=config.max_bpm).contains(&related) {
                    candidates.push((related, 0.0));
                }
            }
        }
        for (tempo, score) in &mut candidates {
            if *tempo > 0.0 && *score == 0.0 {
                let correlation = autocorrelation_curve_value(&window.autocorrelation, *tempo);
                let phase = phase_objective(*tempo, section_events);
                *score = 0.40 * correlation + 0.60 * phase;
            }
        }
        candidates.push((0.0, 0.03));
        candidates.sort_by(|left, right| right.1.total_cmp(&left.1));
        let mut distinct = Vec::with_capacity(16);
        for candidate in candidates {
            if candidate.0 > 0.0
                && distinct
                    .iter()
                    .any(|(tempo, _): &(f64, f64)| (candidate.0 / *tempo).ln().abs() < 0.002)
            {
                continue;
            }
            distinct.push(candidate);
            if distinct.len() >= 16 {
                break;
            }
        }
        if distinct.iter().all(|(tempo, _)| *tempo > 0.0) {
            distinct.push((0.0, 0.03));
        }
        let candidates = distinct;
        states.push(candidates);
    }
    let mut costs: Vec<Vec<f64>> = states
        .iter()
        .map(|frame| vec![f64::NEG_INFINITY; frame.len()])
        .collect();
    let mut back: Vec<Vec<usize>> = states.iter().map(|frame| vec![0; frame.len()]).collect();
    for state in 0..states[0].len() {
        costs[0][state] = states[0][state].1;
    }
    for frame in 1..states.len() {
        let elapsed = (windows[frame].start - windows[frame - 1].start).max(0.1);
        let evidence = windows[frame]
            .confidence
            .min(windows[frame - 1].confidence)
            .clamp(0.0, 1.0);
        let transition_weight = (0.10 + 0.35 * (1.0 - evidence)) * (6.0 / elapsed).sqrt();
        for current in 0..states[frame].len() {
            let tempo = states[frame][current].0;
            for previous in 0..states[frame - 1].len() {
                let previous_tempo = states[frame - 1][previous].0;
                let transition = if tempo <= 0.0 || previous_tempo <= 0.0 {
                    if tempo <= 0.0 && previous_tempo <= 0.0 {
                        0.0
                    } else {
                        0.08 + 0.20 * evidence
                    }
                } else {
                    let relative_change = (tempo / previous_tempo).log2().abs();
                    let metrical_change = [0.5, 2.0, 2.0 / 3.0, 1.5]
                        .iter()
                        .any(|factor| ((tempo / previous_tempo) / factor).ln().abs() < 0.025);
                    relative_change * transition_weight + if metrical_change { 0.08 } else { 0.0 }
                };
                let score = costs[frame - 1][previous] + states[frame][current].1 - transition;
                if score > costs[frame][current] {
                    costs[frame][current] = score;
                    back[frame][current] = previous;
                }
            }
        }
    }
    let last = costs.last().unwrap();
    let mut state = last
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .map_or(0, |item| item.0);
    let mut path = vec![0usize; states.len()];
    for frame in (0..states.len()).rev() {
        path[frame] = state;
        if frame > 0 {
            state = back[frame][state];
        }
    }
    windows
        .into_iter()
        .enumerate()
        .filter_map(|(frame, mut window)| {
            let (tempo, score) = states[frame][path[frame]];
            if tempo <= 0.0 {
                return None;
            }
            let first_event = events.partition_point(|event| event.time < window.start);
            let last_event = events.partition_point(|event| event.time < window.end);
            let section_events = &events[first_event..last_event];
            let refined = if config.refine_tempo {
                robust_grid_fit(tempo, section_events, config).filter(|fit| {
                    fit.support >= 5
                        && fit.span >= 4.0
                        && fit.coverage >= 0.12
                        && fit.residual_ms <= 80.0
                })
            } else {
                None
            };
            let tempo = refined.map_or(tempo, |fit| fit.bpm);
            window.bpm = tempo;
            window.raw_bpm = tempo;
            window.confidence = refined
                .map_or(score, |fit| score * (0.65 + 0.35 * grid_fit_quality(fit)))
                .clamp(0.0, 1.0);
            Some(window)
        })
        .collect()
}

fn estimate_stability(
    local: &[LocalTempo],
    events: &[OnsetEvent],
    bpm: f64,
    fit: Option<GridFit>,
    duration: f64,
) -> f64 {
    if local.len() < 2 {
        return 0.25;
    }
    let mut independent = Vec::new();
    let mut next_time = f64::NEG_INFINITY;
    for item in local {
        let center = (item.start + item.end) * 0.5;
        if center >= next_time {
            independent.push(item);
            next_time = item.end;
        }
    }
    let weighted: Vec<(f64, f64)> = independent
        .iter()
        .map(|item| {
            (
                (aligned_metrical_tempo(item.raw_bpm, bpm) / bpm).ln().abs(),
                item.confidence.max(0.05),
            )
        })
        .collect();
    let dispersion = weighted_mean(weighted.iter().copied()).unwrap_or(0.1);
    let agreement = (-dispersion / 0.012).exp();
    let split = independent.len() / 2;
    let first_tempo = weighted_mean(independent[..split.max(1)].iter().map(|item| {
        (
            aligned_metrical_tempo(item.raw_bpm, bpm),
            item.confidence.max(0.05),
        )
    }))
    .unwrap_or(bpm);
    let last_tempo = weighted_mean(independent[split.max(1)..].iter().map(|item| {
        (
            aligned_metrical_tempo(item.raw_bpm, bpm),
            item.confidence.max(0.05),
        )
    }))
    .unwrap_or(first_tempo);
    let timing_threshold = fit
        .map(|item| (item.residual_ms / 1_000.0 / duration.max(1.0) * 2.0).max(0.002))
        .unwrap_or(0.003);
    let sustained_change = (last_tempo / first_tempo).ln().abs();
    let trend = (-(sustained_change / timing_threshold)).exp();
    let residual = fit.map_or(0.35, |item| {
        (-item.residual_ms / 35.0).exp() * item.coverage.sqrt()
    });
    let mut intervals: Vec<(f64, f64)> = independent
        .iter()
        .flat_map(|item| event_support_regions(events, item.start, item.end, item.raw_bpm))
        .collect();
    intervals.sort_by(|left, right| left.0.total_cmp(&right.0));
    let mut covered = 0.0;
    let mut covered_end = 0.0;
    for (start, end) in intervals {
        let start = start.max(covered_end);
        if end > start {
            covered += end - start;
            covered_end = end;
        }
    }
    let coverage = (covered / duration.max(1.0)).clamp(0.0, 1.0);
    (0.42 * agreement + 0.22 * trend + 0.24 * residual + 0.12 * coverage).clamp(0.0, 1.0)
}

fn local_tempo_drift(local: &[LocalTempo], reference_bpm: f64) -> f64 {
    let mut independent = Vec::new();
    let mut next_time = f64::NEG_INFINITY;
    for item in local {
        let center = (item.start + item.end) * 0.5;
        if center >= next_time {
            independent.push(item);
            next_time = item.end;
        }
    }
    if independent.len() < 4 {
        return 0.0;
    }
    let split = independent.len() / 2;
    let average = |items: &[&LocalTempo]| {
        weighted_mean(items.iter().map(|item| {
            (
                aligned_metrical_tempo(item.raw_bpm, reference_bpm),
                item.confidence.max(0.05),
            )
        }))
    };
    let first = average(&independent[..split]).unwrap_or(reference_bpm);
    let last = average(&independent[split..]).unwrap_or(first);
    (last / first).ln().abs()
}

fn tempo_segment_drift(segments: &[TempoSegment], reference_bpm: f64) -> f64 {
    let tempos: Vec<f64> = segments
        .iter()
        .map(|segment| aligned_metrical_tempo(segment.bpm, reference_bpm))
        .collect();
    if tempos.len() < 2 {
        return 0.0;
    }
    let minimum = tempos.iter().copied().fold(f64::INFINITY, f64::min);
    let maximum = tempos.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if minimum > 0.0 && maximum.is_finite() {
        (maximum / minimum).ln().abs()
    } else {
        0.0
    }
}

fn aligned_metrical_tempo(local_bpm: f64, reference_bpm: f64) -> f64 {
    let best = FAMILY_FACTORS
        .iter()
        .map(|factor| local_bpm / factor)
        .filter(|tempo| tempo.is_finite() && *tempo > 0.0)
        .min_by(|left, right| {
            (left / reference_bpm)
                .ln()
                .abs()
                .total_cmp(&(right / reference_bpm).ln().abs())
        })
        .unwrap_or(local_bpm);
    if (best / reference_bpm).ln().abs() <= 0.025 {
        best
    } else {
        local_bpm
    }
}

fn make_segments(
    local: &[LocalTempo],
    events: &[OnsetEvent],
    sample_rate: u32,
    input_len: usize,
) -> Vec<TempoSegment> {
    let supported: Vec<&LocalTempo> = local
        .iter()
        .filter(|item| {
            item.confidence >= 0.06
                && item.bpm.is_finite()
                && item.bpm > 0.0
                && item.support_end > item.support_start
        })
        .collect();
    if supported.is_empty() {
        return Vec::new();
    }
    let mut segments: Vec<TempoSegment> = Vec::new();
    for (index, item) in supported.iter().enumerate() {
        let center = (item.start + item.end) * 0.5;
        let lower_bound = if index > 0 && supported[index - 1].end > item.start {
            let previous_center = (supported[index - 1].start + supported[index - 1].end) * 0.5;
            (previous_center + center) * 0.5
        } else {
            item.start
        };
        let upper_bound = if index + 1 < supported.len() && supported[index + 1].start < item.end {
            let next_center = (supported[index + 1].start + supported[index + 1].end) * 0.5;
            (center + next_center) * 0.5
        } else {
            item.end
        };
        let bpm = item.bpm;
        for (region_start, region_end) in event_support_regions(events, item.start, item.end, bpm) {
            let start = region_start.max(lower_bound);
            let end = region_end.min(upper_bound);
            let start_sample = (start * f64::from(sample_rate))
                .round()
                .clamp(0.0, input_len as f64) as u64;
            let end_sample = (end * f64::from(sample_rate))
                .round()
                .clamp(0.0, input_len as f64) as u64;
            if end_sample > start_sample {
                let span_ratio = ((end - start) / (item.end - item.start).max(1.0))
                    .sqrt()
                    .clamp(0.0, 1.0);
                let candidate = TempoSegment {
                    start_sample,
                    end_sample,
                    bpm,
                    confidence: finite_unit(item.confidence * span_ratio),
                };
                if let Some(last) = segments.last_mut() {
                    let allowed_gap = (0.5 * 60.0 / bpm * f64::from(sample_rate)).round() as u64;
                    if (bpm / last.bpm).ln().abs() < 0.002
                        && candidate.start_sample <= last.end_sample.saturating_add(allowed_gap)
                    {
                        let old_length = last.end_sample.saturating_sub(last.start_sample) as f64;
                        let new_length =
                            candidate.end_sample.saturating_sub(candidate.start_sample) as f64;
                        last.bpm = (last.bpm * old_length + bpm * new_length)
                            / (old_length + new_length).max(1.0);
                        last.end_sample = candidate.end_sample.max(last.end_sample);
                        last.confidence =
                            finite_unit((last.confidence + candidate.confidence) * 0.5);
                    } else {
                        segments.push(candidate);
                    }
                } else {
                    segments.push(candidate);
                }
            }
        }
    }
    segments
}

fn event_support_regions(events: &[OnsetEvent], start: f64, end: f64, bpm: f64) -> Vec<(f64, f64)> {
    if !bpm.is_finite() || bpm <= 0.0 || end <= start {
        return Vec::new();
    }
    let first = events.partition_point(|event| event.time < start);
    let last = events.partition_point(|event| event.time < end);
    let selected = &events[first..last];
    let gap_limit = (3.0 * 60.0 / bpm).max(1.5);
    let mut regions = Vec::new();
    let mut group_start = 0usize;
    while group_start < selected.len() {
        let mut group_end = group_start + 1;
        while group_end < selected.len()
            && selected[group_end].time - selected[group_end - 1].time <= gap_limit
        {
            group_end += 1;
        }
        if group_end - group_start >= 3 {
            regions.push((
                selected[group_start].time,
                (selected[group_end - 1].time + 60.0 / bpm).min(end),
            ));
        }
        group_start = group_end;
    }
    regions
}

fn make_public_candidates(
    scored: &[(f64, ScoreParts, Option<GridFit>)],
    selected: f64,
    limit: usize,
) -> Vec<TempoCandidate> {
    let maximum = scored.first().map_or(1.0, |item| item.1.total.max(1.0e-12));
    let mut entries: Vec<TempoCandidate> = scored
        .iter()
        .map(|item| TempoCandidate {
            bpm: item.0,
            score: finite_unit(item.1.total / maximum),
        })
        .collect();
    entries.sort_by(|left, right| right.score.total_cmp(&left.score));
    if let Some(position) = entries
        .iter()
        .position(|item| (item.bpm / selected).ln().abs() < 1.0e-7)
    {
        entries.swap(0, position);
    }
    entries.truncate(limit);
    entries
}

fn merge_scored(scored: &mut Vec<(f64, ScoreParts, Option<GridFit>)>) {
    scored.sort_by(|left, right| left.0.total_cmp(&right.0));
    let mut merged: Vec<(f64, ScoreParts, Option<GridFit>)> = Vec::new();
    for item in scored.drain(..) {
        if let Some(last) = merged.last_mut() {
            if (item.0 / last.0).ln().abs() < 0.003 {
                if item.1.total > last.1.total {
                    *last = item;
                }
                continue;
            }
        }
        merged.push(item);
    }
    *scored = merged;
}

fn neighboring_intervals(events: &[OnsetEvent]) -> Vec<EventInterval> {
    let mut result = Vec::new();
    for first in 0..events.len() {
        for second in first + 1..events.len().min(first + 9) {
            let interval = events[second].time - events[first].time;
            if interval > 4.0 {
                break;
            }
            if interval >= 0.12 {
                result.push(EventInterval {
                    interval,
                    weight: (events[first].strength * events[second].strength).sqrt(),
                });
            }
        }
    }
    result
}

fn downsample(values: &[f32], source_rate: f64, target_rate: f64) -> Vec<f32> {
    if values.is_empty() || source_rate <= 0.0 || target_rate <= 0.0 {
        return values.to_vec();
    }
    if (source_rate - target_rate).abs() <= 1.0e-9 {
        return values.to_vec();
    }
    let stride = source_rate / target_rate;
    let output_len = (values.len() as f64 / stride).ceil() as usize;
    let mut output = Vec::with_capacity(output_len);
    if stride > 1.0 {
        for index in 0..output_len {
            let start = index as f64 * stride;
            let end = ((index + 1) as f64 * stride).min(values.len() as f64);
            let first = start.floor() as usize;
            let last = end.ceil().min(values.len() as f64) as usize;
            let mut sum = 0.0_f64;
            let mut weight = 0.0_f64;
            for (source, value) in values.iter().enumerate().take(last).skip(first) {
                let overlap = (end.min((source + 1) as f64) - start.max(source as f64)).max(0.0);
                sum += f64::from(*value) * overlap;
                weight += overlap;
            }
            output.push((sum / weight.max(1.0e-12)) as f32);
        }
    } else {
        for index in 0..output_len {
            let position = (index as f64 * stride).min((values.len() - 1) as f64);
            let lower = position.floor() as usize;
            let fraction = position - lower as f64;
            let upper = (lower + 1).min(values.len() - 1);
            output.push(
                (f64::from(values[lower]) * (1.0 - fraction) + f64::from(values[upper]) * fraction)
                    as f32,
            );
        }
    }
    output
}

fn is_related_tempo(first: f64, second: f64) -> bool {
    FAMILY_FACTORS
        .iter()
        .any(|factor| ((first / second) / factor).ln().abs() < 0.025)
}

fn weighted_mean(values: impl Iterator<Item = (f64, f64)>) -> Option<f64> {
    let mut sum = 0.0;
    let mut weight = 0.0;
    for (value, current_weight) in values {
        sum += value * current_weight;
        weight += current_weight;
    }
    (weight > 0.0).then_some(sum / weight)
}

fn trimmed_mean(values: &mut Vec<f64>) -> Option<f64> {
    values.retain(|value| value.is_finite());
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let trim = values.len() / 8;
    let selected = &values[trim..values.len().saturating_sub(trim).max(trim + 1)];
    Some(selected.iter().sum::<f64>() / selected.len() as f64)
}

fn median_f64(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(sorted[sorted.len() / 2])
}

fn percentile_f32(values: &[f32], quantile: f64) -> f32 {
    let mut sorted: Vec<f32> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    quantile_f32(&mut sorted, quantile).unwrap_or(0.0)
}

fn quantile_f32(values: &mut [f32], quantile: f64) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let index = ((values.len() - 1) as f64 * quantile.clamp(0.0, 1.0)).round() as usize;
    values.select_nth_unstable_by(index, f32::total_cmp);
    Some(values[index])
}

fn finite_unit(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clicks(bpm: f64, duration: f64, sample_rate: u32, offset: f64, gain: f32) -> Vec<f32> {
        let length = (duration * f64::from(sample_rate)) as usize;
        let mut audio = vec![0.0_f32; length];
        let period = 60.0 / bpm;
        let mut beat = 0usize;
        let mut time = offset;
        while time < duration {
            let start = (time * f64::from(sample_rate)) as usize;
            for index in 0..(sample_rate as usize / 50).min(length.saturating_sub(start)) {
                let envelope = (-(index as f64) / (sample_rate as f64 * 0.004)).exp();
                let frequency = if beat.rem_euclid(4) == 0 {
                    1_400.0
                } else {
                    850.0
                };
                audio[start + index] += (gain as f64
                    * envelope
                    * (TAU * frequency * index as f64 / f64::from(sample_rate)).sin())
                    as f32;
            }
            time += period;
            beat += 1;
        }
        audio
    }

    fn stream_features(samples: &[f32], sample_rate: u32, chunk_sizes: &[usize]) -> Features {
        let mut analyzer =
            BpmStreamAnalyzer::new(sample_rate, &DetectBpmConfig::default()).unwrap();
        let mut offset = 0usize;
        let mut chunk_index = 0usize;
        while offset < samples.len() {
            if chunk_index.is_multiple_of(2) {
                analyzer.process_chunk(&[]).unwrap();
            }
            let chunk_size = chunk_sizes[chunk_index % chunk_sizes.len()].max(1);
            let end = offset.saturating_add(chunk_size).min(samples.len());
            analyzer.process_chunk(&samples[offset..end]).unwrap();
            offset = end;
            chunk_index += 1;
        }
        analyzer.finish_features().unwrap().0
    }

    fn assert_features_equal(left: &Features, right: &Features) {
        assert_eq!(left.rate, right.rate);
        assert_eq!(left.rhythm_envelopes, right.rhythm_envelopes);
        assert_eq!(left.combined, right.combined);
        assert_eq!(left.rhythm, right.rhythm);
        assert_eq!(left.autocorrelations, right.autocorrelations);
        assert_eq!(left.local_autocorrelations, right.local_autocorrelations);
        assert_eq!(left.events.len(), right.events.len());
        for (left, right) in left.events.iter().zip(&right.events) {
            assert_eq!(left.time, right.time);
            assert_eq!(left.strength, right.strength);
            assert_eq!(left.bands, right.bands);
        }
        assert_eq!(left.intervals.len(), right.intervals.len());
        for (left, right) in left.intervals.iter().zip(&right.intervals) {
            assert_eq!(left.interval, right.interval);
            assert_eq!(left.weight, right.weight);
        }
        assert_eq!(left.event_quality, right.event_quality);
        assert_eq!(left.duration, right.duration);
        assert_eq!(left.fourier.len(), right.fourier.len());
        for (left, right) in left.fourier.iter().zip(&right.fourier) {
            assert_eq!(left.bins, right.bins);
            assert_eq!(left.size, right.size);
            assert_eq!(left.rate, right.rate);
            assert_eq!(left.energy_norm, right.energy_norm);
        }
    }

    fn assert_results_equal(left: &DetectBpmResult, right: &DetectBpmResult) {
        assert_eq!(left.bpm, right.bpm);
        assert_eq!(left.confidence, right.confidence);
        assert_eq!(left.metrical_confidence, right.metrical_confidence);
        assert_eq!(left.tempo_stability, right.tempo_stability);
        assert_eq!(left.is_constant_tempo, right.is_constant_tempo);
        assert_eq!(left.tempo_behavior, right.tempo_behavior);
        assert_eq!(left.beat_grid, right.beat_grid);
        assert_eq!(left.bpm_uncertainty, right.bpm_uncertainty);
        assert_eq!(left.grid_residual_ms, right.grid_residual_ms);
        assert_eq!(left.candidates.len(), right.candidates.len());
        for (left, right) in left.candidates.iter().zip(&right.candidates) {
            assert_eq!(left.bpm, right.bpm);
            assert_eq!(left.score, right.score);
        }
        assert_eq!(left.tempo_segments.len(), right.tempo_segments.len());
        for (left, right) in left.tempo_segments.iter().zip(&right.tempo_segments) {
            assert_eq!(left.start_sample, right.start_sample);
            assert_eq!(left.end_sample, right.end_sample);
            assert_eq!(left.bpm, right.bpm);
            assert_eq!(left.confidence, right.confidence);
        }
    }

    fn changing_clicks(
        first_bpm: f64,
        second_bpm: f64,
        change_time: f64,
        duration: f64,
        sample_rate: u32,
    ) -> Vec<f32> {
        let length = (duration * f64::from(sample_rate)) as usize;
        let mut audio = vec![0.0_f32; length];
        let mut time = 0.173;
        let mut beat = 0usize;
        while time < duration {
            let bpm = if time < change_time {
                first_bpm
            } else {
                second_bpm
            };
            let start = (time * f64::from(sample_rate)) as usize;
            for index in 0..(sample_rate as usize / 50).min(length.saturating_sub(start)) {
                let envelope = (-(index as f64) / (sample_rate as f64 * 0.004)).exp();
                let frequency = if beat % 4 == 0 { 1_400.0 } else { 850.0 };
                audio[start + index] += (0.6
                    * envelope
                    * (TAU * frequency * index as f64 / f64::from(sample_rate)).sin())
                    as f32;
            }
            time += 60.0 / bpm;
            beat += 1;
        }
        audio
    }

    #[test]
    fn refines_fractional_click_tempo() {
        let sample_rate = 24_000;
        let audio = clicks(119.987, 90.0, sample_rate, 0.173, 0.7);
        let result = detect_bpm(&audio, sample_rate, &DetectBpmConfig::default()).unwrap();
        assert!((result.bpm - 119.987).abs() < 0.005, "{}", result.bpm);
        assert!(result.bpm_uncertainty.is_some_and(f64::is_finite));
        assert!(result.beat_grid.is_some_and(|grid| {
            grid.bpm.is_finite()
                && grid.phase_samples >= 0.0
                && grid.phase_samples < grid.period_samples
                && grid.period_samples.is_finite()
                && (grid.bpm - 119.987).abs() < 0.005
                && ((grid.phase_samples / f64::from(sample_rate) - 0.173
                    + grid.period_samples / f64::from(sample_rate) / 2.0)
                    .rem_euclid(grid.period_samples / f64::from(sample_rate))
                    - grid.period_samples / f64::from(sample_rate) / 2.0)
                    .abs()
                    < 0.02
        }));
        assert_eq!(result.tempo_behavior, TempoBehavior::Constant);
        assert!(result.confidence > 0.5);
        assert!(result.confidence.is_finite() && (0.0..=1.0).contains(&result.confidence));
        assert!(
            result.tempo_stability.is_finite() && (0.0..=1.0).contains(&result.tempo_stability)
        );
        assert_eq!(
            result.candidates.first().map(|candidate| candidate.bpm),
            Some(result.bpm)
        );
        assert!(result
            .candidates
            .windows(2)
            .all(|pair| pair[0].score >= pair[1].score));
        assert!(result
            .candidates
            .iter()
            .all(|candidate| (30.0..=300.0).contains(&candidate.bpm)));
    }

    #[test]
    fn tolerates_gain_and_sample_rate_change() {
        let sample_rate = 44_100;
        let audio = clicks(72.35, 75.0, sample_rate, 0.31, 0.0001);
        let result = detect_bpm(&audio, sample_rate, &DetectBpmConfig::default()).unwrap();
        assert!(
            (result.bpm - 72.35).abs() < 0.005,
            "{} {:?}",
            result.bpm,
            result.candidates
        );
    }

    #[test]
    fn streaming_feature_frontend_is_exactly_chunk_invariant() {
        let sample_rate = 22_050;
        let audio = clicks(113.375, 4.5, sample_rate, 0.173, 0.0001);
        let baseline = stream_features(&audio, sample_rate, &[audio.len()]);
        for chunk_size in [1, 7, 64, 127, 256, 511, 512, 1_024, 4_096, 16_384, 65_536] {
            let actual = stream_features(&audio, sample_rate, &[chunk_size]);
            assert_features_equal(&baseline, &actual);
        }
        let irregular = stream_features(
            &audio,
            sample_rate,
            &[3, 0, 1_127, 19, 512, 7, 8_191, 64, 0, 257],
        );
        assert_features_equal(&baseline, &irregular);
    }

    #[test]
    fn failed_chunk_processing_poisoned_state_cannot_be_finalized() {
        let mut analyzer = BpmStreamAnalyzer::new(24_000, &DetectBpmConfig::default()).unwrap();
        analyzer.spectral.sample_count = u64::MAX;
        assert_eq!(
            analyzer.process_chunk(&[0.5]),
            Err(DetectBpmError::SampleCountOverflow)
        );
        assert_eq!(
            analyzer.process_chunk(&[]),
            Err(DetectBpmError::InvalidAnalysisState)
        );
        assert_eq!(
            analyzer.finalize().unwrap_err(),
            DetectBpmError::InvalidAnalysisState
        );
    }

    #[test]
    fn compressed_feature_storage_preserves_small_values_and_relative_precision() {
        for value in [0.0_f32, 1.0e-7, 0.001, 0.1, 1.0, 100.0, 100_000.0] {
            let decoded = decode_feature(encode_feature(value));
            assert!((decoded - value).abs() <= (1.0 + value) * 0.0002);
        }
    }

    #[test]
    fn streaming_stft_matches_batch_centered_frames_exactly() {
        let sample_rate = 22_050;
        let audio = clicks(107.0, 3.25, sample_rate, 0.173, 0.7);
        let input_len = audio.len();
        let hop = ((f64::from(sample_rate) * DetectBpmConfig::default().fft_hop_ms / 1_000.0)
            .round() as usize)
            .max(1);
        let frame_count = audio.len().div_ceil(hop);
        let sizes = [512usize, 1_024, 2_048].map(|size| {
            ((size as f64 * f64::from(sample_rate) / f64::from(TARGET_RATE)).round() as usize)
                .clamp(128, 2_048)
                .next_power_of_two()
        });
        let mut planner = RealFftPlanner::<f32>::new();
        let mut expected: RawFeatureFrames = Vec::new();
        let mut expected_activity = vec![0.0_f32; frame_count];
        for size in sizes {
            let current =
                stft_onsets(&audio, sample_rate, hop, frame_count, size, &mut planner).unwrap();
            for (activity, energy) in expected_activity.iter_mut().zip(&current[7]) {
                *activity += *energy / 3.0;
            }
            expected.push(
                current
                    .into_iter()
                    .take(BAND_COUNT + 2)
                    .map(|channel| channel.into_iter().map(encode_feature).collect())
                    .collect::<Vec<_>>(),
            );
        }
        let mut stream = SpectralOnsetStream::new(sample_rate, 5.0).unwrap();
        for sample in audio {
            stream.push_sample(sample).unwrap();
        }
        let (actual, actual_activity, analysis_samples) = stream.finish().unwrap();
        assert_eq!(analysis_samples, input_len as u64);
        assert_eq!(actual, expected);
        assert_eq!(actual_activity, expected_activity);
    }

    #[test]
    fn streaming_resampling_is_chunk_invariant_and_keeps_tempo_accuracy() {
        let sample_rate = 44_100;
        let audio = clicks(123.456, 30.0, sample_rate, 0.173, 0.0001);
        let baseline = stream_features(&audio, sample_rate, &[audio.len()]);
        let irregular = stream_features(&audio, sample_rate, &[1, 7, 127, 511, 1_024, 4_096]);
        assert_features_equal(&baseline, &irregular);

        let mut analyzer =
            BpmStreamAnalyzer::new(sample_rate, &DetectBpmConfig::default()).unwrap();
        for chunk in audio.chunks(4_096) {
            analyzer.process_chunk(chunk).unwrap();
        }
        let result = analyzer.finalize().unwrap();
        let chunk_invariant_result = analyze_features(
            baseline,
            sample_rate,
            audio.len(),
            &DetectBpmConfig::default(),
        )
        .unwrap();
        assert_results_equal(&result, &chunk_invariant_result);
        let batch = detect_bpm(&audio, sample_rate, &DetectBpmConfig::default()).unwrap();
        assert_results_equal(&result, &batch);
        assert!((result.bpm - 123.456).abs() < 0.02, "{}", result.bpm);
        assert!((batch.bpm - 123.456).abs() < 0.02, "{}", batch.bpm);
        assert!((result.bpm - batch.bpm).abs() < 0.02);
        assert!((0.0..=1.0).contains(&result.confidence));
        assert!((0.0..=1.0).contains(&result.metrical_confidence));
        assert!(result.tempo_segments.iter().all(|segment| {
            segment.start_sample < segment.end_sample && segment.end_sample <= audio.len() as u64
        }));
    }

    #[test]
    fn streaming_retains_tempo_change_tracking_and_original_sample_coordinates() {
        let sample_rate = 24_000;
        let audio = changing_clicks(120.0, 121.0, 30.0, 60.0, sample_rate);
        let mut analyzer =
            BpmStreamAnalyzer::new(sample_rate, &DetectBpmConfig::default()).unwrap();
        for chunk in audio.chunks(4_096) {
            analyzer.process_chunk(chunk).unwrap();
        }
        let result = analyzer.finalize().unwrap();
        assert!(!result.is_constant_tempo);
        assert!(result.tempo_segments.iter().any(|segment| {
            segment.start_sample < sample_rate as u64 * 30 && (segment.bpm - 120.0).abs() < 0.4
        }));
        assert!(result.tempo_segments.iter().any(|segment| {
            segment.end_sample > sample_rate as u64 * 30 && (segment.bpm - 121.0).abs() < 0.4
        }));
        assert!(result.tempo_segments.iter().all(|segment| {
            segment.start_sample < segment.end_sample && segment.end_sample <= audio.len() as u64
        }));
    }

    #[test]
    fn streaming_preprocessing_handles_quiet_audio_and_non_finite_samples() {
        let sample_rate = 24_000;
        let mut audio = clicks(96.25, 16.0, sample_rate, 0.173, 1.0e-7);
        audio[17_123] = f32::NAN;
        audio[37_021] = f32::INFINITY;
        audio[77_777] = f32::NEG_INFINITY;
        let mut analyzer =
            BpmStreamAnalyzer::new(sample_rate, &DetectBpmConfig::default()).unwrap();
        for chunk in audio.chunks(127) {
            analyzer.process_chunk(chunk).unwrap();
        }
        let result = analyzer.finalize().unwrap();
        assert!((result.bpm - 96.25).abs() < 0.05, "{}", result.bpm);
        assert!(result.confidence.is_finite() && (0.0..=1.0).contains(&result.confidence));
        assert!(result
            .candidates
            .iter()
            .all(|candidate| candidate.bpm.is_finite() && (30.0..=300.0).contains(&candidate.bpm)));
    }

    #[test]
    fn streaming_accepts_all_supported_sample_rates_and_empty_chunks() {
        for sample_rate in [
            8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000, 192_000,
        ] {
            let mut analyzer =
                BpmStreamAnalyzer::new(sample_rate, &DetectBpmConfig::default()).unwrap();
            analyzer.process_chunk(&[]).unwrap();
            let mut remaining = sample_rate as usize * 2;
            let chunk = [0.0_f32; 127];
            while remaining >= chunk.len() {
                analyzer.process_chunk(&chunk).unwrap();
                analyzer.process_chunk(&[]).unwrap();
                remaining -= chunk.len();
            }
            analyzer.process_chunk(&chunk[..remaining]).unwrap();
            assert_eq!(
                analyzer.finalize().unwrap_err(),
                DetectBpmError::TempoNotFound,
                "sample rate {sample_rate}"
            );
        }
    }

    #[test]
    fn streaming_long_input_keeps_pcm_working_storage_bounded() {
        let sample_rate = 48_000;
        let mut analyzer =
            BpmStreamAnalyzer::new(sample_rate, &DetectBpmConfig::default()).unwrap();
        let chunk = vec![0.0_f32; 16_384];
        let pcm_capacity = analyzer.spectral.pcm_ring.capacity();
        let resampler_capacity = analyzer
            .resampler
            .as_ref()
            .map(|resampler| resampler.ring.capacity());
        let chunk_count = (sample_rate as usize * 60).div_ceil(chunk.len());
        for _ in 0..chunk_count {
            analyzer.process_chunk(&chunk).unwrap();
            assert_eq!(analyzer.spectral.pcm_ring.capacity(), pcm_capacity);
            assert_eq!(
                analyzer
                    .resampler
                    .as_ref()
                    .map(|resampler| resampler.ring.capacity()),
                resampler_capacity
            );
        }
        assert_eq!(
            analyzer.received_samples,
            (chunk_count * chunk.len()) as u64
        );
        assert_eq!(
            analyzer.finalize().unwrap_err(),
            DetectBpmError::TempoNotFound
        );
    }

    #[test]
    fn rejects_silence_and_bad_configuration() {
        let silence = vec![0.0_f32; 24_000 * 8];
        assert_eq!(
            detect_bpm(&silence, 24_000, &DetectBpmConfig::default()).unwrap_err(),
            DetectBpmError::TempoNotFound
        );
        let config = DetectBpmConfig {
            min_bpm: 200.0,
            max_bpm: 100.0,
            ..DetectBpmConfig::default()
        };
        assert_eq!(
            detect_bpm(&silence, 24_000, &config).unwrap_err(),
            DetectBpmError::InvalidAnalysisConfig
        );
    }

    #[test]
    fn short_fast_tempo_is_not_rejected_by_a_low_minimum_bpm() {
        let sample_rate = 24_000;
        let audio = clicks(180.0, 4.0, sample_rate, 0.17, 0.7);
        let config = DetectBpmConfig {
            min_bpm: 20.0,
            refine_tempo: false,
            detect_tempo_changes: false,
            ..DetectBpmConfig::default()
        };
        let result = detect_bpm(&audio, sample_rate, &config).unwrap();
        assert!((config.min_bpm..=config.max_bpm).contains(&result.bpm));
    }

    #[test]
    fn produces_original_coordinate_segments() {
        let sample_rate = 24_000;
        let audio = clicks(100.0, 40.0, sample_rate, 0.2, 0.5);
        let result = detect_bpm(&audio, sample_rate, &DetectBpmConfig::default()).unwrap();
        assert!(!result.tempo_segments.is_empty());
        assert!(result
            .tempo_segments
            .iter()
            .any(|segment| (segment.bpm - 100.0).abs() < 0.1));
        assert!(result.tempo_segments[0].start_sample >= (0.15 * sample_rate as f64) as u64);
        assert!(result
            .tempo_segments
            .iter()
            .all(|segment| segment.start_sample < segment.end_sample
                && segment.end_sample <= audio.len() as u64));
        assert!(result.tempo_segments.windows(2).all(|pair| {
            pair[0].start_sample <= pair[1].start_sample
                && pair[0].end_sample <= pair[1].start_sample
        }));
        let disabled_config = DetectBpmConfig {
            detect_tempo_changes: false,
            ..DetectBpmConfig::default()
        };
        let disabled = detect_bpm(&audio, sample_rate, &disabled_config).unwrap();
        assert!(disabled.tempo_segments.is_empty());
        assert_eq!(disabled.tempo_stability, result.tempo_stability);
    }

    #[test]
    fn detects_a_sustained_one_percent_tempo_change() {
        let sample_rate = 24_000;
        let audio = changing_clicks(120.0, 121.0, 30.0, 60.0, sample_rate);
        let result = detect_bpm(&audio, sample_rate, &DetectBpmConfig::default()).unwrap();
        assert!(
            !result.is_constant_tempo,
            "stability={} behavior={:?} segments={:?}",
            result.tempo_stability, result.tempo_behavior, result.tempo_segments
        );
        assert!(result.tempo_segments.iter().any(|segment| {
            segment.start_sample < sample_rate as u64 * 30 && (segment.bpm - 120.0).abs() < 0.4
        }));
        assert!(result.tempo_segments.iter().any(|segment| {
            segment.end_sample > sample_rate as u64 * 30 && (segment.bpm - 121.0).abs() < 0.4
        }));
    }

    fn rhythmic_event(time: f64, strength: f64) -> OnsetEvent {
        OnsetEvent {
            time,
            strength,
            bands: [strength, 0.4 * strength, 0.2 * strength, 0.0, 0.0],
        }
    }

    #[test]
    fn robust_grid_fit_recovers_fractional_period_with_missing_beats_and_outliers() {
        let expected_bpm = 67.123;
        let period = 60.0 / expected_bpm;
        let phase = 0.271;
        let mut events = Vec::new();
        for beat in 0..180 {
            if beat == 17 || beat == 49 || beat == 111 {
                continue;
            }
            let jitter = ((beat * 37 % 9) as f64 - 4.0) * 0.00012;
            events.push(rhythmic_event(phase + beat as f64 * period + jitter, 1.0));
        }
        for beat in [23, 72, 140] {
            events.push(rhythmic_event(phase + beat as f64 * period + 0.22, 0.1));
        }
        events.sort_by(|left, right| left.time.total_cmp(&right.time));
        let fit = robust_grid_fit(expected_bpm, &events, &DetectBpmConfig::default()).unwrap();
        assert!((fit.bpm - expected_bpm).abs() < 0.001, "{}", fit.bpm);
        assert!(fit.coverage > 0.75);
        assert!(fit.residual_ms < 2.0);
    }

    #[test]
    fn robust_grid_fit_preserves_fractional_tempos_across_the_supported_range() {
        for expected_bpm in [
            40.0, 63.0, 63.123, 67.123, 72.375, 100.0, 119.987, 120.0, 127.531, 149.875, 180.0,
            240.0,
        ] {
            let period = 60.0 / expected_bpm;
            let events: Vec<OnsetEvent> = (0..100)
                .filter(|beat| beat % 23 != 8)
                .map(|beat| {
                    let jitter = ((beat * 19 % 7) as f64 - 3.0) * 0.00008;
                    rhythmic_event(0.183 + beat as f64 * period + jitter, 1.0)
                })
                .collect();
            let fit = robust_grid_fit(expected_bpm, &events, &DetectBpmConfig::default()).unwrap();
            assert!(
                (fit.bpm - expected_bpm).abs() < 0.001,
                "expected {expected_bpm}, got {}",
                fit.bpm
            );
        }
    }

    #[test]
    fn robust_grid_fit_selects_coherent_subdivision_models() {
        let period = 0.5;
        let mut triplets = Vec::new();
        for beat in 0..64 {
            let start = beat as f64 * period;
            triplets.push(rhythmic_event(start, 1.0));
            if beat % 2 == 0 {
                triplets.push(rhythmic_event(start + period / 3.0, 0.8));
                triplets.push(rhythmic_event(start + 2.0 * period / 3.0, 0.8));
            }
        }
        let fit = robust_grid_fit(120.0, &triplets, &DetectBpmConfig::default()).unwrap();
        assert_eq!(fit.subdivision_count, 3);

        let mut swung = Vec::new();
        for beat in 0..64 {
            let start = beat as f64 * period;
            swung.push(rhythmic_event(start, 1.0));
            if beat % 2 == 0 {
                swung.push(rhythmic_event(start + period * 0.71, 0.8));
            }
        }
        let fit = robust_grid_fit(120.0, &swung, &DetectBpmConfig::default()).unwrap();
        assert!(fit.swing_model);
        assert!(fit
            .swing_ratio
            .is_some_and(|ratio| (ratio - 0.71).abs() <= 0.025));
    }

    #[test]
    fn autocorrelation_rejects_constant_envelopes_and_interpolates_fractional_lags() {
        let mut planner = RealFftPlanner::<f32>::new();
        let constant = vec![2.0_f32; 2_000];
        assert!(normalized_autocorrelation(&constant, &mut planner).is_empty());

        let mut pulse = vec![0.0_f32; 2_000];
        for index in (0..pulse.len()).step_by(50) {
            pulse[index] = 1.0;
        }
        let curve = normalized_autocorrelation(&pulse, &mut planner);
        let exact = autocorrelation_curve_value(&curve, 120.0);
        let fractional = autocorrelation_curve_value(&curve, 119.0);
        assert!(exact > 0.9);
        assert!(fractional > 0.5);
    }

    #[test]
    fn accent_support_uses_the_inferred_phase() {
        let phase = 0.317;
        let period = 0.5;
        let mut events = Vec::new();
        for beat in 0..32 {
            let strength = if beat % 4 == 0 { 1.0 } else { 0.35 };
            events.push(rhythmic_event(phase + beat as f64 * period, strength));
        }
        assert!(accent_support(120.0, &events) > 0.7);
    }

    #[test]
    fn subdivision_onsets_retain_phase_evidence_at_the_beat_level() {
        let period = 0.5;
        let mut events = Vec::new();
        for beat in 0..64 {
            let start = 0.137 + beat as f64 * period;
            events.push(rhythmic_event(start, 1.0));
            events.push(rhythmic_event(start + period * 0.5, 0.9));
        }
        assert!(phase_objective(120.0, &events) > 0.2);
    }

    #[test]
    fn stability_maps_local_half_and_double_tempo_preferences_to_the_same_level() {
        assert!((aligned_metrical_tempo(156.0, 78.0) - 78.0).abs() < 1.0e-9);
        assert!((aligned_metrical_tempo(78.0, 156.0) - 156.0).abs() < 1.0e-9);
        assert!((aligned_metrical_tempo(121.0, 78.0) - 121.0).abs() < 1.0e-9);
    }

    #[test]
    fn random_onsets_do_not_get_high_dense_grid_quality() {
        let mut state = 0x71a5_93d3_u32;
        let mut events: Vec<OnsetEvent> = (0..400)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let time = f64::from(state) / f64::from(u32::MAX) * 60.0;
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let strength = 0.2 + f64::from(state) / f64::from(u32::MAX) * 0.8;
                rhythmic_event(time, strength)
            })
            .collect();
        events.sort_by(|left, right| left.time.total_cmp(&right.time));
        let fit = robust_grid_fit(120.0, &events, &DetectBpmConfig::default());
        assert!(fit.is_none_or(|fit| grid_fit_quality(fit) < 0.62));
    }

    #[test]
    fn tempo_segments_do_not_bridge_a_long_unsupported_gap() {
        let mut events = Vec::new();
        for beat in 0..16 {
            events.push(rhythmic_event(0.2 + beat as f64 * 0.5, 1.0));
            events.push(rhythmic_event(20.2 + beat as f64 * 0.5, 1.0));
        }
        events.sort_by(|left, right| left.time.total_cmp(&right.time));
        let local = LocalTempo {
            start: 0.0,
            end: 30.0,
            support_start: 0.2,
            support_end: 28.2,
            bpm: 120.0,
            raw_bpm: 120.0,
            confidence: 0.9,
            autocorrelation: Vec::new(),
            hypotheses: vec![(120.0, 0.9)],
        };
        let segments = make_segments(&[local], &events, 1_000, 30_000);
        assert_eq!(segments.len(), 2);
        assert!(segments[0].end_sample < segments[1].start_sample);
        assert!(segments[1].start_sample > 15_000);
    }

    #[test]
    fn resampling_filters_downsampling_and_interpolates_upsampling() {
        let upsampled = downsample(&[0.0, 1.0], 2.0, 4.0);
        assert_eq!(upsampled.len(), 4);
        assert!((upsampled[1] - 0.5).abs() < 1.0e-6);
        assert_eq!(upsampled[2], 1.0);

        let downsampled = downsample(&[0.0, 1.0, 0.0, 1.0], 4.0, 2.0);
        assert_eq!(downsampled.len(), 2);
        assert!(downsampled
            .iter()
            .all(|value| (*value - 0.5).abs() < 1.0e-6));
    }

    #[test]
    fn bandlimited_resampling_covers_common_input_rates() {
        for sample_rate in [44_100, 48_000, 96_000, 192_000] {
            let input: Vec<f32> = (0..sample_rate / 2)
                .map(|index| {
                    (0.7 * (TAU * 1_000.0 * f64::from(index) / f64::from(sample_rate)).sin()) as f32
                })
                .collect();
            let output = resample_bandlimited(&input, 0.0, 1.0, sample_rate, TARGET_RATE).unwrap();
            assert_eq!(output.len(), 12_000);
            let mean_square = output[100..output.len() - 100]
                .iter()
                .map(|value| f64::from(*value).powi(2))
                .sum::<f64>()
                / (output.len() - 200) as f64;
            assert!((mean_square.sqrt() - 0.7 / 2.0_f64.sqrt()).abs() < 0.03);
        }
    }

    #[test]
    fn streaming_resampler_matches_polyphase_reference_at_supported_rates() {
        for sample_rate in [32_000, 44_100, 48_000, 88_200, 96_000, 192_000] {
            let input: Vec<f32> = (0..sample_rate / 10)
                .map(|index| {
                    (0.4 * (TAU * 997.0 * f64::from(index) / f64::from(sample_rate)).sin()) as f32
                })
                .collect();
            let expected =
                resample_bandlimited(&input, 0.0, 1.0, sample_rate, TARGET_RATE).unwrap();
            let mut resampler = StreamingResampler::new(sample_rate, TARGET_RATE).unwrap();
            let mut actual = Vec::new();
            for chunk in input.chunks(127) {
                for sample in chunk {
                    resampler.push_sample(*sample).unwrap();
                    while let Some(value) = resampler.next_ready().unwrap() {
                        actual.push(value);
                    }
                }
            }
            while let Some(value) = resampler.next_final().unwrap() {
                actual.push(value);
            }
            assert_eq!(actual.len(), expected.len());
            assert!(actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| (*actual - expected).abs() <= 1.0e-6));
        }
    }

    #[test]
    fn unsupported_constant_dc_is_rejected() {
        let audio = vec![0.375_f32; 24_000 * 8];
        assert_eq!(
            detect_bpm(&audio, 24_000, &DetectBpmConfig::default()).unwrap_err(),
            DetectBpmError::TempoNotFound
        );
    }

    #[test]
    fn deterministic_noise_does_not_get_an_arbitrary_tempo() {
        let mut state = 0x5eed_u32;
        let noise: Vec<f32> = (0..24_000 * 10)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (((state >> 8) as f32 / 8_388_607.5) - 1.0) * 0.5
            })
            .collect();
        assert_eq!(
            detect_bpm(&noise, 24_000, &DetectBpmConfig::default()).unwrap_err(),
            DetectBpmError::TempoNotFound
        );
    }
}
