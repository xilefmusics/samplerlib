use super::{Bpm, Bus, ClickMode, Key, Meter, Transition, Uuid};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    #[default]
    Sampler,
    Musical,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportState {
    #[default]
    Idle,
    Playing,
    Paused,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackPhase {
    CountIn,
    Section,
    Tail,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionPosition {
    pub index: usize,
    pub bar: u32,
    pub looping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionJump {
    pub index: usize,
    pub looping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JumpError {
    NoGuide,
    UnknownSection,
    ConflictingTrack,
    Superseded,
}

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct BarChange {
    pub id: u64,
    pub transition: Transition,
    pub click_mode: Option<ClickMode>,
    pub section: Option<SectionJump>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Launch {
    pub track: Uuid,
    pub guide: Option<Uuid>,
    pub key: Key,
    pub bpm: Bpm,
    pub meter: Meter,
    pub audible: bool,
    pub guide_count_in: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackCommand {
    Start,
    Pause,
    Stop,
    SetMuted(Bus, bool),
    SetVolume(Bus, f32),
    SetGuideEnabled(bool),
    CountIn(Option<Uuid>),
    ToggleTrack,
    Jump(SectionJump),
    ApplyChanges(BarChange),
    Launch(Launch),
}
