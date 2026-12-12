use realfft::RealFftPlanner;
use std::fmt;

const EPSILON: f32 = 1.0e-9;
const MAX_INPUT_RATE: u32 = 768_000;
const MIN_OUTPUT_RATE: u32 = 8_000;
const MAX_OUTPUT_RATE: u32 = 192_000;

#[derive(Debug, Clone)]
pub struct ProcessVoiceCueConfig {
    pub attack: f32,
    pub release: f32,
    pub punch: f32,
    pub tightness: f32,
    pub target_anchor_ms: f32,
    pub anchor_correction_ms: f32,
    pub target_rms_db: f32,
    pub peak_ceiling_db: f32,
    pub preserve_consonants: bool,
    pub enable_time_compression: bool,
    pub output_sample_rate: u32,
}

impl Default for ProcessVoiceCueConfig {
    fn default() -> Self {
        Self {
            attack: 0.90,
            release: 0.90,
            punch: 0.70,
            tightness: 0.80,
            target_anchor_ms: 50.0,
            anchor_correction_ms: 0.0,
            target_rms_db: -18.0,
            peak_ceiling_db: -1.0,
            preserve_consonants: true,
            enable_time_compression: true,
            output_sample_rate: 48_000,
        }
    }
}

impl ProcessVoiceCueConfig {
    pub fn natural() -> Self {
        Self {
            attack: 0.40,
            release: 0.40,
            punch: 0.30,
            tightness: 0.30,
            ..Self::default()
        }
    }

    pub fn tight() -> Self {
        Self {
            attack: 0.75,
            release: 0.80,
            punch: 0.60,
            tightness: 0.70,
            ..Self::default()
        }
    }

