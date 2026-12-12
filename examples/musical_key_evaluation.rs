use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use samplerlib::algorithms::{
    detect_musical_key, DetectMusicalKeyConfig, KeyScoringWeights, MusicalKey,
};

const ALL_KEYS: [MusicalKey; 12] = [
    MusicalKey::C,
    MusicalKey::CSharp,
    MusicalKey::D,
    MusicalKey::DSharp,
    MusicalKey::E,
    MusicalKey::F,
    MusicalKey::FSharp,
    MusicalKey::G,
    MusicalKey::GSharp,
    MusicalKey::A,
    MusicalKey::ASharp,
    MusicalKey::B,
];

struct TrackingAllocator;

static CURRENT_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            record_allocation(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            record_allocation(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        CURRENT_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let replacement = unsafe { System.realloc(pointer, layout, new_size) };
        if !replacement.is_null() {
            let current = CURRENT_BYTES.load(Ordering::Relaxed);
            let adjusted = current
                .saturating_sub(layout.size())
                .saturating_add(new_size);
            CURRENT_BYTES.store(adjusted, Ordering::Relaxed);
            record_peak(adjusted);
        }
        replacement
    }
}

struct Recording {
    label: Option<MusicalKey>,
    sample_rate: u32,
    path: PathBuf,
}

#[derive(Clone)]
struct Stage {
    name: &'static str,
    config: DetectMusicalKeyConfig,
}

#[derive(Default)]
struct Metrics {
    count: usize,
    exact: usize,
    top_two: usize,
    top_three: usize,
    unknown_count: usize,
    unknown_false_positives: usize,
    elapsed: Duration,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments.is_empty() || arguments.len() > 2 {
        return Err(
            "usage: musical_key_evaluation <manifest.tsv> [--ablation] | --synthetic [--ablation]"
                .into(),
        );
    }
    let run_ablation = arguments
        .get(1)
        .is_some_and(|argument| argument == "--ablation");
    if arguments.len() == 2 && !run_ablation {
        return Err("the optional argument must be --ablation".into());
    }
    if arguments[0] == "--synthetic" {
        let stages = if run_ablation {
            ablation_stages()
        } else {
            vec![Stage {
                name: "synthetic",
                config: DetectMusicalKeyConfig::default(),
            }]
        };
        for stage in stages {
            let metrics = evaluate_synthetic(stage.config)?;
            print_metrics(stage.name, &metrics);
        }
        let peak = PEAK_BYTES.load(Ordering::Relaxed);
        println!(
            "peak tracked allocations: {:.2} MiB",
            peak as f64 / 1_048_576.0
        );
        return Ok(());
    }
    let manifest = PathBuf::from(&arguments[0]);
    let recordings = read_manifest(&manifest)?;
    if recordings.is_empty() {
        return Err("manifest contains no recordings".into());
    }
    let stages = if run_ablation {
        ablation_stages()
    } else {
        vec![Stage {
            name: "default",
            config: DetectMusicalKeyConfig::default(),
        }]
    };
    for stage in stages {
        let metrics = evaluate(&recordings, stage.config)?;
        print_metrics(stage.name, &metrics);
    }
    let peak = PEAK_BYTES.load(Ordering::Relaxed);
    println!(
        "peak tracked allocations: {:.2} MiB",
        peak as f64 / 1_048_576.0
    );
    Ok(())
}

fn read_manifest(path: &Path) -> Result<Vec<Recording>, Box<dyn std::error::Error>> {
    let contents = fs::read_to_string(path)?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let mut recordings = Vec::new();
    for (line_number, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("#") || line.starts_with("expected_key\t") {
            continue;
        }
        let fields = line.splitn(3, '\t').collect::<Vec<_>>();
        if fields.len() != 3 {
            return Err(format!(
                "manifest line {} must have three tab-separated fields",
                line_number + 1
            )
            .into());
        }
        let label = if fields[0] == "?" || fields[0].eq_ignore_ascii_case("unknown") {
            None
        } else {
            Some(parse_key(fields[0]).ok_or_else(|| {
                format!("manifest line {} has an invalid key label", line_number + 1)
            })?)
        };
        let sample_rate = fields[1].parse::<u32>()?;
        let input_path = Path::new(fields[2]);
        let input_path = if input_path.is_absolute() {
            input_path.to_path_buf()
        } else {
            base.join(input_path)
        };
        recordings.push(Recording {
            label,
            sample_rate,
            path: input_path,
        });
    }
    Ok(recordings)
}

