use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Bpm,
    Key,
    Meter,
    Track,
    Guide,
    Pad,
    Jump,
    Bundle,
    Click,
    Count,
    Coordinated,
}

const FIELDS: [Slot; 6] = [
    Slot::Bpm,
    Slot::Key,
    Slot::Meter,
    Slot::Track,
    Slot::Guide,
    Slot::Pad,
];

#[derive(Default)]
pub struct Pending {
    pub plain: Transition,
    bundle: Transition,
    pub jump: Option<SectionJump>,
    pub toggle: bool,
    pub change: Option<BarChange>,
    pub launch: Option<Launch>,
    ids: [Option<CommandId>; Slot::Coordinated as usize + 1],
}

impl Pending {
    pub fn merged(&self, mut change: Transition, priority: Transition) -> (Transition, bool) {
        let cancel_bundle = FIELDS
            .iter()
            .any(|&s| priority.includes(s) && self.bundle.includes(s));
        if cancel_bundle {
            for slot in FIELDS {
                if self.bundle.includes(slot) {
                    change.copy_field(Transition::default(), slot);
                }
            }
        }
        change.overlay(priority);
        (change, cancel_bundle)
    }
}

impl Transition {
    fn switch(self, slot: Slot) -> PendingSwitch {
        match slot {
            Slot::Guide => self.guide,
            Slot::Track => self.track,
            Slot::Pad => self.pad,
            _ => PendingSwitch::None,
        }
    }

    fn includes(self, slot: Slot) -> bool {
        match slot {
            Slot::Bpm => self.bpm.is_some(),
            Slot::Key => self.key.is_some(),
            Slot::Meter => self.meter.is_some(),
            _ => self.switch(slot) != PendingSwitch::None,
        }
    }

    fn copy_field(&mut self, from: Self, slot: Slot) {
        match slot {
            Slot::Bpm => self.bpm = from.bpm,
            Slot::Key => self.key = from.key,
            Slot::Meter => self.meter = from.meter,
            Slot::Track => self.track = from.track,
            Slot::Guide => self.guide = from.guide,
            Slot::Pad => self.pad = from.pad,
            _ => {}
        }
    }

    pub fn overlay(&mut self, other: Self) {
        for slot in FIELDS {
            if other.includes(slot) {
                self.copy_field(other, slot);
            }
        }
    }
}

impl Launch {
    pub fn transition(self) -> Transition {
        Transition {
            bpm: Some(self.bpm),
            meter: Some(self.meter),
            track: PendingSwitch::Start(self.track),
            guide: self.guide.into(),
            ..Default::default()
        }
    }
}

impl Sampler<'_> {
    pub fn send(&mut self, command: SamplerCommand) -> Result<(), SamplerError> {
        command.apply(self)
    }
}

pub trait Scheduling {
    fn drain_commands(&mut self);
    fn replace(&mut self, slot: Slot);
    fn applied(&mut self, slot: Slot);
    fn finish(&mut self);
    fn checked(&self, change: Transition) -> Result<Transition, SamplerError>;
    fn schedule(&mut self, change: Transition, source: Slot) -> Result<(), SamplerError>;
    fn pending_switch(&self, slot: Slot) -> PendingSwitch;
    fn reserved(&self, slot: Slot, id: Uuid) -> bool;
    fn set_pitch(&mut self, key: Key);
    fn block_changes(&mut self);
    fn collect_changes(&mut self, bar: bool) -> Transition;
    fn override_changes(&mut self, change: &mut Transition, priority: Transition);
    fn acknowledge_changes(&mut self, change: Transition, bar: bool);
}

