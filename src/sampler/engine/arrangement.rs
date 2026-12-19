use super::*;
use PendingSwitch::{Start, Stop};

#[derive(Default)]
pub struct Arrangement<'a> {
    guides: Vec<Guide<'a>>,
    current: Option<Guide<'a>>,
    lead: u64,
    section: Option<usize>,
    elapsed: u32,
    looping: Option<usize>,
    last: Transition,
}

impl<'a> Arrangement<'a> {
    fn sections(&self) -> &'a [GuideSection] {
        self.current.as_ref().map_or(&[], |g| g.sections)
    }

    fn destination(&self, index: usize, looping: Option<usize>) -> Option<usize> {
        if looping == Some(index) {
            Some(index)
        } else {
            (index + 1 < self.sections().len()).then_some(index + 1)
        }
    }

    fn linked(&self) -> Option<Uuid> {
        self.current.as_ref().and_then(|g| g.track_id)
    }
}

pub trait Sequencer {
    fn forget(&mut self, id: Uuid, slot: Slot);
    fn section_position(&self) -> Option<SectionPosition>;
    fn loop_section(&self) -> Option<usize>;
    fn phase(&self) -> Option<TrackPhase>;
    fn preview_count(&self) -> Option<(Count, u8)>;
    fn sync_pickup(&mut self);
    fn on_beat(&mut self, bar: bool);
}

