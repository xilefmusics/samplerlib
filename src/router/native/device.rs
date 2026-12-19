use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize};
use std::hash::{DefaultHasher, Hash, Hasher};

fn id(device: &cpal::Device) -> Option<InterfaceId> {
    let mut hash = DefaultHasher::new();
    device.id().ok()?.hash(&mut hash);
    Some(InterfaceId(hash.finish()))
}

fn configs(
    device: &cpal::Device,
) -> Result<impl Iterator<Item = cpal::SupportedStreamConfig>, cpal::Error> {
    Ok(device
        .supported_output_configs()?
        .filter(|range| range.channels() != 0 && !range.sample_format().is_dsd())
        .filter_map(|range| range.try_with_sample_rate(SAMPLE_RATE)))
}

pub fn interfaces() -> Result<Vec<AudioInterface>, OutputError> {
    let host = cpal::default_host();
    let default = host.default_output_device().as_ref().and_then(id);
    let mut interfaces = Vec::new();
    for device in host
        .devices()
        .map_err(|error| OutputError::Backend(error.to_string()))?
    {
        let (Some(id), Ok(configs)) = (id(&device), configs(&device)) else {
            continue;
        };
        let mut channel_counts: Vec<_> = configs.map(|config| config.channels()).collect();
        channel_counts.sort_unstable();
        channel_counts.dedup();
        if !channel_counts.is_empty() {
            interfaces.push(AudioInterface {
                id,
                name: device.to_string(),
                is_default: Some(id) == default,
                channel_counts,
            });
        }
    }
    Ok(interfaces)
}

fn buffer_size(supported: &SupportedBufferSize, preferred: Option<NonZeroU32>) -> BufferSize {
    match (supported, preferred) {
        (SupportedBufferSize::Range { min, max }, Some(frames)) if *max > 0 && min <= max => {
            BufferSize::Fixed(frames.get().clamp(*min, *max))
        }
        (_, Some(frames)) => BufferSize::Fixed(frames.get()),
        _ => BufferSize::Default,
    }
}

pub fn open<S: AudioSource + 'static>(
    target: &OutputTarget,
    callback: Callback<S>,
) -> Result<(cpal::Stream, Option<NonZeroU32>), OutputError> {
    let interface = target.interface;
    let device = cpal::default_host()
        .devices()
        .map_err(|error| OutputError::Backend(error.to_string()))?
        .find(|device| id(device) == Some(interface))
        .ok_or(OutputError::Unavailable(interface))?;
    let error = |error: cpal::Error| match error.kind() {
        cpal::ErrorKind::DeviceNotAvailable => OutputError::Unavailable(interface),
        cpal::ErrorKind::UnsupportedConfig | cpal::ErrorKind::InvalidInput => {
            OutputError::UnsupportedConfiguration(interface)
        }
        _ => OutputError::Backend(error.to_string()),
    };
    let supported = configs(&device)
        .map_err(error)?
        .filter(|config| config.channels() == target.routing.channels())
        .min_by_key(|config| {
            let format = config.sample_format();
            (
                format != SampleFormat::F32,
                !format.is_float(),
                std::cmp::Reverse(format.bits_per_sample()),
            )
        })
        .ok_or(OutputError::UnsupportedConfiguration(interface))?;
    let mut config = supported.config();
    config.buffer_size = buffer_size(supported.buffer_size(), target.preferred_buffer_frames);
    let build = |config| {
        let stream = build_stream(
            &device,
            config,
            supported.sample_format(),
            Callback {
                signal: callback.signal.clone(),
                mixer: callback.mixer.clone(),
            },
        )?;
        stream.play()?;
        Ok::<_, cpal::Error>(stream)
    };
    let stream = match build(config) {
        Err(_) if config.buffer_size != BufferSize::Default => {
            config.buffer_size = BufferSize::Default;
            build(config)
        }
        result => result,
    }
    .map_err(error)?;
    let frames = stream.buffer_size().ok().and_then(NonZeroU32::new);
    Ok((stream, frames))
}