impl Scheduling for Sampler<'_> {
    fn drain_commands(&mut self) {
        let n = self
            .commands
            .as_ref()
            .map_or(0, SamplerCommands::pending_count);
        for _ in 0..n {
            let Some(queued) = self.commands.as_mut().and_then(SamplerCommands::try_recv) else {
                break;
            };
            let result = self.send(queued.command);
            let Some(events) = &mut self.events else {
                continue;
            };
            if let Some(id) = events.acknowledge(self.clock.frame, queued, result) {
                use SamplerCommand::*;
                let slot = match queued.command {
                    Playback(PlaybackCommand::Jump(_)) => Slot::Jump,
                    Playback(PlaybackCommand::Launch(_) | PlaybackCommand::ApplyChanges(_)) => {
                        Slot::Coordinated
                    }
                    Playback(PlaybackCommand::CountIn(_)) => Slot::Count,
                    Transition(_) => Slot::Bundle,
                    SetBpm(_) => Slot::Bpm,
                    SetKey(_) => Slot::Key,
                    SetMeter(_) => Slot::Meter,
                    TrackSwitch(_) => Slot::Track,
                    GuideSwitch(_) => Slot::Guide,
                    GuideJumpSection(_) => Slot::Jump,
                    PadSwitch(_) => Slot::Pad,
                    ClickSetMode(_) => Slot::Click,
                    _ => unreachable!(),
                };
                self.pending.ids[slot as usize] = Some(id);
            }
        }
    }

    fn replace(&mut self, slot: Slot) {
        if let Some(id) = self.pending.ids[slot as usize].take() {
            self.emit(SamplerEvent::CommandRejected {
                id,
                reason: CommandRejection::Superseded,
            });
        }
    }

    fn applied(&mut self, slot: Slot) {
        if let Some(id) = self.pending.ids[slot as usize].take() {
            self.emit(SamplerEvent::CommandApplied { id });
        }
    }

    fn finish(&mut self) {
        self.transport = TransportState::Stopped;
        self.stopping = false;
        for slot in FIELDS.into_iter().chain([
            Slot::Jump,
            Slot::Bundle,
            Slot::Click,
            Slot::Count,
            Slot::Coordinated,
        ]) {
            self.replace(slot);
        }
        self.pending = Pending::default();
        self.emit(SamplerEvent::Stopped);
    }

    fn checked(&self, mut change: Transition) -> Result<Transition, SamplerError> {
        self.ensure_open()?;
        change.validate(self.track_list(), self.guide_list(), self.pad_list())?;
        if change.bpm.is_some_and(|b| !valid_bpm(b)) {
            return Err(SamplerError::InvalidBpm);
        }
        if let PendingSwitch::Start(id) = change.guide {
            if let Some(track) = self.guide_get(id).and_then(|g| g.track_id) {
                change.track = PendingSwitch::Start(track);
            }
        }
        Ok(change)
    }

    fn schedule(&mut self, change: Transition, source: Slot) -> Result<(), SamplerError> {
        let change = self.checked(change)?;
        if source == Slot::Bundle
            || FIELDS
                .iter()
                .any(|&s| change.includes(s) && self.pending.bundle.includes(s))
        {
            self.replace(Slot::Bundle);
            self.pending.bundle = Transition::default();
        }
        if change.guide != PendingSwitch::None {
            if let PendingSwitch::Start(id) = self.pending.plain.guide {
                if self.guide_get(id).is_some_and(|g| g.track_id.is_some()) {
                    self.pending.plain.track = PendingSwitch::None;
                }
            }
            self.replace(Slot::Jump);
            self.pending.jump = None;
        }
        if change.track != PendingSwitch::None && change.guide == PendingSwitch::None {
            if let PendingSwitch::Start(id) = self.pending.plain.guide {
                if self.guide_get(id).is_some_and(|g| g.track_id.is_some()) {
                    self.replace(Slot::Guide);
                    self.pending.plain.guide = PendingSwitch::None;
                }
            }
        }
        for slot in FIELDS {
            if change.includes(slot) {
                self.replace(slot);
                self.pending.plain.copy_field(
                    if source == Slot::Bundle {
                        Transition::default()
                    } else {
                        change
                    },
                    slot,
                );
            }
        }
        if source == Slot::Bundle {
            self.pending.bundle = change;
        }
        Ok(())
    }

    fn pending_switch(&self, slot: Slot) -> PendingSwitch {
        if let Some(launch) = self.pending.launch {
            if launch.transition().includes(slot) {
                return launch.transition().switch(slot);
            }
        }
        if self.pending.bundle.includes(slot) {
            self.pending.bundle.switch(slot)
        } else {
            self.pending.plain.switch(slot)
        }
    }

    fn reserved(&self, slot: Slot, id: Uuid) -> bool {
        let target = PendingSwitch::Start(id);
        self.pending.plain.switch(slot) == target
            || self.pending.bundle.switch(slot) == target
            || self
                .pending
                .change
                .is_some_and(|c| c.transition.switch(slot) == target)
            || self
                .pending
                .launch
                .is_some_and(|l| l.transition().switch(slot) == target)
    }

    fn set_pitch(&mut self, key: Key) {
        self.key_explicit = true;
        self.key = key;
        self.pads.set_key(key);
        self.backing.tune(self.clock.bpm, key);
    }

    fn block_changes(&mut self) {
        if self.clock.timing == Timing::Sampler {
            if let Some(key) = self.pending.plain.key.take() {
                self.set_pitch(key);
                self.applied(Slot::Key);
            }
        }
        if self.transport == TransportState::Idle && self.pending.plain.pad != PendingSwitch::None {
            let pad = std::mem::take(&mut self.pending.plain.pad);
            self.commit_pad(pad);
            self.applied(Slot::Pad);
        }
    }

    fn collect_changes(&mut self, bar: bool) -> Transition {
        let mut result = Transition::default();
        for slot in FIELDS {
            if self.pending.plain.includes(slot)
                && (bar
                    || slot == Slot::Pad
                    || self.clock.timing == Timing::Musical
                        && matches!(slot, Slot::Bpm | Slot::Key))
            {
                result.copy_field(self.pending.plain, slot);
                self.pending.plain.copy_field(Transition::default(), slot);
            }
        }
        if bar {
            result.overlay(self.pending.bundle);
            if let Some(mode) = self.click.pending.take() {
                self.click.mode = mode;
            }
        }
        result
    }

    fn override_changes(&mut self, change: &mut Transition, priority: Transition) {
        let (merged, cancel_bundle) = self.pending.merged(*change, priority);
        if cancel_bundle {
            self.replace(Slot::Bundle);
            self.pending.bundle = Transition::default();
        }
        for slot in FIELDS {
            if priority.includes(slot) {
                self.replace(slot);
            }
        }
        *change = merged;
    }

    fn acknowledge_changes(&mut self, change: Transition, bar: bool) {
        for slot in FIELDS {
            if change.includes(slot) {
                self.applied(slot);
            }
        }
        if bar {
            self.pending.bundle = Transition::default();
            self.applied(Slot::Bundle);
            self.applied(Slot::Click);
        }
    }
}