impl Sequencer for Sampler<'_> {
    fn forget(&mut self, id: Uuid, slot: Slot) {
        let last = &mut self.arrangement.last;
        if slot == Slot::Track && last.track == Start(id)
            || slot == Slot::Guide && last.guide == Start(id)
        {
            *last = Transition::default();
        }
    }

    fn section_position(&self) -> Option<SectionPosition> {
        let a = &self.arrangement;
        let index = a.section?;
        Some(SectionPosition {
            index,
            bar: 1 + a.elapsed / u32::from(self.meter().beats_per_bar()),
            looping: a.looping == Some(index),
        })
    }

    fn loop_section(&self) -> Option<usize> {
        self.pending_jump()
            .map_or(self.arrangement.looping, |j| j.looping.then_some(j.index))
    }

    fn phase(&self) -> Option<TrackPhase> {
        let a = &self.arrangement;
        if a.section.is_some() {
            Some(TrackPhase::Section)
        } else if a.lead != 0 {
            Some(TrackPhase::CountIn)
        } else if self.backing.current.is_some() && self.backing.ended {
            Some(TrackPhase::Finished)
        } else if self.backing.current.is_some() || a.current.is_some() {
            Some(TrackPhase::Tail)
        } else {
            None
        }
    }

    fn preview_count(&self) -> Option<(Count, u8)> {
        let a = &self.arrangement;
        let remaining = self.meter().beats_per_bar() - self.position().beat;
        let mut section = a.section;
        let mut elapsed = a.elapsed;
        let jump = self.pending_jump();
        let looping = self.loop_section();
        let mut target = jump.map(|j| j.index);
        for beats in 1..=remaining {
            if let Some(index) = section {
                elapsed += 1;
                if elapsed == a.sections()[index].duration_beats as u32 {
                    section = target.take().or_else(|| a.destination(index, looping));
                    elapsed = 0;
                }
            } else if beats == remaining {
                section = target.take().or((a.lead == 1).then_some(0));
            }
            let outgoing = section
                .and_then(|index| {
                    let destination = target.or_else(|| a.destination(index, looping))?;
                    self.outgoing_count(index, elapsed, destination)
                })
                .and_then(|(count, beat)| (beat == 0).then_some(count));
            if beats == remaining {
                return self.preview_bar(outgoing).map(|count| (count, beats));
            }
            if let Some(count) = outgoing {
                if self.speech.bar_count.is_none() {
                    return Some((count, beats));
                }
            }
        }
        None
    }

    fn sync_pickup(&mut self) {
        let a = &self.arrangement;
        let target = self.pending_jump().and_then(|jump| {
            let index = a.section?;
            let remaining = a.sections()[index].duration_beats as u32 - a.elapsed;
            (jump.index != index + 1 && remaining as usize <= self.speech.count_beats(self.meter()))
                .then_some((jump.index, remaining))
        });
        if self.backing.pickup_section() == target.map(|(index, _)| index) {
            return;
        }
        self.backing.cancel_pickup();
        if let Some((index, beats)) = target {
            if let Some(position) = self.section_frame(index) {
                self.backing
                    .begin_pickup(index, position, self.clock.frames_until_beat(beats));
            }
        }
    }

    fn on_beat(&mut self, bar: bool) {
        let previous = self
            .guide_current()
            .map(|g| g.id)
            .zip(self.guide_current_section());
        let mut change = self.collect_changes(bar);
        let mut force_count = false;
        let mut jump = None;
        if bar {
            self.toggle(&mut change);
            if let Some(launch) = self.pending.launch.take() {
                self.override_changes(&mut change, launch.transition());
                self.applied(Slot::Coordinated);
                force_count = launch.guide_count_in;
                self.muted[Bus::Track as usize] = !launch.audible;
            }
            if self.clock.frame > 0 {
                jump = self.coordinated(&mut change);
            }
        }
        self.acknowledge_changes(change, bar);
        if let Some(meter) = change.meter {
            if meter != self.clock.meter {
                self.backing.cancel_pickup();
            }
            self.clock.meter = meter;
        }
        if let Some(bpm) = change.bpm {
            self.clock.bpm = bpm;
        }
        if let Some(key) = change.key {
            self.set_pitch(key);
        } else if change.bpm.is_some() {
            self.backing.tune(self.bpm(), self.key);
        }
        self.commit_pad(change.pad);
        let switched = change.guide != PendingSwitch::None || change.track != PendingSwitch::None;
        let mut count = if switched {
            self.switch(change, force_count)
        } else {
            None
        };
        let coordinated = jump.is_some();
        let due = match self.arrangement.section {
            Some(i) => {
                self.arrangement.elapsed + 1 == self.arrangement.sections()[i].duration_beats as u32
            }
            None => bar && self.clock.frame > 0,
        };
        if !coordinated && due {
            if let Some(target) = self.pending.jump.take() {
                match self.validate_jump(PendingSwitch::None, target) {
                    Ok(()) => jump = Some(target),
                    Err(reason) => {
                        self.replace(Slot::Jump);
                        self.emit(SamplerEvent::SectionJumpSkipped {
                            index: target.index,
                            reason,
                        });
                    }
                }
            }
        }
        if let Some(target) = jump {
            self.jump(target, coordinated);
            if coordinated || matches!(change.guide, Start(_)) {
                count = self.section_title(target.index);
            }
        } else if !switched
            || (change.guide == PendingSwitch::None
                && self.guide_current().is_some()
                && self.arrangement.linked().is_none())
        {
            count = self.advance(bar).or(count);
        }
        if bar && self.clock.frame > 0 && self.arrangement.lead <= 1 {
            count = self.speech.manual.take().or(count);
            self.applied(Slot::Count);
        }
        let a = &self.arrangement;
        let outgoing = a.section.and_then(|index| {
            let destination = self
                .pending_jump()
                .map(|j| j.index)
                .or_else(|| a.destination(index, a.looping))?;
            self.outgoing_count(index, a.elapsed, destination)
        });
        self.speech
            .begin_beat(self.position().beat, count, outgoing);
        self.section_events(previous);
    }
}

