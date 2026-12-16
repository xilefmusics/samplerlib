use super::{ClickMode, Meter, MusicalKey, PadId, TrackId, TrackSelection, TransportState};
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackStatus {
    pub transport: TransportState,
    pub bpm: f64,
    pub mixer: Option<MixerStatus>,
    pub pad: Option<PadPlaybackStatus>,
    pub track: Option<TrackPlaybackStatus>,
    pub pending_track: Option<TrackSelection>,
    pub track_toggle_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixerStatus {
    pub meter: Meter,
    pub click_mode: ClickMode,
    pub click_volume: f32,
    pub guide_enabled: bool,
    pub guide_volume: f32,
    pub track_volume: f32,
    pub muted_channels: u8,
}

impl MixerStatus {
    pub fn is_muted(self, channel: MixerChannel) -> bool {
        self.muted_channels & channel.mask() != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MixerChannel {
    Click,
    Guide,
    Pad,
    Track,
}

impl MixerChannel {
    pub fn mask(self) -> u8 {
        1 << (self as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadPlaybackStatus {
    pub id: PadId,
    pub key: MusicalKey,
    pub volume: f32,
    pub brightness: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub playing: bool,
    pub active: bool,
}

impl PadPlaybackStatus {
    pub fn encode(self) -> [u64; 8] {
        [
            u64::from(self.id.0) + 1,
            self.key as u64,
            u64::from(self.volume.to_bits()),
            u64::from(self.brightness.to_bits()),
            u64::from(self.attack_ms.to_bits()),
            u64::from(self.release_ms.to_bits()),
            u64::from(self.playing),
            u64::from(self.active),
        ]
    }

    pub fn decode(
        [id, key, volume, brightness, attack_ms, release_ms, playing, active]: [u64; 8],
    ) -> Option<Self> {
        Some(Self {
            id: PadId(id.checked_sub(1)? as u32),
            key: MusicalKey::ALL[key as usize],
            volume: f32::from_bits(volume as u32),
            brightness: f32::from_bits(brightness as u32),
            attack_ms: f32::from_bits(attack_ms as u32),
            release_ms: f32::from_bits(release_ms as u32),
            playing: playing != 0,
            active: active != 0,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TrackPhase {
    CountIn,
    Section,
    Tail,
    Finished,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackSectionPosition {
    pub index: usize,
    pub bar: u32,
    pub looping: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackPlaybackStatus {
    pub id: TrackId,
    pub key: MusicalKey,
    pub phase: TrackPhase,
    pub section: Option<TrackSectionPosition>,
}

impl TrackPlaybackStatus {
    pub fn encode(self) -> [u64; 6] {
        let (index, bar, looping) = self.section.map_or((0, 0, false), |section| {
            (
                section.index as u64,
                u64::from(section.bar),
                section.looping,
            )
        });
        [
            u64::from(self.id.0) + 1,
            self.key as u64,
            self.phase as u64,
            index,
            bar,
            u64::from(looping),
        ]
    }

    pub fn decode([id, key, phase, index, bar, looping]: [u64; 6]) -> Option<Self> {
        Some(Self {
            id: TrackId(id.checked_sub(1)? as u32),
            key: MusicalKey::ALL[key as usize],
            phase: match phase {
                0 => TrackPhase::CountIn,
                1 => TrackPhase::Section,
                2 => TrackPhase::Tail,
                _ => TrackPhase::Finished,
            },
            section: (bar > 0).then_some(TrackSectionPosition {
                index: index as usize,
                bar: bar as u32,
                looping: looping != 0,
            }),
        })
    }
}

pub struct AtomicSnapshot<const N: usize> {
    version: AtomicU64,
    words: [AtomicU64; N],
}

impl<const N: usize> AtomicSnapshot<N> {
    pub fn new() -> Self {
        Self {
            version: AtomicU64::new(0),
            words: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    pub fn publish(&self, values: [u64; N]) {
        if self
            .words
            .iter()
            .zip(values)
            .all(|(word, value)| word.load(Relaxed) == value)
        {
            return;
        }
        self.version.fetch_add(1, SeqCst);
        for (word, value) in self.words.iter().zip(values) {
            word.store(value, SeqCst);
        }
        self.version.fetch_add(1, SeqCst);
    }

    pub fn read(&self) -> [u64; N] {
        loop {
            let version = self.version.load(SeqCst);
            if version.is_multiple_of(2) {
                let values = self.words.each_ref().map(|word| word.load(SeqCst));
                if self.version.load(SeqCst) == version {
                    return values;
                }
            }
            std::hint::spin_loop();
        }
    }
}
