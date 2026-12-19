use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use ratatui::Frame;
use samplerlib::router::{AudioInterface, AudioOutput, OutputEvent, OutputState, Routing};
use samplerlib::sampler::{
    CommandId, SamplerController, SamplerEvent, SamplerEventReceiver, SamplerObserver,
    SamplerSnapshot, TrackPhase, TransportState, SAMPLE_RATE,
};

use super::Arrangement;

mod command;
mod interfaces;
mod mixer;
mod routing;
#[cfg(test)]
mod tests;

pub fn run(
    router: &mut impl AudioOutput,
    mut controller: SamplerController,
    mut observer: SamplerObserver,
    events: SamplerEventReceiver,
    guide: Option<&Arrangement>,
    device: &AudioInterface,
) -> io::Result<()> {
    let mut ui = Ui::new(guide, device);
    let mut dropped = 0;
    let result = ratatui::try_init().and_then(|mut terminal| loop {
        let state = observer.snapshot();
        while let Some(event) = router.try_event() {
            let (color, message) = match event {
                OutputEvent::StateChanged(OutputState::Playing { .. }) => {
                    (Color::Green, "Output connected")
                }
                OutputEvent::StateChanged(OutputState::WaitingForInterface) => {
                    (Color::Yellow, "Waiting for output")
                }
                OutputEvent::StateChanged(OutputState::Stopped) => {
                    (Color::Yellow, "Output stopped")
                }
                OutputEvent::InterfaceLost(_) => (Color::Red, "Output disconnected"),
                OutputEvent::Underrun(_) => (Color::Red, "Audio underrun"),
            };
            ui.log(state.position.frame, color, message);
        }
        loop {
            match events.try_recv() {
                Ok(event) => ui.sampler_event(event.frame, event.event),
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => break,
            }
        }
        let total = events.dropped_events();
        if total > dropped {
            ui.log(
                state.position.frame,
                Color::Red,
                format!("{} events dropped", total - dropped),
            );
            dropped = total;
        }
        if state.transport == TransportState::Stopped {
            return Ok(());
        }
        let plan = router
            .plan()
            .ok_or_else(|| io::Error::other("Missing output plan"))?;
        terminal.draw(|frame| ui.draw(frame, &state, &plan.primary().routing))?;
        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Release
                    && ui.handle(key, &observer.snapshot(), &mut controller, router)
                {
                    return Ok(());
                }
            }
        }
    });
    result.and(ratatui::try_restore())
}

#[derive(PartialEq)]
enum View {
    Sections,
    Help,
    Channels,
    Interfaces,
}

struct Ui<'a> {
    guide: Option<&'a Arrangement>,
    device: AudioInterface,
    interfaces: Vec<AudioInterface>,
    view: View,
    scroll: usize,
    follow: bool,
    input: String,
    cursor: usize,
    history: VecDeque<String>,
    recalled: usize,
    pending: VecDeque<(CommandId, String)>,
    events: VecDeque<Line<'static>>,
}

impl<'a> Ui<'a> {
    fn new(guide: Option<&'a Arrangement>, device: &AudioInterface) -> Self {
        Self {
            guide,
            device: device.clone(),
            interfaces: Vec::new(),
            view: if guide.is_some() {
                View::Sections
            } else {
                View::Help
            },
            scroll: 0,
            follow: true,
            input: String::new(),
            cursor: 0,
            history: VecDeque::new(),
            recalled: 0,
            pending: VecDeque::new(),
            events: VecDeque::new(),
        }
    }

    fn log(&mut self, frame: u64, color: Color, message: impl Into<String>) {
        if self.events.len() == 256 {
            self.events.pop_front();
        }
        let ms = frame / u64::from(SAMPLE_RATE / 1000);
        let timestamp = format!("{:02}:{:02}.{:03}  ", ms / 60000, ms / 1000 % 60, ms % 1000);
        self.events.push_back(Line::from(vec![
            timestamp.dark_gray(),
            message.into().fg(color),
        ]));
    }

