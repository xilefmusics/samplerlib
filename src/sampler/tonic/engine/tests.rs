use super::*;
use crate::sampler::tonic::bank::test_config;
use crate::sampler::LoopCrossfade;

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-5,
        "expected {expected}, got {actual}"
    );
}

const LEVEL: f32 = 0.05;

fn constant_engine(rate: u32) -> PadEngine {
    let a = [LEVEL, -LEVEL / 2.0].repeat(64);
    let b = [-0.8 * LEVEL, 0.4 * LEVEL].repeat(64);
    PadEngine::new(
        PadSampleBank::test_bank(rate, vec![a, b]),
        rate,
        rate,
        TonicPadEqConfig::default(),
    )
}

#[test]
fn cycles_pad_sounds_without_changing_key_brightness_or_transport() {
    let mut engine = constant_engine(48_000);
    engine.apply(TonicPadMessage::SetKey(MusicalKey::D));
    engine.apply(TonicPadMessage::SetBrightness(0.25));
    engine.apply(TonicPadMessage::Start);
    engine.render();

    for id in [PadId(1), PadId(0)] {
        engine.apply(TonicPadMessage::NextPad);
        let status = engine.playback_status();
        assert_eq!(status.id, id);
        assert_eq!(status.key, MusicalKey::D);
        assert_eq!(status.brightness, 0.25);
        assert!(status.playing);
    }

    engine.apply(TonicPadMessage::Stop);
    engine.apply(TonicPadMessage::NextPad);
    assert!(!engine.playback_status().playing);
    assert_eq!(engine.playback_status().id, PadId(1));
}

#[test]
fn computes_all_f_sharp_transpositions_and_source_rate_ratios() {
    for (source_rate, output_rate) in [(44_100, 48_000), (96_000, 44_100)] {
        let bank = PadSampleBank::test_bank(source_rate, vec![vec![0.1; 16]]);
        let mut engine =
            PadEngine::new(bank, output_rate, output_rate, TonicPadEqConfig::default());
        for (index, key) in MusicalKey::ALL.into_iter().enumerate() {
            let expected = 2.0_f64.powf((index as f64 - 6.0) / 12.0) * f64::from(source_rate)
                / f64::from(output_rate);
            assert_eq!(key.semitones_from(MusicalKey::FSharp), index as i8 - 6);
            assert!((engine.prepared[0].pitches[index].increment - expected).abs() < 1e-12);
        }
        engine.apply(TonicPadMessage::Start);
        engine.render();
        assert!(
            (engine.voices[0].as_ref().unwrap().cursor.position
                - f64::from(source_rate) / f64::from(output_rate))
            .abs()
                < 1e-12
        );
    }
}

#[test]
fn interpolates_both_channels_with_the_same_fraction() {
    let config = test_config(1000, 4);
    let pcm = vec![0.0, 0.0, 0.25, -0.5, 0.5, -1.0, 0.25, -0.5];
    let sample = PadSample::new(&config, 1000, 2, pcm).unwrap();
    let mut cursor = Cursor {
        position: 1.25,
        wrapped: false,
    };
    assert_eq!(cursor.linear(&sample), [0.3125, -0.625]);
    cursor.position = 3.5;
    assert_eq!(cursor.linear(&sample), [0.125, -0.25]);
    cursor.advance(&sample, 13.25);
    assert_eq!(cursor.position, 0.75);
    assert_eq!(cursor.linear(&sample), [0.1875, -0.375]);
}

