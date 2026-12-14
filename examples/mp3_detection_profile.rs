use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use samplerlib::algorithms::{
    detect_bpm, BeatOffsetStreamAnalyzer, BpmStreamAnalyzer, DetectBeatOffsetConfig,
    DetectBeatOffsetError, DetectBeatOffsetResult, DetectBpmConfig, DetectBpmError,
    DetectBpmResult, DetectMusicalKeyConfig, DetectMusicalKeyError, DetectMusicalKeyResult,
    MusicalKeyStreamAnalyzer, PcmSampleSource,
};
use samplerlib::sample::{decode_mp3, AudioChunkReader};

#[path = "support/tracking_allocator.rs"]
mod tracking_allocator;

const DEFAULT_TRACK: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/example_key_F_sharp_bpm_78.mp3"
);
const DEFAULT_BPM: f64 = 78.0;
const MIB: f64 = 1_048_576.0;
const STREAM_CHUNK_SAMPLES: usize = 4_096;
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const USAGE: &str = "Usage: mp3_detection_profile [MP3_PATH] [BPM]";

struct StreamingOffsetRun {
    sample_rate: u32,
    channels: u16,
    sample_count: usize,
    result: Result<DetectBeatOffsetResult, DetectBeatOffsetError>,
}

struct StreamingKeyRun {
    sample_rate: u32,
    channels: u16,
    sample_count: usize,
    result: Result<DetectMusicalKeyResult, DetectMusicalKeyError>,
}

struct StreamingBpmRun {
    sample_rate: u32,
    channels: u16,
    sample_count: usize,
    result: Result<DetectBpmResult, DetectBpmError>,
}

struct Mp3WaveDecode {
    sample_rate: u32,
    channels: u16,
    sample_count: usize,
    analyzer: BeatOffsetStreamAnalyzer,
    wave_writer: PcmWaveWriter,
}

struct ProfileRow {
    mode: String,
    sample_rate: u32,
    channels: u16,
    sample_count: usize,
    wall_seconds: f64,
    cpu_seconds: Option<f64>,
    heap_peak_bytes: usize,
    heap_added_bytes: usize,
    rss_peak_bytes: Option<u64>,
    result: String,
}

fn main() -> Result<(), Box<dyn Error>> {
    let raw_args: Vec<_> = std::env::args_os().skip(1).collect();
    if raw_args
        .first()
        .is_some_and(|argument| argument == "--profile-child")
    {
        if raw_args.len() != 4 {
            return Err("invalid internal profile arguments".into());
        }
        let mode = raw_args[1]
            .to_str()
            .ok_or("profile mode must be valid UTF-8")?;
        let path = PathBuf::from(&raw_args[2]);
        let bpm = raw_args[3]
            .to_str()
            .and_then(|value| value.parse::<f64>().ok())
            .ok_or("profile BPM is invalid")?;
        return run_profile_child(mode, &path, bpm);
    }
    let mut args = raw_args.into_iter();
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
    let modes = [
        "streaming-offset",
        "bpm",
        "bpm-streaming",
        "streaming-key",
        "full-suite",
    ];
    let mut profiles = Vec::with_capacity(modes.len());
    for mode in modes {
        profiles.push(measure_profile(mode, &path, bpm)?);
    }

    let reference = &profiles[0];
    if profiles.iter().any(|profile| {
        profile.sample_rate != reference.sample_rate
            || profile.channels != reference.channels
            || profile.sample_count != reference.sample_count
    }) {
        return Err("profile modes decoded different MP3 audio dimensions".into());
    }
    print_input_table(&path, bpm, &profiles, fs::metadata(&path)?.len());
    print_result_table(&profiles);
    print_benchmark_table(&profiles);
    Ok(())
}

fn run_streaming_offset(
    path: &Path,
    bpm: f64,
    config: &DetectBeatOffsetConfig,
) -> Result<StreamingOffsetRun, Box<dyn Error>> {
    let (temporary_file, file) = TemporaryPcmFile::create()?;
    let decoded = decode_mp3_to_wave(path, bpm, config, file)?;
    let file = decoded.wave_writer.finish()?;
    let mut source = PcmWaveSource::new(file, decoded.sample_count);
    let result = decoded.analyzer.finalize(&mut source);
    drop(source);
    drop(temporary_file);
    Ok(StreamingOffsetRun {
        sample_rate: decoded.sample_rate,
        channels: decoded.channels,
        sample_count: decoded.sample_count,
        result,
    })
}

