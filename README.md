# samplerlib

[![CI](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml/badge.svg)](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)

`samplerlib` is a Rust audio library for live playback and audio preparation.
It combines a metronome, backing tracks, spoken cues, and looping tonic pads
in one engine, with native audio output and a WebAssembly browser backend.

The crate is currently `0.3.x`; its public API may change before `1.0`.

## Features

- 4/4 and 6/8 metronome with hard, soft, and weighted clicks, tempo changes,
  count-ins, and changes scheduled on bar boundaries.
- WAV and MP3 sample decoding, backing tracks with tempo and key adjustment,
  and section guides with loops and scheduled jumps.
- Named voice cues, lead-in alignment, and the `.cuebank` format for compact,
  compressed cue collections.
- Transposable tonic pads with looping, crossfades, volume envelopes, and
  adjustable brightness.
- Native device selection and separate click, pad, guide, and track output
  routes; browser playback through CPAL's WebAudio backend.
- Optional streaming beat-grid offset and musical key detection, tempo
  detection, and spoken-cue processing.

## Install

Install the crates.io release:

```sh
cargo add samplerlib@0.3.1
```

To build from the repository instead, use
`cargo add --git https://github.com/xilefmusics/samplerlib samplerlib`.

## Quick start

Load click samples, create the sampler, and control playback through a cloned
controller:

```rust,no_run
use samplerlib::sample::Sample;
use samplerlib::sampler::{PlaybackError, Sampler};

fn main() -> Result<(), PlaybackError> {
    let mut sampler = Sampler::new()?;
    let events = sampler.listen().ok_or("sampler is already being listened to")?;
    sampler.register_click_hard(Sample::load_from_wave("hard.wav")?)?;
    sampler.register_click_soft(Sample::load_from_wave("soft.wav")?)?;
    let controller = sampler.get_controller();
    controller.set_bpm(96.0)?;
    controller.start()?;
    std::thread::sleep(std::time::Duration::from_secs(5));
    controller.stop()?;
    for event in events {
        eprintln!("{event:?}");
    }
    Ok(())
}
```

`Sampler::new()` opens the system default output. Native builds need the
platform audio development libraries. The sampler's time-stretching dependency
also needs a C++ compiler and libclang.

## Cargo features

| Feature | Enabled by default | Adds |
| --- | :---: | --- |
| `sampler` | Yes | Playback engine, audio devices, samples, tracks, cues, and pads |
| `bin` | No | `samplerlib` command line for sampler playback and audio algorithms |
| `audio-reader` | Yes | `sample::AudioChunkReader` for bounded WAV and MP3 decoding |
| `detect-beat-offset` | No | Beat-grid phase detection with `BeatOffsetStreamAnalyzer` |
| `detect-bpm` | No | BPM and tempo-change detection in `samplerlib::algorithms` |
| `detect-musical-key` | No | Key detection with `MusicalKeyStreamAnalyzer` |
| `process-voice-cue` | No | Spoken-cue alignment and dynamics processing |
| `wasm` | No | Sampler with CPAL's WebAudio backend for `wasm32-unknown-unknown` |

The algorithm features can be built without the sampler and its audio device
dependencies:

```toml
samplerlib = { version = "0.3.1", default-features = false, features = ["detect-beat-offset", "detect-bpm", "detect-musical-key", "process-voice-cue"] }
```

Enable `audio-reader` to use `sample::AudioChunkReader::open` on WAV or MP3
paths. It reports the sample rate and channel count, and `read_chunk()` returns
interleaved `f32` samples in chunks of at most 4,096 frames. The `sampler` and
`bin` features enable it automatically.