#[test]
fn blends_both_curves_and_wraps_after_the_overlap() {
    for crossfade in [LoopCrossfade::Linear, LoopCrossfade::EqualPower] {
        let mut config = test_config(1000, 12);
        config.loop_start = 2;
        config.loop_end = 10;
        config.loop_crossfade_frames = 3;
        config.crossfade = crossfade;
        let pcm = (0..12)
            .flat_map(|frame| {
                let left = if frame < 5 { 0.4 } else { -0.2 };
                [left, -left / 2.0]
            })
            .collect();
        let sample = PadSample::new(&config, 1000, 2, pcm).unwrap();
        let expected = match crossfade {
            LoopCrossfade::Linear => 0.0,
            LoopCrossfade::EqualPower => -0.2 * (PI / 6.0).cos() + 0.4 * (PI / 6.0).sin(),
        };
        close(sample.frame(8)[0], expected as f32);
        let mut cursor = Cursor {
            position: 9.9999,
            wrapped: false,
        };
        let left_limit = cursor.linear(&sample);
        cursor.advance(&sample, 0.0002);
        let right_limit = cursor.linear(&sample);
        assert!(cursor.wrapped);
        assert!((cursor.position - 5.0001).abs() < 1e-10);
        assert!((right_limit[0] - left_limit[0]).abs() < 0.001);
        close(left_limit[1], -0.5 * left_limit[0]);
        close(right_limit[1], -0.5 * right_limit[0]);
        cursor.advance(&sample, 18.1999);
        assert!((cursor.position - 8.2).abs() < 1e-10);
    }
}

#[test]
fn attenuates_signal_above_the_output_nyquist() {
    let rms = |frequency: f64| {
        let pcm = (0..1920)
            .flat_map(|frame| {
                let left = (2.0 * PI * frequency * f64::from(frame) / 96_000.0).sin() as f32 * 0.1;
                [left, -left]
            })
            .collect();
        let bank = PadSampleBank::test_bank(96_000, vec![pcm]);
        let mut engine = PadEngine::new(bank, 48_000, 48_000, TonicPadEqConfig::default());
        engine.apply(TonicPadMessage::SetAttack { milliseconds: 5.0 });
        engine.apply(TonicPadMessage::Start);
        for _ in 0..960 {
            engine.mix_voices();
        }
        let sum: f32 = (0..960)
            .map(|_| {
                let [left, right] = engine.mix_voices();
                close(left, -right);
                left * left
            })
            .sum();
        (sum / 960.0).sqrt()
    };
    assert!(rms(2000.0) > 0.05);
    assert!(rms(32_000.0) < 0.001);
}

#[test]
fn times_envelopes_at_output_rate_and_releases_from_mid_attack() {
    let mut engine = constant_engine(1000);
    assert_eq!(engine.mix_voices(), [0.0; 2]);
    engine.apply(TonicPadMessage::Start);
    assert_eq!(engine.mix_voices(), [0.0; 2]);
    for _ in 1..5039 {
        engine.mix_voices();
    }
    close(engine.mix_voices()[0], LEVEL);
    engine.apply(TonicPadMessage::Stop);
    close(engine.mix_voices()[0], LEVEL);
    for _ in 1..5039 {
        engine.mix_voices();
    }
    assert!(engine.voices.iter().all(Option::is_none));
    assert_eq!(engine.mix_voices(), [0.0; 2]);

    engine.apply(TonicPadMessage::SetAttack { milliseconds: 20.0 });
    engine.apply(TonicPadMessage::SetRelease { milliseconds: 10.0 });
    engine.apply(TonicPadMessage::Start);
    for _ in 0..10 {
        engine.mix_voices();
    }
    engine.apply(TonicPadMessage::Stop);
    close(engine.mix_voices()[0], LEVEL / 2.0);
    let half = (1..=5).map(|_| engine.mix_voices()[0]).last().unwrap();
    close(half, LEVEL / 4.0);
    for _ in 6..10 {
        engine.mix_voices();
    }
    assert_eq!(engine.mix_voices(), [0.0; 2]);
}

