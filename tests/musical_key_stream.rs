#![cfg(feature = "detect-musical-key")]

use samplerlib::algorithms::detect_musical_key_stream::{
    DetectMusicalKeyConfig, DetectMusicalKeyError, DetectMusicalKeyResult, MusicalKey,
    MusicalKeyStreamAnalyzer,
};

fn config() -> DetectMusicalKeyConfig {
    DetectMusicalKeyConfig {
        analysis_sample_rate: 8_000,
        hop_ms: 80.0,
        local_window_seconds: 4.0,
        local_hop_seconds: 1.0,
        minimum_key_segment_seconds: 2.0,
        minimum_confidence: 0.0,
        ..DetectMusicalKeyConfig::default()
    }
}

fn progression(sample_rate: u32, duration_seconds: usize, tonic: usize) -> Vec<f32> {
    let chords = [[0usize, 4, 7], [7, 11, 2], [9, 0, 4], [5, 9, 0]];
    let mut samples = vec![0.0; sample_rate as usize * duration_seconds];
    let chord_length = samples.len() / chords.len();
    for (chord_index, segment) in samples.chunks_mut(chord_length).enumerate() {
        let segment_len = segment.len();
        for (index, sample) in segment.iter_mut().enumerate() {
            let position = (chord_index * chord_length + index) as f64;
            let time = position / f64::from(sample_rate);
            let edge = (index.min(segment_len - 1 - index) as f64
                / (f64::from(sample_rate) * 0.03))
                .clamp(0.0, 1.0);
            let envelope = edge * edge * (3.0 - 2.0 * edge);
            let mut value = 0.3;
            for note in chords[chord_index] {
                let midi = 48 + (note + tonic) % 12;
                let frequency = 440.0 * 2.0_f64.powf((midi as f64 - 69.0) / 12.0);
                for harmonic in 1..=5 {
                    value += (std::f64::consts::TAU * frequency * harmonic as f64 * time).sin()
                        * 0.025
                        / f64::from(harmonic).powf(1.2);
                }
            }
            *sample = (value * envelope) as f32;
        }
    }
    samples
}

fn analyze_in_chunks(
    samples: &[f32],
    sample_rate: u32,
    chunk_size: usize,
    config: &DetectMusicalKeyConfig,
) -> Result<DetectMusicalKeyResult, DetectMusicalKeyError> {
    let mut analyzer = MusicalKeyStreamAnalyzer::new(sample_rate, config)?;
    for chunk in samples.chunks(chunk_size) {
        analyzer.process_chunk(&[])?;
        analyzer.process_chunk(chunk)?;
    }
    analyzer.finalize()
}

#[test]
fn key_and_scores_are_independent_of_chunk_boundaries() {
    let sample_rate = 8_000;
    let samples = progression(sample_rate, 8, 0);
    let config = config();
    let reference = analyze_in_chunks(&samples, sample_rate, samples.len(), &config).unwrap();
    assert_eq!(reference.key, Some(MusicalKey::C));
    for chunk_size in [7, 127, 4_096] {
        let streamed = analyze_in_chunks(&samples, sample_rate, chunk_size, &config).unwrap();
        assert_eq!(streamed.key, reference.key, "chunk size {chunk_size}");
        assert_eq!(streamed.initial_key, reference.initial_key);
        assert_eq!(streamed.final_key, reference.final_key);
        assert_eq!(streamed.candidates[0].key, MusicalKey::C);
        assert_eq!(streamed.confidence, reference.confidence);
    }
    let quiet = samples
        .iter()
        .map(|sample| sample * 1.0e-20)
        .collect::<Vec<_>>();
    let streamed = analyze_in_chunks(&quiet, sample_rate, 127, &config).unwrap();
    assert_eq!(streamed.key, Some(MusicalKey::C));
}

#[test]
fn streaming_resampling_preserves_key_and_original_sample_ranges() {
    let sample_rate = 44_100;
    let samples = progression(sample_rate, 8, 0);
    let config = config();
    let streamed = analyze_in_chunks(&samples, sample_rate, 1_003, &config).unwrap();
    assert_eq!(streamed.key, Some(MusicalKey::C));
    assert_eq!(streamed.initial_key, Some(MusicalKey::C));
    assert_eq!(streamed.final_key, Some(MusicalKey::C));
    assert!(!streamed.key_segments.is_empty());
    assert!(streamed
        .key_segments
        .iter()
        .all(|segment| segment.end_sample <= samples.len() as u64));
}

