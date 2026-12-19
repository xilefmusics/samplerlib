use super::InterfaceId;
use std::fmt;

pub struct StartError<S> {
    pub error: OutputError,
    pub source: S,
}

impl<S> fmt::Debug for StartError<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<S> fmt::Display for StartError<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl<S> std::error::Error for StartError<S> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputError {
    NoChannels,
    InvalidChannel(u16),
    InvalidGain,
    BufferLengthMismatch,
    DuplicateInterface(InterfaceId),
    Unavailable(InterfaceId),
    UnsupportedConfiguration(InterfaceId),
    MissingPlan,
    AlreadyStarted,
    Backend(String),
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoChannels => f.write_str("Output must have at least one channel"),
            Self::InvalidChannel(channel) => write!(f, "Output channel {channel} is out of range"),
            Self::InvalidGain => f.write_str("Route gain must be finite"),
            Self::BufferLengthMismatch => {
                f.write_str("Interleaved output length does not match the audio block")
            }
            Self::DuplicateInterface(id) => write!(f, "Duplicate output interface {id:?}"),
            Self::Unavailable(id) => write!(f, "Output interface {id:?} is unavailable"),
            Self::UnsupportedConfiguration(id) => {
                write!(f, "Output configuration is unsupported on {id:?}")
            }
            Self::MissingPlan => f.write_str("Set an output plan before starting playback"),
            Self::AlreadyStarted => f.write_str("Output already has an audio source"),
            Self::Backend(message) => write!(f, "Audio backend failed: {message}"),
        }
    }
}

impl std::error::Error for OutputError {}