#[test]
fn preserves_the_old_pitch_and_changes_pad_and_key_together() {
    let mut engine = constant_engine(1000);
    engine.apply(TonicPadMessage::SetAttack { milliseconds: 5.0 });
    engine.apply(TonicPadMessage::Start);
    for _ in 0..5 {
        engine.render();
    }
    engine.apply(TonicPadMessage::SetKey(MusicalKey::FSharp));
    engine.apply(TonicPadMessage::Start);
    close(engine.mix_voices()[0], LEVEL);
    assert_eq!(engine.voices.iter().flatten().count(), 1);
    assert_eq!(engine.voices[0].as_ref().unwrap().cursor.position, 6.0);

    engine.apply(TonicPadMessage::SetPadAndKey {
        pad: PadId(1),
        key: MusicalKey::C,
    });
    close(engine.mix_voices()[0], LEVEL);
    assert_eq!(engine.voices.iter().flatten().count(), 2);
    let prior = engine.voices[0].as_ref().unwrap();
    assert_eq!(prior.selection.key, MusicalKey::FSharp);
    assert_eq!(prior.cursor.position, 7.0);
    assert!(prior.release);
    let new = engine.voices[1].as_ref().unwrap();
    assert_eq!(new.selection.pad, PadId(1));
    assert_eq!(new.selection.key, MusicalKey::C);
    assert!((new.cursor.position - 2.0_f64.powf(-0.5)).abs() < 1e-12);

    engine.apply(TonicPadMessage::SetPad(PadId(0)));
    engine.render();
    assert_eq!(engine.selected.key, MusicalKey::C);
    assert_eq!(engine.voices[2].as_ref().unwrap().selection.pad, PadId(0));
    engine.apply(TonicPadMessage::SetKey(MusicalKey::D));
    engine.render();
    assert_eq!(engine.voices[3].as_ref().unwrap().selection.pad, PadId(0));
}

#[test]
fn bounds_rapid_transitions_and_retains_selection_while_stopped() {
    let mut engine = constant_engine(1000);
    engine.apply(TonicPadMessage::SetAttack { milliseconds: 5.0 });
    engine.apply(TonicPadMessage::SetRelease {
        milliseconds: 100.0,
    });
    engine.apply(TonicPadMessage::Start);
    let mut previous = 0.0_f32;
    for step in 0..100 {
        let pad = PadId((step % 2) as u32);
        let key = MusicalKey::ALL[step % 12];
        engine.apply(TonicPadMessage::SetPadAndKey { pad, key });
        for _ in 0..5 {
            let [left, right] = engine.render();
            assert!((left - previous).abs() < 0.04);
            close(left, -2.0 * right);
            previous = left;
        }
    }
    for _ in 0..200 {
        engine.render();
    }
    let final_voice = engine.voices[engine.current.unwrap()].as_ref().unwrap();
    assert_eq!(final_voice.selection.pad, PadId(1));
    assert_eq!(final_voice.selection.key, MusicalKey::DSharp);
    assert_eq!(engine.voices.iter().flatten().count(), 1);

    engine.apply(TonicPadMessage::Stop);
    engine.apply(TonicPadMessage::SetPad(PadId(0)));
    engine.apply(TonicPadMessage::SetKey(MusicalKey::FSharp));
    for _ in 0..100 {
        engine.render();
    }
    assert!(engine.render().iter().all(|sample| sample.abs() < 0.002));
    for _ in 0..1000 {
        engine.render();
    }
    assert!(!engine.active());
    engine.apply(TonicPadMessage::Start);
    close(engine.render()[0], 0.0);
    for _ in 0..4 {
        engine.render();
    }
    close(engine.mix_voices()[0], LEVEL);
}

#[test]
fn volume_retargets_without_a_discontinuity() {
    let mut engine = tone_engine(1000, 125.0, 1.0);
    let mut reference = tone_engine(1000, 125.0, 1.0);
    for pad in [&mut engine, &mut reference] {
        pad.apply(TonicPadMessage::SetAttack { milliseconds: 0.0 });
        pad.apply(TonicPadMessage::Start);
        for _ in 0..32 {
            pad.render();
        }
    }
    engine.apply(TonicPadMessage::SetVolume(0.0));
    close(engine.render()[0], reference.render()[0]);
    for _ in 1..10 {
        engine.render();
        reference.render();
    }
    engine.apply(TonicPadMessage::SetVolume(0.8));
    close(engine.render()[0], reference.render()[0] * 0.5);
    for _ in 1..20 {
        engine.render();
        reference.render();
    }
    close(engine.render()[0], reference.render()[0] * 0.8);
}

