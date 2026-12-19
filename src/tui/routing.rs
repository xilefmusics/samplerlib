use super::{
    command, panel, Frame, Line, Paragraph, Rect, SamplerSnapshot, Stylize, TrackPhase,
    TransportState,
};
use samplerlib::router::{AudioInterface, AudioOutput, Bus, OutputPlan, Route, Routing};
use std::error::Error;

pub fn capacity(device: &AudioInterface) -> u16 {
    device.channel_counts.iter().copied().max().unwrap_or(0)
}

pub fn stream_width(device: &AudioInterface, routes: &[Route], minimum: u16) -> Result<u16, u16> {
    let required = routes
        .iter()
        .map(|r| r.channel + 1)
        .max()
        .unwrap_or(1)
        .max(minimum);
    device
        .channel_counts
        .iter()
        .copied()
        .filter(|&n| n >= required)
        .min()
        .ok_or(required)
}

pub fn apply(
    router: &mut impl AudioOutput,
    device: &AudioInterface,
    input: &str,
) -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = input.split_whitespace().skip(1).collect();
    if args == ["reset"] {
        router.set_plan(crate::output_plan(device)?)?;
        return Ok(());
    }
    let usage = "Use route <bus> <channel>, route <bus> <left> <right> or route <bus> off";
    let (name, outputs) = args.split_first().ok_or(usage)?;
    let bus = command::bus(name)?;
    let plan = router.plan().ok_or("Missing output plan")?;
    let mut target = plan.primary().clone();
    let mut routes = target.routing.routes().to_vec();
    routes.retain(|route| route.bus != bus);
    let max = capacity(device);
    let channel = |value: &str| {
        value
            .parse::<u16>()
            .ok()
            .filter(|&n| n > 0 && n <= max)
            .map(|n| n - 1)
            .ok_or_else(|| format!("Use an output channel from 1 to {max}"))
    };
    match outputs {
        ["off"] => {}
        [mono] => routes.push(Route::mono(bus, channel(mono)?)),
        [left, right] => {
            let (left, right) = (channel(left)?, channel(right)?);
            if left == right {
                return Err("Use two different channels or one for mono".into());
            }
            routes.extend([
                Route {
                    bus,
                    channel: left,
                    left_gain: 1.0,
                    right_gain: 0.0,
                },
                Route {
                    bus,
                    channel: right,
                    left_gain: 0.0,
                    right_gain: 1.0,
                },
            ]);
        }
        _ => return Err(usage.into()),
    }
    let channels = stream_width(device, &routes, target.routing.channels())
        .map_err(|_| "No supported output configuration")?;
    target.routing = Routing::new(channels, routes)?;
    router.set_plan(OutputPlan::new(target, plan.fallbacks().to_vec())?)?;
    Ok(())
}

fn side(route: &Route) -> &'static str {
    match (route.left_gain, route.right_gain) {
        (1.0, 0.0) => "L",
        (0.0, 1.0) => "R",
        _ => "M",
    }
}

pub fn destination(routing: &Routing, bus: Bus) -> String {
    let routes: Vec<_> = routing
        .routes()
        .iter()
        .filter(|r| r.bus == bus)
        .map(|r| format!("{}{}", side(r), r.channel + 1))
        .collect();
    if routes.is_empty() {
        "off".into()
    } else {
        routes.join(" ")
    }
}

fn active(state: &SamplerSnapshot, bus: Bus) -> bool {
    state.transport == TransportState::Playing
        && !state.muted[bus as usize]
        && state.gain_db[bus as usize] != f32::NEG_INFINITY
        && match bus {
            Bus::Click => state.click_loaded && state.click_active,
            Bus::Guide => state.guide_enabled,
            Bus::Track => {
                state.current_track.is_some() && state.phase != Some(TrackPhase::Finished)
            }
            Bus::Pad => state.pad_active,
        }
}

pub fn draw(
    frame: &mut Frame,
    area: Rect,
    device: &AudioInterface,
    routing: &Routing,
    state: &SamplerSnapshot,
    scroll: &mut usize,
) {
    let total = usize::from(capacity(device));
    let height = usize::from(area.height.saturating_sub(6));
    *scroll = (*scroll).min(total.saturating_sub(height));
    let mut block = panel(format!(" Channels · {total} "));
    if height < total {
        block = block.title_bottom(" PgUp/PgDn ");
    }
    let compact = area.width < 27;
    let widths = if compact { [6, 6, 4, 4] } else { [6, 6, 6, 5] };
    let mut lines = vec![
        Line::from(format!(" {}", device.name)).bold(),
        Line::from(format!(" {} ch stream · 48 kHz", routing.channels())).cyan(),
        Line::from(" M mono · dim inactive").gray(),
        Line::from(if compact {
            " # Click Guide Trk Pad"
        } else {
            " # Click Guide Track Pad"
        })
        .bold(),
    ];
    for index in *scroll..total.min(*scroll + height) {
        let mut line = Line::from(format!("{:>2}", index + 1).cyan());
        for (bus, width) in Bus::ALL.into_iter().zip(widths) {
            let route = routing
                .routes()
                .iter()
                .find(|r| r.bus == bus && usize::from(r.channel) == index);
            let label = format!("{:^width$}", route.map_or("·", side));
            line.push_span(if route.is_none() || !active(state, bus) {
                label.dark_gray()
            } else {
                label.green().bold()
            });
        }
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}
