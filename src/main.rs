use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{Parser, Subcommand, ValueEnum};
use samplerlib::algorithms::{
    process_voice_cue, BeatOffsetStreamAnalyzer, BpmStreamAnalyzer, DetectBeatOffsetConfig,
    DetectBpmConfig, DetectMusicalKeyConfig, MusicalKeyStreamAnalyzer, PcmSampleSource,
    ProcessVoiceCueConfig,
};
use samplerlib::sample::AudioChunkReader;

const STREAM_CHUNK_SAMPLES: usize = 4_096;
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Parser)]
#[command(
    name = "samplerlib",
    version,
    about = "Run audio algorithms on audio files"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Estimate tempo and tempo changes from an audio file")]
    Bpm {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
    },
    #[command(about = "Detect beat offset using a supplied tempo")]
    BeatOffset {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
        #[arg(long, help = "Track tempo in beats per minute")]
        bpm: f64,
    },
    #[command(about = "Estimate the musical key of an audio file")]
    MusicalKey {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
    },
    #[command(about = "Process a spoken cue and write a WAV file")]
    ProcessVoiceCue {
        #[arg(value_name = "AUDIO_FILE", help = "Input WAV or MP3 audio file")]
        input: PathBuf,
        #[arg(
            short,
            long,
            value_name = "WAV_FILE",
            help = "Output processed WAV path"
        )]
        output: PathBuf,
        #[arg(
            long,
            value_enum,
            default_value_t = CuePreset::Natural,
            help = "Processing preset"
        )]
        preset: CuePreset,
    },
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum CuePreset {
    #[default]
    Natural,
    Tight,
    Hard,
}

fn main() -> Result<(), Box<dyn Error>> {
    match Args::parse().command {
        Command::Bpm { input } => run_bpm(&input),
        Command::BeatOffset { input, bpm } => run_beat_offset(&input, bpm),
        Command::MusicalKey { input } => run_musical_key(&input),
        Command::ProcessVoiceCue {
            input,
            output,
            preset,
        } => run_process_voice_cue(&input, &output, preset),
    }
}

