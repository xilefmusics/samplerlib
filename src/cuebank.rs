use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::Arc;

use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use opus_rs::{Application, OpusDecoder, OpusEncoder};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

const HEADER_SIZE: usize = 16;
const FORMAT_VERSION: u16 = 1;
const CODEC_OGG_OPUS: u8 = 1;
const CHANNELS_MONO: u8 = 1;
const OPUS_SAMPLE_RATE: u32 = 48_000;
const OPUS_FRAME_SAMPLES: usize = 960;
const MAX_OPUS_PACKET_SAMPLES: usize = 5_760;
const MAX_BANK_SIZE_BYTES: usize = 64 * 1024 * 1024;
const MAX_INDEX_SIZE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CUES: usize = 4_096;
const MAX_CUE_NAME_BYTES: usize = 256;
const MAX_CUE_DURATION_SECONDS: u64 = 600;
const MAX_CUE_SAMPLES: u64 = 48_000 * MAX_CUE_DURATION_SECONDS;
const MAX_TOTAL_DECODED_PCM_BYTES: usize = 128 * 1024 * 1024;
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const RESAMPLER_CHUNK_SIZE: usize = 4_096;

#[derive(Clone, Debug)]
pub struct Cue {
    pub samples: Arc<[f32]>,
    pub anchor_sample: usize,
}

#[derive(Clone, Debug)]
pub struct CueBank {
    sample_rate: u32,
    cues: HashMap<String, Cue>,
}

#[derive(Debug, Error)]
pub enum CueBankError {
    #[error("cue bank header is truncated or invalid")]
    InvalidHeader,
    #[error("cue bank magic bytes are invalid")]
    InvalidMagic,
    #[error("cue bank format version {0} is not supported")]
    UnsupportedVersion(u16),
    #[error("cue bank codec identifier {0} is not supported")]
    UnsupportedCodec(u8),
    #[error("cue bank channel count {0} is invalid; expected mono")]
    InvalidChannelCount(u8),
    #[error("cue bank sample rate {0} is invalid; expected 48000 Hz")]
    InvalidSampleRate(u32),
    #[error("cue bank index is invalid: {0}")]
    InvalidIndex(String),
    #[error("cue name `{0}` is duplicated in the serialized index")]
    DuplicateCueName(String),
    #[error("cue `{0}` has an invalid or overflowing payload range")]
    InvalidOffset(String),
    #[error("audio payload entries overlap or are not contiguous")]
    OverlappingPayloadEntries,
    #[error("cue `{0}` contains a truncated or incomplete Ogg Opus stream")]
    TruncatedAudioStream(String),
    #[error("cue `{0}` has an invalid anchor sample")]
    InvalidAnchor(String),
    #[error("cue `{0}` decoded sample count does not match the index")]
    InvalidDecodedSampleCount(String),
    #[error("cue names must contain 1 to {MAX_CUE_NAME_BYTES} UTF-8 bytes")]
    InvalidCueName,
    #[error("cue samples cannot be empty")]
    EmptyCueSamples,
    #[error("cue samples must all be finite")]
    NonFinitePcm,
    #[error(
        "sample rate {0} is outside the supported range {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}"
    )]
    UnsupportedTargetSampleRate(u32),
    #[error("resource limit exceeded: {0}")]
    ResourceLimit(&'static str),
    #[error("Opus codec failed: {0}")]
    Opus(String),
    #[error("Opus encoder returned an invalid packet")]
    InvalidOpusPacket,
    #[error("Ogg container failed: {0}")]
    Ogg(String),
    #[error("resampling failed: {0}")]
    Resampling(String),
    #[error("allocation failed while preparing cue bank data")]
    Allocation,
    #[error("file operation failed: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CueIndexEntry {
    offset: u64,
    length: u64,
    sample_count: u64,
    anchor_sample: u64,
}

struct CueIndex(HashMap<String, CueIndexEntry>);

impl<'de> Deserialize<'de> for CueIndex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct CueIndexVisitor;

        impl<'de> Visitor<'de> for CueIndexVisitor {
            type Value = CueIndex;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an object mapping cue names to cue index entries")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = HashMap::new();
                while let Some((name, entry)) = map.next_entry::<String, CueIndexEntry>()? {
                    if entries.contains_key(&name) {
                        return Err(de::Error::custom(format!("duplicate cue name `{name}`")));
                    }
                    if entries.len() >= MAX_CUES {
                        return Err(de::Error::custom("cue count exceeds resource limit"));
                    }
                    entries.insert(name, entry);
                }
                Ok(CueIndex(entries))
            }
        }

        deserializer.deserialize_map(CueIndexVisitor)
    }
}

