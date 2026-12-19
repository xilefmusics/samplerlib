use super::{
    panel, Frame, Layout, Line, Paragraph, Rect, SamplerSnapshot, Span, Stylize, TrackPhase,
};
use ratatui::layout::Constraint::Min;
use samplerlib::router::{Bus, Routing};

pub fn draw(frame: &mut Frame, area: Rect, state: &SamplerSnapshot, routing: &Routing) {
    let heights = match area.height {
        17 => [5, 4, 4, 4],
        18 => [6, 4, 4, 4],
        _ => [6, 4, 5, 4],
    };
    let [pad, click, track, guide] = Layout::vertical(heights.map(Min)).areas(area);

    let pad_status = if state.current_pad.is_none() {
        "none"
    } else if state.pad_playing {
        "on"
    } else if state.pad_active {
        "fading"
    } else {
        "off"
    };
    let track_status = if state.track_toggle_pending {
        "queued"
    } else if state.current_track.is_none() {
        "off"
    } else if state.phase == Some(TrackPhase::Finished) {
        "ended"
    } else {
        "on"
    };
    let click_status = if state.click_loaded {
        switch(state.click_active)
    } else {
        "none"
    };
    for (bus, rect, status) in [
        (Bus::Pad, pad, pad_status),
        (Bus::Click, click, click_status),
        (Bus::Track, track, track_status),
        (Bus::Guide, guide, switch(state.guide_enabled)),
    ] {
        let index = bus as usize;
        let mut title = Line::from(vec![
            format!(" {bus:?} ").bold(),
            match status {
                "on" => status.green(),
                "queued" | "fading" => status.yellow(),
                _ => status.gray(),
            },
            Span::raw(" "),
        ]);
        if state.muted[index] {
            title.push_span(" MUTED ".black().on_yellow());
        }
        let width = usize::from(rect.width - 4);
        let row = |label: &str, value: String| {
            let space = width.saturating_sub(label.len());
            Line::from(vec![
                format!(" {label}").gray(),
                format!("{value:>space$}").cyan(),
            ])
        };
        let db = state.gain_db[index];
        let volume = 10f32.powf(db / 20.0);
        let expanded = match bus {
            Bus::Pad => 7,
            Bus::Track => 6,
            Bus::Click | Bus::Guide => 5,
        };
        let mut lines = if rect.height >= expanded {
            vec![
                row("Volume", format!("{volume:.2}")),
                row("Gain", format!("{db:.1} dB")),
            ]
        } else {
            vec![row(&format!("Vol {volume:.2}"), format!("{db:.1} dB"))]
        };
        match bus {
            Bus::Pad => lines.push(row("Brightness", format!("{:.2}", state.pad_brightness))),
            Bus::Click => lines.push(row("Mode", state.click_mode.to_string())),
            Bus::Guide => {
                let target = state
                    .loop_section
                    .map_or_else(|| "off".into(), |i| format!("Section {}", i + 1));
                lines.push(row("Loop", target));
            }
            Bus::Track => {}
        }
        if matches!(bus, Bus::Pad | Bus::Track) {
            let (attack, release) = if bus == Bus::Pad {
                (state.pad_attack_ms, state.pad_release_ms)
            } else {
                (state.track_attack_ms, state.track_release_ms)
            };
            if lines.len() + 4 <= usize::from(rect.height) {
                lines.push(row("Attack", format!("{attack} ms")));
                lines.push(row("Release", format!("{release} ms")));
            } else {
                lines.push(row("A/R", format!("{attack}/{release} ms")));
            }
        }
        let outputs = super::routing::destination(routing, bus);
        let block = panel(title).title_bottom(
            Line::from(format!(" Out {outputs} "))
                .cyan()
                .right_aligned(),
        );
        frame.render_widget(Paragraph::new(lines).block(block), rect);
    }
}

fn switch(enabled: bool) -> &'static str {
    if enabled {
        "on"
    } else {
        "off"
    }
}
