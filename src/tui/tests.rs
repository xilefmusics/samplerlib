use super::*;
use crate::{GuideJson, Meter};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use samplerlib::router::{InterfaceId, OutputError, OutputPlan, Router, StartError};
use samplerlib::sampler::{
    AudioBlock, AudioSource, Bus, ClickSampler, Guide, GuideSampler, Pad, PadSampler,
    PlaybackCommand, Sampler, SamplerCommand, SamplerControl, SectionJump, SectionPosition, Uuid,
};

fn device() -> AudioInterface {
    AudioInterface {
        id: InterfaceId(7),
        name: "Test output".into(),
        is_default: true,
        channel_counts: vec![1, 2, 4, 8],
    }
}

fn output(device: &AudioInterface) -> Router<Sampler<'static>> {
    let mut router = Router::new();
    router
        .set_plan(crate::output_plan(device).unwrap())
        .unwrap();
    router
}

fn arrangement() -> Arrangement {
    let guide = serde_json::from_str::<GuideJson>(
        r#"{"id":"Set","sections":[{"name":"Verse","bars":4},{"name":"Big Chorus","bars":2},{"name":"Verse","bars":4}]}"#,
    )
    .unwrap();
    Arrangement::from_guide(guide, Meter::FourFour).unwrap()
}

#[test]
fn jumps_resolve_numbers_names_and_relative_positions() {
    let guide = arrangement();
    let state = SamplerSnapshot {
        section: Some(SectionPosition {
            index: 1,
            bar: 1,
            looping: false,
        }),
        ..Default::default()
    };
    for (input, index) in [
        ("jump 1", 0),
        ("jump BIG chorus", 1),
        ("next", 2),
        ("prev", 0),
    ] {
        assert_eq!(
            command::parse(input, Some(&guide), &state).unwrap(),
            SamplerCommand::Playback(PlaybackCommand::Jump(SectionJump {
                index,
                looping: false
            }))
        );
    }
    for input in [
        "jump Verse",
        "jump 0",
        "jump 4",
        "jump",
        "jump missing",
        "next 2",
    ] {
        assert!(command::parse(input, Some(&guide), &state).is_err());
    }
}

#[test]
fn invalid_commands_are_rejected_before_submission() {
    for input in [
        "jump 1",
        "loop on",
        "loop",
        "loop 2",
        "bpm NaN",
        "bpm 401",
        "vol pad -1",
        "gain pad NaN",
        "gain track inf",
        "pad brightness 1.1",
        "pad attack -1",
        "pad release NaN",
        "track attack inf",
        "track brightness 0.6",
        "click loud",
        "guide yes",
        "mute drums",
        "key H",
    ] {
        assert!(command::parse(input, None, &SamplerSnapshot::default()).is_err());
    }
}

fn guided_sampler(guide: &Arrangement) -> Sampler<'_> {
    let mut sampler = Sampler::new();
    let id = Uuid::new_v4();
    sampler
        .guide_register(Guide {
            id,
            track_id: None,
            sections: &guide.sections,
        })
        .unwrap();
    sampler.guide_switch(Some(id)).unwrap();
    sampler
}

fn render(sampler: &mut Sampler<'_>, frames: usize) {
    let [a, b, c, d] = &mut std::array::from_fn(|_| vec![[0.0; 2]; frames]);
    sampler.render(AudioBlock::new(a, b, c, d).unwrap());
}

#[test]
fn loop_targets_a_section_repeats_and_releases_it() {
    let guide = arrangement();
    let mut sampler = guided_sampler(&guide);
    sampler.start().unwrap();
    render(&mut sampler, 1);
    let send = |sampler: &mut Sampler<'_>, input| {
        sampler
            .send(command::parse(input, Some(&guide), &sampler.snapshot()).unwrap())
            .unwrap();
    };
    for input in ["loop 0", "loop 4", "loop Verse", "loop missing"] {
        assert!(command::parse(input, Some(&guide), &sampler.snapshot()).is_err());
    }
    send(&mut sampler, "loop Big Chorus");
    assert_eq!(sampler.snapshot().loop_section, Some(1));
    send(&mut sampler, "loop off");
    assert_eq!(sampler.snapshot().loop_section, None);
    assert_eq!(sampler.guide_pending_section(), Some(guide.sections[1].id));
    send(&mut sampler, "loop 2");
    let bar = SAMPLE_RATE as usize * usize::from(Meter::FourFour.beats_per_bar()) / 2;
    render(&mut sampler, bar);
    assert!(sampler.snapshot().section.unwrap().looping);
    render(&mut sampler, 2 * bar);
    assert_eq!(sampler.snapshot().section.unwrap().index, 1);
    send(&mut sampler, "loop");
    assert!(!sampler.guide_loop());
    render(&mut sampler, 2 * bar);
    assert_eq!(sampler.snapshot().section.unwrap().index, 2);
    send(&mut sampler, "loop");
    assert_eq!(sampler.snapshot().loop_section, Some(2));
}

