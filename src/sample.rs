#[cfg(feature = "sampler")]
use std::fs;
#[cfg(any(feature = "sampler", feature = "bin", feature = "audio-reader"))]
use std::fs::File;
#[cfg(feature = "sampler")]
use std::io::Write;
use std::io::{self, Cursor};
#[cfg(any(feature = "sampler", feature = "bin", feature = "audio-reader"))]
use std::path::Path;
#[cfg(feature = "sampler")]
use std::sync::LazyLock;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[cfg(feature = "sampler")]
const SAMPLE_RATE: u32 = 48_000;
#[cfg(feature = "sampler")]
const CHANNELS: u16 = 2;

#[cfg(feature = "sampler")]
pub static DEFAULT_SAMPLE_PACK: LazyLock<SamplePack> = LazyLock::new(SamplePack::default);

#[cfg(feature = "sampler")]
#[derive(Clone, Debug)]
pub struct Sample {
    samples: Vec<f32>,
}

#[cfg(feature = "sampler")]
#[derive(Clone, Debug)]
pub struct SamplePack {
    pub click_hard: Sample,
    pub click_soft: Sample,
    pub guide_count_one: Sample,
    pub guide_count_two: Sample,
    pub guide_count_three: Sample,
    pub guide_count_four: Sample,
}

#[cfg(feature = "sampler")]
impl Default for SamplePack {
    fn default() -> Self {
        let empty = Sample::from_samples(Vec::new()).expect("empty sample is valid");
        Self {
            click_hard: empty.clone(),
            click_soft: empty.clone(),
            guide_count_one: empty.clone(),
            guide_count_two: empty.clone(),
            guide_count_three: empty.clone(),
            guide_count_four: empty,
        }
    }
}

#[cfg(feature = "sampler")]
impl Sample {
    pub fn load_from_wave(path: impl AsRef<Path>) -> Result<Self, io::Error> {
        Self::from_wave_bytes(&fs::read(path)?)
    }

    pub fn load_from_mp3(path: impl AsRef<Path>) -> Result<Self, io::Error> {
        Self::from_mp3_bytes(&fs::read(path)?)
    }

    pub fn from_wave_bytes(bytes: &[u8]) -> Result<Self, io::Error> {
        let (source_sample_rate, source_channels, source_samples) = decode_wave(bytes)?;
        Self::from_interleaved(source_sample_rate, source_channels, source_samples)
    }

    pub fn from_mp3_bytes(bytes: &[u8]) -> Result<Self, io::Error> {
        let (source_sample_rate, source_channels, source_samples) = decode_mp3(bytes.to_vec())?;
        Self::from_interleaved(source_sample_rate, source_channels, source_samples)
    }

    pub fn from_samples(samples: Vec<f32>) -> Result<Self, io::Error> {
        if !samples.len().is_multiple_of(usize::from(CHANNELS)) {
            return Err(invalid_input(
                "interleaved stereo samples must contain complete frames".into(),
            ));
        }
        Ok(Self { samples })
    }

    pub fn save_to_wave(&self, path: impl AsRef<Path>) -> Result<(), io::Error> {
        let data_len = self
            .samples
            .len()
            .checked_mul(std::mem::size_of::<f32>())
            .and_then(|size| u32::try_from(size).ok())
            .ok_or_else(|| invalid_input("WAV file exceeds the RIFF size limit".into()))?;
        let block_align = CHANNELS * std::mem::size_of::<f32>() as u16;
        let byte_rate = SAMPLE_RATE
            .checked_mul(u32::from(block_align))
            .ok_or_else(|| invalid_input("WAV byte rate overflows".into()))?;
        let riff_len = 48u32
            .checked_add(data_len)
            .ok_or_else(|| invalid_input("WAV file exceeds the RIFF size limit".into()))?;

        let mut file = io::BufWriter::new(fs::File::create(path)?);
        file.write_all(b"RIFF")?;
        file.write_all(&riff_len.to_le_bytes())?;
        file.write_all(b"WAVEfmt ")?;
        file.write_all(&16u32.to_le_bytes())?;
        file.write_all(&3u16.to_le_bytes())?;
        file.write_all(&CHANNELS.to_le_bytes())?;
        file.write_all(&SAMPLE_RATE.to_le_bytes())?;
        file.write_all(&byte_rate.to_le_bytes())?;
        file.write_all(&block_align.to_le_bytes())?;
        file.write_all(&32u16.to_le_bytes())?;
        file.write_all(b"fact")?;
        file.write_all(&4u32.to_le_bytes())?;
        file.write_all(&(self.frames() as u32).to_le_bytes())?;
        file.write_all(b"data")?;
        file.write_all(&data_len.to_le_bytes())?;
        for &sample in &self.samples {
            file.write_all(&sample.to_le_bytes())?;
        }
        file.flush()?;
        Ok(())
    }

