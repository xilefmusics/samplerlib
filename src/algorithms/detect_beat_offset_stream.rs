use realfft::RealFftPlanner;
use std::sync::Arc;

const BAND_COUNT: usize = 5;
const BAND_WEIGHTS: [f64; BAND_COUNT] = [1.5, 1.0, 0.8, 1.0, 0.5];
const BANDS_HZ: [(f64, f64); BAND_COUNT] = [
    (30.0, 150.0),
    (150.0, 500.0),
    (500.0, 2_000.0),
    (2_000.0, 6_000.0),
    (6_000.0, 16_000.0),
];
const MAX_CANDIDATES: usize = 32;
const SUBDIVISIONS: [f64; 6] = [0.0, 0.25, 1.0 / 3.0, 0.5, 2.0 / 3.0, 0.75];

#[derive(Debug, Clone)]
struct BeatOffsetEstimate {
    pub offset: u32,
    pub confidence: f64,
    pub alternative_offset: Option<u32>,
    pub phase_consistency: f64,
}

#[derive(Debug, Clone)]
pub struct DetectBeatOffsetResult {
    pub offset: Option<u32>,
    pub confidence: Option<f64>,
    pub alternative_offset: Option<u32>,
    pub phase_consistency: Option<f64>,
    pub estimated_bpm: Option<f64>,
    pub estimated_offset: Option<u32>,
    pub tempo_deviation_bpm: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectBeatOffsetConfig {
    pub fft_hop_ms: f64,
    pub refine_tempo: bool,
    pub maximum_tempo_deviation_bpm: f64,
}

impl Default for DetectBeatOffsetConfig {
    fn default() -> Self {
        Self {
            fft_hop_ms: 5.0,
            refine_tempo: false,
            maximum_tempo_deviation_bpm: 0.5,
        }
    }
}

#[derive(Debug)]
pub enum DetectBeatOffsetError {
    InvalidSampleRate,
    InvalidTempo,
    InvalidAnalysisConfig,
    BeatOffsetNotFound,
    SampleCountOverflow,
    AllocationFailed,
    FftFailure,
    PcmSource(std::io::Error),
    UnexpectedPcmEof {
        offset: u64,
        expected: usize,
        received: usize,
    },
    InvalidPcmRead {
        requested: usize,
        returned: usize,
    },
}

impl std::fmt::Display for DetectBeatOffsetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSampleRate => {
                formatter.write_str("sample rate must be between 8000 and 192000 Hz")
            }
            Self::InvalidTempo => formatter
                .write_str("beats per minute must be finite and within the supported range"),
            Self::InvalidAnalysisConfig => {
                formatter.write_str("beat offset analysis config is outside supported limits")
            }
            Self::BeatOffsetNotFound => formatter.write_str("no beat offset could be detected"),
            Self::SampleCountOverflow => formatter.write_str("audio sample count overflowed"),
            Self::AllocationFailed => formatter.write_str("could not allocate analysis storage"),
            Self::FftFailure => formatter.write_str("FFT processing failed"),
            Self::PcmSource(error) => write!(formatter, "PCM source failed: {error}"),
            Self::UnexpectedPcmEof {
                offset,
                expected,
                received,
            } => write!(
                formatter,
                "unexpected PCM EOF at sample {offset}: expected {expected} samples, received {received}"
            ),
            Self::InvalidPcmRead {
                requested,
                returned,
            } => write!(
                formatter,
                "PCM source returned {returned} samples for a {requested}-sample request"
            ),
        }
    }
}

impl std::error::Error for DetectBeatOffsetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PcmSource(error) => Some(error),
            _ => None,
        }
    }
}

pub trait PcmSampleSource {
    fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> std::io::Result<usize>;
}

impl PcmSampleSource for &[f32] {
    fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> std::io::Result<usize> {
        let Some(samples) = usize::try_from(offset)
            .ok()
            .and_then(|start| self.get(start..))
        else {
            return Ok(0);
        };
        let count = destination.len().min(samples.len());
        destination[..count].copy_from_slice(&samples[..count]);
        Ok(count)
    }
}

struct PcmRefinement<'source, 'buffer> {
    source: Option<&'source mut dyn PcmSampleSource>,
    buffer: &'buffer mut Vec<f32>,
}

#[derive(Clone, Copy)]
struct AnalysisConfig {
    base_fft_size: usize,
    reference_rate: f64,
    hop_seconds: f64,
    gaussian_sigma_seconds: f64,
    gaussian_radius_seconds: f64,
    refinement_seconds: f64,
    maximum_histogram_bins: usize,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            base_fft_size: 1_024,
            reference_rate: 48_000.0,
            hop_seconds: 0.005,
            gaussian_sigma_seconds: 0.008,
            gaussian_radius_seconds: 0.024,
            refinement_seconds: 0.025,
            maximum_histogram_bins: 20_000,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct OnsetFrame {
    bands: [f32; BAND_COUNT],
    strength: f32,
}

struct FluxAnalysis {
    hop: usize,
    frames: Vec<OnsetFrame>,
    events: Vec<OnsetEvent>,
    active_bands: [bool; BAND_COUNT],
    band_reliability: [f64; BAND_COUNT],
}

#[derive(Clone, Copy, Default)]
struct OnsetEvent {
    sample: f64,
    bands: [f32; BAND_COUNT],
    strength: f32,
    reliability: f32,
}

struct FoldedEvidence {
    combined: Vec<f64>,
    bands: [Vec<f64>; BAND_COUNT],
    sections: Vec<Vec<f64>>,
    section_events: Vec<usize>,
    duration_samples: f64,
}

#[derive(Clone, Copy)]
struct Candidate {
    phase: f64,
    score: f64,
    support: usize,
    coverage: f64,
    evidence_amount: f64,
    onset_reliability: f64,
    band_agreement: f64,
    prominence: f64,
    consistency: f64,
    refinement_dispersion: f64,
    refinement_support: usize,
}

struct CandidateEvidence<'a> {
    flux: &'a FluxAnalysis,
    bass: &'a LowFrequencyEnvelope,
    folded: &'a FoldedEvidence,
    smoothed: &'a [f64],
    smoothed_bands: &'a [Vec<f64>; BAND_COUNT],
    section_offsets: &'a [(f64, f64)],
    sample_rate: u32,
    period: f64,
    max_hist: f64,
    median_hist: f64,
    band_maximum: [f64; BAND_COUNT],
}

#[derive(Clone, Copy, Default)]
struct BassEvidence {
    strength: f64,
    reliability: f64,
}

struct LowFrequencyEnvelope {
    prefix_energy: Vec<f64>,
    tick_samples: usize,
    sample_count: usize,
    energy_reference: f64,
    previous_input: f64,
    high_pass_state: f64,
    low_pass_state: f64,
    high_pass_alpha: f64,
    low_pass_alpha: f64,
    bucket_energy: f64,
    bucket_len: usize,
    total_filtered_energy: f64,
}

struct SpectralFluxStream {
    fft: Arc<dyn realfft::RealToComplex<f32>>,
    input: Vec<f32>,
    output: Vec<realfft::num_complex::Complex<f32>>,
    scratch: Vec<realfft::num_complex::Complex<f32>>,
    window: Vec<f32>,
    window_sum: f64,
    bands_by_bin: Vec<Option<usize>>,
    current_log_magnitude: Vec<f32>,
    previous_log_magnitude: Vec<f32>,
    ring_buffer: Vec<f32>,
    hop: usize,
    next_center: usize,
    first: bool,
    band_spectrum_sum: [f64; BAND_COUNT],
    band_novelty_sum: [f64; BAND_COUNT],
    frames: Vec<OnsetFrame>,
}

pub struct BeatOffsetStreamAnalyzer {
    sample_rate: u32,
    beat_per_minute: f64,
    config: DetectBeatOffsetConfig,
    analysis_config: AnalysisConfig,
    sample_count: usize,
    previous_sample: f32,
    variation: f64,
    flux: SpectralFluxStream,
    bass: LowFrequencyEnvelope,
    refinement_buffer: Vec<f32>,
}

#[derive(Clone, Copy)]
struct RefinedPhase {
    phase: f64,
    dispersion: f64,
    support: usize,
}

#[derive(Clone, Copy)]
struct TempoGridFit {
    period: f64,
    support: usize,
    coverage: f64,
    objective: f64,
    inlier_weight_fraction: f64,
    temporal_sections: usize,
    concentration: f64,
}

#[derive(Clone, Copy)]
struct TempoFitContext {
    duration_samples: f64,
    sample_rate: f64,
    loss_delta: f64,
}

impl BeatOffsetStreamAnalyzer {
    pub fn new(
        sample_rate: u32,
        beat_per_minute: f64,
        config: &DetectBeatOffsetConfig,
    ) -> Result<Self, DetectBeatOffsetError> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(DetectBeatOffsetError::InvalidSampleRate);
        }
        if !beat_per_minute.is_finite() || !(20.0..=300.0).contains(&beat_per_minute) {
            return Err(DetectBeatOffsetError::InvalidTempo);
        }
        if !config.fft_hop_ms.is_finite()
            || !(1.0..=20.0).contains(&config.fft_hop_ms)
            || !config.maximum_tempo_deviation_bpm.is_finite()
            || !(0.0..=5.0).contains(&config.maximum_tempo_deviation_bpm)
        {
            return Err(DetectBeatOffsetError::InvalidAnalysisConfig);
        }
        let analysis_config = AnalysisConfig {
            hop_seconds: config.fft_hop_ms / 1_000.0,
            ..AnalysisConfig::default()
        };
        let scaled_fft = analysis_config.base_fft_size as f64 * f64::from(sample_rate)
            / analysis_config.reference_rate;
        let fft_size = (scaled_fft.round() as usize)
            .clamp(256, 8_192)
            .next_power_of_two();
        let hop = (f64::from(sample_rate) * analysis_config.hop_seconds)
            .round()
            .max(1.0) as usize;
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(fft_size);
        let input = filled_vec(fft_size, 0.0_f32)?;
        let output = filled_vec(fft.complex_len(), realfft::num_complex::Complex::default())?;
        let scratch = filled_vec(
            fft.get_scratch_len(),
            realfft::num_complex::Complex::default(),
        )?;
        let window: Vec<f32> = (0..fft_size)
            .map(|index| {
                (0.5 - 0.5
                    * (2.0 * std::f64::consts::PI * index as f64 / (fft_size - 1) as f64).cos())
                    as f32
            })
            .collect();
        let window_sum = window.iter().map(|value| f64::from(*value)).sum();
        let bands_by_bin: Vec<Option<usize>> = (0..output.len())
            .map(|bin| {
                let frequency = bin as f64 * f64::from(sample_rate) / fft_size as f64;
                BANDS_HZ
                    .iter()
                    .position(|(low, high)| frequency >= *low && frequency < *high)
            })
            .collect();
        let flux = SpectralFluxStream {
            fft,
            input,
            current_log_magnitude: filled_vec(output.len(), 0.0_f32)?,
            previous_log_magnitude: filled_vec(output.len(), 0.0_f32)?,
            output,
            scratch,
            window,
            window_sum,
            bands_by_bin,
            ring_buffer: filled_vec(fft_size, 0.0_f32)?,
            hop,
            next_center: 0,
            first: true,
            band_spectrum_sum: [0.0; BAND_COUNT],
            band_novelty_sum: [0.0; BAND_COUNT],
            frames: Vec::new(),
        };
        let search = (f64::from(sample_rate) * analysis_config.refinement_seconds).round() as usize;
        let energy_window = (f64::from(sample_rate) * 0.001).round().max(1.0) as usize;
        let refinement_capacity = search
            .checked_mul(2)
            .and_then(|value| value.checked_add(energy_window.checked_mul(2)?))
            .and_then(|value| value.checked_add(1))
            .ok_or(DetectBeatOffsetError::SampleCountOverflow)?;
        let mut refinement_buffer = Vec::new();
        refinement_buffer
            .try_reserve_exact(refinement_capacity)
            .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
        Ok(Self {
            sample_rate,
            beat_per_minute,
            config: *config,
            analysis_config,
            sample_count: 0,
            previous_sample: 0.0,
            variation: 0.0,
            flux,
            bass: LowFrequencyEnvelope::new(sample_rate)?,
            refinement_buffer,
        })
    }

    pub fn process_chunk(&mut self, samples: &[f32]) -> Result<(), DetectBeatOffsetError> {
        let final_count = self
            .sample_count
            .checked_add(samples.len())
            .ok_or(DetectBeatOffsetError::SampleCountOverflow)?;
        let anticipated_frames = samples.len().div_ceil(self.flux.hop).saturating_add(1);
        self.flux
            .frames
            .try_reserve(anticipated_frames)
            .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
        self.bass
            .prefix_energy
            .try_reserve((samples.len() / self.bass.tick_samples).saturating_add(1))
            .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
        for sample in samples {
            let current = finite_sample(*sample);
            if self.sample_count > 0 {
                let difference = f64::from(current - self.previous_sample);
                self.variation += difference * difference;
            }
            self.previous_sample = current;
            self.bass.push(current);
            self.sample_count += 1;
            self.flux.push_sample(current, self.sample_count)?;
        }
        if self.sample_count != final_count {
            return Err(DetectBeatOffsetError::SampleCountOverflow);
        }
        Ok(())
    }

    pub fn finalize(
        self,
        source: &mut impl PcmSampleSource,
    ) -> Result<DetectBeatOffsetResult, DetectBeatOffsetError> {
        self.finalize_internal(Some(source))
    }

    pub fn finalize_without_pcm_refinement(
        self,
    ) -> Result<DetectBeatOffsetResult, DetectBeatOffsetError> {
        self.finalize_internal(None)
    }

    fn finalize_internal(
        mut self,
        source: Option<&mut dyn PcmSampleSource>,
    ) -> Result<DetectBeatOffsetResult, DetectBeatOffsetError> {
        self.flux.flush(self.sample_count)?;
        let bass = self.bass.finish();
        if self.sample_count < 2 || !self.variation.is_finite() || self.variation <= 1.0e-24 {
            return Err(DetectBeatOffsetError::BeatOffsetNotFound);
        }
        let flux = self.flux.finish(self.sample_rate, &self.analysis_config)?;
        let supplied_period = f64::from(self.sample_rate) * 60.0 / self.beat_per_minute;
        let sample_count = self.sample_count;
        let sample_rate = self.sample_rate;
        let mut refinement = PcmRefinement {
            source,
            buffer: &mut self.refinement_buffer,
        };
        let result = analyze_beat_offset(
            sample_count,
            &mut refinement,
            sample_rate,
            supplied_period,
            &self.analysis_config,
            &flux,
            &bass,
        )?;
        let refined_period = if self.config.refine_tempo {
            refine_tempo_period(
                &flux.events,
                self.sample_rate,
                self.sample_count,
                self.beat_per_minute,
                self.config.maximum_tempo_deviation_bpm,
            )?
        } else {
            None
        };
        let refined = if let Some(period) = refined_period {
            analyze_beat_offset(
                sample_count,
                &mut refinement,
                sample_rate,
                period,
                &self.analysis_config,
                &flux,
                &bass,
            )?
            .map(|estimate| (period, estimate))
        } else {
            None
        };
        if result.is_none() && refined.is_none() {
            return Err(DetectBeatOffsetError::BeatOffsetNotFound);
        }
        let (estimated_bpm, estimated_offset, tempo_deviation_bpm) = refined
            .map(|(period, estimate)| {
                let bpm = f64::from(self.sample_rate) * 60.0 / period;
                (
                    Some(bpm),
                    Some(estimate.offset),
                    Some(bpm - self.beat_per_minute),
                )
            })
            .unwrap_or((None, None, None));
        Ok(DetectBeatOffsetResult {
            offset: result.as_ref().map(|estimate| estimate.offset),
            confidence: result.as_ref().map(|estimate| estimate.confidence),
            alternative_offset: result
                .as_ref()
                .and_then(|estimate| estimate.alternative_offset),
            phase_consistency: result.as_ref().map(|estimate| estimate.phase_consistency),
            estimated_bpm,
            estimated_offset,
            tempo_deviation_bpm,
        })
    }
}