impl Sampler<'_> {
    fn section_title(&self, index: usize) -> Option<Count> {
        self.arrangement
            .sections()
            .get(index)
            .map(|s| self.speech.title(s.id))
    }

    fn preview_bar(&self, outgoing: Option<Count>) -> Option<Count> {
        if self.arrangement.lead > 2 {
            return None;
        }
        if let Some(count) = self.speech.manual {
            return Some(count);
        }
        match self.guide_pending() {
            Stop => None,
            Start(id) => {
                let guide = self.guide_get(id)?;
                let track = guide.track_id.and_then(|id| self.track_get(id));
                if track.is_some_and(|t| {
                    backing::anchor(t).unwrap() as f64 > self.clock.source_bar(t.bpm)
                }) {
                    return None;
                }
                Some(self.speech.title(guide.sections[0].id))
            }
            PendingSwitch::None if self.arrangement.lead == 2 => self.section_title(0),
            PendingSwitch::None => outgoing,
        }
    }

    fn pending_jump(&self) -> Option<SectionJump> {
        self.pending
            .jump
            .filter(|j| j.index < self.arrangement.sections().len())
    }

    fn outgoing_count(
        &self,
        index: usize,
        elapsed: u32,
        destination: usize,
    ) -> Option<(Count, usize)> {
        let a = &self.arrangement;
        let duration = a.sections().get(index)?.duration_beats as usize;
        let start = duration.checked_sub(self.speech.count_beats(self.meter()))?;
        let beat = (elapsed as usize).checked_sub(start)?;
        Some((self.section_title(destination)?, beat))
    }

    fn validate_jump(&self, guide: PendingSwitch, jump: SectionJump) -> Result<(), JumpError> {
        let guide = match guide {
            Start(id) => self.guide_get(id),
            Stop => None,
            PendingSwitch::None => self.guide_current(),
        }
        .ok_or(JumpError::NoGuide)?;
        guide
            .sections
            .get(jump.index)
            .ok_or(JumpError::UnknownSection)?;
        Ok(())
    }

    fn selection_conflicts(&self, change: Transition) -> bool {
        let Start(id) = change.guide else {
            return false;
        };
        self.guide_get(id)
            .and_then(|g| g.track_id)
            .is_some_and(|id| change.track != Start(id))
    }

    fn coordinated(&mut self, change: &mut Transition) -> Option<SectionJump> {
        let request = self.pending.change.take()?;
        let (merged, _) = self.pending.merged(*change, request.transition);
        let guide = if merged.track != PendingSwitch::None
            && merged.guide == PendingSwitch::None
            && self.arrangement.linked().is_some()
        {
            Stop
        } else {
            merged.guide
        };
        let result = if self.selection_conflicts(merged) {
            Err(JumpError::ConflictingTrack)
        } else {
            request
                .section
                .map_or(Ok(()), |jump| self.validate_jump(guide, jump))
        };
        if let Err(reason) = result {
            self.replace(Slot::Coordinated);
            self.emit(SamplerEvent::NextBarSkipped {
                id: request.id,
                reason,
            });
            return None;
        }
        if request.section.is_some() {
            if let Some(other) = self.pending.jump.take() {
                self.replace(Slot::Jump);
                self.emit(SamplerEvent::SectionJumpSkipped {
                    index: other.index,
                    reason: JumpError::Superseded,
                });
            }
        }
        self.override_changes(change, request.transition);
        self.applied(Slot::Coordinated);
        if let Some(mode) = request.click_mode {
            self.replace(Slot::Click);
            self.click.mode = mode;
        }
        self.emit(SamplerEvent::NextBarApplied { id: request.id });
        request.section
    }

    fn toggle(&mut self, change: &mut Transition) {
        if !std::mem::take(&mut self.pending.toggle) {
            return;
        }
        let selecting = matches!(change.track, Start(_)) || matches!(change.guide, Start(_));
        if selecting {
            self.arrangement.last = Transition {
                track: change.track,
                guide: change.guide,
                ..Default::default()
            };
        }
        if selecting
            || (change.track != Stop
                && change.guide != Stop
                && self.phase().is_some_and(|p| p != TrackPhase::Finished))
        {
            self.override_changes(
                change,
                Transition {
                    track: Stop,
                    guide: Stop,
                    ..Default::default()
                },
            );
        } else {
            change.overlay(self.arrangement.last);
        }
    }

    fn switch(&mut self, mut change: Transition, force_count: bool) -> Option<Count> {
        let old_link = self.arrangement.linked();
        if change.guide == Stop && change.track == PendingSwitch::None && old_link.is_some() {
            change.track = Stop;
        }
        if change.track != PendingSwitch::None
            && change.guide == PendingSwitch::None
            && old_link.is_some()
        {
            change.guide = Stop;
        }
        if change.guide != PendingSwitch::None {
            if let Some(old) = self.arrangement.current.take() {
                if self.arrangement.lead != 0 || self.arrangement.section.is_some() {
                    self.emit(SamplerEvent::GuideEnded { id: old.id });
                }
            }
            if self.arrangement.section.is_some() || change.guide == Stop {
                self.arrangement.looping = None;
            }
            self.arrangement.section = None;
            self.arrangement.elapsed = 0;
            self.arrangement.lead = 0;
            if let Start(id) = change.guide {
                self.arrangement.current = self.guide_get(id).cloned();
                self.emit(SamplerEvent::GuideStarted { id });
            }
        }
        let start_guide = matches!(change.guide, Start(_));
        let start_track = matches!(change.track, Start(_));
        if start_guide || start_track {
            self.arrangement.last = Transition {
                track: change.track,
                guide: change.guide,
                ..Default::default()
            };
        }
        if change.track != PendingSwitch::None {
            if let Some(track) = self.track_current() {
                if !self.backing.ended && (start_track || self.track_release_ms() == 0.0) {
                    self.emit(SamplerEvent::TrackEnded { id: track.id });
                }
            }
            self.backing.stop();
            if !start_guide && self.guide_current().is_none() {
                self.arrangement.lead = 0;
            }
        }
        if start_guide {
            self.arrangement.lead = 1;
        }
        if let Start(id) = change.track {
            let track = self.track_get(id).unwrap().clone();
            let anchor = backing::anchor(&track).unwrap() as f64;
            let source_bar = self.clock.source_bar(track.bpm);
            let count =
                start_guide || force_count || !self.speech.disabled || self.speech.manual.is_some();
            let bars = if count {
                (anchor / source_bar).ceil().max(1.0) as u64
            } else {
                0
            };
            if start_guide || self.guide_current().is_none() {
                self.arrangement.lead = bars;
            }
            let start = if count {
                anchor - (bars as f64 * source_bar).round()
            } else {
                anchor.min(0.0)
            };
            if !self.key_explicit {
                self.key = track.key;
            }
            self.backing.start(track, start, self.bpm(), self.key);
            self.emit(SamplerEvent::TrackStarted { id });
        }
        if self.arrangement.lead == 1 {
            Some(if force_count {
                Count(None)
            } else {
                self.section_title(0).unwrap_or(Count(None))
            })
        } else {
            None
        }
    }

    fn section_frame(&self, index: usize) -> Option<f64> {
        let track = self.track_current()?;
        if Some(track.id) != self.arrangement.linked() {
            return None;
        }
        let beats: i64 = self.arrangement.sections()[..index]
            .iter()
            .map(|s| i64::from(s.duration_beats))
            .sum();
        let beat = self.clock.source_bar(track.bpm) / f64::from(self.meter().beats_per_bar());
        Some(backing::anchor(track)? as f64 + (beats as f64 * beat).round())
    }

    fn advance(&mut self, bar: bool) -> Option<Count> {
        let a = &mut self.arrangement;
        if a.lead > 0 {
            if !bar {
                return None;
            }
            a.lead -= 1;
            if a.lead == 1 {
                return Some(self.section_title(0).unwrap_or(Count(None)));
            }
            if a.lead > 0 || a.current.is_none() {
                return None;
            }
            a.section = Some(0);
            a.elapsed = 0;
        } else if let Some(index) = a.section {
            a.elapsed += 1;
            if a.elapsed == a.sections()[index].duration_beats as u32 {
                a.elapsed = 0;
                a.section = a.destination(index, a.looping);
                if a.section == Some(index) {
                    if let Some(position) = self.section_frame(index) {
                        self.backing.seek(position);
                    }
                } else if a.section.is_none() {
                    let id = a.current.as_ref().unwrap().id;
                    self.emit(SamplerEvent::GuideEnded { id });
                }
            }
        }
        None
    }

    fn jump(&mut self, jump: SectionJump, coordinated: bool) {
        self.arrangement.lead = 0;
        self.arrangement.section = Some(jump.index);
        self.arrangement.looping = jump.looping.then_some(jump.index);
        self.arrangement.elapsed = 0;
        if let Some(position) = self.section_frame(jump.index) {
            self.backing.jump_to(position);
        }
        if !coordinated {
            self.applied(Slot::Jump);
            self.emit(SamplerEvent::SectionJumped { index: jump.index });
        }
    }

    fn section_events(&mut self, previous: Option<(Uuid, Uuid)>) {
        let current = self
            .guide_current()
            .map(|g| g.id)
            .zip(self.guide_current_section());
        if current != previous {
            self.emit(match current {
                Some((_, id)) => SamplerEvent::SectionChanged { id },
                None => SamplerEvent::SectionCleared,
            });
        }
        if let Some(index) = self.arrangement.section {
            for event in &self.arrangement.sections()[index].events {
                if event.offset_beats as u32 == self.arrangement.elapsed {
                    self.emit(SamplerEvent::Custom { id: event.id });
                }
            }
        }
    }
}

