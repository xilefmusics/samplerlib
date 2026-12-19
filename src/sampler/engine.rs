use super::*;
use std::num::NonZeroUsize;

mod arrangement;
mod backing;
mod control;
mod dsp;
mod pads;
mod samples;

use arrangement::{Arrangement, Sequencer};
use backing::Backing;
use control::{Pending, Scheduling, Slot};
pub use dsp::eq::TonicPadEqConfig;
use pads::{PadSwitch, Pads};
use samples::{Click, Count, Speech};

fn find<T>(items: &[T], id: Uuid, key: impl Fn(&T) -> Uuid) -> Result<usize, SamplerError> {
    items
        .iter()
        .position(|v| key(v) == id)
        .ok_or(SamplerError::NotFound(id))
}

fn frames(ms: f32) -> u64 {
    (f64::from(ms) * 48.0).round() as u64
}
fn valid_ms(ms: f32) -> bool {
    ms.is_finite() && ms >= 0.0
}
fn valid_bpm(bpm: Bpm) -> bool {
    (20.0..=400.0).contains(&bpm.value())
}
fn linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
fn valid_db(db: f32) -> bool {
    db == f32::NEG_INFINITY || db.is_finite() && linear(db).is_finite()
}

struct Gain {
    db: f32,
    value: f32,
}

impl Default for Gain {
    fn default() -> Self {
        Self {
            db: 0.0,
            value: 1.0,
        }
    }
}

impl Gain {
    fn set(&mut self, db: f32) {
        if valid_db(db) {
            self.db = db;
            self.value = linear(db);
        }
    }
}

#[derive(Default)]
struct Clock {
    frame: u64,
    bar: u64,
    pulse: u8,
    next: u64,
    fraction: f64,
    beat_start: u64,
    beat_end: u64,
    bpm: Bpm,
    meter: Meter,
    timing: Timing,
}

impl Clock {
    fn interval(&self, bpm: Bpm) -> f64 {
        let subdivisions = match self.timing {
            Timing::Sampler => 2,
            Timing::Musical => self.meter.subdivisions_per_beat(),
        };
        f64::from(SAMPLE_RATE) * bpm.seconds_per_beat() / f64::from(subdivisions)
    }
    fn pulses(&self) -> u8 {
        self.meter.subdivisions_per_beat() * self.meter.beats_per_bar()
    }
    fn source_bar(&self, bpm: Bpm) -> f64 {
        self.interval(bpm) * f64::from(self.pulses())
    }

    fn frames_until_beat(&self, beats: u32) -> u64 {
        let divisions = self.meter.subdivisions_per_beat();
        let pulses = f64::from((self.pulses() - self.pulse) % divisions)
            + f64::from(beats - 1) * f64::from(divisions);
        self.next - self.frame + (self.fraction + self.interval(self.bpm) * pulses).round() as u64
    }

    fn position(&self) -> TransportPosition {
        let boundary = self.frame == self.next;
        let pulse = if boundary {
            self.pulse
        } else if self.pulse == 0 {
            self.pulses() - 1
        } else {
            self.pulse - 1
        };
        let progress = if self.frame >= self.beat_end {
            0.0
        } else {
            (self.frame - self.beat_start) as f64 / (self.beat_end - self.beat_start) as f64
        };
        TransportPosition {
            frame: self.frame,
            bar: self.bar - u64::from(!boundary && self.pulse == 0),
            beat: pulse / self.meter.subdivisions_per_beat(),
            beat_progress: progress,
        }
    }

    fn schedule(&mut self) {
        let interval = self.interval(self.bpm);
        let divisions = self.meter.subdivisions_per_beat();
        if self.pulse.is_multiple_of(divisions) {
            self.beat_start = self.frame;
            self.beat_end =
                self.frame + (self.fraction + interval * f64::from(divisions)).round() as u64;
        }
        let exact = self.fraction + interval;
        self.next += exact.round() as u64;
        self.fraction = exact - exact.round();
        self.pulse += 1;
        if self.pulse == self.pulses() {
            self.pulse = 0;
            self.bar += 1;
        }
    }
}

#[derive(Default)]
pub struct Sampler<'a> {
    clock: Clock,
    transport: TransportState,
    stopping: bool,
    muted: [bool; 4],
    key: Key,
    key_explicit: bool,
    click: Click<'a>,
    speech: Speech<'a>,
    arrangement: Arrangement<'a>,
    backing: Backing<'a>,
    pads: Pads<'a>,
    pending: Pending,
    commands: Option<SamplerCommands>,
    events: Option<SamplerEvents>,
    snapshots: Option<SamplerSnapshots>,
}

