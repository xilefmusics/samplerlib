mod interface;

pub use interface::*;

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::Router;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod browser;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use browser::Router;

use std::collections::VecDeque;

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