    fn sampler_event(&mut self, frame: u64, event: SamplerEvent) {
        use SamplerEvent::*;
        let (color, text) = match event {
            Beat => (Color::DarkGray, "· Beat".into()),
            Bar => (Color::Cyan, "◆ Bar".into()),
            TrackStarted { .. } => (Color::Green, "Track started".into()),
            TrackEnded { .. } => (Color::Yellow, "Track ended".into()),
            GuideStarted { .. } => (Color::Green, "Guide started".into()),
            GuideEnded { .. } => (Color::Yellow, "Guide ended".into()),
            PadStarted { .. } => (Color::Green, "Pad started".into()),
            PadStopped { .. } => (Color::Yellow, "Pad stopped".into()),
            SectionChanged { id } => {
                let name = self
                    .guide
                    .and_then(|g| {
                        g.sections
                            .iter()
                            .position(|s| s.id == id)
                            .map(|i| format!("{}  {}", i + 1, g.names[i]))
                    })
                    .unwrap_or_default();
                (Color::LightCyan, format!("Section {name}"))
            }
            SectionJumped { index } => {
                (Color::LightCyan, format!("Jumped to section {}", index + 1))
            }
            SectionJumpSkipped { reason, .. } => (Color::Red, format!("Jump skipped · {reason:?}")),
            CommandApplied { id } | CommandRejected { id, .. } => {
                let name = self
                    .pending
                    .iter()
                    .position(|(key, _)| *key == id)
                    .and_then(|i| self.pending.remove(i))
                    .map(|(_, name)| name)
                    .unwrap_or_else(|| format!("{id:?}"));
                if let CommandRejected { reason, .. } = event {
                    (Color::Red, format!("{reason:?} · {name}"))
                } else {
                    (Color::Green, format!("Applied · {name}"))
                }
            }
            _ => (Color::White, format!("{event:?}")),
        };
        self.log(frame, color, text);
    }

    fn submit(
        &mut self,
        state: &SamplerSnapshot,
        controller: &mut SamplerController,
        router: &mut impl AudioOutput,
    ) -> bool {
        let input = self.input.trim().to_owned();
        self.input.clear();
        self.cursor = 0;
        self.recalled = 0;
        if input.is_empty() {
            return false;
        }
        self.history.push_front(input.clone());
        self.history.truncate(50);
        let frame = state.position.frame;
        let normalized = input.to_lowercase();
        match normalized.as_str() {
            "quit" | "exit" | "q" => return true,
            "help" | "?" | "sections" | "channels" => {
                self.view = match normalized.as_str() {
                    "channels" => View::Channels,
                    "sections" if self.guide.is_some() => View::Sections,
                    "sections" => {
                        self.log(frame, Color::Yellow, "Guide needs --guide-json");
                        View::Help
                    }
                    _ => View::Help,
                };
                self.follow = true;
            }
            "interfaces" | "interface" => match router.interfaces() {
                Ok(devices) => {
                    self.interfaces = devices;
                    self.view = View::Interfaces;
                    self.follow = true;
                }
                Err(error) => self.log(frame, Color::Red, error.to_string()),
            },
            line if line.split_whitespace().next() == Some("interface") => {
                match interfaces::switch(router, &self.device, &self.interfaces, line) {
                    Ok(device) => {
                        self.log(frame, Color::Green, format!("Output · {}", device.name));
                        self.device = device;
                    }
                    Err(error) => self.log(frame, Color::Red, error.to_string()),
                }
            }
            line if line.split_whitespace().next() == Some("route") => {
                match routing::apply(router, &self.device, line) {
                    Ok(()) => self.log(frame, Color::Green, format!("Applied · {input}")),
                    Err(error) => self.log(frame, Color::Red, error.to_string()),
                }
            }
            _ => {
                let command = match command::parse(&input, self.guide, state) {
                    Ok(command) => command,
                    Err(error) => {
                        self.log(frame, Color::Red, error);
                        return false;
                    }
                };
                match controller.try_send(command) {
                    Ok(id) => {
                        self.log(frame, Color::Yellow, format!("Queued · {input}"));
                        self.pending.push_front((id, input));
                        self.pending.truncate(256);
                    }
                    Err(error) => self.log(frame, Color::Red, error.to_string()),
                }
            }
        }
        false
    }

