use realfft::RealFftPlanner;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectBeatOffsetError {
    InvalidSampleRate,
    InvalidTempo,
    InvalidAnalysisConfig,
    BeatOffsetNotFound,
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
        }
    }
}

impl std::error::Error for DetectBeatOffsetError {}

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
    sample: f64,
    bands: [f32; BAND_COUNT],
    strength: f32,
}

struct FluxAnalysis {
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
    bass_support: f64,
    support: usize,
    coverage: f64,
    evidence_amount: f64,
    onset_reliability: f64,
    band_agreement: f64,
    prominence: f64,
    consistency: f64,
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

struct LowFrequencyEnvelope {
    prefix_energy: Vec<f64>,
    tick_samples: usize,
    sample_count: usize,
    bass_reliability: f64,
}

#[derive(Clone, Copy)]
struct RefinedPhase {
    phase: f64,
    dispersion: f64,
    support: usize,
}

pub fn detect_beat_offset(
    samples: &[f32],
    sample_rate: u32,
    beat_per_minute: f64,
    config: &DetectBeatOffsetConfig,
) -> Result<DetectBeatOffsetResult, DetectBeatOffsetError> {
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
    if samples.len() < 2 || !has_dynamic_audio(samples) {
        return Err(DetectBeatOffsetError::BeatOffsetNotFound);
    }
    let supplied_period = f64::from(sample_rate) * 60.0 / beat_per_minute;
    let analysis_config = AnalysisConfig {
        hop_seconds: config.fft_hop_ms / 1_000.0,
        ..AnalysisConfig::default()
    };
    let flux = spectral_flux(samples, sample_rate, &analysis_config)
        .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?;
    let bass = LowFrequencyEnvelope::new(samples, sample_rate)
        .ok_or(DetectBeatOffsetError::BeatOffsetNotFound)?;
    let result = analyze_beat_offset(
        samples,
        sample_rate,
        supplied_period,
        &analysis_config,
        &flux,
        &bass,
    );
    let refined_period = if config.refine_tempo {
        refine_tempo_period(
            &flux.events,
            sample_rate,
            samples.len(),
            beat_per_minute,
            config.maximum_tempo_deviation_bpm,
        )
    } else {
        None
    };
    let refined = refined_period.and_then(|period| {
        analyze_beat_offset(samples, sample_rate, period, &analysis_config, &flux, &bass)
            .map(|result| (period, result))
    });
    if result.is_none() && refined.is_none() {
        return Err(DetectBeatOffsetError::BeatOffsetNotFound);
    }
    let (estimated_bpm, estimated_offset, tempo_deviation_bpm) = refined
        .map(|(period, result)| {
            let bpm = f64::from(sample_rate) * 60.0 / period;
            (Some(bpm), Some(result.offset), Some(bpm - beat_per_minute))
        })
        .unwrap_or((None, None, None));
    Ok(DetectBeatOffsetResult {
        offset: result.as_ref().map(|result| result.offset),
        confidence: result.as_ref().map(|result| result.confidence),
        alternative_offset: result.as_ref().and_then(|result| result.alternative_offset),
        phase_consistency: result.as_ref().map(|result| result.phase_consistency),
        estimated_bpm,
        estimated_offset,
        tempo_deviation_bpm,
    })
}

fn analyze_beat_offset(
    audio: &[f32],
    sample_rate: u32,
    samples_per_beat: f64,
    config: &AnalysisConfig,
    flux: &FluxAnalysis,
    bass: &LowFrequencyEnvelope,
) -> Option<BeatOffsetEstimate> {
    if audio.len() < 2 {
        return None;
    }
    let folded = fold_evidence(flux, audio.len(), sample_rate, samples_per_beat, config)?;
    let kernel = gaussian_kernel(folded.combined.len(), sample_rate, samples_per_beat, config);
    let smoothed = smooth_circular_with_kernel(&folded.combined, &kernel);
    if smoothed.is_empty() {
        return None;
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
        return None;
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
    let maximum_bass_support = candidates
        .iter()
        .map(|candidate| candidate.bass_support)
        .fold(0.0_f64, f64::max);
    if maximum_bass_support > 1.0e-18 {
        for candidate in &mut candidates {
            let bass_ratio = (candidate.bass_support / maximum_bass_support).clamp(0.0, 1.0);
            candidate.score *= 0.8 + 0.2 * bass_ratio;
        }
    }
    candidates.sort_by(|left, right| right.score.total_cmp(&left.score));
    let best = *candidates.first()?;
    let beat_count = (audio.len() as f64 / samples_per_beat).ceil() as usize;
    if best.support < 2 || beat_count < 2 || best.prominence < 0.08 || max_hist <= 0.0 {
        return None;
    }

    let refined_best = refine_phase(
        audio,
        &flux.events,
        sample_rate,
        samples_per_beat,
        best.phase,
        config,
    );
    let phase = refined_best
        .filter(|refined| refined.support >= 3)
        .map_or(best.phase, |refined| refined.phase);
    let next = candidates.iter().skip(1).find(|candidate| {
        circular_distance(candidate.phase, best.phase, samples_per_beat)
            > f64::from(sample_rate) * 0.02
            && candidate.score >= best.score * 0.55
    });
    let alternative_offset = next.and_then(|candidate| {
        let refined = refine_phase(
            audio,
            &flux.events,
            sample_rate,
            samples_per_beat,
            candidate.phase,
            config,
        )
        .filter(|refined| refined.support >= 3)
        .map_or(candidate.phase, |refined| refined.phase);
        (circular_distance(refined, phase, samples_per_beat) > f64::from(sample_rate) * 0.02)
            .then(|| phase_to_offset(refined, samples_per_beat))
    });
    let second_ratio = next.map_or(0.0, |candidate| {
        (candidate.score / best.score).clamp(0.0, 1.0)
    });
    let discrimination = (1.0 - second_ratio).clamp(0.0, 1.0);
    let refined_quality = refined_best
        .map(|refined| (1.0 - refined.dispersion / (f64::from(sample_rate) * 0.01)).clamp(0.0, 1.0))
        .unwrap_or(0.45);
    let evidence_quality = (0.14 * best.prominence
        + 0.15 * best.band_agreement
        + 0.16 * best.coverage
        + 0.12 * best.evidence_amount
        + 0.16 * best.consistency
        + 0.11 * best.onset_reliability
        + 0.16 * refined_quality)
        .clamp(0.0, 1.0);
    let confidence = (evidence_quality * (0.2 + 0.8 * discrimination)).clamp(0.0, 1.0);
    Some(BeatOffsetEstimate {
        offset: phase_to_offset(phase, samples_per_beat),
        confidence,
        alternative_offset,
        phase_consistency: best.consistency.clamp(0.0, 1.0),
    })
}

fn has_dynamic_audio(audio: &[f32]) -> bool {
    let mut variation = 0.0_f64;
    let mut previous = 0.0_f32;
    for (frame, sample) in audio.iter().enumerate() {
        let current = finite_sample(*sample);
        if frame > 0 {
            let difference = f64::from(current - previous);
            variation += difference * difference;
        }
        previous = current;
    }
    variation.is_finite() && variation > 1.0e-24
}

fn spectral_flux(audio: &[f32], sample_rate: u32, config: &AnalysisConfig) -> Option<FluxAnalysis> {
    let scaled_fft = config.base_fft_size as f64 * f64::from(sample_rate) / config.reference_rate;
    let fft_size = (scaled_fft.round() as usize)
        .clamp(256, 8_192)
        .next_power_of_two();
    let hop = (f64::from(sample_rate) * config.hop_seconds)
        .round()
        .max(1.0) as usize;
    let frame_capacity = audio.len().div_ceil(hop);
    let mut frames = Vec::new();
    frames.try_reserve_exact(frame_capacity).ok()?;

    let mut planner = RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(fft_size);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let window: Vec<f32> = (0..fft_size)
        .map(|index| {
            (0.5 - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / (fft_size - 1) as f64).cos())
                as f32
        })
        .collect();
    let bands_by_bin: Vec<Option<usize>> = (0..output.len())
        .map(|bin| {
            let frequency = bin as f64 * f64::from(sample_rate) / fft_size as f64;
            BANDS_HZ
                .iter()
                .position(|(low, high)| frequency >= *low && frequency < *high)
        })
        .collect();
    let mut previous_log_magnitude = vec![0.0_f32; output.len()];
    let mut band_spectrum_sum = [0.0_f64; BAND_COUNT];
    let mut band_novelty_sum = [0.0_f64; BAND_COUNT];
    let mut first = true;

    for center in (0..audio.len()).step_by(hop) {
        let half = fft_size / 2;
        let frame_start = center.saturating_sub(half);
        let frame_end = center.saturating_add(fft_size - half).min(audio.len());
        let destination_start = half.saturating_sub(center);
        if frame_start == 0 || frame_end == audio.len() {
            input.fill(0.0);
        }
        for (sample_index, sample) in audio.iter().enumerate().take(frame_end).skip(frame_start) {
            let destination_index = destination_start + sample_index - frame_start;
            input[destination_index] = finite_sample(*sample) * window[destination_index];
        }
        fft.process_with_scratch(&mut input, &mut output, &mut scratch)
            .ok()?;
        let frame_maximum = output
            .iter()
            .map(|value| value.norm())
            .fold(0.0_f32, f32::max);
        let mut band_flux = [0.0_f32; BAND_COUNT];
        for bin in 0..output.len() {
            let Some(band) = bands_by_bin[bin] else {
                continue;
            };
            let magnitude = output[bin].norm();
            if magnitude < frame_maximum * 1.0e-6 {
                previous_log_magnitude[bin] = 0.0;
                continue;
            }
            let current = magnitude.ln_1p();
            band_spectrum_sum[band] += f64::from(current);
            if !first {
                let lower = if bin > 0 {
                    previous_log_magnitude[bin - 1]
                } else {
                    previous_log_magnitude[bin]
                };
                let upper = previous_log_magnitude[(bin + 1).min(output.len() - 1)];
                let local_maximum = previous_log_magnitude[bin].max(lower).max(upper);
                if current > local_maximum {
                    let novelty = current - local_maximum;
                    band_flux[band] += novelty;
                    band_novelty_sum[band] += f64::from(novelty);
                }
            }
            previous_log_magnitude[bin] = current;
        }
        first = false;
        frames.push(OnsetFrame {
            sample: center as f64,
            bands: band_flux,
            strength: 0.0,
        });
    }

    let mut active_bands = [false; BAND_COUNT];
    let mut band_reliability = [0.0_f64; BAND_COUNT];
    for (band, active) in active_bands.iter_mut().enumerate() {
        let mut values: Vec<f32> = frames
            .iter()
            .map(|frame| frame.bands[band])
            .filter(|value| value.is_finite())
            .collect();
        let maximum = values.iter().copied().fold(0.0_f32, f32::max);
        if values.len() < 2 || maximum <= 0.0 {
            continue;
        }
        let background = selected_quantile(&mut values, 0.50)?;
        values.retain(|value| *value >= maximum * 1.0e-4);
        if values.len() < 2 {
            continue;
        }
        let upper = selected_quantile(&mut values, 0.90)?;
        let scale = (upper - background).max(upper * 0.08);
        if !scale.is_finite() || scale <= 0.0 {
            continue;
        }
        let contrast = ((upper - background) / upper.max(1.0e-20)).clamp(0.0, 1.0);
        let transient_ratio = band_novelty_sum[band] / band_spectrum_sum[band].max(1.0e-20);
        let total_spectrum = band_spectrum_sum.iter().sum::<f64>().max(1.0e-20);
        let signal_ratio = band_novelty_sum[band] / total_spectrum;
        let reliability = (f64::from(contrast)
            * (transient_ratio / 0.05).clamp(0.0, 1.0)
            * (signal_ratio / 2.5e-4).clamp(0.0, 1.0)) as f32;
        if reliability < 0.08 {
            continue;
        }
        *active = true;
        band_reliability[band] = f64::from(reliability);
        for frame in &mut frames {
            frame.bands[band] = ((frame.bands[band] - background).max(0.0) / scale).clamp(0.0, 4.0);
        }
    }
    let active_weight: f64 = BAND_WEIGHTS
        .iter()
        .enumerate()
        .filter(|(index, _)| active_bands[*index])
        .map(|(index, weight)| *weight * band_reliability[index])
        .sum();
    if active_weight == 0.0 {
        return None;
    }
    for frame in &mut frames {
        frame.strength = (frame
            .bands
            .iter()
            .zip(BAND_WEIGHTS)
            .enumerate()
            .filter(|(index, _)| active_bands[*index])
            .map(|(index, (value, weight))| f64::from(*value) * weight * band_reliability[index])
            .sum::<f64>()
            / active_weight) as f32;
    }
    let events = extract_onset_events(&frames, hop, sample_rate, &active_bands)?;
    Some(FluxAnalysis {
        frames,
        events,
        active_bands,
        band_reliability,
    })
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
) -> Option<Vec<OnsetEvent>> {
    if frames.len() < 3 {
        return Some(Vec::new());
    }
    let mut prefix = Vec::new();
    prefix.try_reserve_exact(frames.len() + 1).ok()?;
    prefix.push(0.0_f64);
    for frame in frames {
        prefix.push(prefix.last().copied()? + f64::from(frame.strength));
    }
    let background_radius = (0.1 * f64::from(sample_rate) / hop as f64).round().max(1.0) as usize;
    let excluded_radius = 2_usize;
    let minimum_separation = (f64::from(sample_rate) * 0.03 / hop as f64)
        .round()
        .max(1.0) as usize;
    let active_count = active_bands.iter().filter(|active| **active).count().max(1) as f32;
    let mut events: Vec<OnsetEvent> = Vec::new();
    events.try_reserve(frames.len() / 8).ok()?;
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
        let event = OnsetEvent {
            sample: frames[index].sample,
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
    Some(events)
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
    for frame in &flux.frames {
        let section = ((frame.sample / section_span).floor() as usize).min(section_count - 1);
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
    for frame in &flux.frames {
        let phase = frame.sample.rem_euclid(period);
        let section = ((frame.sample / section_span).floor() as usize).min(section_count - 1);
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

fn smooth_circular(
    histogram: &[f64],
    sample_rate: u32,
    period: f64,
    config: &AnalysisConfig,
) -> Vec<f64> {
    let kernel = gaussian_kernel(histogram.len(), sample_rate, period, config);
    smooth_circular_with_kernel(histogram, &kernel)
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
    for (index, _) in peaks {
        if selected.len() >= MAX_CANDIDATES {
            break;
        }
        let phase = index as f64 / histogram.len() as f64 * period;
        if histogram[index] < strongest_peak * 0.25 {
            continue;
        }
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
    let bin = (phase / evidence.period * evidence.smoothed.len() as f64).round() as usize
        % evidence.smoothed.len();
    let peak = evidence.smoothed[bin];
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
    let bass_support = low_frequency_attack_support(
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
    let score = 0.32 * normalized_peak
        + 0.17 * prominence
        + 0.13 * band_agreement
        + 0.14 * coverage
        + 0.10 * consistency
        + 0.08 * f64::from(onset_reliability)
        + 0.06 * evidence_amount;
    Candidate {
        phase,
        score,
        bass_support,
        support,
        coverage,
        evidence_amount,
        onset_reliability: f64::from(onset_reliability),
        band_agreement,
        prominence: background,
        consistency,
    }
}

impl LowFrequencyEnvelope {
    fn new(audio: &[f32], sample_rate: u32) -> Option<Self> {
        let tick_samples = (sample_rate / 1_000).max(1) as usize;
        let tick_count = audio.len().div_ceil(tick_samples);
        let mut prefix_energy = Vec::new();
        prefix_energy.try_reserve_exact(tick_count + 1).ok()?;
        prefix_energy.push(0.0);
        let high_pass_alpha = (-std::f64::consts::TAU * 30.0 / f64::from(sample_rate)).exp();
        let low_pass_alpha = (-std::f64::consts::TAU * 180.0 / f64::from(sample_rate)).exp();
        let mut previous_input = 0.0_f64;
        let mut high_pass_state = 0.0_f64;
        let mut low_pass_state = 0.0_f64;
        let mut bucket_energy = 0.0_f64;
        let mut total_input_energy = 0.0_f64;
        let mut total_filtered_energy = 0.0_f64;
        for (index, sample) in audio.iter().enumerate() {
            let input = f64::from(finite_sample(*sample));
            total_input_energy += input * input;
            high_pass_state = high_pass_alpha * (high_pass_state + input - previous_input);
            previous_input = input;
            low_pass_state =
                (1.0 - low_pass_alpha) * high_pass_state + low_pass_alpha * low_pass_state;
            let filtered_energy = low_pass_state * low_pass_state;
            bucket_energy += filtered_energy;
            total_filtered_energy += filtered_energy;
            if (index + 1) % tick_samples == 0 || index + 1 == audio.len() {
                let bucket_start = index + 1 - (index % tick_samples + 1);
                let bucket_len = index + 1 - bucket_start;
                let mean = bucket_energy / bucket_len as f64;
                let tick_fraction = bucket_len as f64 / tick_samples as f64;
                prefix_energy.push(prefix_energy.last().copied()? + mean * tick_fraction);
                bucket_energy = 0.0;
            }
        }
        Some(Self {
            prefix_energy,
            tick_samples,
            sample_count: audio.len(),
            bass_reliability: (((total_filtered_energy / total_input_energy.max(1.0e-24)).sqrt()
                - 0.01)
                / 0.20)
                .clamp(0.0, 1.0),
        })
    }

    fn integral_at(&self, sample_position: f64) -> f64 {
        let tick_position =
            sample_position.clamp(0.0, self.sample_count as f64) / self.tick_samples as f64;
        let index = tick_position.floor() as usize;
        let fraction = tick_position - index as f64;
        let Some(current) = self.prefix_energy.get(index).copied() else {
            return self.prefix_energy.last().copied().unwrap_or(0.0);
        };
        let Some(next) = self.prefix_energy.get(index + 1).copied() else {
            return current;
        };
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

fn low_frequency_attack_support(
    envelope: &LowFrequencyEnvelope,
    duration_samples: f64,
    phase: f64,
    period: f64,
    sample_rate: u32,
) -> f64 {
    let radius = f64::from(sample_rate) * 0.015;
    let beat_count = (duration_samples / period).ceil() as usize;
    let mut total = 0.0;
    let mut events = 0_usize;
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
        total += ((after - before).max(0.0) / background).clamp(0.0, 1.0);
        events += 1;
    }
    if events == 0 {
        0.0
    } else {
        total / events as f64 * envelope.bass_reliability
    }
}

fn candidate_support(
    flux: &FluxAnalysis,
    duration_samples: f64,
    phase: f64,
    period: f64,
    sample_rate: u32,
) -> (usize, usize, f32) {
    let beat_count = (duration_samples / period).ceil() as usize;
    let mut active_beats = vec![false; beat_count];
    let mut supported_beats = vec![false; beat_count];
    let support_radius = f64::from(sample_rate) * 0.03;
    let mut reliability_sum = 0.0_f64;
    let mut reliability_count = 0_usize;
    for event in &flux.events {
        if event.strength * event.reliability < 0.25 {
            continue;
        }
        let beat = ((event.sample - phase) / period).round();
        if beat < 0.0 || beat >= beat_count as f64 {
            continue;
        }
        let predicted = phase + beat * period;
        let beat_index = beat as usize;
        active_beats[beat_index] = true;
        if (event.sample - predicted).abs() <= support_radius {
            supported_beats[beat_index] = true;
            reliability_sum += f64::from(event.reliability);
            reliability_count += 1;
        }
    }
    let support = supported_beats
        .iter()
        .filter(|supported| **supported)
        .count();
    let active = active_beats.iter().filter(|active| **active).count();
    let reliability = if reliability_count > 0 {
        (reliability_sum / reliability_count as f64) as f32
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
) -> Option<f64> {
    let duration_seconds = duration_samples as f64 / f64::from(sample_rate);
    if maximum_deviation_bpm <= 0.0
        || duration_seconds < 60.0
        || events.len() < 24
        || events.last()?.sample - events.first()?.sample < f64::from(sample_rate) * 30.0
    {
        return None;
    }
    let section_count = 8_usize;
    let section_span = duration_samples as f64 / section_count as f64;
    let mut section_totals = vec![0.0_f64; section_count];
    let mut section_counts = vec![0_usize; section_count];
    for event in events {
        let section = ((event.sample / section_span).floor() as usize).min(section_count - 1);
        let weight = f64::from(event.strength * event.reliability);
        section_totals[section] += weight;
        section_counts[section] += 1;
    }
    let weights: Vec<f64> = events
        .iter()
        .map(|event| {
            let section = ((event.sample / section_span).floor() as usize).min(section_count - 1);
            if section_totals[section] <= 0.0 || section_counts[section] < 2 {
                0.0
            } else {
                f64::from(event.strength * event.reliability) / section_totals[section]
                    * (section_counts[section] as f64 / 8.0).sqrt().min(1.0)
            }
        })
        .collect();
    let steps = 100_i32;
    let step_bpm = maximum_deviation_bpm / f64::from(steps);
    let mut scores = Vec::with_capacity((steps * 2 + 1) as usize);
    for step in -steps..=steps {
        let bpm = supplied_bpm + f64::from(step) * step_bpm;
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let bins = (period / (f64::from(sample_rate) * 0.005))
            .ceil()
            .clamp(128.0, 4_096.0) as usize;
        let mut histogram = vec![0.0_f64; bins];
        let mut total_weight = 0.0_f64;
        for (event, weight) in events.iter().zip(&weights) {
            if *weight <= 0.0 {
                continue;
            }
            add_interpolated(
                &mut histogram,
                event.sample.rem_euclid(period),
                period,
                *weight,
            );
            total_weight += *weight;
        }
        if total_weight <= 0.0 {
            scores.push(0.0);
            continue;
        }
        let smoothed = smooth_circular(&histogram, sample_rate, period, &AnalysisConfig::default());
        let maximum = smoothed.iter().copied().fold(0.0_f64, f64::max);
        scores.push(maximum / total_weight);
    }
    let best_index = scores
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))?
        .0;
    let supplied_index = steps as usize;
    let supplied_score = scores[supplied_index];
    let best_score = scores[best_index];
    if best_index == supplied_index || best_score < supplied_score * 1.02 {
        return None;
    }
    let offset_steps = best_index as f64 - supplied_index as f64;
    let interpolation = if best_index > 0 && best_index + 1 < scores.len() {
        let left = scores[best_index - 1];
        let center = scores[best_index];
        let right = scores[best_index + 1];
        let denominator = left - 2.0 * center + right;
        if denominator.abs() > 1.0e-12 {
            (0.5 * (left - right) / denominator).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let estimate = supplied_bpm + (offset_steps + interpolation) * step_bpm;
    (estimate.is_finite() && (estimate - supplied_bpm).abs() <= maximum_deviation_bpm)
        .then(|| f64::from(sample_rate) * 60.0 / estimate)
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
    audio: &[f32],
    events: &[OnsetEvent],
    sample_rate: u32,
    period: f64,
    phase: f64,
    config: &AnalysisConfig,
) -> Option<RefinedPhase> {
    let search = (f64::from(sample_rate) * config.refinement_seconds).round() as isize;
    let window = (f64::from(sample_rate) * 0.001).round().max(1.0) as usize;
    let beat_count = (audio.len() as f64 / period).ceil() as usize;
    let mut candidates = Vec::new();
    let search_capacity = (search as usize).saturating_mul(2).saturating_add(1);
    let mut rises = Vec::with_capacity(search_capacity);
    let mut edges = Vec::with_capacity(search_capacity);
    let mut event_cursor = 0_usize;
    for beat in 0..beat_count {
        let predicted = beat as f64 * period + phase;
        if predicted >= audio.len() as f64 {
            break;
        }
        while event_cursor < events.len() && events[event_cursor].sample < predicted - search as f64
        {
            event_cursor += 1;
        }
        let has_onset = events[event_cursor..]
            .iter()
            .take_while(|event| event.sample <= predicted + search as f64)
            .any(|event| event.reliability >= 0.25);
        if !has_onset {
            continue;
        }
        let left = ((predicted.round() as isize) - search).max(0) as usize;
        let right = ((predicted.round() as isize) + search)
            .min(audio.len().saturating_sub(1) as isize)
            .max(0) as usize;
        let Some((position, strength)) =
            strongest_transient(audio, left, right, window, &mut rises, &mut edges)
        else {
            continue;
        };
        if strength > 1.0e-18 {
            candidates.push((position as f64 - predicted, strength));
        }
    }
    if candidates.len() < 3 {
        return None;
    }
    let preliminary = weighted_median(&candidates)?;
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
        return None;
    }
    let correction = weighted_median(&accepted)?;
    let accepted_deviations: Vec<f64> = accepted
        .iter()
        .map(|(displacement, _)| (displacement - correction).abs())
        .collect();
    let dispersion = median(accepted_deviations).unwrap_or(0.0);
    Some(RefinedPhase {
        phase: (phase + correction).rem_euclid(period),
        dispersion,
        support: accepted.len(),
    })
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

    struct BeatGridConfig {
        sample_rate: u32,
        beat_per_minute: f64,
    }

    impl BeatGridConfig {
        fn new(sample_rate: u32, beat_per_minute: f64) -> Self {
            Self {
                sample_rate,
                beat_per_minute,
            }
        }
    }

    fn detect_beat_offset(
        samples: &[f32],
        grid: &BeatGridConfig,
    ) -> Result<BeatOffsetEstimate, DetectBeatOffsetError> {
        let result = super::detect_beat_offset(
            samples,
            grid.sample_rate,
            grid.beat_per_minute,
            &DetectBeatOffsetConfig::default(),
        )?;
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

    fn impulse_train(sample_rate: u32, period: f64, offset: usize, beats: usize) -> Vec<f32> {
        let end =
            (beats as f64 * period + offset as f64 + f64::from(sample_rate) * 0.05).ceil() as usize;
        let mut samples = vec![0.0; end];
        for beat in 0..beats {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            if position < samples.len() {
                samples[position] = 1.0;
            }
        }
        samples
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

    fn config_from_period(sample_rate: u32, samples_per_beat: f64) -> BeatGridConfig {
        BeatGridConfig::new(
            sample_rate,
            f64::from(sample_rate) * 60.0 / samples_per_beat,
        )
    }

    fn circular_error(actual: u32, expected: usize, period: f64) -> f64 {
        let difference = (actual as f64 - expected as f64).abs();
        difference.min(period - difference)
    }

    fn assert_offset(sample_rate: u32, bpm: f64, offset: usize, tolerance_ms: f64) {
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let samples = impulse_train(sample_rate, period, offset, 24);
        let result = detect_beat_offset(&samples, &BeatGridConfig::new(sample_rate, bpm))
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
            let result = detect_beat_offset(&samples, &config_from_period(48_000, period)).unwrap();
            assert!(circular_error(result.offset, offset, period) <= 48.0);
        }
    }

    #[test]
    fn rejects_silence_dc_and_invalid_parameters() {
        assert!(
            detect_beat_offset(&vec![0.0; 96_000], &config_from_period(48_000, 24_000.0)).is_err()
        );
        assert!(
            detect_beat_offset(&vec![0.25; 96_000], &config_from_period(48_000, 24_000.0)).is_err()
        );
        assert!(
            detect_beat_offset(&[1.0, 0.0, f32::NAN], &config_from_period(48_000, f64::NAN))
                .is_err()
        );
        assert!(detect_beat_offset(&[1.0, 0.0], &config_from_period(0, 2.0)).is_err());
        assert!(detect_beat_offset(&[1.0, 0.0], &BeatGridConfig::new(7_999, 120.0)).is_err());
        assert!(detect_beat_offset(&[1.0, 0.0], &BeatGridConfig::new(192_001, 120.0)).is_err());
        assert!(detect_beat_offset(&[1.0, 0.0], &BeatGridConfig::new(48_000, 19.9)).is_err());
        assert!(detect_beat_offset(&[1.0, 0.0], &BeatGridConfig::new(48_000, 300.1)).is_err());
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
                super::detect_beat_offset(&[1.0, 0.0], 48_000, 120.0, &config,),
                Err(DetectBeatOffsetError::InvalidAnalysisConfig)
            ));
        }
        for invalid_period in [0.0, -1.0, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                detect_beat_offset(&[1.0, 0.0], &config_from_period(48_000, invalid_period))
                    .is_err()
            );
        }
        assert!(detect_beat_offset(&[], &config_from_period(48_000, 24_000.0)).is_err());
        assert!(detect_beat_offset(&[1.0, 0.0], &config_from_period(48_000, 24_000.0)).is_err());
        let mut pad = vec![0.0; 48_000 * 4];
        for (index, sample) in pad.iter_mut().enumerate() {
            *sample = 0.2 * (std::f32::consts::TAU * 220.0 * index as f32 / 48_000.0).sin();
        }
        assert!(detect_beat_offset(&pad, &config_from_period(48_000, 24_000.0)).is_err());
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn returns_a_usable_confidence_score() {
        let samples = impulse_train(48_000, 24_000.0, 4_320, 32);
        let result = detect_beat_offset(&samples, &config_from_period(48_000, 24_000.0)).unwrap();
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
            let result =
                detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
            let error = circular_error(result.offset, offset, period);
            assert!(
                error <= 96.0,
                "kind={kind} offset={} error={error}",
                result.offset
            );
        }
    }

    #[test]
    fn beat_grid_wins_over_strong_offbeat_hats_and_syncopation() {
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
        assert!(
            circular_error(result.offset, offset, period) <= 144.0,
            "result={result:?}"
        );
    }

    #[test]
    fn lower_bass_supported_phase_wins_over_louder_offbeat_hats() {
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 48.0);
        assert!(result.alternative_offset.is_some());
        assert!(result.confidence < 0.8);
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn isolated_nonfinite_samples_do_not_corrupt_phase_folding() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let mut samples = impulse_train(sample_rate, period, 4_320, 24);
        samples[10_000] = f32::NAN;
        samples[80_000] = f32::INFINITY;
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
        assert!(circular_error(result.offset, 4_320, period) <= 48.0);
    }

    #[test]
    fn incorrect_tempo_reduces_section_phase_consistency() {
        let sample_rate = 48_000;
        let actual_period = 24_000.0;
        let offset = 4_320;
        let samples = impulse_train(sample_rate, actual_period, offset, 40);
        let exact =
            detect_beat_offset(&samples, &config_from_period(sample_rate, actual_period)).unwrap();
        let drifted = detect_beat_offset(
            &samples,
            &config_from_period(sample_rate, actual_period * 1.005),
        );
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
            let result =
                detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
            assert!(circular_error(result.offset, 4_320, period) <= 48.0);
        }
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
            let result =
                detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&ambiguous, &config_from_period(sample_rate, period)).unwrap();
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
            let result =
                detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result =
            detect_beat_offset(&samples, &config_from_period(sample_rate, period)).unwrap();
        assert!(circular_error(result.offset, offset, period) <= 144.0);
        assert!(result.confidence > 0.25);
    }

    #[test]
    fn stationary_and_random_noise_do_not_receive_high_confidence() {
        let sample_rate = 48_000;
        let period = 24_000.0;
        let config = config_from_period(sample_rate, period);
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
            let result = detect_beat_offset(samples, &config);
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
        let result = detect_beat_offset(&transients, &config);
        assert!(result.map_or(true, |result| result.confidence < 0.5));
    }

    #[test]
    fn optional_tempo_refinement_returns_a_separate_refined_grid() {
        let sample_rate = 48_000;
        let actual_bpm = 120.1;
        let supplied_bpm = 120.0;
        let period = f64::from(sample_rate) * 60.0 / actual_bpm;
        let offset = 4_320;
        let beats = 360;
        let samples = impulse_train(sample_rate, period, offset, beats);
        let default_result = super::detect_beat_offset(
            &samples,
            sample_rate,
            supplied_bpm,
            &DetectBeatOffsetConfig::default(),
        )
        .unwrap();
        assert!(default_result.estimated_bpm.is_none());
        let result = super::detect_beat_offset(
            &samples,
            sample_rate,
            supplied_bpm,
            &DetectBeatOffsetConfig {
                refine_tempo: true,
                ..DetectBeatOffsetConfig::default()
            },
        )
        .unwrap();
        let estimate = result.estimated_bpm.unwrap();
        assert!(
            (estimate - actual_bpm).abs() <= 0.02,
            "estimated_bpm={estimate}"
        );
        assert!(result.estimated_offset.is_some());
        assert!(result.tempo_deviation_bpm.unwrap().abs() <= 0.5);
    }

    #[test]
    fn tempo_refinement_requires_long_term_evidence_and_respects_the_bound() {
        let sample_rate = 48_000;
        let actual_bpm = 120.5;
        let period = f64::from(sample_rate) * 60.0 / actual_bpm;
        let short = impulse_train(sample_rate, period, 4_320, 40);
        let config = DetectBeatOffsetConfig {
            refine_tempo: true,
            ..DetectBeatOffsetConfig::default()
        };
        let short_result = super::detect_beat_offset(&short, sample_rate, 120.0, &config).unwrap();
        assert!(short_result.estimated_bpm.is_none());
        let long = impulse_train(sample_rate, period, 4_320, 360);
        let bounded = super::detect_beat_offset(&long, sample_rate, 120.0, &config).unwrap();
        assert!(bounded.estimated_bpm.is_some());
        assert!((bounded.tempo_deviation_bpm.unwrap()).abs() <= 0.5);

        let long_period = f64::from(sample_rate) * 60.0 / 120.1;
        let ten_minutes = impulse_train(sample_rate, long_period, 4_320, 1_200);
        let refined = super::detect_beat_offset(&ten_minutes, sample_rate, 120.0, &config).unwrap();
        assert!((refined.estimated_bpm.unwrap() - 120.1).abs() <= 0.01);
        assert!(refined.estimated_offset.is_some());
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
        let exact =
            detect_beat_offset(&exact_samples, &config_from_period(sample_rate, period)).unwrap();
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
        let result = detect_beat_offset(&changing, &config_from_period(sample_rate, period));
        assert!(result.map_or(true, |result| result.phase_consistency
            < exact.phase_consistency));
    }
}
