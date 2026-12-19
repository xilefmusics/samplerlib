#![cfg(feature = "router")]

use samplerlib::router::{
    AudioInterface, AudioOutput, AudioSource, Bus, InterfaceId, OutputError, OutputEvent,
    OutputPlan, OutputState, OutputTarget, Route, Routing, StartError,
};
use samplerlib::shared::AudioBlock;
use std::num::NonZeroU32;

fn mix(routing: &Routing, output: &mut [f32]) -> Result<(), OutputError> {
    routing.mix(
        AudioBlock::new(
            &mut [[1., 3.], [0., 0.]],
            &mut [[2., 4.], [0., 0.]],
            &mut [[3., 5.], [1., -1.]],
            &mut [[4., 6.], [0., 0.]],
        )
        .unwrap(),
        output,
    )
}

#[test]
fn shared_channels_sum_buses_and_clear_unused_outputs() {
    let mut output = [9.; 4];
    mix(&Routing::mono(2, 1).unwrap(), &mut output).unwrap();
    assert_eq!(output, [0., 14., 0., 0.]);
    mix(&Routing::stereo(), &mut output).unwrap();
    assert_eq!(output, [10., 18., 1., -1.]);
}

#[test]
fn separate_channels_follow_sampler_order() {
    let mut mono = [9.; 8];
    mix(&Routing::separate_mono(), &mut mono).unwrap();
    assert_eq!(mono, [2., 3., 4., 5., 0., 0., 0., 0.]);
    let mut stereo = [9.; 16];
    mix(&Routing::separate_stereo(), &mut stereo).unwrap();
    assert_eq!(
        stereo,
        [1., 3., 2., 4., 3., 5., 4., 6., 0., 0., 0., 0., 1., -1., 0., 0.]
    );
}

#[test]
fn custom_routes_can_share_and_split_signals() {
    let routing = Routing::new(
        2,
        vec![
            Route::mono(Bus::Click, 0),
            Route {
                bus: Bus::Track,
                channel: 0,
                left_gain: 0.25,
                right_gain: 0.,
            },
            Route {
                bus: Bus::Track,
                channel: 1,
                left_gain: 0.,
                right_gain: 0.5,
            },
        ],
    )
    .unwrap();
    let mut output = [0.; 4];
    mix(&routing, &mut output).unwrap();
    assert_eq!(output, [2.75, 2.5, 0.25, -0.5]);
}

#[test]
fn invalid_mixes_fail_before_writing() {
    assert_eq!(Routing::mono(0, 0), Err(OutputError::NoChannels));
    assert_eq!(Routing::mono(2, 2), Err(OutputError::InvalidChannel(2)));
    let mut route = Route::mono(Bus::Click, 0);
    route.left_gain = f32::NAN;
    assert_eq!(Routing::new(1, vec![route]), Err(OutputError::InvalidGain));
    let mut output = [9.; 3];
    assert_eq!(
        mix(&Routing::stereo(), &mut output),
        Err(OutputError::BufferLengthMismatch)
    );
    assert_eq!(output, [9.; 3]);
}

#[test]
fn loss_selects_the_first_ready_device_with_its_own_mix() {
    let mut primary = OutputTarget::new(InterfaceId(1), Routing::separate_stereo());
    primary.preferred_buffer_frames = NonZeroU32::new(128);
    let backup = OutputTarget::new(InterfaceId(2), Routing::stereo());
    let last = OutputTarget::new(InterfaceId(3), Routing::mono(1, 0).unwrap());
    assert_eq!(
        OutputPlan::new(primary.clone(), vec![backup.clone(), backup.clone()]),
        Err(OutputError::DuplicateInterface(InterfaceId(2)))
    );
    let plan = OutputPlan::new(primary.clone(), vec![backup.clone(), last.clone()]).unwrap();
    assert_eq!(plan.first_ready(|_| true), Some(&primary));
    assert_eq!(
        plan.first_ready(|t| t.interface != primary.interface),
        Some(&backup)
    );
    assert_eq!(plan.first_ready(|t| t.routing.channels() == 1), Some(&last));
    assert_eq!(plan.first_ready(|_| false), None);
}

#[test]
fn output_pulls_once_per_valid_block_from_a_render_only_source() {
    struct Source(usize);

    impl AudioSource for Source {
        fn render(&mut self, block: AudioBlock<'_>) {
            self.0 += 1;
            for (index, bus) in block.into_slices().into_iter().enumerate() {
                bus.fill([self.0 as f32, index as f32]);
            }
        }
    }

    let mut source = Source(0);
    let mut scratch = [[[0.; 2]; 2]; 4];
    let [click, guide, track, pad] = &mut scratch;
    let mut output = [9.; 4];
    let routing = Routing::stereo();
    assert_eq!(
        routing.render_and_mix(
            &mut source,
            AudioBlock::new(click, guide, track, pad).unwrap(),
            &mut output[..3]
        ),
        Err(OutputError::BufferLengthMismatch)
    );
    assert_eq!(source.0, 0);
    assert_eq!(output, [9.; 4]);
    routing
        .render_and_mix(
            &mut source,
            AudioBlock::new(click, guide, track, pad).unwrap(),
            &mut output,
        )
        .unwrap();
    assert_eq!(output, [4., 6., 4., 6.]);
    Routing::mono(2, 0)
        .unwrap()
        .render_and_mix(
            &mut source,
            AudioBlock::new(click, guide, track, pad).unwrap(),
            &mut output,
        )
        .unwrap();
    assert_eq!(output, [7., 0., 7., 0.]);
    assert_eq!(source.0, 2);
}

struct OwnedSource(Vec<[f32; 2]>);

