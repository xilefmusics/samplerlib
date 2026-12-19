# samplerlib

[![CI](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml/badge.svg)](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)

`samplerlib` is a Rust audio library for live playback and audio preparation.
It combines a metronome, backing tracks, spoken cues, and looping tonic pads
in one engine, with native audio output and a WebAssembly browser backend.

Use the [Rust guide](docs/guide.md) to embed playback in an application or
the [CLI guide](docs/cli.md) to play and analyze WAV or MP3 files. For the
published API, see [docs.rs](https://docs.rs/samplerlib).

## Install

Native playback requires a C++ compiler, libclang, and your platform's audio
development libraries. On Ubuntu, install `g++`, `libclang-dev`, `libasound2-dev`,
and `pkg-config`. For browser builds, follow the
[WebAssembly setup](docs/guide.md#webassembly).

Add the published release to your Rust project. The API may change before 1.0.

```sh
cargo add samplerlib@0.3.1
```

This README describes the repository. For chord and downbeat detection or
the latest CLI options, use a checkout or add the Git dependency instead.

```sh
cargo add --git https://github.com/xilefmusics/samplerlib samplerlib
```

## Play a metronome

Place `hard.wav` and `soft.wav` in your working directory. From a repository
checkout, try a 6/8 click at 150 eighth notes per minute. Press Ctrl-C to stop.

```sh
cargo run --features bin -- play --meter 6/8 --bpm 75 \
  --click-hard hard.wav --click-soft soft.wav
```

For a native Rust application, this example plays a 4/4 click at 96 BPM
through the default output. It requests a stop after five seconds and waits
for the current bar to finish.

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

## Cargo features

| Feature | Enabled by default | Adds |
| --- | :---: | --- |
| `sampler` | Yes | Playback engine, audio devices, samples, tracks, cues, and pads |
| `bin` | No | `samplerlib` command line for sampler playback and audio algorithms |
| `audio-reader` | Yes | `sample::AudioChunkReader` for bounded WAV and MP3 decoding |
| `detect-beat-offset` | No | Beat-grid phase detection with `BeatOffsetStreamAnalyzer` |
| `detect-bpm` | No | BPM and tempo-change detection in `samplerlib::algorithms` |
| `detect-chords` | No | Beat-synchronous Nashville chord recognition |
| `detect-downbeat` | No | Musical bar phase and signed first-bar offset detection |
| `detect-musical-key` | No | Key detection with `MusicalKeyStreamAnalyzer` |
| `process-voice-cue` | No | Spoken-cue alignment and dynamics processing |
| `wasm` | No | Sampler with CPAL's WebAudio backend for `wasm32-unknown-unknown` |

For analysis without audio devices, disable default features and select only
the algorithms you need. For example, to read files and estimate tempo, add
this to `Cargo.toml`.

```toml
[dependencies.samplerlib]
version = "0.3.1"
default-features = false
features = ["audio-reader", "detect-bpm"]
```

Both `sampler` and `bin` enable `audio-reader`. Open a WAV or MP3 with
`sample::AudioChunkReader::open` and call `read_chunk()` for up to 4,096
frames of interleaved `f32` samples at a time.

## Documentation

| Guide | What it covers |
| --- | --- |
| [Command line](docs/cli.md) | All seven commands, interactive guides, and [6/8 timing](docs/cli.md#convert-analysis-to-playback) |
| [Rust playback](docs/guide.md) | Controllers, tracks, cues, pads, output routing, and WebAssembly |
| [Beat offset](docs/beat_offset_detection.md) | Beat phase and optional tempo refinement |
| [Downbeat](docs/downbeat_detection.md) | Bar alignment, signed offsets, and confidence |
| [Musical key](docs/musical-key.md) | Ranked candidates and sustained key changes |
| [Voice cue processing](docs/process_voice_cue.md) | Spoken cue alignment, dynamics, and review flags |
| [CueBank format](docs/cuebank.md) | Named cues, anchors, binary layout, and resource limits |
| [CLI benchmarks](docs/algorithm_cli_benchmarks.md) | Timings, peak memory, and detection results |

[Contributing](CONTRIBUTING.md) · [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md)

## License

This project is distributed under the [GNU Affero General Public License v3.0
only](LICENSE) (`AGPL-3.0-only`).
