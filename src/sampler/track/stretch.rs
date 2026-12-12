use super::{Track, TrackPosition, SOURCE_FRAME_SCALE};
use crate::sampler::control::MAX_TEMPO_RATIO;
use crate::sampler::{StereoBuffer, BUFFER_FRAMES};
use signalsmith_stretch::Stretch;

pub struct TrackStretch {
    stretch: Stretch,
    input: Vec<[f32; 2]>,
    preroll: Vec<[f32; 2]>,
    input_position: Option<TrackPosition>,
    input_remainder: f64,
    output: StereoBuffer,
    next_frame: usize,
}

impl TrackStretch {
    pub fn new(rate: u32) -> Self {
        let stretch = Stretch::preset_default(2, rate.max(1_000));
        let latency = stretch.input_latency() + stretch.output_latency();
        let output_latency = stretch.output_latency();
        let input_frames = (latency * 2)
            .max((output_latency.max(BUFFER_FRAMES) as f64 * MAX_TEMPO_RATIO).ceil() as usize);
        Self {
            stretch,
            input: vec![[0.0; 2]; input_frames],
            preroll: vec![[0.0; 2]; output_latency],
            input_position: None,
            input_remainder: 0.0,
            output: [[0.0; 2]; BUFFER_FRAMES],
            next_frame: BUFFER_FRAMES,
        }
    }

    pub fn invalidate(&mut self) {
        self.input_position = None;
        self.input_remainder = 0.0;
        self.next_frame = BUFFER_FRAMES;
    }

    pub fn next(
        &mut self,
        track: &Track,
        position: TrackPosition,
        denominator: u64,
        semitones: i8,
        playback_rate: f64,
    ) -> [f32; 2] {
        if self.next_frame == BUFFER_FRAMES {
            let input_position = self.input_position.unwrap_or_else(|| {
                self.prime(track, position, denominator, semitones, playback_rate)
            });
            let input_frames = self.input_frames(BUFFER_FRAMES, playback_rate);
            let input = &mut self.input[..input_frames];
            self.input_position = Some(read_input(input, track, input_position, denominator));
            self.stretch
                .process(input.as_flattened(), self.output.as_flattened_mut());
            self.next_frame = 0;
        }
        let frame = self.output[self.next_frame];
        self.next_frame += 1;
        frame
    }

    fn prime(
        &mut self,
        track: &Track,
        position: TrackPosition,
        denominator: u64,
        semitones: i8,
        playback_rate: f64,
    ) -> TrackPosition {
        self.stretch.reset();
        self.stretch
            .set_transpose_factor_semitones(f32::from(semitones), None);
        let lookahead = self.stretch.input_latency();
        let output_latency = self.stretch.output_latency();
        let seek_frames = (lookahead + output_latency) * 2;
        let step = u64::from(track.rate) * SOURCE_FRAME_SCALE;
        let seek_start = position.shifted(lookahead as i64 - seek_frames as i64, step, denominator);
        let seek = &mut self.input[..seek_frames];
        let after_seek = read_input(seek, track, seek_start, denominator);
        self.stretch.seek(seek.as_flattened(), playback_rate);
        let input_frames = self.input_frames(output_latency, playback_rate);
        let input = &mut self.input[..input_frames];
        let after_preroll = read_input(input, track, after_seek, denominator);
        self.stretch
            .process(input.as_flattened(), self.preroll.as_flattened_mut());
        after_preroll
    }

    fn input_frames(&mut self, output_frames: usize, playback_rate: f64) -> usize {
        let exact = output_frames as f64 * playback_rate + self.input_remainder;
        let frames = exact.round();
        self.input_remainder = exact - frames;
        frames as usize
    }
}

fn read_input(
    buffer: &mut [[f32; 2]],
    track: &Track,
    mut position: TrackPosition,
    denominator: u64,
) -> TrackPosition {
    let step = u64::from(track.rate) * SOURCE_FRAME_SCALE;
    for frame in buffer {
        *frame = track.sample_at(position, denominator).unwrap_or_default();
        position.advance(step, denominator);
    }
    position
}
