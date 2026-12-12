use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use samplerlib::algorithms::{
    detect_beat_offset, detect_musical_key, DetectBeatOffsetConfig, DetectBeatOffsetError,
    DetectMusicalKeyConfig,
};
use samplerlib::sample::decode_mp3;

#[path = "support/tracking_allocator.rs"]
mod tracking_allocator;

const DEFAULT_TRACK: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/example_key_F_sharp_bpm_78.mp3"
);
const DEFAULT_BPM: f64 = 78.0;
const MIB: f64 = 1_048_576.0;
const USAGE: &str = "Usage: mp3_detection_profile [MP3_PATH] [BPM]";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().unwrap_or_else(|| DEFAULT_TRACK.into());
    if path == "--help" || path == "-h" {
        println!("{USAGE}");
        println!("Defaults to resources/example_key_F_sharp_bpm_78.mp3 at {DEFAULT_BPM} BPM.");
        return Ok(());
    }
    let bpm = match args.next() {
        Some(value) => value.to_str().and_then(|value| value.parse::<f64>().ok()),
        None => Some(DEFAULT_BPM),
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let bpm = bpm
        .filter(|value| (20.0..=300.0).contains(value))
        .ok_or("BPM must be a number between 20 and 300")?;

    let path = PathBuf::from(path);
    let (sample_rate, channels, samples) = load_mono_mp3(&path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;

    println!("Track: {}", path.display());
    println!(
        "Audio: {:.2} s at {sample_rate} Hz, {channels} source channel(s)",
        samples.len() as f64 / f64::from(sample_rate)
    );
    println!("Beat grid: {bpm} BPM");

    let key_config = DetectMusicalKeyConfig::default();
    let key = profile("Musical key detection", || {
        detect_musical_key(&samples, sample_rate, &key_config)
    })?;
    let key_error = match key {
        Ok(result) => {
            match result.key {
                Some(key) => println!("  Key: {key}"),
                None => println!("  Key: no estimate"),
            }
            if let Some(confidence) = result.confidence {
                println!("  Confidence: {confidence:.3}");
            }
            None
        }
        Err(error) => {
            println!("  Key detection failed: {error}");
            Some(error)
        }
    };

    let offset_config = DetectBeatOffsetConfig::default();
    let offset = profile("Beat offset detection", || {
        detect_beat_offset(&samples, sample_rate, bpm, &offset_config)
    })?;
    match offset {
        Ok(result) => {
            match result.offset {
                Some(offset) => println!(
                    "  Offset: {offset} samples ({:.3} ms)",
                    f64::from(offset) * 1_000.0 / f64::from(sample_rate)
                ),
                None => println!("  Offset: no estimate"),
            }
            if let Some(confidence) = result.confidence {
                println!("  Confidence: {confidence:.3}");
            }
        }
        Err(DetectBeatOffsetError::BeatOffsetNotFound) => println!("  Offset: no estimate"),
        Err(error) => return Err(error.into()),
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let usage = process_usage()?;
        let rss_unit_bytes = if cfg!(target_os = "linux") {
            1_024.0
        } else {
            1.0
        };
        println!(
            "\nProcess peak RSS including MP3 decoding: {:.2} MiB",
            usage.ru_maxrss as f64 * rss_unit_bytes / MIB
        );
    }

    if let Some(error) = key_error {
        return Err(error.into());
    }
    Ok(())
}

fn load_mono_mp3(path: &Path) -> io::Result<(u32, u16, Vec<f32>)> {
    let (sample_rate, channels, interleaved) = decode_mp3(fs::read(path)?)?;
    let mono = if channels == 1 {
        interleaved
    } else {
        interleaved
            .chunks_exact(usize::from(channels))
            .map(|frame| frame.iter().sum::<f32>() / f32::from(channels))
            .collect()
    };
    Ok((sample_rate, channels, mono))
}

fn profile<T>(name: &str, run: impl FnOnce() -> T) -> io::Result<T> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let cpu_before = cpu_seconds(&process_usage()?);
    let heap_before = tracking_allocator::reset_peak();
    let start = Instant::now();
    let result = run();
    let elapsed = start.elapsed().as_secs_f64();
    let heap_peak = tracking_allocator::peak_bytes();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let cpu = cpu_seconds(&process_usage()?) - cpu_before;

    println!("\n{name}");
    println!("  Wall time: {elapsed:.3} s");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    println!("  CPU time (user + system): {cpu:.3} s");
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    println!("  CPU time: unavailable on this platform");
    println!(
        "  Rust heap peak: {:.2} MiB (+{:.2} MiB over baseline)",
        heap_peak as f64 / MIB,
        heap_peak.saturating_sub(heap_before) as f64 / MIB
    );
    Ok(result)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn process_usage() -> io::Result<libc::rusage> {
    let mut usage = std::mem::MaybeUninit::uninit();
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { usage.assume_init() })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cpu_seconds(usage: &libc::rusage) -> f64 {
    let user = usage.ru_utime;
    let system = usage.ru_stime;
    (user.tv_sec + system.tv_sec) as f64 + (user.tv_usec + system.tv_usec) as f64 / 1_000_000.0
}