    pub fn hard() -> Self {
        Self {
            attack: 1.0,
            release: 1.0,
            punch: 0.90,
            tightness: 0.95,
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), ProcessVoiceCueError> {
        for (name, value) in [
            ("attack", self.attack),
            ("release", self.release),
            ("punch", self.punch),
            ("tightness", self.tightness),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(ProcessVoiceCueError::InvalidConfiguration(format!(
                    "{name} must be finite and between 0 and 1"
                )));
            }
        }
        if !self.target_anchor_ms.is_finite()
            || !(0.0..=5_000.0).contains(&self.target_anchor_ms)
            || !self.anchor_correction_ms.is_finite()
            || !(-5_000.0..=5_000.0).contains(&self.anchor_correction_ms)
        {
            return Err(ProcessVoiceCueError::InvalidConfiguration(
                "anchor target and correction must be finite and within 5000 ms".into(),
            ));
        }
        if !self.target_rms_db.is_finite() || !(-90.0..=0.0).contains(&self.target_rms_db) {
            return Err(ProcessVoiceCueError::InvalidConfiguration(
                "target_rms_db must be between -90 and 0 dBFS".into(),
            ));
        }
        if !self.peak_ceiling_db.is_finite() || !(-24.0..=0.0).contains(&self.peak_ceiling_db) {
            return Err(ProcessVoiceCueError::InvalidConfiguration(
                "peak_ceiling_db must be between -24 and 0 dBFS".into(),
            ));
        }
        if !(MIN_OUTPUT_RATE..=MAX_OUTPUT_RATE).contains(&self.output_sample_rate) {
            return Err(ProcessVoiceCueError::InvalidConfiguration(format!(
                "output_sample_rate must be between {MIN_OUTPUT_RATE} and {MAX_OUTPUT_RATE} Hz"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProcessVoiceCueError {
    EmptyInput,
    Decode(String),
    InvalidAudio(String),
    InvalidConfiguration(String),
    OutputTooLarge,
}

impl fmt::Display for ProcessVoiceCueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(formatter, "input audio is empty"),
            Self::Decode(message) => write!(formatter, "audio decoding failed: {message}"),
            Self::InvalidAudio(message) => write!(formatter, "invalid audio: {message}"),
            Self::InvalidConfiguration(message) => {
                write!(formatter, "invalid configuration: {message}")
            }
            Self::OutputTooLarge => write!(formatter, "processed WAV exceeds the RIFF size limit"),
        }
    }
}

impl std::error::Error for ProcessVoiceCueError {}

#[derive(Debug, Clone)]
pub struct ProcessVoiceCueResult {
    pub bytes: Vec<u8>,
    pub original_duration_ms: f32,
    pub processed_duration_ms: f32,
    pub original_anchor_ms: f32,
    pub processed_anchor_ms: f32,
    pub verified_anchor_ms: f32,
    pub anchor_confidence: f32,
    pub peak_db: f32,
    pub rms_db: f32,
    pub needs_review: bool,
    pub review_reasons: Vec<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub time_compression_ratio: f32,
    pub rms_target_met: bool,
}

#[derive(Clone)]
struct Audio {
    sample_rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

impl Audio {
    fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }
}

#[derive(Clone)]
struct EnvelopeAnalysis {
    peak: f32,
    activity_start: usize,
    activity_end: usize,
    anchor: usize,
    confidence: f32,
}

struct EnvelopeFeatures<'a> {
    rms: &'a [f32],
    fast: &'a [f32],
    slow: &'a [f32],
    positive_rise: &'a [f32],
}

pub fn process_voice_cue(
    input: &[u8],
    config: &ProcessVoiceCueConfig,
) -> Result<ProcessVoiceCueResult, ProcessVoiceCueError> {
    config.validate()?;
    if input.is_empty() {
        return Err(ProcessVoiceCueError::EmptyInput);
    }
    let mut audio = decode_audio(input)?;
    if audio.sample_rate == 0 || audio.sample_rate > MAX_INPUT_RATE || audio.channels == 0 {
        return Err(ProcessVoiceCueError::InvalidAudio(
            "sample rate or channel count is outside supported limits".into(),
        ));
    }
    if audio.samples.is_empty() || !audio.samples.len().is_multiple_of(audio.channels) {
        return Err(ProcessVoiceCueError::InvalidAudio(
            "decoded audio has no complete frames".into(),
        ));
    }
    for sample in &mut audio.samples {
        if !sample.is_finite() {
            *sample = 0.0;
        }
        *sample = sample.clamp(-1.0, 1.0);
    }
    let original_duration_ms = frames_to_ms(audio.frames(), audio.sample_rate);
    if audio.sample_rate != config.output_sample_rate {
        audio = resample(audio, config.output_sample_rate)?;
    }
    remove_dc_offset(&mut audio);
    let original_analysis = analyze(&audio);
    let original_anchor_ms = frames_to_ms(original_analysis.anchor, audio.sample_rate);
    let active_len = original_analysis
        .activity_end
        .saturating_sub(original_analysis.activity_start);
    if original_analysis.peak < 1.0e-6
        || active_len < milliseconds_to_frames(5.0, audio.sample_rate)
    {
        return Err(ProcessVoiceCueError::InvalidAudio(
            "audio contains insufficient meaningful activity".into(),
        ));
    }

    let preroll = milliseconds_to_frames(5.0, audio.sample_rate);
    let postroll = milliseconds_to_frames(10.0, audio.sample_rate);
    let trim_start = original_analysis.activity_start.saturating_sub(preroll);
    let trim_end = (original_analysis.activity_end + postroll).min(audio.frames());
    let mut trimmed = slice_frames(&audio, trim_start, trim_end);
    let relative_anchor = analyze(&trimmed).anchor;
    let desired_anchor_ms = (config.target_anchor_ms + config.anchor_correction_ms).max(0.0);
    let desired_anchor_frames = milliseconds_to_frames(desired_anchor_ms, audio.sample_rate);
    let mut compression_ratio = 1.0_f32;
    let mut compression_limited = false;

    if config.enable_time_compression
        && config.tightness > 0.0
        && relative_anchor > desired_anchor_frames
    {
        let wanted_shrink = relative_anchor - desired_anchor_frames;
        let prefix_limit = ((relative_anchor as f32) * 0.36).floor() as usize;
        let ratio_limit = ((1.0 + 0.65 * config.tightness) * 1000.0).round() as usize;
        let maximum_shrink = relative_anchor
            .saturating_sub(relative_anchor.saturating_mul(1000) / ratio_limit.max(1));
        let safe_shrink = prefix_limit.min(maximum_shrink);
        let applied_shrink = ((wanted_shrink as f32) * config.tightness).round() as usize;
        let shrink = applied_shrink.min(safe_shrink);
        compression_limited = shrink < wanted_shrink;
        if shrink > milliseconds_to_frames(5.0, audio.sample_rate)
            && relative_anchor >= milliseconds_to_frames(45.0, audio.sample_rate)
        {
            trimmed = compress_prefix(trimmed, relative_anchor, shrink)?;
            compression_ratio = relative_anchor as f32 / (relative_anchor - shrink) as f32;
        } else if wanted_shrink > milliseconds_to_frames(15.0, audio.sample_rate) {
            compression_limited = true;
        }
    }

    let detected_before_alignment = analyze(&trimmed);
    let anchor_before_alignment = detected_before_alignment.anchor;
    let mut mapped_anchor = anchor_before_alignment;
    if anchor_before_alignment < desired_anchor_frames {
        let padding = desired_anchor_frames - anchor_before_alignment;
        trimmed = prepend_silence(trimmed, padding)?;
        mapped_anchor += padding;
    }

    let mut aligned = trimmed;
    apply_attack_and_dynamics(&mut aligned, mapped_anchor, config);
    shorten_release(&mut aligned, config.release, config.preserve_consonants);

    let final_analysis_before_gain = analyze(&aligned);
    let active_start = final_analysis_before_gain.activity_start;
    let active_end = final_analysis_before_gain
        .activity_end
        .max(active_start + 1);
    let active_level = active_rms(&aligned, active_start, active_end);
    let desired_rms = 10.0_f32.powf(config.target_rms_db / 20.0);
    let requested_gain = if active_level > EPSILON {
        desired_rms / active_level
    } else {
        1.0
    };
    let ceiling = 10.0_f32.powf(config.peak_ceiling_db / 20.0);
    let current_peak = peak(&aligned, active_start, active_end);
    let peak_limited_gain = if current_peak > EPSILON {
        (ceiling / current_peak).min(requested_gain)
    } else {
        requested_gain
    };
    for sample in &mut aligned.samples {
        *sample = (*sample * peak_limited_gain).clamp(-ceiling, ceiling);
    }
    anti_click_fades(&mut aligned, 0.75, 1.5);

    let final_analysis = analyze(&aligned);
    let final_start = final_analysis.activity_start;
    let final_end = final_analysis.activity_end.max(final_start + 1);
    let final_rms = active_rms(&aligned, final_start, final_end);
    let final_peak = peak(&aligned, 0, aligned.frames());
    let processed_anchor_ms = frames_to_ms(mapped_anchor, aligned.sample_rate);
    let verified_anchor_ms = frames_to_ms(final_analysis.anchor, aligned.sample_rate);
    let deviation = (processed_anchor_ms - desired_anchor_ms).abs();
    let verification_disagreement = (verified_anchor_ms - processed_anchor_ms).abs();
    let anchor_confidence = final_analysis
        .confidence
        .min(detected_before_alignment.confidence);
    let rms_db = amplitude_db(final_rms);
    let rms_target_met = (rms_db - config.target_rms_db).abs() <= 1.5;
    let mut review_reasons = Vec::new();
    if anchor_confidence < 0.24 {
        review_reasons.push("low_anchor_confidence".to_string());
    }
    if deviation > 10.0 {
        review_reasons.push("anchor_target_deviation".to_string());
    }
    if verification_disagreement > 15.0 {
        review_reasons.push("waveform_anchor_disagreement".to_string());
    }
    if compression_limited {
        review_reasons.push("time_compression_safe_limit_reached".to_string());
    }
    if final_end.saturating_sub(final_start) < milliseconds_to_frames(20.0, aligned.sample_rate) {
        review_reasons.push("insufficient_meaningful_speech".to_string());
    }
    if !rms_target_met {
        review_reasons.push("rms_target_limited_by_peak_ceiling".to_string());
    }
    let needs_review = !review_reasons.is_empty();
    let processed_duration_ms = frames_to_ms(aligned.frames(), aligned.sample_rate);
    let bytes = encode_wav_24(&aligned)?;

    Ok(ProcessVoiceCueResult {
        bytes,
        original_duration_ms,
        processed_duration_ms,
        original_anchor_ms,
        processed_anchor_ms,
        verified_anchor_ms,
        anchor_confidence,
        peak_db: amplitude_db(final_peak),
        rms_db,
        needs_review,
        review_reasons,
        sample_rate: aligned.sample_rate,
        channels: u16::try_from(aligned.channels).map_err(|_| {
            ProcessVoiceCueError::InvalidAudio("channel count exceeds WAV limits".into())
        })?,
        time_compression_ratio: compression_ratio,
        rms_target_met,
    })
}

fn decode_audio(input: &[u8]) -> Result<Audio, ProcessVoiceCueError> {
    let decoded = if input.len() >= 12
        && input.get(0..4) == Some(b"RIFF")
        && input.get(8..12) == Some(b"WAVE")
    {
        crate::sample::decode_wave(input)
    } else {
        crate::sample::decode_mp3(input.to_vec())
    }
    .map_err(|error| ProcessVoiceCueError::Decode(error.to_string()))?;
    Ok(Audio {
        sample_rate: decoded.0,
        channels: usize::from(decoded.1),
        samples: decoded.2,
    })
}

fn resample(audio: Audio, output_rate: u32) -> Result<Audio, ProcessVoiceCueError> {
    let input_frames = audio.frames();
    let output_frames = ((input_frames as f64 * f64::from(output_rate)
        / f64::from(audio.sample_rate))
    .round() as usize)
        .max(1);
    let output_len = output_frames
        .checked_mul(audio.channels)
        .ok_or(ProcessVoiceCueError::OutputTooLarge)?;
    if output_len > (u32::MAX as usize / 3).saturating_sub(64) {
        return Err(ProcessVoiceCueError::OutputTooLarge);
    }
    let mut samples = vec![0.0; output_len];
    let ratio = f64::from(audio.sample_rate) / f64::from(output_rate);
    let cutoff = (f64::from(output_rate) / f64::from(audio.sample_rate)).min(1.0) * 0.94;
    let radius = if cutoff < 0.999 { 32_i64 } else { 16_i64 };
    let mut accumulators = vec![0.0_f64; audio.channels];
    for output_frame in 0..output_frames {
        let position = output_frame as f64 * ratio;
        let center = position.floor() as i64;
        let mut weight_sum = 0.0_f64;
        accumulators.fill(0.0);
        for tap in (center - radius + 1)..=(center + radius) {
            if tap < 0 || tap >= input_frames as i64 {
                continue;
            }
            let distance = position - tap as f64;
            let normalized = distance / radius as f64;
            if normalized.abs() >= 1.0 {
                continue;
            }
            let sinc = if distance.abs() < 1.0e-12 {
                cutoff
            } else {
                let argument = std::f64::consts::PI * distance * cutoff;
                argument.sin() / (std::f64::consts::PI * distance)
            };
            let window = 0.42
                + 0.5 * (std::f64::consts::PI * normalized).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * normalized).cos();
            let weight = sinc * window;
            weight_sum += weight;
            let input_offset = tap as usize * audio.channels;
            for (channel, accumulator) in accumulators.iter_mut().enumerate() {
                *accumulator += f64::from(audio.samples[input_offset + channel]) * weight;
            }
        }
        let output_offset = output_frame * audio.channels;
        if weight_sum.abs() > 1.0e-12 {
            for (channel, value) in accumulators.iter().copied().enumerate() {
                samples[output_offset + channel] = (value / weight_sum) as f32;
            }
        }
    }
    Ok(Audio {
        sample_rate: output_rate,
        channels: audio.channels,
        samples,
    })
}

fn remove_dc_offset(audio: &mut Audio) {
    let frames = audio.frames();
    if frames < 2 {
        return;
    }
    let mut means = vec![0.0_f64; audio.channels];
    for frame in 0..frames {
        let offset = frame * audio.channels;
        for (channel, mean) in means.iter_mut().enumerate() {
            *mean += f64::from(audio.samples[offset + channel]);
        }
    }
    for mean in &mut means {
        *mean /= frames as f64;
    }
    for frame in 0..frames {
        let offset = frame * audio.channels;
        for (channel, mean) in means.iter().enumerate() {
            audio.samples[offset + channel] =
                (audio.samples[offset + channel] - *mean as f32).clamp(-1.0, 1.0);
        }
    }
}

fn analyze(audio: &Audio) -> EnvelopeAnalysis {
    let hop = ((audio.sample_rate as usize) / 1_000).max(1);
    let window = milliseconds_to_frames(5.0, audio.sample_rate).max(1);
    let frames = audio.frames();
    let frame_count = frames.div_ceil(hop).max(1);
    let mut prefix = Vec::with_capacity(frames + 1);
    prefix.push(0.0_f64);
    for frame in 0..frames {
        let magnitude = linked_magnitude(audio, frame);
        prefix.push(prefix.last().copied().unwrap_or(0.0) + f64::from(magnitude * magnitude));
    }
    let mut rms = Vec::with_capacity(frame_count);
    for index in 0..frame_count {
        let center = index * hop;
        let start = center.saturating_sub(window / 2);
        let end = (center + window / 2 + 1).min(frames);
        let count = end.saturating_sub(start).max(1);
        rms.push(((prefix[end] - prefix[start]) / count as f64).sqrt() as f32);
    }
    let fast = moving_average(&rms, 2.0);
    let slow = moving_average(&rms, 30.0);
    let smooth = moving_average(&rms, 3.0);
    let mut positive_rise = vec![0.0; frame_count];
    for index in 1..frame_count {
        positive_rise[index] =
            (fast[index] - fast[index - 1]).max(0.0) + (fast[index] - slow[index]).max(0.0) * 0.08;
    }
    let peak_value = smooth.iter().copied().fold(0.0_f32, f32::max);
    let mut sorted = smooth.clone();
    sorted.sort_by(f32::total_cmp);
    let floor_index = (sorted.len() as f32 * 0.12).floor() as usize;
    let noise_floor = sorted.get(floor_index).copied().unwrap_or(0.0);
    let start_threshold = (peak_value * 0.010).max(noise_floor * 3.5).max(1.0e-7);
    let end_threshold = (peak_value * 0.0056).max(noise_floor * 2.2).max(7.0e-8);
    let minimum_active = milliseconds_to_frames(5.0, audio.sample_rate)
        .div_ceil(hop)
        .max(1);
    let mut start = None;
    let mut active_end = 0;
    let mut run = 0;
    for (index, level) in smooth.iter().copied().enumerate() {
        if start.is_none() {
            if level >= start_threshold {
                run += 1;
                if run >= minimum_active {
                    start = Some(index + 1 - minimum_active);
                    active_end = index;
                }
            } else {
                run = 0;
            }
        } else if level >= end_threshold {
            active_end = index;
        }
    }
    let start_index = start.unwrap_or(0);
    let start_sample = start_index * hop;
    let end_sample = if start.is_some() {
        ((active_end + 1) * hop).min(frames)
    } else {
        frames
    };
    let anchor = if start.is_some() && peak_value > EPSILON {
        detect_anchor(
            audio,
            &EnvelopeFeatures {
                rms: &rms,
                fast: &fast,
                slow: &slow,
                positive_rise: &positive_rise,
            },
            hop,
            start_index,
            peak_value,
        )
    } else {
        (start_sample, 0.0)
    };
    EnvelopeAnalysis {
        peak: peak_value,
        activity_start: start_sample.min(frames),
        activity_end: end_sample.max(start_sample).min(frames),
        anchor: anchor.0.min(frames),
        confidence: anchor.1,
    }
}

fn detect_anchor(
    audio: &Audio,
    envelope: &EnvelopeFeatures<'_>,
    hop: usize,
    start_index: usize,
    peak_value: f32,
) -> (usize, f32) {
    let end_index = (start_index + milliseconds_to_frames(150.0, audio.sample_rate).div_ceil(hop))
        .min(envelope.rms.len().saturating_sub(1));
    if end_index <= start_index {
        return (start_index * hop, 0.1);
    }
    let mut planner = RealFftPlanner::<f32>::new();
    let fft_size = (audio.sample_rate as usize / 45)
        .next_power_of_two()
        .clamp(512, 4096);
    let fft = planner.plan_fft_forward(fft_size);
    let mut input = fft.make_input_vec();
    let mut spectrum = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let window: Vec<f32> = (0..fft_size)
        .map(|index| {
            (0.5 - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / (fft_size - 1) as f64).cos())
                as f32
        })
        .collect();
    let candidates: Vec<usize> = (start_index..=end_index)
        .step_by(5_usize.div_ceil(1))
        .collect();
    let mut features = Vec::with_capacity(candidates.len());
    let mut max_rise = 0.0_f32;
    let mut max_relative = 0.0_f32;
    let mut max_vowel = 0.0_f32;
    for &candidate in &candidates {
        let center = candidate * hop;
        let mut bands = [0.0_f64; 4];
        for channel in 0..audio.channels {
            input.fill(0.0);
            for (sample_index, value) in input.iter_mut().enumerate() {
                let frame = center as i128 + sample_index as i128 - (fft_size / 2) as i128;
                if (0..audio.frames() as i128).contains(&frame) {
                    *value = audio.samples[frame as usize * audio.channels + channel]
                        * window[sample_index];
                }
            }
            if fft
                .process_with_scratch(&mut input, &mut spectrum, &mut scratch)
                .is_err()
            {
                continue;
            }
            for (bin, value) in spectrum.iter().enumerate() {
                let frequency = bin as f32 * audio.sample_rate as f32 / fft_size as f32;
                let band = if (80.0..300.0).contains(&frequency) {
                    Some(0)
                } else if (300.0..1_000.0).contains(&frequency) {
                    Some(1)
                } else if (1_000.0..3_000.0).contains(&frequency) {
                    Some(2)
                } else if (3_000.0..10_000.0).contains(&frequency) {
                    Some(3)
                } else {
                    None
                };
                if let Some(band) = band {
                    bands[band] += f64::from(value.norm_sqr());
                }
            }
        }
        let total: f64 = bands.iter().sum();
        let vowel_energy = if total > 0.0 {
            ((bands[0] * 0.55 + bands[1] + bands[2] * 0.8) / total).sqrt() as f32
        } else {
            0.0
        };
        let relative = (envelope.rms[candidate] / peak_value).clamp(0.0, 1.0);
        let positive_rise = (envelope.positive_rise[candidate]
            / (envelope.fast[candidate] + envelope.slow[candidate] + EPSILON))
            .clamp(0.0, 1.0);
        let voicing = voicing_score(audio, center, fft_size / 2);
        max_rise = max_rise.max(positive_rise);
        max_relative = max_relative.max(relative);
        max_vowel = max_vowel.max(vowel_energy);
        features.push((candidate, positive_rise, vowel_energy, voicing, relative));
    }
    let scored: Vec<(usize, f32, f32, f32)> = features
        .into_iter()
        .map(|(index, rise, vowel, voicing, relative)| {
            let score = 0.35 * rise / max_rise.max(EPSILON)
                + 0.30 * vowel / max_vowel.max(EPSILON)
                + 0.20 * voicing
                + 0.15 * relative / max_relative.max(EPSILON);
            (index, score, voicing, relative)
        })
        .collect();
    let Some((best_index, best_score, _, _)) = scored
        .iter()
        .copied()
        .max_by(|left, right| left.1.total_cmp(&right.1))
    else {
        return (start_index * hop, 0.1);
    };
    let mut alternatives: Vec<(usize, f32)> = scored
        .iter()
        .filter(|candidate| candidate.0.abs_diff(best_index) > 12)
        .map(|candidate| (candidate.0, candidate.1))
        .collect();
    alternatives.sort_by(|left, right| right.1.total_cmp(&left.1));
    let next_distinct = alternatives.first().map_or(0.0, |candidate| candidate.1);
    let discrimination = ((best_score - next_distinct) / best_score.max(EPSILON)).clamp(0.0, 1.0);
    let confidence = (0.35 + 0.65 * discrimination).clamp(0.0, 1.0);
    let selected = scored
        .iter()
        .find(|candidate| {
            candidate.2 >= 0.18 && candidate.3 >= 0.12 && candidate.1 >= best_score * 0.65
        })
        .or_else(|| {
            scored
                .iter()
                .find(|candidate| candidate.1 >= best_score * 0.82)
        })
        .map_or(best_index, |candidate| candidate.0);
    (selected * hop, confidence)
}