Build the command line with `cargo build --no-default-features --features bin`.
It provides `play`, `bpm`, `beat-offset`, `musical-key`, and `process-voice-cue`
subcommands. The playback command uses the default audio output and runs until
the process is interrupted. Provide any nonempty subset of click, pad, track,
and guide inputs. Supply hard and soft clicks separately with `--click-hard`
and `--click-soft`. Pad samples loop over their full length at root C unless
`--pad-key` specifies the sample's actual root. Track source metadata defaults
to 120 BPM, key C, and a zero beat offset; `--bpm` and `--key` set the sampler
tempo and target key, while `--track-bpm`, `--track-key`,
`--track-offset-frames-till-first-beat`, and
`--track-offset-beats-till-first-bar` set the track source metadata. The frame
offset is measured at the track's decoded sample rate. A
guide requires both a JSON arrangement and a `.cuebank` file. Section names
should match cue names in the bank. Count-in numbers use cues named `one`
through `six` from the cue bank. When a track and guide are both selected,
playback includes a one-bar lead-in so the guide speaks the first section before
the track reaches its configured beat offset. With a guide arrangement loaded,
the command lists its sections and repeatedly prompts for a one-based section
number or `l` to loop the current section. Each number queues a jump to that
section after the current section finishes, disabling its loop if needed. A
later selection during the same section replaces the earlier one. Press Ctrl-D
to stop playback.

For example, `arrangement.json` can contain:

```json
{
  "id": "song",
  "sections": [
    { "name": "Verse", "bars": 8 },
    { "name": "Chorus", "bars": 16 }
  ]
}
```

Start a combination of sources like this:

```sh
cargo run --no-default-features --features bin -- play \
  --click-hard hard.wav --click-soft weak.wav --pad tonic.wav --track backing.mp3 \
  --bpm 96 --track-bpm 90 --key d --track-key c \
  --track-offset-frames-till-first-beat 23194 --track-offset-beats-till-first-bar=-1 \
  --guide-json arrangement.json --cuebank cues.cuebank
```

Algorithm commands accept WAV or MP3 audio. Beat offset also needs the track
tempo, and voice cue processing writes a processed WAV file. Detection commands
decode audio in chunks; beat offset uses a temporary PCM file for its final
refinement. Voice cue processing still uses the algorithm's buffer-based API:

```sh
cargo run --no-default-features --features bin -- bpm track.mp3
cargo run --no-default-features --features bin -- beat-offset track.wav --bpm 120
cargo run --no-default-features --features bin -- musical-key track.mp3
cargo run --no-default-features --features bin -- process-voice-cue intro.mp3 --output intro-processed.wav
```

## Profile detection on an MP3

With `resources/example_key_F_sharp_bpm_78.mp3` in your checkout, run:

```sh
cargo run --release --example mp3_detection_profile --features detect-musical-key,detect-beat-offset,detect-bpm
```

Pass `-- path/to/track.mp3 120` to use another file and supply its tempo in BPM.
The example measures streaming beat offset, BPM, and streaming musical key
separately, then runs all three in one process. Each row includes MP3 decoding
and reports wall time, process CPU time, peak Rust heap, and peak resident memory.
The two streaming analyzers consume chunks of mono PCM. Beat offset uses a
temporary WAV for final refinement, and key detection retains per-frame spectra.
BPM detection still uses a full mono PCM buffer.

## Documentation

- [Usage guide](docs/guide.md): playback, controllers, tracks, cues, pads,
  output routing, and WebAssembly.
- [Beat offset detection](docs/beat_offset_detection.md): estimate beat phase
  and optionally refine tempo over longer recordings.
- [Musical key detection](docs/musical-key.md): estimate key, rank candidates,
  and identify sustained changes in key.
- [Voice cue processing](docs/process_voice_cue.md): align and prepare spoken
  cues, inspect processing results, and handle review flags.
- [CueBank format](docs/cuebank.md): named cues, anchors, binary layout, and
  resource limits.
- [Beat offset benchmarks](docs/beat_offset_benchmarks.md): synthetic
  accuracy and performance results for the detector.
- [Audio algorithm CLI benchmarks](docs/algorithm_cli_benchmarks.md): release
  timings for BPM, beat offset, and musical key on the bundled MP3.
- [Contributing](CONTRIBUTING.md): development setup and project checks.
- [Changelog](CHANGELOG.md)
- [Security policy](SECURITY.md)

## License

This project is distributed under the [GNU Affero General Public License v3.0
only](LICENSE) (`AGPL-3.0-only`).
