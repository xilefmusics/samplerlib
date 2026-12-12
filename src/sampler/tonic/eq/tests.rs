use super::*;
use std::f64::consts::TAU;

const RATE: u32 = 48_000;

fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected} ± {tolerance}, got {actual}"
    );
}

fn sine(frame: u32, hz: f64, rate: u32) -> f64 {
    (TAU * f64::from(frame) * hz / f64::from(rate)).sin()
}

fn response_db(hz: f64, mut filter: impl FnMut(f64) -> f64) -> f64 {
    let mut power = 0.0;
    for frame in 0..RATE {
        let output = filter(sine(frame, hz, RATE));
        if frame >= RATE / 2 {
            power += output * output;
        }
    }
    10.0 * (power * 4.0 / f64::from(RATE)).log10()
}

#[test]
fn brightness_maps_logarithmically_and_clamps_to_safe_cutoffs() {
    let mut eq = TonicPadEq::new(RATE, RATE, TonicPadEqConfig::default());
    near(eq.cutoff.current_log_hz.exp(), 15_000.0, 1e-9);
    for (brightness, expected) in [
        (-2.0, 250.0),
        (0.0, 250.0),
        (0.25, 695.789),
        (0.5, (250.0_f64 * 15_000.0).sqrt()),
        (0.75, 5389.562),
        (1.0, 15_000.0),
        (2.0, 15_000.0),
    ] {
        eq.set_brightness(brightness);
        near(eq.cutoff.target_log_hz.exp(), expected, 0.01);
    }
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        eq.set_brightness(value);
        near(eq.cutoff.target_log_hz.exp(), 15_000.0, 1e-9);
    }

    let config = TonicPadEqConfig {
        initial_brightness: 0.5,
        min_cutoff_hz: 100.0,
        max_cutoff_hz: 10_000.0,
        smoothing_time_ms: 20.0,
    };
    let mut eq = TonicPadEq::new(96_000, 16_000, config);
    near(eq.cutoff.current_log_hz.exp(), 1000.0, 1e-9);
    eq.set_brightness(1.0);
    near(eq.cutoff.target_log_hz.exp(), 7200.0, 1e-9);
    eq.set_brightness(0.0);
    near(eq.cutoff.target_log_hz.exp(), 100.0, 1e-9);
    let eq = TonicPadEq::new(2560, 100, TonicPadEqConfig::default());
    near(eq.cutoff.current_log_hz.exp(), 45.0, 1e-9);
    near(eq.cutoff.log_hz(0.0).exp(), 45.0, 1e-9);
}

#[test]
fn butterworth_sections_have_the_requested_cutoffs_and_slopes() {
    let eq = TonicPadEq::new(RATE, RATE, TonicPadEqConfig::default());
    let hp_db = |hz| {
        let mut states = [[0.0; 2]; 4];
        response_db(hz, |input| {
            eq.fixed[..4]
                .iter()
                .zip(&mut states)
                .fold(input, |signal, (filter, state)| {
                    filter.process(signal, state)
                })
        })
    };
    near(hp_db(72.0), -3.0103, 0.05);
    near(hp_db(200.0), 0.0, 0.01);
    assert!(hp_db(36.0) < -47.0);
    near(hp_db(18.0) - hp_db(9.0), 48.16, 0.3);

    for cutoff_hz in [250.0, 15_000.0] {
        let low_pass = LowPass::new(f64::from(RATE), cutoff_hz);
        let lp_db = |hz| {
            let mut state = ChannelState::default();
            response_db(hz, |input| low_pass.process(input, &mut state))
        };
        near(lp_db(cutoff_hz), -3.0103, 0.05);
        if cutoff_hz == 250.0 {
            near(lp_db(100.0), 0.0, 0.03);
            assert!(lp_db(1000.0) < -35.0);
            near(lp_db(1000.0) - lp_db(500.0), -18.0, 0.3);
        }
    }
}

#[test]
fn shelf_and_peaks_follow_their_rbj_responses() {
    let eq = TonicPadEq::new(RATE, RATE, TonicPadEqConfig::default());
    let band_db = |index: usize, hz| {
        let mut state = [0.0; 2];
        response_db(hz, |input| eq.fixed[index].process(input, &mut state))
    };
    near(band_db(4, 8.0), -5.0, 0.06);
    near(band_db(4, 81.5), -2.5, 0.04);
    near(band_db(4, 2000.0), 0.0, 0.02);
    for (index, hz, gain, q) in [(5, 830.0, -2.0, 0.30), (6, 2180.0, -2.2, 0.20)] {
        let octave = 2.0 * (PI * hz / f64::from(RATE)).tan();
        let sample_hz = octave.atan() * f64::from(RATE) / PI;
        let depth = 1.5 * 1.5 * q * q;
        let amplitude = 10.0_f64.powf(gain / 40.0);
        let expected = 10.0
            * ((depth + amplitude * amplitude) / (depth + 1.0 / (amplitude * amplitude))).log10();
        near(band_db(index, hz), gain, 0.03);
        near(band_db(index, sample_hz), expected, 0.03);
        near(band_db(index, 20.0), 0.0, 0.02);
    }
}

