use super::{OutputError, Routing};
use std::num::NonZeroU32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InterfaceId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInterface {
    pub id: InterfaceId,
    pub name: String,
    pub is_default: bool,
    pub channel_counts: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputTarget {
    pub interface: InterfaceId,
    pub routing: Routing,
    pub preferred_buffer_frames: Option<NonZeroU32>,
}

impl OutputTarget {
    pub fn new(interface: InterfaceId, routing: Routing) -> Self {
        Self {
            interface,
            routing,
            preferred_buffer_frames: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputPlan {
    primary: OutputTarget,
    fallbacks: Vec<OutputTarget>,
}

impl OutputPlan {
    pub fn new(primary: OutputTarget, fallbacks: Vec<OutputTarget>) -> Result<Self, OutputError> {
        for (index, target) in fallbacks.iter().enumerate() {
            if target.interface == primary.interface
                || fallbacks[..index]
                    .iter()
                    .any(|other| other.interface == target.interface)
            {
                return Err(OutputError::DuplicateInterface(target.interface));
            }
        }
        Ok(Self { primary, fallbacks })
    }

    pub fn primary(&self) -> &OutputTarget {
        &self.primary
    }

    pub fn fallbacks(&self) -> &[OutputTarget] {
        &self.fallbacks
    }

    pub fn first_ready(
        &self,
        mut ready: impl FnMut(&OutputTarget) -> bool,
    ) -> Option<&OutputTarget> {
        std::iter::once(&self.primary)
            .chain(&self.fallbacks)
            .find(|target| ready(target))
    }
}
