mod bank;
mod engine;
mod eq;

pub use bank::{LoopCrossfade, PadConfig, PadSampleBank};
pub use engine::PadEngine;
pub use eq::TonicPadEqConfig;

use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PadId(pub u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum MusicalKey {
    C,
    CSharp,
    D,
    DSharp,
    E,
    F,
    FSharp,
    G,
    GSharp,
    A,
    ASharp,
    B,
}

impl MusicalKey {
    pub const ALL: [Self; 12] = [
        Self::C,
        Self::CSharp,
        Self::D,
        Self::DSharp,
        Self::E,
        Self::F,
        Self::FSharp,
        Self::G,
        Self::GSharp,
        Self::A,
        Self::ASharp,
        Self::B,
    ];

    pub fn semitones_from(self, root: Self) -> i8 {
        self as i8 - root as i8
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TonicPadMessage {
    SetKey(MusicalKey),
    SetPad(PadId),
    SetPadAndKey { pad: PadId, key: MusicalKey },
    SetVolume(f32),
    SetBrightness(f32),
    SetAttack { milliseconds: f32 },
    SetRelease { milliseconds: f32 },
    Start,
    Stop,
    Toggle,
    NextPad,
}

impl TonicPadMessage {
    pub fn validate(self) -> io::Result<()> {
        match self {
            Self::SetVolume(value) if !(0.0..=1.0).contains(&value) => {
                Err(invalid("pad volume must be between 0.0 and 1.0"))
            }
            Self::SetBrightness(value) if !value.is_finite() => {
                Err(invalid("pad brightness must be finite"))
            }
            Self::SetAttack { milliseconds } | Self::SetRelease { milliseconds }
                if !milliseconds.is_finite() || milliseconds < 0.0 =>
            {
                Err(invalid(
                    "pad envelope durations must be finite and nonnegative",
                ))
            }
            _ => Ok(()),
        }
    }

    pub fn pad(self) -> Option<PadId> {
        match self {
            Self::SetPad(pad) | Self::SetPadAndKey { pad, .. } => Some(pad),
            _ => None,
        }
    }

    pub fn encode(self) -> u64 {
        let (tag, payload) = match self {
            Self::SetKey(key) => (0, key as u64),
            Self::SetPad(PadId(pad)) => (1, u64::from(pad)),
            Self::SetPadAndKey {
                pad: PadId(pad),
                key,
            } => (2, u64::from(pad) << 4 | key as u64),
            Self::SetVolume(volume) => (3, u64::from(volume.to_bits())),
            Self::SetAttack { milliseconds } => (4, u64::from(milliseconds.to_bits())),
            Self::SetRelease { milliseconds } => (5, u64::from(milliseconds.to_bits())),
            Self::Start => (6, 0),
            Self::Stop => (7, 0),
            Self::SetBrightness(brightness) => (8, u64::from(brightness.to_bits())),
            Self::Toggle => (9, 0),
            Self::NextPad => (10, 0),
        };
        payload << 4 | tag
    }

    pub fn decode(value: u64) -> Self {
        let payload = value >> 4;
        let scalar = f32::from_bits(payload as u32);
        match value & 15 {
            0 => Self::SetKey(MusicalKey::ALL[payload as usize]),
            1 => Self::SetPad(PadId(payload as u32)),
            2 => Self::SetPadAndKey {
                pad: PadId((payload >> 4) as u32),
                key: MusicalKey::ALL[(payload & 15) as usize],
            },
            3 => Self::SetVolume(scalar),
            4 => Self::SetAttack {
                milliseconds: scalar,
            },
            5 => Self::SetRelease {
                milliseconds: scalar,
            },
            6 => Self::Start,
            7 => Self::Stop,
            8 => Self::SetBrightness(scalar),
            9 => Self::Toggle,
            10 => Self::NextPad,
            _ => unreachable!("invalid pad command tag"),
        }
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
