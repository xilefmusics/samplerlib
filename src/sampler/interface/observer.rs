use super::{Bpm, Key, Meter, PendingSwitch, TransportPosition, Uuid};
use triple_buffer::{triple_buffer, Input, Output};

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct SamplerSnapshot {
    pub transport: super::TransportState,
    pub phase: Option<super::TrackPhase>,
    pub section: Option<super::SectionPosition>,
    pub loop_section: Option<usize>,
    pub track_toggle_pending: bool,
    pub track_attack_ms: f32,
    pub track_release_ms: f32,
    pub guide_enabled: bool,
    pub pad_playing: bool,
    pub pad_active: bool,
    pub pad_attack_ms: f32,
    pub pad_release_ms: f32,
    pub pad_brightness: f32,
    pub muted: [bool; 4],
    pub gain_db: [f32; 4],
    pub click_active: bool,
    pub click_loaded: bool,
    pub click_mode: super::ClickMode,
    pub position: TransportPosition,
    pub bpm: Bpm,
    pub pending_bpm: Option<Bpm>,
    pub key: Key,
    pub pending_key: Option<Key>,
    pub meter: Meter,
    pub pending_meter: Option<Meter>,
    pub current_track: Option<Uuid>,
    pub pending_track: PendingSwitch,
    pub current_guide: Option<Uuid>,
    pub pending_guide: PendingSwitch,
    pub current_section: Option<Uuid>,
    pub pending_section: Option<Uuid>,
    pub current_pad: Option<Uuid>,
    pub pending_pad: PendingSwitch,
}

pub struct SamplerSnapshots {
    input: Input<SamplerSnapshot>,
    observer: Option<SamplerObserver>,
}

impl SamplerSnapshots {
    pub fn new(initial: SamplerSnapshot) -> Self {
        let (input, output) = triple_buffer(&initial);
        Self {
            input,
            observer: Some(SamplerObserver { output }),
        }
    }

    pub fn observer(&mut self) -> Option<SamplerObserver> {
        self.observer.take()
    }

    pub fn publish(&mut self, snapshot: SamplerSnapshot) {
        self.input.write(snapshot);
    }
}

pub struct SamplerObserver {
    output: Output<SamplerSnapshot>,
}

impl SamplerObserver {
    pub fn snapshot(&mut self) -> SamplerSnapshot {
        *self.output.read()
    }
}
