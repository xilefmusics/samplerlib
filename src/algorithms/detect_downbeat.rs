const FEATURE_COUNT: usize = 5;
const CHROMA_BINS: usize = 60;
const CHROMA_PITCH_CLASSES: usize = 12;
const MAX_OPENING_BEATS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectDownbeatConfig {
    pub beats_per_bar: u8,
    pub maximum_origin_beats: u8,
}

impl Default for DetectDownbeatConfig {
    fn default() -> Self {
        Self {
            beats_per_bar: 4,
            maximum_origin_beats: 16,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectDownbeatResult {
    pub offset_beats_till_first_bar: i64,
    pub confidence: f32,
    pub bar_phase_confidence: f32,
    pub bar_origin_confidence: f32,
    pub candidate_probability: f32,
    pub alternative_offset_beats_till_first_bar: Option<i64>,
    pub alternative_confidence: Option<f32>,
    pub alternative_candidate_probability: Option<f32>,
    pub opposite_sign_offset_beats_till_first_bar: Option<i64>,
    pub opposite_sign_candidate_probability: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectDownbeatError {
    InvalidSampleRate,
    InvalidTempo,
    InvalidBeatOffset,
    InvalidConfiguration,
    InvalidAudio,
    InsufficientAudio,
    SampleCountOverflow,
}

impl std::fmt::Display for DetectDownbeatError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidSampleRate => "sample rate must be between 8000 and 192000 Hz",
            Self::InvalidTempo => "beats per minute must be finite and within the supported range",
            Self::InvalidBeatOffset => "beat offset must be less than one beat",
            Self::InvalidConfiguration => "downbeat configuration is outside supported limits",
            Self::InvalidAudio => "audio contains a non-finite sample",
            Self::InsufficientAudio => "audio does not contain a complete beat interval",
            Self::SampleCountOverflow => "audio sample count overflowed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for DetectDownbeatError {}

#[derive(Clone, Copy, Default)]
struct BeatFeature {
    values: [f64; FEATURE_COUNT],
    chroma: [f64; CHROMA_PITCH_CLASSES],
    duration: u64,
}

pub struct DownbeatStreamAnalyzer {
    sample_rate: u32,
    samples_per_beat: f64,
    beat_offset_samples: u32,
    config: DetectDownbeatConfig,
    sample_count: u64,
    next_beat_index: u64,
    current_beat_index: Option<u64>,
    current_feature: BeatFeature,
    pre_beat_feature: Option<BeatFeature>,
    attack_samples: u64,
    low_pass: f64,
    previous_sample: f64,
    input_energy: f64,
    attack_energy: f64,
    attack_low_energy: f64,
    attack_flux: f64,
    chroma_sample_limit: u64,
    chroma_sample_count: u64,
    chroma_coefficients: Vec<f64>,
    chroma_q1: Vec<f64>,
    chroma_q2: Vec<f64>,
    previous_chroma: [f64; CHROMA_PITCH_CLASSES],
    has_previous_chroma: bool,
    group: Vec<BeatFeature>,
    phase_scores: Vec<f64>,
    phase_group_wins: Vec<usize>,
    phase_feature_sums: Vec<[f64; FEATURE_COUNT]>,
    phase_feature_counts: Vec<u64>,
    phase_groups: usize,
    opening_activity: Vec<f64>,
    opening_features: Vec<BeatFeature>,
    activity_sum: f64,
    activity_count: u64,
}

impl DownbeatStreamAnalyzer {
    pub fn new(
        sample_rate: u32,
        bpm: f64,
        beat_offset_samples: u32,
        config: &DetectDownbeatConfig,
    ) -> Result<Self, DetectDownbeatError> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(DetectDownbeatError::InvalidSampleRate);
        }
        if !bpm.is_finite() || !(20.0..=400.0).contains(&bpm) {
            return Err(DetectDownbeatError::InvalidTempo);
        }
        let samples_per_beat = f64::from(sample_rate) * 60.0 / bpm;
        if f64::from(beat_offset_samples) >= samples_per_beat {
            return Err(DetectDownbeatError::InvalidBeatOffset);
        }
        if !(2..=12).contains(&config.beats_per_bar)
            || config.maximum_origin_beats < config.beats_per_bar
            || config.maximum_origin_beats > 32
        {
            return Err(DetectDownbeatError::InvalidConfiguration);
        }
        let meter = usize::from(config.beats_per_bar);
        let chroma_coefficients = (0..CHROMA_BINS)
            .map(|index| {
                let frequency = 55.0 * 2.0_f64.powf(index as f64 / 12.0);
                2.0 * (std::f64::consts::TAU * frequency / f64::from(sample_rate)).cos()
            })
            .collect::<Vec<_>>();
        let chroma_sample_limit = (samples_per_beat * 0.45).round().max(64.0) as u64;
        Ok(Self {
            sample_rate,
            samples_per_beat,
            beat_offset_samples,
            config: *config,
            sample_count: 0,
            next_beat_index: 0,
            current_beat_index: None,
            current_feature: BeatFeature::default(),
            pre_beat_feature: None,
            attack_samples: (samples_per_beat * 0.18).round().max(1.0) as u64,
            low_pass: 0.0,
            previous_sample: 0.0,
            input_energy: 0.0,
            attack_energy: 0.0,
            attack_low_energy: 0.0,
            attack_flux: 0.0,
            chroma_sample_limit,
            chroma_sample_count: 0,
            chroma_q1: vec![0.0; CHROMA_BINS],
            chroma_q2: vec![0.0; CHROMA_BINS],
            chroma_coefficients,
            previous_chroma: [0.0; CHROMA_PITCH_CLASSES],
            has_previous_chroma: false,
            group: Vec::with_capacity(meter * 4),
            phase_scores: vec![0.0; meter],
            phase_group_wins: vec![0; meter],
            phase_feature_sums: vec![[0.0; FEATURE_COUNT]; meter],
            phase_feature_counts: vec![0; meter],
            phase_groups: 0,
            opening_activity: Vec::with_capacity(MAX_OPENING_BEATS),
            opening_features: Vec::with_capacity(MAX_OPENING_BEATS),
            activity_sum: 0.0,
            activity_count: 0,
        })
    }

    pub fn process_chunk(&mut self, samples: &[f32]) -> Result<(), DetectDownbeatError> {
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(DetectDownbeatError::InvalidAudio);
        }
        let end = self
            .sample_count
            .checked_add(samples.len() as u64)
            .ok_or(DetectDownbeatError::SampleCountOverflow)?;
        let alpha = 1.0 - (-std::f64::consts::TAU * 160.0 / f64::from(self.sample_rate)).exp();
        for sample in samples {
            let index = self.sample_count;
            while index >= self.beat_boundary(self.next_beat_index)? {
                if self.current_beat_index.is_some() {
                    self.finish_beat();
                } else if self.current_feature.duration > 0 {
                    self.finish_pre_beat();
                }
                self.current_beat_index = Some(self.next_beat_index);
                self.next_beat_index = self
                    .next_beat_index
                    .checked_add(1)
                    .ok_or(DetectDownbeatError::SampleCountOverflow)?;
                self.current_feature = BeatFeature::default();
                self.input_energy = 0.0;
                self.attack_energy = 0.0;
                self.attack_low_energy = 0.0;
                self.attack_flux = 0.0;
                self.chroma_sample_count = 0;
                self.chroma_q1.fill(0.0);
                self.chroma_q2.fill(0.0);
            }
            if self.current_beat_index.is_some() || index < self.beat_boundary(0)? {
                let value = f64::from(*sample).clamp(-8.0, 8.0);
                self.low_pass += alpha * (value - self.low_pass);
                let high = value - self.low_pass;
                self.input_energy += value * value;
                let within_beat = match self.current_beat_index {
                    Some(beat_index) => index - self.beat_boundary(beat_index)?,
                    None => index,
                };
                if within_beat < self.attack_samples {
                    self.attack_energy += value * value;
                    self.attack_low_energy += self.low_pass * self.low_pass;
                    self.attack_flux += (value - self.previous_sample).abs() + high.abs() * 0.1;
                }
                if self.chroma_sample_count < self.chroma_sample_limit {
                    self.update_chroma(value);
                }
                self.current_feature.duration = self.current_feature.duration.saturating_add(1);
                self.previous_sample = value;
            }
            self.sample_count += 1;
        }
        self.sample_count = end;
        Ok(())
    }

    pub fn finalize(mut self) -> Result<DetectDownbeatResult, DetectDownbeatError> {
        if self.sample_count == 0 {
            return Err(DetectDownbeatError::InsufficientAudio);
        }
        if self.current_beat_index.is_some() {
            self.finish_beat();
        }
        self.finish_group();
        if self.activity_count < u64::from(self.config.beats_per_bar) {
            return Err(DetectDownbeatError::InsufficientAudio);
        }
        let (phase, phase_confidence) = self.best_phase();
        let meter = i64::from(self.config.beats_per_bar);
        let max_origin = i64::from(self.config.maximum_origin_beats);
        let mut candidates = (-max_origin..=max_origin)
            .filter(|offset| offset.rem_euclid(meter) == phase as i64)
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            candidates.push(phase as i64);
        }
        let global_activity = self.activity_sum / self.activity_count as f64;
        let mut ranked = candidates
            .into_iter()
            .map(|offset| {
                let score = self.origin_score(offset, global_activity);
                (offset, score)
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|left, right| {
            right
                .1
                .total_cmp(&left.1)
                .then_with(|| left.0.unsigned_abs().cmp(&right.0.unsigned_abs()))
                .then_with(|| left.0.cmp(&right.0))
        });
        let (offset, best_origin_score) = ranked[0];
        let runner_up = ranked.get(1).copied();
        let alternative = runner_up;
        let opposite_sign = ranked
            .iter()
            .copied()
            .find(|candidate| (candidate.0 < 0) != (offset < 0));
        let candidate_probabilities = origin_candidate_probabilities(&ranked);
        let selected_probability = candidate_probabilities[0];
        let alternative_probability = alternative.map(|_| candidate_probabilities[1]);
        let opposite_sign_probability = opposite_sign.and_then(|candidate| {
            ranked
                .iter()
                .position(|ranked_candidate| ranked_candidate.0 == candidate.0)
                .map(|index| candidate_probabilities[index])
        });
        let origin_confidence = runner_up
            .map(|(_, score)| {
                ((best_origin_score - score) / (best_origin_score.abs() + 0.5)).clamp(0.0, 1.0)
            })
            .unwrap_or(0.0);
        let confidence = (phase_confidence * selected_probability).clamp(0.0, 1.0);
        Ok(DetectDownbeatResult {
            offset_beats_till_first_bar: offset,
            confidence: confidence as f32,
            bar_phase_confidence: phase_confidence as f32,
            bar_origin_confidence: origin_confidence as f32,
            candidate_probability: selected_probability as f32,
            alternative_offset_beats_till_first_bar: alternative.map(|candidate| candidate.0),
            alternative_confidence: alternative_probability
                .map(|probability| (phase_confidence * probability) as f32),
            alternative_candidate_probability: alternative_probability.map(|value| value as f32),
            opposite_sign_offset_beats_till_first_bar: opposite_sign.map(|candidate| candidate.0),
            opposite_sign_candidate_probability: opposite_sign_probability
                .map(|value| value as f32),
        })
    }

    fn beat_boundary(&self, index: u64) -> Result<u64, DetectDownbeatError> {
        let position = f64::from(self.beat_offset_samples) + index as f64 * self.samples_per_beat;
        if !position.is_finite() || position > u64::MAX as f64 {
            return Err(DetectDownbeatError::SampleCountOverflow);
        }
        Ok(position.round() as u64)
    }

    fn finish_beat(&mut self) {
        let duration = self.current_feature.duration.max(1) as f64;
        let attack_duration = self
            .attack_samples
            .min(self.current_feature.duration)
            .max(1) as f64;
        let overall = (self.input_energy / duration).sqrt();
        let attack = (self.attack_energy / attack_duration).sqrt();
        let low_attack = (self.attack_low_energy / attack_duration).sqrt();
        let flux = self.attack_flux / attack_duration;
        let chroma_novelty = self.finish_chroma();
        self.current_feature.chroma = self.previous_chroma;
        self.current_feature.values = [
            (overall + 1.0e-8).ln_1p(),
            (attack + 1.0e-8).ln_1p(),
            (low_attack + 1.0e-8).ln_1p(),
            (flux + 1.0e-8).ln_1p(),
            (chroma_novelty + 1.0e-8).ln_1p(),
        ];
        let activity = self.current_feature.values[0] * 0.3
            + self.current_feature.values[1] * 0.25
            + self.current_feature.values[2] * 0.2
            + self.current_feature.values[3] * 0.25
            + self.current_feature.values[4] * 0.1;
        self.activity_sum += activity;
        self.activity_count = self.activity_count.saturating_add(1);
        if self.opening_activity.len() < MAX_OPENING_BEATS {
            self.opening_activity.push(activity);
            self.opening_features.push(self.current_feature);
        }
        self.group.push(self.current_feature);
        if let Some(beat_index) = self.current_beat_index {
            let phase = beat_index as usize % usize::from(self.config.beats_per_bar);
            for channel in 0..FEATURE_COUNT {
                self.phase_feature_sums[phase][channel] += self.current_feature.values[channel];
            }
            self.phase_feature_counts[phase] = self.phase_feature_counts[phase].saturating_add(1);
        }
        if self.group.len() >= usize::from(self.config.beats_per_bar) * 4 {
            self.finish_group();
        }
    }

    fn finish_pre_beat(&mut self) {
        let duration = self.current_feature.duration.max(1) as f64;
        let attack_duration = self
            .attack_samples
            .min(self.current_feature.duration)
            .max(1) as f64;
        let overall = (self.input_energy / duration).sqrt();
        let attack = (self.attack_energy / attack_duration).sqrt();
        let low_attack = (self.attack_low_energy / attack_duration).sqrt();
        let flux = self.attack_flux / attack_duration;
        let chroma_novelty = self.finish_chroma();
        self.current_feature.values = [
            (overall + 1.0e-8).ln_1p(),
            (attack + 1.0e-8).ln_1p(),
            (low_attack + 1.0e-8).ln_1p(),
            (flux + 1.0e-8).ln_1p(),
            (chroma_novelty + 1.0e-8).ln_1p(),
        ];
        self.current_feature.chroma = self.previous_chroma;
        self.pre_beat_feature = Some(self.current_feature);
        self.current_feature = BeatFeature::default();
        self.input_energy = 0.0;
        self.attack_energy = 0.0;
        self.attack_low_energy = 0.0;
        self.attack_flux = 0.0;
        self.chroma_sample_count = 0;
        self.chroma_q1.fill(0.0);
        self.chroma_q2.fill(0.0);
    }

    fn finish_group(&mut self) {
        if self.group.len() < usize::from(self.config.beats_per_bar) {
            self.group.clear();
            return;
        }
        let meter = usize::from(self.config.beats_per_bar);
        let mut score_by_phase = vec![0.0; meter];
        let mut count_by_phase = vec![0usize; meter];
        for channel in 0..FEATURE_COUNT {
            let values = self
                .group
                .iter()
                .map(|beat| beat.values[channel])
                .collect::<Vec<_>>();
            let minimum = values.iter().copied().fold(f64::INFINITY, f64::min);
            let maximum = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            if maximum - minimum < 1.0e-6 {
                continue;
            }
            let weight = [0.12, 0.2, 0.12, 0.26, 0.3][channel];
            for (index, value) in values.iter().enumerate() {
                let normalized = (value - minimum) / (maximum - minimum);
                let phase = (index + (self.phase_groups * meter * 4)) % meter;
                score_by_phase[phase] += normalized * weight;
                count_by_phase[phase] += 1;
            }
        }
        for phase in 0..meter {
            if count_by_phase[phase] > 0 {
                self.phase_scores[phase] += score_by_phase[phase] / count_by_phase[phase] as f64;
            }
        }
        if let Some((winner, _)) = score_by_phase
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
        {
            self.phase_group_wins[winner] += 1;
        }
        self.phase_groups += 1;
        self.group.clear();
    }

    fn best_phase(&self) -> (usize, f64) {
        let Some((best_phase, best_score)) = self
            .phase_scores
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
        else {
            return (0, 0.0);
        };
        let second_score = self
            .phase_scores
            .iter()
            .enumerate()
            .filter(|(phase, _)| *phase != best_phase)
            .map(|(_, score)| *score)
            .fold(0.0, f64::max);
        let gap = (best_score - second_score).max(0.0);
        let separation = gap / (best_score.abs() + 0.25);
        let consistency =
            self.phase_group_wins[best_phase] as f64 / self.phase_groups.max(1) as f64;
        let evidence = 1.0 - (-(self.phase_groups as f64) / 2.0).exp();
        (
            best_phase,
            (separation * consistency * evidence).clamp(0.0, 1.0),
        )
    }

    fn origin_score(&self, offset: i64, global_activity: f64) -> f64 {
        if global_activity < 0.015 {
            return 0.0;
        }
        let opening_count = self.opening_activity.len();
        let continuity = self.pre_beat_continuity();
        if offset <= 0 {
            let partial_bar_beats =
                offset.rem_euclid(i64::from(self.config.beats_per_bar)) as usize;
            let mismatch = self.opening_phase_mismatch(partial_bar_beats.min(opening_count));
            return 0.5 + (0.5 - mismatch) * 0.04 + continuity * 0.24
                - offset.unsigned_abs() as f64 * 0.002;
        }
        let intro_beats = (offset as usize).min(opening_count);
        if intro_beats == 0 || intro_beats >= opening_count {
            return 0.0;
        }
        let intro_activity =
            self.opening_activity[..intro_beats].iter().sum::<f64>() / intro_beats as f64;
        let established = self.opening_activity[intro_beats..].iter().sum::<f64>()
            / (opening_count - intro_beats) as f64;
        let contrast = ((established - intro_activity) / (established + 0.25)).clamp(0.0, 1.0);
        let preceding_flux = self.opening_features[..intro_beats]
            .iter()
            .map(|feature| feature.values[3])
            .sum::<f64>()
            / intro_beats as f64;
        let boundary = self.opening_features[intro_beats];
        let flux_entry =
            ((boundary.values[3] - preceding_flux) / (preceding_flux + 0.25)).clamp(0.0, 1.0);
        let entry = flux_entry.max(boundary.values[4].clamp(0.0, 1.0));
        let mismatch = self.opening_phase_mismatch(intro_beats);
        let beyond_first_bar = (offset - i64::from(self.config.beats_per_bar)).max(0) as f64;
        0.5 + mismatch * 0.3 + contrast * 0.1 + entry * 0.1
            - continuity * 0.24
            - offset as f64 * 0.002
            - beyond_first_bar * 0.015
    }

    fn pre_beat_continuity(&self) -> f64 {
        let Some(pre_beat) = self.pre_beat_feature else {
            return 0.0;
        };
        let Some(first_beat) = self.opening_features.first() else {
            return 0.0;
        };
        let pre_energy = pre_beat.values[0];
        let first_energy = first_beat.values[0];
        if pre_energy <= 0.0 || first_energy <= 0.0 {
            return 0.0;
        }
        let similarity = pre_beat
            .chroma
            .iter()
            .zip(first_beat.chroma.iter())
            .map(|(left, right)| left.min(*right))
            .sum::<f64>()
            .clamp(0.0, 1.0);
        let level = (pre_energy / first_energy).clamp(0.0, 1.0).sqrt();
        let low_frequency_continuity = (pre_beat.values[2] / first_beat.values[2].max(1.0e-8))
            .clamp(0.0, 1.0)
            .sqrt();
        similarity * level * (0.65 + 0.35 * low_frequency_continuity)
    }

    fn opening_phase_mismatch(&self, beat_count: usize) -> f64 {
        if beat_count == 0 {
            return 0.0;
        }
        let weights = [0.1, 0.2, 0.15, 0.25, 0.3];
        let mut mismatch = 0.0;
        let mut count = 0usize;
        for beat_index in 0..beat_count.min(self.opening_features.len()) {
            let phase = beat_index % usize::from(self.config.beats_per_bar);
            let phase_count = self.phase_feature_counts[phase].max(1) as f64;
            for (channel, weight) in weights.iter().enumerate() {
                let mean = self.phase_feature_sums[phase][channel] / phase_count;
                let value = self.opening_features[beat_index].values[channel];
                mismatch += ((value - mean).abs() / (mean.abs() + 0.1)).clamp(0.0, 1.0) * weight;
                count += 1;
            }
        }
        if count == 0 {
            0.0
        } else {
            (mismatch / count as f64 * FEATURE_COUNT as f64).clamp(0.0, 1.0)
        }
    }

    fn update_chroma(&mut self, value: f64) {
        let window_position = self.chroma_sample_count as f64
            / self.chroma_sample_limit.saturating_sub(1).max(1) as f64;
        let window = 0.5 - 0.5 * (std::f64::consts::TAU * window_position).cos();
        let input = value * window;
        for bin in 0..CHROMA_BINS {
            let q0 =
                input + self.chroma_coefficients[bin] * self.chroma_q1[bin] - self.chroma_q2[bin];
            self.chroma_q2[bin] = self.chroma_q1[bin];
            self.chroma_q1[bin] = q0;
        }
        self.chroma_sample_count += 1;
    }

    fn finish_chroma(&mut self) -> f64 {
        let mut chroma = [0.0; CHROMA_PITCH_CLASSES];
        for bin in 0..CHROMA_BINS {
            let coefficient = self.chroma_coefficients[bin];
            let energy = (self.chroma_q1[bin] * self.chroma_q1[bin]
                + self.chroma_q2[bin] * self.chroma_q2[bin]
                - coefficient * self.chroma_q1[bin] * self.chroma_q2[bin])
                .max(0.0);
            chroma[(bin + 9) % CHROMA_PITCH_CLASSES] += energy.sqrt();
        }
        let total = chroma.iter().sum::<f64>();
        if total > 1e-12 {
            for value in &mut chroma {
                *value /= total;
            }
        }
        let novelty = if self.has_previous_chroma && total > 1e-12 {
            chroma
                .iter()
                .zip(self.previous_chroma)
                .map(|(current, previous)| (current - previous).abs())
                .sum::<f64>()
                * 0.5
        } else {
            0.0
        };
        if total > 1e-12 {
            self.previous_chroma = chroma;
            self.has_previous_chroma = true;
        }
        novelty
    }
}

fn origin_candidate_probabilities(ranked: &[(i64, f64)]) -> Vec<f64> {
    let Some((_, maximum)) = ranked.first() else {
        return Vec::new();
    };
    let weights = ranked
        .iter()
        .map(|(_, score)| ((score - maximum) / 0.12).max(-60.0).exp())
        .collect::<Vec<_>>();
    let total = weights.iter().sum::<f64>();
    weights
        .into_iter()
        .map(|weight| weight / total.max(1.0e-12))
        .collect()
}

pub fn detect_downbeat(
    samples: &[f32],
    sample_rate: u32,
    bpm: f64,
    beat_offset_samples: u32,
    config: &DetectDownbeatConfig,
) -> Result<DetectDownbeatResult, DetectDownbeatError> {
    let mut analyzer = DownbeatStreamAnalyzer::new(sample_rate, bpm, beat_offset_samples, config)?;
    analyzer.process_chunk(samples)?;
    analyzer.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_meter(sample_rate: u32, bpm: f64, meter: u8, accent_phase: usize) -> Vec<f32> {
        synthetic_meter_with_frequency(sample_rate, bpm, meter, accent_phase, 74.0)
    }

    fn synthetic_meter_with_frequency(
        sample_rate: u32,
        bpm: f64,
        meter: u8,
        accent_phase: usize,
        frequency: f64,
    ) -> Vec<f32> {
        let period = f64::from(sample_rate) * 60.0 / bpm;
        let beats = usize::from(meter) * 24;
        let mut samples = vec![0.0; (period * beats as f64).ceil() as usize];
        for beat in 0..beats {
            let amplitude = if beat % usize::from(meter) == accent_phase {
                0.9
            } else {
                0.2
            };
            let start = (beat as f64 * period).round() as usize;
            for index in
                0..(sample_rate / 30).min(samples.len().saturating_sub(start) as u32) as usize
            {
                let envelope = (-(index as f64) / (f64::from(sample_rate) * 0.004)).exp();
                let wave = if index == 0 {
                    1.0
                } else {
                    (std::f64::consts::TAU * frequency * index as f64 / f64::from(sample_rate))
                        .sin() as f32
                };
                samples[start + index] += amplitude * envelope as f32 * wave;
            }
        }
        samples
    }

    #[test]
    fn recurring_phase_supports_multiple_meters_and_fractional_tempos() {
        for (rate, bpm, meter, phase) in [
            (22_050, 97.5, 4, 0),
            (44_100, 83.0, 3, 1),
            (48_000, 112.25, 6, 4),
        ] {
            let samples = synthetic_meter(rate, bpm, meter, phase);
            let config = DetectDownbeatConfig {
                beats_per_bar: meter,
                ..DetectDownbeatConfig::default()
            };
            let result = detect_downbeat(&samples, rate, bpm, 0, &config).unwrap();
            assert_eq!(
                result
                    .offset_beats_till_first_bar
                    .rem_euclid(i64::from(meter)),
                phase as i64
            );
            assert!(result.bar_phase_confidence > 0.3);
            assert!((0.0..=1.0).contains(&result.confidence));
            assert!((0.0..=1.0).contains(&result.candidate_probability));
            assert!(result
                .alternative_candidate_probability
                .is_some_and(|probability| { result.candidate_probability >= probability }));
        }
    }

    #[test]
    fn origin_candidate_weights_are_normalized_and_ranked() {
        let ranked = [(3, 0.66), (-1, 0.61), (7, 0.57), (-5, 0.53)];
        let probabilities = origin_candidate_probabilities(&ranked);
        assert!((probabilities.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        assert!(probabilities.windows(2).all(|pair| pair[0] >= pair[1]));
    }

    #[test]
    fn four_beat_meter_detects_each_recurring_accent_phase() {
        for phase in 0..4 {
            let samples = synthetic_meter(32_000, 113.0, 4, phase);
            let result =
                detect_downbeat(&samples, 32_000, 113.0, 0, &DetectDownbeatConfig::default())
                    .unwrap();
            assert_eq!(
                result.offset_beats_till_first_bar.rem_euclid(4),
                phase as i64
            );
        }
    }

    #[test]
    fn transposing_the_synthetic_tone_preserves_phase() {
        let config = DetectDownbeatConfig::default();
        let lower = synthetic_meter_with_frequency(24_000, 88.5, 4, 2, 74.0);
        let higher = synthetic_meter_with_frequency(24_000, 88.5, 4, 2, 110.0);
        let lower_result = detect_downbeat(&lower, 24_000, 88.5, 0, &config).unwrap();
        let higher_result = detect_downbeat(&higher, 24_000, 88.5, 0, &config).unwrap();
        assert_eq!(
            lower_result.offset_beats_till_first_bar.rem_euclid(4),
            higher_result.offset_beats_till_first_bar.rem_euclid(4)
        );
    }

    #[test]
    fn chunk_boundaries_do_not_change_results() {
        let rate = 16_000;
        let bpm = 102.3;
        let samples = synthetic_meter(rate, bpm, 4, 2);
        let config = DetectDownbeatConfig::default();
        let expected = detect_downbeat(&samples, rate, bpm, 137, &config).unwrap();
        for chunk_size in [1, 23, 257, 4096] {
            let mut analyzer = DownbeatStreamAnalyzer::new(rate, bpm, 137, &config).unwrap();
            for chunk in samples.chunks(chunk_size) {
                analyzer.process_chunk(chunk).unwrap();
            }
            assert_eq!(analyzer.finalize().unwrap(), expected);
        }
    }

    #[test]
    fn silence_has_no_confident_phase_or_origin() {
        let samples = vec![0.0; 48_000 * 20];
        let result =
            detect_downbeat(&samples, 48_000, 120.0, 0, &DetectDownbeatConfig::default()).unwrap();
        assert_eq!(result.bar_phase_confidence, 0.0);
        assert_eq!(result.bar_origin_confidence, 0.0);
        assert_eq!(result.confidence, 0.0);
    }

    #[test]
    fn extreme_finite_samples_keep_confidences_bounded() {
        let samples = (0..96_000)
            .map(|index| if index % 2 == 0 { f32::MAX } else { -f32::MAX })
            .collect::<Vec<_>>();
        let result =
            detect_downbeat(&samples, 8_000, 120.0, 0, &DetectDownbeatConfig::default()).unwrap();
        for confidence in [
            result.confidence,
            result.bar_phase_confidence,
            result.bar_origin_confidence,
            result.alternative_confidence.unwrap_or(0.0),
        ] {
            assert!(confidence.is_finite());
            assert!((0.0..=1.0).contains(&confidence));
        }
    }

    #[test]
    fn equivalent_signed_origins_remain_close_without_opening_contrast() {
        let mut analyzer =
            DownbeatStreamAnalyzer::new(48_000, 120.0, 0, &DetectDownbeatConfig::default())
                .unwrap();
        analyzer.opening_activity = vec![0.4; 16];
        analyzer.opening_features = vec![BeatFeature::default(); 16];
        let partial_bar = analyzer.origin_score(-1, 0.4);
        let introduction = analyzer.origin_score(3, 0.4);
        assert!((partial_bar - introduction).abs() < 0.03);
    }

    #[test]
    fn opening_texture_change_supports_a_positive_origin() {
        let mut analyzer =
            DownbeatStreamAnalyzer::new(48_000, 120.0, 0, &DetectDownbeatConfig::default())
                .unwrap();
        analyzer.opening_activity = vec![0.4; 16];
        analyzer.opening_features = vec![BeatFeature::default(); 16];
        analyzer.phase_feature_counts = vec![20; 4];
        for feature in analyzer.opening_features.iter_mut().take(3) {
            feature.values = [1.0; FEATURE_COUNT];
        }
        let partial_bar = analyzer.origin_score(-1, 0.4);
        let introduction = analyzer.origin_score(3, 0.4);
        assert!(introduction > partial_bar);
    }

    #[test]
    fn negative_origin_scores_only_the_truncated_opening_bar() {
        let mut analyzer =
            DownbeatStreamAnalyzer::new(48_000, 120.0, 0, &DetectDownbeatConfig::default())
                .unwrap();
        analyzer.phase_feature_counts = vec![20; 4];
        analyzer.phase_feature_sums = vec![[0.0; FEATURE_COUNT]; 4];
        analyzer.opening_activity = vec![0.4; 16];
        analyzer.opening_features = vec![BeatFeature::default(); 16];
        for beat in 0..3 {
            analyzer.phase_feature_sums[beat][0] = 20.0;
            analyzer.opening_features[beat].values[0] = 1.0;
        }
        analyzer.opening_features[3].values[0] = 1.0;
        let partial_bar_score = analyzer.origin_score(-1, 0.4);
        analyzer.phase_feature_sums[3][0] = 20.0;
        let full_bar_score = analyzer.origin_score(-1, 0.4);
        assert_eq!(partial_bar_score, full_bar_score);
    }

    #[test]
    fn continuous_harmonic_audio_before_first_beat_supports_a_partial_bar() {
        let mut analyzer =
            DownbeatStreamAnalyzer::new(48_000, 120.0, 12_000, &DetectDownbeatConfig::default())
                .unwrap();
        analyzer.opening_activity = vec![0.4; 16];
        let mut first = BeatFeature::default();
        first.values = [0.02, 0.02, 0.01, 0.01, 0.01];
        first.chroma[11] = 1.0;
        analyzer.opening_features = vec![first; 16];
        let mut pre_beat = first;
        pre_beat.values = [0.01, 0.01, 0.005, 0.005, 0.0];
        analyzer.pre_beat_feature = Some(pre_beat);
        let partial_bar = analyzer.origin_score(-1, 0.4);
        let introduction = analyzer.origin_score(3, 0.4);
        assert!(partial_bar > introduction);
    }

    #[test]
    fn invalid_config_and_non_finite_samples_are_rejected() {
        assert!(matches!(
            DownbeatStreamAnalyzer::new(
                48_000,
                120.0,
                0,
                &DetectDownbeatConfig {
                    beats_per_bar: 1,
                    ..DetectDownbeatConfig::default()
                }
            ),
            Err(DetectDownbeatError::InvalidConfiguration)
        ));
        assert!(matches!(
            detect_downbeat(
                &[f32::NAN],
                48_000,
                120.0,
                0,
                &DetectDownbeatConfig::default()
            ),
            Err(DetectDownbeatError::InvalidAudio)
        ));
    }
}