    pub const fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    pub const fn channels(&self) -> u16 {
        CHANNELS
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(CHANNELS)
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    pub fn into_samples(self) -> Vec<f32> {
        self.samples
    }

    fn from_interleaved(
        source_sample_rate: u32,
        source_channels: u16,
        source_samples: Vec<f32>,
    ) -> Result<Self, io::Error> {
        let source_channels = usize::from(source_channels);
        let source_frames = source_samples.len() / source_channels;
        let output_frames = ((source_frames as f64 * f64::from(SAMPLE_RATE)
            / f64::from(source_sample_rate))
        .round() as usize)
            .max(1);
        let output_sample_count = output_frames
            .checked_mul(usize::from(CHANNELS))
            .ok_or_else(|| invalid_input("resampled WAV is too large".into()))?;
        output_sample_count
            .checked_mul(std::mem::size_of::<f32>())
            .filter(|&size| size <= u32::MAX as usize)
            .ok_or_else(|| invalid_input("resampled WAV exceeds the RIFF size limit".into()))?;

        let mut samples = Vec::new();
        samples
            .try_reserve_exact(output_sample_count)
            .map_err(|_| invalid_input("resampled WAV is too large to allocate".into()))?;

        for output_frame in 0..output_frames {
            let source_position =
                output_frame as f64 * f64::from(source_sample_rate) / f64::from(SAMPLE_RATE);
            let low = (source_position.floor() as usize).min(source_frames - 1);
            let high = (low + 1).min(source_frames - 1);
            let fraction = (source_position - low as f64) as f32;

            for output_channel in 0..usize::from(CHANNELS) {
                let source_channel = if source_channels == 1 {
                    0
                } else {
                    output_channel.min(source_channels - 1)
                };
                let a = source_samples[low * source_channels + source_channel];
                let b = source_samples[high * source_channels + source_channel];
                samples.push(a + (b - a) * fraction);
            }
        }
        Ok(Self { samples })
    }
}

const AUDIO_CHUNK_FRAMES: usize = 4_096;

pub struct AudioChunkReader {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    channels: u16,
    pending_samples: Vec<f32>,
    pending_offset: usize,
    finished: bool,
}

impl AudioChunkReader {
    #[cfg(any(feature = "sampler", feature = "bin", feature = "audio-reader"))]
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "wav" | "mp3") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "supported audio file extensions are .wav and .mp3",
            ));
        }
        Self::from_source(Box::new(File::open(path)?), &extension)
    }

    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub const fn channels(&self) -> u16 {
        self.channels
    }

    pub fn read_chunk(&mut self) -> io::Result<Option<Vec<f32>>> {
        let max_samples = AUDIO_CHUNK_FRAMES
            .checked_mul(usize::from(self.channels))
            .ok_or_else(|| invalid_data("audio chunk size overflows".into()))?;

        while self.pending_samples.len() - self.pending_offset < max_samples && !self.finished {
            self.compact_pending();
            if !self.read_next_packet()? {
                break;
            }
        }

        let available = self.pending_samples.len() - self.pending_offset;
        if available == 0 {
            return Ok(None);
        }
        let sample_count = available.min(max_samples);
        if !sample_count.is_multiple_of(usize::from(self.channels)) {
            return Err(invalid_data("decoded audio ends in a partial frame".into()));
        }
        let chunk =
            self.pending_samples[self.pending_offset..self.pending_offset + sample_count].to_vec();
        self.pending_offset += sample_count;
        Ok(Some(chunk))
    }

    fn from_bytes(bytes: Vec<u8>, extension: &str) -> io::Result<Self> {
        Self::from_source(Box::new(Cursor::new(bytes)), extension)
    }

    fn from_source(source: Box<dyn MediaSource>, extension: &str) -> io::Result<Self> {
        let source = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        hint.with_extension(extension);
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                source,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(symphonia_error)?;
        let format = probed.format;
        let track = format
            .default_track()
            .ok_or_else(|| invalid_data("audio contains no default track".into()))?;
        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(symphonia_error)?;
        let mut reader = Self {
            format,
            decoder,
            track_id,
            sample_rate: 0,
            channels: 0,
            pending_samples: Vec::new(),
            pending_offset: 0,
            finished: false,
        };
        if !reader.read_next_packet()? {
            return Err(invalid_data("audio contains no audio".into()));
        }
        Ok(reader)
    }

    fn read_next_packet(&mut self) -> io::Result<bool> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(SymphoniaError::IoError(error))
                    if error.kind() == io::ErrorKind::UnexpectedEof =>
                {
                    self.finished = true;
                    return Ok(false);
                }
                Err(error) => return Err(symphonia_error(error)),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let audio = self.decoder.decode(&packet).map_err(symphonia_error)?;
            let spec = *audio.spec();
            let channels = spec.channels.count();
            if spec.rate == 0 || channels == 0 {
                return Err(invalid_data(
                    "audio has an invalid sample rate or channel count".into(),
                ));
            }
            let channels = u16::try_from(channels)
                .map_err(|_| invalid_data("audio has too many audio channels".into()))?;
            if self.sample_rate != 0 && (self.sample_rate != spec.rate || self.channels != channels)
            {
                return Err(invalid_data(
                    "audio changes sample rate or channel count during decoding".into(),
                ));
            }

            let mut decoded = SampleBuffer::<f32>::new(audio.capacity() as u64, spec);
            decoded.copy_interleaved_ref(audio);
            let samples = decoded.samples();
            if samples.is_empty() {
                continue;
            }
            if !samples.len().is_multiple_of(usize::from(channels)) {
                return Err(invalid_data("decoded audio ends in a partial frame".into()));
            }
            self.sample_rate = spec.rate;
            self.channels = channels;
            self.pending_samples
                .try_reserve(samples.len())
                .map_err(|_| io::Error::other("could not allocate decoded audio chunk"))?;
            self.pending_samples.extend(samples.iter().map(|sample| {
                if sample.is_finite() {
                    sample.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            }));
            return Ok(true);
        }
    }

    fn compact_pending(&mut self) {
        if self.pending_offset == self.pending_samples.len() {
            self.pending_samples.clear();
            self.pending_offset = 0;
        } else if self.pending_offset > 0 {
            let remaining = self.pending_samples.len() - self.pending_offset;
            self.pending_samples.copy_within(self.pending_offset.., 0);
            self.pending_samples.truncate(remaining);
            self.pending_offset = 0;
        }
    }
}

