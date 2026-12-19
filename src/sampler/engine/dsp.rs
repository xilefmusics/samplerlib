pub mod eq;

#[cfg(test)]
mod tests;

use super::{LoopCrossfade, Pad, StereoFrame};
use std::f64::consts::PI;

impl Pad<'_> {
    fn frame(&self, index: usize) -> StereoFrame {
        let tail = self.samples[index];
        let Some(offset) = index.checked_sub(self.len() - self.loop_crossfade_frames) else {
            return tail;
        };
        let t = offset as f32 / self.loop_crossfade_frames as f32;
        let (head_gain, tail_gain) = match self.crossfade {
            LoopCrossfade::Linear => (t, 1.0 - t),
            LoopCrossfade::EqualPower => (t * std::f32::consts::FRAC_PI_2).sin_cos(),
        };
        std::array::from_fn(|i| tail[i] * tail_gain + self.samples[offset][i] * head_gain)
    }
}

const TAPS: usize = 64;
const FIRST_TAP: i64 = 1 - TAPS as i64 / 2;

#[derive(Default)]
pub struct Cursor {
    position: f64,
    wrapped: bool,
}

#[derive(Clone, Copy)]
pub struct Ramp {
    start: f32,
    pub target: f32,
    elapsed: u64,
    duration: u64,
}

impl Ramp {
    pub fn new(value: f32) -> Self {
        Self {
            start: value,
            target: value,
            elapsed: 0,
            duration: 0,
        }
    }

    pub fn value(self) -> f32 {
        if self.elapsed == self.duration {
            return self.target;
        }
        let t = self.elapsed as f32 / self.duration as f32;
        let amount = t * t * (3.0 - 2.0 * t);
        self.start + (self.target - self.start) * amount
    }

    pub fn retarget(&mut self, target: f32, duration: u64) {
        let start = self.value();
        *self = Self {
            start,
            target,
            elapsed: 0,
            duration,
        };
    }

    pub fn advance(&mut self) {
        if self.elapsed < self.duration {
            self.elapsed += 1;
        }
    }

    pub fn remaining(self) -> u64 {
        self.duration - self.elapsed
    }
}

impl Cursor {
    pub fn linear(&self, sample: &Pad<'_>) -> [f32; 2] {
        let base = self.position as i64;
        let fraction = (self.position - base as f64) as f32;
        let a = self.tap(sample, base);
        let b = self.tap(sample, base + 1);
        std::array::from_fn(|channel| a[channel] + (b[channel] - a[channel]) * fraction)
    }

    fn tap(&self, sample: &Pad<'_>, frame: i64) -> [f32; 2] {
        let end = sample.len() as i64;
        let repeat = sample.loop_crossfade_frames as i64;
        let frame = if frame >= end || (self.wrapped && frame < repeat) {
            repeat + (frame - repeat).rem_euclid(end - repeat)
        } else {
            frame.max(0)
        };
        sample.frame(frame as usize)
    }

    pub fn advance(&mut self, sample: &Pad<'_>, increment: f64) {
        self.position += increment;
        let end = sample.len() as f64;
        if self.position >= end {
            let repeat = sample.loop_crossfade_frames as f64;
            self.position = repeat + (self.position - end) % (end - repeat);
            self.wrapped = true;
        }
    }
}

pub struct Kernel {
    coefficients: Vec<[f32; TAPS]>,
    pub peak_bound: f64,
}

impl Kernel {
    pub fn new(cutoff: f64, phases: usize) -> Self {
        let mut coefficients = Vec::with_capacity(phases + 1);
        let mut peak_bound = 1.0_f64;
        for phase in 0..=phases {
            let fraction = phase as f64 / phases as f64;
            let weights: [f64; TAPS] = std::array::from_fn(|tap| {
                let position = (FIRST_TAP + tap as i64) as f64 - fraction;
                let angle = PI * position / (TAPS as f64 / 2.0);
                let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
                let x = PI * position * cutoff;
                let sinc = if x == 0.0 { 1.0 } else { x.sin() / x };
                cutoff * sinc * window
            });
            let sum: f64 = weights.iter().sum();
            let weights = weights.map(|weight| (weight / sum) as f32);
            peak_bound = peak_bound.max(weights.iter().map(|weight| f64::from(weight.abs())).sum());
            coefficients.push(weights);
        }
        Self {
            coefficients,
            peak_bound,
        }
    }

    pub fn read(&self, sample: &Pad<'_>, cursor: &Cursor) -> [f32; 2] {
        let base = cursor.position as i64;
        let phases = self.coefficients.len() - 1;
        let phase = (cursor.position - base as f64) * phases as f64;
        let index = (phase as usize).min(phases - 1);
        let fraction = (phase - index as f64) as f32;
        let low = &self.coefficients[index];
        let high = &self.coefficients[index + 1];
        let mut frame = [0.0; 2];
        for (tap, (&a, &b)) in low.iter().zip(high).enumerate() {
            let weight = a + (b - a) * fraction;
            let input = cursor.tap(sample, base + FIRST_TAP + tap as i64);
            for channel in 0..2 {
                frame[channel] += input[channel] * weight;
            }
        }
        frame
    }
}