fn run_streaming_key(
    path: &Path,
    config: &DetectMusicalKeyConfig,
) -> Result<StreamingKeyRun, Box<dyn Error>> {
    let mut analyzer = None;
    let (sample_rate, channels, sample_count) = process_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(MusicalKeyStreamAnalyzer::new(rate, config)?);
        }
        analyzer
            .as_mut()
            .ok_or("stream key analyzer was not initialized")?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or("stream key analyzer was not initialized")?
        .finalize();
    Ok(StreamingKeyRun {
        sample_rate,
        channels,
        sample_count,
        result,
    })
}

fn run_streaming_bpm(
    path: &Path,
    config: &DetectBpmConfig,
) -> Result<StreamingBpmRun, Box<dyn Error>> {
    let mut analyzer = None;
    let (sample_rate, channels, sample_count) = process_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(BpmStreamAnalyzer::new(rate, config)?);
        }
        analyzer
            .as_mut()
            .ok_or("BPM stream analyzer was not initialized")?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or("BPM stream analyzer was not initialized")?
        .finalize();
    Ok(StreamingBpmRun {
        sample_rate,
        channels,
        sample_count,
        result,
    })
}

fn process_mono_chunks(
    path: &Path,
    mut process_chunk: impl FnMut(u32, &[f32]) -> Result<(), Box<dyn Error>>,
) -> Result<(u32, u16, usize), Box<dyn Error>> {
    let mut reader = AudioChunkReader::open(path)?;
    let sample_rate = reader.sample_rate();
    let channels = reader.channels();
    let channel_count = usize::from(channels);
    let mut mono_chunk = Vec::new();
    let mut sample_count = 0usize;

    while let Some(interleaved) = reader.read_chunk()? {
        let frame_count = interleaved.len() / channel_count;
        mono_chunk.clear();
        mono_chunk
            .try_reserve(frame_count)
            .map_err(|_| io::Error::other("could not allocate decoded audio chunk"))?;
        for frame in interleaved.chunks_exact(channel_count) {
            mono_chunk.push(frame.iter().sum::<f32>() / channel_count as f32);
        }
        for chunk in mono_chunk.chunks(STREAM_CHUNK_SAMPLES) {
            process_chunk(sample_rate, chunk)?;
        }
        sample_count = sample_count
            .checked_add(frame_count)
            .ok_or("decoded sample count overflowed")?;
    }

    if sample_count == 0 {
        return Err("audio contains no complete audio frames".into());
    }
    Ok((sample_rate, channels, sample_count))
}

