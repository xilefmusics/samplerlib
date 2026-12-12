use super::bank::PadSample;
use super::eq::TonicPadEq;
use super::{MusicalKey, PadId, PadSampleBank, TonicPadEqConfig, TonicPadMessage};
use crate::sampler::PadPlaybackStatus;
use std::collections::HashMap;
use std::f64::consts::PI;

#[cfg(test)]
mod tests;

const VOICE_COUNT: usize = 4;
const DEFAULT_ENVELOPE_MS: f32 = 5039.0;
const MIN_ENVELOPE_MS: f32 = 5.0;
const RETIRE_MS: f32 = 10.0;
const VOLUME_MS: f32 = 20.0;
const PAD_PEAK: f64 = 0.75;
const TAPS: usize = 64;
const PHASES: usize = 256;
const FIRST_TAP: i64 = 1 - TAPS as i64 / 2;

pub struct PadEngine {
    bank: PadSampleBank,
    kernels: Vec<Kernel>,
    prepared: Vec<PreparedPad>,
    voices: [Option<Voice>; VOICE_COUNT],
    selected: Selection,
    current: Option<usize>,
    playing: bool,
    eq: TonicPadEq,
    master: Ramp,
    max_voice_sum: f32,
    effective_peak_bound: f64,
    attack_ms: f32,
    release_ms: f32,
    rate: u32,
    bandwidth_rate: u32,
    eq_config: TonicPadEqConfig,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selection {
    pad: PadId,
    key: MusicalKey,
}

struct PreparedPad {
    pitches: [Pitch; 12],
    gain: f32,
}

#[derive(Clone, Copy)]
struct Pitch {
    increment: f64,
    kernel: Option<usize>,
}

struct Voice {
    selection: Selection,
    cursor: Cursor,
    gain: Ramp,
    release: bool,
    retiring: bool,
}

struct Cursor {
    position: f64,
    wrapped: bool,
}

#[derive(Clone, Copy)]
struct Ramp {
    start: f32,
    target: f32,
    elapsed: u64,
    duration: u64,
}

impl Ramp {
    fn new(value: f32) -> Self {
        Self {
            start: value,
            target: value,
            elapsed: 0,
            duration: 0,
        }
    }

    fn value(self) -> f32 {
        if self.elapsed == self.duration {
            return self.target;
        }
        let t = self.elapsed as f32 / self.duration as f32;
        let amount = t * t * (3.0 - 2.0 * t);
        self.start + (self.target - self.start) * amount
    }

    fn retarget(&mut self, target: f32, duration: u64) {
        let start = self.value();
        *self = Self {
            start,
            target,
            elapsed: 0,
            duration,
        };
    }

    fn advance(&mut self) {
        if self.elapsed < self.duration {
            self.elapsed += 1;
        }
    }

    fn remaining(self) -> u64 {
        self.duration - self.elapsed
    }
}

impl PadEngine {
    pub fn new(
        bank: PadSampleBank,
        rate: u32,
        bandwidth_rate: u32,
        eq_config: TonicPadEqConfig,
    ) -> Self {
        let mut kernels = Vec::new();
        let mut cache = HashMap::new();
        let mut peak_bound = 0.0_f64;
        let mut prepared: Vec<_> = bank
            .samples
            .iter()
            .map(|sample| {
                let source = f64::from(sample.config.source_sample_rate);
                let mut kernel_bound = 1.0_f64;
                let pitches = MusicalKey::ALL.map(|key| {
                    let semitones = key.semitones_from(sample.config.root_key);
                    let pitch_ratio = 2.0_f64.powf(f64::from(semitones) / 12.0);
                    let source_speed = pitch_ratio * source;
                    let bandwidth_ratio = source_speed / f64::from(bandwidth_rate);
                    let kernel = (bandwidth_ratio > 1.0 || bandwidth_rate < rate).then(|| {
                        let index = *cache
                            .entry((sample.config.source_sample_rate, semitones))
                            .or_insert_with(|| {
                                let index = kernels.len();
                                let cutoff = if bandwidth_ratio > 1.0 {
                                    0.90 / bandwidth_ratio
                                } else {
                                    1.0
                                };
                                kernels.push(Kernel::new(cutoff));
                                index
                            });
                        kernel_bound = kernel_bound.max(kernels[index].peak_bound);
                        index
                    });
                    Pitch {
                        increment: source_speed / f64::from(rate),
                        kernel,
                    }
                });
                peak_bound = peak_bound.max(sample.peak * sample.gain * kernel_bound);
                PreparedPad { pitches, gain: 0.0 }
            })
            .collect();

        let headroom = (PAD_PEAK / peak_bound).min(1.0);
        let max_voice_sum = (PAD_PEAK / (peak_bound * headroom)).min(VOICE_COUNT as f64) as f32;
        for (sample, prepared) in bank.samples.iter().zip(&mut prepared) {
            prepared.gain = if sample.peak == 0.0 {
                0.0
            } else {
                (sample.gain * headroom) as f32
            };
        }
        let selected = Selection {
            pad: PadId(0),
            key: bank.samples[0].config.root_key,
        };
        Self {
            bank,
            kernels,
            prepared,
            voices: std::array::from_fn(|_| None),
            selected,
            current: None,
            playing: false,
            eq: TonicPadEq::new(rate, bandwidth_rate, eq_config),
            master: Ramp::new(1.0),
            max_voice_sum,
            effective_peak_bound: peak_bound * headroom,
            attack_ms: DEFAULT_ENVELOPE_MS,
            release_ms: DEFAULT_ENVELOPE_MS,
            rate,
            bandwidth_rate,
            eq_config,
        }
    }