#[test]
fn smoothing_respects_configured_time_and_ignores_duplicate_targets() {
    for (rate, milliseconds) in [(44_100, 50.0), (48_000, 20.0), (96_000, 50.0)] {
        let config = TonicPadEqConfig {
            smoothing_time_ms: milliseconds,
            ..TonicPadEqConfig::default()
        };
        let mut eq = TonicPadEq::new(rate, rate, config);
        let mut reference = TonicPadEq::new(rate, rate, config);
        let start = eq.cutoff.current_log_hz;
        eq.set_brightness(0.0);
        reference.set_brightness(0.0);
        let target = eq.cutoff.target_log_hz;
        let mut previous = start;
        let mut updates = 0;
        let frames = (f64::from(rate) * milliseconds / 1000.0) as u32;
        for frame in 0..frames {
            eq.set_brightness(-0.2);
            let input = [sine(frame, 1200.0, rate) as f32 * 0.25; 2];
            assert_eq!(eq.process_frame(input), reference.process_frame(input));
            let cutoff = eq.cutoff.current_log_hz;
            assert!((target..=previous).contains(&cutoff));
            if cutoff != previous {
                updates += 1;
            }
            assert!((cutoff - previous).abs() < 0.06);
            previous = cutoff;
        }
        near(
            (previous - target) / (start - target),
            (-1.0_f64).exp(),
            0.01,
        );
        assert_eq!(updates, frames / eq.cutoff.interval);

        for _ in 0..rate {
            eq.process_frame([0.0; 2]);
        }
        assert_eq!(eq.cutoff.current_log_hz, target);
        eq.set_brightness(0.0);
        assert!((0..rate).all(|_| eq.cutoff.advance().is_none()));
    }
}

#[test]
fn impulse_decays_independently_on_each_channel_and_recovers_invalid_state() {
    for rate in [44_100, 48_000, 96_000] {
        let mut eq = TonicPadEq::new(rate, rate, TonicPadEqConfig::default());
        let first = eq.process_frame([1.0, f32::NAN]);
        assert!(first[0] > 0.0 && first[0].is_finite());
        assert_eq!(first[1], 0.0);
        assert!(eq.has_tail());
        let next = eq.process_frame([f32::NEG_INFINITY, 0.0]);
        assert_ne!(next[0], 0.0);
        assert!(next[0].is_finite());
        for frame in 2..rate {
            let [left, right] = eq.process_frame([0.0; 2]);
            assert!(left.is_finite());
            assert_eq!(right, 0.0);
            if frame > rate / 2 {
                assert!(left.abs() < 1e-15);
            }
        }
        assert!(!eq.has_tail());
        eq.channels[0].low = f64::INFINITY;
        let [left, right] = eq.process_frame([0.0, 1.0]);
        assert_eq!(left, 0.0);
        assert_eq!(right, first[0]);
        assert_eq!(eq.process_frame([0.0; 2])[0], 0.0);
    }
}

#[test]
fn rapid_brightness_changes_stay_bounded_with_small_control_step_transients() {
    for rate in [44_100, 48_000, 96_000] {
        let mut eq = TonicPadEq::new(rate, rate, TonicPadEqConfig::default());
        let mut held = TonicPadEq::new(rate, rate, TonicPadEqConfig::default());
        for frame in 0..rate / 2 {
            if frame < rate / 4 && frame % 127 == 0 {
                eq.set_brightness(if frame % 254 == 0 { 0.0 } else { 1.0 });
            }
            if frame == rate / 4 {
                eq.set_brightness(0.0);
            }
            let input = [
                (sine(frame, 180.0, rate) * 0.15 + sine(frame, 4500.0, rate) * 0.1) as f32,
                (sine(frame, 700.0, rate) * 0.2) as f32,
            ];
            held.channels = eq.channels;
            held.low_pass = LowPass::new(eq.sample_rate, eq.cutoff.current_log_hz.exp());
            let unchanged = held.process_frame(input);
            let output = eq.process_frame(input);
            for (sample, reference) in output.into_iter().zip(unchanged) {
                assert!(sample.is_finite() && sample.abs() < 0.4);
                assert!((sample - reference).abs() < 0.008);
            }
        }
    }
}
