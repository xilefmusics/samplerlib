use super::*;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

type Open<'a, S, T> =
    dyn FnMut(&OutputTarget, Callback<S>) -> Result<(T, Option<NonZeroU32>), OutputError> + 'a;

struct Stream<T> {
    interface: InterfaceId,
    channels: u16,
    preferred: Option<NonZeroU32>,
    negotiated: Option<NonZeroU32>,
    signal: Arc<Signal>,
    _handle: T,
}

impl<T> Stream<T> {
    fn matches(&self, target: &OutputTarget) -> bool {
        self.interface == target.interface
            && self.channels == target.routing.channels()
            && self.preferred == target.preferred_buffer_frames
    }
}

pub struct Worker<S, T> {
    mixer: Arc<Mixer<S>>,
    sender: SyncSender<Message>,
    report: Arc<Mutex<Report>>,
    plan: Option<Arc<OutputPlan>>,
    streams: Vec<Stream<T>>,
    active: Option<Arc<Signal>>,
}

fn targets(plan: &OutputPlan) -> impl Iterator<Item = &OutputTarget> {
    std::iter::once(plan.primary()).chain(plan.fallbacks())
}

impl<S, T> Worker<S, T> {
    pub fn new(
        mixer: Arc<Mixer<S>>,
        sender: SyncSender<Message>,
        report: Arc<Mutex<Report>>,
    ) -> Self {
        Self {
            mixer,
            sender,
            report,
            plan: None,
            streams: Vec::new(),
            active: None,
        }
    }

    pub fn run(
        mut self,
        receiver: Receiver<Message>,
        mut open: impl FnMut(&OutputTarget, Callback<S>) -> Result<(T, Option<NonZeroU32>), OutputError>,
    ) {
        loop {
            let missing = self
                .plan
                .as_ref()
                .is_some_and(|plan| self.streams.len() < 1 + plan.fallbacks().len());
            let message = if missing {
                receiver.recv_timeout(Duration::from_millis(500))
            } else {
                receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match message {
                Ok(Message::Configure(plan, reply)) => {
                    let result = self.configure(plan, &mut open);
                    let _ = reply.send(result);
                }
                Ok(Message::Wake) => self.handle_errors(),
                Err(RecvTimeoutError::Timeout) => {
                    let plan = self.plan.clone().unwrap();
                    for target in targets(&plan) {
                        let _ = self.prepare(target, &mut open);
                        if self.active.is_none() {
                            self.select(&plan);
                        }
                    }
                }
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.mixer.switch(self.active.as_deref(), None);
    }

    fn prepare(
        &mut self,
        target: &OutputTarget,
        open: &mut Open<'_, S, T>,
    ) -> Result<(), OutputError> {
        if self.ready(target).is_some() {
            return Ok(());
        }
        let signal = Arc::new(Signal::new(self.sender.clone()));
        let callback = Callback {
            mixer: self.mixer.clone(),
            signal: signal.clone(),
        };
        let (handle, negotiated) = open(target, callback)?;
        if signal.lost() {
            return Err(OutputError::Unavailable(target.interface));
        }
        self.streams.push(Stream {
            interface: target.interface,
            channels: target.routing.channels(),
            preferred: target.preferred_buffer_frames,
            negotiated,
            signal,
            _handle: handle,
        });
        Ok(())
    }

    fn ready(&self, target: &OutputTarget) -> Option<&Stream<T>> {
        self.streams
            .iter()
            .find(|stream| stream.matches(target) && !stream.signal.lost())
    }

    fn configure(
        &mut self,
        plan: Arc<OutputPlan>,
        open: &mut Open<'_, S, T>,
    ) -> Result<(), OutputError> {
        let primary = self.prepare(plan.primary(), open);
        if self.plan.is_some() {
            primary?;
        } else if let Err(error) = primary {
            if !plan
                .fallbacks()
                .iter()
                .any(|target| self.prepare(target, open).is_ok())
            {
                return Err(error);
            }
        }
        self.select(&plan);
        self.streams
            .retain(|stream| targets(&plan).any(|target| stream.matches(target)));
        for target in plan.fallbacks() {
            let _ = self.prepare(target, open);
        }
        self.plan = Some(plan);
        Ok(())
    }

    fn select(&mut self, plan: &OutputPlan) {
        let selected = targets(plan)
            .find_map(|target| self.ready(target).map(|stream| (stream, &target.routing)));
        let state = match selected {
            Some((stream, _)) => OutputState::Playing {
                interface: stream.interface,
                buffer_frames: stream.negotiated,
            },
            None => OutputState::WaitingForInterface,
        };
        self.mixer.switch(
            self.active.as_deref(),
            selected.map(|(stream, routing)| (stream.signal.as_ref(), routing)),
        );
        self.active = selected.map(|(stream, _)| stream.signal.clone());
        self.report.lock().unwrap().set_state(state);
    }

    fn handle_errors(&mut self) {
        for index in (0..self.streams.len()).rev() {
            let stream = &self.streams[index];
            if stream.signal.take_underrun() {
                self.report
                    .lock()
                    .unwrap()
                    .emit(OutputEvent::Underrun(stream.interface));
            }
            if stream.signal.lost() {
                let removed = self.streams.swap_remove(index);
                self.report
                    .lock()
                    .unwrap()
                    .emit(OutputEvent::InterfaceLost(removed.interface));
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &removed.signal))
                {
                    self.select(&self.plan.clone().unwrap());
                }
            }
        }
    }
}