fn filled_vec<T: Clone>(length: usize, value: T) -> Result<Vec<T>, DetectBeatOffsetError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
    values.resize(length, value);
    Ok(values)
}

fn analyze_beat_offset(
    sample_count: usize,
    refinement: &mut PcmRefinement<'_, '_>,
    sample_rate: u32,
    samples_per_beat: f64,
    config: &AnalysisConfig,
    flux: &FluxAnalysis,
    bass: &LowFrequencyEnvelope,
) -> Result<Option<BeatOffsetEstimate>, DetectBeatOffsetError> {
    if sample_count < 2 {
        return Ok(None);
    }
    let Some(folded) = fold_evidence(flux, sample_count, sample_rate, samples_per_beat, config)
    else {
        return Ok(None);
    };
    let kernel = gaussian_kernel(folded.combined.len(), sample_rate, samples_per_beat, config);
    let smoothed = smooth_circular_with_kernel(&folded.combined, &kernel);
    if smoothed.is_empty() {
        return Ok(None);
    }
    let smoothed_bands: [Vec<f64>; BAND_COUNT] = std::array::from_fn(|band| {
        if flux.active_bands[band] {
            smooth_circular_with_kernel(&folded.bands[band], &kernel)
        } else {
            vec![0.0; folded.bands[band].len()]
        }
    });
    let section_offsets = section_offsets(&folded, sample_rate, samples_per_beat, config);
    let mut phases = find_candidate_phases(&smoothed, sample_rate, samples_per_beat);
    if phases.is_empty() {
        return Ok(None);
    }
    let first_phase = phases[0];
    let half_beat = (first_phase + samples_per_beat * 0.5) % samples_per_beat;
    if phases.len() < MAX_CANDIDATES
        && phases.iter().all(|phase| {
            circular_distance(*phase, half_beat, samples_per_beat) > f64::from(sample_rate) * 0.02
        })
    {
        phases.push(half_beat);
    }
    let max_hist = smoothed.iter().copied().fold(0.0_f64, f64::max);
    let median_hist = median(smoothed.clone()).unwrap_or(0.0);
    let evidence = CandidateEvidence {
        flux,
        bass,
        folded: &folded,
        smoothed: &smoothed,
        smoothed_bands: &smoothed_bands,
        section_offsets: &section_offsets,
        sample_rate,
        period: samples_per_beat,
        max_hist,
        median_hist,
        band_maximum: std::array::from_fn(|band| {
            smoothed_bands[band].iter().copied().fold(0.0_f64, f64::max)
        }),
    };
    let mut candidates: Vec<Candidate> = phases
        .into_iter()
        .map(|phase| evaluate_candidate(phase, &evidence))
        .collect();
    candidates.sort_by(|left, right| right.score.total_cmp(&left.score));
    let mut refined_candidates = Vec::with_capacity(5);
    for candidate in candidates
        .into_iter()
        .filter(|candidate| candidate.support >= 2 && candidate.prominence >= 0.08)
        .take(5)
    {
        let refined = refine_phase(
            sample_count,
            refinement,
            &flux.events,
            sample_rate,
            samples_per_beat,
            candidate.phase,
            config,
        )?
        .filter(|refined| refined.support >= 3);
        let candidate = if let Some(refined) = refined {
            let mut reevaluated = evaluate_candidate(refined.phase, &evidence);
            let refinement_agreement =
                (refined.support as f64 / candidate.support.clamp(1, 128) as f64).clamp(0.0, 1.0);
            let reliable_refinement =
                refinement_agreement >= 0.5 && refined.dispersion <= f64::from(sample_rate) * 0.005;
            if reliable_refinement {
                reevaluated.score = 0.75 * reevaluated.score + 0.25 * candidate.score;
                reevaluated.refinement_dispersion = refined.dispersion;
                reevaluated.refinement_support = refined.support;
                reevaluated
            } else if reevaluated.score >= candidate.score {
                reevaluated
            } else {
                candidate
            }
        } else {
            candidate
        };
        if let Some(existing) = refined_candidates
            .iter_mut()
            .find(|existing: &&mut Candidate| {
                circular_distance(existing.phase, candidate.phase, samples_per_beat)
                    <= f64::from(sample_rate) * 0.02
            })
        {
            if candidate.score > existing.score {
                *existing = candidate;
            }
        } else {
            refined_candidates.push(candidate);
        }
    }
    refined_candidates.sort_by(|left, right| right.score.total_cmp(&left.score));
    let Some(best) = refined_candidates.first().copied() else {
        return Ok(None);
    };
    let beat_count = (sample_count as f64 / samples_per_beat).ceil() as usize;
    if best.support < 2
        || beat_count < 2
        || best.prominence < 0.08
        || (best.consistency < 0.08 && best.refinement_support == 0)
        || max_hist <= 0.0
    {
        return Ok(None);
    }
    let phase = best.phase;
    let second = refined_candidates.get(1).copied();
    let alternative_offset = second.and_then(|candidate| {
        (candidate.score >= best.score * 0.35)
            .then(|| phase_to_offset(candidate.phase, samples_per_beat))
    });
    let second_ratio = second.map_or(0.0, |candidate| {
        (candidate.score / best.score).clamp(0.0, 1.0)
    });
    let discrimination = (1.0 - second_ratio).clamp(0.0, 1.0);
    let refined_quality = if best.refinement_support > 0 {
        (1.0 - best.refinement_dispersion / (f64::from(sample_rate) * 0.01)).clamp(0.0, 1.0)
    } else {
        0.45
    };
    let evidence_quality = (0.14 * best.prominence
        + 0.15 * best.band_agreement
        + 0.16 * best.coverage
        + 0.12 * best.evidence_amount
        + 0.16 * best.consistency
        + 0.11 * best.onset_reliability
        + 0.16 * refined_quality)
        .clamp(0.0, 1.0);
    let confidence = (evidence_quality * (0.2 + 0.8 * discrimination)).clamp(0.0, 1.0);
    Ok(Some(BeatOffsetEstimate {
        offset: phase_to_offset(phase, samples_per_beat),
        confidence,
        alternative_offset,
        phase_consistency: best.consistency.clamp(0.0, 1.0),
    }))
}

impl SpectralFluxStream {
    fn push_sample(
        &mut self,
        sample: f32,
        sample_count: usize,
    ) -> Result<(), DetectBeatOffsetError> {
        let sample_position = sample_count - 1;
        let ring_len = self.ring_buffer.len();
        self.ring_buffer[sample_position % ring_len] = sample;
        let half = self.input.len() / 2;
        while self
            .next_center
            .checked_add(half)
            .is_some_and(|required| required <= sample_count)
        {
            self.process_frame(self.next_center, sample_count)?;
            self.next_center = self
                .next_center
                .checked_add(self.hop)
                .ok_or(DetectBeatOffsetError::SampleCountOverflow)?;
        }
        Ok(())
    }

    fn flush(&mut self, sample_count: usize) -> Result<(), DetectBeatOffsetError> {
        while self.next_center < sample_count {
            self.process_frame(self.next_center, sample_count)?;
            self.next_center = self
                .next_center
                .checked_add(self.hop)
                .ok_or(DetectBeatOffsetError::SampleCountOverflow)?;
        }
        Ok(())
    }

    fn process_frame(
        &mut self,
        center: usize,
        sample_count: usize,
    ) -> Result<(), DetectBeatOffsetError> {
        let half = self.input.len() / 2;
        self.input.fill(0.0);
        let mut frame_sum = 0.0_f64;
        let mut frame_sample_count = 0_usize;
        for index in 0..self.input.len() {
            let source_index = if index < half {
                center.checked_sub(half - index)
            } else {
                center.checked_add(index - half)
            };
            let Some(source_index) = source_index.filter(|position| *position < sample_count)
            else {
                continue;
            };
            if sample_count - source_index > self.ring_buffer.len() {
                return Err(DetectBeatOffsetError::FftFailure);
            }
            let sample = self.ring_buffer[source_index % self.ring_buffer.len()];
            self.input[index] = sample;
            frame_sum += f64::from(sample);
            frame_sample_count += 1;
        }
        let frame_mean = if frame_sample_count > 0 {
            (frame_sum / frame_sample_count as f64) as f32
        } else {
            0.0
        };
        for (sample, window) in self.input.iter_mut().zip(&self.window) {
            *sample = (*sample - frame_mean) * window;
        }
        self.fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .map_err(|_| DetectBeatOffsetError::FftFailure)?;
        for bin in 0..self.output.len() {
            let magnitude = self.output[bin].norm();
            let one_sided_scale = if bin == self.input.len() / 2 {
                1.0
            } else {
                2.0
            };
            let normalized = f64::from(magnitude) * one_sided_scale / self.window_sum.max(1.0);
            self.current_log_magnitude[bin] = normalized.ln_1p() as f32;
        }
        let (band_flux, frame_spectrum, frame_novelty) = accumulate_spectral_flux(
            &self.current_log_magnitude,
            &self.previous_log_magnitude,
            &self.bands_by_bin,
            !self.first,
            0..self.output.len(),
        );
        for band in 0..BAND_COUNT {
            self.band_spectrum_sum[band] += frame_spectrum[band];
            self.band_novelty_sum[band] += frame_novelty[band];
        }
        std::mem::swap(
            &mut self.current_log_magnitude,
            &mut self.previous_log_magnitude,
        );
        self.first = false;
        self.frames.push(OnsetFrame {
            bands: band_flux,
            strength: 0.0,
        });
        Ok(())
    }

    fn finish(
        mut self,
        sample_rate: u32,
        _config: &AnalysisConfig,
    ) -> Result<FluxAnalysis, DetectBeatOffsetError> {
        let mut active_bands = [false; BAND_COUNT];
        let mut band_reliability = [0.0_f64; BAND_COUNT];
        for (band, active) in active_bands.iter_mut().enumerate() {
            let mut values = Vec::new();
            values
                .try_reserve_exact(self.frames.len())
                .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
            values.extend(
                self.frames
                    .iter()
                    .map(|frame| frame.bands[band])
                    .filter(|value| value.is_finite()),
            );
            let maximum = values.iter().copied().fold(0.0_f32, f32::max);
            if values.len() < 2 || maximum <= 0.0 {
                continue;
            }
            let background = selected_quantile(&mut values, 0.50)
                .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?;
            values.retain(|value| *value > background);
            if values.len() < 2 {
                continue;
            }
            let upper = selected_quantile(&mut values, 0.95)
                .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?;
            let scale = (upper - background).max(upper * 0.08);
            if !scale.is_finite() || scale <= 0.0 {
                continue;
            }
            let contrast = ((upper - background) / upper.max(1.0e-20)).clamp(0.0, 1.0);
            let transient_ratio =
                self.band_novelty_sum[band] / self.band_spectrum_sum[band].max(1.0e-20);
            let total_spectrum = self.band_spectrum_sum.iter().sum::<f64>().max(1.0e-20);
            let signal_ratio = self.band_novelty_sum[band] / total_spectrum;
            let reliability = (f64::from(contrast)
                * (transient_ratio / 0.05).clamp(0.0, 1.0)
                * (signal_ratio / 2.5e-4).clamp(0.0, 1.0)) as f32;
            if reliability < 0.08 {
                continue;
            }
            *active = true;
            band_reliability[band] = f64::from(reliability);
            for frame in &mut self.frames {
                frame.bands[band] =
                    ((frame.bands[band] - background).max(0.0) / scale).clamp(0.0, 4.0);
            }
        }
        let active_weight: f64 = BAND_WEIGHTS
            .iter()
            .enumerate()
            .filter(|(index, _)| active_bands[*index])
            .map(|(index, weight)| *weight * band_reliability[index])
            .sum();
        if active_weight == 0.0 {
            return Err(DetectBeatOffsetError::BeatOffsetNotFound);
        }
        for frame in &mut self.frames {
            frame.strength = (frame
                .bands
                .iter()
                .zip(BAND_WEIGHTS)
                .enumerate()
                .filter(|(index, _)| active_bands[*index])
                .map(|(index, (value, weight))| {
                    f64::from(*value) * weight * band_reliability[index]
                })
                .sum::<f64>()
                / active_weight) as f32;
        }
        let events = extract_onset_events(&self.frames, self.hop, sample_rate, &active_bands)?;
        Ok(FluxAnalysis {
            hop: self.hop,
            frames: self.frames,
            events,
            active_bands,
            band_reliability,
        })
    }
}

impl LowFrequencyEnvelope {
    fn new(sample_rate: u32) -> Result<Self, DetectBeatOffsetError> {
        let tick_samples = (sample_rate / 1_000).max(1) as usize;
        let prefix_energy = filled_vec(1, 0.0_f64)?;
        let high_pass_alpha = (-std::f64::consts::TAU * 30.0 / f64::from(sample_rate)).exp();
        let low_pass_alpha = (-std::f64::consts::TAU * 180.0 / f64::from(sample_rate)).exp();
        Ok(Self {
            prefix_energy,
            tick_samples,
            sample_count: 0,
            energy_reference: 0.0,
            previous_input: 0.0,
            high_pass_state: 0.0,
            low_pass_state: 0.0,
            high_pass_alpha,
            low_pass_alpha,
            bucket_energy: 0.0,
            bucket_len: 0,
            total_filtered_energy: 0.0,
        })
    }

    fn push(&mut self, sample: f32) {
        let input = f64::from(finite_sample(sample));
        self.high_pass_state =
            self.high_pass_alpha * (self.high_pass_state + input - self.previous_input);
        self.previous_input = input;
        self.low_pass_state = (1.0 - self.low_pass_alpha) * self.high_pass_state
            + self.low_pass_alpha * self.low_pass_state;
        let filtered_energy = self.low_pass_state * self.low_pass_state;
        self.bucket_energy += filtered_energy;
        self.total_filtered_energy += filtered_energy;
        self.bucket_len += 1;
        self.sample_count += 1;
        if self.bucket_len == self.tick_samples {
            let mean = self.bucket_energy / self.bucket_len as f64;
            self.prefix_energy
                .push(self.prefix_energy.last().copied().unwrap_or(0.0) + mean);
            self.bucket_energy = 0.0;
            self.bucket_len = 0;
        }
    }

    fn finish(mut self) -> Self {
        if self.bucket_len > 0 {
            let mean = self.bucket_energy / self.bucket_len as f64;
            let fraction = self.bucket_len as f64 / self.tick_samples as f64;
            self.prefix_energy
                .push(self.prefix_energy.last().copied().unwrap_or(0.0) + mean * fraction);
            self.bucket_energy = 0.0;
            self.bucket_len = 0;
        }
        self.energy_reference = self.total_filtered_energy / self.sample_count.max(1) as f64;
        self
    }

    fn integral_at(&self, sample_position: f64) -> f64 {
        let tick_position =
            sample_position.clamp(0.0, self.sample_count as f64) / self.tick_samples as f64;
        let index = tick_position.floor() as usize;
        let mut fraction = tick_position - index as f64;
        let Some(current) = self.prefix_energy.get(index).copied() else {
            return self.prefix_energy.last().copied().unwrap_or(0.0);
        };
        let Some(next) = self.prefix_energy.get(index + 1).copied() else {
            return current;
        };
        if index + 1 == self.prefix_energy.len() - 1
            && !self.sample_count.is_multiple_of(self.tick_samples)
        {
            let last_bucket_fraction =
                (self.sample_count % self.tick_samples) as f64 / self.tick_samples as f64;
            fraction = (fraction / last_bucket_fraction).clamp(0.0, 1.0);
        }
        current + fraction * (next - current)
    }

    fn mean_energy(&self, start: f64, end: f64) -> Option<f64> {
        let start = start.clamp(0.0, self.sample_count as f64);
        let end = end.clamp(0.0, self.sample_count as f64);
        let duration = end - start;
        (duration > 0.0).then(|| {
            (self.integral_at(end) - self.integral_at(start)).max(0.0)
                / (duration / self.tick_samples as f64)
        })
    }
}