    pub fn append(&mut self, bank: PadSampleBank) -> std::io::Result<Vec<PadId>> {
        let mut addition = Self::new(bank, self.rate, self.bandwidth_rate, self.eq_config);
        if self.effective_peak_bound == 0.0 {
            self.effective_peak_bound = addition.effective_peak_bound;
            self.max_voice_sum = addition.max_voice_sum;
        } else {
            for (sample, prepared) in addition.bank.samples.iter().zip(&mut addition.prepared) {
                let kernel_bound = prepared
                    .pitches
                    .iter()
                    .filter_map(|pitch| pitch.kernel)
                    .map(|index| addition.kernels[index].peak_bound)
                    .fold(1.0_f64, f64::max);
                let max_gain = if sample.peak == 0.0 {
                    0.0
                } else {
                    self.effective_peak_bound / (sample.peak * kernel_bound)
                };
                prepared.gain = sample.gain.min(max_gain) as f32;
            }
        }

        let kernel_offset = self.kernels.len();
        for prepared in &mut addition.prepared {
            for pitch in &mut prepared.pitches {
                pitch.kernel = pitch.kernel.map(|index| index + kernel_offset);
            }
        }
        let ids = self.bank.append(addition.bank)?;
        self.kernels.extend(addition.kernels);
        self.prepared.extend(addition.prepared);
        Ok(ids)
    }

    pub fn set_eq_config(&mut self, config: TonicPadEqConfig) {
        self.eq_config = config;
        self.eq = TonicPadEq::new(self.rate, self.bandwidth_rate, config);
    }

    pub fn apply(&mut self, message: TonicPadMessage) {
        match message {
            TonicPadMessage::SetKey(key) => self.selected.key = key,
            TonicPadMessage::SetPad(pad) => self.selected.pad = pad,
            TonicPadMessage::SetPadAndKey { pad, key } => self.selected = Selection { pad, key },
            TonicPadMessage::SetVolume(volume) => {
                if self.master.target != volume {
                    self.master.retarget(volume, frames(self.rate, VOLUME_MS));
                }
            }
            TonicPadMessage::SetBrightness(brightness) => self.eq.set_brightness(brightness),
            TonicPadMessage::SetAttack { milliseconds } => self.attack_ms = milliseconds,
            TonicPadMessage::SetRelease { milliseconds } => self.release_ms = milliseconds,
            TonicPadMessage::Start => self.set_playing(true),
            TonicPadMessage::Stop => self.set_playing(false),
            TonicPadMessage::Toggle => self.set_playing(!self.playing),
            TonicPadMessage::NextPad => {
                let next = (self.selected.pad.0 as usize + 1) % self.bank.len();
                self.selected.pad = PadId(next as u32);
            }
        }
    }

    fn set_playing(&mut self, playing: bool) {
        if self.playing && !playing {
            self.current = None;
            let duration = frames(self.rate, self.release_ms);
            for slot in &mut self.voices {
                release(slot, duration);
            }
        }
        self.playing = playing;
    }

    pub fn active(&self) -> bool {
        self.playing || self.voices.iter().any(Option::is_some) || self.eq.has_tail()
    }

    pub fn len(&self) -> usize {
        self.bank.len()
    }

    pub fn playback_status(&self) -> PadPlaybackStatus {
        PadPlaybackStatus {
            id: self.selected.pad,
            key: self.selected.key,
            volume: self.master.target,
            brightness: self.eq.brightness(),
            attack_ms: self.attack_ms,
            release_ms: self.release_ms,
            playing: self.playing,
            active: self.active(),
        }
    }