    fn handle(
        &mut self,
        key: KeyEvent,
        state: &SamplerSnapshot,
        controller: &mut SamplerController,
        router: &mut impl AudioOutput,
    ) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return matches!(key.code, KeyCode::Char('c' | 'd'));
        }
        match key.code {
            KeyCode::Enter => return self.submit(state, controller, router),
            KeyCode::Char(c) if !c.is_control() && self.input.len() < 512 => {
                self.input.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            KeyCode::Left | KeyCode::Backspace if self.cursor > 0 => {
                self.cursor = self.input.floor_char_boundary(self.cursor - 1);
                if key.code == KeyCode::Backspace {
                    self.input.remove(self.cursor);
                }
            }
            KeyCode::Right if self.cursor < self.input.len() => {
                self.cursor = self.input.ceil_char_boundary(self.cursor + 1)
            }
            KeyCode::Delete if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Up | KeyCode::Down => {
                self.recalled = if key.code == KeyCode::Up {
                    (self.recalled + 1).min(self.history.len())
                } else {
                    self.recalled.saturating_sub(1)
                };
                self.input = self
                    .recalled
                    .checked_sub(1)
                    .map(|i| self.history[i].clone())
                    .unwrap_or_default();
                self.cursor = self.input.len();
            }
            KeyCode::Esc => {
                self.input.clear();
                self.cursor = 0;
                self.recalled = 0;
                self.view = if self.guide.is_some() {
                    View::Sections
                } else {
                    View::Help
                };
                self.follow = true;
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                self.follow = false;
                self.scroll = if key.code == KeyCode::PageUp {
                    self.scroll.saturating_sub(1)
                } else {
                    self.scroll + 1
                };
            }
            _ => {}
        }
        false
    }

    fn draw(&mut self, frame: &mut Frame, state: &SamplerSnapshot, routing: &Routing) {
        use Constraint::{Fill, Length, Min};
        let [header, body, footer] =
            Layout::vertical([Length(1), Min(0), Length(1)]).areas(frame.area());
        let mixer_width = if body.width >= 72 && body.height >= 17 {
            (body.width / 4).clamp(24, 32)
        } else {
            0
        };
        let [left, middle, right] =
            Layout::horizontal([Fill(1), Length(mixer_width), Fill(1)]).areas(body);
        let [details, prompt] = Layout::vertical([Min(0), Length(3)]).areas(left);
        let transport = match state.transport {
            TransportState::Playing => " ▶ PLAYING ".black().on_green(),
            TransportState::Paused => " Ⅱ PAUSED ".black().on_yellow(),
            _ => " STOPPED ".black().on_gray(),
        };
        let header_line = Line::from(vec![
            " SAMPLER ".black().on_cyan().bold(),
            transport.bold(),
            format!(
                "  {} BPM   {}   {}   ",
                state.bpm.value(),
                state.key,
                state.meter
            )
            .bold(),
            format!(
                "Bar {}   Beat {}",
                state.position.bar + 1,
                state.position.beat + 1
            )
            .cyan(),
            match state.phase {
                Some(TrackPhase::CountIn) => "   COUNT IN".yellow(),
                _ if state.section.is_some_and(|s| s.looping) => "   LOOP".yellow(),
                _ => Span::default(),
            },
        ]);
        frame.render_widget(header_line, header);
        self.draw_details(frame, details, state, routing);
        self.draw_prompt(frame, prompt);
        if mixer_width > 0 {
            mixer::draw(frame, middle, state, routing);
        }
        let height = right.height.saturating_sub(2) as usize;
        let lines: Vec<_> = self
            .events
            .iter()
            .skip(self.events.len().saturating_sub(height))
            .cloned()
            .collect();
        let events = Paragraph::new(lines).wrap(Wrap { trim: true });
        let scroll = events
            .line_count(right.width.saturating_sub(2))
            .saturating_sub(height);
        frame.render_widget(
            events.scroll((scroll as u16, 0)).block(panel(" Events ")),
            right,
        );
        frame.render_widget(
            Line::from(vec![
                " help ".cyan().bold(),
                "interfaces ".cyan().bold(),
                "channels  ".cyan().bold(),
                "↑↓ ".cyan(),
                "history  ".gray(),
                "Esc ".cyan(),
                "back  ".gray(),
                "Ctrl+C ".cyan(),
                "quit  ".gray(),
                format!("{} ch · ", routing::capacity(&self.device)).cyan(),
                self.device.name.as_str().gray(),
            ]),
            footer,
        );
    }

    fn draw_details(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        state: &SamplerSnapshot,
        routing: &Routing,
    ) {
        if matches!(self.view, View::Channels | View::Interfaces) {
            if self.follow {
                self.scroll = 0;
            }
            if self.view == View::Interfaces {
                interfaces::draw(
                    frame,
                    area,
                    &self.interfaces,
                    self.device.id,
                    &mut self.scroll,
                );
            } else {
                routing::draw(frame, area, &self.device, routing, state, &mut self.scroll);
            }
            return;
        }
        let height = area.height.saturating_sub(2) as usize;
        let current = state.section.map(|s| s.index);
        let guide = self.guide.filter(|_| self.view == View::Sections);
        let count = guide.map_or(command::HELP.len(), |g| g.sections.len());
        let max = count.saturating_sub(height);
        if self.follow {
            self.scroll = if guide.is_some() {
                current.unwrap_or(0).saturating_sub(height / 2)
            } else {
                0
            };
        }
        self.scroll = self.scroll.min(max);
        let start = self.scroll;
        let mut block = panel(" Commands ");
        let mut lines = Vec::new();
        if let Some(guide) = guide {
            block = panel(format!(" Sections · {} ", guide.id));
            for i in start..count.min(start + height) {
                let active = current == Some(i);
                let queued = state.pending_section == Some(guide.sections[i].id);
                let marker = if state.loop_section == Some(i) {
                    "↻"
                } else if queued {
                    "→"
                } else if active {
                    "▶"
                } else {
                    " "
                };
                let bars =
                    guide.sections[i].duration_beats / i32::from(state.meter.beats_per_bar());
                let progress = match state.section {
                    Some(s) if active => format!("{}/{bars}", s.bar),
                    _ => format!("{bars} bars"),
                };
                let name = &guide.names[i];
                let row = if area.width < 34 {
                    Line::from(format!(" {marker}{:>2} {name}  {progress}", i + 1))
                } else {
                    Line::from(format!(" {marker} {:>2}  {name}  ·  {progress}", i + 1))
                };
                lines.push(if queued {
                    row.yellow().bold()
                } else if active {
                    row.cyan().bold()
                } else {
                    row
                });
            }
        } else {
            for (name, description) in command::HELP.iter().skip(start).take(height) {
                let mut row = Line::from(format!(" {name}").cyan());
                let space = usize::from(area.width).saturating_sub(row.width() + 3);
                if space > description.chars().count() {
                    row.push_span(format!("{description:>space$}"));
                }
                lines.push(row);
            }
        }
        if height > 0 && height < count {
            block = block.title_bottom(format!(
                " PgUp/PgDn  {}–{}/{} ",
                start + 1,
                start + height,
                count
            ));
        }
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_prompt(&self, frame: &mut Frame, area: Rect) {
        let block = panel(" Command ").border_style(Color::Cyan);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width < 3 || inner.height == 0 {
            return;
        }
        let width = Line::from(&self.input[..self.cursor]).width() as u16;
        let scroll = width.saturating_sub(inner.width - 3);
        let [prefix, text] =
            Layout::horizontal([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
        frame.render_widget("› ".cyan().bold(), prefix);
        if self.input.is_empty() {
            let hint = if self.view == View::Interfaces {
                "interface 2"
            } else if self.view == View::Channels {
                "route click 1"
            } else if text.width < 25 {
                "type help"
            } else if self.guide.is_some() {
                "jump 2  ·  loop  ·  help"
            } else {
                "pause  ·  bpm 96  ·  help"
            };
            frame.render_widget(hint.dark_gray(), text);
        } else {
            frame.render_widget(
                Paragraph::new(self.input.as_str()).scroll((0, scroll)),
                text,
            );
        }
        frame.set_cursor_position((text.x + width - scroll, text.y));
    }
}

fn panel(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::bordered()
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Color::DarkGray)
        .title(title.into().bold().white())
}