impl SamplerControl for Sampler<'_> {
    fn validate_command(&self, command: SamplerCommand) -> Result<(), SamplerError> {
        use SamplerCommand::*;
        if command == Playback(PlaybackCommand::Stop) {
            return Ok(());
        }
        self.ensure_open()?;
        match command {
            SetBpm(bpm) if !valid_bpm(bpm) => Err(SamplerError::InvalidBpm),
            ClickSetMode(mode) if !self.click.allows(mode) => Err(SamplerError::InvalidClickMode),
            TrackSetAttackMs(v) | TrackSetReleaseMs(v) | PadSetAttackMs(v) | PadSetReleaseMs(v)
                if !valid_ms(v) =>
            {
                Err(SamplerError::InvalidParameter)
            }
            PadSetBrightness(v) if !v.is_finite() => Err(SamplerError::InvalidParameter),
            ClickSetGainDb(v) | TrackSetGainDb(v) | GuideSetGainDb(v) | PadSetGainDb(v)
                if !valid_db(v) =>
            {
                Err(SamplerError::InvalidParameter)
            }
            PadSetActive(true) if self.pad_current().is_none() => {
                Err(SamplerError::InvalidParameter)
            }
            _ => Ok(()),
        }
    }

    fn playback(&mut self, command: PlaybackCommand) -> Result<(), SamplerError> {
        use PlaybackCommand::*;
        if command == Stop && self.closed() {
            return Ok(());
        }
        self.ensure_open()?;
        match command {
            Start if self.transport != TransportState::Playing => {
                self.transport = TransportState::Playing;
                self.emit(SamplerEvent::Playing);
            }
            Pause if self.transport == TransportState::Playing => {
                self.transport = TransportState::Paused;
                self.emit(SamplerEvent::Paused);
                if self.stopping {
                    self.finish();
                }
            }
            Stop if self.transport == TransportState::Playing => self.stopping = true,
            Stop => self.finish(),
            Start | Pause => {}
            SetMuted(bus, muted) => self.muted[bus as usize] = muted,
            SetVolume(bus, value) => {
                if !(0.0..=1.0).contains(&value) {
                    return Err(SamplerError::InvalidParameter);
                }
                let db = 20.0 * value.log10();
                match bus {
                    Bus::Click => self.click.gain = Gain { value, db },
                    Bus::Guide => self.speech.gain = Gain { value, db },
                    Bus::Track => self.backing.gain = Gain { value, db },
                    Bus::Pad => self.pads.set_gain(value, db),
                }
            }
            SetGuideEnabled(enabled) => self.speech.disabled = !enabled,
            CountIn(id) => {
                if let Some(id) = id {
                    if self.cue_get(id).is_none() {
                        return Err(SamplerError::NotFound(id));
                    }
                }
                self.replace(Slot::Count);
                self.speech.manual = Some(Count(id));
            }
            ToggleTrack => self.pending.toggle ^= true,
            Jump(jump) => {
                if jump.index > u32::MAX as usize {
                    return Err(SamplerError::InvalidParameter);
                }
                self.replace(Slot::Jump);
                self.pending.jump = Some(jump);
            }
            ApplyChanges(mut change) => {
                if change.transition != Transition::default() {
                    change.transition = self.checked(change.transition)?;
                } else if change.click_mode.is_none() && change.section.is_none() {
                    return Err(SamplerError::EmptyTransition);
                }
                if change.section.is_some()
                    && (change.transition.guide == PendingSwitch::Stop
                        || change.transition.track == PendingSwitch::Stop)
                {
                    return Err(SamplerError::InvalidParameter);
                }
                if change.click_mode.is_some_and(|m| !self.click.allows(m)) {
                    return Err(SamplerError::InvalidClickMode);
                }
                if self.pending.change.is_some() || self.pending.launch.is_some() {
                    return Err(SamplerError::Busy);
                }
                self.pending.change = Some(change);
            }
            Launch(launch) => {
                self.checked(launch.transition())?;
                if self.pending.launch.is_some() || self.pending.change.is_some() {
                    return Err(SamplerError::Busy);
                }
                self.pending.launch = Some(launch);
                self.muted[Bus::Track as usize] = true;
                self.set_key(launch.key);
                self.start()?;
            }
        }
        Ok(())
    }

    fn set_bpm(&mut self, bpm: Bpm) {
        let _ = self.schedule(
            Transition {
                bpm: Some(bpm),
                ..Default::default()
            },
            Slot::Bpm,
        );
    }
    fn bpm(&self) -> Bpm {
        self.clock.bpm
    }
    fn pending_bpm(&self) -> Option<Bpm> {
        self.pending
            .launch
            .map(|l| l.bpm)
            .or(self.pending.bundle.bpm)
            .or(self.pending.plain.bpm)
    }
    fn set_key(&mut self, key: Key) {
        let _ = self.schedule(
            Transition {
                key: Some(key),
                ..Default::default()
            },
            Slot::Key,
        );
    }
    fn key(&self) -> Key {
        self.key
    }
    fn pending_key(&self) -> Option<Key> {
        self.pending.bundle.key.or(self.pending.plain.key)
    }
    fn set_meter(&mut self, meter: Meter) {
        let _ = self.schedule(
            Transition {
                meter: Some(meter),
                ..Default::default()
            },
            Slot::Meter,
        );
    }
    fn meter(&self) -> Meter {
        self.clock.meter
    }
    fn pending_meter(&self) -> Option<Meter> {
        self.pending
            .launch
            .map(|l| l.meter)
            .or(self.pending.bundle.meter)
            .or(self.pending.plain.meter)
    }
    fn position(&self) -> TransportPosition {
        self.clock.position()
    }
    fn schedule_transition(&mut self, transition: Transition) -> Result<(), SamplerError> {
        self.schedule(transition, Slot::Bundle)
    }
    fn observer(&mut self) -> Option<SamplerObserver> {
        let state = self.snapshot();
        self.snapshots
            .get_or_insert_with(|| SamplerSnapshots::new(state))
            .observer()
    }
    fn controller(&mut self) -> Option<SamplerController> {
        self.commands
            .get_or_insert_with(|| SamplerCommands::new(NonZeroUsize::new(128).unwrap()))
            .controller()
    }
    fn listen(&mut self) -> Option<SamplerEventReceiver> {
        self.events
            .get_or_insert_with(|| SamplerEvents::new(NonZeroUsize::new(256).unwrap()))
            .listen()
    }
}
