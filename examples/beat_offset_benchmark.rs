use samplerlib::algorithms::{detect_beat_offset, DetectBeatOffsetConfig};
use std::hint::black_box;
use std::time::Instant;

fn impulse_train(sample_rate: u32, period: f64, offset: usize, beats: usize) -> Vec<f32> {
    let frames = (beats as f64 * period + sample_rate as f64 * 0.05).ceil() as usize;
    let mut samples = vec![0.0; frames];
    for beat in 0..beats {
        let position = (beat as f64 * period + offset as f64).round() as usize;
        if position < samples.len() {
            samples[position] = 1.0;
        }
    }
    samples
}

fn add_click(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
    let duration = (sample_rate as usize / 300)
        .max(8)
        .min(samples.len().saturating_sub(position));
    for index in 0..duration {
        let time = index as f32 / sample_rate as f32;
        let waveform = if index == 0 {
            1.0
        } else {
            (std::f32::consts::TAU * 1_800.0 * time).sin()
        };
        samples[position + index] += amplitude * (-time / 0.0015).exp() * waveform;
    }
}

fn add_kick(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
    let duration = (sample_rate as usize / 12).min(samples.len().saturating_sub(position));
    for index in 0..duration {
        let time = index as f32 / sample_rate as f32;
        let attack = if index == 0 { 0.35 } else { 0.0 };
        let body = (-time / 0.035).exp() * (std::f32::consts::TAU * 58.0 * time).sin();
        samples[position + index] += amplitude * (0.8 * body + attack);
    }
}

fn add_hat(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
    let duration = (sample_rate as usize / 100).min(samples.len().saturating_sub(position));
    for index in 0..duration {
        let time = index as f32 / sample_rate as f32;
        let body = (std::f32::consts::TAU * 8_000.0 * time).sin()
            + 0.4 * (std::f32::consts::TAU * 11_000.0 * time).sin();
        samples[position + index] += amplitude * (-time / 0.0025).exp() * body;
    }
}

fn add_snare(samples: &mut [f32], position: usize, amplitude: f32, sample_rate: u32) {
    let duration = (sample_rate as usize / 20).min(samples.len().saturating_sub(position));
    let mut state = position as u32 ^ 0x9e37_79b9;
    for index in 0..duration {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = ((state >> 8) as f32 / 16_777_216.0 - 0.5) * 2.0;
        let time = index as f32 / sample_rate as f32;
        samples[position + index] += amplitude * noise * (-time / 0.012).exp();
    }
}

fn report_case(name: &str, sample_rate: u32, period: f64, expected: usize, samples: &[f32]) {
    let beat_per_minute = f64::from(sample_rate) * 60.0 / period;
    let result = detect_beat_offset(
        samples,
        sample_rate,
        beat_per_minute,
        &DetectBeatOffsetConfig::default(),
    );
    if let Ok(result) = result.and_then(|result| {
        result
            .offset
            .map(|offset| {
                (
                    offset,
                    result.confidence.unwrap_or_default(),
                    result.alternative_offset,
                )
            })
            .ok_or(samplerlib::algorithms::DetectBeatOffsetError::BeatOffsetNotFound)
    }) {
        let (offset, confidence, alternative_offset) = result;
        let difference = (offset as f64 - expected as f64).abs();
        let error = difference.min(period - difference);
        println!(
            "{name:20} detected={} expected={expected} error_samples={error:.2} error_ms={:.3} confidence={:.3} alternative={:?}",
            offset,
            error * 1_000.0 / f64::from(sample_rate),
            confidence,
            alternative_offset
        );
    } else {
        println!("{name:20} no meaningful result");
    }
}

fn main() {
    println!("Synthetic offset accuracy");
    for sample_rate in [44_100, 48_000, 96_000] {
        for bpm in [60.0, 67.0, 73.0, 90.0, 120.0, 127.0, 150.0, 180.0] {
            let period = f64::from(sample_rate) * 60.0 / bpm;
            let offset = (period * 0.183).round() as usize;
            let samples = impulse_train(sample_rate, period, offset, 24);
            let name = format!("impulse {sample_rate}Hz {bpm}bpm");
            report_case(&name, sample_rate, period, offset, &samples);
        }
    }

    let sample_rate = 48_000;
    let period = 24_000.0;
    let offset = 4_320;
    let frames = (32.0 * period + sample_rate as f64 * 0.05).ceil() as usize;
    for (name, kind) in [("short click", 0), ("kick", 1), ("snare", 2)] {
        let mut samples = vec![0.0; frames];
        for beat in 0..32 {
            let position = (beat as f64 * period + offset as f64).round() as usize;
            match kind {
                0 => add_click(&mut samples, position, 0.4, sample_rate),
                1 => add_kick(&mut samples, position, 0.8, sample_rate),
                _ => add_snare(&mut samples, position, 0.7, sample_rate),
            }
        }
        report_case(name, sample_rate, period, offset, &samples);
    }

    let mut offbeat_samples = vec![0.0; frames];
    for beat in 0..32 {
        let onbeat = (beat as f64 * period + offset as f64).round() as usize;
        let offbeat = (beat as f64 * period + offset as f64 + period * 0.5).round() as usize;
        add_kick(&mut offbeat_samples, onbeat, 0.18, sample_rate);
        add_hat(&mut offbeat_samples, offbeat, 0.9, sample_rate);
    }
    report_case(
        "offbeat hats",
        sample_rate,
        period,
        offset,
        &offbeat_samples,
    );

    let mut ambiguous = vec![0.0; (48.0 * period + sample_rate as f64 * 0.05) as usize];
    for subdivision in 0..96 {
        let position = (subdivision as f64 * period * 0.5 + offset as f64).round() as usize;
        add_click(&mut ambiguous, position, 0.5, sample_rate);
    }
    let ambiguous_result = detect_beat_offset(
        &ambiguous,
        sample_rate,
        120.0,
        &DetectBeatOffsetConfig::default(),
    );
    println!("ambiguous eighth note {ambiguous_result:?}");

    let sample_rate = 48_000_u32;
    let period = 24_000.0_f64;
    let offset = 4_320_usize;
    let frames = sample_rate as usize * 240;
    let mut samples = vec![0.0_f32; frames];
    for beat in 0..480 {
        let position = (beat as f64 * period + offset as f64).round() as usize;
        if position < samples.len() {
            samples[position] = 1.0;
        }
    }
    let start = Instant::now();
    let result = detect_beat_offset(
        black_box(&samples),
        sample_rate,
        120.0,
        &DetectBeatOffsetConfig::default(),
    );
    let elapsed = start.elapsed();
    println!(
        "result={result:?} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1_000.0
    );
    run_performance_matrix();
}