fn accumulate_spectral_flux<I>(
    current: &[f32],
    previous: &[f32],
    bands_by_bin: &[Option<usize>],
    compare_previous: bool,
    bins: I,
) -> ([f32; BAND_COUNT], [f64; BAND_COUNT], [f64; BAND_COUNT])
where
    I: IntoIterator<Item = usize>,
{
    let mut band_flux = [0.0_f32; BAND_COUNT];
    let mut band_spectrum = [0.0_f64; BAND_COUNT];
    let mut band_novelty = [0.0_f64; BAND_COUNT];
    for bin in bins {
        let Some(band) = bands_by_bin[bin] else {
            continue;
        };
        let magnitude = current[bin];
        band_spectrum[band] += f64::from(magnitude);
        if !compare_previous {
            continue;
        }
        let lower = previous[bin.saturating_sub(1)];
        let upper = previous[(bin + 1).min(previous.len() - 1)];
        let local_maximum = previous[bin].max(lower).max(upper);
        let novelty = (magnitude - local_maximum).max(0.0);
        band_flux[band] += novelty;
        band_novelty[band] += f64::from(novelty);
    }
    (band_flux, band_spectrum, band_novelty)
}

fn selected_quantile(values: &mut [f32], quantile: f64) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let index = ((values.len() - 1) as f64 * quantile.clamp(0.0, 1.0)).round() as usize;
    values.select_nth_unstable_by(index, f32::total_cmp);
    Some(values[index])
}