#[test]
fn prompt_queues_a_jump_and_displays_the_acknowledgement_on_the_next_bar() {
    let guide = arrangement();
    let mut sampler = guided_sampler(&guide);
    let mut controller = sampler.controller().unwrap();
    let events = sampler.listen().unwrap();
    sampler.start().unwrap();
    render(&mut sampler, 1);
    let device = device();
    let mut ui = Ui::new(Some(&guide), &device);
    let mut router = output(&device);
    for key in "jump 2".chars().map(KeyCode::Char).chain([KeyCode::Enter]) {
        assert!(!ui.handle(
            KeyEvent::from(key),
            &sampler.snapshot(),
            &mut controller,
            &mut router
        ));
    }
    assert!(ui.input.is_empty());
    assert_eq!(ui.pending.len(), 1);
    let bar = SAMPLE_RATE as usize * usize::from(Meter::FourFour.beats_per_bar()) / 2;
    render(&mut sampler, bar - 1);
    assert_eq!(sampler.guide_pending_section(), Some(guide.sections[1].id));
    render(&mut sampler, 1);
    assert_eq!(sampler.guide_current_section(), Some(guide.sections[1].id));
    while let Ok(event) = events.try_recv() {
        ui.sampler_event(event.frame, event.event);
    }
    assert!(ui.pending.is_empty());
    assert!(ui
        .events
        .iter()
        .any(|line| line.to_string().contains("Applied · jump 2")));
    ui.handle(
        KeyCode::Up.into(),
        &sampler.snapshot(),
        &mut controller,
        &mut router,
    );
    assert_eq!(ui.input, "jump 2");
}

fn screen(
    ui: &mut Ui<'_>,
    state: &SamplerSnapshot,
    routing: &Routing,
    width: u16,
    height: u16,
) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| ui.draw(frame, state, routing))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(width.into())
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn mixer_reflects_applied_controls_from_the_observer() {
    let mut sampler = Sampler::new();
    sampler.click_register_hard(&[[1.0; 2]]);
    sampler.click_register_soft(&[[0.5; 2]]);
    sampler
        .pad_register(Pad {
            id: Uuid::new_v4(),
            samples: &[[0.1; 2]; 2048],
            ..Default::default()
        })
        .unwrap();
    let mut controller = sampler.controller().unwrap();
    let mut observer = sampler.observer().unwrap();
    let device = device();
    let mut router = output(&device);
    let mut ui = Ui::new(None, &device);
    sampler.start().unwrap();
    for input in [
        "pad on",
        "pad brightness 0.3",
        "pad attack 450",
        "pad release 1250",
        "vol pad 0.5",
        "click soft",
        "click off",
        "mute click",
        "gain click -8",
        "track attack 100",
        "track release 200",
        "gain track -2",
        "guide off",
        "gain guide -3",
    ] {
        ui.input = input.into();
        assert!(!ui.submit(&observer.snapshot(), &mut controller, &mut router));
    }
    assert!(!observer.snapshot().pad_playing);
    render(&mut sampler, 1);
    let state = observer.snapshot();
    assert_eq!(state.gain_db[Bus::Guide as usize], -3.0);
    assert_eq!(state.gain_db[Bus::Track as usize], -2.0);
    for (width, height) in [(72, 19), (80, 24), (120, 35)] {
        let rows = screen(&mut ui, &state, &Routing::stereo(), width, height).join("\n");
        for value in [
            "Pad on",
            "0.30",
            "450",
            "1250",
            "0.50",
            "Click off  MUTED",
            "soft",
            "-8.0 dB",
            "100",
            "200",
            "Guide off",
        ] {
            assert!(rows.contains(value), "Missing {value}\n{rows}");
        }
    }
}

