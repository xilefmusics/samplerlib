use super::{AudioInterface, AudioSource, InterfaceId, OutputError, OutputPlan, StartError};
use std::num::NonZeroU32;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum OutputState {
    #[default]
    Stopped,
    Playing {
        interface: InterfaceId,
        buffer_frames: Option<NonZeroU32>,
    },
    WaitingForInterface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputEvent {
    InterfaceLost(InterfaceId),
    StateChanged(OutputState),
    Underrun(InterfaceId),
}

pub trait AudioOutput {
    type Source: AudioSource + 'static;

    fn interfaces(&self) -> Result<Vec<AudioInterface>, OutputError>;
    fn start(&mut self, source: Self::Source) -> Result<(), StartError<Self::Source>>;
    fn set_plan(&mut self, plan: OutputPlan) -> Result<(), OutputError>;
    fn plan(&self) -> Option<&OutputPlan>;
    fn state(&self) -> OutputState;
    fn try_event(&mut self) -> Option<OutputEvent>;
    fn stop(&mut self) -> Option<Self::Source>;
}