#[test]
fn streaming_reports_sustained_key_changes() {
    let sample_rate = 8_000;
    let mut samples = progression(sample_rate, 8, 0);
    samples.extend(progression(sample_rate, 8, 7));
    let config = config();
    let streamed = analyze_in_chunks(&samples, sample_rate, 127, &config).unwrap();
    assert_eq!(streamed.initial_key, Some(MusicalKey::C));
    assert_eq!(streamed.final_key, Some(MusicalKey::G));
    assert!(streamed
        .key_segments
        .iter()
        .any(|segment| segment.key == MusicalKey::C));
    assert!(streamed
        .key_segments
        .iter()
        .any(|segment| segment.key == MusicalKey::G));
}

fn notes_for_chord(key: usize, minor: bool, chord_index: usize) -> Vec<usize> {
    let major: [&[usize]; 4] = [&[0, 4, 7], &[7, 11, 2], &[9, 0, 4], &[5, 9, 0]];
    let minor_chords: [&[usize]; 4] = [&[0, 3, 7], &[5, 8, 0], &[7, 11, 2, 5], &[0, 3, 7]];
    let tonic = if minor { (key + 9) % 12 } else { key };
    let chord = if minor {
        minor_chords[chord_index]
    } else {
        major[chord_index]
    };
    chord.iter().map(|interval| tonic + interval).collect()
}

fn synth_progression(
    key: usize,
    minor: bool,
    sample_rate: u32,
    duration: usize,
    cents: f64,
) -> Vec<f32> {
    let mut samples = vec![0.0f32; sample_rate as usize * duration];
    let chord_samples = samples.len() / 4;
    for (chord_index, segment) in samples.chunks_mut(chord_samples).enumerate() {
        let notes = notes_for_chord(key, minor, chord_index.min(3));
        let segment_len = segment.len();
        for (index, sample) in segment.iter_mut().enumerate() {
            let time = (index + chord_index * chord_samples) as f64 / f64::from(sample_rate);
            let edge = (index.min(segment_len - 1 - index) as f64
                / (f64::from(sample_rate) * 0.03))
                .clamp(0.0, 1.0);
            let envelope = edge * edge * (3.0 - 2.0 * edge);
            let mut value = 0.0;
            for note in &notes {
                for octave in [36usize, 48, 60] {
                    let midi = octave + *note;
                    let frequency =
                        440.0 * 2.0f64.powf((midi as f64 - 69.0) / 12.0 + cents / 1_200.0);
                    for harmonic in 1..=6 {
                        value += (std::f64::consts::TAU * frequency * harmonic as f64 * time).sin()
                            * 0.015
                            * f64::from(harmonic).powf(-1.25);
                    }
                }
            }
            *sample = (value * envelope) as f32;
        }
    }
    samples
}

#[test]
fn identifies_all_major_key_families_for_major_and_relative_minor_progressions() {
    let config = config();
    for key in 0..12 {
        for minor in [false, true] {
            let samples = synth_progression(key, minor, 8_000, 8, 0.0);
            let result = analyze_in_chunks(&samples, 8_000, 1_003, &config).unwrap();
            assert_eq!(
                result.key,
                Some(MusicalKey::from_pitch_class(key)),
                "key {key}, minor={minor}, candidates={:?}, confidence={:?}",
                result.candidates,
                result.confidence
            );
            assert!(result.confidence.unwrap_or_default().is_finite());
            assert!(result.confidence.unwrap_or_default() > 0.0);
        }
    }
}

#[test]
fn preserves_transposition_and_gain_equivariance() {
    let config = config();
    let reference = synth_progression(2, false, 8_000, 8, 0.0);
    let reference_result = analyze_in_chunks(&reference, 8_000, 1_003, &config).unwrap();
    assert_eq!(reference_result.key, Some(MusicalKey::D));
    let transposed = synth_progression(7, false, 8_000, 8, 0.0);
    let transposed_result = analyze_in_chunks(&transposed, 8_000, 1_003, &config).unwrap();
    assert_eq!(transposed_result.key, Some(MusicalKey::G));
    let quiet = reference
        .iter()
        .map(|sample| sample * 1.0e-20)
        .collect::<Vec<_>>();
    let quiet_result = analyze_in_chunks(&quiet, 8_000, 1_003, &config).unwrap();
    assert_eq!(quiet_result.key, reference_result.key);
    let offset = reference
        .iter()
        .map(|sample| sample + 0.5)
        .collect::<Vec<_>>();
    let offset_result = analyze_in_chunks(&offset, 8_000, 1_003, &config).unwrap();
    assert_eq!(offset_result.key, reference_result.key);
}