fn extract_onset_events(
    frames: &[OnsetFrame],
    hop: usize,
    sample_rate: u32,
    active_bands: &[bool; BAND_COUNT],
) -> Result<Vec<OnsetEvent>, DetectBeatOffsetError> {
    if frames.len() < 3 {
        return Ok(Vec::new());
    }
    let mut prefix = Vec::new();
    let prefix_len = frames
        .len()
        .checked_add(1)
        .ok_or(DetectBeatOffsetError::SampleCountOverflow)?;
    prefix
        .try_reserve_exact(prefix_len)
        .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
    prefix.push(0.0_f64);
    for frame in frames {
        prefix.push(prefix.last().copied().unwrap_or(0.0) + f64::from(frame.strength));
    }
    let background_radius = (0.1 * f64::from(sample_rate) / hop as f64).round().max(1.0) as usize;
    let excluded_radius = (0.01 * f64::from(sample_rate) / hop as f64)
        .round()
        .max(1.0) as usize;
    let minimum_separation = (f64::from(sample_rate) * 0.03 / hop as f64)
        .round()
        .max(1.0) as usize;
    let active_count = active_bands.iter().filter(|active| **active).count().max(1) as f32;
    let mut events: Vec<OnsetEvent> = Vec::new();
    events
        .try_reserve_exact(frames.len().div_ceil(minimum_separation))
        .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
    for index in 1..frames.len() - 1 {
        let strength = frames[index].strength;
        if strength < frames[index - 1].strength || strength <= frames[index + 1].strength {
            continue;
        }
        let left = index.saturating_sub(background_radius);
        let right = (index + background_radius + 1).min(frames.len());
        let inner_left = index.saturating_sub(excluded_radius);
        let inner_right = (index + excluded_radius + 1).min(frames.len());
        let outer_sum = prefix[right] - prefix[left];
        let inner_sum = prefix[inner_right] - prefix[inner_left];
        let outer_count = right - left;
        let inner_count = inner_right - inner_left;
        let background = ((outer_sum - inner_sum).max(0.0)
            / outer_count.saturating_sub(inner_count).max(1) as f64)
            as f32;
        if strength < (0.25_f32).max(background * 2.0) {
            continue;
        }
        let bands = frames[index].bands;
        let agreeing_bands = bands
            .iter()
            .zip(active_bands)
            .filter(|(value, active)| **active && **value >= 0.2)
            .count() as f32;
        let reliability = (0.25 + 0.75 * agreeing_bands / active_count).clamp(0.25, 1.0);
        let left_strength = f64::from(frames[index - 1].strength);
        let center_strength = f64::from(strength);
        let right_strength = f64::from(frames[index + 1].strength);
        let curvature = left_strength - 2.0 * center_strength + right_strength;
        let displacement = if curvature < -1.0e-12 {
            (0.5 * (left_strength - right_strength) / curvature).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let event = OnsetEvent {
            sample: (index as f64 + displacement) * hop as f64,
            bands,
            strength: strength.min(2.5),
            reliability,
        };
        if let Some(previous) = events.last_mut() {
            let separation = (event.sample - previous.sample).max(0.0) / hop as f64;
            if separation < minimum_separation as f64 {
                if event.strength * event.reliability > previous.strength * previous.reliability {
                    *previous = event;
                }
                continue;
            }
        }
        events.push(event);
    }
    Ok(events)
}

fn fold_evidence(
    flux: &FluxAnalysis,
    audio_frames: usize,
    sample_rate: u32,
    period: f64,
    config: &AnalysisConfig,
) -> Option<FoldedEvidence> {
    let desired_bins = (period / (f64::from(sample_rate) * config.hop_seconds))
        .ceil()
        .max(128.0) as usize;
    let bins = desired_bins.min(config.maximum_histogram_bins);
    let section_count = ((audio_frames as f64 / period / 4.0).floor() as usize)
        .clamp(1, 8)
        .min((audio_frames / 2).max(1));
    let mut combined = vec![0.0_f64; bins];
    let mut bands: [Vec<f64>; BAND_COUNT] = std::array::from_fn(|_| vec![0.0; bins]);
    let mut sections: Vec<Vec<f64>> = (0..section_count).map(|_| vec![0.0; bins]).collect();
    let mut section_events = vec![0_usize; section_count];
    let mut section_weight_totals = vec![0.0_f64; section_count];
    let mut section_dense_totals = vec![0.0_f64; section_count];
    let mut active_weight: f64 = 0.0;
    for (band, active) in flux.active_bands.iter().enumerate() {
        if *active {
            active_weight += BAND_WEIGHTS[band] * flux.band_reliability[band];
        }
    }
    let section_span = audio_frames as f64 / section_count as f64;
    for event in &flux.events {
        let section = ((event.sample / section_span).floor() as usize).min(section_count - 1);
        section_events[section] += 1;
        section_weight_totals[section] += f64::from(event.strength * event.reliability);
    }
    for (frame_index, frame) in flux.frames.iter().enumerate() {
        let frame_sample = frame_index.saturating_mul(flux.hop) as f64;
        let section = ((frame_sample / section_span).floor() as usize).min(section_count - 1);
        section_dense_totals[section] += f64::from(frame.strength.max(0.0));
    }
    let section_weights: Vec<f64> = section_events
        .iter()
        .map(|count| {
            if *count < 2 {
                0.0
            } else {
                (*count as f64 / 8.0).sqrt().min(1.0)
            }
        })
        .collect();
    for event in &flux.events {
        let phase = event.sample.rem_euclid(period);
        let section = ((event.sample / section_span).floor() as usize).min(section_count - 1);
        if section_weight_totals[section] <= 0.0 {
            continue;
        }
        let value = f64::from(event.strength * event.reliability) / section_weight_totals[section]
            * section_weights[section]
            * 0.5;
        add_interpolated(&mut combined, phase, period, value);
        for band in 0..BAND_COUNT {
            if flux.active_bands[band] {
                add_interpolated(
                    &mut bands[band],
                    phase,
                    period,
                    value
                        * f64::from(event.bands[band])
                        * BAND_WEIGHTS[band]
                        * flux.band_reliability[band]
                        / active_weight,
                );
            }
        }
        add_interpolated(&mut sections[section], phase, period, value);
    }
    for (frame_index, frame) in flux.frames.iter().enumerate() {
        let frame_sample = frame_index.saturating_mul(flux.hop) as f64;
        let phase = frame_sample.rem_euclid(period);
        let section = ((frame_sample / section_span).floor() as usize).min(section_count - 1);
        let total = section_dense_totals[section];
        if total <= 0.0 || section_weights[section] <= 0.0 {
            continue;
        }
        let value = f64::from(frame.strength.max(0.0)) / total * section_weights[section] * 0.5;
        add_interpolated(&mut combined, phase, period, value);
        add_interpolated(&mut sections[section], phase, period, value);
        for band in 0..BAND_COUNT {
            if flux.active_bands[band] {
                add_interpolated(
                    &mut bands[band],
                    phase,
                    period,
                    value
                        * f64::from(frame.bands[band])
                        * BAND_WEIGHTS[band]
                        * flux.band_reliability[band]
                        / active_weight,
                );
            }
        }
    }
    Some(FoldedEvidence {
        combined,
        bands,
        sections,
        section_events,
        duration_samples: audio_frames as f64,
    })
}

fn add_interpolated(histogram: &mut [f64], phase: f64, period: f64, value: f64) {
    if histogram.is_empty() || value <= 0.0 || !value.is_finite() {
        return;
    }
    let position = phase.rem_euclid(period) / period * histogram.len() as f64;
    let left = position.floor() as usize % histogram.len();
    let fraction = position - position.floor();
    let right = (left + 1) % histogram.len();
    histogram[left] += value * (1.0 - fraction);
    histogram[right] += value * fraction;
}

fn gaussian_kernel(
    bins: usize,
    sample_rate: u32,
    period: f64,
    config: &AnalysisConfig,
) -> Vec<f64> {
    if bins == 0 {
        return Vec::new();
    }
    let bin_width = period / bins as f64;
    let radius = ((f64::from(sample_rate) * config.gaussian_radius_seconds / bin_width).ceil()
        as usize)
        .min(bins / 2);
    let sigma = (f64::from(sample_rate) * config.gaussian_sigma_seconds / bin_width).max(0.5);
    let mut kernel: Vec<f64> = (-(radius as isize)..=(radius as isize))
        .map(|distance| (-0.5 * (distance as f64 / sigma).powi(2)).exp())
        .collect();
    let sum: f64 = kernel.iter().sum();
    for weight in &mut kernel {
        *weight /= sum;
    }
    kernel
}

fn smooth_circular_with_kernel(histogram: &[f64], kernel: &[f64]) -> Vec<f64> {
    let bins = histogram.len();
    if bins == 0 {
        return Vec::new();
    }
    let radius = kernel.len() / 2;
    let mut smoothed = vec![0.0; bins];
    for (index, output) in smoothed.iter_mut().enumerate() {
        for (kernel_index, weight) in kernel.iter().enumerate() {
            let distance = kernel_index as isize - radius as isize;
            let source = (index as isize + distance).rem_euclid(bins as isize) as usize;
            *output += histogram[source] * weight;
        }
    }
    smoothed
}

fn find_candidate_phases(histogram: &[f64], sample_rate: u32, period: f64) -> Vec<f64> {
    if histogram.len() < 3 || !period.is_finite() || period <= 0.0 {
        return Vec::new();
    }
    let mut peaks: Vec<(usize, f64)> = (0..histogram.len())
        .filter_map(|index| {
            let left = histogram[(index + histogram.len() - 1) % histogram.len()];
            let right = histogram[(index + 1) % histogram.len()];
            (histogram[index] >= left && histogram[index] >= right)
                .then_some((index, histogram[index]))
        })
        .collect();
    if peaks.is_empty() {
        if let Some((index, value)) = histogram
            .iter()
            .copied()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(&right.1))
        {
            peaks.push((index, value));
        }
    }
    peaks.sort_by(|left, right| right.1.total_cmp(&left.1));
    let strongest_peak = peaks.first().map_or(0.0, |peak| peak.1);
    let minimum_distance = f64::from(sample_rate) * 0.02;
    let mut selected = Vec::new();
    for (index, value) in peaks.iter().take(8) {
        if *value < strongest_peak * 0.25 {
            continue;
        }
        let left = histogram[(*index + histogram.len() - 1) % histogram.len()];
        let center = histogram[*index];
        let right = histogram[(*index + 1) % histogram.len()];
        let denominator = left - 2.0 * center + right;
        let displacement = if denominator.abs() > 1.0e-12 {
            (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let phase =
            ((*index as f64 + displacement) / histogram.len() as f64 * period).rem_euclid(period);
        if selected
            .iter()
            .all(|other| circular_distance(*other, phase, period) > minimum_distance)
        {
            selected.push(phase);
        }
    }
    for (index, value) in peaks.iter().take(4) {
        if selected.len() >= MAX_CANDIDATES || *value < strongest_peak * 0.25 {
            break;
        }
        let phase = *index as f64 / histogram.len() as f64 * period;
        for subdivision in SUBDIVISIONS {
            if selected.len() >= MAX_CANDIDATES {
                break;
            }
            let candidate_phase = (phase + period * subdivision).rem_euclid(period);
            if selected
                .iter()
                .all(|other| circular_distance(*other, candidate_phase, period) > minimum_distance)
            {
                selected.push(candidate_phase);
            }
        }
    }
    selected
}

fn evaluate_candidate(phase: f64, evidence: &CandidateEvidence<'_>) -> Candidate {
    let bin_position = phase / evidence.period * evidence.smoothed.len() as f64;
    let bin = bin_position.round() as usize % evidence.smoothed.len();
    let peak = interpolate_circular(evidence.smoothed, bin_position);
    let prominence = if peak > 0.0 {
        ((peak - evidence.median_hist).max(0.0) / peak).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut agreement_sum = 0.0;
    let mut agreement_weight = 0.0;
    for (band, band_weight) in BAND_WEIGHTS.iter().enumerate() {
        if !evidence.flux.active_bands[band] {
            continue;
        }
        let values = &evidence.smoothed_bands[band];
        let local_radius = (f64::from(evidence.sample_rate) * 0.01 / evidence.period
            * values.len() as f64)
            .ceil() as usize;
        let mut local = 0.0_f64;
        for distance in 0..=local_radius {
            let left = (bin + values.len() - distance % values.len()) % values.len();
            let right = (bin + distance) % values.len();
            local = local.max(values[left]).max(values[right]);
        }
        let band_max = evidence.band_maximum[band];
        if band_max > 0.0 {
            let weight = *band_weight * evidence.flux.band_reliability[band];
            agreement_sum += (local / band_max).clamp(0.0, 1.0) * weight;
            agreement_weight += weight;
        }
    }
    let band_agreement = if agreement_weight > 0.0 {
        agreement_sum / agreement_weight
    } else {
        0.0
    };
    let (support, active_beats, onset_reliability) = candidate_support(
        evidence.flux,
        evidence.folded.duration_samples,
        phase,
        evidence.period,
        evidence.sample_rate,
    );
    let bass = low_frequency_attack_support(
        evidence.bass,
        evidence.folded.duration_samples,
        phase,
        evidence.period,
        evidence.sample_rate,
    );
    let coverage = if active_beats > 0 {
        (support as f64 / active_beats as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let evidence_amount = 1.0 - (-(support as f64) / 12.0).exp();
    let consistency = phase_consistency(
        phase,
        evidence.section_offsets,
        evidence.period,
        evidence.sample_rate,
    );
    let normalized_peak = if evidence.max_hist > 0.0 {
        peak / evidence.max_hist
    } else {
        0.0
    };
    let background = if peak > 0.0 {
        ((peak - evidence.median_hist).max(0.0) / peak).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let base_score = 0.32 * normalized_peak
        + 0.17 * prominence
        + 0.13 * band_agreement
        + 0.14 * coverage
        + 0.10 * consistency
        + 0.08 * f64::from(onset_reliability)
        + 0.06 * evidence_amount;
    let score = candidate_score(base_score, bass.strength, bass.reliability);
    Candidate {
        phase,
        score,
        support,
        coverage,
        evidence_amount,
        onset_reliability: f64::from(onset_reliability),
        band_agreement,
        prominence: background,
        consistency,
        refinement_dispersion: 0.0,
        refinement_support: 0,
    }
}

fn candidate_score(base_score: f64, bass_strength: f64, bass_reliability: f64) -> f64 {
    let base_score = base_score.clamp(0.0, 1.0);
    let reinforcement = 0.25
        * bass_strength.clamp(0.0, 1.0)
        * bass_reliability.clamp(0.0, 1.0)
        * (1.0 - base_score);
    (base_score + reinforcement).clamp(base_score, 1.0)
}

fn interpolate_circular(values: &[f64], position: f64) -> f64 {
    if values.is_empty() || !position.is_finite() {
        return 0.0;
    }
    let wrapped = position.rem_euclid(values.len() as f64);
    let left = wrapped.floor() as usize;
    let fraction = wrapped - left as f64;
    let right = (left + 1) % values.len();
    values[left] * (1.0 - fraction) + values[right] * fraction
}

fn low_frequency_attack_support(
    envelope: &LowFrequencyEnvelope,
    duration_samples: f64,
    phase: f64,
    period: f64,
    sample_rate: u32,
) -> BassEvidence {
    let radius = f64::from(sample_rate) * 0.015;
    let beat_count = (duration_samples / period).ceil() as usize;
    let mut total_strength = 0.0;
    let mut supported_beats = 0_usize;
    let mut first_supported = f64::INFINITY;
    let mut last_supported = f64::NEG_INFINITY;
    for beat in 0..beat_count {
        let predicted = beat as f64 * period + phase;
        if predicted >= duration_samples {
            break;
        }
        let before = envelope
            .mean_energy(predicted - radius, predicted)
            .unwrap_or(0.0);
        let after = envelope
            .mean_energy(predicted, predicted + radius)
            .unwrap_or(0.0);
        let background = before.max(after).max(1.0e-24);
        let relative_attack = ((after - before).max(0.0) / background).clamp(0.0, 1.0);
        let absolute_activity = after / (after + envelope.energy_reference.max(1.0e-24));
        let strength = relative_attack * absolute_activity;
        if strength > 0.02 {
            total_strength += strength;
            supported_beats += 1;
            first_supported = first_supported.min(predicted);
            last_supported = last_supported.max(predicted);
        }
    }
    if supported_beats == 0 || beat_count == 0 {
        return BassEvidence::default();
    }
    let coverage = if supported_beats > 1 {
        ((last_supported - first_supported) / duration_samples.max(1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let reliability = (supported_beats as f64 / beat_count as f64)
        * (supported_beats as f64 / 8.0).clamp(0.0, 1.0)
        * coverage;
    BassEvidence {
        strength: (total_strength / supported_beats as f64).clamp(0.0, 1.0),
        reliability: reliability.clamp(0.0, 1.0),
    }
}

fn candidate_support(
    flux: &FluxAnalysis,
    duration_samples: f64,
    phase: f64,
    period: f64,
    sample_rate: u32,
) -> (usize, usize, f32) {
    if !duration_samples.is_finite() || !period.is_finite() || period <= 0.0 {
        return (0, 0, 0.0);
    }
    let support_radius = f64::from(sample_rate) * 0.03;
    let mut reliability_sum = 0.0_f64;
    let mut support = 0_usize;
    let mut active = 0_usize;
    let mut last_active_beat: Option<f64> = None;
    let mut last_supported_beat: Option<f64> = None;
    for event in &flux.events {
        if event.strength * event.reliability < 0.25 {
            continue;
        }
        let beat = ((event.sample - phase) / period).round();
        if !beat.is_finite() || phase + beat * period >= duration_samples {
            continue;
        }
        let predicted = phase + beat * period;
        if last_active_beat != Some(beat) {
            active += 1;
            last_active_beat = Some(beat);
        }
        if (event.sample - predicted).abs() <= support_radius && last_supported_beat != Some(beat) {
            support += 1;
            reliability_sum += f64::from(event.reliability);
            last_supported_beat = Some(beat);
        }
    }
    let reliability = if support > 0 {
        (reliability_sum / support as f64) as f32
    } else {
        0.0
    };
    (support, active, reliability)
}

fn refine_tempo_period(
    events: &[OnsetEvent],
    sample_rate: u32,
    duration_samples: usize,
    supplied_bpm: f64,
    maximum_deviation_bpm: f64,
) -> Result<Option<f64>, DetectBeatOffsetError> {
    if maximum_deviation_bpm <= 0.0 || events.len() < 8 || duration_samples == 0 {
        return Ok(None);
    }
    let sample_rate = f64::from(sample_rate);
    let first = events
        .first()
        .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?;
    let last = events
        .last()
        .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?;
    let observed_span_samples = last.sample - first.sample;
    let observed_span_seconds = observed_span_samples / sample_rate;
    if !observed_span_seconds.is_finite()
        || observed_span_seconds <= 0.0
        || observed_span_seconds * supplied_bpm / 60.0 < 8.0
    {
        return Ok(None);
    }

    let duration_samples = duration_samples as f64;
    let mut weights = filled_vec(events.len(), 0.0_f64)?;
    let mut section_totals = [0.0_f64; 8];
    let mut section_counts = [0_usize; 8];
    let section_span = duration_samples / section_totals.len() as f64;
    for (index, event) in events.iter().enumerate() {
        let section = ((event.sample / section_span).floor() as usize).min(7);
        let strength = f64::from(event.strength);
        let reliability = f64::from(event.reliability);
        let weight = if event.sample.is_finite()
            && strength.is_finite()
            && reliability.is_finite()
            && strength > 0.0
            && reliability > 0.0
        {
            (strength * reliability).max(0.0)
        } else {
            0.0
        };
        weights[index] = weight;
        section_totals[section] += weight;
        section_counts[section] += usize::from(weight > 0.0);
    }
    let maximum_section_count = section_counts.iter().copied().max().unwrap_or(0).max(1);
    for (index, event) in events.iter().enumerate() {
        let section = ((event.sample / section_span).floor() as usize).min(7);
        let count = section_counts[section];
        if count == 0 || section_totals[section] <= 0.0 {
            weights[index] = 0.0;
        } else {
            weights[index] = weights[index] / section_totals[section]
                * (count as f64 / maximum_section_count as f64).sqrt();
        }
    }
    if weights.iter().sum::<f64>() <= 0.0 {
        return Ok(None);
    }

    let minimum_bpm = (supplied_bpm - maximum_deviation_bpm).max(20.0);
    let maximum_bpm = (supplied_bpm + maximum_deviation_bpm).min(300.0);
    if minimum_bpm >= maximum_bpm {
        return Ok(None);
    }
    let coarse_step = 30.0 / observed_span_seconds;
    let interval_count = ((maximum_bpm - minimum_bpm) / coarse_step).ceil().max(1.0) as usize;
    let mut seeds = Vec::new();
    seeds
        .try_reserve_exact(3)
        .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
    for index in 0..=interval_count {
        let bpm = minimum_bpm + (maximum_bpm - minimum_bpm) * index as f64 / interval_count as f64;
        let period = sample_rate * 60.0 / bpm;
        let score = tempo_concentration(events, &weights, period).unwrap_or(0.0);
        retain_tempo_seed(&mut seeds, bpm, score, coarse_step * 0.75);
    }
    retain_tempo_seed(
        &mut seeds,
        supplied_bpm.clamp(minimum_bpm, maximum_bpm),
        tempo_concentration(events, &weights, sample_rate * 60.0 / supplied_bpm).unwrap_or(0.0),
        coarse_step * 0.75,
    );
    if seeds.is_empty() {
        return Ok(None);
    }

    let target_step = (supplied_bpm * 0.002 / observed_span_seconds).max(f64::MIN_POSITIVE);
    let mut refined_seeds = Vec::new();
    refined_seeds
        .try_reserve_exact(seeds.len())
        .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
    for (mut bpm, _) in seeds {
        let mut step = coarse_step;
        while step > target_step {
            let next_step = step / 8.0;
            let low = (bpm - step).max(minimum_bpm);
            let high = (bpm + step).min(maximum_bpm);
            let refinements = ((high - low) / next_step).ceil().max(1.0) as usize;
            let mut best = bpm;
            let mut best_score =
                tempo_concentration(events, &weights, sample_rate * 60.0 / bpm).unwrap_or(0.0);
            for index in 0..=refinements {
                let candidate = low + (high - low) * index as f64 / refinements as f64;
                let score = tempo_concentration(events, &weights, sample_rate * 60.0 / candidate)
                    .unwrap_or(0.0);
                if score > best_score {
                    best = candidate;
                    best_score = score;
                }
            }
            bpm = best;
            step = next_step;
        }
        refined_seeds.push(bpm);
    }

    let baseline_period = sample_rate * 60.0 / supplied_bpm;
    let Some((baseline_phase, _)) = phase_concentration(events, &weights, baseline_period) else {
        return Ok(None);
    };
    let Some(baseline_mad) = period_alignment_mad(events, &weights, baseline_period)? else {
        return Ok(None);
    };
    let loss_delta = (sample_rate * 0.01)
        .max(baseline_mad * 1.4826 * 1.345)
        .min(baseline_period * 0.10);
    let baseline_objective = huber_grid_objective(
        events,
        &weights,
        baseline_period,
        baseline_phase,
        loss_delta,
    );
    let baseline_error = (2.0 * baseline_objective).sqrt();
    let mut best_fit: Option<TempoGridFit> = None;
    for bpm in refined_seeds {
        let initial_period = sample_rate * 60.0 / bpm;
        let Some((phase, concentration)) = phase_concentration(events, &weights, initial_period)
        else {
            continue;
        };
        let concentration =
            tempo_concentration(events, &weights, initial_period).unwrap_or(concentration);
        let Some(mut fit) = robust_grid_fit(
            events,
            &weights,
            initial_period,
            phase,
            concentration,
            TempoFitContext {
                duration_samples,
                sample_rate,
                loss_delta,
            },
        )?
        else {
            continue;
        };
        let fitted_bpm = sample_rate * 60.0 / fit.period;
        if !fitted_bpm.is_finite()
            || !(20.0..=300.0).contains(&fitted_bpm)
            || (fitted_bpm - supplied_bpm).abs() > maximum_deviation_bpm + 1.0e-9
        {
            continue;
        }
        fit.coverage = fit.coverage.clamp(0.0, 1.0);
        if !tempo_fit_is_valid(&fit) {
            continue;
        }
        let replace = best_fit.is_none_or(|current| {
            fit.objective < current.objective
                || (fit.objective == current.objective
                    && (fit.concentration > current.concentration
                        || (fit.concentration == current.concentration
                            && (sample_rate * 60.0 / fit.period - supplied_bpm).abs()
                                < (sample_rate * 60.0 / current.period - supplied_bpm).abs())))
        });
        if replace {
            best_fit = Some(fit);
        }
    }
    let Some(best_fit) = best_fit else {
        return Ok(None);
    };
    let fitted_bpm = sample_rate * 60.0 / best_fit.period;
    let fit_error = (2.0 * best_fit.objective).sqrt();
    let improvement = baseline_error - fit_error;
    let required_improvement = (sample_rate * 0.001).max(baseline_error * 0.10);
    if improvement < required_improvement || (fitted_bpm - supplied_bpm).abs() <= 1.0e-9 {
        return Ok(None);
    }
    Ok(Some(best_fit.period))
}

fn tempo_fit_is_valid(fit: &TempoGridFit) -> bool {
    fit.period.is_finite()
        && fit.period > 0.0
        && fit.support >= 8
        && fit.inlier_weight_fraction >= 0.35
        && fit.coverage >= 0.35
        && fit.temporal_sections >= 3
        && fit.objective.is_finite()
}

fn retain_tempo_seed(seeds: &mut Vec<(f64, f64)>, bpm: f64, score: f64, spacing: f64) {
    if !bpm.is_finite() || !score.is_finite() {
        return;
    }
    if let Some(index) = seeds
        .iter()
        .position(|(existing, _)| (existing - bpm).abs() <= spacing)
    {
        if score > seeds[index].1 {
            seeds[index] = (bpm, score);
        }
    } else if seeds.len() < 3 {
        seeds.push((bpm, score));
    } else if let Some(worst) = seeds
        .iter()
        .enumerate()
        .min_by(|left, right| left.1 .1.total_cmp(&right.1 .1))
        .map(|(index, _)| index)
    {
        if score > seeds[worst].1 {
            seeds[worst] = (bpm, score);
        }
    }
    seeds.sort_by(|left, right| right.1.total_cmp(&left.1));
}

fn phase_concentration(events: &[OnsetEvent], weights: &[f64], period: f64) -> Option<(f64, f64)> {
    if !period.is_finite() || period <= 0.0 || events.len() != weights.len() {
        return None;
    }
    let mut real = 0.0_f64;
    let mut imaginary = 0.0_f64;
    let mut total = 0.0_f64;
    for (event, weight) in events.iter().zip(weights) {
        if *weight <= 0.0 || !weight.is_finite() || !event.sample.is_finite() {
            continue;
        }
        let angle = event.sample.rem_euclid(period) / period * std::f64::consts::TAU;
        real += weight * angle.cos();
        imaginary += weight * angle.sin();
        total += weight;
    }
    if total <= 0.0 {
        return None;
    }
    let phase =
        imaginary.atan2(real).rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU * period;
    Some((phase, (real.hypot(imaginary) / total).clamp(0.0, 1.0)))
}

fn tempo_concentration(events: &[OnsetEvent], weights: &[f64], period: f64) -> Option<f64> {
    if !period.is_finite() || period <= 0.0 || events.len() != weights.len() {
        return None;
    }
    let mut real = [0.0_f64; 4];
    let mut imaginary = [0.0_f64; 4];
    let mut total = 0.0_f64;
    for (event, weight) in events.iter().zip(weights) {
        if *weight <= 0.0 || !weight.is_finite() || !event.sample.is_finite() {
            continue;
        }
        let angle = event.sample.rem_euclid(period) / period * std::f64::consts::TAU;
        let (sine, cosine) = angle.sin_cos();
        let mut harmonic_cosine = cosine;
        let mut harmonic_sine = sine;
        for harmonic in 0..4 {
            real[harmonic] += weight * harmonic_cosine;
            imaginary[harmonic] += weight * harmonic_sine;
            (harmonic_cosine, harmonic_sine) = (
                harmonic_cosine * cosine - harmonic_sine * sine,
                harmonic_sine * cosine + harmonic_cosine * sine,
            );
        }
        total += weight;
    }
    if total <= 0.0 {
        return None;
    }
    real.into_iter()
        .zip(imaginary)
        .map(|(real, imaginary)| (real.hypot(imaginary) / total).clamp(0.0, 1.0))
        .max_by(f64::total_cmp)
}

fn period_alignment_mad(
    events: &[OnsetEvent],
    weights: &[f64],
    period: f64,
) -> Result<Option<f64>, DetectBeatOffsetError> {
    let Some((phase, _)) = phase_concentration(events, weights, period) else {
        return Ok(None);
    };
    let mut residuals = Vec::new();
    residuals
        .try_reserve_exact(events.len())
        .map_err(|_| DetectBeatOffsetError::AllocationFailed)?;
    for (event, weight) in events.iter().zip(weights) {
        if *weight > 0.0 {
            residuals.push(wrap_signed(event.sample - phase, period).abs());
        }
    }
    Ok(median(residuals))
}

fn huber_grid_objective(
    events: &[OnsetEvent],
    weights: &[f64],
    period: f64,
    phase: f64,
    delta: f64,
) -> f64 {
    if events.len() != weights.len()
        || !period.is_finite()
        || period <= 0.0
        || !phase.is_finite()
        || !delta.is_finite()
        || delta <= 0.0
    {
        return f64::INFINITY;
    }
    let mut weighted_loss = 0.0_f64;
    let mut total_weight = 0.0_f64;
    for (event, weight) in events.iter().zip(weights) {
        if *weight <= 0.0 || !weight.is_finite() || !event.sample.is_finite() {
            continue;
        }
        let residual = wrap_signed(event.sample - phase, period).abs();
        let loss = if residual <= delta {
            0.5 * residual * residual
        } else {
            delta * (residual - 0.5 * delta)
        };
        weighted_loss += weight * loss;
        total_weight += weight;
    }
    if total_weight > 0.0 {
        weighted_loss / total_weight
    } else {
        f64::INFINITY
    }
}

fn robust_grid_fit(
    events: &[OnsetEvent],
    base_weights: &[f64],
    mut period: f64,
    mut phase: f64,
    concentration: f64,
    context: TempoFitContext,
) -> Result<Option<TempoGridFit>, DetectBeatOffsetError> {
    let count = events.len();
    if count < 8 || count != base_weights.len() {
        return Ok(None);
    }
    let mut beat_indices = filled_vec(count, 0.0_f64)?;
    let mut residuals = filled_vec(count, 0.0_f64)?;
    let mut absolute_residuals = filled_vec(count, 0.0_f64)?;
    let mut robust_weights = filled_vec(count, 0.0_f64)?;
    let Some(reference_sample) = events
        .iter()
        .zip(base_weights)
        .find(|(event, weight)| event.sample.is_finite() && weight.is_finite() && **weight > 0.0)
        .map(|(event, _)| event.sample)
    else {
        return Ok(None);
    };
    if !context.duration_samples.is_finite()
        || context.duration_samples <= 0.0
        || !context.sample_rate.is_finite()
        || context.sample_rate <= 0.0
        || !context.loss_delta.is_finite()
        || context.loss_delta <= 0.0
    {
        return Ok(None);
    }
    let mut final_cutoff = (context.sample_rate * 0.01).min(period * 0.10);
    for _ in 0..8 {
        let mut valid_residual_count = 0;
        for (index, event) in events.iter().enumerate() {
            if !event.sample.is_finite()
                || !base_weights[index].is_finite()
                || base_weights[index] <= 0.0
            {
                beat_indices[index] = 0.0;
                residuals[index] = 0.0;
                robust_weights[index] = 0.0;
                continue;
            }
            let beat = ((event.sample - phase) / period).round();
            if !beat.is_finite() {
                beat_indices[index] = 0.0;
                residuals[index] = 0.0;
                robust_weights[index] = 0.0;
                continue;
            }
            beat_indices[index] = beat;
            residuals[index] = event.sample - (phase + beat * period);
            absolute_residuals[valid_residual_count] = residuals[index].abs();
            valid_residual_count += 1;
        }
        let scale = (median_slice(&mut absolute_residuals[..valid_residual_count]).unwrap_or(0.0)
            * 1.4826)
            .max(context.sample_rate * 0.003);
        final_cutoff = (scale * 4.685)
            .max(context.sample_rate * 0.01)
            .min(period * 0.10);
        for index in 0..count {
            let magnitude = residuals[index].abs();
            let normalized = magnitude / final_cutoff.max(f64::MIN_POSITIVE);
            let tukey = if normalized < 1.0 {
                (1.0 - normalized * normalized).powi(2)
            } else {
                0.0
            };
            robust_weights[index] = base_weights[index] * tukey;
        }
        let total_weight = robust_weights.iter().sum::<f64>();
        if !total_weight.is_finite() || total_weight <= 0.0 {
            return Ok(None);
        }
        let mut weighted_beat_sum = 0.0_f64;
        let mut weighted_time_sum = 0.0_f64;
        for ((event, beat), weight) in events.iter().zip(&beat_indices).zip(&robust_weights) {
            if *weight > 0.0 {
                weighted_beat_sum += beat * weight;
                weighted_time_sum += (event.sample - reference_sample) * weight;
            }
        }
        let mean_beat = weighted_beat_sum / total_weight;
        let mean_time = weighted_time_sum / total_weight;
        let mut covariance = 0.0_f64;
        let mut beat_variance = 0.0_f64;
        for ((event, beat), weight) in events.iter().zip(&beat_indices).zip(&robust_weights) {
            if *weight <= 0.0 {
                continue;
            }
            let centered_beat = beat - mean_beat;
            let centered_time = (event.sample - reference_sample) - mean_time;
            covariance += weight * centered_beat * centered_time;
            beat_variance += weight * centered_beat * centered_beat;
        }
        if beat_variance <= f64::MIN_POSITIVE {
            return Ok(None);
        }
        let fitted_period = covariance / beat_variance;
        if !fitted_period.is_finite() || fitted_period <= 0.0 {
            return Ok(None);
        }
        let intercept = reference_sample + mean_time - fitted_period * mean_beat;
        if !intercept.is_finite() {
            return Ok(None);
        }
        period = fitted_period;
        phase = intercept.rem_euclid(period);
    }
    let mut accepted = 0_usize;
    let mut total_weight = 0.0_f64;
    let mut inlier_weight = 0.0_f64;
    let mut first_accepted = f64::INFINITY;
    let mut last_accepted = f64::NEG_INFINITY;
    let mut temporal_bins = [false; 8];
    for (event, weight) in events.iter().zip(base_weights) {
        if *weight <= 0.0 || !weight.is_finite() || !event.sample.is_finite() {
            continue;
        }
        total_weight += *weight;
        let beat = ((event.sample - phase) / period).round();
        let residual = event.sample - (phase + beat * period);
        if beat.is_finite() && residual.is_finite() && residual.abs() <= final_cutoff {
            accepted += 1;
            inlier_weight += *weight;
            first_accepted = first_accepted.min(event.sample);
            last_accepted = last_accepted.max(event.sample);
            let section = ((event.sample / context.duration_samples * temporal_bins.len() as f64)
                .floor() as usize)
                .min(temporal_bins.len() - 1);
            temporal_bins[section] = true;
        }
    }
    if accepted == 0 {
        return Ok(None);
    }
    let coverage = ((last_accepted - first_accepted) / context.duration_samples).clamp(0.0, 1.0);
    let objective = huber_grid_objective(events, base_weights, period, phase, context.loss_delta);
    Ok(Some(TempoGridFit {
        period,
        support: accepted,
        coverage,
        objective,
        inlier_weight_fraction: if total_weight > 0.0 {
            inlier_weight / total_weight
        } else {
            0.0
        },
        temporal_sections: temporal_bins.iter().filter(|present| **present).count(),
        concentration,
    }))
}

fn section_offsets(
    folded: &FoldedEvidence,
    sample_rate: u32,
    period: f64,
    config: &AnalysisConfig,
) -> Vec<(f64, f64)> {
    let mut offsets = Vec::new();
    let kernel = gaussian_kernel(
        folded.sections.first().map_or(0, |section| section.len()),
        sample_rate,
        period,
        config,
    );
    for (section, histogram) in folded.sections.iter().enumerate() {
        if folded.section_events[section] < 2 {
            continue;
        }
        let smoothed = smooth_circular_with_kernel(histogram, &kernel);
        let Some((index, peak)) = smoothed
            .iter()
            .copied()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(&right.1))
        else {
            continue;
        };
        let mean = smoothed.iter().sum::<f64>() / smoothed.len() as f64;
        if mean <= 0.0 || peak / mean < 1.35 {
            continue;
        }
        offsets.push((index as f64 / smoothed.len() as f64 * period, peak));
    }
    offsets
}

fn phase_consistency(phase: f64, offsets: &[(f64, f64)], period: f64, sample_rate: u32) -> f64 {
    if offsets.len() < 2 {
        return if offsets.is_empty() { 0.35 } else { 0.5 };
    }
    let mut real = 0.0;
    let mut imaginary = 0.0;
    let mut total_weight = 0.0;
    let tolerance = (f64::from(sample_rate) * 0.02).max(1.0);
    let mut agreement = 0.0;
    for (offset, weight) in offsets {
        let difference = wrap_signed(*offset - phase, period);
        let angle = difference * std::f64::consts::TAU / period;
        real += weight * angle.cos();
        imaginary += weight * angle.sin();
        total_weight += weight;
        agreement += weight * (-difference.abs() / tolerance).exp();
    }
    if total_weight <= 0.0 {
        return 0.35;
    }
    let resultant = (real.hypot(imaginary) / total_weight).clamp(0.0, 1.0);
    let candidate_agreement = (agreement / total_weight).clamp(0.0, 1.0);
    (resultant * candidate_agreement).clamp(0.0, 1.0)
}

fn refine_phase(
    sample_count: usize,
    refinement: &mut PcmRefinement<'_, '_>,
    events: &[OnsetEvent],
    sample_rate: u32,
    period: f64,
    phase: f64,
    config: &AnalysisConfig,
) -> Result<Option<RefinedPhase>, DetectBeatOffsetError> {
    let Some(source) = refinement.source.as_deref_mut() else {
        return Ok(None);
    };
    let search = (f64::from(sample_rate) * config.refinement_seconds).round() as isize;
    let window = (f64::from(sample_rate) * 0.001).round().max(1.0) as usize;
    let beat_count = (sample_count as f64 / period).ceil() as usize;
    let observation_count = beat_count.min(128);
    if observation_count == 0 {
        return Ok(None);
    }
    let mut candidates = Vec::new();
    let search_capacity = (search as usize).saturating_mul(2).saturating_add(1);
    let mut rises = Vec::with_capacity(search_capacity);
    let mut edges = Vec::with_capacity(search_capacity);
    let mut event_cursor = 0_usize;
    for observation in 0..observation_count {
        let beat = if observation_count == 1 {
            0
        } else {
            observation.saturating_mul(beat_count - 1) / (observation_count - 1)
        };
        let predicted = beat as f64 * period + phase;
        if predicted >= sample_count as f64 {
            break;
        }
        while event_cursor < events.len() && events[event_cursor].sample < predicted - search as f64
        {
            event_cursor += 1;
        }
        let matched_onset = events[event_cursor..]
            .iter()
            .take_while(|event| event.sample <= predicted + search as f64)
            .filter(|event| event.reliability >= 0.25)
            .min_by(|left, right| {
                (left.sample - predicted)
                    .abs()
                    .total_cmp(&(right.sample - predicted).abs())
            })
            .copied();
        let Some(matched_onset) = matched_onset else {
            continue;
        };
        let left = ((predicted.round() as isize) - search).max(0) as usize;
        let right = ((predicted.round() as isize) + search)
            .min(sample_count.saturating_sub(1) as isize)
            .max(0) as usize;
        let context_start = left.saturating_sub(window);
        let context_end = right
            .saturating_add(window)
            .saturating_add(1)
            .min(sample_count);
        let requested = context_end.saturating_sub(context_start);
        if requested > refinement.buffer.capacity() {
            return Err(DetectBeatOffsetError::AllocationFailed);
        }
        refinement.buffer.resize(requested, 0.0);
        let source_offset =
            u64::try_from(context_start).map_err(|_| DetectBeatOffsetError::SampleCountOverflow)?;
        let mut received = 0;
        while received < requested {
            let offset = source_offset
                .checked_add(
                    u64::try_from(received)
                        .map_err(|_| DetectBeatOffsetError::SampleCountOverflow)?,
                )
                .ok_or(DetectBeatOffsetError::SampleCountOverflow)?;
            let remaining = requested - received;
            let read = source
                .read_samples(offset, &mut refinement.buffer[received..])
                .map_err(DetectBeatOffsetError::PcmSource)?;
            if read == 0 {
                return Err(DetectBeatOffsetError::UnexpectedPcmEof {
                    offset,
                    expected: requested,
                    received,
                });
            }
            if read > remaining {
                return Err(DetectBeatOffsetError::InvalidPcmRead {
                    requested: remaining,
                    returned: read,
                });
            }
            received += read;
        }
        let Some((position, strength)) = strongest_transient(
            refinement.buffer,
            left - context_start,
            right - context_start,
            window,
            &mut rises,
            &mut edges,
        ) else {
            continue;
        };
        if strength > 1.0e-18 {
            candidates.push((
                context_start.saturating_add(position) as f64 - predicted,
                strength * f64::from(matched_onset.reliability).clamp(0.0, 1.0),
            ));
        }
    }
    if candidates.len() < 3 {
        return Ok(None);
    }
    let mut observation_weights: Vec<f64> = candidates.iter().map(|(_, weight)| *weight).collect();
    let weight_cap = median_slice(&mut observation_weights)
        .unwrap_or(0.0)
        .max(f64::MIN_POSITIVE)
        * 2.0;
    for (_, weight) in &mut candidates {
        *weight = weight.min(weight_cap);
    }
    let Some(preliminary) = weighted_median(&candidates) else {
        return Ok(None);
    };
    let deviations: Vec<f64> = candidates
        .iter()
        .map(|(displacement, _)| (displacement - preliminary).abs())
        .collect();
    let mad = median(deviations).unwrap_or(0.0);
    let outlier_limit = (3.0 * mad).max(f64::from(sample_rate) * 0.002);
    let accepted: Vec<(f64, f64)> = candidates
        .into_iter()
        .filter(|(displacement, _)| (displacement - preliminary).abs() <= outlier_limit)
        .collect();
    if accepted.len() < 3 {
        return Ok(None);
    }
    let Some(correction) = weighted_median(&accepted) else {
        return Ok(None);
    };
    let accepted_deviations: Vec<f64> = accepted
        .iter()
        .map(|(displacement, _)| (displacement - correction).abs())
        .collect();
    let dispersion = median(accepted_deviations).unwrap_or(0.0);
    Ok(Some(RefinedPhase {
        phase: (phase + correction).rem_euclid(period),
        dispersion,
        support: accepted.len(),
    }))
}

fn strongest_transient(
    audio: &[f32],
    left: usize,
    right: usize,
    window: usize,
    rises: &mut Vec<f64>,
    edges: &mut Vec<f64>,
) -> Option<(usize, f64)> {
    if left > right || audio.is_empty() {
        return None;
    }
    let mut previous_sum = (left.saturating_sub(window)..left)
        .map(|index| frame_energy(audio, index))
        .sum::<f64>();
    let mut following_sum = (left..left.saturating_add(window).min(audio.len()))
        .map(|index| frame_energy(audio, index))
        .sum::<f64>();
    let mut max_rise = 0.0_f64;
    let mut max_edge = 0.0_f64;
    rises.clear();
    edges.clear();
    for index in left..=right {
        let rise = ((following_sum - previous_sum) / window as f64).max(0.0);
        let edge = frame_edge_energy(audio, index);
        max_rise = max_rise.max(rise);
        max_edge = max_edge.max(edge);
        rises.push(rise);
        edges.push(edge);
        let leaving_previous = index as isize - window as isize;
        if leaving_previous >= 0 {
            previous_sum -= frame_energy(audio, leaving_previous as usize);
        }
        previous_sum += frame_energy(audio, index);
        following_sum -= frame_energy(audio, index);
        let entering_following = index.saturating_add(window);
        if entering_following < audio.len() {
            following_sum += frame_energy(audio, entering_following);
        }
    }
    if max_rise <= 1.0e-24 && max_edge <= 1.0e-24 {
        return None;
    }
    let mut best_index = 0;
    let mut best_score = f64::MIN;
    for relative in 0..rises.len() {
        let rise_score = if max_rise > 0.0 {
            rises[relative] / max_rise
        } else {
            0.0
        };
        let edge_score = if max_edge > 0.0 {
            edges[relative] / max_edge
        } else {
            0.0
        };
        let score = 0.68 * rise_score + 0.32 * edge_score;
        if score > best_score {
            best_score = score;
            best_index = relative;
        }
    }
    let backtrack = ((right - left + 1).min((window * 4).max(1))).min(best_index + 1);
    let mut position = left + best_index;
    for relative in (best_index + 1 - backtrack..=best_index).rev() {
        if edges[relative] >= max_edge * 0.08 && rises[relative] >= max_rise * 0.15 {
            position = left + relative;
        } else if position < left + best_index {
            break;
        }
    }
    Some((position, max_rise.max(max_edge * 1.0e-3)))
}

fn frame_energy(audio: &[f32], frame: usize) -> f64 {
    if frame >= audio.len() {
        return 0.0;
    }
    let value = f64::from(finite_sample(audio[frame]));
    value * value
}

fn frame_edge_energy(audio: &[f32], frame: usize) -> f64 {
    let current = if frame < audio.len() {
        f64::from(finite_sample(audio[frame]))
    } else {
        0.0
    };
    let previous = if frame > 0 {
        f64::from(finite_sample(audio[frame - 1]))
    } else {
        0.0
    };
    (current - previous).powi(2)
}

fn weighted_median(values: &[(f64, f64)]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.0.total_cmp(&right.0));
    let total_weight: f64 = sorted.iter().map(|(_, weight)| *weight).sum();
    if total_weight <= 0.0 {
        return None;
    }
    let mut accumulated = 0.0;
    for (value, weight) in sorted {
        accumulated += weight;
        if accumulated >= total_weight * 0.5 {
            return Some(value);
        }
    }
    values.last().map(|(value, _)| *value)
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    median_slice(&mut values)
}

fn median_slice(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        values.select_nth_unstable_by(middle, f64::total_cmp);
        let lower = values[..middle]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        Some((lower + values[middle]) * 0.5)
    } else {
        values.select_nth_unstable_by(middle, f64::total_cmp);
        Some(values[middle])
    }
}

fn circular_distance(left: f64, right: f64, period: f64) -> f64 {
    let distance = (left - right).rem_euclid(period);
    distance.min(period - distance)
}

fn wrap_signed(value: f64, period: f64) -> f64 {
    let wrapped = value.rem_euclid(period);
    if wrapped > period * 0.5 {
        wrapped - period
    } else {
        wrapped
    }
}

fn phase_to_offset(phase: f64, period: f64) -> u32 {
    let rounded = phase.rem_euclid(period).round();
    if rounded >= period {
        0
    } else {
        rounded.max(0.0) as u32
    }
}

fn finite_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0e6, 1.0e6)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SliceSource<'a> {
        samples: &'a [f32],
        maximum_read: usize,
        fail_after_reads: Option<usize>,
        reads: usize,
        maximum_request: usize,
    }

    impl<'a> SliceSource<'a> {
        fn new(samples: &'a [f32], maximum_read: usize) -> Self {
            Self {
                samples,
                maximum_read,
                fail_after_reads: None,
                reads: 0,
                maximum_request: 0,
            }
        }
    }

    impl PcmSampleSource for SliceSource<'_> {
        fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> std::io::Result<usize> {
            self.maximum_request = self.maximum_request.max(destination.len());
            if self
                .fail_after_reads
                .is_some_and(|limit| self.reads >= limit)
            {
                return Err(std::io::Error::other("test source failure"));
            }
            self.reads += 1;
            let length = destination.len().min(self.maximum_read);
            self.samples
                .read_samples(offset, &mut destination[..length])
        }
    }

    struct GeneratedSource {
        sample_rate: u32,
        bpm: f64,
        offset: usize,
        sample_count: usize,
    }

    impl GeneratedSource {
        fn sample_at(&self, position: usize) -> f32 {
            let period = f64::from(self.sample_rate) * 60.0 / self.bpm;
            if position < self.offset {
                return 0.0;
            }
            let beat = ((position as f64 - self.offset as f64) / period).round();
            if beat < 0.0 {
                return 0.0;
            }
            let attack = (beat * period + self.offset as f64).round() as usize;
            if attack == position {
                1.0
            } else {
                0.0
            }
        }
    }

    impl PcmSampleSource for GeneratedSource {
        fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> std::io::Result<usize> {
            let Ok(start) = usize::try_from(offset) else {
                return Ok(0);
            };
            if start >= self.sample_count {
                return Ok(0);
            }
            let length = destination.len().min(self.sample_count - start);
            for (relative, output) in destination[..length].iter_mut().enumerate() {
                *output = self.sample_at(start + relative);
            }
            Ok(length)
        }
    }

    fn impulse_train(sample_rate: u32, period: f64, offset: usize, beats: usize) -> Vec<f32> {
        let length =
            (beats as f64 * period + offset as f64 + f64::from(sample_rate) * 0.05).ceil() as usize;
        let mut samples = vec![0.0; length];
        for beat in 0..beats {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            if position < samples.len() {
                samples[position] = 1.0;
            }
        }
        samples
    }

    fn synthetic_onset(sample: f64, strength: f32) -> OnsetEvent {
        OnsetEvent {
            sample,
            bands: [0.0; BAND_COUNT],
            strength,
            reliability: 1.0,
        }
    }

    fn add_click(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
        if position >= samples.len() {
            return;
        }
        let duration = (sample_rate as usize / 300).max(8);
        for index in 0..duration.min(samples.len() - position) {
            let envelope = (-(index as f32) / (sample_rate as f32 * 0.0015)).exp();
            let waveform = if index == 0 {
                1.0
            } else {
                (std::f32::consts::TAU * 1_800.0 * index as f32 / sample_rate as f32).sin()
            };
            samples[position + index] += amplitude * envelope * waveform;
        }
    }

    fn add_kick(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
        if position >= samples.len() {
            return;
        }
        let duration = (sample_rate as usize / 12).min(samples.len() - position);
        for index in 0..duration {
            let time = index as f32 / sample_rate as f32;
            let envelope = (-time / 0.035).exp();
            let sine = (std::f32::consts::TAU * 58.0 * time).sin();
            let attack = if index == 0 { 0.35 } else { 0.0 };
            samples[position + index] += amplitude * (0.8 * envelope * sine + attack);
        }
    }

    fn add_snare(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
        if position >= samples.len() {
            return;
        }
        let duration = (sample_rate as usize / 20).min(samples.len() - position);
        let mut state = position as u32 ^ 0x9e37_79b9;
        for index in 0..duration {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((state >> 8) as f32 / 16_777_216.0 - 0.5) * 2.0;
            let envelope = (-(index as f32) / (sample_rate as f32 * 0.012)).exp();
            samples[position + index] += amplitude * noise * envelope;
        }
    }

    fn add_hat(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
        if position >= samples.len() {
            return;
        }
        let duration = (sample_rate as usize / 100).min(samples.len() - position);
        for index in 0..duration {
            let time = index as f32 / sample_rate as f32;
            let envelope = (-time / 0.0025).exp();
            let waveform = (std::f32::consts::TAU * 8_000.0 * time).sin()
                + 0.4 * (std::f32::consts::TAU * 11_000.0 * time).sin();
            samples[position + index] += amplitude * envelope * waveform;
        }
    }

    fn add_pluck(
        samples: &mut [f32],
        position: usize,
        amplitude: f32,
        frequency: f32,
        sample_rate: u32,
    ) {
        if position >= samples.len() {
            return;
        }
        let duration = (sample_rate as usize / 8).min(samples.len() - position);
        for index in 0..duration {
            let time = index as f32 / sample_rate as f32;
            let envelope = (-time / 0.035).exp();
            let fundamental = (std::f32::consts::TAU * frequency * time).sin();
            let second = (std::f32::consts::TAU * frequency * 2.01 * time).sin();
            let attack = if index == 0 { 0.25 } else { 0.0 };
            samples[position + index] +=
                amplitude * envelope * (0.7 * fundamental + 0.25 * second + attack);
        }
    }

    fn pattern_length(period: f64, beats: usize, sample_rate: u32) -> usize {
        (beats as f64 * period + sample_rate as f64 * 0.05).ceil() as usize
    }

    fn run_with_chunks<'a>(
        samples: &'a [f32],
        sample_rate: u32,
        bpm: f64,
        config: &DetectBeatOffsetConfig,
        chunk_size: usize,
        maximum_read: usize,
    ) -> (DetectBeatOffsetResult, SliceSource<'a>) {
        let mut analyzer = BeatOffsetStreamAnalyzer::new(sample_rate, bpm, config).unwrap();
        analyzer.process_chunk(&[]).unwrap();
        for chunk in samples.chunks(chunk_size) {
            analyzer.process_chunk(chunk).unwrap();
            analyzer.process_chunk(&[]).unwrap();
        }
        let mut source = SliceSource::new(samples, maximum_read);
        let result = analyzer.finalize(&mut source).unwrap();
        (result, source)
    }

    fn assert_same_result(left: &DetectBeatOffsetResult, right: &DetectBeatOffsetResult) {
        assert_eq!(left.offset, right.offset);
        assert_eq!(left.alternative_offset, right.alternative_offset);
        assert_eq!(left.confidence, right.confidence);
        assert_eq!(left.phase_consistency, right.phase_consistency);
        assert_eq!(left.estimated_bpm, right.estimated_bpm);
        assert_eq!(left.estimated_offset, right.estimated_offset);
        assert_eq!(left.tempo_deviation_bpm, right.tempo_deviation_bpm);
    }

    #[test]
    fn chunk_boundaries_and_partial_reads_preserve_results() {
        let sample_rate = 48_000;
        let bpm = 120.0;
        let offset = 4_320;
        let samples = impulse_train(sample_rate, f64::from(sample_rate) * 60.0 / bpm, offset, 24);
        let config = DetectBeatOffsetConfig::default();
        let (reference, _) = run_with_chunks(
            &samples,
            sample_rate,
            bpm,
            &config,
            samples.len(),
            usize::MAX,
        );
        assert_eq!(reference.offset, Some(offset as u32));
        for chunk_size in [1, 7, 127, 512, 1_024, 4_096, 65_536] {
            let (streamed, source) =
                run_with_chunks(&samples, sample_rate, bpm, &config, chunk_size, 11);
            assert_same_result(&streamed, &reference);
            assert!(source.maximum_request <= 2_500);
            assert!(source.reads > 0);
        }
        let mut analyzer = BeatOffsetStreamAnalyzer::new(sample_rate, bpm, &config).unwrap();
        let mut position = 0;
        let mut random = 0x1234_5678_u32;
        while position < samples.len() {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let size = (random as usize % 4_097 + 1).min(samples.len() - position);
            analyzer
                .process_chunk(&samples[position..position + size])
                .unwrap();
            analyzer.process_chunk(&[]).unwrap();
            position += size;
        }
        let mut source = SliceSource::new(&samples, 23);
        let streamed = analyzer.finalize(&mut source).unwrap();
        assert_same_result(&streamed, &reference);
    }

    #[test]
    fn streaming_supports_other_sample_rates_and_hops() {
        for (sample_rate, hop_ms) in [(44_100, 2.0), (96_000, 10.0)] {
            let bpm = 97.0;
            let samples = impulse_train(
                sample_rate,
                f64::from(sample_rate) * 60.0 / bpm,
                sample_rate as usize / 11,
                18,
            );
            let config = DetectBeatOffsetConfig {
                fft_hop_ms: hop_ms,
                ..DetectBeatOffsetConfig::default()
            };
            let (streamed, _) =
                run_with_chunks(&samples, sample_rate, bpm, &config, 127, usize::MAX);
            assert_eq!(streamed.offset, Some(sample_rate / 11));
        }
    }

    #[test]
    fn syncopation_missing_beats_leading_silence_and_gain_changes_keep_the_grid() {
        let sample_rate = 48_000;
        let bpm = 120.0;
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let leading_silence = 3_711;
        let beat_offset = 4_320;
        let mut samples = vec![0.0; (32.0 * period + sample_rate as f64 * 0.1) as usize];
        for beat in 0..32 {
            let gain = if beat < 10 { 0.25 } else { 0.75 };
            let position = (beat as f64 * period + beat_offset as f64).round() as usize;
            if ![4, 11, 23].contains(&beat) {
                add_kick(&mut samples, position, gain, sample_rate);
                add_click(&mut samples, position, gain * 0.35, sample_rate);
            }
            if beat % 3 == 1 {
                let offbeat =
                    (beat as f64 * period + beat_offset as f64 + period * 0.5).round() as usize;
                add_click(&mut samples, offbeat, gain * 0.8, sample_rate);
            }
            if beat % 4 == 2 {
                let syncopation =
                    (beat as f64 * period + beat_offset as f64 + period * 0.25).round() as usize;
                add_click(&mut samples, syncopation, gain * 0.4, sample_rate);
            }
        }
        let mut complete = vec![0.0; leading_silence];
        complete.extend(samples);
        let config = DetectBeatOffsetConfig::default();
        let (streamed, _) = run_with_chunks(&complete, sample_rate, bpm, &config, 127, 37);
        let expected = (leading_silence as f64 + beat_offset as f64).rem_euclid(period);
        let error = (f64::from(streamed.offset.unwrap()) - expected).abs();
        assert!(error.min(period - error) < f64::from(sample_rate) * 0.004);
    }

    #[test]
    fn refinement_clips_at_both_signal_boundaries() {
        let sample_rate = 48_000;
        let bpm = 120.0;
        let period = f64::from(sample_rate) * 60.0 / bpm;
        for offset in [0, period.round() as usize - 1] {
            let beats = 24;
            let length = ((beats - 1) as f64 * period + offset as f64).round() as usize + 1;
            let mut samples = vec![0.0; length];
            for beat in 0..beats {
                let position = (beat as f64 * period + offset as f64).round() as usize;
                if position < samples.len() {
                    samples[position] = 1.0;
                }
            }
            let config = DetectBeatOffsetConfig::default();
            let (streamed, source) = run_with_chunks(&samples, sample_rate, bpm, &config, 127, 19);
            assert_eq!(streamed.offset, Some(offset as u32));
            assert!(source.maximum_request <= 2_500);
        }
    }

    #[test]
    fn empty_short_silent_and_constant_streams_are_rejected() {
        for samples in [
            Vec::new(),
            vec![1.0],
            vec![0.0; 96_000],
            vec![0.25; 96_000],
            vec![1.0, 0.0],
        ] {
            let mut analyzer =
                BeatOffsetStreamAnalyzer::new(48_000, 120.0, &DetectBeatOffsetConfig::default())
                    .unwrap();
            for chunk in samples.chunks(7) {
                analyzer.process_chunk(chunk).unwrap();
            }
            let mut source = SliceSource::new(&samples, 13);
            assert!(matches!(
                analyzer.finalize(&mut source),
                Err(DetectBeatOffsetError::BeatOffsetNotFound)
            ));
            assert_eq!(source.reads, 0);
        }
    }

    #[test]
    fn tempo_refinement_reuses_streamed_features_without_storing_pcm() {
        let sample_rate = 48_000;
        let actual_bpm = 120.1;
        let supplied_bpm = 120.0;
        let offset = 4_320;
        let beats = 360;
        let period = f64::from(sample_rate) * 60.0 / actual_bpm;
        let sample_count =
            (beats as f64 * period + offset as f64 + f64::from(sample_rate) * 0.05).ceil() as usize;
        let mut generator = GeneratedSource {
            sample_rate,
            bpm: actual_bpm,
            offset,
            sample_count,
        };
        let config = DetectBeatOffsetConfig {
            refine_tempo: true,
            ..DetectBeatOffsetConfig::default()
        };
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(sample_rate, supplied_bpm, &config).unwrap();
        let mut chunk = vec![0.0; 4_096];
        let mut start = 0;
        while start < sample_count {
            let count = chunk.len().min(sample_count - start);
            for (relative, sample) in chunk[..count].iter_mut().enumerate() {
                *sample = generator.sample_at(start + relative);
            }
            analyzer.process_chunk(&chunk[..count]).unwrap();
            start += count;
        }
        assert_eq!(analyzer.sample_count, sample_count);
        assert!(analyzer.flux.ring_buffer.len() <= 8_192);
        let result = analyzer.finalize(&mut generator).unwrap();
        let estimated_bpm = result.estimated_bpm.unwrap();
        assert!((estimated_bpm - actual_bpm).abs() <= 0.02);
        assert!(result.estimated_offset.is_some());
        assert!(result.tempo_deviation_bpm.unwrap().abs() <= 0.5);
    }

    #[test]
    fn tempo_fit_recovers_small_drift_with_missing_beats_and_syncopation() {
        let sample_rate = 48_000_u32;
        let actual_bpm = 120.01_f64;
        let supplied_bpm = 120.0_f64;
        let period = f64::from(sample_rate) * 60.0 / actual_bpm;
        let mut events = Vec::new();
        for beat in 0..600 {
            let position = 1_731.0 + beat as f64 * period;
            if beat % 17 != 4 {
                events.push(synthetic_onset(position, 1.0));
            }
            if beat % 8 == 5 {
                events.push(synthetic_onset(position + period * 0.25, 0.45));
            }
        }
        events.sort_by(|left, right| left.sample.total_cmp(&right.sample));
        let sample_count = 300 * sample_rate as usize;
        let refined_period =
            refine_tempo_period(&events, sample_rate, sample_count, supplied_bpm, 0.5)
                .unwrap()
                .unwrap();
        let estimated_bpm = f64::from(sample_rate) * 60.0 / refined_period;
        let accumulated_drift_seconds = (estimated_bpm - actual_bpm).abs() / actual_bpm * 300.0;
        assert!(accumulated_drift_seconds <= 0.010);
    }

    #[test]
    fn exact_tempo_evidence_does_not_create_a_refined_estimate() {
        let sample_rate = 48_000_u32;
        let bpm = 120.0_f64;
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let events: Vec<OnsetEvent> = (0..120)
            .map(|beat| synthetic_onset(3_200.0 + beat as f64 * period, 1.0))
            .collect();
        assert!(
            refine_tempo_period(&events, sample_rate, 60 * sample_rate as usize, bpm, 0.5)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn small_random_timing_noise_does_not_refine_an_exact_supplied_tempo() {
        let sample_rate = 48_000_u32;
        let bpm = 120.0_f64;
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let mut state = 0x7f4a_7c15_u32;
        let events: Vec<OnsetEvent> = (0..900)
            .map(|beat| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let jitter = (state % 2_001) as f64 - 1_000.0;
                synthetic_onset(3_200.0 + beat as f64 * period + jitter, 1.0)
            })
            .collect();
        assert!(
            refine_tempo_period(&events, sample_rate, 460 * sample_rate as usize, bpm, 0.5)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn feature_only_finalize_does_not_read_pcm_and_preserves_phase_accuracy() {
        let sample_rate = 48_000;
        let bpm = 120.0;
        let expected = 4_319_usize;
        let samples = impulse_train(
            sample_rate,
            f64::from(sample_rate) * 60.0 / bpm,
            expected,
            24,
        );
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(sample_rate, bpm, &DetectBeatOffsetConfig::default())
                .unwrap();
        for chunk in samples.chunks(127) {
            analyzer.process_chunk(chunk).unwrap();
        }
        let result = analyzer.finalize_without_pcm_refinement().unwrap();
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let error = (f64::from(result.offset.unwrap()) - expected as f64).abs();
        assert!(error.min(period - error) <= f64::from(sample_rate) * 0.005);
    }

    #[test]
    fn stationary_tones_are_rejected_and_quiet_impulses_keep_their_phase() {
        let sample_rate = 48_000_u32;
        let tone: Vec<f32> = (0..sample_rate as usize * 4)
            .map(|index| {
                (std::f64::consts::TAU * 440.0 * index as f64 / f64::from(sample_rate)).sin() as f32
            })
            .collect();
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(sample_rate, 120.0, &DetectBeatOffsetConfig::default())
                .unwrap();
        for chunk in tone.chunks(257) {
            analyzer.process_chunk(chunk).unwrap();
        }
        let mut tone_source = SliceSource::new(&tone, usize::MAX);
        assert!(matches!(
            analyzer.finalize(&mut tone_source),
            Err(DetectBeatOffsetError::BeatOffsetNotFound)
        ));

        let expected = 1_731_usize;
        let mut quiet = impulse_train(
            sample_rate,
            f64::from(sample_rate) * 60.0 / 120.0,
            expected,
            24,
        );
        for sample in &mut quiet {
            *sample *= 1.0e-8;
        }
        let (result, _) = run_with_chunks(
            &quiet,
            sample_rate,
            120.0,
            &DetectBeatOffsetConfig::default(),
            113,
            17,
        );
        let period = f64::from(sample_rate) * 60.0 / 120.0;
        let error = (f64::from(result.offset.unwrap()) - expected as f64).abs();
        assert!(error.min(period - error) <= f64::from(sample_rate) * 0.005);
    }

    #[test]
    fn primary_phase_peaks_are_kept_before_subdivision_hypotheses() {
        let mut histogram = vec![0.0_f64; 100];
        for peak in 0..8 {
            histogram[10 + peak * 10] = (10 - peak) as f64;
        }
        let candidates = find_candidate_phases(&histogram, 48_000, 10_000.0);
        assert!(candidates.len() <= MAX_CANDIDATES);
        assert!(candidates
            .iter()
            .any(|phase| circular_distance(*phase, 8_000.0, 10_000.0) < 1.0));
        assert!(candidates.iter().any(|phase| {
            circular_distance(*phase, 500.0, 10_000.0) < 1.0
                || circular_distance(*phase, 5_000.0, 10_000.0) < 1.0
        }));
    }

    #[test]
    fn bass_changes_candidate_score_only_when_it_has_rhythmic_attack_support() {
        let base = 0.7;
        assert_eq!(candidate_score(base, 0.0, 0.0), base);
        assert_eq!(candidate_score(base, 1.0, 0.0), base);
        assert!(candidate_score(base, 0.9, 1.0) > base);
    }

    #[test]
    fn bass_score_reinforcement_is_monotonic_and_bounded() {
        for base in [0.0, 0.2, 0.7, 1.0] {
            let mut previous = candidate_score(base, 0.0, 0.75);
            for step in 1..=20 {
                let strength = step as f64 / 20.0;
                let score = candidate_score(base, strength, 0.75);
                assert!(score >= previous);
                previous = score;
            }
            assert!(previous <= (base + 0.25 * 0.75 * (1.0 - base)) + 1.0e-12);
            assert!(candidate_score(base, 1.0, 1.0) >= base);
        }
        assert_eq!(candidate_score(0.7, 1.0, 0.0), 0.7);
        assert_eq!(candidate_score(0.7, 0.0, 1.0), 0.7);
    }

    #[test]
    fn harmonic_concentration_detects_subdivisions_without_claiming_a_unique_phase() {
        let period = 24_000.0;
        let events: Vec<OnsetEvent> = (0..96)
            .map(|index| synthetic_onset(1_731.0 + index as f64 * period * 0.5, 1.0))
            .collect();
        let weights = vec![1.0; events.len()];
        let (_, first_harmonic) = phase_concentration(&events, &weights, period).unwrap();
        let tempo_score = tempo_concentration(&events, &weights, period).unwrap();
        assert!(first_harmonic < 1.0e-10);
        assert!(tempo_score > 1.0 - 1.0e-12);
    }

    #[test]
    fn robust_tempo_objective_includes_outliers_rejected_from_the_fit() {
        let sample_rate = 48_000.0;
        let period = 24_000.0;
        let phase = 1_731.0;
        let mut events: Vec<OnsetEvent> = (0..24)
            .map(|beat| synthetic_onset(phase + beat as f64 * period, 1.0))
            .collect();
        events[12].sample += period * 0.2;
        let weights = vec![1.0; events.len()];
        let fit = robust_grid_fit(
            &events,
            &weights,
            period,
            phase,
            1.0,
            TempoFitContext {
                duration_samples: period * 24.0 + phase,
                sample_rate,
                loss_delta: 480.0,
            },
        )
        .unwrap()
        .unwrap();
        assert!(fit.support < events.len());
        let full_population_objective =
            huber_grid_objective(&events, &weights, period, phase, 480.0);
        assert!((fit.objective - full_population_objective).abs() < 1.0e-6);
        assert!(fit.objective > 1_000.0);
    }

    #[test]
    fn invalid_tempo_fit_is_rejected_before_objective_ranking() {
        let invalid = TempoGridFit {
            period: 24_000.0,
            support: 16,
            coverage: 0.8,
            objective: 0.0,
            inlier_weight_fraction: 0.9,
            temporal_sections: 2,
            concentration: 1.0,
        };
        let valid = TempoGridFit {
            temporal_sections: 4,
            objective: 100.0,
            ..invalid
        };
        assert!(!tempo_fit_is_valid(&invalid));
        assert!(tempo_fit_is_valid(&valid));
        assert!(invalid.objective < valid.objective);
    }

    #[test]
    fn borrowed_pcm_supports_random_access_and_short_reads() {
        let mut samples = &[1.0, 2.0, 3.0][..];
        let mut buffer = [0.0; 2];
        assert_eq!(samples.read_samples(2, &mut buffer).unwrap(), 1);
        assert_eq!(buffer, [3.0, 0.0]);
        assert_eq!(samples.read_samples(0, &mut buffer).unwrap(), 2);
        assert_eq!(buffer, [1.0, 2.0]);
        assert_eq!(samples.read_samples(3, &mut buffer).unwrap(), 0);
        assert_eq!(samples.read_samples(u64::MAX, &mut buffer).unwrap(), 0);
    }

    #[test]
    fn pcm_source_failures_and_unexpected_eof_are_returned() {
        let sample_rate = 48_000;
        let samples = impulse_train(
            sample_rate,
            f64::from(sample_rate) * 60.0 / 120.0,
            4_320,
            24,
        );
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(sample_rate, 120.0, &DetectBeatOffsetConfig::default())
                .unwrap();
        analyzer.process_chunk(&samples).unwrap();
        let mut source = SliceSource::new(&samples, usize::MAX);
        source.fail_after_reads = Some(0);
        assert!(matches!(
            analyzer.finalize(&mut source),
            Err(DetectBeatOffsetError::PcmSource(_))
        ));

        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(sample_rate, 120.0, &DetectBeatOffsetConfig::default())
                .unwrap();
        analyzer.process_chunk(&samples).unwrap();
        let mut source = SliceSource::new(&[], usize::MAX);
        assert!(matches!(
            analyzer.finalize(&mut source),
            Err(DetectBeatOffsetError::UnexpectedPcmEof { .. })
        ));
    }

    #[test]
    fn stream_state_keeps_only_bounded_pcm_working_storage() {
        let sample_rate = 48_000;
        let config = DetectBeatOffsetConfig::default();
        let mut analyzer = BeatOffsetStreamAnalyzer::new(sample_rate, 120.0, &config).unwrap();
        let input_chunk = vec![0.0; sample_rate as usize / 2];
        for _ in 0..20 {
            analyzer.process_chunk(&input_chunk).unwrap();
        }
        assert_eq!(analyzer.sample_count, sample_rate as usize * 10);
        assert_eq!(analyzer.flux.ring_buffer.len(), 1_024);
        assert_eq!(analyzer.refinement_buffer.len(), 0);
        assert!(analyzer.refinement_buffer.capacity() <= 3_000);
        assert!(analyzer.flux.frames.len() < analyzer.sample_count / 100);
        assert!(analyzer.bass.prefix_energy.len() < analyzer.sample_count / 2);
    }

    #[test]
    fn partial_bass_bucket_and_signal_validation_cross_chunk_boundaries() {
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(48_000, 120.0, &DetectBeatOffsetConfig::default())
                .unwrap();
        analyzer.process_chunk(&[0.0, 1.0]).unwrap();
        analyzer.process_chunk(&[0.0, 0.0, 0.0]).unwrap();
        assert!(analyzer.variation > 0.0);
        assert_eq!(analyzer.bass.sample_count, 5);
        assert_eq!(analyzer.bass.prefix_energy.len(), 1);
        let bass = analyzer.bass.finish();
        assert_eq!(bass.prefix_energy.len(), 2);
        assert!((bass.integral_at(5.0) - bass.prefix_energy[1]).abs() < 1.0e-15);
    }

    #[test]
    fn rejects_invalid_parameters_and_non_dynamic_audio() {
        for rate in [0, 7_999, 192_001] {
            assert!(matches!(
                BeatOffsetStreamAnalyzer::new(rate, 120.0, &DetectBeatOffsetConfig::default()),
                Err(DetectBeatOffsetError::InvalidSampleRate)
            ));
        }
        for bpm in [19.9, 300.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                BeatOffsetStreamAnalyzer::new(48_000, bpm, &DetectBeatOffsetConfig::default()),
                Err(DetectBeatOffsetError::InvalidTempo)
            ));
        }
        for config in [
            DetectBeatOffsetConfig {
                fft_hop_ms: 0.5,
                ..DetectBeatOffsetConfig::default()
            },
            DetectBeatOffsetConfig {
                maximum_tempo_deviation_bpm: 5.1,
                ..DetectBeatOffsetConfig::default()
            },
        ] {
            assert!(matches!(
                BeatOffsetStreamAnalyzer::new(48_000, 120.0, &config),
                Err(DetectBeatOffsetError::InvalidAnalysisConfig)
            ));
        }
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(48_000, 120.0, &DetectBeatOffsetConfig::default())
                .unwrap();
        analyzer.process_chunk(&[]).unwrap();
        analyzer
            .process_chunk(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY])
            .unwrap();
        let mut source = SliceSource::new(&[], usize::MAX);
        assert!(matches!(
            analyzer.finalize(&mut source),
            Err(DetectBeatOffsetError::BeatOffsetNotFound)
        ));
    }

    fn analyze_grid(
        mut samples: &[f32],
        sample_rate: u32,
        period: f64,
    ) -> Result<BeatOffsetEstimate, DetectBeatOffsetError> {
        let bpm = f64::from(sample_rate) * 60.0 / period;
        let mut analyzer =
            BeatOffsetStreamAnalyzer::new(sample_rate, bpm, &DetectBeatOffsetConfig::default())?;
        for chunk in samples.chunks(1_003) {
            analyzer.process_chunk(chunk)?;
        }
        let result = analyzer.finalize(&mut samples)?;
        Ok(BeatOffsetEstimate {
            offset: result
                .offset
                .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?,
            confidence: result
                .confidence
                .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?,
            alternative_offset: result.alternative_offset,
            phase_consistency: result
                .phase_consistency
                .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?,
        })
    }

    fn circular_error(actual: u32, expected: usize, period: f64) -> f64 {
        let difference = (actual as f64 - expected as f64).abs();
        difference.min(period - difference)
    }

    fn assert_offset(sample_rate: u32, bpm: f64, offset: usize, tolerance_ms: f64) {
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let samples = impulse_train(sample_rate, period, offset, 24);
        let result = analyze_grid(&samples, sample_rate, period)
            .unwrap_or_else(|error| panic!("rate={sample_rate} bpm={bpm} error={error:?}"));
        let error = circular_error(result.offset, offset, period);
        assert!(
            error <= f64::from(sample_rate) * tolerance_ms / 1_000.0,
            "rate={sample_rate} bpm={bpm} expected={offset} got={} error={error} samples ({} ms) confidence={}",
            result.offset,
            error * 1_000.0 / f64::from(sample_rate),
            result.confidence
        );
    }

    #[test]
    fn spectral_flux_is_independent_of_frequency_bin_iteration_order() {
        let current = [0.2, 1.1, 0.4, 1.5, 0.3, 0.8];
        let previous = [0.1, 0.9, 0.7, 1.0, 0.6, 0.2];
        let bands = [Some(0), Some(0), Some(1), Some(1), None, Some(2)];
        let forward = accumulate_spectral_flux(&current, &previous, &bands, true, 0..current.len());
        let reverse =
            accumulate_spectral_flux(&current, &previous, &bands, true, (0..current.len()).rev());
        assert_eq!(forward, reverse);
    }

    #[test]
    fn low_frequency_integral_handles_short_and_partial_buckets() {
        let short = LowFrequencyEnvelope {
            prefix_energy: vec![0.0, 6.0],
            tick_samples: 4,
            sample_count: 2,
            ..LowFrequencyEnvelope::new(48_000).unwrap()
        };
        assert_eq!(short.integral_at(0.0), 0.0);
        assert_eq!(short.integral_at(1.0), 3.0);
        assert_eq!(short.integral_at(2.0), 6.0);
        assert_eq!(short.mean_energy(0.0, 2.0), Some(12.0));

        let partial = LowFrequencyEnvelope {
            prefix_energy: vec![0.0, 8.0, 14.0],
            tick_samples: 4,
            sample_count: 6,
            ..LowFrequencyEnvelope::new(48_000).unwrap()
        };
        assert_eq!(partial.integral_at(4.0), 8.0);
        assert_eq!(partial.integral_at(5.0), 11.0);
        assert_eq!(partial.integral_at(6.0), 14.0);
        assert_eq!(partial.mean_energy(0.0, 6.0), Some(14.0 / 1.5));
        assert_eq!(partial.mean_energy(2.0, 5.0), Some(7.0 / 0.75));
    }

    #[test]
    fn low_frequency_integral_handles_exact_bucket_boundaries() {
        let envelope = LowFrequencyEnvelope {
            prefix_energy: vec![0.0, 8.0, 12.0],
            tick_samples: 4,
            sample_count: 8,
            ..LowFrequencyEnvelope::new(48_000).unwrap()
        };
        assert_eq!(envelope.integral_at(4.0), 8.0);
        assert_eq!(envelope.integral_at(8.0), 12.0);
        assert_eq!(envelope.mean_energy(0.0, 8.0), Some(6.0));
        assert_eq!(envelope.mean_energy(2.0, 6.0), Some(6.0));
    }

    #[test]
    fn detects_impulse_trains_at_multiple_rates_and_tempos() {
        for sample_rate in [44_100, 48_000, 96_000] {
            for bpm in [60.0, 67.0, 73.0, 90.0, 120.0, 127.0, 150.0, 180.0] {
                let period = f64::from(sample_rate) * 60.0 / bpm;
                let offset = ((period * 0.183).round() as usize).min(period.floor() as usize);
                assert_offset(sample_rate, bpm, offset, 1.0);
            }
        }
    }

    #[test]
    fn detects_boundary_and_fractional_period_offsets() {
        let period = 48_000.0_f64 * 60.0 / 127.0;
        for offset in [
            0,
            1,
            4_320,
            (period * 0.5).round() as usize,
            period.floor() as usize - 1,
        ] {
            let samples = impulse_train(48_000, period, offset, 32);
            let result = analyze_grid(&samples, 48_000, period).unwrap();
            assert!(circular_error(result.offset, offset, period) <= 48.0);
        }
    }

    #[test]
    fn missing_beats_and_background_noise_keep_the_phase() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let mut samples = impulse_train(sample_rate, period, 4_320, 50);
        for beat in [3_usize, 9, 17, 31] {
            let position = (beat as f64 * period + 4_320.0).round() as usize;
            samples[position] = 0.0;
        }
        let mut state = 0x1234_5678_u32;
        for sample in &mut samples {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *sample += ((state >> 8) as f32 / 16_777_216.0 - 0.5) * 0.0002;
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn quiet_intro_and_silent_lead_in_are_folded_over_the_whole_track() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let mut samples = vec![0.0; sample_rate as usize * 5];
        let song = impulse_train(sample_rate, period, 4_320, 30);
        samples.extend(song.into_iter().enumerate().map(|(index, sample)| {
            let level = if index < (period * 6.0) as usize {
                0.01
            } else {
                0.8
            };
            sample * level
        }));
        samples.extend(std::iter::repeat_n(0.0, sample_rate as usize * 3));
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn returns_a_usable_confidence_score() {
        let samples = impulse_train(48_000, 24_000.0, 4_320, 32);
        let result = analyze_grid(&samples, 48_000, 24_000.0).unwrap();
        assert!((0.0..=1.0).contains(&result.confidence));
        assert!((0.0..=1.0).contains(&result.phase_consistency));
    }

    #[test]
    fn detects_click_kick_and_snare_attack_positions() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        for kind in 0..3 {
            let mut samples = vec![0.0; pattern_length(period, 32, sample_rate)];
            for beat in 0..32 {
                let position = (beat as f64 * period + offset as f64).round() as usize;
                match kind {
                    0 => add_click(&mut samples, position, 0.4, sample_rate),
                    1 => add_kick(&mut samples, position, 0.8, sample_rate),
                    _ => add_snare(&mut samples, position, 0.7, sample_rate),
                }
            }
            let result = analyze_grid(&samples, sample_rate, period).unwrap();
            let error = circular_error(result.offset, offset, period);
            assert!(
                error <= 96.0,
                "kind={kind} offset={} error={error}",
                result.offset
            );
        }
    }

    #[test]
    fn syncopated_pattern_reports_both_the_kick_and_offbeat_hat_phases() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let mut samples = vec![0.0; pattern_length(period, 40, sample_rate)];
        for beat in 0..40 {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            add_kick(&mut samples, position, 0.18, sample_rate);
            if beat % 4 == 1 || beat % 4 == 3 {
                add_snare(&mut samples, position, 0.28, sample_rate);
            }
            let offbeat = (beat as f64 * period + offset as f64 + period * 0.5).round() as usize;
            add_hat(&mut samples, offbeat, 0.9, sample_rate);
        }
        for beat in [2_usize, 7, 14, 23, 31] {
            let syncopated =
                (beat as f64 * period + offset as f64 + period * 0.25).round() as usize;
            add_snare(&mut samples, syncopated, 0.5, sample_rate);
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        let mut phases = [result.offset, result.alternative_offset.unwrap()];
        phases.sort_unstable();
        assert!(circular_error(phases[0], offset, period) <= 144.0);
        assert!(circular_error(phases[1], offset + 12_000, period) <= 144.0);
        assert!(result.confidence < 0.5);
    }

    #[test]
    fn louder_offbeat_hats_preserve_both_candidate_phases() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let mut samples = vec![0.0; pattern_length(period, 32, sample_rate)];
        for beat in 0..32 {
            let onbeat = (beat as f64 * period + offset as f64).round() as usize;
            let offbeat = (beat as f64 * period + offset as f64 + period * 0.5).round() as usize;
            add_kick(&mut samples, onbeat, 0.18, sample_rate);
            add_hat(&mut samples, offbeat, 0.9, sample_rate);
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        let mut phases = [result.offset, result.alternative_offset.unwrap()];
        phases.sort_unstable();
        assert!(circular_error(phases[0], offset, period) <= 48.0);
        assert!(circular_error(phases[1], offset + 12_000, period) <= 48.0);
        assert!(result.confidence < 0.5);
    }

    #[test]
    fn sustained_tones_do_not_replace_the_transient_phase() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let mut samples = vec![0.0; pattern_length(period, 32, sample_rate)];
        for (index, sample) in samples.iter_mut().enumerate() {
            let time = index as f32 / sample_rate as f32;
            *sample = 0.05
                * ((std::f32::consts::TAU * 220.0 * time).sin()
                    + 0.6 * (std::f32::consts::TAU * 330.0 * time).sin());
        }
        for beat in 0..32 {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            add_kick(&mut samples, position, 0.5, sample_rate);
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 96.0);
    }

    #[test]
    fn jittered_attacks_use_a_robust_median_phase() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let jitter = [0_i32, 21, -47, 68, -26, 13, -62, 39];
        let mut samples = vec![0.0; pattern_length(period, 40, sample_rate)];
        for beat in 0..40 {
            let position = (beat as f64 * period + offset as f64).round() as i64
                + i64::from(jitter[beat % jitter.len()]);
            add_click(&mut samples, position.max(0) as usize, 0.7, sample_rate);
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 100.0);
    }

    #[test]
    fn reports_ambiguity_for_an_eighth_note_impulse_pattern() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let mut samples = vec![0.0; pattern_length(period, 48, sample_rate)];
        for subdivision in 0..96 {
            let position = (subdivision as f64 * period * 0.5 + offset as f64).round() as usize;
            add_click(&mut samples, position, 0.5, sample_rate);
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(result.alternative_offset.is_some());
        assert!(result.confidence < 0.8, "confidence={}", result.confidence);
    }

    #[test]
    fn very_quiet_transients_remain_analyzable() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let mut samples = impulse_train(sample_rate, period, 4_320, 24);
        for sample in &mut samples {
            *sample *= 1.0e-8;
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn isolated_nonfinite_samples_do_not_corrupt_phase_folding() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let mut samples = impulse_train(sample_rate, period, 4_320, 24);
        samples[10_000] = f32::NAN;
        samples[80_000] = f32::INFINITY;
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn incorrect_tempo_reduces_section_phase_consistency() {
        let sample_rate = 48_000;
        let actual_period = 24_000.0;
        let offset = 4_320;
        let samples = impulse_train(sample_rate, actual_period, offset, 40);
        let exact = analyze_grid(&samples, sample_rate, actual_period).unwrap();
        let drifted = analyze_grid(&samples, sample_rate, actual_period * 1.005);
        assert!(drifted.map_or(true, |result| result.phase_consistency
            < exact.phase_consistency));
    }

    #[test]
    fn arbitrary_leading_silence_shifts_the_detected_phase_by_its_exact_duration() {
        let sample_rate = 48_000;
        let period = 48_000.0 * 60.0 / 127.0;
        let offset = 4_320;
        let silence = 3_711;
        let mut samples = vec![0.0; silence];
        samples.extend(impulse_train(sample_rate, period, offset, 32));
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        let expected = (silence as f64 + offset as f64).rem_euclid(period) as usize;
        assert!(circular_error(result.offset, expected, period) <= 48.0);
    }

    #[test]
    fn global_gain_changes_preserve_the_detected_phase() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let base = impulse_train(sample_rate, period, 4_320, 32);
        for gain in [1.0e-8_f32, 1.0, 1.0e3] {
            let samples: Vec<f32> = base.iter().map(|sample| sample * gain).collect();
            let result = analyze_grid(&samples, sample_rate, period).unwrap();
            assert!(circular_error(result.offset, 4_320, period) <= 48.0);
        }
    }

    #[test]
    fn dc_offset_and_an_isolated_extreme_transient_do_not_move_the_grid() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let mut samples = impulse_train(sample_rate, period, offset, 40);
        for sample in &mut samples {
            *sample += 0.25;
        }
        let unrelated = (offset as f64 + period * 17.5).round() as usize;
        samples[unrelated] += 10_000.0;
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 48.0);
    }

    #[test]
    fn sample_level_refinement_handles_five_to_twenty_millisecond_jitter() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320_i64;
        let pattern = [0_i32, 1, -1, 0, -1, 1, 0, 0];
        for jitter_ms in [5.0_f64, 10.0, 20.0] {
            let radius = (f64::from(sample_rate) * jitter_ms / 1_000.0) as i32;
            let mut samples = vec![0.0; pattern_length(period, 48, sample_rate)];
            for beat in 0..48 {
                let jitter = pattern[beat % pattern.len()] * radius;
                let position = (beat as f64 * period).round() as i64 + offset + i64::from(jitter);
                add_click(&mut samples, position.max(0) as usize, 0.55, sample_rate);
            }
            let result = analyze_grid(&samples, sample_rate, period).unwrap();
            let error = circular_error(result.offset, offset as usize, period);
            assert!(
                error <= radius as f64,
                "jitter_ms={jitter_ms} result={result:?} error={error}"
            );
        }
    }

    #[test]
    fn triplet_subdivisions_and_compound_pulse_keep_the_primary_grid() {
        let sample_rate = 48_000;
        let period = 36_000.0;
        let offset = 5_760;
        let mut samples = vec![0.0; pattern_length(period, 40, sample_rate)];
        for beat in 0..40 {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            add_click(&mut samples, position, 0.75, sample_rate);
            if beat % 3 != 1 {
                let triplet_a =
                    (beat as f64 * period + offset as f64 + period / 3.0).round() as usize;
                let triplet_b =
                    (beat as f64 * period + offset as f64 + period * 2.0 / 3.0).round() as usize;
                add_click(&mut samples, triplet_a, 0.35, sample_rate);
                add_click(&mut samples, triplet_b, 0.35, sample_rate);
            }
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 96.0);

        let mut ambiguous = vec![0.0; pattern_length(period, 36, sample_rate)];
        for beat in 0..36 {
            for subdivision in 0..3 {
                let position =
                    (beat as f64 * period + offset as f64 + subdivision as f64 * period / 3.0)
                        .round() as usize;
                add_click(&mut ambiguous, position, 0.45, sample_rate);
            }
        }
        let result = analyze_grid(&ambiguous, sample_rate, period).unwrap();
        assert!(result.alternative_offset.is_some());
        assert!(result.confidence < 0.8);
    }

    #[test]
    fn swung_eighths_and_sixteenth_notes_keep_the_primary_pulse() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        for swung in [false, true] {
            let mut samples = vec![0.0; pattern_length(period, 40, sample_rate)];
            for beat in 0..40 {
                let beat_start = beat as f64 * period + offset as f64;
                add_click(&mut samples, beat_start.round() as usize, 0.75, sample_rate);
                if swung {
                    let delayed_eighth = (beat_start + period * 2.0 / 3.0).round() as usize;
                    add_hat(&mut samples, delayed_eighth, 0.5, sample_rate);
                } else {
                    for subdivision in 1..4 {
                        let position =
                            (beat_start + subdivision as f64 * period / 4.0).round() as usize;
                        add_click(&mut samples, position, 0.25, sample_rate);
                    }
                }
            }
            let result = analyze_grid(&samples, sample_rate, period).unwrap();
            assert!(circular_error(result.offset, offset, period) <= 144.0);
        }
    }

    #[test]
    fn damped_arpeggios_without_drums_produce_a_usable_phase() {
        let sample_rate = 48_000;
        let period = 30_000.0;
        let offset = 6_240;
        let mut samples = vec![0.0; pattern_length(period, 32, sample_rate)];
        let notes = [220.0, 277.18, 329.63, 392.0];
        for beat in 0..32 {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            add_pluck(
                &mut samples,
                position,
                0.5,
                notes[beat % notes.len()],
                sample_rate,
            );
        }
        let result = analyze_grid(&samples, sample_rate, period).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 144.0);
        assert!(result.confidence > 0.25);
    }

    #[test]
    fn stationary_and_random_noise_do_not_receive_high_confidence() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let mut state = 0x1234_5678_u32;
        let mut white = vec![0.0; sample_rate as usize * 8];
        let mut pink_state = 0.0_f32;
        let mut pink = vec![0.0; sample_rate as usize * 8];
        for (white_sample, pink_sample) in white.iter_mut().zip(&mut pink) {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((state >> 8) as f32 / 16_777_216.0 - 0.5) * 0.04;
            *white_sample = noise;
            pink_state = 0.995 * pink_state + noise * 0.05;
            *pink_sample = pink_state;
        }
        for samples in [&white, &pink] {
            let result = analyze_grid(samples, sample_rate, period);
            assert!(result.map_or(true, |result| result.confidence < 0.5));
        }
        let mut transients = vec![0.0; sample_rate as usize * 20];
        let mut position = 0_usize;
        for _ in 0..80 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            position += sample_rate as usize / 8 + (state as usize % (sample_rate as usize / 4));
            if position + 64 >= transients.len() {
                break;
            }
            add_click(&mut transients, position, 0.5, sample_rate);
        }
        let result = analyze_grid(&transients, sample_rate, period);
        assert!(result.map_or(true, |result| result.confidence < 0.5));
    }

    #[test]
    fn tempo_refinement_handles_positive_and_negative_metadata_deviations() {
        let sample_rate = 48_000;
        for deviation in [-0.5_f64, -0.1, -0.05, -0.01, 0.01, 0.05, 0.1, 0.5] {
            let actual_bpm = 120.0 + deviation;
            let period = f64::from(sample_rate) * 60.0 / actual_bpm;
            let events: Vec<OnsetEvent> = (0..1_200)
                .map(|beat| OnsetEvent {
                    sample: beat as f64 * period + 4_320.0,
                    strength: 1.0,
                    reliability: 1.0,
                    ..OnsetEvent::default()
                })
                .collect();
            let duration_samples =
                (1_200.0 * period + 4_320.0 + f64::from(sample_rate) * 0.05).ceil() as usize;
            let estimated_period =
                refine_tempo_period(&events, sample_rate, duration_samples, 120.0, 0.5)
                    .unwrap()
                    .unwrap_or_else(|| {
                        panic!("deviation={deviation} was not accepted for tempo refinement")
                    });
            let estimated_bpm = f64::from(sample_rate) * 60.0 / estimated_period;
            assert!(
                (estimated_bpm - actual_bpm).abs() <= 0.003,
                "deviation={deviation} estimate={estimated_bpm}"
            );
        }
    }

    #[test]
    fn tempo_changes_reduce_constant_grid_consistency() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let offset = 4_320;
        let exact_samples = impulse_train(sample_rate, period, offset, 60);
        let exact = analyze_grid(&exact_samples, sample_rate, period).unwrap();
        let second_period = f64::from(sample_rate) * 60.0 / 121.0;
        let mut changing = vec![0.0; sample_rate as usize * 31];
        for beat in 0..60 {
            let position = if beat < 30 {
                beat as f64 * period + offset as f64
            } else {
                30.0 * period + offset as f64 + (beat - 30) as f64 * second_period
            }
            .round() as usize;
            if position < changing.len() {
                changing[position] = 1.0;
            }
        }
        let result = analyze_grid(&changing, sample_rate, period);
        assert!(result.map_or(true, |result| result.phase_consistency
            < exact.phase_consistency));
    }
}