fn voicing_score(audio: &Audio, center: usize, window: usize) -> f32 {
    let start = center.saturating_sub(window / 2);
    let end = (start + window).min(audio.frames());
    if end.saturating_sub(start) < 64 {
        return 0.0;
    }
    let stride = (audio.sample_rate as usize).div_ceil(12_000).max(1);
    let minimum_lag = (audio.sample_rate as usize / stride / 400).max(1);
    let maximum_lag = (audio.sample_rate as usize / stride / 70).min((end - start - 1) / stride);
    let mut best = 0.0_f32;
    for lag in minimum_lag..=maximum_lag {
        let mut correlation = 0.0_f64;
        let mut left_energy = 0.0_f64;
        let mut right_energy = 0.0_f64;
        let frame_lag = lag * stride;
        for frame in (start..end - frame_lag).step_by(stride) {
            for channel in 0..audio.channels {
                let left = f64::from(audio.samples[frame * audio.channels + channel]);
                let right =
                    f64::from(audio.samples[(frame + frame_lag) * audio.channels + channel]);
                correlation += left * right;
                left_energy += left * left;
                right_energy += right * right;
            }
        }
        if left_energy > EPSILON as f64 && right_energy > EPSILON as f64 {
            best = best.max((correlation / (left_energy * right_energy).sqrt()) as f32);
        }
    }
    best.clamp(0.0, 1.0)
}

