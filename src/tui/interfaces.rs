use super::{panel, routing, Frame, Line, Paragraph, Rect, Stylize, Wrap};
use samplerlib::router::{AudioInterface, AudioOutput, InterfaceId, OutputPlan, Routing};
use std::error::Error;

pub fn switch(
    router: &mut impl AudioOutput,
    current: &AudioInterface,
    listed: &[AudioInterface],
    input: &str,
) -> Result<AudioInterface, Box<dyn Error>> {
    let args: Vec<_> = input.split_whitespace().collect();
    let (selector, reset) = match args.as_slice() {
        ["interface", selector] => (*selector, false),
        ["interface", selector, "reset"] => (*selector, true),
        _ => return Err("Use interface <number or default> [reset]".into()),
    };
    let available = router.interfaces()?;
    let device = if selector == "default" {
        available.iter().find(|d| d.is_default)
    } else {
        let devices = if listed.is_empty() {
            &available
        } else {
            listed
        };
        let selection = selector
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|index| devices.get(index))
            .ok_or("Unknown output. Type interfaces to list outputs")?;
        available.iter().find(|d| d.id == selection.id)
    }
    .ok_or("Output unavailable. Type interfaces to refresh")?;

    let plan = router.plan().ok_or("Missing output plan")?;
    let routes = plan.primary().routing.routes();
    let next = if reset || routes == crate::output_plan(current)?.primary().routing.routes() {
        crate::output_plan(device)?
    } else {
        let width = routing::stream_width(device, routes, 1).map_err(|required| {
            format!(
                "Mix needs {required} channels. Use interface {selector} reset for the default mix"
            )
        })?;
        let mut target = plan.primary().clone();
        target.interface = device.id;
        target.routing = Routing::new(width, routes.to_vec())?;
        OutputPlan::new(target, vec![])?
    };
    router.set_plan(next)?;
    Ok(device.clone())
}

pub fn draw(
    frame: &mut Frame,
    area: Rect,
    devices: &[AudioInterface],
    selected: InterfaceId,
    scroll: &mut usize,
) {
    let mut lines = Vec::new();
    if devices.is_empty() {
        lines.push(Line::from("No 48 kHz outputs").yellow());
    }
    for (i, device) in devices.iter().enumerate() {
        let active = device.id == selected;
        let marker = if active { "▶" } else { " " };
        let default = if device.is_default { " · default" } else { "" };
        let title = format!(
            "{marker} {}  {} ch{default}",
            i + 1,
            routing::capacity(device)
        );
        lines.push(if active {
            title.green().bold().into()
        } else {
            title.cyan().into()
        });
        lines.push(Line::from(format!("  {}", device.name)));
    }
    let mut block = panel(" Interfaces ");
    let inner = block.inner(area);
    let list = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max = list
        .line_count(inner.width)
        .saturating_sub(usize::from(inner.height));
    *scroll = (*scroll).min(max);
    if max > 0 {
        block = block.title_bottom(" PgUp/PgDn ");
    }
    frame.render_widget(list.scroll((*scroll as u16, 0)).block(block), area);
}
