#[cfg(feature = "sampler")]
use std::fs;
#[cfg(feature = "sampler")]
use std::io::Write;
use std::io::{self, Cursor};
#[cfg(feature = "sampler")]
use std::path::Path;
#[cfg(feature = "sampler")]
use std::sync::LazyLock;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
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

pub fn decode_wave(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>), io::Error> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(invalid_data("not a RIFF/WAVE file".into()));
    }

    let mut offset = 12usize;
    let mut format = None;
    let mut data = None;
    while offset.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let body_start = offset + 8;
        let body_end = body_start
            .checked_add(size)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| invalid_data("truncated WAV chunk".into()))?;
        let body = &bytes[body_start..body_end];

        match id {
            b"fmt " if body.len() >= 16 => {
                let encoding = u16::from_le_bytes(body[0..2].try_into().unwrap());
                let encoding = if encoding == 0xfffe {
                    wave_extensible_encoding(body)?
                } else {
                    encoding
                };
                format = Some((
                    encoding,
                    u16::from_le_bytes(body[2..4].try_into().unwrap()),
                    u32::from_le_bytes(body[4..8].try_into().unwrap()),
                    u16::from_le_bytes(body[14..16].try_into().unwrap()),
                ));
            }
            b"data" => data = Some(body),
            _ => {}
        }

        offset = body_end + (size & 1);
    }

    let (encoding, channels, sample_rate, bits) =
        format.ok_or_else(|| invalid_data("missing WAV format chunk".into()))?;
    let data = data.ok_or_else(|| invalid_data("missing WAV data chunk".into()))?;
    if channels == 0 || sample_rate == 0 {
        return Err(invalid_data(
            "sample rate and channel count must be nonzero".into(),
        ));
    }

    let bytes_per_sample = usize::from(bits).div_ceil(8);
    if bytes_per_sample == 0 {
        return Err(invalid_data("invalid sample width".into()));
    }
    if !matches!((encoding, bits), (1, 8 | 16 | 24 | 32) | (3, 32 | 64)) {
        return Err(invalid_data(format!(
            "unsupported WAV encoding {encoding} at {bits} bits"
        )));
    }
    if data.len() % bytes_per_sample != 0 {
        return Err(invalid_data("WAV data ends in a partial sample".into()));
    }

    let mut samples = Vec::with_capacity(data.len() / bytes_per_sample);
    for sample in data.chunks_exact(bytes_per_sample) {
        let value = match (encoding, bits) {
            (1, 8) => (f32::from(sample[0]) - 128.0) / 128.0,
            (1, 16) => f32::from(i16::from_le_bytes(sample.try_into().unwrap())) / 32768.0,
            (1, 24) => {
                let unsigned = u32::from(sample[0])
                    | (u32::from(sample[1]) << 8)
                    | (u32::from(sample[2]) << 16);
                let signed = if unsigned & 0x80_0000 != 0 {
                    (unsigned | 0xff00_0000) as i32
                } else {
                    unsigned as i32
                };
                signed as f32 / 8_388_608.0
            }
            (1, 32) => i32::from_le_bytes(sample.try_into().unwrap()) as f32 / 2_147_483_648.0,
            (3, 32) => f32::from_le_bytes(sample.try_into().unwrap()),
            (3, 64) => f64::from_le_bytes(sample.try_into().unwrap()) as f32,
            _ => unreachable!("encoding validated above"),
        };
        samples.push(if value.is_finite() {
            value.clamp(-1.0, 1.0)
        } else {
            0.0
        });
    }

    if samples.is_empty() || samples.len() % usize::from(channels) != 0 {
        return Err(invalid_data("WAV contains no complete audio frames".into()));
    }

    Ok((sample_rate, channels, samples))
}

pub fn decode_mp3(bytes: Vec<u8>) -> Result<(u32, u16, Vec<f32>), io::Error> {
    let source = Box::new(Cursor::new(bytes));
    let source = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(symphonia_error)?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| invalid_data("MP3 contains no audio track".into()))?;
    let track_id = track.id;
    let codec_params = track.codec_params.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(symphonia_error)?;
    let mut sample_rate = None;
    let mut channel_count = None;
    let mut samples = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(error) => return Err(symphonia_error(error)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let audio = decoder.decode(&packet).map_err(symphonia_error)?;
        let spec = *audio.spec();
        let channels = spec.channels.count();
        if spec.rate == 0 || channels == 0 {
            return Err(invalid_data("MP3 has an invalid audio format".into()));
        }
        if sample_rate.is_some_and(|rate| rate != spec.rate)
            || channel_count.is_some_and(|count| count != channels)
        {
            return Err(invalid_data(
                "MP3 changes sample rate or channel count during playback".into(),
            ));
        }
        sample_rate = Some(spec.rate);
        channel_count = Some(channels);
        let mut buffer = SampleBuffer::<f32>::new(audio.capacity() as u64, spec);
        buffer.copy_interleaved_ref(audio);
        samples.extend_from_slice(buffer.samples());
    }

    let sample_rate = sample_rate.ok_or_else(|| invalid_data("MP3 contains no audio".into()))?;
    let channels = channel_count.ok_or_else(|| invalid_data("MP3 contains no audio".into()))?;
    let channels = u16::try_from(channels)
        .map_err(|_| invalid_data("MP3 has too many audio channels".into()))?;
    if samples.is_empty() || !samples.len().is_multiple_of(usize::from(channels)) {
        return Err(invalid_data("MP3 contains no complete audio frames".into()));
    }

    Ok((sample_rate, channels, samples))
}

fn symphonia_error(error: SymphoniaError) -> io::Error {
    match error {
        SymphoniaError::IoError(error) => error,
        error => invalid_data(error.to_string()),
    }
}

fn wave_extensible_encoding(body: &[u8]) -> io::Result<u16> {
    let tail = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
    if body.len() < 40
        || !(22..=body.len() - 18).contains(&usize::from(u16::from_le_bytes(
            body[16..18].try_into().unwrap(),
        )))
        || body[26..40] != tail
    {
        return Err(invalid_data(
            "unsupported WAVE_FORMAT_EXTENSIBLE subtype".into(),
        ));
    }
    Ok(u16::from_le_bytes(body[24..26].try_into().unwrap()))
}

#[cfg(feature = "sampler")]
fn invalid_input(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn invalid_data(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