fn moving_average(values: &[f32], window_ms: f32) -> Vec<f32> {
    if values.is_empty() {
        return Vec::new();
    }
    let radius = (window_ms / 2.0).round() as usize;
    (0..values.len())
        .map(|index| {
            let start = index.saturating_sub(radius);
            let end = (index + radius + 1).min(values.len());
            values[start..end].iter().sum::<f32>() / (end - start) as f32
        })
        .collect()
}

fn linked_magnitude(audio: &Audio, frame: usize) -> f32 {
    let offset = frame * audio.channels;
    (audio.samples[offset..offset + audio.channels]
        .iter()
        .map(|sample| sample * sample)
        .sum::<f32>()
        / audio.channels as f32)
        .sqrt()
}

fn compress_prefix(
    mut audio: Audio,
    anchor: usize,
    shrink: usize,
) -> Result<Audio, ProcessVoiceCueError> {
    let prefix_frames = anchor.min(audio.frames());
    if prefix_frames < 64 || shrink == 0 || shrink >= prefix_frames {
        return Ok(audio);
    }
    let output_frames = prefix_frames - shrink;
    let mut stretch =
        signalsmith_stretch::Stretch::preset_default(audio.channels as u32, audio.sample_rate);
    let mut compressed = vec![0.0; output_frames * audio.channels];
    let input_len = prefix_frames * audio.channels;
    stretch.exact(&audio.samples[..input_len], &mut compressed);
    let tail_start = input_len;
    let mut result = compressed;
    result.extend_from_slice(&audio.samples[tail_start..]);
    audio.samples = result;
    Ok(audio)
}

