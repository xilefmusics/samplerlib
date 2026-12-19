use super::{AudioBlockLengthMismatch, Uuid};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SamplerError {
    Stopped,
    Busy,
    InvalidParameter,
    EmptyTransition,
    ConflictingTrack(Uuid),
    InvalidBpm,
    InvalidAsset(Uuid),
    AssetInUse(Uuid),
    InvalidSection(Uuid),
    InvalidEventOffset(Uuid),
    NoActiveGuide,
    CommandQueueFull,
    ControllerDisconnected,
    DuplicateId(Uuid),
    NotFound(Uuid),
    AudioBlockLengthMismatch,
    InvalidClickMode,
    EmptyCueCountIn,
    InvalidCueCountInToken { index: usize, token: String },
    InvalidKey,
    InvalidMeter,
}

impl From<AudioBlockLengthMismatch> for SamplerError {
    fn from(_: AudioBlockLengthMismatch) -> Self {
        Self::AudioBlockLengthMismatch
    }
}

impl fmt::Display for SamplerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("Sampler has stopped"),
            Self::Busy => f.write_str("A coordinated change is already pending"),
            Self::InvalidParameter => f.write_str("Invalid sampler parameter"),
            Self::EmptyTransition => f.write_str("Transition has no changes"),
            Self::ConflictingTrack(id) => write!(f, "Guide requires linked track {id}"),
            Self::InvalidBpm => f.write_str("BPM must be finite and positive"),
            Self::InvalidAsset(id) => write!(f, "Invalid asset {id}"),
            Self::AssetInUse(id) => write!(f, "Asset {id} is in use"),
            Self::InvalidSection(id) => write!(f, "Invalid guide section {id}"),
            Self::InvalidEventOffset(id) => write!(f, "Event {id} falls outside its section"),
            Self::NoActiveGuide => f.write_str("No guide is active"),
            Self::CommandQueueFull => f.write_str("Sampler command queue is full"),
            Self::ControllerDisconnected => {
                f.write_str("Sampler command receiver has been dropped")
            }
            Self::DuplicateId(id) => write!(f, "Asset ID {id} is already registered"),
            Self::NotFound(id) => write!(f, "Asset ID {id} was not found"),
            Self::AudioBlockLengthMismatch => AudioBlockLengthMismatch.fmt(f),
            Self::InvalidClickMode => f.write_str("Invalid click mode"),
            Self::EmptyCueCountIn => f.write_str("Count-in must not be empty"),
            Self::InvalidCueCountInToken { index, token } => {
                write!(
                    f,
                    "Invalid count-in token '{token}' at position {}",
                    index + 1
                )
            }
            Self::InvalidKey => f.write_str("Invalid musical key"),
            Self::InvalidMeter => f.write_str("Invalid or unsupported meter"),
        }
    }
}

impl std::error::Error for SamplerError {}
