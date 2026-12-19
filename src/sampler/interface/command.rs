use super::{
    Bpm, ClickMode, ClickSampler, GuideSampler, Key, Meter, PadSampler, SamplerControl,
    SamplerError, TrackSampler, Transition, Uuid,
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::num::NonZeroUsize;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SamplerCommand {
    Playback(super::PlaybackCommand),
    Transition(Transition),
    SetBpm(Bpm),
    SetKey(Key),
    SetMeter(Meter),
    ClickSetActive(bool),
    ClickSetMode(ClickMode),
    ClickSetGainDb(f32),
    TrackSwitch(Option<Uuid>),
    TrackSetAttackMs(f32),
    TrackSetReleaseMs(f32),
    TrackSetGainDb(f32),
    GuideSwitch(Option<Uuid>),
    GuideJumpSection(Uuid),
    GuideSetLoop(bool),
    GuideSetGainDb(f32),
    PadSwitch(Option<Uuid>),
    PadSetActive(bool),
    PadSetAttackMs(f32),
    PadSetReleaseMs(f32),
    PadSetBrightness(f32),
    PadSetGainDb(f32),
}

impl SamplerCommand {
    pub fn apply<'assets, S>(self, sampler: &mut S) -> Result<(), SamplerError>
    where
        S: SamplerControl
            + ClickSampler<'assets>
            + TrackSampler<'assets>
            + GuideSampler<'assets>
            + PadSampler<'assets>
            + ?Sized,
    {
        sampler.validate_command(self)?;
        match self {
            Self::Playback(command) => return sampler.playback(command),
            Self::Transition(transition) => {
                transition.validate(
                    sampler.track_list(),
                    sampler.guide_list(),
                    sampler.pad_list(),
                )?;
                return sampler.schedule_transition(transition);
            }
            Self::SetBpm(bpm) => sampler.set_bpm(bpm),
            Self::SetKey(key) => sampler.set_key(key),
            Self::SetMeter(meter) => sampler.set_meter(meter),
            Self::ClickSetActive(active) => sampler.click_set_active(active),
            Self::ClickSetMode(mode) => sampler.click_set_mode(mode),
            Self::ClickSetGainDb(db) => sampler.click_set_gain_db(db),
            Self::TrackSwitch(id) => return sampler.track_switch(id),
            Self::TrackSetAttackMs(ms) => sampler.track_set_attack_ms(ms),
            Self::TrackSetReleaseMs(ms) => sampler.track_set_release_ms(ms),
            Self::TrackSetGainDb(db) => sampler.track_set_gain_db(db),
            Self::GuideSwitch(id) => return sampler.guide_switch(id),
            Self::GuideJumpSection(id) => return sampler.guide_jump_section(id),
            Self::GuideSetLoop(enabled) => sampler.guide_set_loop(enabled),
            Self::GuideSetGainDb(db) => sampler.guide_set_gain_db(db),
            Self::PadSwitch(id) => return sampler.pad_switch(id),
            Self::PadSetActive(active) => sampler.pad_set_active(active),
            Self::PadSetAttackMs(ms) => sampler.pad_set_attack_ms(ms),
            Self::PadSetReleaseMs(ms) => sampler.pad_set_release_ms(ms),
            Self::PadSetBrightness(value) => sampler.pad_set_brightness(value),
            Self::PadSetGainDb(db) => sampler.pad_set_gain_db(db),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CommandId(u64);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueuedCommand {
    pub id: CommandId,
    pub command: SamplerCommand,
}

pub struct SamplerController {
    producer: Producer<QueuedCommand>,
    next_id: u64,
}

impl SamplerController {
    pub fn try_send(&mut self, command: SamplerCommand) -> Result<CommandId, SamplerError> {
        if self.producer.is_abandoned() {
            return Err(SamplerError::ControllerDisconnected);
        }
        let id = CommandId(self.next_id);
        self.producer
            .push(QueuedCommand { id, command })
            .map_err(|_| SamplerError::CommandQueueFull)?;
        self.next_id = self.next_id.wrapping_add(1);
        Ok(id)
    }
}

pub struct SamplerCommands {
    consumer: Consumer<QueuedCommand>,
    controller: Option<SamplerController>,
}

impl SamplerCommands {
    pub fn new(capacity: NonZeroUsize) -> Self {
        let (producer, consumer) = RingBuffer::new(capacity.get());
        Self {
            consumer,
            controller: Some(SamplerController {
                producer,
                next_id: 1,
            }),
        }
    }

    pub fn controller(&mut self) -> Option<SamplerController> {
        self.controller.take()
    }

    pub fn pending_count(&self) -> usize {
        self.consumer.slots()
    }

    pub fn try_recv(&mut self) -> Option<QueuedCommand> {
        self.consumer.pop().ok()
    }

    pub fn drain(&mut self) -> impl Iterator<Item = QueuedCommand> + '_ {
        let count = self.pending_count();
        std::iter::from_fn(|| self.try_recv()).take(count)
    }
}