fn evaluate(
    recordings: &[Recording],
    config: DetectMusicalKeyConfig,
) -> Result<Metrics, Box<dyn std::error::Error>> {
    let mut metrics = Metrics::default();
    for recording in recordings {
        let bytes = fs::read(&recording.path)?;
        if bytes.len() % 4 != 0 {
            return Err(format!(
                "{} is not a little-endian f32 PCM file",
                recording.path.display()
            )
            .into());
        }
        let samples = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect::<Vec<_>>();
        let start = Instant::now();
        let result = detect_musical_key(&samples, recording.sample_rate, &config)?;
        metrics.elapsed += start.elapsed();
        metrics.count += 1;
        match recording.label {
            Some(expected) => {
                metrics.exact += usize::from(result.key == Some(expected));
                metrics.top_two += usize::from(
                    result
                        .candidates
                        .iter()
                        .take(2)
                        .any(|candidate| candidate.key == expected),
                );
                metrics.top_three += usize::from(
                    result
                        .candidates
                        .iter()
                        .take(3)
                        .any(|candidate| candidate.key == expected),
                );
            }
            None => {
                metrics.unknown_count += 1;
                metrics.unknown_false_positives += usize::from(result.key.is_some());
            }
        }
    }
    Ok(metrics)
}

fn evaluate_synthetic(
    config: DetectMusicalKeyConfig,
) -> Result<Metrics, Box<dyn std::error::Error>> {
    let mut metrics = Metrics::default();
    for (key, &expected) in ALL_KEYS.iter().enumerate() {
        for minor in [false, true] {
            let samples = synthetic_progression(key, minor, 22_050, 8);
            let start = Instant::now();
            let result = detect_musical_key(&samples, 22_050, &config)?;
            metrics.elapsed += start.elapsed();
            metrics.count += 1;
            metrics.exact += usize::from(result.key == Some(expected));
            metrics.top_two += usize::from(
                result
                    .candidates
                    .iter()
                    .take(2)
                    .any(|candidate| candidate.key == expected),
            );
            metrics.top_three += usize::from(
                result
                    .candidates
                    .iter()
                    .take(3)
                    .any(|candidate| candidate.key == expected),
            );
        }
    }
    Ok(metrics)
}