pub fn decode_wave(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>), io::Error> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(invalid_data("not a RIFF/WAVE file".into()));
    }
    collect_audio(AudioChunkReader::from_bytes(bytes.to_vec(), "wav")?)
}

pub fn decode_mp3(bytes: Vec<u8>) -> Result<(u32, u16, Vec<f32>), io::Error> {
    collect_audio(AudioChunkReader::from_bytes(bytes, "mp3")?)
}

fn collect_audio(mut reader: AudioChunkReader) -> io::Result<(u32, u16, Vec<f32>)> {
    let sample_rate = reader.sample_rate();
    let channels = reader.channels();
    let mut samples = Vec::new();
    while let Some(chunk) = reader.read_chunk()? {
        samples
            .try_reserve(chunk.len())
            .map_err(|_| io::Error::other("could not allocate decoded audio"))?;
        samples.extend_from_slice(&chunk);
    }
    if samples.is_empty() {
        return Err(invalid_data(
            "audio contains no complete audio frames".into(),
        ));
    }
    Ok((sample_rate, channels, samples))
}

fn symphonia_error(error: SymphoniaError) -> io::Error {
    match error {
        SymphoniaError::IoError(error) => error,
        error => invalid_data(error.to_string()),
    }
}

#[cfg(feature = "sampler")]
fn invalid_input(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn invalid_data(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(all(
    test,
    any(feature = "sampler", feature = "bin", feature = "audio-reader")
))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn stereo_wave(frame_count: usize) -> Vec<u8> {
        let data_len = u32::try_from(frame_count * 4).unwrap();
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&8_000u32.to_le_bytes());
        bytes.extend_from_slice(&32_000u32.to_le_bytes());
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
        bytes
    }

    fn temporary_audio_path(extension: &str) -> std::path::PathBuf {
        let sequence = TEST_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "samplerlib-reader-{}-{sequence}.{extension}",
            std::process::id()
        ))
    }

    #[test]
    fn wav_reader_returns_bounded_interleaved_chunks_and_decode_collects_them() {
        let frame_count = AUDIO_CHUNK_FRAMES + 1_904;
        let bytes = stereo_wave(frame_count);
        let expected = decode_wave(&bytes).unwrap();
        let path = temporary_audio_path("wav");
        std::fs::write(&path, bytes).unwrap();

        let mut reader = AudioChunkReader::open(&path).unwrap();
        assert_eq!(reader.sample_rate(), 8_000);
        assert_eq!(reader.channels(), 2);
        let mut actual = Vec::new();
        let mut chunk_count = 0;
        while let Some(chunk) = reader.read_chunk().unwrap() {
            assert!(!chunk.is_empty());
            assert!(chunk.len() <= AUDIO_CHUNK_FRAMES * 2);
            assert_eq!(chunk.len() % 2, 0);
            actual.extend_from_slice(&chunk);
            chunk_count += 1;
        }
        std::fs::remove_file(&path).unwrap();

        assert!(chunk_count > 1);
        assert_eq!(actual, expected.2);
        assert_eq!(expected.0, 8_000);
        assert_eq!(expected.1, 2);
    }

    #[test]
    fn mp3_reader_and_whole_buffer_decoder_return_the_same_samples() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/example_key_F_sharp_bpm_78.mp3");
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let expected = decode_mp3(bytes).unwrap();
        let mut reader = AudioChunkReader::open(path).unwrap();
        assert_eq!(reader.sample_rate(), expected.0);
        assert_eq!(reader.channels(), expected.1);
        let mut actual = Vec::new();
        while let Some(chunk) = reader.read_chunk().unwrap() {
            assert!(chunk.len() <= AUDIO_CHUNK_FRAMES * usize::from(expected.1));
            assert!(chunk.len().is_multiple_of(usize::from(expected.1)));
            actual.extend_from_slice(&chunk);
        }
        assert_eq!(actual, expected.2);
    }

    #[test]
    fn reader_rejects_unsupported_extensions_and_invalid_wave_bytes() {
        let error = AudioChunkReader::open("unsupported.ogg").err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let error = decode_wave(b"not a wave file").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
