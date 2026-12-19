use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct CountHeap;

thread_local! {
    static HEAP_CALLS: Cell<usize> = const { Cell::new(0) };
}

#[global_allocator]
static ALLOCATOR: CountHeap = CountHeap;

unsafe impl GlobalAlloc for CountHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP_CALLS.with(|count| count.set(count.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HEAP_CALLS.with(|count| count.set(count.get() + 1));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[derive(Default)]
struct Source {
    frames: usize,
    calls: usize,
}

impl AudioSource for Source {
    fn render(&mut self, block: AudioBlock<'_>) {
        self.calls += 1;
        let [click, guide, track, pad] = block.into_slices();
        for sample in click {
            self.frames += 1;
            *sample = [self.frames as f32, 0.];
        }
        guide.fill([0., 1.]);
        track.fill([0., 2.]);
        pad.fill([0., 3.]);
    }
}

fn target(id: u64, routing: Routing) -> OutputTarget {
    OutputTarget::new(InterfaceId(id), routing)
}

fn plan() -> OutputPlan {
    OutputPlan::new(
        target(1, Routing::stereo()),
        vec![target(2, Routing::mono(1, 0).unwrap())],
    )
    .unwrap()
}

fn playing(id: u64) -> OutputState {
    OutputState::Playing {
        interface: InterfaceId(id),
        buffer_frames: NonZeroU32::new(128),
    }
}

fn expect_event(router: &mut Router<Source>, expected: OutputEvent) {
    let start = Instant::now();
    loop {
        if let Some(event) = router.try_event() {
            assert_eq!(event, expected);
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "missing {expected:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn start(available: Arc<AtomicUsize>) -> (Router<Source>, mpsc::Receiver<Callback<Source>>) {
    let (tx, rx) = mpsc::channel();
    let mut router = Router::new();
    router.set_plan(plan()).unwrap();
    router
        .start_with(Source::default(), move |target, callback| {
            if available.load(Ordering::Acquire) & (1 << target.interface.0) == 0 {
                return Err(OutputError::Unavailable(target.interface));
            }
            tx.send(callback).unwrap();
            Ok(((), NonZeroU32::new(128)))
        })
        .unwrap();
    (router, rx)
}

#[test]
fn failed_starts_return_the_unrendered_source() {
    let mut router = Router::new();
    let first = router.start(Source::default()).unwrap_err();
    assert_eq!(first.error, OutputError::MissingPlan);
    router.set_plan(plan()).unwrap();
    let failure = router
        .start_with(first.source, |target, _| {
            Err::<((), _), _>(OutputError::Unavailable(target.interface))
        })
        .unwrap_err();
    assert_eq!(failure.error, OutputError::Unavailable(InterfaceId(1)));
    assert_eq!(failure.source.calls, 0);
    assert_eq!(router.state(), OutputState::Stopped);
    assert!(router.stop().is_none());
}

#[test]
fn reconfiguration_reuses_compatible_streams_and_preserves_playback_on_error() {
    let (mut router, callbacks) = start(Arc::new(AtomicUsize::new(0b110)));
    let main = callbacks.recv().unwrap();
    let backup = callbacks.recv().unwrap();
    assert_eq!(
        router.start(Source::default()).unwrap_err().error,
        OutputError::AlreadyStarted
    );
    let mut output = [9.; 4];
    backup.write(&mut output);
    assert_eq!(output, [0.; 4]);
    main.write(&mut output);
    assert_eq!(output, [1., 6., 2., 6.]);
    let invalid = OutputPlan::new(target(3, Routing::stereo()), vec![]).unwrap();
    assert_eq!(
        router.set_plan(invalid),
        Err(OutputError::Unavailable(InterfaceId(3)))
    );
    assert_eq!(router.plan(), Some(&plan()));
    main.write(&mut output);
    assert_eq!(output, [3., 6., 4., 6.]);
    let change = OutputPlan::new(target(1, Routing::mono(2, 1).unwrap()), vec![]).unwrap();
    router.set_plan(change).unwrap();
    assert!(callbacks.try_recv().is_err());
    main.write(&mut output);
    assert_eq!(output, [0., 5.5, 0., 6.]);
    let source = router.stop().unwrap();
    assert_eq!((source.frames, source.calls), (6, 3));
    main.write(&mut output);
    assert_eq!(output, [0.; 4]);
    assert!(router.stop().is_none());
}

#[test]
fn loss_uses_standby_then_waits_and_recovers_without_polling() {
    let available = Arc::new(AtomicUsize::new(0b110));
    let (mut router, callbacks) = start(available.clone());
    let main = callbacks.recv().unwrap();
    let backup = callbacks.recv().unwrap();
    expect_event(&mut router, OutputEvent::StateChanged(playing(1)));
    main.signal.underrun();
    expect_event(&mut router, OutputEvent::Underrun(InterfaceId(1)));
    main.write(&mut [0.; 2]);
    available.store(0, Ordering::Release);
    main.signal.disconnect();
    expect_event(&mut router, OutputEvent::InterfaceLost(InterfaceId(1)));
    expect_event(&mut router, OutputEvent::StateChanged(playing(2)));
    let mut output = [9.; 2];
    backup.write(&mut output);
    assert_eq!(output, [4., 4.5]);
    backup.signal.disconnect();
    expect_event(&mut router, OutputEvent::InterfaceLost(InterfaceId(2)));
    expect_event(
        &mut router,
        OutputEvent::StateChanged(OutputState::WaitingForInterface),
    );
    backup.write(&mut output);
    assert_eq!(output, [0.; 2]);
    available.store(0b010, Ordering::Release);
    let recovered = callbacks.recv_timeout(Duration::from_secs(3)).unwrap();
    expect_event(&mut router, OutputEvent::StateChanged(playing(1)));
    recovered.write(&mut output);
    assert_eq!(output, [4., 6.]);
    assert_eq!(router.stop().unwrap().frames, 4);
    expect_event(&mut router, OutputEvent::StateChanged(OutputState::Stopped));
}

#[test]
fn recovered_primary_stays_silent_until_selected() {
    let available = Arc::new(AtomicUsize::new(0b100));
    let (mut router, callbacks) = start(available.clone());
    let backup = callbacks.recv().unwrap();
    assert_eq!(router.state(), playing(2));
    available.store(0b110, Ordering::Release);
    let main = callbacks.recv_timeout(Duration::from_secs(3)).unwrap();
    let mut output = [9.; 2];
    main.write(&mut output);
    assert_eq!(output, [0.; 2]);
    backup.write(&mut output);
    assert_eq!(output, [3.5, 4.]);
    router.set_plan(plan()).unwrap();
    assert_eq!(router.state(), playing(1));
    main.write(&mut output);
    assert_eq!(output, [3., 6.]);
    drop(router);
    main.write(&mut output);
    assert_eq!(output, [0.; 2]);
}

#[test]
fn callbacks_use_bounded_scratch_without_heap_traffic() {
    let (mut router, callbacks) = start(Arc::new(AtomicUsize::new(0b110)));
    let main = callbacks.recv().unwrap();
    let backup = callbacks.recv().unwrap();
    let mut output = [0.; 256];
    let mut large = vec![0.; 2 * (render::BLOCK_FRAMES + 3)];
    let count = 10_000;
    let start = Instant::now();
    HEAP_CALLS.with(|calls| calls.set(0));
    for _ in 0..count {
        main.write(std::hint::black_box(&mut output));
        backup.write(std::hint::black_box(&mut output));
    }
    let elapsed = start.elapsed();
    main.write(&mut large);
    main.write(&mut output[..6]);
    assert_eq!(HEAP_CALLS.with(Cell::get), 0);
    let source = router.stop().unwrap();
    assert_eq!(source.calls, count + 3);
    assert_eq!(source.frames, count * 128 + render::BLOCK_FRAMES + 6);
    assert_eq!(output[4], source.frames as f32);
    eprintln!(
        "128 stereo frames plus standby: {:?} per callback pair",
        elapsed / count as u32
    );
}

#[test]
fn losing_a_replacement_during_setup_keeps_the_original_stream() {
    let (tx, rx) = mpsc::channel();
    let mut router = Router::new();
    let original = OutputPlan::new(target(1, Routing::stereo()), vec![]).unwrap();
    router.set_plan(original.clone()).unwrap();
    router
        .start_with(Source::default(), move |target, callback| {
            if target.interface == InterfaceId(2) {
                callback.signal.disconnect();
            }
            tx.send(callback).unwrap();
            Ok(((), NonZeroU32::new(128)))
        })
        .unwrap();
    let main = rx.recv().unwrap();
    let replacement = OutputPlan::new(target(2, Routing::stereo()), vec![]).unwrap();
    assert_eq!(
        router.set_plan(replacement),
        Err(OutputError::Unavailable(InterfaceId(2)))
    );
    let failed = rx.recv().unwrap();
    let mut output = [9.; 2];
    failed.write(&mut output);
    assert_eq!(output, [0.; 2]);
    main.write(&mut output);
    assert_eq!(output, [1., 6.]);
    assert_eq!(router.plan(), Some(&original));
    assert_eq!(router.state(), playing(1));
}