#[test]
fn three_columns_keep_the_prompt_left_and_the_latest_events_right() {
    let guide = arrangement();
    let device = device();
    let mut ui = Ui::new(Some(&guide), &device);
    for i in 0..300 {
        ui.log(0, Color::White, format!("message {i}"));
    }
    assert_eq!(ui.events.len(), 256);
    let state = SamplerSnapshot {
        loop_section: Some(1),
        ..Default::default()
    };
    let rows = screen(&mut ui, &state, &Routing::stereo(), 80, 20);
    assert!(rows[1].find("Sections").unwrap() < rows[1].find("Pad").unwrap());
    assert!(rows[1].find("Pad").unwrap() < rows[1].find("Events").unwrap());
    assert!(rows
        .iter()
        .any(|row| row.contains("Section 2") && row.contains("Loop")));
    assert!(rows.iter().any(|row| row.starts_with("╭ Command ")));
    assert!(rows[1]
        .chars()
        .skip(40)
        .collect::<String>()
        .contains("Events"));
    assert!(rows.iter().any(|row| row.contains("Big Chorus  2 bars")));
    assert!(rows.iter().any(|row| row.contains("message 299")));
    assert!(!rows.iter().any(|row| row.contains("message 200")));
    ui.log(0, Color::Green, "Applied · pad brightness 0.75");
    let rows = screen(&mut ui, &state, &Routing::stereo(), 80, 20);
    assert!(rows.iter().any(|row| row.contains("brightness 0.75")));
    for (w, h) in [(1, 1), (12, 4), (50, 10)] {
        assert!(!screen(&mut ui, &state, &Routing::stereo(), w, h)
            .join("\n")
            .contains("Brightness"));
    }
}

#[test]
fn routes_use_one_based_outputs_and_preserve_the_other_buses() {
    let device = device();
    let mut router = output(&device);
    let initial = router.plan().unwrap().clone();
    routing::apply(&mut router, &device, "route click 3").unwrap();
    assert_eq!(router.plan().unwrap().primary().routing.channels(), 4);
    routing::apply(&mut router, &device, "route track 8 5").unwrap();
    routing::apply(&mut router, &device, "route guide off").unwrap();
    let routing = &router.plan().unwrap().primary().routing;
    assert_eq!(routing.channels(), 8);
    let mut frames = [0.0; 8];
    routing
        .mix(
            AudioBlock::new(
                &mut [[0.2, 0.6]],
                &mut [[1.0, 1.0]],
                &mut [[0.8, 0.5]],
                &mut [[0.1, 0.2]],
            )
            .unwrap(),
            &mut frames,
        )
        .unwrap();
    assert_eq!(frames, [0.1, 0.2, 0.4, 0.0, 0.5, 0.0, 0.0, 0.8]);
    routing::apply(&mut router, &device, "route track 1 2").unwrap();
    assert_eq!(router.plan().unwrap().primary().routing.channels(), 8);
    routing::apply(&mut router, &device, "route reset").unwrap();
    assert_eq!(router.plan(), Some(&initial));
}

#[test]
fn invalid_routes_leave_the_output_plan_unchanged() {
    let mut device = device();
    device.channel_counts = vec![1];
    let mut router = output(&device);
    let initial = router.plan().unwrap().clone();
    for input in [
        "route",
        "route drums 1",
        "route pad",
        "route guide 0",
        "route click 1 1",
        "route track 1 2",
        "route pad 1 2 3",
        "route guide -1",
        "route pad 65536",
        "route reset 1",
    ] {
        assert!(
            routing::apply(&mut router, &device, input).is_err(),
            "{input}"
        );
        assert_eq!(router.plan(), Some(&initial));
    }
    routing::apply(&mut router, &device, "route pad off").unwrap();
    routing::apply(&mut router, &device, "route pad 1").unwrap();
    assert_eq!(router.plan(), Some(&initial));
}

#[test]
fn channels_view_and_mixer_show_the_accepted_plan() {
    let device = device();
    let mut router = output(&device);
    let mut sampler = Sampler::new();
    let mut controller = sampler.controller().unwrap();
    let state = sampler.snapshot();
    let mut ui = Ui::new(None, &device);
    for input in [
        "channels",
        "Route Click 4",
        "route pad 5 6",
        "route guide off",
        "route pad 9",
    ] {
        ui.input = input.into();
        assert!(!ui.submit(&state, &mut controller, &mut router));
    }
    assert!(ui.pending.is_empty());
    let routing = &router.plan().unwrap().primary().routing;
    let rows = screen(&mut ui, &state, routing, 80, 24);
    let display = rows.join("\n");
    assert!(rows.iter().any(|row| row.starts_with("│ 4  M")));
    assert!(rows
        .iter()
        .any(|row| row.starts_with("│ 5  ·     ·     ·     L")));
    for text in [
        "Channels · 8",
        "8 ch stream",
        "Out M4",
        "Out L5 R6",
        "Out off",
        "Out L1 R2",
        "8 ch · Test output",
    ] {
        assert!(display.contains(text), "{text}\n{display}");
    }
    assert!(ui.events.back().unwrap().to_string().contains("1 to 8"));
}

struct TestOutput {
    devices: Vec<AudioInterface>,
    plan: OutputPlan,
    reject: bool,
}

impl AudioOutput for TestOutput {
    type Source = Sampler<'static>;