fn slice_frames(audio: &Audio, start: usize, end: usize) -> Audio {
    let start = start.min(audio.frames());
    let end = end.max(start).min(audio.frames());
    Audio {
        sample_rate: audio.sample_rate,
        channels: audio.channels,
        samples: audio.samples[start * audio.channels..end * audio.channels].to_vec(),
    }
}

fn prepend_silence(mut audio: Audio, frames: usize) -> Result<Audio, ProcessVoiceCueError> {
    let new_len = audio
        .samples
        .len()
        .checked_add(
            frames
                .checked_mul(audio.channels)
                .ok_or(ProcessVoiceCueError::OutputTooLarge)?,
        )
        .ok_or(ProcessVoiceCueError::OutputTooLarge)?;
    if new_len > u32::MAX as usize / 3 {
        return Err(ProcessVoiceCueError::OutputTooLarge);
    }
    let mut samples = vec![0.0; frames * audio.channels];
    samples.append(&mut audio.samples);
    audio.samples = samples;
    Ok(audio)
}

fn apply_attack_and_dynamics(audio: &mut Audio, anchor: usize, config: &ProcessVoiceCueConfig) {
    let frames = audio.frames();
    if frames == 0 {
        return;
    }
    let attack_samples = milliseconds_to_frames(2.0, audio.sample_rate).max(1);
    let slow_samples = milliseconds_to_frames(30.0, audio.sample_rate).max(1);
    let compressor_attack = milliseconds_to_frames(15.0, audio.sample_rate).max(1);
    let compressor_release = milliseconds_to_frames(50.0, audio.sample_rate).max(1);
    let attack_region = milliseconds_to_frames(30.0, audio.sample_rate);
    let active_peak = (0..frames)
        .map(|frame| linked_magnitude(audio, frame))
        .fold(0.0, f32::max);
    let active_level = active_rms(audio, 0, frames).max(EPSILON);
    let threshold = active_level * 1.4;
    let mut fast = 0.0_f32;
    let mut slow = 0.0_f32;
    let mut compressor_level = 0.0_f32;
    let mut gain_smoother = 1.0_f32;
    let gain_alpha =
        1.0 - (-1.0 / milliseconds_to_frames(1.5, audio.sample_rate).max(1) as f32).exp();
    for frame in 0..frames {
        let magnitude = linked_magnitude(audio, frame);
        let fast_alpha = 1.0 - (-1.0 / attack_samples as f32).exp();
        let slow_alpha = 1.0 - (-1.0 / slow_samples as f32).exp();
        fast += fast_alpha * (magnitude - fast);
        slow += slow_alpha * (magnitude - slow);
        let comp_samples = if magnitude > compressor_level {
            compressor_attack
        } else {
            compressor_release
        };
        let comp_alpha = 1.0 - (-1.0 / comp_samples as f32).exp();
        compressor_level += comp_alpha * (magnitude - compressor_level);
        let transient = ((fast - slow) / (slow + active_peak * 0.005 + EPSILON)).clamp(0.0, 1.0);
        let distance = frame.abs_diff(anchor);
        let focus = if distance <= attack_region {
            1.0 - distance as f32 / (attack_region + 1) as f32
        } else {
            0.0
        };
        let speech_gate = (magnitude / (active_peak * 0.03 + EPSILON)).clamp(0.0, 1.0);
        let attack_db = config.attack * focus * speech_gate * transient * 6.0;
        let transient_db = config.punch * speech_gate * transient * 3.0;
        let input_db = amplitude_db(compressor_level);
        let threshold_db = amplitude_db(threshold);
        let over_db = (input_db - threshold_db).max(0.0);
        let compression_db = over_db * (2.0 / 3.0) * config.punch;
        let raw_gain = 10.0_f32.powf(((attack_db + transient_db).min(9.0) - compression_db) / 20.0);
        gain_smoother += gain_alpha * (raw_gain - gain_smoother);
        let offset = frame * audio.channels;
        for channel in 0..audio.channels {
            audio.samples[offset + channel] *= gain_smoother;
        }
    }
}