fn run_performance_matrix() {
    println!("\nPerformance matrix");
    for sample_rate in [44_100, 48_000, 96_000] {
        for hop_ms in [2.0, 4.0, 5.0] {
            benchmark_case(sample_rate, 30, hop_ms, false, 120.0);
        }
    }
    for sample_rate in [44_100, 48_000, 96_000] {
        for duration_seconds in [30, 180, 300, 600] {
            benchmark_case(sample_rate, duration_seconds, 5.0, false, 120.1);
            benchmark_case(sample_rate, duration_seconds, 5.0, true, 120.1);
        }
    }
    benchmark_four_minute_baseline_case();
}

fn benchmark_case(
    sample_rate: u32,
    duration_seconds: usize,
    hop_ms: f64,
    refine_tempo: bool,
    actual_bpm: f64,
) {
    let supplied_bpm = 120.0;
    let actual_period = f64::from(sample_rate) * 60.0 / actual_bpm;
    let supplied_period = f64::from(sample_rate) * 60.0 / supplied_bpm;
    let offset = (supplied_period * 0.18).round() as usize;
    let beats = (duration_seconds as f64 * actual_bpm / 60.0).floor() as usize;
    let frames = (duration_seconds as f64 * f64::from(sample_rate)).ceil() as usize;
    let mut samples = vec![0.0_f32; frames];
    for beat in 0..beats {
        let position = (beat as f64 * actual_period + offset as f64).round() as usize;
        if position < samples.len() {
            samples[position] = 1.0;
        }
    }
    let config = DetectBeatOffsetConfig {
        fft_hop_ms: hop_ms,
        refine_tempo,
        ..DetectBeatOffsetConfig::default()
    };
    let mut timings = Vec::with_capacity(3);
    let mut result = None;
    for _ in 0..3 {
        let start = Instant::now();
        result = Some(detect_beat_offset(
            black_box(&samples),
            sample_rate,
            supplied_bpm,
            &config,
        ));
        timings.push(start.elapsed().as_secs_f64());
    }
    timings.sort_by(f64::total_cmp);
    let elapsed = timings[1];
    let duration = duration_seconds as f64;
    if let Ok(result) = result.unwrap() {
        let offset_error_ms = result.offset.map(|result_offset| {
            let difference = (f64::from(result_offset) - offset as f64).abs();
            difference.min(supplied_period - difference) * 1_000.0 / f64::from(sample_rate)
        });
        let estimated_bpm = result.estimated_bpm.unwrap_or(supplied_bpm);
        let estimated_offset = result
            .estimated_offset
            .or(result.offset)
            .unwrap_or(offset as u32) as f64;
        let estimated_period = f64::from(sample_rate) * 60.0 / estimated_bpm;
        let actual_last = offset as f64 + (beats.saturating_sub(1)) as f64 * actual_period;
        let estimated_last = estimated_offset + (beats.saturating_sub(1)) as f64 * estimated_period;
        let end_error_ms = (estimated_last - actual_last).abs() * 1_000.0 / f64::from(sample_rate);
        let offset_error =
            offset_error_ms.map_or_else(|| "n/a".to_owned(), |error| format!("{error:.3}"));
        println!(
            "rate={sample_rate:6} duration={duration_seconds:4}s hop={hop_ms:3.0}ms refine={refine_tempo:5} elapsed={:8.3}ms rtf={:.6} offset_error={offset_error}ms end_error={end_error_ms:8.3}ms estimated_bpm={:?}",
            elapsed * 1_000.0,
            elapsed / duration,
            result.estimated_bpm
        );
    } else {
        println!(
            "rate={sample_rate:6} duration={duration_seconds:4}s hop={hop_ms:3.0}ms refine={refine_tempo:5} elapsed={:8.3}ms rtf={:.6} no result",
            elapsed * 1_000.0,
            elapsed / duration
        );
    }
}

fn benchmark_four_minute_baseline_case() {
    let sample_rate = 48_000;
    let period = 24_000.0_f64;
    let offset = 4_320_usize;
    let mut samples = vec![0.0_f32; sample_rate as usize * 240];
    for beat in 0..480 {
        let position = (beat as f64 * period + offset as f64).round() as usize;
        if position < samples.len() {
            samples[position] = 1.0;
        }
    }
    let start = Instant::now();
    let result = detect_beat_offset(
        black_box(&samples),
        sample_rate,
        120.0,
        &DetectBeatOffsetConfig::default(),
    );
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "baseline comparison rate={sample_rate} duration=240s hop=5ms elapsed={:.3}ms rtf={:.6} result={result:?}",
        elapsed * 1_000.0,
        elapsed / 240.0
    );
}