    fn interfaces(&self) -> Result<Vec<AudioInterface>, OutputError> {
        Ok(self.devices.clone())
    }

    fn set_plan(&mut self, plan: OutputPlan) -> Result<(), OutputError> {
        if self.reject {
            return Err(OutputError::Unavailable(plan.primary().interface));
        }
        self.plan = plan;
        Ok(())
    }

    fn plan(&self) -> Option<&OutputPlan> {
        Some(&self.plan)
    }

    fn state(&self) -> OutputState {
        OutputState::Playing {
            interface: self.plan.primary().interface,
            buffer_frames: None,
        }
    }

    fn try_event(&mut self) -> Option<OutputEvent> {
        None
    }

    fn start(&mut self, _: Self::Source) -> Result<(), StartError<Self::Source>> {
        panic!("Switching should reuse the running source")
    }

    fn stop(&mut self) -> Option<Self::Source> {
        panic!("Switching should keep the source playing")
    }
}

fn test_output() -> TestOutput {
    TestOutput {
        devices: vec![
            device(),
            AudioInterface {
                id: InterfaceId(11),
                name: "Monitor".into(),
                is_default: false,
                channel_counts: vec![4],
            },
            AudioInterface {
                id: InterfaceId(12),
                name: "Mono".into(),
                is_default: false,
                channel_counts: vec![1],
            },
        ],
        plan: crate::output_plan(&device()).unwrap(),
        reject: false,
    }
}

#[test]
fn interface_numbers_follow_the_listed_ids_and_routes_follow_the_device() {
    let mut router = test_output();
    let mut ui = Ui::new(None, &device());
    let mut sampler = Sampler::new();
    let mut controller = sampler.controller().unwrap();
    let state = sampler.snapshot();
    let mut submit = |ui: &mut Ui<'_>, router: &mut TestOutput, input: &str| {
        ui.input = input.into();
        assert!(!ui.submit(&state, &mut controller, router));
    };
    submit(&mut ui, &mut router, "interfaces");
    let display = screen(&mut ui, &state, &router.plan.primary().routing, 80, 24).join("\n");
    for label in [
        "Interfaces",
        "▶ 1  8 ch · default",
        "2  4 ch",
        "Monitor",
        "3  1 ch",
        "Mono",
    ] {
        assert!(display.contains(label), "{label}\n{display}");
    }
    submit(&mut ui, &mut router, "route click 4");
    router.devices.swap(1, 2);
    submit(&mut ui, &mut router, "interface 2");
    assert_eq!(router.plan.primary().interface, InterfaceId(11));
    assert_eq!(ui.device.name, "Monitor");
    let mix = &router.plan.primary().routing;
    assert_eq!(routing::destination(mix, Bus::Click), "M4");
    let display = screen(&mut ui, &state, mix, 80, 24).join("\n");
    assert!(display.contains("▶ 2  4 ch"));
    assert!(display.contains("4 ch · Monitor"));
    let old = router.plan.clone();
    for input in [
        "route click 5",
        "interface 0",
        "interface 4",
        "interface 3",
        "interface 1 extra",
    ] {
        submit(&mut ui, &mut router, input);
        assert_eq!(router.plan, old);
        assert_eq!(ui.device.id, InterfaceId(11));
    }
    submit(&mut ui, &mut router, "interface 3 reset");
    assert_eq!(router.plan.primary().routing, Routing::mono(1, 0).unwrap());
    assert_eq!(ui.device.name, "Mono");
    submit(&mut ui, &mut router, "interface default");
    assert_eq!(router.plan, crate::output_plan(&device()).unwrap());
}

#[test]
fn failed_and_unplugged_outputs_preserve_the_previous_selection() {
    let mut router = test_output();
    let mut ui = Ui::new(None, &device());
    let mut sampler = Sampler::new();
    let mut controller = sampler.controller().unwrap();
    let old = router.plan.clone();
    let mut submit = |ui: &mut Ui<'_>, router: &mut TestOutput, input: &str| {
        ui.input = input.into();
        assert!(!ui.submit(&sampler.snapshot(), &mut controller, router));
    };
    submit(&mut ui, &mut router, "interfaces");
    router.reject = true;
    submit(&mut ui, &mut router, "interface 2");
    assert_eq!(router.plan, old);
    assert_eq!(ui.device, device());
    router.reject = false;
    router.devices.remove(1);
    submit(&mut ui, &mut router, "interface 2");
    assert_eq!(router.plan, old);
    assert_eq!(ui.device, device());
    submit(&mut ui, &mut router, "interfaces");
    submit(&mut ui, &mut router, "interface 2");
    assert_eq!(ui.device.name, "Mono");
    assert_eq!(router.plan.primary().routing, Routing::mono(1, 0).unwrap());
}