    fn reconcile(&mut self) {
        if !self.playing {
            return;
        }
        if let Some(voice) = self.current.and_then(|index| self.voices[index].as_ref()) {
            if voice.selection == self.selected {
                return;
            }
        }
        let Some(index) = self.voices.iter().position(Option::is_none) else {
            if self.voices.iter().flatten().any(|voice| voice.retiring) {
                return;
            }
            if let Some(voice) = self
                .voices
                .iter_mut()
                .flatten()
                .filter(|voice| voice.release)
                .min_by(|a, b| a.gain.value().total_cmp(&b.gain.value()))
            {
                let duration = frames(self.rate, RETIRE_MS);
                if voice.gain.remaining() > duration {
                    voice.gain.retarget(0.0, duration);
                }
                voice.retiring = true;
            }
            return;
        };

        if let Some(previous) = self.current {
            release(
                &mut self.voices[previous],
                frames(self.rate, self.release_ms),
            );
        }
        let sample = &self.bank.samples[self.selected.pad.0 as usize];
        let mut gain = Ramp::new(0.0);
        gain.retarget(1.0, frames(self.rate, self.attack_ms));
        self.voices[index] = Some(Voice {
            selection: self.selected,
            cursor: Cursor {
                position: sample.config.sample_start as f64,
                wrapped: false,
            },
            gain,
            release: false,
            retiring: false,
        });
        self.current = Some(index);
    }

    pub fn render(&mut self) -> [f32; 2] {
        let mixed = self.mix_voices();
        let filtered = self.eq.process_frame(mixed);
        let master = self.master.value();
        self.master.advance();
        filtered.map(|channel| channel * master)
    }

    fn mix_voices(&mut self) -> [f32; 2] {
        self.reconcile();
        let mut mixed = [0.0; 2];
        let mut voice_sum = 0.0;
        for slot in &mut self.voices {
            let Some(voice) = slot else { continue };
            let index = voice.selection.pad.0 as usize;
            let sample = &self.bank.samples[index];
            let prepared = &self.prepared[index];
            let pitch = prepared.pitches[voice.selection.key as usize];
            let envelope = voice.gain.value();
            let gain = envelope * prepared.gain;
            if gain != 0.0 {
                voice_sum += envelope;
                let frame = match pitch.kernel {
                    Some(index) => self.kernels[index].read(sample, &voice.cursor),
                    None => voice.cursor.linear(sample),
                };
                for channel in 0..2 {
                    mixed[channel] += frame[channel] * gain;
                }
            }
            voice.cursor.advance(sample, pitch.increment);
            voice.gain.advance();
            if voice.release && voice.gain.remaining() == 0 {
                *slot = None;
            }
        }
        let overlap_gain = (self.max_voice_sum / voice_sum).min(1.0);
        mixed.map(|channel| channel * overlap_gain)
    }
}

fn frames(rate: u32, milliseconds: f32) -> u64 {
    ((f64::from(rate) * f64::from(milliseconds.max(MIN_ENVELOPE_MS)) / 1000.0).round() as u64)
        .max(1)
}

fn release(slot: &mut Option<Voice>, duration: u64) {
    if let Some(voice) = slot {
        if voice.gain.value() == 0.0 {
            *slot = None;
        } else if !voice.release || voice.gain.remaining() > duration {
            voice.gain.retarget(0.0, duration);
            voice.release = true;
        }
    }
}

impl Cursor {
    fn linear(&self, sample: &PadSample) -> [f32; 2] {
        let base = self.position as i64;
        let fraction = (self.position - base as f64) as f32;
        let a = self.tap(sample, base);
        let b = self.tap(sample, base + 1);
        std::array::from_fn(|channel| a[channel] + (b[channel] - a[channel]) * fraction)
    }

    fn tap(&self, sample: &PadSample, frame: i64) -> [f32; 2] {
        let config = &sample.config;
        let end = config.loop_end as i64;
        let repeat = (config.loop_start + config.loop_crossfade_frames) as i64;
        let frame = if frame >= end || (self.wrapped && frame < repeat) {
            repeat + (frame - repeat).rem_euclid(end - repeat)
        } else {
            frame.max(config.sample_start as i64)
        };
        sample.frame(frame as usize)
    }

    fn advance(&mut self, sample: &PadSample, increment: f64) {
        self.position += increment;
        let end = sample.config.loop_end as f64;
        if self.position >= end {
            let repeat = (sample.config.loop_start + sample.config.loop_crossfade_frames) as f64;
            self.position = repeat + (self.position - end) % (end - repeat);
            self.wrapped = true;
        }
    }
}

struct Kernel {
    coefficients: Vec<[f32; TAPS]>,
    peak_bound: f64,
}

impl Kernel {
    fn new(cutoff: f64) -> Self {
        let mut coefficients = Vec::with_capacity(PHASES + 1);
        let mut peak_bound = 1.0_f64;
        for phase in 0..=PHASES {
            let fraction = phase as f64 / PHASES as f64;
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

    fn read(&self, sample: &PadSample, cursor: &Cursor) -> [f32; 2] {
        let base = cursor.position as i64;
        let phase = (cursor.position - base as f64) * PHASES as f64;
        let index = (phase as usize).min(PHASES - 1);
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
