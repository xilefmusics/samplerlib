use crate::sampler::{BufferedStereoWriter, PlaybackError, StereoBuffer, BUFFER_FRAMES};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{
    BufferSize, Error, ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig,
    SupportedStreamConfig, SupportedStreamConfigRange,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const MAX_SAMPLE: f32 = 1.0 - f32::EPSILON / 2.0;

pub struct AudioDeviceWriter {
    device: cpal::Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    channel_start: usize,
}

pub struct AudioDevicePlayback {
    stream: cpal::Stream,
}

impl AudioDevicePlayback {
    pub fn play(&self) -> Result<(), Error> {
        self.stream.play()
    }

    pub fn pause(&self) -> Result<(), Error> {
        self.stream.pause()
    }
}

impl AudioDeviceWriter {
    pub fn new(
        device: cpal::Device,
        channel_start: u16,
        buffer_frames: cpal::FrameCount,
    ) -> Result<Self, Error> {
        if buffer_frames == 0 {
            return Err(Error::with_message(
                ErrorKind::InvalidInput,
                "buffer size must be at least one frame",
            ));
        }
        let required_channels = channel_start.checked_add(2).ok_or_else(|| {
            Error::with_message(ErrorKind::InvalidInput, "invalid output channel pair")
        })?;
        let output = select_output_config(device.supported_output_configs()?, required_channels)
            .ok_or_else(|| {
                Error::with_message(
                    ErrorKind::UnsupportedConfig,
                    "audio device does not support the selected stereo channel pair",
                )
            })?;
        if let cpal::SupportedBufferSize::Range { min, max } = *output.buffer_size() {
            if !(min..=max).contains(&buffer_frames) {
                return Err(Error::with_message(
                    ErrorKind::UnsupportedConfig,
                    format!(
                        "device supports {min}–{max} frames per buffer, requested {buffer_frames}"
                    ),
                ));
            }
        }
        let mut config = output.config();
        config.buffer_size = BufferSize::Fixed(buffer_frames);
        Ok(Self {
            device,
            config,
            sample_format: output.sample_format(),
            channel_start: usize::from(channel_start),
        })
    }

    pub fn output_sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    pub fn prepare(
        self,
        resampler: Arc<Mutex<AudioResampler>>,
        on_error: impl FnMut(Error) + Send + 'static,
    ) -> Result<AudioDevicePlayback, Error> {
        let stream = match self.sample_format {
            SampleFormat::I8 => self.build_stream::<i8>(resampler, on_error),
            SampleFormat::I16 => self.build_stream::<i16>(resampler, on_error),
            SampleFormat::I24 => self.build_stream::<cpal::I24>(resampler, on_error),
            SampleFormat::I32 => self.build_stream::<i32>(resampler, on_error),
            SampleFormat::I64 => self.build_stream::<i64>(resampler, on_error),
            SampleFormat::U8 => self.build_stream::<u8>(resampler, on_error),
            SampleFormat::U16 => self.build_stream::<u16>(resampler, on_error),
            SampleFormat::U24 => self.build_stream::<cpal::U24>(resampler, on_error),
            SampleFormat::U32 => self.build_stream::<u32>(resampler, on_error),
            SampleFormat::U64 => self.build_stream::<u64>(resampler, on_error),
            SampleFormat::F32 => self.build_stream::<f32>(resampler, on_error),
            SampleFormat::F64 => self.build_stream::<f64>(resampler, on_error),
            format => Err(Error::with_message(
                ErrorKind::UnsupportedConfig,
                format!("unsupported output sample format {format}"),
            )),
        }?;
        if let BufferSize::Fixed(requested) = self.config.buffer_size {
            let frames = stream.buffer_size()?;
            if frames != requested {
                return Err(Error::with_message(
                    ErrorKind::UnsupportedConfig,
                    format!("device negotiated {frames} frames per buffer, requested {requested}"),
                ));
            }
        }
        Ok(AudioDevicePlayback { stream })
    }

    fn build_stream<T: SizedSample + FromSample<f32>>(
        &self,
        resampler: Arc<Mutex<AudioResampler>>,
        on_error: impl FnMut(Error) + Send + 'static,
    ) -> Result<cpal::Stream, Error> {
        let channels = usize::from(self.config.channels);
        let channel_start = self.channel_start;
        let mut output = StereoOutput::new(resampler);
        self.device.build_output_stream(
            self.config,
            move |buffer: &mut [T], _| output.write(buffer, channels, channel_start),
            on_error,
            None,
        )
    }
}

fn select_output_config(
    configs: impl IntoIterator<Item = SupportedStreamConfigRange>,
    required_channels: u16,
) -> Option<SupportedStreamConfig> {
    let (config, _) = configs
        .into_iter()
        .filter(|config| config.channels() >= required_channels)
        .filter_map(|config| {
            let format_rank = match config.sample_format() {
                SampleFormat::F32 => 0,
                SampleFormat::I16 => 1,
                SampleFormat::U16 => 2,
                SampleFormat::I8 => 3,
                SampleFormat::I24 => 4,
                SampleFormat::I32 => 5,
                SampleFormat::I64 => 6,
                SampleFormat::U8 => 7,
                SampleFormat::U24 => 8,
                SampleFormat::U32 => 9,
                SampleFormat::U64 => 10,
                SampleFormat::F64 => 11,
                _ => return None,
            };
            Some((config, format_rank))
        })
        .min_by(|(left, left_rank), (right, right_rank)| {
            (left.channels(), left_rank)
                .cmp(&(right.channels(), right_rank))
                .then_with(|| right.cmp_default_heuristics(left))
        })?;
    Some(
        config
            .try_with_standard_sample_rate()
            .unwrap_or_else(|| config.with_max_sample_rate()),
    )
}

impl BufferedStereoWriter for AudioDeviceWriter {
    type Playback = AudioDevicePlayback;

    fn sample_rate(&self) -> u32 {
        self.output_sample_rate()
    }

    fn start(
        self,
        render: impl FnMut(&mut StereoBuffer) + Send + 'static,
    ) -> Result<Self::Playback, PlaybackError> {
        let rate = self.output_sample_rate();
        let resampler = Arc::new(Mutex::new(AudioResampler::new(
            rate,
            rate,
            Box::new(render),
        )));
        let playback = self.prepare(resampler, |_| {})?;
        playback.play()?;
        Ok(playback)
    }
}

pub struct AudioResampler {
    render: Box<dyn FnMut(&mut StereoBuffer) + Send>,
    source_rate: f64,
    output_rate: f64,
    source: VecDeque<[f32; 2]>,
    position: f64,
}

impl AudioResampler {
    pub fn new(
        source_rate: u32,
        output_rate: u32,
        render: Box<dyn FnMut(&mut StereoBuffer) + Send>,
    ) -> Self {
        Self {
            render,
            source_rate: f64::from(source_rate),
            output_rate: f64::from(output_rate),
            source: VecDeque::with_capacity(BUFFER_FRAMES * 4),
            position: 0.0,
        }
    }

    pub fn set_output_rate(&mut self, output_rate: u32) -> u32 {
        let previous_rate = self.output_rate as u32;
        self.output_rate = f64::from(output_rate);
        previous_rate
    }

    fn next_sample(&mut self) -> [f32; 2] {
        let left_index = self.position.floor() as usize;
        while self.source.len() <= left_index + 1 {
            let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
            (self.render)(&mut buffer);
            self.source.extend(buffer);
        }
        let fraction = (self.position - left_index as f64) as f32;
        let left = self.source[left_index];
        let right = self.source[left_index + 1];
        let sample = std::array::from_fn(|channel| {
            left[channel] + (right[channel] - left[channel]) * fraction
        });
        self.position += self.source_rate / self.output_rate;
        let consumed = (self.position.floor() as usize).min(self.source.len() - 1);
        for _ in 0..consumed {
            self.source.pop_front();
        }
        self.position -= consumed as f64;
        sample
    }
}

struct StereoOutput {
    resampler: Arc<Mutex<AudioResampler>>,
}

impl StereoOutput {
    fn new(resampler: Arc<Mutex<AudioResampler>>) -> Self {
        Self { resampler }
    }

    fn write<T: SizedSample + FromSample<f32>>(
        &mut self,
        output: &mut [T],
        channels: usize,
        channel_start: usize,
    ) {
        let mut resampler = self.resampler.lock().unwrap();
        let mut frames = output.chunks_exact_mut(channels);
        for frame in &mut frames {
            frame.fill(T::EQUILIBRIUM);
            let [left, right] = resampler.next_sample();
            frame[channel_start] = output_sample(left);
            frame[channel_start + 1] = output_sample(right);
        }
        frames.into_remainder().fill(T::EQUILIBRIUM);
    }
}

fn output_sample<T: FromSample<f32>>(sample: f32) -> T {
    T::from_sample_(sample.clamp(-1.0, MAX_SAMPLE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn prefers_standard_output_rates_for_the_requested_channel_pair() {
        let stereo = [5_512, 96_000, 44_100, 48_000].map(|rate| {
            SupportedStreamConfigRange::new(
                2,
                rate,
                rate,
                cpal::SupportedBufferSize::Unknown,
                SampleFormat::F32,
            )
        });
        for (configs, expected) in [
            (&stereo[..], 48_000),
            (&stereo[..3], 44_100),
            (&stereo[..2], 96_000),
        ] {
            let chosen = select_output_config(configs.iter().copied(), 2).unwrap();
            assert_eq!(chosen.sample_rate(), expected);
        }
    }

    #[test]
    fn carries_frames_between_callbacks_and_routes_stereo() {
        let frame_index = Arc::new(AtomicUsize::new(0));
        let render_index = Arc::clone(&frame_index);
        let resampler = Arc::new(Mutex::new(AudioResampler::new(
            48_000,
            48_000,
            Box::new(move |buffer: &mut StereoBuffer| {
                for frame in buffer {
                    let index = render_index.fetch_add(1, Ordering::Relaxed);
                    *frame = [index as f32 / 1024.0, -0.25];
                }
            }),
        )));
        let mut output = StereoOutput::new(resampler);

        let mut short = [0.0_f32; 57 * 3];
        output.write(&mut short, 3, 0);
        assert_eq!(&short[168..], &[56.0 / 1024.0, -0.25, 0.0]);

        let mut long = [0.0_f32; 257 * 3];
        output.write(&mut long, 3, 0);
        assert_eq!(&long[..3], &[57.0 / 1024.0, -0.25, 0.0]);
        assert_eq!(&long[210..213], &[127.0 / 1024.0, -0.25, 0.0]);
        assert_eq!(&long[213..216], &[128.0 / 1024.0, -0.25, 0.0]);
        assert_eq!(&long[768..], &[313.0 / 1024.0, -0.25, 0.0]);
        assert_eq!(frame_index.load(Ordering::Relaxed), 384);
    }
}
