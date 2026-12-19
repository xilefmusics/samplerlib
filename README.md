# samplerlib

[![CI](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml/badge.svg)](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)

`samplerlib` is a Rust audio library for live playback and audio preparation.
It combines a metronome, backing tracks, spoken cues, and looping tonic pads
in a 48 kHz engine with a separate router for native and browser audio output.

Use the [CLI](docs/cli.md) to play an arrangement or analyze a recording.
Use the [Rust API](docs/guide.md) to render four stereo buses independently,
route them to hardware, or select a [browser output and channels](docs/guide.md#browser-output).

## Quick start

From the repository root, try a WAV or MP3 file you have locally.
Native builds need [audio libraries, a C++ compiler and libclang](CONTRIBUTING.md#development-setup).

```sh
cargo run --features bin -- bpm backing.mp3
cargo run --features bin -- play --track backing.mp3 --track-bpm 96 --bpm 96
```

Replace both tempo values with the recording's BPM to play at its original
speed. Change only `--bpm` to stretch it. Type `help` during playback or
`quit` to exit. See the [CLI guide](docs/cli.md) for clicks, pads, spoken
counts, section loops, output routing and all six analysis and processing commands.

## Install

The playback API in this checkout differs from the
[published 0.3.1 API](https://docs.rs/samplerlib/0.3.1/samplerlib/).
To use these examples in a neighboring Rust project, point Cargo at this checkout.

```sh
cargo add samplerlib --path ../samplerlib
```

Adjust the path to your clone. For the published release, use
`cargo add samplerlib@0.3.1`.

## Render your first block

This example renders 128 frames in memory without files or an audio device.
The first frame contains the accented click. Each output is a separate
slice of stereo frames at 48 kHz.

```rust
use samplerlib::sampler::{
    AudioBlock, AudioSource, ClickSampler, Sampler, SamplerError,
};

fn main() -> Result<(), SamplerError> {
    let mut sampler = Sampler::new();
    sampler.click_register_hard(&[[1.0, 0.5]]);
    sampler.click_register_soft(&[[0.25, 0.125]]);
    sampler.start()?;

    let mut buses = [[[0.0; 2]; 128]; 4];
    let [click, guide, track, pad] = &mut buses;
    sampler.render(AudioBlock::new(click, guide, track, pad)?);
    assert_eq!(click[0], [1.0, 0.5]);
    assert_eq!(sampler.snapshot().position.frame, 128);
    Ok(())
}
```

For audible playback, [load two WAV files and start the native router](docs/guide.md#play-wav-clicks).
For a full arrangement, [register a track and pad](docs/guide.md#register-tracks-and-pads)
and [link a guide to the track](docs/guide.md#guides-and-counts).

## Cargo features

| Feature | Enabled by default | Adds |
| --- | :---: | --- |
| `sampler` | Yes | Playback engine for borrowed tracks, clicks, cues, guides and pads |
| `router` | Yes | Bus mixing, output plans and playback through CPAL or Web Audio |
| `shared` | Yes | Audio blocks, buses, sample rate and `AudioSource` |
| `sampler-assets` | Yes | WAV and MP3 sample loading and cue banks shared by the sampler and CLI |
| `bin` | No | `samplerlib` command line for playback and audio algorithms |
| `audio-reader` | Yes | `sample::AudioChunkReader` for bounded WAV and MP3 decoding |
| `detect-beat-offset` | No | Beat-grid phase detection with `BeatOffsetStreamAnalyzer` |
| `detect-bpm` | No | BPM and tempo-change detection in `samplerlib::algorithms` |
| `detect-chords` | No | Beat-synchronous Nashville chord recognition |
| `detect-downbeat` | No | Musical bar phase and signed first-bar offset detection |
| `detect-musical-key` | No | Key detection with `MusicalKeyStreamAnalyzer` |
| `process-voice-cue` | No | Spoken-cue alignment and dynamics processing |
| `wasm` | No | Sampler, assets, browser routing and C++ allocation support for `wasm32-unknown-unknown` |

For analysis alone, disable the defaults and select the detectors you need.
Add `audio-reader` to decode files in chunks, or supply PCM directly.

```toml
[dependencies.samplerlib]
path = "../samplerlib"
default-features = false
features = ["audio-reader", "detect-bpm", "detect-beat-offset"]
```

## Documentation

- [Command line](docs/cli.md) for playback, routing and audio analysis
- [Rust usage guide](docs/guide.md) for controls, rendering and device management
- [Playback scenarios and test cases](docs/sampler/business_logic_constraints.md)
- [CueBank file format](docs/cuebank.md) and [spoken cue processing](docs/process_voice_cue.md)
- [Beat offset](docs/beat_offset_detection.md), [downbeat](docs/downbeat_detection.md),
  [key](docs/musical-key.md) and [chord detection](docs/guide.md#detect-chords)
- [CLI benchmarks](docs/algorithm_cli_benchmarks.md)
- [Contributing](CONTRIBUTING.md) · [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md)

## License

This project is distributed under the [GNU Affero General Public License v3.0
only](LICENSE) (`AGPL-3.0-only`).