fn run_bpm(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut analyzer = None;
    let (sample_rate, _) = decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(BpmStreamAnalyzer::new(rate, &DetectBpmConfig::default())?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("BPM analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("BPM analyzer was not initialized"))?
        .finalize()?;
    println!("BPM: {:.2}", result.bpm);
    println!("Confidence: {:.3}", result.confidence);
    println!("Metrical confidence: {:.3}", result.metrical_confidence);
    println!("Tempo stability: {:.3}", result.tempo_stability);
    println!("Constant tempo: {}", result.is_constant_tempo);
    if let Some(uncertainty) = result.bpm_uncertainty {
        println!("BPM uncertainty: ±{uncertainty:.2}");
    }
    for candidate in result.candidates {
        println!(
            "Candidate: {:.2} BPM (score {:.3})",
            candidate.bpm, candidate.score
        );
    }
    for segment in result.tempo_segments {
        println!(
            "Tempo segment: {:.2}s–{:.2}s at {:.2} BPM (confidence {:.3})",
            segment.start_sample as f64 / f64::from(sample_rate),
            segment.end_sample as f64 / f64::from(sample_rate),
            segment.bpm,
            segment.confidence
        );
    }
    Ok(())
}

fn run_beat_offset(path: &Path, bpm: f64) -> Result<(), Box<dyn Error>> {
    let mut analyzer = None;
    let mut pcm = PcmSpool::create()?;
    let (sample_rate, _) = decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(BeatOffsetStreamAnalyzer::new(
                rate,
                bpm,
                &DetectBeatOffsetConfig::default(),
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("beat offset analyzer was not initialized"))?
            .process_chunk(chunk)?;
        pcm.write_samples(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("beat offset analyzer was not initialized"))?
        .finalize(&mut pcm)?;
    if let Some(offset) = result.offset {
        println!(
            "Beat offset: {offset} samples ({:.2} ms)",
            f64::from(offset) * 1_000.0 / f64::from(sample_rate)
        );
    } else {
        println!("Beat offset: not detected");
    }
    if let Some(confidence) = result.confidence {
        println!("Confidence: {confidence:.3}");
    }
    if let Some(estimated_bpm) = result.estimated_bpm {
        println!("Estimated BPM: {estimated_bpm:.2}");
    }
    if let Some(deviation) = result.tempo_deviation_bpm {
        println!("Tempo deviation: {deviation:+.3} BPM");
    }
    if let Some(alternative) = result.alternative_offset {
        println!("Alternative offset: {alternative} samples");
    }
    Ok(())
}

fn run_musical_key(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut analyzer = None;
    let (sample_rate, _) = decode_mono_chunks(path, |rate, chunk| {
        if analyzer.is_none() {
            analyzer = Some(MusicalKeyStreamAnalyzer::new(
                rate,
                &DetectMusicalKeyConfig::default(),
            )?);
        }
        analyzer
            .as_mut()
            .ok_or_else(|| io::Error::other("key analyzer was not initialized"))?
            .process_chunk(chunk)?;
        Ok(())
    })?;
    let result = analyzer
        .ok_or_else(|| io::Error::other("key analyzer was not initialized"))?
        .finalize()?;
    if let Some(key) = result.key {
        println!("Key: {key}");
    } else {
        println!("Key: not detected");
    }
    if let Some(confidence) = result.confidence {
        println!("Confidence: {confidence:.3}");
    }
    if let Some(alternative) = result.alternative_key {
        println!("Alternative key: {alternative}");
    }
    for candidate in result.candidates {
        println!(
            "Candidate: {} (score {:.3})",
            candidate.key, candidate.score
        );
    }
    for segment in result.key_segments {
        println!(
            "Key segment: {:.2}s–{:.2}s in {} (confidence {:.3})",
            segment.start_sample as f64 / f64::from(sample_rate),
            segment.end_sample as f64 / f64::from(sample_rate),
            segment.key,
            segment.confidence
        );
    }
    Ok(())
}

fn run_process_voice_cue(
    input: &Path,
    output: &Path,
    preset: CuePreset,
) -> Result<(), Box<dyn Error>> {
    let bytes = fs::read(input)?;
    let config = match preset {
        CuePreset::Natural => ProcessVoiceCueConfig::natural(),
        CuePreset::Tight => ProcessVoiceCueConfig::tight(),
        CuePreset::Hard => ProcessVoiceCueConfig::hard(),
    };
    let result = process_voice_cue(&bytes, &config)?;
    fs::write(output, &result.bytes)?;
    println!("Wrote {}", output.display());
    println!(
        "Duration: {:.1} ms → {:.1} ms",
        result.original_duration_ms, result.processed_duration_ms
    );
    println!(
        "Anchor: {:.1} ms → {:.1} ms (verified {:.1} ms; confidence {:.3})",
        result.original_anchor_ms,
        result.processed_anchor_ms,
        result.verified_anchor_ms,
        result.anchor_confidence
    );
    println!(
        "Peak: {:.1} dBFS; RMS: {:.1} dBFS",
        result.peak_db, result.rms_db
    );
    if result.needs_review {
        println!("Review recommended: {}", result.review_reasons.join(", "));
    }
    Ok(())
}

fn decode_mono_chunks(
    path: &Path,
    mut process_chunk: impl FnMut(u32, &[f32]) -> Result<(), Box<dyn Error>>,
) -> Result<(u32, usize), Box<dyn Error>> {
    let mut reader = AudioChunkReader::open(path)?;
    let sample_rate = reader.sample_rate();
    let channels = usize::from(reader.channels());
    let mut sample_count = 0usize;
    let mut mono_chunk = Vec::new();

    while let Some(interleaved) = reader.read_chunk()? {
        let frame_count = interleaved.len() / channels;
        mono_chunk.clear();
        mono_chunk
            .try_reserve(frame_count)
            .map_err(|_| io::Error::other("could not allocate decoded audio chunk"))?;
        for frame in interleaved.chunks_exact(channels) {
            let sum = frame.iter().copied().sum::<f32>();
            mono_chunk.push((sum / channels as f32).clamp(-1.0, 1.0));
        }
        for chunk in mono_chunk.chunks(STREAM_CHUNK_SAMPLES) {
            process_chunk(sample_rate, chunk)?;
        }
        sample_count = sample_count
            .checked_add(mono_chunk.len())
            .ok_or_else(|| io::Error::other("decoded sample count overflowed"))?;
    }

    if sample_count == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "audio contains no samples").into());
    }
    Ok((sample_rate, sample_count))
}

struct PcmSpool {
    path: PathBuf,
    writer: Option<BufWriter<File>>,
    reader: Option<File>,
    sample_count: usize,
    byte_buffer: Vec<u8>,
}