#[test]
fn tuning_estimate_tracks_nonstandard_reference_pitch() {
    let config = config();
    let samples = synth_progression(0, false, 8_000, 8, -31.77);
    let result = analyze_in_chunks(&samples, 8_000, 1_003, &config).unwrap();
    assert_eq!(result.key, Some(MusicalKey::C));
    assert!(result.tuning_offset_cents.unwrap_or_default().abs() > 15.0);
    assert!(result.tuning_frequency.unwrap_or_default() < 440.0);
    let sharp = synth_progression(4, false, 8_000, 8, 7.85);
    let sharp_result = analyze_in_chunks(&sharp, 8_000, 1_003, &config).unwrap();
    assert_eq!(sharp_result.key, Some(MusicalKey::E));
    assert!(sharp_result.tuning_offset_cents.unwrap_or_default() > 0.0);
}

#[test]
fn default_settings_return_a_key_for_a_tonal_recording() {
    let samples = synth_progression(7, false, 8_000, 10, 0.0);
    let result =
        analyze_in_chunks(&samples, 8_000, 1_003, &DetectMusicalKeyConfig::default()).unwrap();
    assert_eq!(result.key, Some(MusicalKey::G));
}

#[test]
fn reports_a_sustained_key_signature_change() {
    let mut config = config();
    config.minimum_confidence = 0.08;
    let mut samples = synth_progression(0, false, 8_000, 8, 0.0);
    samples.extend(synth_progression(7, false, 8_000, 8, 0.0));
    let result = analyze_in_chunks(&samples, 8_000, 1_003, &config).unwrap();
    assert_eq!(result.initial_key, Some(MusicalKey::C));
    assert_eq!(result.final_key, Some(MusicalKey::G));
    assert!(result
        .key_segments
        .iter()
        .any(|segment| segment.key == MusicalKey::C));
    assert!(result
        .key_segments
        .iter()
        .any(|segment| segment.key == MusicalKey::G));
    assert!(result
        .key_segments
        .windows(2)
        .all(|pair| pair[0].end_sample <= pair[1].start_sample));
}

#[test]
fn handles_inversions_sus_add9_pedal_secondary_dominant_and_borrowed_chords() {
    let pitches: [&[usize]; 8] = [
        &[0, 2, 4, 7],
        &[5, 9, 0, 4],
        &[7, 0, 2],
        &[9, 1, 4, 7],
        &[2, 5, 9, 0],
        &[10, 2, 5],
        &[7, 11, 2, 5],
        &[0, 4, 7],
    ];
    let bass = [7, 9, 0, 4, 9, 2, 11, 0];
    let sample_rate = 8_000u32;
    let chord_samples = sample_rate as usize * 2;
    let mut samples = vec![0.0f32; chord_samples * pitches.len()];
    for (chord_index, segment) in samples.chunks_mut(chord_samples).enumerate() {
        let segment_length = segment.len();
        for (index, sample) in segment.iter_mut().enumerate() {
            let time = (index + chord_index * chord_samples) as f64 / f64::from(sample_rate);
            let edge =
                index.min(segment_length - 1 - index) as f64 / (f64::from(sample_rate) * 0.02);
            let envelope = edge.clamp(0.0, 1.0);
            let mut value = 0.0;
            for midi in pitches[chord_index]
                .iter()
                .map(|pitch| 48 + pitch)
                .chain([36 + bass[chord_index], 36])
            {
                let fundamental = 440.0 * 2.0f64.powf((midi as f64 - 69.0) / 12.0);
                for harmonic in 1..=7 {
                    let inharmonic = 1.0 + 0.00003 * f64::from(harmonic * harmonic);
                    let frequency = fundamental * f64::from(harmonic) * inharmonic;
                    value += (std::f64::consts::TAU * frequency * time).sin()
                        * 0.009
                        * f64::from(harmonic).powf(-1.1);
                }
            }
            let transient = if index % (sample_rate as usize / 2) < 12 {
                0.04 * (1.0 - index as f64 % (sample_rate as f64 / 2.0) / 12.0).max(0.0)
            } else {
                0.0
            };
            *sample = (value * envelope + transient + 0.2) as f32;
        }
    }
    let result = analyze_in_chunks(&samples, sample_rate, 1_003, &config()).unwrap();
    assert_eq!(result.key, Some(MusicalKey::C), "{:?}", result.candidates);
    assert!(result
        .key_segments
        .iter()
        .all(|segment| segment.key == MusicalKey::C));
    let clipped = samples
        .iter()
        .map(|sample| ((sample - 0.2) * 10.0).clamp(-1.0, 1.0))
        .collect::<Vec<_>>();
    let clipped_result = analyze_in_chunks(&clipped, sample_rate, 1_003, &config()).unwrap();
    assert_eq!(
        clipped_result.key,
        Some(MusicalKey::C),
        "{:?}",
        clipped_result.candidates
    );
}