impl Sampler<'_> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timing(timing: Timing) -> Self {
        Self {
            clock: Clock {
                timing,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn closed(&self) -> bool {
        self.transport == TransportState::Stopped
    }
    fn ensure_open(&self) -> Result<(), SamplerError> {
        if self.closed() {
            Err(SamplerError::Stopped)
        } else {
            Ok(())
        }
    }
    fn emit(&mut self, event: SamplerEvent) {
        if let Some(events) = &mut self.events {
            events.emit(self.clock.frame, event);
        }
    }

    pub fn snapshot(&self) -> SamplerSnapshot {
        SamplerSnapshot {
            transport: self.transport,
            position: self.position(),
            bpm: self.bpm(),
            pending_bpm: self.pending_bpm(),
            key: self.key,
            pending_key: self.pending_key(),
            meter: self.meter(),
            pending_meter: self.pending_meter(),
            current_track: self.track_current().map(|t| t.id),
            pending_track: self.track_pending(),
            current_guide: self.guide_current().map(|g| g.id),
            pending_guide: self.guide_pending(),
            current_section: self.guide_current_section(),
            pending_section: self.guide_pending_section(),
            current_pad: self.pad_current().map(|p| p.id),
            pending_pad: self.pad_pending(),
            section: self.section_position(),
            loop_section: self.loop_section(),
            phase: self.phase(),
            track_toggle_pending: self.pending.toggle,
            track_attack_ms: self.track_attack_ms(),
            track_release_ms: self.track_release_ms(),
            guide_enabled: !self.speech.disabled,
            muted: self.muted,
            gain_db: [
                self.click_gain_db(),
                self.guide_gain_db(),
                self.track_gain_db(),
                self.pad_gain_db(),
            ],
            click_active: self.click_active(),
            click_loaded: self.click.loaded(),
            click_mode: self.click.mode,
            pad_playing: self.pad_active() && !self.closed(),
            pad_active: self.pads.active() && !self.closed(),
            pad_attack_ms: self.pad_attack_ms(),
            pad_release_ms: self.pad_release_ms(),
            pad_brightness: self.pad_brightness(),
        }
    }

    pub fn start(&mut self) -> Result<(), SamplerError> {
        self.playback(PlaybackCommand::Start)
    }
    pub fn pause(&mut self) -> Result<(), SamplerError> {
        self.playback(PlaybackCommand::Pause)
    }
    pub fn stop(&mut self) -> Result<(), SamplerError> {
        self.playback(PlaybackCommand::Stop)
    }

    fn tick(&mut self) {
        let pulse = self.clock.pulse;
        let bar = pulse == 0;
        if bar && self.stopping && self.clock.frame > 0 {
            self.finish();
            return;
        }
        if pulse.is_multiple_of(self.meter().subdivisions_per_beat()) {
            self.on_beat(bar);
            if bar {
                self.emit(SamplerEvent::Bar);
            }
            self.emit(SamplerEvent::Beat);
        }
        self.click
            .pulse(pulse.is_multiple_of(self.meter().subdivisions_per_beat()));
        self.speech.pulse(pulse, self.meter(), self.clock.timing);
        self.clock.schedule();
    }

    fn render_audio(&mut self, [click, guide, track, pad]: [&mut [StereoFrame]; 4]) {
        self.drain_commands();
        self.block_changes();
        let mut start = 0;
        while start < click.len() && self.transport == TransportState::Playing {
            if self.clock.frame == self.clock.next {
                self.tick();
                if self.closed() {
                    break;
                }
            }
            if start == 0 || self.clock.frame == self.clock.beat_start {
                self.sync_pickup();
            }
            let mut size = (click.len() - start).min((self.clock.next - self.clock.frame) as usize);
            let until = self.clock.beat_end.saturating_sub(self.clock.frame);
            if self.speech.needs_preview(until, size) {
                let (plan, until) = self
                    .preview_count()
                    .map_or((None, until), |(count, beats)| {
                        (Some(count), self.clock.frames_until_beat(u32::from(beats)))
                    });
                if let Some(n) = self.speech.preroll(plan, until) {
                    size = size.min(n);
                }
            }
            let end = start + size;
            self.click.render(&mut click[start..end]);
            self.speech.render(&mut guide[start..end]);
            if let Some((offset, id)) = self.backing.render(&mut track[start..end]) {
                if let Some(events) = &mut self.events {
                    events.emit(
                        self.clock.frame + offset as u64,
                        SamplerEvent::TrackEnded { id },
                    );
                }
            }
            self.pads.render(&mut pad[start..end]);
            self.clock.frame += size as u64;
            start = end;
        }
        click[start..].fill([0.0; 2]);
        guide[start..].fill([0.0; 2]);
        track[start..].fill([0.0; 2]);
        if self.transport == TransportState::Idle {
            self.pads.render(&mut pad[start..]);
        } else {
            pad[start..].fill([0.0; 2]);
        }
        for (bus, out) in Bus::ALL.into_iter().zip([click, guide, track, pad]) {
            if self.muted[bus as usize] {
                out.fill([0.0; 2]);
            }
        }
    }
}

impl AudioSource for Sampler<'_> {
    fn render(&mut self, block: AudioBlock<'_>) {
        self.render_audio(block.into_slices());
        if let Some(mut snapshots) = self.snapshots.take() {
            snapshots.publish(self.snapshot());
            self.snapshots = Some(snapshots);
        }
    }
}
