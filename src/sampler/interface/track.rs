use super::{Bpm, Key, Meter, StereoFrame, Uuid};

#[derive(Debug, Clone, PartialEq)]
pub struct Track<'a> {
    pub id: Uuid,
    pub bpm: Bpm,
    pub key: Key,
    pub meter: Meter,
    pub offset_frames_till_first_beat: i64,
    pub offset_beats_till_first_bar: i64,
    pub samples: &'a [StereoFrame],
}

impl Default for Track<'_> {
    fn default() -> Self {
        Self {
            id: Uuid::nil(),
            bpm: Bpm::default(),
            key: Key::default(),
            meter: Meter::FourFour,
            offset_frames_till_first_beat: 0,
            offset_beats_till_first_bar: 0,
            samples: &[],
        }
    }
}

impl Track<'_> {
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn duration(&self, sample_rate: u32) -> f64 {
        self.len() as f64 / sample_rate as f64
    }

    pub fn seconds_per_beat(&self) -> f64 {
        self.bpm.seconds_per_beat()
    }

    pub fn seconds_per_bar(&self) -> f64 {
        self.seconds_per_beat() * self.meter.beats_per_bar() as f64
    }

    pub fn frames_per_beat(&self, sample_rate: u32) -> f64 {
        self.seconds_per_beat() * sample_rate as f64
    }

    pub fn frames_per_bar(&self, sample_rate: u32) -> f64 {
        self.seconds_per_bar() * sample_rate as f64
    }

    pub fn first_beat_frame(&self) -> i64 {
        self.offset_frames_till_first_beat
    }

    pub fn first_bar_frame(&self, sample_rate: u32) -> i64 {
        self.beat_to_frame(self.offset_beats_till_first_bar, sample_rate)
    }

    pub fn beat_to_frame(&self, beat: i64, sample_rate: u32) -> i64 {
        (self.offset_frames_till_first_beat as f64
            + beat as f64 * self.frames_per_beat(sample_rate))
        .round() as i64
    }

    pub fn bar_to_frame(&self, bar: i64, sample_rate: u32) -> i64 {
        self.beat_to_frame(
            self.offset_beats_till_first_bar + bar * self.meter.beats_per_bar() as i64,
            sample_rate,
        )
    }

    pub fn frame_to_beat(&self, frame: i64, sample_rate: u32) -> f64 {
        (frame as f64 - self.offset_frames_till_first_beat as f64)
            / self.frames_per_beat(sample_rate)
    }

    pub fn frame_to_bar(&self, frame: i64, sample_rate: u32) -> f64 {
        (self.frame_to_beat(frame, sample_rate) - self.offset_beats_till_first_bar as f64)
            / self.meter.beats_per_bar() as f64
    }

    pub fn transpose_semitones(&self, target_key: Key) -> i8 {
        let delta = target_key.to_int() as i8 - self.key.to_int() as i8;

        (delta + 6).rem_euclid(12) - 6
    }

    pub fn is_valid(&self) -> bool {
        !self.id.is_nil() && !self.is_empty()
    }
}
