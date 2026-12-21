# samplerlib usage guide

`samplerlib::sampler::Sampler` renders click, guide, track and pad audio.
`samplerlib::router::Router` drives it through CPAL or Web Audio. Both
modules re-export the same audio types from `samplerlib::shared`.

- [Control playback](#control-playback)
- [Register tracks and pads](#register-tracks-and-pads)
- [Look up sampler assets](#look-up-sampler-assets)
- [Guides and counts](#guides-and-counts)
- [Observe playback from another thread](#observe-playback-from-another-thread)
- [Schedule a transition](#schedule-a-transition)
- [Track command results](#track-command-results)
- [Render sampler audio](#render-sampler-audio)
- [Play WAV clicks](#play-wav-clicks)
- [Route audio to hardware](#route-audio-to-hardware)
- [Listen for sampler events](#listen-for-sampler-events)
- [WebAssembly](#webassembly)
- [Detect chords](#detect-chords)

## Control playback

Enable `sampler` and construct a `Sampler`. It owns playback state
and borrows 48 kHz stereo frames. The feature uses Signalsmith Stretch and
needs a C++ compiler and libclang. For offline rendering, enable
only `sampler` with `default-features = false`. Import `SamplerControl` for
transport settings, controller, observer and event methods. Import
`ClickSampler`, `CueSampler`, `GuideSampler`, `TrackSampler` and `PadSampler`
for the corresponding asset methods.

Start with the [offline example](../README.md#render-your-first-block).
It renders a block into four equal-length buffers in click, guide, track
and pad order. See [rendering](#render-sampler-audio) for buffer ownership.

The clock starts idle. Select assets before `start()` to launch on the first
downbeat. `pause()` freezes playback until the next `start()`. `stop()` is
terminal and takes effect at the next bar during playback, or immediately
while paused or idle. A pad can sound while idle. Use `pad_select(id)` to
choose a pad without starting it, then `pad_set_active(true)` to fade it in.
Stopping the pad retains its selection through the release and EQ tail.

`Bpm::new(value)` accepts positive finite values. Playback and track
registration require 20–400 BPM. Both timing modes use four beats in 4/4
and two groups of three eighth notes in 6/8. `Sampler::new()` uses a
quarter-note tempo. At 120 BPM the bars last 96,000 and
72,000 frames. `Sampler::with_timing(Timing::Musical)` uses the dotted
quarter in 6/8, giving a 48,000-frame bar at 120 BPM. The standalone track
and guide duration helpers use musical beats.

Read applied values with `bpm()`, `key()`, `meter()`, `track_current()`,
`guide_current()`, `pad_current()` and `guide_current_section()`.
`position()` describes the next frame to render. Frame, bar and beat within
the bar are zero-based. `beat_progress` ranges from zero inclusive to one
exclusive. The frame counter shares the event timestamp origin.

| Change | Default timing | Musical timing | Pending state |
| --- | --- | --- | --- |
| Tempo | Next bar | Next beat | `pending_bpm()` |
| Key | Next render block | Next beat | `pending_key()` |
| Meter | Next bar | Next bar | `pending_meter()` |
| Track and guide switches | Next bar | Next bar | `track_pending()`, `guide_pending()` |
| Pad switch during playback | Next beat | Next beat | `pad_pending()` |
| Guide section jump | End of current section | End of current section | `guide_pending_section()` |

The latest accepted request for each control wins. For switches, pass
`Some(id)` to start and `None` to stop. `PendingSwitch::Start(id)`,
`PendingSwitch::Stop` and `PendingSwitch::None` distinguish a queued start,
a queued stop and no request. A guide start or section jump moves its linked
track at the same frame. A guide switch clears jumps from the previous guide.
`guide_jump_section(id)` returns `NoActiveGuide` without a current guide and
`NotFound(id)` for a missing section.

When a section is playing, `guide_jump_section(id)` and
`PlaybackCommand::Jump` change the destination of its outgoing count-in.
For example, queue a jump from A to C during bar 4 of an eight-bar A.
With the default count, the guide announces C over bar 8 of A. During that
bar the linked backing uses an equal-power crossfade from A to the audio
immediately before C, so you hear C's pickup. C starts on the next beat.
If the recording has less pickup audio available, the fade starts later.
Jumping to the next section in sequence keeps the backing playing straight
through. A later jump replaces the pending destination without restarting
the count.

Use the `*_gain_db` methods for decibels (0 dB is unity), `*_attack_ms` and
`*_release_ms` for nonnegative milliseconds, and brightness from 0 to 1.
Use finite values or negative infinity for silent gain. `sampler.send(command)`
reports invalid controls directly. Infallible setters ignore invalid inputs.
Use `sampler.playback(PlaybackCommand::SetVolume(bus, level))` for linear
levels from 0 to 1. `SetMuted(bus, true)` gates a bus while keeping its level
and playback position.

## Register tracks and pads

`Sample` decodes WAV or MP3 audio to interleaved stereo at 48 kHz.
`stereo_frames()` borrows the same storage as a slice of left/right pairs.
The samples must outlive the sampler. Local buffers work for offline
rendering. For native output, see the [WAV click example](#play-wav-clicks).

```rust
use samplerlib::sample::Sample;
use samplerlib::sampler::{
    Bpm, Key, Pad, PadSampler, Sampler, SamplerControl, SamplerError,
    Track, TrackSampler, Uuid,
};

fn prepare<'a>(backing: &'a Sample, tone: &'a Sample) -> Result<Sampler<'a>, SamplerError> {
    let mut sampler = Sampler::new();
    let track_id = Uuid::new_v4();
    sampler.set_bpm(Bpm::new(96.0)?);
    sampler.set_key(Key::D);
    sampler.track_register(Track {
        id: track_id,
        bpm: Bpm::new(96.0)?,
        key: Key::D,
        samples: backing.stereo_frames(),
        ..Track::default()
    })?;
    sampler.track_switch(Some(track_id))?;

    let pad_id = Uuid::new_v4();
    sampler.pad_register(Pad {
        id: pad_id,
        key: Key::D,
        samples: tone.stereo_frames(),
        loop_crossfade_frames: 2400.min(tone.frames() / 2),
        ..Pad::default()
    })?;
    sampler.pad_select(pad_id)?;
    sampler.pad_set_active(true);
    sampler.start()?;
    Ok(sampler)
}
```

The track's BPM and key describe the recording. To play it unchanged,
set the sampler to the same BPM and key before starting it.
`offset_frames_till_first_beat` measures frames at 48 kHz.
`offset_beats_till_first_bar` adds a signed number of source beats.
Pad loops can overlap by up to half their length. Choose
`LoopCrossfade::EqualPower` (default) or `LoopCrossfade::Linear`.
Use `pad_set_eq` with `TonicPadEqConfig` to adjust the brightness range
and smoothing time.

## Look up sampler assets

With the `sampler` feature, assign each cue, track, guide, and pad a non-nil
`id` before registering it. Use `samplerlib::sampler::Uuid` to supply an
existing UUID or generate one with `Uuid::new_v4()`. Use the same ID for lookup,
selection, and removal. The `cue_get(id)`, `track_get(id)`, `guide_get(id)`,
and `pad_get(id)` methods borrow the matching asset and return `None` if the ID
is missing.

Register and unregister assets outside the audio callback. Registration rejects
invalid assets with `InvalidAsset(id)` and duplicate IDs within the same asset
list with `DuplicateId(id)`. Selection and removal of unknown IDs return
`NotFound(id)`. Rejected operations preserve the current and pending state.

Use `cue_unregister`, `track_unregister`, `guide_unregister` and `pad_unregister`
to remove assets. An active or scheduled asset, or a track referenced by a
registered guide, returns `AssetInUse(id)`. Stop playback of that asset and
wait for the stop to take effect before removing it. Unregistering leaves
ownership of borrowed samples with the caller.

Set `Guide::track_id` to `Some(track.id)` to link a registered track, or use
`None` for a standalone guide. Register the track before calling
`guide_register(guide)`. A guide needs at least one section. Section and
event IDs must be non-nil and unique within the guide. Missing linked tracks
return `NotFound(id)`.

`GuideSection::new(duration_beats)` generates a section ID. Durations must be
positive. `GuideSectionEvent::new(offset_beats)` generates an event ID. The
offset starts at zero and must be less than the section duration. Duplicating
a section preserves offsets and generates new section and event IDs.

## Guides and counts

A linked guide and its backing share the opening count, jumps and loops.
Stopping that guide clears its linked backing. Stopping a standalone guide
leaves an independently selected track playing. Use
`PlaybackCommand::SetGuideEnabled(false)` to silence speech and retain the
arrangement. A track without sections skips its opening count when speech
is disabled and no count was requested.

Use `register_named_cue(cue, name, anchor_frames)` for speech. Register
“one” through “six” for numbers, then call `set_section_name(section_id, name)`
to match the longest normalized cue prefix. A cue with the section UUID
also works as its title. Registering another cue refreshes the matches.
`GuideSectionEvent` emits a timestamped `Custom` event at its beat offset.

`PlaybackCommand::CountIn(None)` requests a plain count on the next bar
after playback begins. Pass `Some(cue_id)` to replace the first number.
The default count speaks four numbers in 4/4 and six in the default 6/8
timing. Musical timing uses two numbers in 6/8. A custom
`cue_set_count_in` pattern uses one token per musical beat. For section
transitions, the pattern ends at the section boundary, so a two-token
pattern plays over the last two beats of the outgoing section.
Use `<title>` for the title slot and `.` for a rest.

`PlaybackCommand::Launch` starts or resumes transport and mutes the old
backing until the coordinated launch. `ApplyChanges(BarChange)` reserves
one change after playback begins, with optional section index and loop
state. Invalid destinations skip the whole change. A second pending
launch or bar change returns `SamplerError::Busy`.

## Observe playback from another thread

Before moving the sampler to the audio thread, take `sampler.observer()`,
`sampler.controller()` and `sampler.listen()` once each. Keep the returned
handles on the application side. Each subsequent request returns `None`.

```rust
use samplerlib::sampler::SamplerObserver;

fn read_position(observer: &mut SamplerObserver) -> u64 {
    let state = observer.snapshot();
    state.position.frame
}
```

The sampler publishes a complete `SamplerSnapshot` after each block. This triple buffer lets the
observer read the latest published transport position, tempo, key, meter,
asset IDs, section and pending changes without locking the audio thread.
The zero-based `loop_section` includes the target of a queued looping jump.
Index `gain_db` and `muted` by `Bus` (for example, `state.gain_db[Bus::Pad as usize]`).
The snapshot also reports click availability and activity, pad brightness,
and pad and track attack and release times in milliseconds.
Slow readers skip intermediate states. The last snapshot remains readable
after the publisher is dropped.

## Schedule a transition

Use one `Transition` to change multiple controls on the same downbeat.
Every field applies at the next bar, including tempo, key and pad changes
that normally apply on the next beat. Omitted fields keep their values.
Use `PendingSwitch::Stop` to explicitly clear a selection.

```rust
use samplerlib::sampler::{
    Bpm, CommandId, Key, PendingSwitch, SamplerCommand, SamplerController,
    SamplerError, Transition, Uuid,
};

fn start_song(controller: &mut SamplerController, guide: Uuid) -> Result<CommandId, SamplerError> {
    controller.try_send(SamplerCommand::Transition(Transition {
        bpm: Some(Bpm::new(132.0)?),
        key: Some(Key::D),
        guide: PendingSwitch::Start(guide),
        ..Transition::default()
    }))
}
```

The transition occupies one queue slot. `SamplerCommand::apply` validates
every referenced asset before calling `SamplerControl::schedule_transition` once.
Direct implementations must also validate the whole request before changing
pending state. Reject empty requests, missing assets and explicit track
selections that conflict with a guide's linked track. Include the linked
track in the transition. A later accepted request that overrides any member
supersedes the entire pending transition. Never apply a partial transition.

## Track command results

The sampler creates a bounded 128-entry queue when you take its controller.
Send transport and arrangement requests with
`SamplerCommand::Playback(PlaybackCommand::Start)` and the other
`PlaybackCommand` variants. `try_send` returns a
controller-local `CommandId` on successful enqueue or reports
`CommandQueueFull` or `ControllerDisconnected` without blocking.

The sampler drains the commands present at the start of each render block.
When implementing a custom sampler, use `commands.drain()` to process the queued
`QueuedCommand` entries in order. Later arrivals wait until the next block.
If the queue belongs to the sampler, read `pending_count()` once and call
`try_recv()` that many times so each borrow ends before dispatch.

Pass the result of `queued.command.apply(sampler)` to
`events.acknowledge(frame, queued, result)`. Hosts implementing a subset of
the playback traits can match the commands directly. The helper emits
`CommandRejected { id, reason }` on error or `CommandApplied { id }` for
immediate changes and returns `None`. For a successful scheduled change,
store the returned ID alongside the pending change. Emit `CommandApplied`
at its actual frame or `CommandRejected` with `CommandRejection::Superseded`
if replaced. Emit one result for the whole transition.

Listen before sending commands. Results share the bounded event queue.
If `dropped_events()` increases, refresh visible state from the observer.
A snapshot cannot recover the outcome of every missed command.

## Render sampler audio

The `shared` feature provides `samplerlib::shared` without external
dependencies. Both `sampler` and `router` enable it independently
and re-export its audio types. `Bus::ALL` follows the slice order of
`AudioBlock::into_slices()`.

The sampler uses a fixed sample rate of 48,000 Hz, exposed as
`samplerlib::shared::SAMPLE_RATE`. Prepare input samples as stereo
`f32` frames at that rate before registering them.

Register assets and take the optional handles before entering the callback.
The sampler prepares the stretch processor on first track registration and shares
pitch filters across pads. It renders from borrowed slices and uses at most
four overlapping pad voices. The host owns the output buffers, routing,
device resampling and draining after the final block.

Create the output block with `AudioBlock::new(click, guide, track, pad)`. The
constructor returns `shared::AudioBlockLengthMismatch` if the slices have
different frame counts. Sampler code can convert it to `SamplerError` with `?`.
In an `AudioSource::render` implementation, call `block.into_slices()` to obtain
the four mutable slices in that order.

`AudioSource::render` overwrites every frame of each slice and writes silence to
outputs with no audio. Callers can reuse the slices without clearing them
between calls and mix the outputs after rendering.

## Play WAV clicks

Play two WAV clicks at 96 BPM on the default stereo output. The sampler
borrows the decoded audio, so this example keeps both samples in static
storage for the lifetime of the hardware callback.

```rust,no_run
use samplerlib::router::{AudioOutput, OutputPlan, OutputTarget, Router, Routing};
use samplerlib::sample::Sample;
use samplerlib::sampler::{Bpm, ClickSampler, Sampler, SamplerControl};
use std::sync::OnceLock;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    static CLICKS: OnceLock<[Sample; 2]> = OnceLock::new();
    let clicks = [Sample::load_from_wave("hard.wav")?, Sample::load_from_wave("soft.wav")?];
    let [hard, soft] = CLICKS.get_or_init(|| clicks);
    let mut sampler = Sampler::new();
    sampler.click_register_hard(hard.stereo_frames());
    sampler.click_register_soft(soft.stereo_frames());
    sampler.set_bpm(Bpm::new(96.0)?);
    sampler.start()?;

    let mut router = Router::new();
    let device = router.interfaces()?.into_iter()
        .find(|d| d.is_default && d.channel_counts.contains(&2))
        .ok_or("No default 48 kHz stereo output")?;
    let target = OutputTarget::new(device.id, Routing::stereo());
    router.set_plan(OutputPlan::new(target, vec![])?)?;
    router.start(sampler)?;
    std::thread::sleep(std::time::Duration::from_secs(5));
    router.stop();
    Ok(())
}
```

Keep the router alive for as long as you want audio. For interactive
control, [take the handles](#observe-playback-from-another-thread) before
passing the sampler to `router.start`.

## Route audio to hardware

Enable `router` for the `samplerlib::router` API. Enable
`sampler` alongside it to use the sampler as the source. On native
targets, `Router<S>` implements `AudioOutput` using CPAL. It opens 48 kHz
PCM outputs with the exact channel count of each mix. On wasm32-unknown-unknown, use
the [asynchronous browser router](#browser-output) or supply your own callback.

To play a prepared source through the default stereo output, keep the returned
router alive until playback ends. Call `stop()` to retrieve the source.

```rust
use samplerlib::router::{
    AudioOutput, AudioSource, Router, OutputPlan, OutputTarget, Routing,
};

fn start_stereo<S: AudioSource + 'static>(
    source: S,
) -> Result<Router<S>, Box<dyn std::error::Error>> {
    let mut router = Router::new();
    let device = router.interfaces()?.into_iter()
        .find(|d| d.is_default && d.channel_counts.contains(&2))
        .ok_or("No default 48 kHz stereo output")?;
    let target = OutputTarget::new(device.id, Routing::stereo());
    router.set_plan(OutputPlan::new(target, vec![])?)?;
    router.start(source)?;
    Ok(router)
}
```

The native router prepares streams on a worker thread. It starts on the first
available target and returns the source if none can open. A live plan change
requires the new primary to open successfully. Changing only the mix reuses
the stream. Standbys play silence. When the active stream fails, the worker
selects a ready backup and retries missing devices every 500 ms. A returning
primary stays on standby until selected or needed. Recovery runs independently
of polling. The event queue retains the latest 64 notifications and can
coalesce repeated underruns. Use `state()` to refresh the current selection.

The active callback pulls audio directly from the source. The four buses share
32 KiB of preallocated scratch space across all devices. The router renders
callbacks larger than 1,024 frames in successive blocks. It mixes directly
into `f32` outputs. Other formats use a preallocated conversion buffer per
stream and integer outputs saturate at full scale. Keep `AudioSource::render`
free of allocations, blocking calls and device management.

On the control thread, call `interfaces()` and let the user choose by
`InterfaceId`. IDs identify devices across refreshes within the backend session.
Names may repeat. Each interface reports the channel counts it can accept at 48 kHz. Choose a separate mix for each device.

```rust
use samplerlib::router::{
    AudioOutput, InterfaceId, OutputError, OutputPlan, OutputTarget, Routing,
};

fn select(output: &mut impl AudioOutput, main: InterfaceId, backup: InterfaceId)
    -> Result<(), OutputError>
{
    let mut primary = OutputTarget::new(main, Routing::separate_stereo());
    primary.preferred_buffer_frames = std::num::NonZeroU32::new(128);
    let fallback = OutputTarget::new(backup, Routing::stereo());
    output.set_plan(OutputPlan::new(primary, vec![fallback])?)
}
```

Each target can request a buffer size in frames. `OutputTarget::new` leaves
the preference at `None` for the device default. A request is a hint, so a
backend can use another supported size. At 48 kHz, 128 frames span about
2.67 ms. Read `OutputState::Playing { interface, buffer_frames }` from
`state()` or a `StateChanged` event after startup and each switch.
`buffer_frames` reports the negotiated size, or `None` for a variable or
unknown size. Always use the actual callback length when rendering.

Channel indices start at zero. `Routing::mono(8, 3)?` sends everything to
the fourth output of an eight-channel stream. `separate_mono()` uses four
outputs in click, guide, track, pad order. `separate_stereo()` uses four
successive left/right pairs in that order. `stereo()` mixes all buses to one
pair. Check the backup mix before a show since it may send click and guide to
the audience.

For a custom mix, pass a stream width and a vector of routes to
`Routing::new`. Each route adds `left * left_gain + right * right_gain` to
one output. Repeat a bus to feed multiple outputs or omit it to mute it.
`Route::mono` averages left and right. `Routing::mix` overwrites an interleaved
buffer of exactly `frames * channels` samples, silences unused outputs and
does no clipping or normalization. Leave headroom when summing signals.

Every `SamplerControl` implementation supports `AudioSource`. Implement `render` in a separate
`impl AudioSource` block when defining a sampler. A custom source only needs
`AudioSource`, which is available from both modules.

Hardware playback requires `AudioOutput::Source: AudioSource + 'static`
because the callback can outlive the call to `start`. The source can own
its samples in a `Vec<StereoFrame>` or share them through an
`Arc<[StereoFrame]>`. The built-in sampler borrows its assets, so use
static slices for hardware playback. A sampler storing slices borrowed from local variables
can still render offline with `AudioSource::render` or `Routing::render_and_mix`.

Set the plan first, then take any controller, observer or event receiver
before moving the sampler into the output. Keep those handles across retries.
The following helper expects a configured output.

```rust
use samplerlib::router::{AudioOutput, StartError};
use samplerlib::sampler::SamplerControl;

fn play<S: SamplerControl + 'static>(
    output: &mut impl AudioOutput<Source = S>,
    sampler: S,
) -> Result<(), StartError<S>> {
    output.start(sampler)
}
```

On failure, inspect `failure.error`, correct the plan if necessary and retry
with `output.start(failure.source)`. On success, `stop()` returns the concrete
source when playback ends.

Backend implementations follow these rules.

- `start` requires a plan and a stopped output. Return `MissingPlan` or
  `AlreadyStarted` if those conditions fail. Every startup error must return
  the submitted source in `StartError` and leave any active source untouched.
  The active device drives rendering.
  For each callback, pass the source, an `AudioBlock` over four preallocated
  slices and the device buffer to `Routing::render_and_mix`. It validates
  the buffer before rendering once. Standby devices must never advance the source.
- `set_plan` configures a stopped output or replaces a live plan. Prepare the
  new primary before switching at a block boundary. If preparation fails,
  keep the previous plan and stream. Retain the same source across switches.
- Prepare standby streams where possible. On loss, emit `InterfaceLost` and
  immediately use `first_ready` with the failed device excluded. It checks
  the primary then fallbacks in priority order. Never wait for a device to
  reopen before using a ready backup. Driver notification and stream startup
  can still cause an audible gap.
- If none are ready, enter `WaitingForInterface` and retry automatically.
  Stay on a working backup until another selection or failure. Emit
  `StateChanged` on transitions and `Underrun` on starvation. Poll
  `try_event()` for notifications and `state()` for the actual active device.
- Pause rendering while waiting for an interface. `stop()` cancels recovery,
  stops callbacks and returns the source, or `None` if already stopped.

## Listen for sampler events

Call `SamplerControl::listen()` once before moving the sampler to the audio thread.
The first call returns a receiver. Later calls return `None`, even if the
receiver has been dropped. On native targets, move the receiver to a worker.

```rust
use samplerlib::sampler::{SamplerControl, SamplerEvent};

fn listen_for_beats(sampler: &mut dyn SamplerControl) -> std::thread::JoinHandle<()> {
    let events = sampler.listen().expect("listener already taken");
    std::thread::spawn(move || {
        while let Ok(timed) = events.recv() {
            if timed.event == SamplerEvent::Beat {
                println!("Beat at frame {}", timed.frame);
            }
        }
    })
}
```

When rendering ends, drop the sampler before joining the worker. The receiver
drains queued events before reporting disconnection. Native `recv()` sleeps
for 1 ms between empty reads, so delivery can lag behind rendering. On wasm32
or in a UI loop, use `try_recv()` until it returns `TryRecvError::Empty` or
`TryRecvError::Disconnected`.

Sampler implementations should create a `SamplerEvents` queue with a nonzero
capacity before rendering and delegate `listen()` to it. Call
`emit(frame, event)` with the zero-based frame number since rendering began,
including the offset within the current block. Events before subscription
are ignored. The queue preserves emission order, including events on the same
frame. If the queue fills, it discards the incoming event and increments the
receiver's cumulative `dropped_events()` count.

## WebAssembly

The `wasm` feature builds the sampler, assets, mixer and browser router. The track stretcher needs
libclang and a WebAssembly C++ toolchain. Download and unpack WASI SDK 35.0
for your host. [WASI SDK 35.0 release](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-35)

From the samplerlib source directory, set `WASI_SDK_PATH` to the unpacked SDK
directory and build the library.

```sh
rustup target add wasm32-unknown-unknown
export WASI_SDK_PATH=/absolute/path/to/wasi-sdk-35.0
export SAMPLERLIB_SOURCE="$PWD"
export CC_SHELL_ESCAPED_FLAGS=1
export CXX_wasm32_unknown_unknown="$WASI_SDK_PATH/bin/clang++"
export CXXFLAGS_wasm32_unknown_unknown="--target=wasm32-wasip1 -fno-exceptions -fno-rtti -include \"$SAMPLERLIB_SOURCE/src/wasm-cxx-support.hpp\""
export CXXSTDLIB_wasm32_unknown_unknown=
export BINDGEN_EXTRA_CLANG_ARGS_wasm32_unknown_unknown=-fvisibility=default
cargo build --lib --target wasm32-unknown-unknown --features wasm
```

Use the same environment when building an application that depends on
`samplerlib` with the `wasm` feature. Set `SAMPLERLIB_SOURCE` to the source
directory for the version you depend on. If bindgen cannot find libclang,
set `LIBCLANG_PATH` to the directory containing the host's libclang library.

Load bytes with `Sample::from_wave_bytes` or `Sample::from_mp3_bytes`.
Pass the decoded stereo frames to the sampler and poll events with
`try_recv()`. If your host owns the audio context, keep using
`AudioSource::render` or `Routing::render_and_mix` in its callback and
handle any conversion from 48 kHz there.

### Browser output

For a custom source, `default-features = false, features = ["router"]`
works without the C++ toolchain. Build your application with wasm-bindgen
or wasm-pack and serve the generated JavaScript, snippets and WASM over
HTTPS or localhost. The router loads an AudioWorklet from a blob URL,
which your content security policy must allow.

Browser device access and playback are asynchronous. The browser
`Router<S>` has inherent async methods in place of the synchronous
`AudioOutput` implementation. Call the picker directly from a user gesture.
For a separate Play button, retain the router and selected ID between clicks.
If your application already has a browser output device ID, pass it to
`router.interface_for_sink(device_id)` to get an ID for this router.
The browser checks permission when opening the output.

```rust
use samplerlib::router::{
    AudioSource, InterfaceId, OutputPlan, OutputTarget, Router, Routing,
};

async fn choose<S>(router: &mut Router<S>) -> Result<InterfaceId, Box<dyn std::error::Error>> {
    if Router::<S>::supports_output_picker() {
        return Ok(router.select_audio_output().await?.id);
    }
    Ok(Router::<S>::DEFAULT_INTERFACE)
}

async fn play<S: AudioSource + 'static>(
    router: &mut Router<S>, id: InterfaceId, source: S,
) -> Result<(), Box<dyn std::error::Error>> {
    let routing = match router.max_channel_count(id).await? {
        8.. => Routing::separate_stereo(),
        4.. => Routing::separate_mono(),
        2.. => Routing::stereo(),
        _ => Routing::mono(1, 0)?,
    };
    router.set_plan(OutputPlan::new(OutputTarget::new(id, routing), vec![])?).await?;
    router.start(source).await?;
    Ok(())
}
```

When `supports_output_selection()` is true, you can also build a menu
from `router.interfaces().await?`. The picker and sink switching are
separate browser capabilities. The list includes the system default and
permitted outputs. Device labels can be hidden. Keep IDs local to one
router. The library never requests microphone access. Browser permissions
and the `speaker-selection` policy can restrict the list or reject a switch.

Inactive devices have empty `channel_counts`. Query `max_channel_count(id)`
to probe a device before playback. The router uses discrete channels up to
the Web Audio destination limit. Browsers with only media element sink
switching use a media stream for non-default devices, limited to stereo.
The OS and device determine how channels map to physical jacks. To split
click and guide left from track and pad right, use this mix on a stereo output.

```rust
use samplerlib::router::{Bus, Route, Routing};

let split = Routing::new(2, vec![
    Route::mono(Bus::Click, 0),
    Route::mono(Bus::Guide, 0),
    Route::mono(Bus::Track, 1),
    Route::mono(Bus::Pad, 1),
])?;
```

Keep the router alive. Both `start` and live `set_plan` try targets in
order until one opens. Only one device plays at a time. A failed switch
keeps the previous plan. Switching replaces the context and may skip
queued audio. On device changes, refresh the list and reapply a plan.
There is no background retry. Poll `try_event()` for state changes,
underruns and backend failures. Call `stop()` to retrieve the source.

Rendering runs on the browser main thread. The worklet consumes three
queued blocks of 512 frames by default (32 ms total at 48 kHz).
`preferred_buffer_frames` adjusts each block between 128 and 4096 frames.
Long main-thread tasks or background throttling can cause dropouts.
Run `node --test src/router/browser/tests.mjs` with Node 22 or newer to test the
browser adapter and worklet.

## Detect chords

Build with the `bin` feature to use the chord command. Supply the major key,
tempo and beat offset in samples at the original rate. Use pitch classes
from C = 0 to B = 11 for the key. See the [analysis workflow](cli.md#analyze-a-recording).

```sh
cargo run --no-default-features --features bin -- chords song.mp3 \
  --key 6 --bpm 78 --beat-offset 23194
```

For 6/8, pass `--beats-per-bar 6` to both `downbeat` and `chords` and
count eighth notes in `--bpm` and `--bar-offset`. Both commands default to
four beats per bar. The BPM detector estimates a pulse without identifying
the time signature. For example, 137 eighth notes per minute corresponds to
`play --meter 6/8 --bpm 68.5 --track-bpm 68.5`. Playback uses quarter notes
for whole-beat offsets too. Add any remaining eighth note to the frame
offset at 48 kHz after resampling. Playback defaults to `--meter 4/4`.

Each beat includes a Nashville chord label when the analysis supports one,
along with an observation class and confidence. Uncertain harmonic beats may
still carry a chord label. Silence and non-harmonic observations remain
separate. The optional `--repetition-refinement` switch lets confident,
acoustically similar passages contribute limited evidence to uncertain beats
on a second decoding pass. Its output reports the eligible source passage
runs, source beats, supported target beats, and labels changed. It is off by
default because it adds work and has not been shown to improve results
consistently across recordings.