fn shorten_release(audio: &mut Audio, strength: f32, preserve_consonants: bool) {
    if strength <= 0.0 || audio.frames() < milliseconds_to_frames(30.0, audio.sample_rate) {
        return;
    }
    let analysis = analyze(audio);
    let end = analysis.activity_end.min(audio.frames());
    let tail_window = milliseconds_to_frames(250.0, audio.sample_rate);
    let tail_start = end.saturating_sub(tail_window);
    if end.saturating_sub(tail_start) < milliseconds_to_frames(20.0, audio.sample_rate) {
        return;
    }
    let mut peak_frame = tail_start;
    let mut tail_peak = 0.0_f32;
    for frame in tail_start..end {
        let magnitude = linked_magnitude(audio, frame);
        if magnitude > tail_peak {
            peak_frame = frame;
            tail_peak = magnitude;
        }
    }
    if tail_peak <= EPSILON || peak_frame >= end.saturating_sub(1) {
        return;
    }
    let threshold = tail_peak * 0.25;
    let confirm = milliseconds_to_frames(18.0, audio.sample_rate).max(1);
    let mut crossing = None;
    for frame in peak_frame..end.saturating_sub(confirm) {
        if linked_magnitude(audio, frame) <= threshold
            && (frame..frame + confirm)
                .all(|candidate| linked_magnitude(audio, candidate) <= threshold * 1.25)
        {
            crossing = Some(frame);
            break;
        }
    }
    let Some(crossing) = crossing else {
        return;
    };
    let high_frequency_activity = (crossing..end).any(|frame| {
        let offset = frame * audio.channels;
        let mut energy = 0.0_f32;
        let mut high = 0.0_f32;
        for channel in 0..audio.channels {
            let current = audio.samples[offset + channel];
            let previous = if frame > 0 {
                audio.samples[(frame - 1) * audio.channels + channel]
            } else {
                0.0
            };
            energy += current * current;
            high += (current - previous) * (current - previous);
        }
        energy > (tail_peak * 0.015).powi(2) * audio.channels as f32
            && high > energy * if preserve_consonants { 0.45 } else { 0.8 }
    });
    if high_frequency_activity && preserve_consonants {
        return;
    }
    let release_ms = 60.0 - strength * 52.0;
    let release_frames = milliseconds_to_frames(release_ms, audio.sample_rate).max(1);
    if end.saturating_sub(crossing)
        <= release_frames + milliseconds_to_frames(3.0, audio.sample_rate)
    {
        return;
    }
    let cutoff = (crossing + release_frames).min(audio.frames());
    let fade = milliseconds_to_frames(2.0, audio.sample_rate).min(cutoff);
    if fade > 0 {
        for frame in cutoff.saturating_sub(fade)..cutoff {
            let progress = (frame - cutoff.saturating_sub(fade)) as f32 / fade as f32;
            let gain = 0.5 * (1.0 + (std::f32::consts::PI * progress).cos());
            let offset = frame * audio.channels;
            for channel in 0..audio.channels {
                audio.samples[offset + channel] *= gain;
            }
        }
    }
    audio.samples.truncate(cutoff * audio.channels);
}

fn anti_click_fades(audio: &mut Audio, start_ms: f32, end_ms: f32) {
    let frames = audio.frames();
    if frames < 2 {
        return;
    }
    let start_count = milliseconds_to_frames(start_ms, audio.sample_rate).min(frames / 2);
    let end_count = milliseconds_to_frames(end_ms, audio.sample_rate).min(frames / 2);
    for frame in 0..start_count {
        let progress = (frame + 1) as f32 / (start_count + 1) as f32;
        let gain = 0.5 - 0.5 * (std::f32::consts::PI * progress).cos();
        for channel in 0..audio.channels {
            audio.samples[frame * audio.channels + channel] *= gain;
        }
    }
    for offset in 0..end_count {
        let progress = (offset + 1) as f32 / (end_count + 1) as f32;
        let gain = 0.5 + 0.5 * (std::f32::consts::PI * progress).cos();
        let frame = frames - end_count + offset;
        for channel in 0..audio.channels {
            audio.samples[frame * audio.channels + channel] *= gain;
        }
    }
}

