use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub const BLOCK_FRAMES: usize = 1024;

pub struct Signal {
    active: AtomicBool,
    lost: AtomicBool,
    underrun: AtomicBool,
    worker: SyncSender<Message>,
}

impl Signal {
    pub fn new(worker: SyncSender<Message>) -> Self {
        Self {
            active: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            underrun: AtomicBool::new(false),
            worker,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire) && !self.lost()
    }

    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub fn disconnect(&self) {
        if !self.lost.swap(true, Ordering::Release) {
            let _ = self.worker.try_send(Message::Wake);
        }
    }

    pub fn underrun(&self) {
        if self.active.load(Ordering::Acquire) && !self.underrun.swap(true, Ordering::Release) {
            let _ = self.worker.try_send(Message::Wake);
        }
    }

    pub fn take_underrun(&self) -> bool {
        self.underrun.swap(false, Ordering::Acquire)
    }
}

struct RenderState<S> {
    source: Option<S>,
    routing: Option<Routing>,
    scratch: Box<[[StereoFrame; BLOCK_FRAMES]; 4]>,
}

pub struct Mixer<S>(spin::mutex::SpinMutex<RenderState<S>, spin::Yield>);

impl<S> Mixer<S> {
    pub fn new(source: S) -> Self {
        Self(spin::mutex::SpinMutex::new(RenderState {
            source: Some(source),
            routing: None,
            scratch: Box::new([[[0.; 2]; BLOCK_FRAMES]; 4]),
        }))
    }

    pub fn switch(&self, previous: Option<&Signal>, next: Option<(&Signal, &Routing)>) {
        let routing = next.map(|(_, routing)| routing.clone());
        let mut state = self.0.lock();
        if let Some(signal) = previous {
            signal.active.store(false, Ordering::Release);
        }
        let old = std::mem::replace(&mut state.routing, routing);
        if let Some((signal, _)) = next {
            signal.active.store(true, Ordering::Release);
        }
        drop(state);
        drop(old);
    }

    pub fn take_source(&self) -> S {
        self.0.lock().source.take().unwrap()
    }
}

pub struct Callback<S> {
    pub mixer: Arc<Mixer<S>>,
    pub signal: Arc<Signal>,
}

impl<S: AudioSource> Callback<S> {
    pub fn write(&self, output: &mut [f32]) {
        if !self.signal.is_active() {
            output.fill(0.);
            return;
        }
        let Some(mut state) = self.mixer.0.try_lock() else {
            output.fill(0.);
            self.signal.underrun();
            return;
        };
        if !self.signal.active.load(Ordering::Relaxed) {
            output.fill(0.);
            return;
        }
        let RenderState {
            source,
            routing,
            scratch,
        } = &mut *state;
        let (Some(source), Some(routing)) = (source.as_mut(), routing) else {
            output.fill(0.);
            return;
        };
        let width = usize::from(routing.channels());
        if !output.len().is_multiple_of(width) {
            output.fill(0.);
            self.signal.underrun();
            return;
        }
        let [click, guide, track, pad] = scratch.as_mut();
        for chunk in output.chunks_mut(BLOCK_FRAMES * width) {
            let frames = chunk.len() / width;
            let block = AudioBlock::new(
                &mut click[..frames],
                &mut guide[..frames],
                &mut track[..frames],
                &mut pad[..frames],
            )
            .unwrap();
            routing.render_and_mix(source, block, chunk).unwrap();
        }
    }
}
