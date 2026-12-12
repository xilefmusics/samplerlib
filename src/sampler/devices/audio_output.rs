use super::audio_device_writer::{AudioDevicePlayback, AudioResampler};
#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
use super::default_output_device;
use super::AudioDevice;
use crate::sampler::{PlaybackError, StereoBuffer, BUFFER_FRAMES};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(all(feature = "wasm", target_arch = "wasm32"))]
use std::sync::mpsc;
#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
use std::thread::{self, JoinHandle};
#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
use std::time::{Duration, Instant};

pub const MAX_RENDER_AHEAD_BLOCKS: usize = 256;

pub struct RenderAhead(AtomicU64);

impl RenderAhead {
    pub fn new() -> Self {
        Self(AtomicU64::new(1))
    }

    pub fn blocks(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    pub fn set_blocks(&self, blocks: u64) -> u64 {
        self.0.swap(blocks, Ordering::AcqRel)
    }
}

struct OutputConfig {
    buffer_frames: cpal::FrameCount,
    render_rate: u32,
    render_ahead: Option<Arc<RenderAhead>>,
}

impl OutputConfig {
    fn queued_blocks(&self, output_rate: u32) -> Result<u64, cpal::Error> {
        if self.render_ahead.is_none() {
            return Ok(1);
        }
        let render_frames = (u64::from(self.buffer_frames) * u64::from(self.render_rate))
            .div_ceil(u64::from(output_rate));
        let blocks = (render_frames + 1).div_ceil(BUFFER_FRAMES as u64);
        if blocks > MAX_RENDER_AHEAD_BLOCKS as u64 {
            return Err(cpal::Error::with_message(
                cpal::ErrorKind::UnsupportedConfig,
                "output buffer exceeds the sampler's render queue capacity",
            ));
        }
        Ok(blocks)
    }

    fn set_queued_blocks(&self, blocks: u64) -> Option<u64> {
        self.render_ahead
            .as_ref()
            .map(|ahead| ahead.set_blocks(blocks))
    }
}

#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
enum OutputCommand {
    SetDevice(AudioDevice, u16, SyncSender<Result<(), String>>),
    Shutdown,
}

pub struct AudioOutputManager {
    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    commands: Sender<OutputCommand>,
    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    thread: Option<JoinHandle<()>>,
    #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
    playback: Option<AudioDevicePlayback>,
}

impl AudioOutputManager {
    pub fn start(
        device: AudioDevice,
        channel_start: u16,
        buffer_frames: cpal::FrameCount,
        render_rate: u32,
        render: Box<dyn FnMut(&mut StereoBuffer) + Send>,
        render_ahead: Option<Arc<RenderAhead>>,
    ) -> Result<Self, PlaybackError> {
        let writer =
            device.buffered_stereo_writer_at_channel_start(buffer_frames, channel_start)?;
        let output_rate = writer.output_sample_rate();
        let config = OutputConfig {
            buffer_frames,
            render_rate,
            render_ahead,
        };
        let queued_blocks = config.queued_blocks(output_rate)?;
        let resampler = Arc::new(Mutex::new(AudioResampler::new(
            render_rate,
            output_rate,
            render,
        )));
        let (errors, error_receiver) = mpsc::sync_channel(1);
        let playback = writer.prepare(Arc::clone(&resampler), error_callback(errors.clone(), 0))?;
        config.set_queued_blocks(queued_blocks);
        playback.play()?;
        #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
        {
            drop(error_receiver);
            return Ok(Self {
                playback: Some(playback),
            });
        }
        #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
        {
            let (commands, command_receiver) = mpsc::channel();
            let thread = thread::Builder::new()
                .name("samplerlib-audio-output".into())
                .spawn(move || {
                    output_loop(
                        playback,
                        config,
                        resampler,
                        errors,
                        error_receiver,
                        command_receiver,
                    )
                })?;
            Ok(Self {
                commands,
                thread: Some(thread),
            })
        }
    }

    pub fn set_device(&self, device: &AudioDevice) -> io::Result<()> {
        self.set_output_route(device, 0)
    }

    pub fn set_output_route(&self, device: &AudioDevice, channel_start: u16) -> io::Result<()> {
        #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
        {
            let _ = (device, channel_start);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "switching audio devices is unavailable in WebAssembly",
            ))
        }
        #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
        {
            let (response, result) = mpsc::sync_channel(1);
            self.commands
                .send(OutputCommand::SetDevice(
                    device.clone(),
                    channel_start,
                    response,
                ))
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "audio output has stopped")
                })?;
            result
                .recv()
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "audio output has stopped"))?
                .map_err(io::Error::other)
        }
    }
}