fn run_profile_child(mode: &str, path: &Path, bpm: f64) -> Result<(), Box<dyn Error>> {
    let heap_baseline = tracking_allocator::reset_peak();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let cpu_before = cpu_seconds(&process_usage()?);
    let start = Instant::now();
    let (sample_rate, channels, sample_count, result) = match mode {
        "streaming-offset" => {
            let run = run_streaming_offset(path, bpm, &DetectBeatOffsetConfig::default())?;
            let result = match run.result {
                Ok(result) => format_offset_result(&result, run.sample_rate),
                Err(error) => format!("error={error}"),
            };
            (run.sample_rate, run.channels, run.sample_count, result)
        }
        "bpm" => {
            let (sample_rate, channels, samples) = load_mono_mp3(path)?;
            let result = match detect_bpm(&samples, sample_rate, &DetectBpmConfig::default()) {
                Ok(result) => format_bpm_result(&result, sample_rate),
                Err(error) => format!("error={error}"),
            };
            (sample_rate, channels, samples.len(), result)
        }
        "bpm-streaming" => {
            let run = run_streaming_bpm(path, &DetectBpmConfig::default())?;
            let result = match run.result {
                Ok(result) => format_bpm_result(&result, run.sample_rate),
                Err(error) => format!("error={error}"),
            };
            (run.sample_rate, run.channels, run.sample_count, result)
        }
        "streaming-key" => {
            let run = run_streaming_key(path, &DetectMusicalKeyConfig::default())?;
            let result = match run.result {
                Ok(result) => format_stream_key_result(&result, run.sample_rate),
                Err(error) => format!("error={error}"),
            };
            (run.sample_rate, run.channels, run.sample_count, result)
        }
        "full-suite" => {
            let (sample_rate, channels, samples) = load_mono_mp3(path)?;
            let sample_count = samples.len();
            let bpm_result = detect_bpm(&samples, sample_rate, &DetectBpmConfig::default()).is_ok();
            drop(samples);
            let streaming_offset =
                run_streaming_offset(path, bpm, &DetectBeatOffsetConfig::default())?
                    .result
                    .is_ok();
            let streaming_key = run_streaming_key(path, &DetectMusicalKeyConfig::default())?
                .result
                .is_ok();
            let result = format!(
                "streaming_offset={streaming_offset}; bpm={bpm_result}; streaming_key={streaming_key}"
            );
            (sample_rate, channels, sample_count, result)
        }
        _ => return Err("unknown profile mode".into()),
    };
    let wall_seconds = start.elapsed().as_secs_f64();
    let heap_peak_bytes = tracking_allocator::peak_bytes();
    let heap_added_bytes = heap_peak_bytes.saturating_sub(heap_baseline);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let cpu_seconds = Some(cpu_seconds(&process_usage()?) - cpu_before);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let cpu_seconds: Option<f64> = None;
    let rss_peak_bytes = peak_rss_bytes()?;
    println!(
        "PROFILE_ROW\t{mode}\t{sample_rate}\t{channels}\t{sample_count}\t{wall_seconds:.6}\t{}\t{heap_peak_bytes}\t{heap_added_bytes}\t{}\t{result}",
        cpu_seconds.map_or_else(|| "na".to_owned(), |value| format!("{value:.6}")),
        rss_peak_bytes.map_or_else(|| "na".to_owned(), |value| value.to_string())
    );
    Ok(())
}

fn format_offset_result(result: &DetectBeatOffsetResult, sample_rate: u32) -> String {
    let DetectBeatOffsetResult {
        offset,
        confidence,
        alternative_offset,
        phase_consistency,
        estimated_bpm,
        estimated_offset,
        tempo_deviation_bpm,
    } = result;
    format!(
        "offset={offset:?}; offset_ms={}; confidence={confidence:?}; alternative_offset={alternative_offset:?}; phase_consistency={phase_consistency:?}; estimated_bpm={estimated_bpm:?}; estimated_offset={estimated_offset:?}; tempo_deviation_bpm={tempo_deviation_bpm:?}",
        offset.map_or_else(|| "none".to_owned(), |value| {
            format!("{:.3}", f64::from(value) * 1_000.0 / f64::from(sample_rate))
        })
    )
}