fn active_rms(audio: &Audio, start: usize, end: usize) -> f32 {
    let start = start.min(audio.frames());
    let end = end.max(start).min(audio.frames());
    if end <= start {
        return 0.0;
    }
    let sum = audio.samples[start * audio.channels..end * audio.channels]
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum::<f64>();
    (sum / ((end - start) * audio.channels) as f64).sqrt() as f32
}

fn peak(audio: &Audio, start: usize, end: usize) -> f32 {
    let start = start.min(audio.frames());
    let end = end.max(start).min(audio.frames());
    audio.samples[start * audio.channels..end * audio.channels]
        .iter()
        .map(|sample| sample.abs())
        .fold(0.0_f32, f32::max)
}

fn encode_wav_24(audio: &Audio) -> Result<Vec<u8>, ProcessVoiceCueError> {
    let data_len = audio
        .samples
        .len()
        .checked_mul(3)
        .filter(|length| *length <= u32::MAX as usize)
        .ok_or(ProcessVoiceCueError::OutputTooLarge)?;
    let channels = u16::try_from(audio.channels).map_err(|_| {
        ProcessVoiceCueError::InvalidAudio("channel count exceeds WAV limits".into())
    })?;
    let block_align = channels
        .checked_mul(3)
        .ok_or(ProcessVoiceCueError::OutputTooLarge)?;
    let byte_rate = audio
        .sample_rate
        .checked_mul(u32::from(block_align))
        .ok_or(ProcessVoiceCueError::OutputTooLarge)?;
    let riff_size = 36_u32
        .checked_add(u32::try_from(data_len).map_err(|_| ProcessVoiceCueError::OutputTooLarge)?)
        .ok_or(ProcessVoiceCueError::OutputTooLarge)?;
    let mut bytes = Vec::with_capacity(44 + data_len);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&riff_size.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&audio.sample_rate.to_le_bytes());
    bytes.extend_from_slice(&byte_rate.to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&24_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data_len as u32).to_le_bytes());
    let mut random = 0x7f4a_7c15_u32;
    for sample in &audio.samples {
        let first = dither(&mut random);
        let second = dither(&mut random);
        let value = ((*sample).clamp(-1.0, 1.0) * 8_388_607.0 + first - second)
            .round()
            .clamp(-8_388_608.0, 8_388_607.0) as i32;
        let packed = value.to_le_bytes();
        bytes.extend_from_slice(&packed[..3]);
    }
    Ok(bytes)
}

fn dither(state: &mut u32) -> f32 {
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*state as f32 / u32::MAX as f32) / 2.0
}

fn frames_to_ms(frames: usize, sample_rate: u32) -> f32 {
    frames as f32 * 1_000.0 / sample_rate as f32
}

fn milliseconds_to_frames(milliseconds: f32, sample_rate: u32) -> usize {
    (milliseconds.max(0.0) * sample_rate as f32 / 1_000.0).round() as usize
}

