use cpal::traits::HostTrait;

mod audio_device;
mod audio_device_writer;
mod audio_output;
pub use audio_device::AudioDevice;
pub use audio_device_writer::AudioDeviceWriter;
pub use audio_output::{AudioOutputManager, RenderAhead, MAX_RENDER_AHEAD_BLOCKS};

pub fn default_output_device() -> Option<AudioDevice> {
    cpal::default_host()
        .default_output_device()
        .map(|device| AudioDevice { device })
}

pub fn list_audio_devices() -> Result<Vec<AudioDevice>, cpal::Error> {
    Ok(cpal::default_host()
        .devices()?
        .map(|device| AudioDevice { device })
        .collect())
}
