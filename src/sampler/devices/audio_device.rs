use super::AudioDeviceWriter;
use cpal::traits::DeviceTrait;

#[derive(Clone)]
pub struct AudioDevice {
    pub device: cpal::Device,
}

impl AudioDevice {
    pub fn id(&self) -> Result<String, cpal::Error> {
        self.device.id().map(|id| id.to_string())
    }

    pub fn name(&self) -> String {
        self.device.to_string()
    }

    pub fn input_channel_count(&self) -> Result<cpal::ChannelCount, cpal::Error> {
        Ok(self.device.default_input_config()?.channels())
    }

    pub fn output_channel_count(&self) -> Result<cpal::ChannelCount, cpal::Error> {
        Ok(self.device.default_output_config()?.channels())
    }

    pub fn buffered_stereo_writer_at_channel_start(
        &self,
        buffer_frames: cpal::FrameCount,
        channel_start: u16,
    ) -> Result<AudioDeviceWriter, cpal::Error> {
        AudioDeviceWriter::new(self.device.clone(), channel_start, buffer_frames)
    }
}