fn format_bpm_result(result: &DetectBpmResult, sample_rate: u32) -> String {
    let candidates = result
        .candidates
        .iter()
        .map(|candidate| format!("{:.2}@{:.3}", candidate.bpm, candidate.score))
        .collect::<Vec<_>>()
        .join(",");
    let segments = result
        .tempo_segments
        .iter()
        .map(|segment| {
            format!(
                "{:.2}@{:.1}-{:.1}s",
                segment.bpm,
                segment.start_sample as f64 / f64::from(sample_rate),
                segment.end_sample as f64 / f64::from(sample_rate)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "bpm={:.3}; confidence={:.3}; metrical_confidence={:.3}; stability={:.3}; constant={}; uncertainty={:?}; grid_residual_ms={:?}; candidates=[{candidates}]; segments=[{segments}]",
        result.bpm,
        result.confidence,
        result.metrical_confidence,
        result.tempo_stability,
        result.is_constant_tempo,
        result.bpm_uncertainty,
        result.grid_residual_ms
    )
}

fn format_stream_key_result(result: &DetectMusicalKeyResult, sample_rate: u32) -> String {
    let candidates = result
        .candidates
        .iter()
        .map(|candidate| format!("{}@{:.3}", candidate.key, candidate.score))
        .collect::<Vec<_>>()
        .join(",");
    let segments = result
        .key_segments
        .iter()
        .map(|segment| {
            format!(
                "{}@{:.1}-{:.1}s",
                segment.key,
                segment.start_sample as f64 / f64::from(sample_rate),
                segment.end_sample as f64 / f64::from(sample_rate)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "key={}; confidence={:?}; alternative={:?}; initial={:?}; final={:?}; tuning_hz={:?}; tuning_offset_cents={:?}; tuning_confidence={:?}; tonal_consistency={:.3}; harmonicity={:.3}; candidates=[{candidates}]; segments=[{segments}]",
        result.key.map(|key| key.to_string()).unwrap_or_else(|| "none".to_owned()),
        result.confidence,
        result.alternative_key.map(|key| key.to_string()),
        result.initial_key.map(|key| key.to_string()),
        result.final_key.map(|key| key.to_string()),
        result.tuning_frequency,
        result.tuning_offset_cents,
        result.tuning_confidence,
        result.tonal_consistency,
        result.harmonicity
    )
}

fn measure_profile(mode: &str, path: &Path, bpm: f64) -> io::Result<ProfileRow> {
    let output = Command::new(std::env::current_exe()?)
        .arg("--profile-child")
        .arg(mode)
        .arg(path)
        .arg(bpm.to_string())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{mode} profile child failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find_map(|line| line.strip_prefix("PROFILE_ROW\t"))
        .ok_or_else(|| io::Error::other("profile child returned no result row"))?;
    let mut fields = row.splitn(10, '\t');
    let mode = fields.next().unwrap_or_default().to_owned();
    let sample_rate = parse_profile_value(fields.next(), "sample rate")?;
    let channels = parse_profile_value(fields.next(), "channel count")?;
    let sample_count = parse_profile_value(fields.next(), "sample count")?;
    let wall_seconds = parse_profile_value(fields.next(), "wall time")?;
    let cpu_seconds = parse_optional_profile_value(fields.next(), "CPU time")?;
    let heap_peak_bytes = parse_profile_value(fields.next(), "Rust heap peak")?;
    let heap_added_bytes = parse_profile_value(fields.next(), "Rust heap increase")?;
    let rss_peak_bytes = parse_optional_profile_value(fields.next(), "RSS peak")?;
    let result = fields
        .next()
        .ok_or_else(|| io::Error::other("profile child returned an incomplete row"))?
        .to_owned();
    if fields.next().is_some() {
        return Err(io::Error::other("profile child returned an invalid row"));
    }
    Ok(ProfileRow {
        mode,
        sample_rate,
        channels,
        sample_count,
        wall_seconds,
        cpu_seconds,
        heap_peak_bytes,
        heap_added_bytes,
        rss_peak_bytes,
        result,
    })
}

fn parse_profile_value<T: std::str::FromStr>(value: Option<&str>, label: &str) -> io::Result<T>
where
    T::Err: std::fmt::Display,
{
    value
        .ok_or_else(|| io::Error::other(format!("profile child omitted {label}")))?
        .parse::<T>()
        .map_err(|error| io::Error::other(format!("invalid {label}: {error}")))
}

fn parse_optional_profile_value<T: std::str::FromStr>(
    value: Option<&str>,
    label: &str,
) -> io::Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    match value.ok_or_else(|| io::Error::other(format!("profile child omitted {label}")))? {
        "na" => Ok(None),
        value => value
            .parse::<T>()
            .map(Some)
            .map_err(|error| io::Error::other(format!("invalid {label}: {error}"))),
    }
}

fn print_input_table(path: &Path, bpm: f64, profiles: &[ProfileRow], compressed_bytes: u64) {
    let profile = &profiles[0];
    let decoded_bytes = profile.sample_count * std::mem::size_of::<f32>();
    let rows = vec![
        vec!["MP3 path".to_owned(), path.display().to_string()],
        vec!["Expected beat-grid BPM".to_owned(), format!("{bpm:.3}")],
        vec![
            "Decoded audio".to_owned(),
            format!(
                "{:.2} s, {} Hz, {} source channels, {} mono samples",
                profile.sample_count as f64 / f64::from(profile.sample_rate),
                profile.sample_rate,
                profile.channels,
                profile.sample_count
            ),
        ],
        vec![
            "Compressed MP3 size".to_owned(),
            format!("{:.2} MiB", compressed_bytes as f64 / MIB),
        ],
        vec![
            "Full mono PCM size".to_owned(),
            format!("{:.2} MiB", decoded_bytes as f64 / MIB),
        ],
        vec![
            "Temporary WAV size".to_owned(),
            format!("{:.2} MiB on disk", (decoded_bytes + 56) as f64 / MIB),
        ],
        vec![
            "Streaming decode".to_owned(),
            format!("{STREAM_CHUNK_SAMPLES}-sample analyzer chunks; decoder packet buffers also reside in RAM"),
        ],
        vec![
            "Streaming working data".to_owned(),
            "rolling PCM window and compact per-frame features; no full decoded PCM buffer"
                .to_owned(),
        ],
        vec![
            "Streaming beat-offset source".to_owned(),
            "temporary disk-backed float WAV for final look-back/refinement".to_owned(),
        ],
        vec![
            "Measurement scope".to_owned(),
            "each row is an isolated process; wall time and memory include MP3 decode".to_owned(),
        ],
    ];
    print_table(&["Input metric", "Value"], &rows);
}

fn algorithm_name(mode: &str) -> &'static str {
    match mode {
        "streaming-offset" => "Beat offset (streaming)",
        "bpm" => "Detect BPM",
        "bpm-streaming" => "Detect BPM (streaming)",
        "streaming-key" => "Detect musical key (streaming)",
        "full-suite" => "Full suite (one process)",
        _ => unreachable!("unknown profile mode"),
    }
}

fn print_result_table(profiles: &[ProfileRow]) {
    let rows = profiles
        .iter()
        .flat_map(|profile| {
            let algorithm = algorithm_name(&profile.mode);
            profile
                .result
                .split("; ")
                .flat_map(move |field| {
                    let Some((name, value)) = field.split_once('=') else {
                        return vec![vec![
                            algorithm.to_owned(),
                            "Result".to_owned(),
                            field.to_owned(),
                        ]];
                    };
                    if matches!(name, "candidates" | "segments") {
                        let label = if name == "candidates" {
                            "candidate"
                        } else if matches!(profile.mode.as_str(), "bpm" | "bpm-streaming") {
                            "tempo segment"
                        } else {
                            "key segment"
                        };
                        let contents = value
                            .strip_prefix('[')
                            .and_then(|value| value.strip_suffix(']'))
                            .unwrap_or(value);
                        if contents.is_empty() {
                            return vec![vec![
                                algorithm.to_owned(),
                                format!("{name} count"),
                                "0".to_owned(),
                            ]];
                        }
                        let items = contents.split(',').collect::<Vec<_>>();
                        let mut rows = vec![vec![
                            algorithm.to_owned(),
                            format!("{name} count"),
                            items.len().to_string(),
                        ]];
                        rows.extend(items.iter().enumerate().map(|(index, item)| {
                            vec![
                                algorithm.to_owned(),
                                format!("{label} {}", index + 1),
                                (*item).to_owned(),
                            ]
                        }));
                        rows
                    } else {
                        vec![vec![
                            algorithm.to_owned(),
                            name.to_owned(),
                            value.to_owned(),
                        ]]
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    print_table(&["Algorithm", "Result field", "Value"], &rows);
}

fn print_benchmark_table(profiles: &[ProfileRow]) {
    let rows = profiles
        .iter()
        .map(|profile| {
            let workload = match profile.mode.as_str() {
                "streaming-offset" => "MP3 chunks to temp WAV",
                "bpm" => "MP3 to full mono PCM Vec",
                "bpm-streaming" => "MP3 chunks to bounded PCM and retained features",
                "streaming-key" => "MP3 chunks to rolling FFT and retained spectra",
                "full-suite" => "BPM plus both streaming detectors",
                _ => unreachable!("unknown profile mode"),
            };
            vec![
                algorithm_name(&profile.mode).to_owned(),
                workload.to_owned(),
                format!("{:.3}", profile.wall_seconds),
                profile
                    .cpu_seconds
                    .map_or_else(|| "unavailable".to_owned(), |value| format!("{value:.3}")),
                format!("{:.2}", profile.heap_peak_bytes as f64 / MIB),
                format!("{:.2}", profile.heap_added_bytes as f64 / MIB),
                profile.rss_peak_bytes.map_or_else(
                    || "unavailable".to_owned(),
                    |value| format!("{:.2}", value as f64 / MIB),
                ),
            ]
        })
        .collect::<Vec<_>>();
    print_table(
        &[
            "Algorithm",
            "Workload",
            "Wall (s)",
            "CPU (s)",
            "Rust heap peak (MiB)",
            "Heap over baseline (MiB)",
            "Process RSS peak (MiB)",
        ],
        &rows,
    );
}

fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths = headers
        .iter()
        .map(|header| header.chars().count())
        .collect::<Vec<_>>();
    for row in rows {
        for (index, value) in row.iter().enumerate() {
            widths[index] = widths[index].max(value.chars().count());
        }
    }
    let border = format!(
        "+{}+",
        widths
            .iter()
            .map(|width| "-".repeat(width + 2))
            .collect::<Vec<_>>()
            .join("+")
    );
    println!("{border}");
    print_table_row(headers.iter().map(|value| value.to_string()), &widths);
    println!("{border}");
    for row in rows {
        print_table_row(row.iter().cloned(), &widths);
    }
    println!("{border}");
}

fn print_table_row<'a>(values: impl Iterator<Item = String> + 'a, widths: &[usize]) {
    print!("|");
    for (value, width) in values.zip(widths) {
        print!(" {value:width$} |", width = *width);
    }
    println!();
}

fn peak_rss_bytes() -> io::Result<Option<u64>> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let usage = process_usage()?;
        let value = u64::try_from(usage.ru_maxrss)
            .map_err(|_| io::Error::other("process reported a negative peak RSS"))?;
        let bytes = if cfg!(target_os = "linux") {
            value.saturating_mul(1_024)
        } else {
            value
        };
        Ok(Some(bytes))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Ok(None)
    }
}

fn decode_mp3_to_wave(
    path: &Path,
    bpm: f64,
    config: &DetectBeatOffsetConfig,
    wave_file: File,
) -> Result<Mp3WaveDecode, Box<dyn Error>> {
    let mut reader = AudioChunkReader::open(path)?;
    let sample_rate = reader.sample_rate();
    let channels = reader.channels();
    let channel_count = usize::from(channels);
    let mut analyzer = BeatOffsetStreamAnalyzer::new(sample_rate, bpm, config)?;
    let mut wave_writer = PcmWaveWriter::new(wave_file, sample_rate)?;
    let mut sample_count = 0usize;
    let mut mono_chunk = Vec::new();

    while let Some(interleaved) = reader.read_chunk()? {
        let frame_count = interleaved.len() / channel_count;
        mono_chunk.clear();
        mono_chunk
            .try_reserve(frame_count)
            .map_err(|_| io::Error::other("could not allocate MP3 decode chunk"))?;
        for frame in interleaved.chunks_exact(channel_count) {
            mono_chunk.push(frame.iter().sum::<f32>() / channels as f32);
        }
        for chunk in mono_chunk.chunks(STREAM_CHUNK_SAMPLES) {
            analyzer.process_chunk(chunk)?;
        }
        wave_writer.write_samples(&mono_chunk)?;
        sample_count = sample_count
            .checked_add(frame_count)
            .ok_or("decoded sample count overflowed")?;
    }

    if sample_count == 0 {
        return Err("MP3 contains no complete audio frames".into());
    }
    Ok(Mp3WaveDecode {
        sample_rate,
        channels,
        sample_count,
        analyzer,
        wave_writer,
    })
}

struct TemporaryPcmFile {
    path: PathBuf,
}

impl TemporaryPcmFile {
    fn create() -> io::Result<(Self, File)> {
        for _ in 0..100 {
            let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "samplerlib-mp3-profile-{}-{sequence}.wav",
                std::process::id()
            ));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((Self { path }, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique temporary PCM WAV file",
        ))
    }
}

impl Drop for TemporaryPcmFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct PcmWaveWriter {
    writer: BufWriter<File>,
    sample_count: usize,
}

impl PcmWaveWriter {
    fn new(file: File, sample_rate: u32) -> io::Result<Self> {
        let byte_rate = sample_rate.checked_mul(4).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "WAV byte rate overflows")
        })?;
        let mut writer = BufWriter::new(file);
        writer.write_all(b"RIFF")?;
        writer.write_all(&0_u32.to_le_bytes())?;
        writer.write_all(b"WAVEfmt ")?;
        writer.write_all(&16_u32.to_le_bytes())?;
        writer.write_all(&3_u16.to_le_bytes())?;
        writer.write_all(&1_u16.to_le_bytes())?;
        writer.write_all(&sample_rate.to_le_bytes())?;
        writer.write_all(&byte_rate.to_le_bytes())?;
        writer.write_all(&4_u16.to_le_bytes())?;
        writer.write_all(&32_u16.to_le_bytes())?;
        writer.write_all(b"fact")?;
        writer.write_all(&4_u32.to_le_bytes())?;
        writer.write_all(&0_u32.to_le_bytes())?;
        writer.write_all(b"data")?;
        writer.write_all(&0_u32.to_le_bytes())?;
        Ok(Self {
            writer,
            sample_count: 0,
        })
    }

    fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        let sample_count = self
            .sample_count
            .checked_add(samples.len())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "WAV sample count overflows")
            })?;
        let data_len = sample_count
            .checked_mul(4)
            .and_then(|length| u32::try_from(length).ok())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "temporary WAV exceeds the RIFF size limit",
                )
            })?;
        data_len.checked_add(48).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "temporary WAV exceeds the RIFF size limit",
            )
        })?;
        for sample in samples {
            self.writer.write_all(&sample.to_le_bytes())?;
        }
        self.sample_count = sample_count;
        Ok(())
    }

    fn finish(self) -> io::Result<File> {
        let data_len = self
            .sample_count
            .checked_mul(4)
            .and_then(|length| u32::try_from(length).ok())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "temporary WAV exceeds the RIFF size limit",
                )
            })?;
        let riff_len = data_len.checked_add(48).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "temporary WAV exceeds the RIFF size limit",
            )
        })?;
        let mut file = self
            .writer
            .into_inner()
            .map_err(|error| error.into_error())?;
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&riff_len.to_le_bytes())?;
        file.seek(SeekFrom::Start(44))?;
        file.write_all(
            &u32::try_from(self.sample_count)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "temporary WAV frame count exceeds the RIFF limit",
                    )
                })?
                .to_le_bytes(),
        )?;
        file.seek(SeekFrom::Start(52))?;
        file.write_all(&data_len.to_le_bytes())?;
        file.flush()?;
        file.seek(SeekFrom::Start(56))?;
        Ok(file)
    }
}

