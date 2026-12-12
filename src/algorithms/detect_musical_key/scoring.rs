use std::sync::OnceLock;

use super::types::{
    ChordCandidate, ChordEvent, DetectMusicalKeyConfig, MusicalKey, MusicalKeyCandidate,
    MusicalKeySegment, TonalFrame,
};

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

pub struct ScoringResult {
    pub key: Option<MusicalKey>,
    pub confidence: Option<f64>,
    pub alternative_key: Option<MusicalKey>,
    pub candidates: Vec<MusicalKeyCandidate>,
    pub initial_key: Option<MusicalKey>,
    pub final_key: Option<MusicalKey>,
    pub tonal_consistency: f64,
    pub harmonicity: f64,
    pub key_segments: Vec<MusicalKeySegment>,
}

pub fn score_recording(
    frames: &[TonalFrame],
    chord_frames: &[ChordEvent],
    config: &DetectMusicalKeyConfig,
    analysis_rate: u32,
    original_rate: u32,
    original_len: usize,
) -> ScoringResult {
    if frames.is_empty() {
        return empty_result();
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
    let consistency = global_consistency(&windows, &smoothed_states, best_index);
    let coverage = pitch_coverage(frames);
    let duration_factor = (duration / 25.0).sqrt().clamp(0.25, 1.0);
    let margin = (global_scores[best_index] - global_scores[second_index]).max(0.0);
    let margin_strength = (margin * 6.0).clamp(0.0, 1.0);
    let raw_confidence = (0.15 + 0.55 * margin_strength + 0.30 * coverage)
        * evidence.clamp(0.0, 1.0)
        * (0.35 + 0.65 * consistency)
        * duration_factor;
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
        let weight =
            f64::from(frame.spectral_reliability) * energy_weight * nnls_weight * harmonic_weight;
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
    normalize_12(&mut chroma);
    normalize_12(&mut hpcp);
    normalize_12(&mut bass);
    normalize_12(&mut treble);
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
        let event_quality = event_slice
            .iter()
            .map(|event| f64::from(event.confidence))
            .sum::<f64>()
            / event_slice.len() as f64;
        event_quality * (event_slice.len() as f64 / 4.0).min(1.0)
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
    let mut scores = [0.5; 12];
    for key in 0..12 {
        let mut weighted_score = 0.0;
        let mut effective_weight = 0.0;
        for (index, configured) in weights.iter().enumerate() {
            let (values, reliability) = &evidence_sets[index];
            let weight = configured * reliability.clamp(0.0, 1.0);
            weighted_score += values[key] * weight;
            effective_weight += weight;
        }
        if effective_weight > 1.0e-8 {
            scores[key] = weighted_score / effective_weight;
        }
    }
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
) -> [f64; 12] {
    let mut result = [0.0; 12];
    let feature = blend_profiles(chroma, hpcp, treble);
    let profiles = rotated_profiles();
    let feature_mean = feature.iter().sum::<f64>() / 12.0;
    let feature_energy = feature
        .iter()
        .map(|value| (value - feature_mean).powi(2))
        .sum::<f64>();
    if !use_multiple_profiles {
        for (key, score) in result.iter_mut().enumerate() {
            let major_score =
                profile_correlation(&feature, feature_mean, feature_energy, &profiles[0][key]);
            let minor_score = profile_correlation(
                &feature,
                feature_mean,
                feature_energy,
                &profiles[1][(key + 9) % 12],
            );
            *score = major_score.max(minor_score);
        }
        return result;
    }
    let profile_pairs = [(0, 1, 0.35), (2, 3, 0.30), (4, 5, 0.25), (6, 7, 0.10)];
    for (key, score) in result.iter_mut().enumerate() {
        for (major, minor, weight) in profile_pairs {
            let major_score = profile_correlation(
                &feature,
                feature_mean,
                feature_energy,
                &profiles[major][key],
            );
            let relative_minor_tonic = (key + 9) % 12;
            let minor_score = profile_correlation(
                &feature,
                feature_mean,
                feature_energy,
                &profiles[minor][relative_minor_tonic],
            );
            *score += major_score.max(minor_score) * weight;
        }
    }
    result
}

fn blend_profiles(chroma: &[f64; 12], hpcp: &[f64; 12], treble: &[f64; 12]) -> [f64; 12] {
    let mut feature = [0.0; 12];
    for (pitch, value) in feature.iter_mut().enumerate() {
        *value = 0.65 * chroma[pitch] + 0.25 * hpcp[pitch] + 0.10 * treble[pitch];
    }
    normalize_12(&mut feature);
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

fn diatonic_scores(chroma: &[f64; 12]) -> [f64; 12] {
    let total = chroma.iter().sum::<f64>().max(1.0e-8);
    let mut scores = [0.0; 12];
    for (key, score) in scores.iter_mut().enumerate() {
        let mut inside = 0.0;
        let mut coverage = 0.0;
        for interval in MAJOR_SCALE {
            let value = chroma[(key + interval) % 12];
            inside += value;
            coverage += f64::from(value > 0.035);
        }
        *score = inside / total - 0.55 * (1.0 - inside / total) + 0.10 * coverage / 7.0;
    }
    scores
}

fn chord_scores(events: &[ChordEvent]) -> [f64; 12] {
    let mut result = [0.0; 12];
    let mut weight_sum = 0.0;
    for event in events {
        let weight = f64::from(event.confidence).max(0.0);
        if weight <= 0.0 {
            continue;
        }
        for (key, score) in result.iter_mut().enumerate() {
            let evidence = event
                .candidates
                .iter()
                .map(|candidate| {
                    f64::from(candidate.likelihood)
                        * chord_fit_candidate(key, false, candidate, event.bass_root).max(
                            chord_fit_candidate((key + 9) % 12, true, candidate, event.bass_root),
                        )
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

fn progression_scores(events: &[ChordEvent]) -> [f64; 12] {
    let mut result = [0.0; 12];
    let mut weight_sum = 0.0;
    for pair in events.windows(2) {
        if pair[0].candidates[0].root == pair[1].candidates[0].root
            && pair[0].candidates[1].root == pair[1].candidates[1].root
        {
            continue;
        }
        let confidence = f64::from(pair[0].confidence.min(pair[1].confidence));
        if confidence <= 0.0 {
            continue;
        }
        for (key, score) in result.iter_mut().enumerate() {
            let major = transition_fit(key, false, &pair[0], &pair[1]);
            let minor = transition_fit((key + 9) % 12, true, &pair[0], &pair[1]);
            *score += confidence * major.max(minor);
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

fn bass_scores(bass: &[f64; 12]) -> [f64; 12] {
    let total = bass.iter().sum::<f64>().max(1.0e-8);
    let mut result = [0.0; 12];
    for key in 0..12 {
        let inside = MAJOR_SCALE
            .iter()
            .map(|interval| bass[(key + interval) % 12])
            .sum::<f64>();
        result[key] = inside / total - 0.4 * (1.0 - inside / total);
    }
    result
}

fn temporal_scores(
    frames: &[&TonalFrame],
    frame_weights: &[f64],
    use_multiple_profiles: bool,
) -> ([f64; 12], f64) {
    if frames.len() < 3 {
        return ([0.5; 12], 0.0);
    }
    let block = (frames.len() / 3).max(1);
    let mut result = [0.0; 12];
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
        normalize_12(&mut chroma);
        let profile = multi_profile(&chroma, &chroma, &chroma, use_multiple_profiles);
        for (score, profile_score) in result.iter_mut().zip(profile) {
            *score += profile_score;
        }
        active_blocks += 1;
    }
    if active_blocks == 0 {
        return ([0.5; 12], 0.0);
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

fn bounded_evidence(scores: &[f64; 12], center: f64, spread: f64) -> [f64; 12] {
    std::array::from_fn(|index| {
        (0.5 + (scores[index] - center) / (2.0 * spread.max(1.0e-6))).clamp(0.0, 1.0)
    })
}

fn normalize_12(values: &mut [f64; 12]) {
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
                let replacement = if start > 0 {
                    states[start - 1]
                } else if end < states.len() {
                    states[end]
                } else {
                    None
                };
                states[start..end].fill(replacement);
                changed = true;
            }
            start = end;
        }
        if !changed {
            break;
        }
    }
}

fn first_known_state(states: &[Option<usize>]) -> Option<usize> {
    states.iter().find_map(|state| *state)
}

fn last_known_state(states: &[Option<usize>]) -> Option<usize> {
    states.iter().rev().find_map(|state| *state)
}

fn global_consistency(windows: &[LocalWindow], states: &[Option<usize>], key: usize) -> f64 {
    let mut support = 0.0;
    let mut total = 0.0;
    let mut local_consistency = 0.0;
    let boundaries = window_boundaries(windows);
    for (index, (window, state)) in windows.iter().zip(states).enumerate() {
        let duration = boundaries[index + 1].saturating_sub(boundaries[index]) as f64;
        let weight = duration * window.reliability;
        total += weight;
        local_consistency += weight * window.consistency;
        if *state == Some(key) {
            support += weight;
        }
    }
    if total > 0.0 {
        0.7 * support / total + 0.3 * local_consistency / total
    } else {
        0.0
    }
}

fn pitch_coverage(frames: &[TonalFrame]) -> f64 {
    let mut total = [0.0; 12];
    for frame in frames {
        let weight = f64::from(frame.spectral_reliability);
        for (pitch, value) in total.iter_mut().enumerate() {
            *value += f64::from(frame.chroma[pitch]) * weight;
        }
    }
    let maximum = total.iter().copied().fold(0.0f64, f64::max);
    if maximum <= 1.0e-10 {
        return 0.0;
    }
    let count = total
        .iter()
        .filter(|value| **value >= maximum * 0.035)
        .count();
    ((count as f64 - 2.0) / 6.0).clamp(0.0, 1.0)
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
            let local_margin = windows[start..end]
                .iter()
                .map(|window| {
                    let ordered = rank(&window.scores);
                    window.scores[ordered[0]] - window.scores[ordered[1]]
                })
                .sum::<f64>()
                / (end - start) as f64;
            result.push(MusicalKeySegment {
                start_sample: start_sample as u64,
                end_sample: end_sample.max(start_sample + 1).min(original_len) as u64,
                key: MusicalKey::from_pitch_class(key),
                confidence: (mean_reliability * (0.35 + 0.65 * local_margin * 4.0)).clamp(0.0, 1.0),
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

fn empty_result() -> ScoringResult {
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
