use super::{Key, StereoFrame, Uuid};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopCrossfade {
    #[default]
    EqualPower,
    Linear,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pad<'a> {
    pub id: Uuid,
    pub key: Key,
    pub loop_crossfade_frames: usize,
    pub crossfade: LoopCrossfade,
    pub gain_db: f32,
    pub samples: &'a [StereoFrame],
}

impl Default for Pad<'_> {
    fn default() -> Self {
        Self {
            id: Uuid::nil(),
            key: Key::default(),
            loop_crossfade_frames: 0,
            crossfade: LoopCrossfade::EqualPower,
            gain_db: 0.0,
            samples: &[],
        }
    }
}

impl Pad<'_> {
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn duration(&self, sample_rate: u32) -> f64 {
        self.len() as f64 / sample_rate as f64
    }

    pub fn gain_linear(&self) -> f32 {
        10.0_f32.powf(self.gain_db / 20.0)
    }

    pub fn crossfade_seconds(&self, sample_rate: u32) -> f64 {
        self.loop_crossfade_frames as f64 / sample_rate as f64
    }

    pub fn set_crossfade_seconds(&mut self, seconds: f64, sample_rate: u32) {
        self.loop_crossfade_frames = (seconds.max(0.0) * sample_rate as f64).round() as usize;
    }

    pub fn has_crossfade(&self) -> bool {
        self.loop_crossfade_frames > 0
    }

    pub fn transpose_semitones(&self, target_key: Key) -> i8 {
        let delta = target_key.to_int() as i8 - self.key.to_int() as i8;

        (delta + 6).rem_euclid(12) - 6
    }

    pub fn is_valid(&self) -> bool {
        !self.id.is_nil()
            && !self.is_empty()
            && self.gain_db.is_finite()
            && self.gain_linear().is_finite()
            && self.loop_crossfade_frames <= self.len() / 2
    }
}