impl<'a> GuideSampler<'a> for Sampler<'a> {
    fn guide_register(&mut self, guide: Guide<'a>) -> Result<(), SamplerError> {
        self.ensure_open()?;
        guide.validate(self.track_list())?;
        if self.guide_get(guide.id).is_some() {
            return Err(SamplerError::DuplicateId(guide.id));
        }
        self.arrangement.guides.push(guide);
        Ok(())
    }
    fn guide_unregister(&mut self, id: Uuid) -> Result<(), SamplerError> {
        self.ensure_open()?;
        let i = find(self.guide_list(), id, |v| v.id)?;
        if self.reserved(Slot::Guide, id) || self.guide_current().is_some_and(|g| g.id == id) {
            return Err(SamplerError::AssetInUse(id));
        }
        self.arrangement.guides.remove(i);
        self.forget(id, Slot::Guide);
        Ok(())
    }
    fn guide_list(&self) -> &[Guide<'a>] {
        &self.arrangement.guides
    }
    fn guide_get(&self, id: Uuid) -> Option<&Guide<'a>> {
        self.guide_list().iter().find(|g| g.id == id)
    }
    fn guide_switch(&mut self, id: Option<Uuid>) -> Result<(), SamplerError> {
        self.schedule(
            Transition {
                guide: id.into(),
                ..Default::default()
            },
            Slot::Guide,
        )
    }
    fn guide_pending(&self) -> PendingSwitch {
        self.pending_switch(Slot::Guide)
    }
    fn guide_current(&self) -> Option<&Guide<'a>> {
        self.arrangement.current.as_ref()
    }
    fn guide_jump_section(&mut self, id: Uuid) -> Result<(), SamplerError> {
        self.ensure_open()?;
        let guide = self.guide_current().ok_or(SamplerError::NoActiveGuide)?;
        let index = find(guide.sections, id, |s| s.id)?;
        self.playback(PlaybackCommand::Jump(SectionJump {
            index,
            looping: false,
        }))
    }
    fn guide_pending_section(&self) -> Option<Uuid> {
        self.arrangement
            .sections()
            .get(self.pending.jump?.index)
            .map(|s| s.id)
    }
    fn guide_current_section(&self) -> Option<Uuid> {
        self.arrangement
            .sections()
            .get(self.arrangement.section?)
            .map(|s| s.id)
    }
    fn guide_set_loop(&mut self, enabled: bool) {
        if self.closed() {
            return;
        }
        let beats = u32::from(self.meter().beats_per_bar());
        let a = &mut self.arrangement;
        a.looping = enabled.then(|| {
            let Some(i) = a.section else { return 0 };
            if a.looping != Some(i)
                && i + 1 < a.sections().len()
                && a.elapsed + beats + 1 >= a.sections()[i].duration_beats as u32
            {
                i + 1
            } else {
                i
            }
        });
    }
    fn guide_loop(&self) -> bool {
        self.arrangement.looping.is_some()
    }
    fn guide_set_gain_db(&mut self, db: f32) {
        if !self.closed() {
            self.speech.gain.set(db);
        }
    }
    fn guide_gain_db(&self) -> f32 {
        self.speech.gain.db
    }
}