impl CueBank {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            cues: HashMap::new(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn insert(
        &mut self,
        name: impl Into<String>,
        cue: Cue,
    ) -> Result<Option<Cue>, CueBankError> {
        let name = name.into();
        validate_sample_rate(self.sample_rate)?;
        validate_cue_name(&name)?;
        validate_cue(&cue, self.sample_rate)?;

        let old_size = self
            .cues
            .get(&name)
            .map(|previous| previous.samples.len())
            .unwrap_or(0);
        let current_samples = self
            .cues
            .values()
            .try_fold(0usize, |total, existing| {
                total.checked_add(existing.samples.len())
            })
            .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?;
        let new_total = current_samples
            .checked_sub(old_size)
            .and_then(|total| total.checked_add(cue.samples.len()))
            .and_then(|count| count.checked_mul(std::mem::size_of::<f32>()))
            .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?;
        if new_total > MAX_TOTAL_DECODED_PCM_BYTES {
            return Err(CueBankError::ResourceLimit("total decoded PCM size"));
        }
        if !self.cues.contains_key(&name) && self.cues.len() >= MAX_CUES {
            return Err(CueBankError::ResourceLimit("cue count"));
        }

        Ok(self.cues.insert(name, cue))
    }

    pub fn get(&self, name: &str) -> Option<&Cue> {
        self.cues.get(name)
    }

    pub fn remove(&mut self, name: &str) -> Option<Cue> {
        self.cues.remove(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.cues.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Cue)> {
        self.cues.iter().map(|(name, cue)| (name.as_str(), cue))
    }

    pub fn load(bytes: &[u8], target_sample_rate: u32) -> Result<Self, CueBankError> {
        validate_sample_rate(target_sample_rate)?;
        if bytes.len() > MAX_BANK_SIZE_BYTES {
            return Err(CueBankError::ResourceLimit("cue bank file size"));
        }
        if bytes.len() < HEADER_SIZE {
            return Err(CueBankError::InvalidHeader);
        }
        if &bytes[..4] != b"CUEB" {
            return Err(CueBankError::InvalidMagic);
        }

        let version = read_u16(bytes, 4)?;
        if version != FORMAT_VERSION {
            return Err(CueBankError::UnsupportedVersion(version));
        }
        if bytes[6] != CODEC_OGG_OPUS {
            return Err(CueBankError::UnsupportedCodec(bytes[6]));
        }
        if bytes[7] != CHANNELS_MONO {
            return Err(CueBankError::InvalidChannelCount(bytes[7]));
        }
        let sample_rate = read_u32(bytes, 8)?;
        if sample_rate != OPUS_SAMPLE_RATE {
            return Err(CueBankError::InvalidSampleRate(sample_rate));
        }
        let index_length =
            usize::try_from(read_u32(bytes, 12)?).map_err(|_| CueBankError::InvalidHeader)?;
        if index_length > MAX_INDEX_SIZE_BYTES {
            return Err(CueBankError::ResourceLimit("JSON index size"));
        }
        let index_end = HEADER_SIZE
            .checked_add(index_length)
            .filter(|&end| end <= bytes.len())
            .ok_or(CueBankError::InvalidHeader)?;
        let payload = &bytes[index_end..];
        let index = parse_index(&bytes[HEADER_SIZE..index_end])?;
        if index.0.len() > MAX_CUES {
            return Err(CueBankError::ResourceLimit("cue count"));
        }

        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(index.0.len())
            .map_err(|_| CueBankError::Allocation)?;
        let mut source_total_bytes = 0usize;
        let mut target_total_bytes = 0usize;
        for (name, entry) in &index.0 {
            validate_cue_name(name)?;
            let sample_count = usize::try_from(entry.sample_count)
                .map_err(|_| CueBankError::InvalidDecodedSampleCount(name.clone()))?;
            if entry.sample_count == 0 || entry.sample_count > MAX_CUE_SAMPLES {
                return Err(CueBankError::ResourceLimit("cue duration"));
            }
            if entry.anchor_sample >= entry.sample_count {
                return Err(CueBankError::InvalidAnchor(name.clone()));
            }
            let source_bytes = sample_count
                .checked_mul(std::mem::size_of::<f32>())
                .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?;
            source_total_bytes = source_total_bytes
                .checked_add(source_bytes)
                .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?;
            if source_total_bytes > MAX_TOTAL_DECODED_PCM_BYTES {
                return Err(CueBankError::ResourceLimit("total decoded PCM size"));
            }
            let target_count = scaled_count(sample_count, OPUS_SAMPLE_RATE, target_sample_rate)?;
            target_total_bytes = target_total_bytes
                .checked_add(
                    target_count
                        .checked_mul(std::mem::size_of::<f32>())
                        .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?,
                )
                .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?;
            if target_total_bytes > MAX_TOTAL_DECODED_PCM_BYTES {
                return Err(CueBankError::ResourceLimit("total decoded PCM size"));
            }

            let start = usize::try_from(entry.offset)
                .map_err(|_| CueBankError::InvalidOffset(name.clone()))?;
            let length = usize::try_from(entry.length)
                .map_err(|_| CueBankError::InvalidOffset(name.clone()))?;
            let end = start
                .checked_add(length)
                .filter(|&end| end <= payload.len())
                .ok_or_else(|| CueBankError::InvalidOffset(name.clone()))?;
            if length == 0 {
                return Err(CueBankError::InvalidOffset(name.clone()));
            }
            ranges.push((start, end, name.clone(), sample_count, entry.anchor_sample));
        }
        ranges.sort_unstable_by_key(|range| range.0);
        let mut next_offset = 0usize;
        for (start, end, _, _, _) in &ranges {
            if *start != next_offset {
                return Err(CueBankError::OverlappingPayloadEntries);
            }
            next_offset = *end;
        }
        if next_offset != payload.len() {
            return Err(CueBankError::OverlappingPayloadEntries);
        }

        let mut cues = HashMap::new();
        cues.try_reserve(index.0.len())
            .map_err(|_| CueBankError::Allocation)?;
        for (start, end, name, sample_count, anchor_sample) in ranges {
            let decoded = decode_opus_stream(&payload[start..end], sample_count, &name)?;
            let anchor = usize::try_from(anchor_sample)
                .map_err(|_| CueBankError::InvalidAnchor(name.clone()))?;
            let (samples, converted_anchor) = if target_sample_rate == OPUS_SAMPLE_RATE {
                (decoded, anchor)
            } else {
                let samples = resample(&decoded, OPUS_SAMPLE_RATE, target_sample_rate)?;
                let converted_anchor =
                    scaled_position(anchor, OPUS_SAMPLE_RATE, target_sample_rate, samples.len())?;
                (samples, converted_anchor)
            };
            if samples.is_empty() || converted_anchor >= samples.len() {
                return Err(CueBankError::InvalidAnchor(name));
            }
            cues.insert(
                name,
                Cue {
                    samples: Arc::from(samples),
                    anchor_sample: converted_anchor,
                },
            );
        }

        Ok(Self {
            sample_rate: target_sample_rate,
            cues,
        })
    }

    pub fn save(&self) -> Result<Vec<u8>, CueBankError> {
        validate_sample_rate(self.sample_rate)?;
        if self.cues.len() > MAX_CUES {
            return Err(CueBankError::ResourceLimit("cue count"));
        }

        let mut ordered: Vec<_> = self.cues.iter().collect();
        ordered.sort_unstable_by(|left, right| left.0.cmp(right.0));
        let mut payload = Vec::new();
        let mut entries = BTreeMap::new();
        let mut source_total_bytes = 0usize;
        for (stream_index, (name, cue)) in ordered.into_iter().enumerate() {
            validate_cue_name(name)?;
            validate_cue(cue, self.sample_rate)?;
            source_total_bytes = source_total_bytes
                .checked_add(
                    cue.samples
                        .len()
                        .checked_mul(std::mem::size_of::<f32>())
                        .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?,
                )
                .ok_or(CueBankError::ResourceLimit("total decoded PCM size"))?;
            if source_total_bytes > MAX_TOTAL_DECODED_PCM_BYTES {
                return Err(CueBankError::ResourceLimit("total decoded PCM size"));
            }
            let opus_samples = if self.sample_rate == OPUS_SAMPLE_RATE {
                Cow::Borrowed(cue.samples.as_ref())
            } else {
                Cow::Owned(resample(&cue.samples, self.sample_rate, OPUS_SAMPLE_RATE)?)
            };
            let sample_count = opus_samples.len();
            let anchor_sample = scaled_position(
                cue.anchor_sample,
                self.sample_rate,
                OPUS_SAMPLE_RATE,
                sample_count,
            )?;
            let offset = u64::try_from(payload.len())
                .map_err(|_| CueBankError::ResourceLimit("cue bank file size"))?;
            let serial = u32::try_from(stream_index + 1)
                .map_err(|_| CueBankError::ResourceLimit("cue count"))?;
            let mut stream = encode_opus_stream(&opus_samples, serial)?;
            let length = u64::try_from(stream.len())
                .map_err(|_| CueBankError::ResourceLimit("cue bank file size"))?;
            payload
                .len()
                .checked_add(stream.len())
                .filter(|&size| size <= MAX_BANK_SIZE_BYTES)
                .ok_or(CueBankError::ResourceLimit("cue bank file size"))?;
            payload
                .try_reserve(stream.len())
                .map_err(|_| CueBankError::Allocation)?;
            payload.append(&mut stream);
            entries.insert(
                name,
                CueIndexEntry {
                    offset,
                    length,
                    sample_count: u64::try_from(sample_count)
                        .map_err(|_| CueBankError::ResourceLimit("cue duration"))?,
                    anchor_sample: u64::try_from(anchor_sample)
                        .map_err(|_| CueBankError::InvalidAnchor(name.clone()))?,
                },
            );
        }

        let mut index = serde_json::to_vec(&entries)
            .map_err(|error| CueBankError::InvalidIndex(error.to_string()))?;
        if index.len() > MAX_INDEX_SIZE_BYTES {
            return Err(CueBankError::ResourceLimit("JSON index size"));
        }
        let total_size = HEADER_SIZE
            .checked_add(index.len())
            .and_then(|size| size.checked_add(payload.len()))
            .filter(|&size| size <= MAX_BANK_SIZE_BYTES)
            .ok_or(CueBankError::ResourceLimit("cue bank file size"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(total_size)
            .map_err(|_| CueBankError::Allocation)?;
        bytes.extend_from_slice(b"CUEB");
        bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        bytes.push(CODEC_OGG_OPUS);
        bytes.push(CHANNELS_MONO);
        bytes.extend_from_slice(&OPUS_SAMPLE_RATE.to_le_bytes());
        bytes.extend_from_slice(
            &u32::try_from(index.len())
                .map_err(|_| CueBankError::ResourceLimit("JSON index size"))?
                .to_le_bytes(),
        );
        bytes.append(&mut index);
        bytes.append(&mut payload);
        Ok(bytes)
    }

    pub fn load_from_file(
        path: impl AsRef<Path>,
        target_sample_rate: u32,
    ) -> Result<Self, CueBankError> {
        let file = File::open(path)?;
        let mut bytes = Vec::new();
        file.take(MAX_BANK_SIZE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BANK_SIZE_BYTES {
            return Err(CueBankError::ResourceLimit("cue bank file size"));
        }
        Self::load(&bytes, target_sample_rate)
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), CueBankError> {
        fs::write(path, self.save()?)?;
        Ok(())
    }
}

fn validate_sample_rate(sample_rate: u32) -> Result<(), CueBankError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(CueBankError::UnsupportedTargetSampleRate(sample_rate));
    }
    Ok(())
}

fn validate_cue_name(name: &str) -> Result<(), CueBankError> {
    if name.is_empty() || name.len() > MAX_CUE_NAME_BYTES {
        return Err(CueBankError::InvalidCueName);
    }
    Ok(())
}

fn validate_cue(cue: &Cue, sample_rate: u32) -> Result<(), CueBankError> {
    if cue.samples.is_empty() {
        return Err(CueBankError::EmptyCueSamples);
    }
    if cue.anchor_sample >= cue.samples.len() {
        return Err(CueBankError::InvalidAnchor("inserted cue".into()));
    }
    let source_samples = u128::try_from(cue.samples.len())
        .map_err(|_| CueBankError::ResourceLimit("cue duration"))?;
    let source_timeline = source_samples
        .checked_mul(u128::from(OPUS_SAMPLE_RATE))
        .ok_or(CueBankError::ResourceLimit("cue duration"))?;
    let max_timeline = u128::from(MAX_CUE_SAMPLES)
        .checked_mul(u128::from(sample_rate))
        .ok_or(CueBankError::ResourceLimit("cue duration"))?;
    if source_timeline > max_timeline {
        return Err(CueBankError::ResourceLimit("cue duration"));
    }
    if cue.samples.iter().any(|sample| !sample.is_finite()) {
        return Err(CueBankError::NonFinitePcm);
    }
    Ok(())
}

fn parse_index(bytes: &[u8]) -> Result<CueIndex, CueBankError> {
    serde_json::from_slice(bytes).map_err(|error| {
        let message = error.to_string();
        if let Some(start) = message.find("duplicate cue name `") {
            let suffix = &message[start + "duplicate cue name `".len()..];
            if let Some((name, _)) = suffix.split_once('`') {
                return CueBankError::DuplicateCueName(name.to_owned());
            }
        }
        if message.contains("cue count exceeds resource limit") {
            return CueBankError::ResourceLimit("cue count");
        }
        CueBankError::InvalidIndex(message)
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, CueBankError> {
    let end = offset.checked_add(2).ok_or(CueBankError::InvalidHeader)?;
    let field = bytes.get(offset..end).ok_or(CueBankError::InvalidHeader)?;
    Ok(u16::from_le_bytes(
        field.try_into().map_err(|_| CueBankError::InvalidHeader)?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, CueBankError> {
    let end = offset.checked_add(4).ok_or(CueBankError::InvalidHeader)?;
    let field = bytes.get(offset..end).ok_or(CueBankError::InvalidHeader)?;
    Ok(u32::from_le_bytes(
        field.try_into().map_err(|_| CueBankError::InvalidHeader)?,
    ))
}

fn scaled_count(value: usize, from_rate: u32, to_rate: u32) -> Result<usize, CueBankError> {
    let scaled = (value as u128)
        .checked_mul(u128::from(to_rate))
        .and_then(|amount| amount.checked_add(u128::from(from_rate) / 2))
        .ok_or(CueBankError::ResourceLimit("resampled cue duration"))?
        / u128::from(from_rate);
    usize::try_from(scaled.max(1))
        .map_err(|_| CueBankError::ResourceLimit("resampled cue duration"))
}

fn scaled_position(
    position: usize,
    from_rate: u32,
    to_rate: u32,
    output_len: usize,
) -> Result<usize, CueBankError> {
    let scaled = (position as u128)
        .checked_mul(u128::from(to_rate))
        .and_then(|amount| amount.checked_add(u128::from(from_rate) / 2))
        .ok_or(CueBankError::ResourceLimit("anchor sample"))?
        / u128::from(from_rate);
    let scaled =
        usize::try_from(scaled).map_err(|_| CueBankError::ResourceLimit("anchor sample"))?;
    Ok(scaled.min(output_len.saturating_sub(1)))
}

fn resample(input: &[f32], input_rate: u32, output_rate: u32) -> Result<Vec<f32>, CueBankError> {
    if input_rate == output_rate {
        return Ok(input.to_vec());
    }
    if input.is_empty() {
        return Err(CueBankError::EmptyCueSamples);
    }

    let desired_len = scaled_count(input.len(), input_rate, output_rate)?;
    let ratio = f64::from(output_rate) / f64::from(input_rate);
    let parameters = SincInterpolationParameters {
        sinc_len: 256,
        f_cutoff: 0.95,
        oversampling_factor: 256,
        interpolation: SincInterpolationType::Cubic,
        window: WindowFunction::BlackmanHarris2,
    };
    let mut resampler = SincFixedIn::<f32>::new(ratio, 8.0, parameters, RESAMPLER_CHUNK_SIZE, 1)
        .map_err(|error| CueBankError::Resampling(error.to_string()))?;
    let output_limit = desired_len
        .checked_add(RESAMPLER_CHUNK_SIZE.saturating_mul(8))
        .ok_or(CueBankError::ResourceLimit("resampled cue duration"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(desired_len)
        .map_err(|_| CueBankError::Allocation)?;

    let mut position = 0usize;
    while input.len() - position >= RESAMPLER_CHUNK_SIZE {
        let channel = [&input[position..position + RESAMPLER_CHUNK_SIZE]];
        let chunk = resampler
            .process(&channel, None)
            .map_err(|error| CueBankError::Resampling(error.to_string()))?;
        output
            .try_reserve(chunk[0].len())
            .map_err(|_| CueBankError::Allocation)?;
        output.extend_from_slice(&chunk[0]);
        position += RESAMPLER_CHUNK_SIZE;
        if output.len() > output_limit {
            return Err(CueBankError::ResourceLimit("resampled cue duration"));
        }
    }
    if position < input.len() {
        let channel = [&input[position..]];
        let chunk = resampler
            .process_partial(Some(&channel), None)
            .map_err(|error| CueBankError::Resampling(error.to_string()))?;
        output
            .try_reserve(chunk[0].len())
            .map_err(|_| CueBankError::Allocation)?;
        output.extend_from_slice(&chunk[0]);
    }
    while output.len() < desired_len {
        let chunk = resampler
            .process_partial::<&[f32]>(None, None)
            .map_err(|error| CueBankError::Resampling(error.to_string()))?;
        if chunk[0].is_empty() {
            return Err(CueBankError::Resampling(
                "resampler did not produce enough samples".into(),
            ));
        }
        output
            .try_reserve(chunk[0].len())
            .map_err(|_| CueBankError::Allocation)?;
        output.extend_from_slice(&chunk[0]);
        if output.len() > output_limit {
            return Err(CueBankError::ResourceLimit("resampled cue duration"));
        }
    }

    if desired_len > output.len() {
        return Err(CueBankError::Resampling(
            "resampler returned too few samples".into(),
        ));
    }
    output.truncate(desired_len);
    if output.iter().any(|sample| !sample.is_finite()) {
        return Err(CueBankError::NonFinitePcm);
    }
    Ok(output)
}

fn encode_opus_stream(samples: &[f32], serial: u32) -> Result<Vec<u8>, CueBankError> {
    if samples.is_empty() {
        return Err(CueBankError::EmptyCueSamples);
    }
    let mut encoder = OpusEncoder::new(OPUS_SAMPLE_RATE as i32, 1, Application::Audio)
        .map_err(|error| CueBankError::Opus(error.into()))?;
    encoder.bitrate_bps = 32_000;
    encoder.use_cbr = false;
    let lookahead = encoder.lookahead();
    let pre_skip = u16::try_from(lookahead).map_err(|_| CueBankError::InvalidHeader)?;
    let required = samples
        .len()
        .checked_add(lookahead)
        .ok_or(CueBankError::ResourceLimit("cue duration"))?;
    let packet_count = required.div_ceil(OPUS_FRAME_SAMPLES);
    let encoded_frames = packet_count
        .checked_mul(OPUS_FRAME_SAMPLES)
        .ok_or(CueBankError::ResourceLimit("cue duration"))?;

    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(1);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&OPUS_SAMPLE_RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);

    let mut tags = Vec::with_capacity(16);
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags.extend_from_slice(&0u32.to_le_bytes());

    let mut writer = PacketWriter::new(Vec::new());
    writer
        .write_packet(head, serial, PacketWriteEndInfo::NormalPacket, 0)
        .map_err(|error| CueBankError::Ogg(error.to_string()))?;
    writer
        .write_packet(tags, serial, PacketWriteEndInfo::NormalPacket, 0)
        .map_err(|error| CueBankError::Ogg(error.to_string()))?;

    let mut frame = vec![0.0f32; OPUS_FRAME_SAMPLES];
    let mut encoded = vec![0u8; 4_000];
    let mut decoded_granule = 0u64;
    for frame_index in 0..packet_count {
        frame.fill(0.0);
        let start = frame_index
            .checked_mul(OPUS_FRAME_SAMPLES)
            .ok_or(CueBankError::ResourceLimit("cue duration"))?;
        let frame_end = start
            .checked_add(OPUS_FRAME_SAMPLES)
            .ok_or(CueBankError::ResourceLimit("cue duration"))?;
        let copy_end = frame_end.min(samples.len());
        if start < copy_end {
            frame[..copy_end - start].copy_from_slice(&samples[start..copy_end]);
        }
        let encoded_len = encoder
            .encode(&frame, OPUS_FRAME_SAMPLES, &mut encoded)
            .map_err(|error| CueBankError::Opus(error.into()))?;
        if encoded_len == 0 || encoded_len > encoded.len() {
            return Err(CueBankError::InvalidOpusPacket);
        }
        decoded_granule = decoded_granule
            .checked_add(OPUS_FRAME_SAMPLES as u64)
            .ok_or(CueBankError::ResourceLimit("cue duration"))?;
        let is_last = frame_index
            .checked_add(1)
            .ok_or(CueBankError::ResourceLimit("cue duration"))?
            == packet_count;
        let end_info = if is_last {
            PacketWriteEndInfo::EndStream
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        let granule = if is_last {
            u64::try_from(lookahead)
                .ok()
                .and_then(|skip| {
                    u64::try_from(samples.len())
                        .ok()
                        .and_then(|count| skip.checked_add(count))
                })
                .ok_or(CueBankError::ResourceLimit("cue duration"))?
        } else {
            decoded_granule
        };
        writer
            .write_packet(encoded[..encoded_len].to_vec(), serial, end_info, granule)
            .map_err(|error| CueBankError::Ogg(error.to_string()))?;
    }
    let stream = writer.into_inner();
    if encoded_frames == 0 || stream.is_empty() {
        return Err(CueBankError::TruncatedAudioStream("encoded cue".into()));
    }
    Ok(stream)
}

fn decode_opus_stream(
    bytes: &[u8],
    expected_samples: usize,
    name: &str,
) -> Result<Vec<f32>, CueBankError> {
    let mut reader = PacketReader::new(Cursor::new(bytes));
    let mut serial = None;
    let mut packet_number = 0usize;
    let mut decoder = None;
    let mut pre_skip = None;
    let mut decoded = Vec::new();
    let mut frame = [0.0f32; MAX_OPUS_PACKET_SAMPLES];
    let mut eos_granule = None;
    let mut saw_eos = false;

    while let Some(packet) = reader
        .read_packet()
        .map_err(|error| CueBankError::Ogg(error.to_string()))?
    {
        if saw_eos {
            return Err(CueBankError::TruncatedAudioStream(name.into()));
        }
        if packet_number == 0 {
            if !packet.first_in_stream() {
                return Err(CueBankError::TruncatedAudioStream(name.into()));
            }
            serial = Some(packet.stream_serial());
            let head = &packet.data;
            if head.len() != 19
                || &head[..8] != b"OpusHead"
                || head[8] > 15
                || head[9] != 1
                || head[18] != 0
                || u32::from_le_bytes(head[12..16].try_into().unwrap()) != OPUS_SAMPLE_RATE
                || i16::from_le_bytes(head[16..18].try_into().unwrap()) != 0
            {
                return Err(CueBankError::TruncatedAudioStream(name.into()));
            }
            pre_skip = Some(u16::from_le_bytes([head[10], head[11]]) as usize);
        } else {
            if Some(packet.stream_serial()) != serial || packet.first_in_stream() {
                return Err(CueBankError::TruncatedAudioStream(name.into()));
            }
            if packet_number == 1 {
                validate_opus_tags(&packet.data)
                    .map_err(|_| CueBankError::TruncatedAudioStream(name.into()))?;
            } else {
                let decoder_ref = match decoder.as_mut() {
                    Some(decoder) => decoder,
                    None => {
                        decoder = Some(
                            OpusDecoder::new(OPUS_SAMPLE_RATE as i32, 1)
                                .map_err(|error| CueBankError::Opus(error.into()))?,
                        );
                        decoder.as_mut().unwrap()
                    }
                };
                frame.fill(0.0);
                let actual = decoder_ref
                    .decode(&packet.data, MAX_OPUS_PACKET_SAMPLES, &mut frame)
                    .map_err(|error| CueBankError::Opus(error.into()))?;
                if actual != OPUS_FRAME_SAMPLES {
                    return Err(CueBankError::InvalidDecodedSampleCount(name.into()));
                }
                let max_decoded = pre_skip
                    .unwrap_or_default()
                    .checked_add(expected_samples)
                    .and_then(|count| count.checked_add(OPUS_FRAME_SAMPLES))
                    .ok_or(CueBankError::ResourceLimit("cue duration"))?;
                if decoded
                    .len()
                    .checked_add(actual)
                    .filter(|&count| count <= max_decoded)
                    .is_none()
                {
                    return Err(CueBankError::ResourceLimit("decoded cue duration"));
                }
                decoded
                    .try_reserve(actual)
                    .map_err(|_| CueBankError::Allocation)?;
                decoded.extend_from_slice(&frame[..actual]);
            }
        }

        if packet.last_in_stream() {
            saw_eos = true;
            eos_granule = Some(packet.absgp_page());
        }
        packet_number = packet_number
            .checked_add(1)
            .ok_or(CueBankError::ResourceLimit("Ogg packet count"))?;
    }

    if !saw_eos
        || packet_number < 3
        || usize::try_from(reader.into_inner().position()).ok() != Some(bytes.len())
    {
        return Err(CueBankError::TruncatedAudioStream(name.into()));
    }
    let pre_skip = pre_skip.ok_or_else(|| CueBankError::TruncatedAudioStream(name.into()))?;
    let expected_granule = u64::try_from(pre_skip)
        .ok()
        .and_then(|skip| {
            u64::try_from(expected_samples)
                .ok()
                .and_then(|count| skip.checked_add(count))
        })
        .ok_or(CueBankError::ResourceLimit("cue duration"))?;
    if eos_granule != Some(expected_granule)
        || decoded.len() < pre_skip
        || decoded.len() - pre_skip < expected_samples
    {
        return Err(CueBankError::InvalidDecodedSampleCount(name.into()));
    }
    let start = pre_skip;
    let end = start
        .checked_add(expected_samples)
        .filter(|&end| end <= decoded.len())
        .ok_or_else(|| CueBankError::InvalidDecodedSampleCount(name.into()))?;
    decoded.copy_within(start..end, 0);
    decoded.truncate(expected_samples);
    if decoded.iter().any(|sample| !sample.is_finite()) {
        return Err(CueBankError::NonFinitePcm);
    }
    Ok(decoded)
}

fn validate_opus_tags(packet: &[u8]) -> Result<(), ()> {
    if packet.len() != 16 || &packet[..8] != b"OpusTags" || packet[8..] != [0; 8] {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(samples: Vec<f32>, anchor_sample: usize) -> Cue {
        Cue {
            samples: Arc::from(samples),
            anchor_sample,
        }
    }

    fn index_start(bytes: &[u8]) -> usize {
        HEADER_SIZE + u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize
    }

    fn index_mut(bytes: &mut [u8]) -> &mut [u8] {
        let end = index_start(bytes);
        &mut bytes[HEADER_SIZE..end]
    }

    fn file_with_index(index: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER_SIZE + index.len() + payload.len());
        bytes.extend_from_slice(b"CUEB");
        bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        bytes.push(CODEC_OGG_OPUS);
        bytes.push(CHANNELS_MONO);
        bytes.extend_from_slice(&OPUS_SAMPLE_RATE.to_le_bytes());
        bytes.extend_from_slice(&(index.len() as u32).to_le_bytes());
        bytes.extend_from_slice(index);
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn empty_bank_round_trips() {
        let bank = CueBank::new(OPUS_SAMPLE_RATE);
        assert_eq!(bank.sample_rate(), OPUS_SAMPLE_RATE);
        assert!(bank.is_empty());
        let bytes = bank.save().unwrap();
        let loaded = CueBank::load(&bytes, OPUS_SAMPLE_RATE).unwrap();
        assert!(loaded.is_empty());
    }

    #[test]
    fn cues_can_be_inserted_replaced_read_and_removed() {
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        assert!(bank
            .insert("voice", cue(vec![0.1, 0.2, 0.3], 1))
            .unwrap()
            .is_none());
        assert!(bank.contains("voice"));
        assert_eq!(bank.get("voice").unwrap().samples.len(), 3);
        let previous = bank
            .insert("voice", cue(vec![0.4, 0.5], 0))
            .unwrap()
            .unwrap();
        assert_eq!(previous.samples.len(), 3);
        assert_eq!(bank.len(), 1);
        assert_eq!(bank.iter().count(), 1);
        assert_eq!(bank.remove("voice").unwrap().samples.len(), 2);
        assert!(!bank.contains("voice"));
    }

    #[test]
    fn multiple_cues_round_trip_with_samples_and_anchors() {
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        bank.insert("chorus", cue(vec![0.1; 2_041], 777)).unwrap();
        bank.insert("bridge", cue(vec![0.2; 963], 144)).unwrap();
        let bytes = bank.save().unwrap();
        let loaded = CueBank::load(&bytes, OPUS_SAMPLE_RATE).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("chorus").unwrap().samples.len(), 2_041);
        assert_eq!(loaded.get("chorus").unwrap().anchor_sample, 777);
        assert_eq!(loaded.get("bridge").unwrap().samples.len(), 963);
        assert_eq!(loaded.get("bridge").unwrap().anchor_sample, 144);
    }

    #[test]
    fn short_cues_are_trimmed_to_their_original_timeline() {
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        bank.insert("tiny", cue(vec![0.25], 0)).unwrap();
        bank.insert("short", cue(vec![0.1; 301], 280)).unwrap();
        let loaded = CueBank::load(&bank.save().unwrap(), OPUS_SAMPLE_RATE).unwrap();
        assert_eq!(loaded.get("tiny").unwrap().samples.len(), 1);
        assert_eq!(loaded.get("short").unwrap().samples.len(), 301);
        assert_eq!(loaded.get("short").unwrap().anchor_sample, 280);
    }

    #[test]
    fn sample_rate_conversion_preserves_duration_and_anchor_timeline() {
        let mut bank = CueBank::new(44_100);
        let samples: Vec<_> = (0..44_101)
            .map(|index| (index as f32 * 0.013).sin() * 0.5)
            .collect();
        bank.insert("rate", cue(samples, 22_050)).unwrap();
        let saved = bank.save().unwrap();
        let at_48k = CueBank::load(&saved, OPUS_SAMPLE_RATE).unwrap();
        assert_eq!(at_48k.get("rate").unwrap().samples.len(), 48_001);
        assert_eq!(at_48k.get("rate").unwrap().anchor_sample, 24_000);
        let at_44k = CueBank::load(&saved, 44_100).unwrap();
        assert_eq!(at_44k.get("rate").unwrap().samples.len(), 44_101);
        assert_eq!(at_44k.get("rate").unwrap().anchor_sample, 22_050);
        let original = bank.get("rate").unwrap().samples.as_ref();
        let restored = at_44k.get("rate").unwrap().samples.as_ref();
        let dot = original
            .iter()
            .zip(restored)
            .map(|(left, right)| left * right)
            .sum::<f32>();
        let original_energy = original.iter().map(|sample| sample * sample).sum::<f32>();
        let restored_energy = restored.iter().map(|sample| sample * sample).sum::<f32>();
        let correlation = dot / (original_energy * restored_energy).sqrt();
        assert!(correlation > 0.95, "correlation was {correlation}");
    }

    #[test]
    fn sinc_resampling_keeps_impulse_alignment() {
        let mut input = vec![0.0f32; 8_819];
        input[4_410] = 1.0;
        let output = resample(&input, 44_100, OPUS_SAMPLE_RATE).unwrap();
        let peak = output
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.abs().total_cmp(&right.1.abs()))
            .map(|(index, _)| index)
            .unwrap();
        assert_eq!(peak, 4_800);
    }

    #[test]
    fn header_validation_rejects_bad_magic_versions_and_rates() {
        let valid = CueBank::new(OPUS_SAMPLE_RATE).save().unwrap();
        let mut magic = valid.clone();
        magic[0] = 0;
        assert!(matches!(
            CueBank::load(&magic, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidMagic)
        ));
        let mut version = valid.clone();
        version[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert!(matches!(
            CueBank::load(&version, OPUS_SAMPLE_RATE),
            Err(CueBankError::UnsupportedVersion(2))
        ));
        let mut rate = valid;
        rate[8..12].copy_from_slice(&44_100u32.to_le_bytes());
        assert!(matches!(
            CueBank::load(&rate, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidSampleRate(44_100))
        ));
        assert!(matches!(
            CueBank::load(b"CUE", OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidHeader)
        ));
    }

    #[test]
    fn unsupported_header_fields_and_resource_limits_are_rejected() {
        let valid = CueBank::new(OPUS_SAMPLE_RATE).save().unwrap();
        let mut codec = valid.clone();
        codec[6] = 2;
        assert!(matches!(
            CueBank::load(&codec, OPUS_SAMPLE_RATE),
            Err(CueBankError::UnsupportedCodec(2))
        ));
        let mut channels = valid.clone();
        channels[7] = 2;
        assert!(matches!(
            CueBank::load(&channels, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidChannelCount(2))
        ));
        let mut large_index = valid;
        large_index[12..16].copy_from_slice(&((MAX_INDEX_SIZE_BYTES as u32) + 1).to_le_bytes());
        assert!(matches!(
            CueBank::load(&large_index, OPUS_SAMPLE_RATE),
            Err(CueBankError::ResourceLimit("JSON index size"))
        ));

        let mut too_many = serde_json::Map::new();
        for index in 0..=MAX_CUES {
            too_many.insert(
                format!("cue-{index}"),
                serde_json::json!({
                    "offset": 0,
                    "length": 1,
                    "sample_count": 1,
                    "anchor_sample": 0
                }),
            );
        }
        let too_many = serde_json::to_vec(&too_many).unwrap();
        assert!(matches!(
            CueBank::load(&file_with_index(&too_many, &[0]), OPUS_SAMPLE_RATE),
            Err(CueBankError::ResourceLimit("cue count"))
        ));

        let oversized_counts = serde_json::json!({
            "one": {"offset": 0, "length": 1, "sample_count": 16_777_217, "anchor_sample": 0},
            "two": {"offset": 1, "length": 1, "sample_count": 16_777_217, "anchor_sample": 0}
        });
        let oversized_counts = serde_json::to_vec(&oversized_counts).unwrap();
        assert!(matches!(
            CueBank::load(
                &file_with_index(&oversized_counts, &[0, 0]),
                OPUS_SAMPLE_RATE
            ),
            Err(CueBankError::ResourceLimit("total decoded PCM size"))
        ));
    }

    #[test]
    fn malformed_indexes_are_rejected() {
        let mut duplicate = CueBank::new(OPUS_SAMPLE_RATE).save().unwrap();
        let index = br#"{"a":{"offset":0,"length":1,"sample_count":1,"anchor_sample":0},"a":{"offset":1,"length":1,"sample_count":1,"anchor_sample":0}}"#;
        duplicate.truncate(HEADER_SIZE);
        duplicate[12..16].copy_from_slice(&(index.len() as u32).to_le_bytes());
        duplicate.extend_from_slice(index);
        duplicate.extend_from_slice(&[0, 0]);
        assert!(matches!(
            CueBank::load(&duplicate, OPUS_SAMPLE_RATE),
            Err(CueBankError::DuplicateCueName(_))
        ));

        let mut invalid_json = CueBank::new(OPUS_SAMPLE_RATE).save().unwrap();
        invalid_json[12..16].copy_from_slice(&1u32.to_le_bytes());
        invalid_json.truncate(HEADER_SIZE);
        invalid_json.push(b'{');
        assert!(matches!(
            CueBank::load(&invalid_json, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidIndex(_))
        ));
    }

    #[test]
    fn invalid_ranges_anchors_and_truncation_are_rejected() {
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        bank.insert("cue", cue(vec![0.1; 600], 20)).unwrap();
        let valid = bank.save().unwrap();
        let payload_at = index_start(&valid);

        let mut truncated = valid.clone();
        truncated.pop();
        assert!(CueBank::load(&truncated, OPUS_SAMPLE_RATE).is_err());

        let mut invalid_offset = valid.clone();
        let json = std::str::from_utf8(index_mut(&mut invalid_offset)).unwrap();
        let changed = json.replace("\"offset\":0", "\"offset\":18446744073709551615");
        let index_len = changed.len();
        invalid_offset.truncate(HEADER_SIZE);
        invalid_offset[12..16].copy_from_slice(&(index_len as u32).to_le_bytes());
        invalid_offset.extend_from_slice(changed.as_bytes());
        invalid_offset.extend_from_slice(&valid[payload_at..]);
        assert!(matches!(
            CueBank::load(&invalid_offset, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidOffset(_))
        ));

        let mut invalid_anchor = valid.clone();
        let json = std::str::from_utf8(index_mut(&mut invalid_anchor)).unwrap();
        let changed = json.replace("\"anchor_sample\":20", "\"anchor_sample\":600");
        let index_len = changed.len();
        invalid_anchor.truncate(HEADER_SIZE);
        invalid_anchor[12..16].copy_from_slice(&(index_len as u32).to_le_bytes());
        invalid_anchor.extend_from_slice(changed.as_bytes());
        invalid_anchor.extend_from_slice(&valid[payload_at..]);
        assert!(matches!(
            CueBank::load(&invalid_anchor, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidAnchor(_))
        ));

        let mut invalid_count = valid.clone();
        let json = std::str::from_utf8(index_mut(&mut invalid_count)).unwrap();
        let changed = json.replace("\"sample_count\":600", "\"sample_count\":601");
        let index_len = changed.len();
        invalid_count.truncate(HEADER_SIZE);
        invalid_count[12..16].copy_from_slice(&(index_len as u32).to_le_bytes());
        invalid_count.extend_from_slice(changed.as_bytes());
        invalid_count.extend_from_slice(&valid[payload_at..]);
        assert!(matches!(
            CueBank::load(&invalid_count, OPUS_SAMPLE_RATE),
            Err(CueBankError::InvalidDecodedSampleCount(_))
        ));

        let mut corrupted = valid.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x80;
        assert!(CueBank::load(&corrupted, OPUS_SAMPLE_RATE).is_err());
    }

    #[test]
    fn overlapping_audio_ranges_are_rejected() {
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        bank.insert("a", cue(vec![0.1; 600], 10)).unwrap();
        bank.insert("b", cue(vec![0.2; 600], 20)).unwrap();
        let valid = bank.save().unwrap();
        let payload_at = index_start(&valid);
        let mut index: serde_json::Value =
            serde_json::from_slice(&valid[HEADER_SIZE..payload_at]).unwrap();
        index["b"]["offset"] = serde_json::json!(0);
        let changed = serde_json::to_vec(&index).unwrap();
        assert!(matches!(
            CueBank::load(
                &file_with_index(&changed, &valid[payload_at..]),
                OPUS_SAMPLE_RATE
            ),
            Err(CueBankError::OverlappingPayloadEntries)
        ));
    }

    #[test]
    fn file_methods_round_trip() {
        let path =
            std::env::temp_dir().join(format!("samplerlib-cuebank-{}.cuebank", std::process::id()));
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        bank.insert("file", cue(vec![0.3; 1_003], 500)).unwrap();
        bank.save_to_file(&path).unwrap();
        let loaded = CueBank::load_from_file(&path, OPUS_SAMPLE_RATE).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(loaded.get("file").unwrap().samples.len(), 1_003);
        assert_eq!(loaded.get("file").unwrap().anchor_sample, 500);
    }

    #[test]
    fn invalid_input_cues_are_rejected() {
        let mut bank = CueBank::new(OPUS_SAMPLE_RATE);
        assert!(matches!(
            bank.insert("", cue(vec![0.1], 0)),
            Err(CueBankError::InvalidCueName)
        ));
        assert!(matches!(
            bank.insert("empty", cue(Vec::new(), 0)),
            Err(CueBankError::EmptyCueSamples)
        ));
        assert!(matches!(
            bank.insert("nan", cue(vec![f32::NAN], 0)),
            Err(CueBankError::NonFinitePcm)
        ));
        assert!(matches!(
            bank.insert("anchor", cue(vec![0.1], 1)),
            Err(CueBankError::InvalidAnchor(_))
        ));
        assert!(matches!(
            bank.insert("x".repeat(MAX_CUE_NAME_BYTES + 1), cue(vec![0.1], 0)),
            Err(CueBankError::InvalidCueName)
        ));
        assert!(matches!(
            CueBank::new(0).insert("rate", cue(vec![0.1], 0)),
            Err(CueBankError::UnsupportedTargetSampleRate(0))
        ));
    }
}
