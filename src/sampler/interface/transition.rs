use super::{Bpm, Guide, Key, Meter, Pad, PendingSwitch, SamplerError, Track};

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Transition {
    pub bpm: Option<Bpm>,
    pub key: Option<Key>,
    pub meter: Option<Meter>,
    pub track: PendingSwitch,
    pub guide: PendingSwitch,
    pub pad: PendingSwitch,
}

impl Transition {
    pub fn validate(
        &self,
        tracks: &[Track<'_>],
        guides: &[Guide<'_>],
        pads: &[Pad<'_>],
    ) -> Result<(), SamplerError> {
        if *self == Self::default() {
            return Err(SamplerError::EmptyTransition);
        }
        let mut track = self.track;
        if let PendingSwitch::Start(id) = self.guide {
            let guide = guides
                .iter()
                .find(|guide| guide.id == id)
                .ok_or(SamplerError::NotFound(id))?;
            if let Some(linked) = guide.track_id {
                if track != PendingSwitch::None && track != PendingSwitch::Start(linked) {
                    return Err(SamplerError::ConflictingTrack(linked));
                }
                track = PendingSwitch::Start(linked);
            }
        }
        if let PendingSwitch::Start(id) = track {
            if !tracks.iter().any(|track| track.id == id) {
                return Err(SamplerError::NotFound(id));
            }
        }
        if let PendingSwitch::Start(id) = self.pad {
            if !pads.iter().any(|pad| pad.id == id) {
                return Err(SamplerError::NotFound(id));
            }
        }
        Ok(())
    }
}
