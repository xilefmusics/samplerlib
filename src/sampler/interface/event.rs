use super::{CommandId, QueuedCommand, SamplerCommand, SamplerError, Uuid};
use rtrb::{Consumer, Producer, RingBuffer};
use std::cell::RefCell;
use std::num::NonZeroUsize;
use std::sync::atomic::{fence, AtomicUsize, Ordering};
use std::sync::mpsc::TryRecvError;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandRejection {
    NotFound(Uuid),
    AssetInUse(Uuid),
    NoActiveGuide,
    EmptyTransition,
    ConflictingTrack(Uuid),
    Superseded,
    InvalidCommand,
}

impl From<&SamplerError> for CommandRejection {
    fn from(error: &SamplerError) -> Self {
        match error {
            SamplerError::NotFound(id) => Self::NotFound(*id),
            SamplerError::AssetInUse(id) => Self::AssetInUse(*id),
            SamplerError::NoActiveGuide => Self::NoActiveGuide,
            SamplerError::EmptyTransition => Self::EmptyTransition,
            SamplerError::ConflictingTrack(id) => Self::ConflictingTrack(*id),
            _ => Self::InvalidCommand,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SamplerEvent {
    Playing,
    Paused,
    Stopped,
    SectionCleared,
    SectionJumped {
        index: usize,
    },
    SectionJumpSkipped {
        index: usize,
        reason: super::JumpError,
    },
    NextBarApplied {
        id: u64,
    },
    NextBarSkipped {
        id: u64,
        reason: super::JumpError,
    },
    CommandApplied {
        id: CommandId,
    },
    CommandRejected {
        id: CommandId,
        reason: CommandRejection,
    },
    Custom {
        id: Uuid,
    },
    SectionChanged {
        id: Uuid,
    },
    Beat,
    Bar,
    TrackStarted {
        id: Uuid,
    },
    TrackEnded {
        id: Uuid,
    },
    GuideStarted {
        id: Uuid,
    },
    GuideEnded {
        id: Uuid,
    },
    PadStarted {
        id: Uuid,
    },
    PadStopped {
        id: Uuid,
    },
    ClickStarted,
    ClickStopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimedSamplerEvent {
    pub frame: u64,
    pub event: SamplerEvent,
}

pub struct SamplerEvents {
    producer: Producer<TimedSamplerEvent>,
    receiver: Option<SamplerEventReceiver>,
    dropped: Arc<AtomicUsize>,
}

impl SamplerEvents {
    pub fn new(capacity: NonZeroUsize) -> Self {
        let (producer, consumer) = RingBuffer::new(capacity.get());
        let dropped = Arc::new(AtomicUsize::new(0));
        Self {
            producer,
            receiver: Some(SamplerEventReceiver {
                consumer: RefCell::new(consumer),
                dropped: Arc::clone(&dropped),
            }),
            dropped,
        }
    }

    pub fn listen(&mut self) -> Option<SamplerEventReceiver> {
        self.receiver.take()
    }

    #[must_use]
    pub fn acknowledge(
        &mut self,
        frame: u64,
        queued: QueuedCommand,
        result: Result<(), SamplerError>,
    ) -> Option<CommandId> {
        let id = queued.id;
        let event = match result {
            Err(error) => SamplerEvent::CommandRejected {
                id,
                reason: (&error).into(),
            },
            Ok(()) => match queued.command {
                SamplerCommand::Playback(
                    super::PlaybackCommand::Jump(_)
                    | super::PlaybackCommand::Launch(_)
                    | super::PlaybackCommand::ApplyChanges(_)
                    | super::PlaybackCommand::CountIn(_),
                )
                | SamplerCommand::Transition(_)
                | SamplerCommand::ClickSetMode(_)
                | SamplerCommand::SetBpm(_)
                | SamplerCommand::SetKey(_)
                | SamplerCommand::SetMeter(_)
                | SamplerCommand::TrackSwitch(_)
                | SamplerCommand::GuideSwitch(_)
                | SamplerCommand::GuideJumpSection(_)
                | SamplerCommand::PadSwitch(_) => return Some(id),
                _ => SamplerEvent::CommandApplied { id },
            },
        };
        self.emit(frame, event);
        None
    }

    pub fn emit(&mut self, frame: u64, event: SamplerEvent) {
        if self.receiver.is_some() || self.producer.is_abandoned() {
            return;
        }
        if self
            .producer
            .push(TimedSamplerEvent { frame, event })
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct SamplerEventReceiver {
    consumer: RefCell<Consumer<TimedSamplerEvent>>,
    dropped: Arc<AtomicUsize>,
}

impl SamplerEventReceiver {
    pub fn dropped_events(&self) -> usize {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn try_recv(&self) -> Result<TimedSamplerEvent, TryRecvError> {
        let mut consumer = self.consumer.borrow_mut();
        if consumer.is_abandoned() {
            fence(Ordering::Acquire);
            consumer.pop().map_err(|_| TryRecvError::Disconnected)
        } else {
            consumer.pop().map_err(|_| TryRecvError::Empty)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn recv(&self) -> Result<TimedSamplerEvent, std::sync::mpsc::RecvError> {
        loop {
            match self.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Disconnected) => return Err(std::sync::mpsc::RecvError),
                Err(TryRecvError::Empty) => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }
}