impl PcmSpool {
    fn create() -> io::Result<Self> {
        let mut byte_buffer = Vec::new();
        byte_buffer
            .try_reserve_exact(STREAM_CHUNK_SAMPLES * 4)
            .map_err(|_| io::Error::other("could not allocate PCM spool buffer"))?;
        for _ in 0..100 {
            let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "samplerlib-cli-pcm-{}-{sequence}.f32",
                std::process::id()
            ));
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        writer: Some(BufWriter::new(file)),
                        reader: None,
                        sample_count: 0,
                        byte_buffer,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a temporary PCM file",
        ))
    }

    fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        let sample_count = self
            .sample_count
            .checked_add(samples.len())
            .ok_or_else(|| io::Error::other("PCM sample count overflowed"))?;
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("PCM spool is already finalized"))?;
        for chunk in samples.chunks(STREAM_CHUNK_SAMPLES) {
            self.byte_buffer.clear();
            for sample in chunk {
                self.byte_buffer.extend_from_slice(&sample.to_le_bytes());
            }
            writer.write_all(&self.byte_buffer)?;
        }
        self.sample_count = sample_count;
        Ok(())
    }

    fn prepare_reader(&mut self) -> io::Result<()> {
        if self.reader.is_none() {
            let mut writer = self
                .writer
                .take()
                .ok_or_else(|| io::Error::other("PCM spool writer is unavailable"))?;
            writer.flush()?;
            drop(writer);
            self.reader = Some(File::open(&self.path)?);
        }
        Ok(())
    }
}

impl PcmSampleSource for PcmSpool {
    fn read_samples(&mut self, offset: u64, destination: &mut [f32]) -> io::Result<usize> {
        let start = usize::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "PCM offset is too large"))?;
        if start >= self.sample_count || destination.is_empty() {
            return Ok(0);
        }
        let count = destination.len().min(self.sample_count - start);
        let byte_count = count
            .checked_mul(4)
            .ok_or_else(|| io::Error::other("PCM read size overflowed"))?;
        let byte_offset = offset
            .checked_mul(4)
            .ok_or_else(|| io::Error::other("PCM file offset overflowed"))?;
        self.prepare_reader()?;
        self.reader
            .as_mut()
            .ok_or_else(|| io::Error::other("PCM spool reader is unavailable"))?
            .seek(SeekFrom::Start(byte_offset))?;
        self.byte_buffer.resize(byte_count, 0);
        self.reader
            .as_mut()
            .ok_or_else(|| io::Error::other("PCM spool reader is unavailable"))?
            .read_exact(&mut self.byte_buffer)?;
        let (words, _) = self.byte_buffer.as_chunks::<4>();
        for (sample, bytes) in destination[..count].iter_mut().zip(words) {
            *sample = f32::from_le_bytes(*bytes);
        }
        Ok(count)
    }
}

impl Drop for PcmSpool {
    fn drop(&mut self) {
        drop(self.writer.take());
        drop(self.reader.take());
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_decode_feeds_bounded_mono_chunks() {
        let sample_rate = 8_000u32;
        let frame_count = 6_000usize;
        let data_len = u32::try_from(frame_count * 4).unwrap();
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for index in 0..frame_count {
            let left = (index as i16).wrapping_mul(13);
            let right = (index as i16).wrapping_mul(-7);
            bytes.extend_from_slice(&left.to_le_bytes());
            bytes.extend_from_slice(&right.to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!(
            "samplerlib-cli-test-{}-{}.wav",
            std::process::id(),
            TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, bytes).unwrap();
        let mut decoded = Vec::new();
        let mut chunk_count = 0usize;
        let (actual_rate, actual_count) = decode_mono_chunks(&path, |rate, chunk| {
            assert_eq!(rate, sample_rate);
            assert!(chunk.len() <= STREAM_CHUNK_SAMPLES);
            chunk_count += 1;
            decoded.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(actual_rate, sample_rate);
        assert_eq!(actual_count, frame_count);
        assert_eq!(decoded.len(), frame_count);
        assert!(chunk_count > 1);
        for (index, actual) in decoded.iter().enumerate() {
            let left = (index as i16).wrapping_mul(13);
            let right = (index as i16).wrapping_mul(-7);
            let expected = (f32::from(left) / 32_768.0 + f32::from(right) / 32_768.0) / 2.0;
            assert!((*actual - expected).abs() <= 1.0 / 32_768.0);
        }
    }

    #[test]
    fn pcm_spool_provides_random_access_and_removes_its_file() {
        let mut spool = PcmSpool::create().unwrap();
        let path = spool.path.clone();
        spool
            .write_samples(&[0.125, -0.5, 0.75, 0.0, 0.25])
            .unwrap();
        let mut samples = [0.0; 3];
        assert_eq!(spool.read_samples(1, &mut samples).unwrap(), 3);
        assert_eq!(samples, [-0.5, 0.75, 0.0]);
        let mut tail = [0.0; 4];
        assert_eq!(spool.read_samples(3, &mut tail).unwrap(), 2);
        assert_eq!(&tail[..2], &[0.0, 0.25]);
        drop(spool);
        assert!(!path.exists());
    }
}
