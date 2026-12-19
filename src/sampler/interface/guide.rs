use super::{Bpm, Meter, SamplerError, Track, Uuid};

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub struct Guide<'a> {
    pub id: Uuid,
    pub track_id: Option<Uuid>,
    pub sections: &'a [GuideSection],
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GuideSection {
    pub id: Uuid,
    pub duration_beats: i32,
    pub events: Vec<GuideSectionEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GuideSectionEvent {
    pub id: Uuid,
    pub offset_beats: i32,
}

impl Guide<'_> {
    pub fn validate(&self, tracks: &[Track<'_>]) -> Result<(), SamplerError> {
        if self.id.is_nil() || self.sections.is_empty() {
            return Err(SamplerError::InvalidAsset(self.id));
        }
        if let Some(id) = self.track_id {
            if !tracks.iter().any(|track| track.id == id) {
                return Err(SamplerError::NotFound(id));
            }
        }
        let mut ids = std::collections::HashSet::new();
        for section in self.sections {
            section.validate()?;
            if !ids.insert(section.id) {
                return Err(SamplerError::DuplicateId(section.id));
            }
            for event in &section.events {
                if !ids.insert(event.id) {
                    return Err(SamplerError::DuplicateId(event.id));
                }
            }
        }
        Ok(())
    }
}

impl Default for GuideSection {
    fn default() -> Self {
        Self::new(0)
    }
}

impl GuideSection {
    pub fn new(duration_beats: i32) -> Self {
        Self {
            id: Uuid::new_v4(),
            duration_beats,
            events: Vec::new(),
        }
    }

    pub fn duplicate(&self) -> Self {
        Self {
            id: Uuid::new_v4(),
            duration_beats: self.duration_beats,
            events: self
                .events
                .iter()
                .map(GuideSectionEvent::duplicate)
                .collect(),
        }
    }

    pub fn duration_bars(&self, meter: Meter) -> f64 {
        self.duration_beats as f64 / meter.beats_per_bar() as f64
    }

    pub fn duration_seconds(&self, bpm: Bpm) -> f64 {
        self.duration_beats as f64 * bpm.seconds_per_beat()
    }

    pub fn duration_frames(&self, bpm: Bpm, sample_rate: u32) -> u64 {
        (self.duration_seconds(bpm) * sample_rate as f64).round() as u64
    }

    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }

    pub fn validate(&self) -> Result<(), SamplerError> {
        if self.id.is_nil() || self.duration_beats <= 0 {
            return Err(SamplerError::InvalidSection(self.id));
        }
        for event in &self.events {
            if event.id.is_nil() {
                return Err(SamplerError::InvalidAsset(event.id));
            }
            if !(0..self.duration_beats).contains(&event.offset_beats) {
                return Err(SamplerError::InvalidEventOffset(event.id));
            }
        }
        Ok(())
    }
}

impl GuideSectionEvent {
    pub fn new(offset_beats: i32) -> Self {
        Self {
            id: Uuid::new_v4(),
            offset_beats,
        }
    }

    pub fn duplicate(&self) -> Self {
        Self {
            id: Uuid::new_v4(),
            offset_beats: self.offset_beats,
        }
    }
}
