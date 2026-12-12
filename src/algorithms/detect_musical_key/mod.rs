mod features;
mod preprocessing;
mod scoring;
mod spectrum;
mod types;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
pub use types::{
    DetectMusicalKeyConfig, DetectMusicalKeyError, DetectMusicalKeyResult, KeyScoringWeights,
    MusicalKey, MusicalKeyCandidate, MusicalKeySegment,
};

use features::{add_tuning_evidence, compress_chord_events, estimate_tuning, FeatureExtractor};
use preprocessing::prepare_audio;
use scoring::score_recording;
use spectrum::{MultiResolutionSpectrum, SPECTRUM_BINS};
use types::{
    DetectMusicalKeyError as KeyError, DetectMusicalKeyResult as KeyResult, TuningEstimate,
};

pub fn detect_musical_key(
    samples: &[f32],
    sample_rate: u32,
    config: &DetectMusicalKeyConfig,
) -> Result<KeyResult, KeyError> {
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(KeyError::InvalidSampleRate);
    }
    validate_config(config)?;
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(KeyError::InvalidAudio);
    }
    if samples.len() < sample_rate as usize {
        return Err(KeyError::InsufficientAudio);
    }
    let prepared = prepare_audio(samples, sample_rate, config.analysis_sample_rate)?;
    if prepared.samples.is_empty() {
        return Ok(KeyResult {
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
        });
    }
    let mut spectrum = MultiResolutionSpectrum::new(prepared.sample_rate, config.hop_ms);
    let frame_count = spectrum.frame_count(prepared.samples.len());
    let mut tuning_histogram = [0.0f64; 100];
    let mut spectrum_buffer = vec![0.0f32; SPECTRUM_BINS];
    for frame_index in 0..frame_count {
        spectrum
            .analyze_frame_into(&prepared.samples, frame_index, &mut spectrum_buffer)
            .map_err(|_| KeyError::AnalysisFailed)?;
        add_tuning_evidence(&spectrum_buffer, &mut tuning_histogram);
    }
    let detected_tuning = estimate_tuning(&tuning_histogram);
    let reported_tuning = if detected_tuning.confidence >= 0.08 {
        detected_tuning
    } else {
        TuningEstimate::default()
    };
    let applied_tuning = if config.tuning_correction {
        reported_tuning.offset_cents
    } else {
        0.0
    };
    let mut spectrum = MultiResolutionSpectrum::new(prepared.sample_rate, config.hop_ms);
    let mut extractor = FeatureExtractor::new(config.nnls_enabled);
    let mut queue = VecDeque::with_capacity(5);
    let mut work = Some(vec![0.0f32; SPECTRUM_BINS]);
    spectrum
        .analyze_frame_into(
            &prepared.samples,
            0,
            work.as_mut().expect("spectrum buffer is initialized"),
        )
        .map_err(|_| KeyError::AnalysisFailed)?;
    let first_spectrum = work
        .as_ref()
        .expect("spectrum buffer is initialized")
        .clone();
    queue.push_back(first_spectrum.clone());
    queue.push_back(first_spectrum);
    let mut tonal_frames = Vec::with_capacity(frame_count);
    let mut chord_frames = Vec::with_capacity(frame_count);
    let mut output_index = 0usize;
    for frame_index in 0..frame_count {
        let mut current = work.take().unwrap_or_else(|| vec![0.0f32; SPECTRUM_BINS]);
        if frame_index > 0 {
            spectrum
                .analyze_frame_into(&prepared.samples, frame_index, &mut current)
                .map_err(|_| KeyError::AnalysisFailed)?;
        }
        queue.push_back(current);
        if queue.len() == 5 {
            let center_index = output_index;
            let (frame, chord) = extractor.frame(
                &queue[2],
                &queue,
                applied_tuning,
                spectrum.sample_position(center_index),
                config.harmonic_separation,
                prepared.clipping_fraction,
            );
            tonal_frames.push(frame);
            chord_frames.push(chord);
            output_index += 1;
            work = queue.pop_front();
        } else {
            work = Some(vec![0.0; SPECTRUM_BINS]);
        }
    }
    while output_index < frame_count {
        let mut current = work.take().unwrap_or_else(|| vec![0.0f32; SPECTRUM_BINS]);
        if let Some(last) = queue.back() {
            current.copy_from_slice(last);
        }
        queue.push_back(current);
        if queue.len() == 5 {
            let center_index = output_index;
            let (frame, chord) = extractor.frame(
                &queue[2],
                &queue,
                applied_tuning,
                spectrum.sample_position(center_index),
                config.harmonic_separation,
                prepared.clipping_fraction,
            );
            tonal_frames.push(frame);
            chord_frames.push(chord);
            output_index += 1;
            work = queue.pop_front();
        } else {
            work = Some(vec![0.0; SPECTRUM_BINS]);
        }
    }
    let stable_chords = compress_chord_events(&chord_frames, prepared.sample_rate as usize);
    let scores = score_recording(
        &tonal_frames,
        &stable_chords,
        config,
        prepared.sample_rate,
        sample_rate,
        samples.len(),
    );
    let tuning_frequency = (reported_tuning.confidence >= 0.08)
        .then_some(440.0 * 2.0_f64.powf(reported_tuning.offset_cents / 1_200.0));
    Ok(KeyResult {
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

fn validate_config(config: &DetectMusicalKeyConfig) -> Result<(), KeyError> {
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
        || !(1..=12).contains(&config.maximum_candidates)
        || weights
            .iter()
            .any(|weight| !weight.is_finite() || *weight < 0.0)
        || weights.iter().sum::<f64>() <= 0.0
    {
        return Err(KeyError::InvalidAnalysisConfig);
    }
    Ok(())
}