impl Drop for AudioOutputManager {
    fn drop(&mut self) {
        #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
        {
            let _ = self.commands.send(OutputCommand::Shutdown);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
        #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
        {
            drop(self.playback.take());
        }
    }
}

#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
fn output_loop(
    playback: AudioDevicePlayback,
    config: OutputConfig,
    resampler: Arc<Mutex<AudioResampler>>,
    errors: SyncSender<(u64, cpal::Error)>,
    error_receiver: Receiver<(u64, cpal::Error)>,
    commands: Receiver<OutputCommand>,
) {
    let mut active = Some(playback);
    let mut generation = 0;
    let mut retry_at = Instant::now() + Duration::from_secs(1);
    loop {
        match commands.recv_timeout(Duration::from_millis(100)) {
            Ok(OutputCommand::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(OutputCommand::SetDevice(device, channel_start, response)) => {
                let result = switch_output(
                    &mut active,
                    &device,
                    channel_start,
                    &config,
                    &resampler,
                    &errors,
                    &mut generation,
                )
                .map_err(|error| error.to_string());
                let _ = response.send(result);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        match error_receiver.try_recv() {
            Ok((failed_generation, _)) if failed_generation == generation => {
                active.take();
                generation = generation.wrapping_add(1);
                retry_at = Instant::now();
            }
            Ok(_) | Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
        }

        if active.is_none() && Instant::now() >= retry_at {
            if let Some(default) = default_output_device() {
                if switch_output(
                    &mut active,
                    &default,
                    0,
                    &config,
                    &resampler,
                    &errors,
                    &mut generation,
                )
                .is_err()
                {
                    retry_at = Instant::now() + Duration::from_secs(1);
                }
            } else {
                retry_at = Instant::now() + Duration::from_secs(1);
            }
        }
    }
}

#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
fn switch_output(
    active: &mut Option<AudioDevicePlayback>,
    device: &AudioDevice,
    channel_start: u16,
    config: &OutputConfig,
    resampler: &Arc<Mutex<AudioResampler>>,
    errors: &SyncSender<(u64, cpal::Error)>,
    generation: &mut u64,
) -> Result<(), cpal::Error> {
    let writer =
        device.buffered_stereo_writer_at_channel_start(config.buffer_frames, channel_start)?;
    let output_rate = writer.output_sample_rate();
    let queued_blocks = config.queued_blocks(output_rate)?;
    let next_generation = generation.wrapping_add(1);
    let playback = writer.prepare(
        Arc::clone(resampler),
        error_callback(errors.clone(), next_generation),
    )?;

    if let Some(current) = active.as_ref() {
        current.pause()?;
    }
    let previous_rate = {
        let mut resampler = resampler.lock().unwrap();
        resampler.set_output_rate(output_rate)
    };
    let previous_blocks = config.set_queued_blocks(queued_blocks);
    if let Err(error) = playback.play() {
        resampler.lock().unwrap().set_output_rate(previous_rate);
        if let Some(blocks) = previous_blocks {
            config.set_queued_blocks(blocks);
        }
        if let Some(current) = active.as_ref() {
            let _ = current.play();
        }
        return Err(error);
    }
    drop(active.replace(playback));
    *generation = next_generation;
    Ok(())
}

#[cfg(all(feature = "wasm", target_arch = "wasm32"))]
fn error_callback(
    _errors: mpsc::SyncSender<(u64, cpal::Error)>,
    _generation: u64,
) -> impl FnMut(cpal::Error) + Send + 'static {
    |_| {}
}

#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
fn error_callback(
    errors: SyncSender<(u64, cpal::Error)>,
    generation: u64,
) -> impl FnMut(cpal::Error) + Send + 'static {
    move |error| {
        if !matches!(
            error.kind(),
            cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied
        ) {
            let _ = errors.try_send((generation, error));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_render_blocks_for_the_resampler_at_either_device_rate() {
        let config = OutputConfig {
            buffer_frames: 4096,
            render_rate: 48_000,
            render_ahead: Some(Arc::new(RenderAhead::new())),
        };
        assert_eq!(config.queued_blocks(48_000).unwrap(), 33);
        assert_eq!(config.queued_blocks(44_100).unwrap(), 35);
    }
}