struct PcmWaveSource {
    file: File,
    sample_count: usize,
    byte_buffer: Vec<u8>,
}

impl PcmWaveSource {
    fn new(file: File, sample_count: usize) -> Self {
        Self {
            file,
            sample_count,
            byte_buffer: Vec::new(),
        }
    }
}

impl PcmSampleSource for PcmWaveSource {
    fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> io::Result<usize> {
        let start = usize::try_from(offset).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "sample offset is too large")
        })?;
        if start >= self.sample_count || destination.is_empty() {
            return Ok(0);
        }
        let count = destination.len().min(self.sample_count - start);
        let byte_count = count.checked_mul(4).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "PCM read size overflows")
        })?;
        let file_offset = u64::try_from(start)
            .ok()
            .and_then(|position| position.checked_mul(4))
            .and_then(|position| position.checked_add(56))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "PCM file offset overflows")
            })?;
        self.file.seek(SeekFrom::Start(file_offset))?;
        self.byte_buffer.resize(byte_count, 0);
        let mut received = 0;
        while received < byte_count {
            let count = self.file.read(&mut self.byte_buffer[received..])?;
            if count == 0 {
                break;
            }
            received += count;
        }
        if !received.is_multiple_of(4) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "temporary PCM WAV ends in a partial sample",
            ));
        }
        let sample_count = received / 4;
        let (words, _) = self.byte_buffer[..received].as_chunks::<4>();
        for (sample, bytes) in destination[..sample_count].iter_mut().zip(words) {
            *sample = f32::from_le_bytes(*bytes);
        }
        Ok(sample_count)
    }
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
