# samplerlib usage guide

This guide covers the library API. Build an application around
`SamplerController` to change playback while it runs.

## Contents

- [Start a sampler](#start-a-sampler)
- [WebAssembly](#webassembly)
- [Choose an audio output](#choose-an-audio-output)
- [Control playback from another thread](#control-playback-from-another-thread)
- [Mix and inspect playback](#mix-and-inspect-playback)
- [Play backing tracks](#play-backing-tracks)
- [Play tonic pads](#play-tonic-pads)
- [Configure a pad WAV](#configure-a-pad-wav)

## Start a sampler

```rust,no_run
use samplerlib::sample::{Sample, SamplePack};
use samplerlib::sampler::{Meter, PlaybackError, Sampler};

fn main() -> Result<(), PlaybackError> {
    let sampler = Sampler::new()?;
    sampler.set_sample_pack(SamplePack {
        click_hard: Sample::load_from_wave("hard.wav")?,
        click_soft: Sample::load_from_wave("soft.wav")?,
        ..SamplePack::default()
    })?;
    let controller = sampler.get_controller();
    controller.set_bpm(96.0)?;
    controller.set_meter(Meter::SixEight)?;
    controller.start()?;
    std::thread::sleep(std::time::Duration::from_secs(5));
    controller.stop()?;
    Ok(())
}
```

The default sample pack is empty. Load the click and guide samples your
application needs, then pass them to `set_sample_pack` while the sampler is
running.

`Sampler::new()` opens the system default output. Audio stays silent until the
controller starts it. Keep the sampler alive while it plays. On native targets,
the sampler retries the current default output if its active device stops
working.

- In 4/4, BPM counts quarter notes. The hard sample plays on each beat and
  the soft sample plays on the intervening eighth notes.
- In 6/8, BPM counts quarter notes. At 75 BPM, the sampler plays 150 eighth-note
  clicks per minute. In weighted mode, the hard sample plays on counts 1 and 4,
  and the soft sample plays on counts 2, 3, 5, and 6.
- The tempo range is 20–400 BPM.

## WebAssembly

The `wasm` feature uses CPAL's WebAudio backend. The track stretcher needs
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

Create `Sampler::new()` from a browser user gesture so the browser can start its
audio context. The render timeline
runs from the WebAudio callback without spawning Rust threads. Sample
registrations are applied synchronously on the calling thread. Browser device
selection is controlled by the browser, so `set_audio_device` is unavailable.

Browser code should load audio bytes itself and use `Sample::from_wave_bytes`
with `register_track`, `register_cue`, or `register_pad`. The path-based loading
helpers expect a filesystem and are intended for native targets. The track
stretcher runs in WebAssembly. Use `try_wait_for_stop()` in browser code because
`wait_for_stop()` blocks.

## Choose an audio output

`Sampler::new()` starts on the system default output. List output devices and
switch to one while the sampler is running:

```rust,ignore
let sampler = Sampler::new()?;
let devices = sampler.list_audio_devices()?;
for (index, device) in devices.iter().enumerate() {
    println!("{index}: {}", device.name());
}
sampler.set_audio_device(&devices[0])?;
```

With `Sampler::new()`, the sampler reconnects to the system default output if
the active device becomes unavailable.

On native targets, you can route the click, pad, guide, and track to separate
stereo output pairs. Each `AudioOutputRoute` selects a device by the ID returned
by `AudioDevice::id()` and a zero-based `channel_start`. Set `device_id` to
`None` to use the system default output. For example, provide a route for each
group and construct the sampler like this:

```rust,ignore
use samplerlib::sampler::{AudioOutputRoute, Sampler};

let route = |device_id, channel_start| AudioOutputRoute {
    device_id,
    channel_start,
};
let routes = [
    route(Some(click_device_id), 0),
    route(Some(pad_device_id), 0),
    route(Some(guide_device_id), 0),
    route(Some(track_device_id), 0),
];
let sampler = Sampler::new_with_audio_output_routes(routes)?;
```

The route array order is click, pad, guide, then track. A route writes to two
adjacent channels beginning at `channel_start`; the device must support that
pair. Routes can use different devices, or separate channel pairs on a device
with enough output channels. Use `sampler.set_audio_output_route(index, route)`
to change one of the four routes while the sampler runs. Route indices use the
same order as the array.

Use `Sampler::new_with_audio_output_routes_and_buffer_frames(routes, frames)`
to choose a native output buffer size as well. The output devices must support
the requested size. The sampler uses that size when switching devices and
reopening a stream. `set_audio_device()` is for the single-output sampler made
with `Sampler::new()`; use `set_audio_output_route()` for a routed sampler.

## Control playback from another thread

Get a controller after creating the sampler, then clone it into any thread that
needs to control playback. Clones share the same sampler controls.

```rust,no_run
use samplerlib::sampler::{PlaybackError, Sampler};

fn main() -> Result<(), PlaybackError> {
    let sampler = Sampler::new()?;
    let controller = sampler.get_controller();
    let control_thread = std::thread::spawn({
        let controller = controller.clone();
        move || {
            controller.start()?;
            std::thread::sleep(std::time::Duration::from_secs(5));
            controller.set_bpm(104.0)?;
            std::thread::sleep(std::time::Duration::from_secs(5));
            controller.stop_next_bar()
        }
    });
    sampler.wait_for_stop()?;
    control_thread.join().map_err(|_| "controller thread panicked")??;
    Ok(())
}
```

`SamplerMessageQueue` remains available for setup commands. Attach a queue after
creating the sampler with `sampler.attach_message_queue(queue)?`. The first
`start()` begins playback from the
first beat. `pause()` holds the playback position and the next `start()` resumes
it. Repeated starts have no effect during playback. `stop()` silences audio and
wakes `wait_for_stop()`, which releases the playback handles. Create a new
sampler to play again after it stops.

`stop_next_bar()` finishes the current bar and stops before the next downbeat.
If queued before playback starts, it lets the first bar play. It wakes
`wait_for_stop()` at the boundary, just as `stop()` does.

Use `controller.playback_status()?` to read status from another thread.

Audio reads the latest settings at the start of each render buffer. Tempo
changes keep the pending click on schedule and use the new tempo for subsequent
intervals. Controller methods return an error if their value is invalid or the
sampler has been dropped.

`controller.set_click_volume(0.5)` sets the volume of both click samples.
`controller.set_guide_volume(0.5)` sets the volume of the spoken count-in.
Both require audio output and accept values from `0.0` (mute) to `1.0`
(full volume, the default). Changes apply to the next render buffer, including
samples already playing.

`controller.stop_guide()` mutes spoken count-ins and section cues while they
continue on the playback timeline. `controller.start_guide()` unmutes them
at the volume set by `set_guide_volume()`. Both controls require audio output and
take effect on the next render buffer.

## Mix and inspect playback

Mute or unmute an individual mixer channel with `set_muted()` or `toggle_mute()`.
The available channels are `MixerChannel::Click`, `Guide`, `Pad`, and `Track`.
Volume controls remain independent of mute state; for example:

```rust,ignore
use samplerlib::sampler::MixerChannel;

controller.set_muted(MixerChannel::Track, true)?;
controller.set_muted(MixerChannel::Track, false)?;
controller.toggle_mute(MixerChannel::Pad)?;
```

`controller.playback_status()` reports the transport state and BPM along with
available mixer, pad, and track status. The mixer status includes meter, click
mode and volume, guide state and volume, track volume, and per-channel mute
state. Pad status includes its selected preset, key, volume, brightness,
envelope settings, and whether it is playing. Track status includes its key,
current phase, and section position when one is active.

To apply a change on the downbeat of the next bar, use a next-bar controller
method.

```rust,ignore
controller.set_bpm_next_bar(104.0)?;
controller.set_meter_next_bar(Meter::SixEight)?;
controller.set_mode_next_bar(Mode::Hard)?;
```

A next-bar command queued at startup takes effect at the start of the second
bar. The last pending value for each setting wins. The audio downbeat triggers
the changes.

Use `apply_next_bar()` when tempo, meter, click mode, or track changes need to land
on the same downbeat. A section jump can also set whether the destination
loops. Supply an ID to match the result to your request.

```rust,ignore
use samplerlib::sampler::{Meter, NextBarChange, SectionJump, TrackSelection};

controller.apply_next_bar(NextBarChange {
    id: 42,
    bpm: Some(104.0),
    meter: Some(Meter::SixEight),
    track: Some(TrackSelection::Select(track_id)),
    section: Some(SectionJump { index: 1, looping: true }),
    ..NextBarChange::default()
})?;
```

Only one coordinated change can be pending. Another returns `WouldBlock`
until the renderer takes it. Before playback, the target is the second bar.
A coordinated change takes precedence over separate commands for the same
fields at that downbeat. An unavailable section skips the whole coordinated
change.

Use `sampler.take_events()` to get the feedback receiver once. Poll `try_recv()` for
`NextBarApplied` or `NextBarSkipped` with the supplied ID. Standalone
`jump_to_section_next_bar()` calls report `SectionJumped` or
`SectionJumpSkipped`.
Events describe the render timeline, which can run ahead of hardware playback.
The receiver buffers up to 128 events. If it fills, new events are dropped,
and `take_dropped_count()` returns and resets the number dropped. A stop
discards changes whose downbeat has yet to render.

`controller.count_in_next_bar()` plays the guide samples alongside the clicks
for one bar. In 6/8 it plays 1 / 2 / 3 / 2 / 3 / 3 on the eighth notes. In 4/4
it plays 1 / 2 / 3 / 4 on the quarter notes. The count-in requires audio output
and uses the meter that takes effect on its downbeat.

Use a cue bank to replace the first spoken count with a section name.
For example, the intro cue plays “Intro, two, three, four” in 4/4.
Section count-ins use the existing output and guide volume. The last plain
or section count-in requested before the downbeat takes effect.

```rust,ignore
let sampler = Sampler::new()?;
let intro = sampler
    .load_cues([CueConfig {
        id: "intro".into(),
        path: "audio/intro.wav".into(),
    }])?
    .into_iter()
    .next()
    .ok_or("Intro cue was not loaded")?;
let controller = sampler.get_controller();
controller.count_in_section_next_bar(intro)?;
controller.start()?;
```

Use `CueBank::load` with `CueConfig { id, path }` entries for custom WAVs.
For encoded `.cuebank` data, load the library cuebank and register it directly:

```rust,ignore
let cues = samplerlib::cuebank::CueBank::load(&bytes, 48_000)?;
let cue_ids = sampler.register_cue_bank(cues)?;
```

The sampler keeps the cues mono internally and converts them to the render
sample rate. It aligns `anchor_sample` with the cue’s count-in beat by starting
the full sample that many frames early; samples before the anchor remain as
lead-in. WAV cues and cues registered from `Sample` use anchor zero.
For offline alignment and dynamics processing of voice cues, see the
[voice cue processing guide](process_voice_cue.md).

## Play backing tracks

Call `controller.set_track_volume(0.5)` to adjust the backing-track level
independently of the click and guide. With audio output configured, the control
accepts `0.0` (mute) through `1.0` (full volume, the default). Changes apply on
the next render buffer and carry over when you switch tracks. A muted track
continues playing in sync.

Set `TrackConfig::offset`
(signed source frames) and `TrackConfig::offset_beats` (signed whole beats) to
adjust alignment. The sampler uses the track BPM and source sample rate to
round `offset_beats` to the nearest source frame, then adds `offset`. A positive
total places the first beat later in the source, a negative total places the
first beat before the source begins, and zero places it at the start. When a
track starts with a count-in, the track timeline begins one count-in bar early
so the configured offset lands on the first beat as the count-in finishes.

Use `TrackBank::with_generated_track_count_in()` when the configured offset
marks the first musical downbeat. The sampler generates the preceding count-in
when the guide is enabled or the track has sections. Longer pickups preserve
the start of the recording by beginning playback on an earlier bar. For tracks
with sections, subsequent cues play on the preceding section's last bar.

To register several tracks, pass their configs to `sampler.load_tracks`. WAV
and MP3 files are decoded into memory before playback. Set `TrackConfig::key` and
`TrackConfig::bpm` to the recording's original key and tempo. The track
follows the sampler's BPM while keeping its pitch. Use `controller.set_bpm(72.0)`
to change tempo at the next eighth-note click boundary, or
`controller.set_bpm_next_bar(72.0)` to apply it on the next downbeat.

If MP3 data is already in memory, decode it with `Sample::from_mp3_bytes(&bytes)`
and pass the result to `sampler.register_track(config, sample)`. It decodes the
byte slice directly without needing a temporary file. For MP3 files on disk,
`Sample::load_from_mp3(path)` is the path-based equivalent.

`sampler.load_tracks(configs)` returns `TrackId`s in config order after the
audio renderer has registered them. To use `TrackBank` options such as section
count-ins, load a bank and pass it to `sampler.load_track_bank(bank)`. You can
then switch tracks through the controller; while playing, the switch takes
effect at the next downbeat.

Call `controller.set_key(MusicalKey::B)` to retune both the active track and
tonic pad. The selection applies to subsequent tracks and pads. Until you
select a key, tracks play in their original key.
Track transposition uses the shortest semitone interval without affecting
tempo. Signalsmith Stretch processes pitch and tempo changes together.
Building the dependency requires a C++ compiler and libclang.

```rust,no_run
use samplerlib::sampler::{MusicalKey, PlaybackError, Sampler, TrackConfig};

fn main() -> Result<(), PlaybackError> {
    let track_configs = [TrackConfig {
        id: "center".into(),
        path: "audio/backing.wav".into(),
        bpm: 66.0,
        key: MusicalKey::A,
        offset: 0,
        offset_beats: 0,
        sections: vec![],
    }];
    let sampler = Sampler::new()?;
    let center = sampler
        .load_tracks(track_configs)?
        .into_iter()
        .next()
        .ok_or("Center track was not loaded")?;
    let controller = sampler.get_controller();
    controller.set_bpm(66.0)?;
    controller.set_track_next_bar(Some(center))?;
    controller.count_in_next_bar()?;
    controller.start()?;
    sampler.wait_for_stop()?;
    Ok(())
}
```

Call `set_track(Some(id))` before `start()` to start a track on the first
downbeat. `set_track_next_bar(Some(id))` switches or restarts a track on the next
downbeat, which is the start of the second bar when queued before playback.
Use `set_track_next_bar(None)` to clear the track at that boundary. During
playback, `set_track` also schedules the next downbeat. The last selection
queued for each downbeat wins. At the end of a WAV, the track goes silent and
the transport continues. Tracks, click, guide, and pads all use the selected
audio output; their volume controls adjust the mix.

Set `TrackConfig::sections` to the ordered sections in the song, or use an empty
list for a track without a section guide.

```rust,ignore
sections: vec![
    TrackSection {
        name: "Verse 1".into(),
        bars: 8,
    },
    TrackSection {
        name: "Chorus".into(),
        bars: 16,
    },
],
```

The sampler plays a count-in on the first bar of each section, starting on
the downbeat where the track is selected. With cues loaded using
`sampler.load_cues(configs)`, the sampler
matches section names to cue IDs after lowercasing and treating punctuation and
other non-alphanumeric characters as spaces. It uses an exact match when possible
or the longest cue ID that matches the beginning of the name. For example,
`Verse 1 (repeat)` uses `verse-1`. With no matching cue or no cue bank, the sampler
plays the plain count-in. A manual count-in queued for the same downbeat takes
precedence. Restarting a track restarts its section sequence. The sampler counts
transport bars, so match its meter to the recording. Read the metadata
with `TrackBank::sections(track_id)`.

Use `TrackBank::with_section_count_in_before_start()` for recordings like
Center that include one count-in bar before the Intro. The first section's
cue plays over that bar. Each following section's cue plays over the last
bar of the preceding section. Specify section lengths in musical bars and
leave the opening count-in bar out of those lengths.

During a section, call `controller.set_section_loop(true)` to repeat its
backing audio and count-in until you call `controller.set_section_loop(false)`.
The change takes effect on the next downbeat. Turning looping off lets the
current pass finish and playback continue. Selecting, restarting, or clearing
a track cancels the loop. The command has no effect when there is no active
section.

Call `controller.jump_to_section_next_bar(index)` to start the selected track
at that section on the next downbeat. Indices start at zero and follow
`TrackConfig::sections`. The last jump queued for a downbeat takes precedence.
A successful jump clears any active loop and plays the destination count-in.
Call `set_section_loop(true)` for the same downbeat to loop the destination.
The sampler calculates the destination from
the track offset, track BPM, and transport meter at the jump. If there is no
selected track, the index is absent, or the destination falls beyond the WAV,
playback continues as scheduled.

Call `controller.jump_next(index)` during a section to jump to that section
when the current section finishes. The request stays pending while a section
loops. Calling it again during the same section replaces the previous target.
Successful jumps and skipped destinations are reported as `SectionJumped` and
`SectionJumpSkipped` events.

## Play a section guide without a backing track

Load cue audio and a guide arrangement independently. A guide arrangement names
the sections and gives each section a bar count; its timing follows the current
sampler BPM and meter. Selecting a guide does not select or require a track.

```rust,ignore
use samplerlib::sampler::{CueConfig, GuideConfig, GuideSection, PlaybackError, Sampler};

fn main() -> Result<(), PlaybackError> {
    let sampler = Sampler::new()?;
    sampler.load_cues([
        CueConfig {
            id: "verse".into(),
            path: "audio/verse.wav".into(),
        },
        CueConfig {
            id: "chorus".into(),
            path: "audio/chorus.wav".into(),
        },
    ])?;
    let guide = sampler.register_guide(GuideConfig {
        id: "song".into(),
        sections: vec![
            GuideSection {
                name: "Verse 1".into(),
                bars: 8,
            },
            GuideSection {
                name: "Chorus".into(),
                bars: 16,
            },
        ],
    })?;
    let controller = sampler.get_controller();
    controller.set_bpm(66.0)?;
    controller.set_guide(Some(guide))?;
    controller.start()?;
    sampler.wait_for_stop()?;
    Ok(())
}
```

Section names are matched to cue IDs using the same normalized name matching as
track sections. `set_guide(None)` clears the selected arrangement at the next
downbeat. `start_guide()` and `stop_guide()` control whether spoken guide audio
is audible; they do not select or stop the arrangement.

## Play tonic pads

This example loads a user-provided pad preset, starts it at its root, and
transitions to it in D. Pad controls are methods on `SamplerController`.

While the sampler is running, `sampler.load_pads(configs)` appends pad samples
and returns their `PadId`s in config order after they are ready for selection.
You can then call `controller.set_pad()` or `set_pad_and_key()` with a returned
ID.

```rust,no_run
use samplerlib::sampler::{MusicalKey, PadSampleBank, PlaybackError, Sampler};

fn main() -> Result<(), PlaybackError> {
    let configs = [PadSampleBank::bundled_configs("audio/pads")
        .find(|pad| pad.id == "choir")
        .ok_or("Choir preset was not found")?];
    let sampler = Sampler::new()?;
    let choir = sampler
        .load_pads(configs)?
        .into_iter()
        .next()
        .ok_or("Choir pad was not loaded")?;
    let controller = sampler.get_controller();
    controller.start_pad()?;
    std::thread::sleep(std::time::Duration::from_secs(8));
    controller.set_pad_and_key(choir, MusicalKey::D)?;
    Ok(())
}
```

The first registered pad and its root key are selected initially. Use
`set_key()` or `set_pad()` to change one part of the selection.
`set_pad_and_key()` updates both in one transition. `stop_pad()` releases the
voices and keeps the selection for the next `start_pad()`. The controller's
`stop()` still ends the session. `set_pad_volume()` accepts `0.0..=1.0` and smooths changes over
20 ms. Attack and release default to 5,039 ms. Changes apply when the next
attack or release begins, with a 5 ms minimum.

Adjust the pad EQ during playback with
`controller.set_pad_brightness(0.5)?`.
Brightness persists across pad and key changes and across pad stop and start.
Finite values are clamped to `0.0..=1.0`, and NaN and infinity return
`InvalidInput`. The low-pass cutoff follows a logarithmic scale from 250 Hz to
15 kHz, capped at 45% of the sampler's render rate. The default
initial brightness is 1.0, with a 50 ms smoothing time constant. Set
`initial_brightness`, `min_cutoff_hz`, `max_cutoff_hz`, and
`smoothing_time_ms` in a `TonicPadEqConfig` and pass it to
`sampler.set_tonic_pad_eq_config(config)` to change those defaults.

Pad audio continues while the metronome transport is idle. The pad-enabled
sampler prepares audio on a worker with one 128-frame block of nominal
lookahead. The audio output converts prepared samples to the selected device's
sample rate. If output underruns, audio fades to silence and resumes at its
current timeline position. A full pad command queue returns `WouldBlock`.

### Configure a pad WAV

Set frame values from the original stereo WAV. The example uses a 48 kHz
WAV with 480,000 source frames. End frames are exclusive. Keep the loop
inside the sample range and the crossfade at or below half of the loop span.
A zero-frame overlap makes a hard wrap. Use `Linear` if an equal-power
overlap sounds louder with correlated material.

```rust,no_run
use samplerlib::sampler::{LoopCrossfade, MusicalKey, PadConfig, PadSampleBank};

fn main() -> std::io::Result<()> {
    let room = PadConfig {
        id: "room".into(),
        name: "Room".into(),
        path: "room.wav".into(),
        source_sample_rate: 48_000,
        root_key: MusicalKey::FSharp,
        sample_start: 0,
        sample_end: 480_000,
        loop_start: 48_000,
        loop_end: 432_000,
        loop_crossfade_frames: 24_000,
        crossfade: LoopCrossfade::EqualPower,
        gain_db: 0.0,
    };
    let bank = PadSampleBank::load([room])?;
    let _room = bank.id("room");
    Ok(())
}
```

Use `PadSampleBank::bundled_configs("audio/pads")` as a starting point when
you have WAV files matching the preset filenames, or create custom configs for
your own samples.
The bank fully decodes its WAVs in memory before playback. Loading just the
pads you need reduces startup time and memory use. Pad gain is trimmed by a
fixed bank-wide factor when needed, then reduced smoothly as voices overlap
to keep their combined peak in range.
Use the controller's click, guide, track, and pad volume methods to balance
their shared output.