#[test]
fn full_volume_uses_single_voice_headroom_and_bounds_overlaps() {
    let pcm = [1.0, -1.0].repeat(64);
    let bank = PadSampleBank::test_bank(1000, vec![pcm; VOICE_COUNT]);
    let mut engine = PadEngine::new(bank, 1000, 1000, TonicPadEqConfig::default());
    engine.apply(TonicPadMessage::SetAttack { milliseconds: 0.0 });
    engine.apply(TonicPadMessage::SetRelease {
        milliseconds: 1000.0,
    });
    engine.apply(TonicPadMessage::SetVolume(1.0));
    engine.apply(TonicPadMessage::Start);
    for _ in 0..5 {
        engine.mix_voices();
    }
    let full_volume = engine.mix_voices()[0];
    assert!(full_volume > 0.3);
    close(full_volume, engine.prepared[0].gain);

    for index in 1..VOICE_COUNT {
        engine.apply(TonicPadMessage::SetPad(PadId(index as u32)));
        for _ in 0..5 {
            let [left, right] = engine.mix_voices();
            assert!(left <= PAD_PEAK as f32 + 1e-5);
            close(left, -right);
        }
    }
    assert_eq!(engine.voices.iter().flatten().count(), VOICE_COUNT);
    close(engine.mix_voices()[0], full_volume);
}

fn tone_engine(rate: u32, hz: f64, initial_brightness: f32) -> PadEngine {
    let tone: Vec<_> = (0..128)
        .flat_map(|frame| {
            let sample = LEVEL * (2.0 * PI * hz * f64::from(frame) / f64::from(rate)).sin() as f32;
            [sample, -sample]
        })
        .collect();
    PadEngine::new(
        PadSampleBank::test_bank(rate, vec![tone.clone(), tone]),
        rate,
        rate,
        TonicPadEqConfig {
            initial_brightness,
            ..TonicPadEqConfig::default()
        },
    )
}

#[test]
fn brightness_preserves_voice_progress_and_survives_selection_and_restart() {
    let mut engine = tone_engine(48_000, 6000.0, 1.0);
    let mut reference = tone_engine(48_000, 6000.0, 1.0);
    for pad in [&mut engine, &mut reference] {
        pad.apply(TonicPadMessage::SetAttack {
            milliseconds: 100.0,
        });
        pad.apply(TonicPadMessage::SetRelease { milliseconds: 30.0 });
        pad.apply(TonicPadMessage::Start);
        for _ in 0..2530 {
            pad.render();
        }
    }

    engine.apply(TonicPadMessage::SetBrightness(0.0));
    assert_eq!(engine.render(), reference.render());
    for _ in 0..500 {
        engine.render();
        reference.render();
    }
    assert_eq!(engine.current, reference.current);
    assert_eq!(engine.voices.iter().flatten().count(), 1);
    let changed = engine.voices[engine.current.unwrap()].as_ref().unwrap();
    let original = reference.voices[reference.current.unwrap()]
        .as_ref()
        .unwrap();
    assert_eq!(changed.cursor.position, original.cursor.position);
    assert_eq!(changed.cursor.wrapped, original.cursor.wrapped);
    assert_eq!(changed.gain.elapsed, original.gain.elapsed);
    assert_eq!(changed.gain.value(), original.gain.value());

    for pad in [&mut engine, &mut reference] {
        for _ in 0..15_000 {
            pad.render();
        }
        pad.apply(TonicPadMessage::SetPadAndKey {
            pad: PadId(1),
            key: MusicalKey::E,
        });
        pad.render();
        assert_eq!(pad.voices.iter().flatten().count(), 2);
        assert!(pad.voices[0].as_ref().unwrap().release);
    }
    let peak = |pad: &mut PadEngine, frames| {
        (0..frames)
            .map(|_| pad.render()[0].abs())
            .fold(0.0_f32, f32::max)
    };
    assert!(peak(&mut engine, 1000) < peak(&mut reference, 1000) * 0.25);
    for pad in [&mut engine, &mut reference] {
        pad.apply(TonicPadMessage::Stop);
        peak(pad, 48_000);
        assert!(!pad.active());
        pad.apply(TonicPadMessage::SetKey(MusicalKey::FSharp));
        pad.apply(TonicPadMessage::Start);
        peak(pad, 4800);
    }
    let dark = peak(&mut engine, 1024);
    let bright = peak(&mut reference, 1024);
    assert!(
        dark < bright * 0.01,
        "dark peak {dark}, bright peak {bright}"
    );
}