fn amplitude_db(amplitude: f32) -> f32 {
    if amplitude <= 1.0e-6 {
        -120.0
    } else {
        20.0 * amplitude.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_cue(sample_rate: u32, channels: usize) -> Audio {
        let frames = sample_rate as usize * 420 / 1_000;
        let mut samples = vec![0.0; frames * channels];
        let mut random = 0x1234_5678_u32;
        for frame in 0..frames {
            let time = frame as f32 / sample_rate as f32;
            let voiced = if (0.070..0.245).contains(&time) {
                let attack = ((time - 0.070) / 0.018).clamp(0.0, 1.0);
                0.28 * attack * (2.0 * std::f32::consts::PI * 218.0 * time).sin()
            } else if (0.245..0.310).contains(&time) {
                let decay = (-(time - 0.245) * 28.0).exp();
                0.12 * decay * (2.0 * std::f32::consts::PI * 218.0 * time).sin()
            } else {
                0.0
            };
            let unvoiced = if (0.040..0.052).contains(&time) || (0.310..0.328).contains(&time) {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (random as f32 / u32::MAX as f32 - 0.5) * 0.08
            } else {
                0.0
            };
            let sample = voiced + unvoiced;
            for channel in 0..channels {
                let polarity = if channels == 2 && channel == 1 {
                    -1.0
                } else {
                    1.0
                };
                samples[frame * channels + channel] = sample * polarity;
            }
        }
        Audio {
            sample_rate,
            channels,
            samples,
        }
    }

    #[test]
    fn presets_and_invalid_configuration_are_checked() {
        assert_eq!(ProcessVoiceCueConfig::natural().attack, 0.40);
        assert_eq!(ProcessVoiceCueConfig::tight().tightness, 0.70);
        assert_eq!(ProcessVoiceCueConfig::hard().release, 1.0);
        let invalid = ProcessVoiceCueConfig {
            attack: f32::NAN,
            ..ProcessVoiceCueConfig::default()
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn empty_invalid_and_silent_audio_are_rejected_without_panicking() {
        assert_eq!(
            process_voice_cue(&[], &ProcessVoiceCueConfig::default()).unwrap_err(),
            ProcessVoiceCueError::EmptyInput
        );
        let silent = Audio {
            sample_rate: 48_000,
            channels: 1,
            samples: vec![0.0; 9_600],
        };
        let input = encode_wav_24(&silent).unwrap();
        assert!(matches!(
            process_voice_cue(&input, &ProcessVoiceCueConfig::default()),
            Err(ProcessVoiceCueError::InvalidAudio(_))
        ));
        assert!(matches!(
            process_voice_cue(b"not audio", &ProcessVoiceCueConfig::default()),
            Err(ProcessVoiceCueError::Decode(_))
        ));
    }

    #[test]
    fn analysis_finds_leading_silence_without_stereo_phase_cancellation() {
        let mono = synthetic_cue(48_000, 1);
        let stereo = synthetic_cue(48_000, 2);
        let mono_result = analyze(&mono);
        let stereo_result = analyze(&stereo);
        assert!((mono_result.activity_start as i64 - 2_000).unsigned_abs() < 500);
        assert!(stereo_result.peak > 0.1);
        assert!(stereo_result.anchor > stereo_result.activity_start);
    }

    #[test]
    fn configured_rate_is_encoded_as_24_bit_wav_and_processing_is_deterministic() {
        let source = synthetic_cue(32_000, 1);
        let input = encode_wav_24(&source).unwrap();
        let original = input.clone();
        let config = ProcessVoiceCueConfig::default();
        let first = process_voice_cue(&input, &config).unwrap();
        let second = process_voice_cue(&input, &config).unwrap();
        assert_eq!(input, original);
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(&first.bytes[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(first.bytes[24..28].try_into().unwrap()),
            48_000
        );
        assert_eq!(
            u16::from_le_bytes(first.bytes[34..36].try_into().unwrap()),
            24
        );
        let (_, channels, decoded) = crate::sample::decode_wave(&first.bytes).unwrap();
        assert_eq!(channels, 1);
        assert!(decoded.iter().all(|sample| sample.is_finite()));
        let allowed_peak = 10.0_f32.powf(config.peak_ceiling_db / 20.0) + 1.0e-5;
        assert!(
            decoded
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0, f32::max)
                <= allowed_peak
        );
    }

    #[test]
    fn disabled_attack_dynamics_and_release_are_transparent() {
        let mut audio = synthetic_cue(48_000, 1);
        let original = audio.samples.clone();
        let config = ProcessVoiceCueConfig {
            attack: 0.0,
            punch: 0.0,
            release: 0.0,
            ..ProcessVoiceCueConfig::default()
        };
        apply_attack_and_dynamics(&mut audio, 3_000, &config);
        shorten_release(&mut audio, config.release, config.preserve_consonants);
        assert_eq!(audio.samples, original);
    }

    #[test]
    fn release_control_shortens_a_long_exponential_tail() {
        let rate = 48_000;
        let samples = (0..rate as usize / 2)
            .map(|frame| {
                let time = frame as f32 / rate as f32;
                let envelope = if time < 0.10 {
                    0.35
                } else {
                    0.35 * (-(time - 0.10) * 18.0).exp()
                };
                envelope * (2.0 * std::f32::consts::PI * 190.0 * time).sin()
            })
            .collect::<Vec<_>>();
        let mut audio = Audio {
            sample_rate: rate,
            channels: 1,
            samples,
        };
        let original_frames = audio.frames();
        shorten_release(&mut audio, 0.9, true);
        assert!(audio.frames() < original_frames);
        assert!(audio.frames() > rate as usize / 10);
    }

    #[test]
    fn release_control_preserves_a_quiet_high_frequency_final_consonant() {
        let rate = 48_000;
        let mut random = 0x9876_5432_u32;
        let samples = (0..rate as usize * 2 / 5)
            .map(|frame| {
                let time = frame as f32 / rate as f32;
                if time < 0.18 {
                    0.25 * (2.0 * std::f32::consts::PI * 205.0 * time).sin()
                } else if time < 0.28 {
                    0.25 * (-(time - 0.18) * 24.0).exp()
                        * (2.0 * std::f32::consts::PI * 205.0 * time).sin()
                } else if (0.28..0.31).contains(&time) {
                    random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (random as f32 / u32::MAX as f32 - 0.5) * 0.04
                } else {
                    0.0
                }
            })
            .collect::<Vec<_>>();
        let mut audio = Audio {
            sample_rate: rate,
            channels: 1,
            samples,
        };
        let original_frames = audio.frames();
        shorten_release(&mut audio, 1.0, true);
        assert_eq!(audio.frames(), original_frames);
        assert!(
            audio.samples[rate as usize * 29 / 100..rate as usize * 31 / 100]
                .iter()
                .any(|sample| sample.abs() > 0.0)
        );
    }

    #[test]
    fn activity_analysis_keeps_separated_regions_in_the_same_cue() {
        let rate = 48_000;
        let mut audio = Audio {
            sample_rate: rate,
            channels: 1,
            samples: vec![0.0; rate as usize / 2],
        };
        for frame in 2_000..6_000 {
            audio.samples[frame] =
                0.2 * (2.0 * std::f32::consts::PI * 180.0 * frame as f32 / rate as f32).sin();
        }
        for frame in 12_000..16_000 {
            audio.samples[frame] =
                0.12 * (2.0 * std::f32::consts::PI * 250.0 * frame as f32 / rate as f32).sin();
        }
        let result = analyze(&audio);
        assert!(result.activity_start < 2_500);
        assert!(result.activity_end > 15_000);
    }

    #[test]
    fn pitch_preserving_prefix_compression_keeps_a_sustained_tone_near_its_pitch() {
        let rate = 48_000;
        let mut audio = Audio {
            sample_rate: rate,
            channels: 1,
            samples: (0..rate as usize / 5)
                .map(|frame| {
                    0.4 * (2.0 * std::f32::consts::PI * 220.0 * frame as f32 / rate as f32).sin()
                })
                .collect(),
        };
        audio = compress_prefix(audio, 8_000, 2_000).unwrap();
        let start = 2_000;
        let end = 5_500;
        let crossings: Vec<usize> = (start + 1..end)
            .filter(|frame| audio.samples[frame - 1] <= 0.0 && audio.samples[*frame] > 0.0)
            .collect();
        let mean_period = crossings
            .windows(2)
            .map(|pair| (pair[1] - pair[0]) as f32)
            .sum::<f32>()
            / (crossings.len().saturating_sub(1)).max(1) as f32;
        let estimated_pitch = rate as f32 / mean_period;
        assert!(
            (estimated_pitch - 220.0).abs() < 18.0,
            "pitch={estimated_pitch}"
        );
    }

    #[test]
    fn resampling_preserves_duration_and_channel_linkage() {
        let source = synthetic_cue(24_000, 2);
        let converted = resample(source.clone(), 48_000).unwrap();
        assert_eq!(converted.channels, 2);
        assert!(
            (converted.frames() as f32 / 48_000.0 - source.frames() as f32 / 24_000.0).abs()
                < 1.0 / 48_000.0
        );
        for frame in 0..converted.frames() {
            assert!(
                (converted.samples[frame * 2] + converted.samples[frame * 2 + 1]).abs() < 1.0e-5
            );
        }
    }
}
