use super::{SamplerError, Uuid};

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Bpm(f64);

impl Bpm {
    pub fn new(value: f64) -> Result<Self, SamplerError> {
        if value.is_finite() && value > 0.0 {
            Ok(Self(value))
        } else {
            Err(SamplerError::InvalidBpm)
        }
    }

    pub fn value(self) -> f64 {
        self.0
    }

    pub fn seconds_per_beat(self) -> f64 {
        60.0 / self.0
    }
}

impl Default for Bpm {
    fn default() -> Self {
        Self(120.0)
    }
}

impl TryFrom<f64> for Bpm {
    type Error = SamplerError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PendingSwitch {
    #[default]
    None,
    Stop,
    Start(Uuid),
}

impl From<Option<Uuid>> for PendingSwitch {
    fn from(id: Option<Uuid>) -> Self {
        id.map_or(Self::Stop, Self::Start)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct TransportPosition {
    pub frame: u64,
    pub bar: u64,
    pub beat: u8,
    pub beat_progress: f64,
}
