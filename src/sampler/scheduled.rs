use super::{ClickMode, Meter, MusicalKey, TrackId};
use std::sync::mpsc::Receiver;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NextBarChange {
    pub id: u64,
    pub bpm: Option<f64>,
    pub meter: Option<Meter>,
    pub click_mode: Option<ClickMode>,
    pub track: Option<TrackSelection>,
    pub section: Option<SectionJump>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackStart {
    pub track: TrackId,
    pub key: MusicalKey,
    pub bpm: f64,
    pub meter: Meter,
    pub audible: bool,
    pub guide_count_in: bool,
}

impl TrackStart {
    pub fn encode(self) -> [u64; 6] {
        [
            u64::from(self.track.0),
            self.key as u64,
            self.bpm.to_bits(),
            self.meter as u64,
            u64::from(self.audible),
            u64::from(self.guide_count_in),
        ]
    }

    pub fn decode([track, key, bpm, meter, audible, guide_count_in]: [u64; 6]) -> Self {
        Self {
            track: TrackId(track as u32),
            key: MusicalKey::ALL[key as usize],
            bpm: f64::from_bits(bpm),
            meter: if meter == Meter::SixEight as u64 {
                Meter::SixEight
            } else {
                Meter::FourFourEighths
            },
            audible: audible != 0,
            guide_count_in: guide_count_in != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackSelection {
    Select(TrackId),
    Clear,
}

impl TrackSelection {
    pub fn track(self) -> Option<TrackId> {
        match self {
            Self::Select(track) => Some(track),
            Self::Clear => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SectionJump {
    pub index: usize,
    pub looping: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SectionJumpError {
    NoTrack,
    UnknownSection,
    UnplayableSection,
    Superseded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SamplerEvent {
    Playing,
    Paused,
    Stopped,
    SectionChanged {
        section: Option<(TrackId, usize)>,
    },
    NextBarApplied {
        id: u64,
    },
    NextBarSkipped {
        id: u64,
        reason: SectionJumpError,
    },
    SectionJumped {
        index: usize,
    },
    SectionJumpSkipped {
        index: usize,
        reason: SectionJumpError,
    },
}

pub type SamplerEventReceiver = Receiver<SamplerEvent>;

impl NextBarChange {
    pub fn encode(self) -> [u64; 7] {
        let track = match self.track {
            None => 0,
            Some(TrackSelection::Clear) => 1,
            Some(TrackSelection::Select(id)) => u64::from(id.0) + 2,
        };
        [
            self.id,
            self.bpm.map_or(0, f64::to_bits),
            self.meter.map_or(0, |meter| meter as u64 + 1),
            self.click_mode
                .map_or(0, |click_mode| click_mode as u64 + 1),
            track,
            self.section.map_or(0, |section| section.index as u64),
            self.section
                .map_or(0, |section| u64::from(section.looping) + 1),
        ]
    }

    pub fn decode([id, bpm, meter, click_mode, track, section, looping]: [u64; 7]) -> Self {
        Self {
            id,
            bpm: (bpm != 0).then_some(f64::from_bits(bpm)),
            meter: match meter {
                1 => Some(Meter::FourFourEighths),
                2 => Some(Meter::SixEight),
                _ => None,
            },
            click_mode: match click_mode {
                1 => Some(ClickMode::Soft),
                2 => Some(ClickMode::Hard),
                3 => Some(ClickMode::Weighted),
                _ => None,
            },
            track: match track {
                0 => None,
                1 => Some(TrackSelection::Clear),
                id => Some(TrackSelection::Select(TrackId((id - 2) as u32))),
            },
            section: (looping != 0).then_some(SectionJump {
                index: section as usize,
                looping: looping == 2,
            }),
        }
    }
}