fn synthetic_progression(key: usize, minor: bool, sample_rate: u32, duration: usize) -> Vec<f32> {
    let major = [[0, 4, 7], [7, 11, 2], [9, 0, 4], [5, 9, 0]];
    let minor_chords = [[0, 3, 7], [8, 0, 3], [3, 7, 10], [10, 2, 5]];
    let tonic = if minor { (key + 9) % 12 } else { key };
    let mut samples = vec![0.0f32; sample_rate as usize * duration];
    let chord_samples = samples.len() / 4;
    for (chord_index, segment) in samples.chunks_mut(chord_samples).enumerate() {
        let chord = if minor {
            minor_chords[chord_index]
        } else {
            major[chord_index]
        };
        let segment_length = segment.len();
        for (index, sample) in segment.iter_mut().enumerate() {
            let time = (index + chord_index * chord_samples) as f64 / f64::from(sample_rate);
            let edge =
                index.min(segment_length - 1 - index) as f64 / (f64::from(sample_rate) * 0.03);
            let fade = edge.clamp(0.0, 1.0);
            let envelope = fade * fade * (3.0 - 2.0 * fade);
            let mut value = 0.0;
            for pitch_class in chord {
                let midi_pitch = tonic + pitch_class;
                for octave in [36usize, 48, 60] {
                    let midi = octave + midi_pitch;
                    let frequency = 440.0 * 2.0f64.powf((midi as f64 - 69.0) / 12.0);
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

fn print_metrics(name: &str, metrics: &Metrics) {
    let labeled = metrics.count - metrics.unknown_count;
    let exact = percentage(metrics.exact, labeled);
    let top_two = percentage(metrics.top_two, labeled);
    let top_three = percentage(metrics.top_three, labeled);
    let false_positive = percentage(metrics.unknown_false_positives, metrics.unknown_count);
    let average_ms = if metrics.count > 0 {
        metrics.elapsed.as_secs_f64() * 1_000.0 / metrics.count as f64
    } else {
        0.0
    };
    println!(
        "{name}: exact={exact:.1}% top2={top_two:.1}% top3={top_three:.1}% unknown_false_positive={false_positive:.1}% recordings={} elapsed={:.2}s average={average_ms:.1}ms",
        metrics.count,
        metrics.elapsed.as_secs_f64()
    );
}

fn percentage(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 * 100.0 / denominator as f64
    }
}

fn parse_key(value: &str) -> Option<MusicalKey> {
    Some(match value.trim().to_ascii_lowercase().as_str() {
        "c" => MusicalKey::C,
        "c#" | "db" => MusicalKey::CSharp,
        "d" => MusicalKey::D,
        "d#" | "eb" => MusicalKey::DSharp,
        "e" => MusicalKey::E,
        "f" => MusicalKey::F,
        "f#" | "gb" => MusicalKey::FSharp,
        "g" => MusicalKey::G,
        "g#" | "ab" => MusicalKey::GSharp,
        "a" => MusicalKey::A,
        "a#" | "bb" => MusicalKey::ASharp,
        "b" => MusicalKey::B,
        _ => return None,
    })
}

fn ablation_stages() -> Vec<Stage> {
    let base = DetectMusicalKeyConfig {
        tuning_correction: false,
        harmonic_separation: false,
        nnls_enabled: false,
        detect_key_changes: false,
        ..DetectMusicalKeyConfig::default()
    };
    let mut stages = Vec::new();
    let mut stage_a = base.clone();
    stage_a.use_multiple_key_profiles = false;
    stage_a.weights = weights(1.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    stages.push(Stage {
        name: "A",
        config: stage_a,
    });
    let mut stage_b = base.clone();
    stage_b.weights = weights(1.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    stages.push(Stage {
        name: "B",
        config: stage_b.clone(),
    });
    let mut stage_c = stage_b.clone();
    stage_c.tuning_correction = true;
    stages.push(Stage {
        name: "C",
        config: stage_c.clone(),
    });
    let mut stage_d = stage_c.clone();
    stage_d.harmonic_separation = true;
    stages.push(Stage {
        name: "D",
        config: stage_d.clone(),
    });
    let mut stage_e = stage_d.clone();
    stage_e.nnls_enabled = true;
    stages.push(Stage {
        name: "E",
        config: stage_e.clone(),
    });
    let mut stage_f = stage_e.clone();
    stage_f.weights = weights(0.8, 0.0, 0.2, 0.0, 0.0, 0.0);
    stages.push(Stage {
        name: "F",
        config: stage_f.clone(),
    });
    let mut stage_g = stage_f.clone();
    stage_g.weights = weights(0.7, 0.0, 0.2, 0.1, 0.0, 0.0);
    stages.push(Stage {
        name: "G",
        config: stage_g.clone(),
    });
    stage_g.weights = weights(0.50, 0.15, 0.15, 0.10, 0.05, 0.05);
    stage_g.detect_key_changes = true;
    stages.push(Stage {
        name: "H",
        config: stage_g,
    });
    stages
}

fn weights(
    multi_profile: f64,
    diatonic: f64,
    chord_compatibility: f64,
    harmonic_progression: f64,
    bass: f64,
    temporal: f64,
) -> KeyScoringWeights {
    KeyScoringWeights {
        multi_profile,
        diatonic,
        chord_compatibility,
        harmonic_progression,
        bass,
        temporal,
    }
}

fn record_allocation(size: usize) {
    let current = CURRENT_BYTES.fetch_add(size, Ordering::Relaxed) + size;
    record_peak(current);
}

fn record_peak(current: usize) {
    let mut peak = PEAK_BYTES.load(Ordering::Relaxed);
    while current > peak {
        match PEAK_BYTES.compare_exchange_weak(peak, current, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(actual) => peak = actual,
        }
    }
}
