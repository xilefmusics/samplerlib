use super::{
    AudioBlock, AudioInterface, AudioOutput, AudioSource, InterfaceId, OutputError, OutputEvent,
    OutputPlan, OutputState, OutputTarget, Routing, StartError, StereoFrame, SAMPLE_RATE,
};
use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

mod device;
mod render;
mod worker;

use render::{Callback, Mixer, Signal};
use worker::Worker;

#[derive(Default)]
struct Report {
    state: OutputState,
    events: VecDeque<OutputEvent>,
}

impl Report {
    fn emit(&mut self, event: OutputEvent) {
        if self.events.len() == 64 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn set_state(&mut self, state: OutputState) {
        if self.state != state {
            self.state = state;
            self.emit(OutputEvent::StateChanged(state));
        }
    }
}

enum Message {
    Configure(Arc<OutputPlan>, SyncSender<Result<(), OutputError>>),
    Wake,
    Stop,
}

struct Playback<S> {
    mixer: Arc<Mixer<S>>,
    sender: SyncSender<Message>,
    thread: JoinHandle<()>,
}

impl<S> Playback<S> {
    fn configure(&self, plan: Arc<OutputPlan>) -> Result<(), OutputError> {
        let (reply, result) = mpsc::sync_channel(1);
        let stopped = || OutputError::Backend("Output worker stopped".into());
        self.sender
            .send(Message::Configure(plan, reply))
            .map_err(|_| stopped())?;
        result.recv().map_err(|_| stopped())?
    }

    fn stop(self) -> S {
        let _ = self.sender.send(Message::Stop);
        let _ = self.thread.join();
        self.mixer.take_source()
    }
}

pub struct Router<S> {
    plan: Option<Arc<OutputPlan>>,
    playback: Option<Playback<S>>,
    report: Arc<Mutex<Report>>,
}

impl<S> Default for Router<S> {
    fn default() -> Self {
        Self {
            plan: None,
            playback: None,
            report: Arc::default(),
        }
    }
}

impl<S> Router<S> {
    pub fn new() -> Self {
        Self::default()
    }
}

impl<S: AudioSource + 'static> Router<S> {
    fn start_with<T: Send + 'static>(
        &mut self,
        source: S,
        open: impl FnMut(&OutputTarget, Callback<S>) -> Result<(T, Option<NonZeroU32>), OutputError>
            + Send
            + 'static,
    ) -> Result<(), StartError<S>> {
        if self.playback.is_some() {
            return Err(StartError {
                error: OutputError::AlreadyStarted,
                source,
            });
        }
        let Some(plan) = &self.plan else {
            return Err(StartError {
                error: OutputError::MissingPlan,
                source,
            });
        };
        let mixer = Arc::new(Mixer::new(source));
        let (sender, receiver) = mpsc::sync_channel(4);
        let worker = Worker::new(mixer.clone(), sender.clone(), self.report.clone());
        let thread = thread::Builder::new()
            .name("router".into())
            .spawn(move || worker.run(receiver, open))
            .map_err(|error| StartError {
                error: OutputError::Backend(error.to_string()),
                source: mixer.take_source(),
            })?;
        let playback = Playback {
            mixer,
            sender,
            thread,
        };
        if let Err(error) = playback.configure(plan.clone()) {
            return Err(StartError {
                error,
                source: playback.stop(),
            });
        }
        self.playback = Some(playback);
        Ok(())
    }
}

impl<S: AudioSource + 'static> AudioOutput for Router<S> {
    type Source = S;

    fn interfaces(&self) -> Result<Vec<AudioInterface>, OutputError> {
        device::interfaces()
    }

    fn start(&mut self, source: S) -> Result<(), StartError<S>> {
        self.start_with(source, device::open)
    }

    fn set_plan(&mut self, plan: OutputPlan) -> Result<(), OutputError> {
        let plan = Arc::new(plan);
        if let Some(playback) = &self.playback {
            playback.configure(plan.clone())?;
        }
        self.plan = Some(plan);
        Ok(())
    }

    fn plan(&self) -> Option<&OutputPlan> {
        self.plan.as_deref()
    }

    fn state(&self) -> OutputState {
        self.report.lock().unwrap().state
    }

    fn try_event(&mut self) -> Option<OutputEvent> {
        self.report.lock().unwrap().events.pop_front()
    }

    fn stop(&mut self) -> Option<S> {
        let source = self.playback.take()?.stop();
        self.report.lock().unwrap().set_state(OutputState::Stopped);
        Some(source)
    }
}

impl<S> Drop for Router<S> {
    fn drop(&mut self) {
        if let Some(playback) = self.playback.take() {
            playback.stop();
        }
    }
}

#[cfg(test)]
mod tests;
