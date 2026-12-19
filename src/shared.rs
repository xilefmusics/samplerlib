use std::fmt;

pub const SAMPLE_RATE: u32 = 48_000;

pub type StereoFrame = [f32; 2];

pub trait AudioSource: Send {
    fn render(&mut self, block: AudioBlock<'_>);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bus {
    Click,
    Guide,
    Track,
    Pad,
}

impl Bus {
    pub const ALL: [Self; 4] = [Self::Click, Self::Guide, Self::Track, Self::Pad];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioBlockLengthMismatch;

impl fmt::Display for AudioBlockLengthMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Audio block output slices must have the same number of frames")
    }
}

impl std::error::Error for AudioBlockLengthMismatch {}

#[derive(Debug)]
pub struct AudioBlock<'a> {
    click: &'a mut [StereoFrame],
    guide: &'a mut [StereoFrame],
    track: &'a mut [StereoFrame],
    pad: &'a mut [StereoFrame],
}

impl<'a> AudioBlock<'a> {
    pub fn new(
        click: &'a mut [StereoFrame],
        guide: &'a mut [StereoFrame],
        track: &'a mut [StereoFrame],
        pad: &'a mut [StereoFrame],
    ) -> Result<Self, AudioBlockLengthMismatch> {
        let frames = click.len();
        if guide.len() != frames || track.len() != frames || pad.len() != frames {
            return Err(AudioBlockLengthMismatch);
        }

        Ok(Self {
            click,
            guide,
            track,
            pad,
        })
    }

    pub fn into_slices(self) -> [&'a mut [StereoFrame]; 4] {
        [self.click, self.guide, self.track, self.pad]
    }
}