impl AudioSource for OwnedSource {
    fn render(&mut self, block: AudioBlock<'_>) {
        for bus in block.into_slices() {
            bus.copy_from_slice(&self.0);
        }
    }
}

#[derive(Default)]
struct TestOutput {
    plan: Option<OutputPlan>,
    source: Option<OwnedSource>,
}

impl AudioOutput for TestOutput {
    type Source = OwnedSource;

    fn interfaces(&self) -> Result<Vec<AudioInterface>, OutputError> {
        Ok(vec![AudioInterface {
            id: InterfaceId(1),
            name: "Test".into(),
            is_default: true,
            channel_counts: vec![2],
        }])
    }

    fn start(&mut self, source: OwnedSource) -> Result<(), StartError<OwnedSource>> {
        let error = if self.source.is_some() {
            OutputError::AlreadyStarted
        } else if self.plan.is_none() {
            OutputError::MissingPlan
        } else {
            self.source = Some(source);
            return Ok(());
        };
        Err(StartError { error, source })
    }

    fn set_plan(&mut self, plan: OutputPlan) -> Result<(), OutputError> {
        self.plan = Some(plan);
        Ok(())
    }

    fn plan(&self) -> Option<&OutputPlan> {
        self.plan.as_ref()
    }

    fn state(&self) -> OutputState {
        match (&self.source, &self.plan) {
            (Some(_), Some(plan)) => OutputState::Playing {
                interface: plan.primary().interface,
                buffer_frames: NonZeroU32::new(256),
            },
            _ => OutputState::Stopped,
        }
    }

    fn try_event(&mut self) -> Option<OutputEvent> {
        None
    }

    fn stop(&mut self) -> Option<OwnedSource> {
        self.source.take()
    }
}

#[test]
fn failed_start_returns_the_source_for_retry_and_preserves_a_running_source() {
    let mut output = TestOutput::default();
    let source = OwnedSource(vec![[0.25, 0.5]]);
    let samples = source.0.as_ptr();
    let failure = output.start(source).unwrap_err();
    assert_eq!(failure.error, OutputError::MissingPlan);
    assert_eq!(failure.source.0.as_ptr(), samples);
    assert_eq!(failure.to_string(), failure.error.to_string());

    let mut target = OutputTarget::new(InterfaceId(1), Routing::stereo());
    assert_eq!(target.preferred_buffer_frames, None);
    target.preferred_buffer_frames = NonZeroU32::new(128);
    output
        .set_plan(OutputPlan::new(target, vec![]).unwrap())
        .unwrap();
    output.start(failure.source).unwrap();
    assert_eq!(
        output.plan().unwrap().primary().preferred_buffer_frames,
        NonZeroU32::new(128)
    );
    assert_eq!(
        output.state(),
        OutputState::Playing {
            interface: InterfaceId(1),
            buffer_frames: NonZeroU32::new(256),
        }
    );

    let rejected = output.start(OwnedSource(vec![])).unwrap_err();
    assert_eq!(rejected.error, OutputError::AlreadyStarted);
    assert!(rejected.source.0.is_empty());
    assert_eq!(output.stop().unwrap().0.as_ptr(), samples);
    assert_eq!(output.state(), OutputState::Stopped);
}

#[test]
fn preset_mixes_match_their_public_route_lists() {
    for routing in [
        Routing::stereo(),
        Routing::separate_stereo(),
        Routing::separate_mono(),
        Routing::mono(1, 0).unwrap(),
        Routing::mono(7, 4).unwrap(),
    ] {
        let custom = Routing::new(routing.channels(), routing.routes().to_vec()).unwrap();
        assert_eq!(routing, custom);
        let mut preset = vec![9.; 2 * usize::from(routing.channels())];
        let mut reference = vec![0.; preset.len()];
        mix(&routing, &mut preset).unwrap();
        mix(&custom, &mut reference).unwrap();
        assert_eq!(preset, reference);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "requires a default 48 kHz hardware output"]
fn native_output_renders_silence_on_the_default_device() {
    use samplerlib::router::Router;
    use std::time::Duration;

    struct Silence(usize);
    impl AudioSource for Silence {
        fn render(&mut self, block: AudioBlock<'_>) {
            let buses = block.into_slices();
            self.0 += buses[0].len();
            for bus in buses {
                bus.fill([0.; 2]);
            }
        }
    }

    let mut router = Router::new();
    let default = router
        .interfaces()
        .unwrap()
        .into_iter()
        .find(|device| device.is_default)
        .expect("no default 48 kHz output");
    let routing = Routing::new(default.channel_counts[0], vec![]).unwrap();
    let target = OutputTarget::new(default.id, routing);
    router
        .set_plan(OutputPlan::new(target, vec![]).unwrap())
        .unwrap();
    router.start(Silence(0)).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert!(matches!(router.state(), OutputState::Playing { .. }));
    let frames = router.stop().unwrap().0;
    assert!(frames > 0);
    eprintln!("Rendered {frames} silent frames");
}

#[cfg(all(feature = "sampler", feature = "sampler-assets"))]
#[test]
fn routes_borrowed_sample_frames_from_the_sampler() {
    use samplerlib::sample::Sample;
    use samplerlib::sampler::{ClickSampler, Sampler};

    let sample = Sample::from_samples(vec![0.5, -0.25, 0.125, -0.75]).unwrap();
    let mut sampler = Sampler::new();
    sampler.click_register_hard(sample.stereo_frames());
    sampler.start().unwrap();

    let [click, guide, track, pad] = &mut [[[0.0; 2]; 2]; 4];
    let mut output = [0.0; 4];
    Routing::stereo()
        .render_and_mix(
            &mut sampler,
            AudioBlock::new(click, guide, track, pad).unwrap(),
            &mut output,
        )
        .unwrap();
    assert_eq!(output, sample.samples());
}