fn build_stream<S: AudioSource + 'static>(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    callback: Callback<S>,
) -> Result<cpal::Stream, cpal::Error> {
    let signal = callback.signal.clone();
    let on_error = move |error: cpal::Error| match error.kind() {
        cpal::ErrorKind::Xrun => signal.underrun(),
        cpal::ErrorKind::RealtimeDenied | cpal::ErrorKind::DeviceChanged => (),
        _ => signal.disconnect(),
    };
    if format == SampleFormat::F32 {
        return device.build_output_stream(
            config,
            move |buffer: &mut [f32], _| callback.write(buffer),
            on_error,
            None,
        );
    }
    macro_rules! converted {
        ($sample:ty) => {{
            let mut scratch = vec![0.; render::BLOCK_FRAMES * usize::from(config.channels)];
            device.build_output_stream(
                config,
                move |buffer: &mut [$sample], _| {
                    write_converted(&callback, &mut scratch, buffer);
                },
                on_error,
                None,
            )
        }};
    }
    match format {
        SampleFormat::I8 => converted!(i8),
        SampleFormat::I16 => converted!(i16),
        SampleFormat::I24 => converted!(cpal::I24),
        SampleFormat::I32 => converted!(i32),
        SampleFormat::I64 => converted!(i64),
        SampleFormat::U8 => converted!(u8),
        SampleFormat::U16 => converted!(u16),
        SampleFormat::U24 => converted!(cpal::U24),
        SampleFormat::U32 => converted!(u32),
        SampleFormat::U64 => converted!(u64),
        SampleFormat::F64 => converted!(f64),
        _ => Err(cpal::Error::new(cpal::ErrorKind::UnsupportedConfig)),
    }
}

fn write_converted<S: AudioSource, T: SizedSample + FromSample<f32>>(
    callback: &Callback<S>,
    scratch: &mut [f32],
    output: &mut [T],
) {
    if !callback.signal.is_active() {
        output.fill(T::EQUILIBRIUM);
        return;
    }
    for chunk in output.chunks_mut(scratch.len()) {
        let samples = &mut scratch[..chunk.len()];
        callback.write(samples);
        for (out, sample) in chunk.iter_mut().zip(samples) {
            *out = if T::FORMAT.is_float() {
                T::from_sample(*sample)
            } else {
                T::from_sample(sample.clamp(-1., 1. - f32::EPSILON / 2.))
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_frames_respect_the_supported_range() {
        let range = SupportedBufferSize::Range { min: 64, max: 256 };
        assert_eq!(buffer_size(&range, None), BufferSize::Default);
        assert_eq!(
            buffer_size(&range, NonZeroU32::new(32)),
            BufferSize::Fixed(64)
        );
        assert_eq!(
            buffer_size(&range, NonZeroU32::new(128)),
            BufferSize::Fixed(128)
        );
        assert_eq!(
            buffer_size(&range, NonZeroU32::new(512)),
            BufferSize::Fixed(256)
        );
    }

    #[test]
    fn integer_conversion_saturates_and_unsigned_standby_is_silent() {
        struct Tone;
        impl AudioSource for Tone {
            fn render(&mut self, block: AudioBlock<'_>) {
                for bus in block.into_slices() {
                    bus.fill([-0.5, 0.5]);
                }
            }
        }

        let callback = Callback {
            signal: Arc::new(Signal::new(mpsc::sync_channel(1).0)),
            mixer: Arc::new(Mixer::new(Tone)),
        };
        let mut scratch = [0.; 4];
        let mut output = [0u16; 6];
        write_converted(&callback, &mut scratch, &mut output);
        assert_eq!(output, [32768; 6]);
        callback
            .mixer
            .switch(None, Some((&callback.signal, &Routing::stereo())));
        write_converted(&callback, &mut scratch, &mut output);
        assert_eq!(output, [0, 65535, 0, 65535, 0, 65535]);
        let mut floats = [0f64; 2];
        write_converted(&callback, &mut scratch, &mut floats);
        assert_eq!(floats, [-2., 2.]);
    }
}