#[test]
fn single_notes_and_single_chords_remain_ambiguous() {
    let config = DetectMusicalKeyConfig::default();
    let sample_rate = 8_000u32;
    let note = (0..sample_rate as usize * 6)
        .map(|index| {
            (std::f64::consts::TAU * 440.0 * index as f64 / f64::from(sample_rate)).sin() as f32
                * 0.2
        })
        .collect::<Vec<_>>();
    assert_eq!(
        analyze_in_chunks(&note, sample_rate, 1_003, &config)
            .unwrap()
            .key,
        None
    );
    let chord = synth_progression(0, false, sample_rate, 6, 0.0);
    let single_chord = chord[..sample_rate as usize * 2].repeat(3);
    assert_eq!(
        analyze_in_chunks(&single_chord, sample_rate, 1_003, &config)
            .unwrap()
            .key,
        None
    );
}

#[test]
fn rejects_percussion_only_audio() {
    let sample_rate = 8_000u32;
    let mut samples = vec![0.0f32; sample_rate as usize * 6];
    for onset in (0..samples.len()).step_by(sample_rate as usize / 4) {
        for offset in 0..24 {
            if onset + offset < samples.len() {
                samples[onset + offset] = if offset % 2 == 0 { 0.8 } else { -0.8 };
            }
        }
    }
    assert_eq!(
        analyze_in_chunks(
            &samples,
            sample_rate,
            1_003,
            &DetectMusicalKeyConfig::default()
        )
        .unwrap()
        .key,
        None
    );
}

#[test]
fn rejects_invalid_inputs_and_returns_no_key_for_non_tonal_audio() {
    let config = config();
    assert_eq!(
        analyze_in_chunks(&[], 8_000, 1_003, &config).unwrap_err(),
        DetectMusicalKeyError::InsufficientAudio
    );
    assert_eq!(
        analyze_in_chunks(&[0.0; 8_000], 7_999, 1_003, &config).unwrap_err(),
        DetectMusicalKeyError::InvalidSampleRate
    );
    assert_eq!(
        analyze_in_chunks(&[f32::NAN; 8_000], 8_000, 1_003, &config).unwrap_err(),
        DetectMusicalKeyError::InvalidAudio
    );
    let silence = vec![0.0; 8_000 * 4];
    let silent_result = analyze_in_chunks(&silence, 8_000, 1_003, &config).unwrap();
    assert_eq!(silent_result.key, None);
    let noise = {
        let mut state = 0x1234_5678u32;
        (0..8_000 * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect::<Vec<_>>()
    };
    let mut conservative = config.clone();
    conservative.minimum_confidence = 0.12;
    let noise_result = analyze_in_chunks(&noise, 8_000, 1_003, &conservative).unwrap();
    assert_eq!(noise_result.key, None);
}

#[test]
fn validates_configuration_and_returns_ordered_unique_candidates() {
    let samples = synth_progression(7, false, 8_000, 8, 0.0);
    let mut invalid = config();
    invalid.hop_ms = f64::NAN;
    assert_eq!(
        analyze_in_chunks(&samples, 8_000, 1_003, &invalid).unwrap_err(),
        DetectMusicalKeyError::InvalidAnalysisConfig
    );
    let mut invalid = config();
    invalid.spectral_whitening_strength = 1.1;
    assert_eq!(
        analyze_in_chunks(&samples, 8_000, 1_003, &invalid).unwrap_err(),
        DetectMusicalKeyError::InvalidAnalysisConfig
    );
    let result = analyze_in_chunks(&samples, 8_000, 1_003, &config()).unwrap();
    assert!(result
        .candidates
        .windows(2)
        .all(|pair| pair[0].score >= pair[1].score));
    let mut keys = result
        .candidates
        .iter()
        .map(|candidate| candidate.key)
        .collect::<Vec<_>>();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), result.candidates.len());
    assert!(result
        .candidates
        .iter()
        .all(|candidate| candidate.score.is_finite() && (0.0..=1.0).contains(&candidate.score)));
}

#[test]
fn maps_segments_to_ordered_original_sample_ranges_after_resampling() {
    let config = config();
    for sample_rate in [16_000, 44_100, 192_000] {
        let samples = synth_progression(4, false, sample_rate, 8, 0.0);
        let result = analyze_in_chunks(&samples, sample_rate, 1_003, &config).unwrap();
        assert_eq!(result.key, Some(MusicalKey::E));
        assert!(!result.key_segments.is_empty());
        for segment in &result.key_segments {
            assert!(segment.start_sample < segment.end_sample);
            assert!(segment.end_sample <= samples.len() as u64);
        }
        assert!(result
            .key_segments
            .windows(2)
            .all(|pair| pair[0].end_sample <= pair[1].start_sample));
    }
}
