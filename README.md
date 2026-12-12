# samplerlib

[![CI](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml/badge.svg)](https://github.com/xilefmusics/samplerlib/actions/workflows/rust.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)

`samplerlib` is a Rust audio library for live playback and audio preparation.
It combines a metronome, backing tracks, spoken cues, and looping tonic pads
in one engine, with native audio output and a WebAssembly browser backend.

The crate is currently `0.1.x`; its public API may change before `1.0`.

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
- Optional beat-grid offset detection, musical key detection, and spoken-cue
  processing.

## Install

Install the crates.io release:

```sh
cargo add samplerlib@0.1.0
```

To build from the repository instead, use
`cargo add --git https://github.com/xilefmusics/samplerlib samplerlib`.

## Quick start

Load click samples, create the sampler, and control playback through a cloned
controller:

```rust,no_run
use samplerlib::sample::{Sample, SamplePack};
use samplerlib::sampler::{PlaybackError, Sampler};

fn main() -> Result<(), PlaybackError> {
    let sampler = Sampler::new()?;
    sampler.set_sample_pack(SamplePack {
        click_hard: Sample::load_from_wave("hard.wav")?,
        click_soft: Sample::load_from_wave("soft.wav")?,
        ..SamplePack::default()
    })?;
    let controller = sampler.get_controller();
    controller.set_bpm(96.0)?;
    controller.start()?;
    std::thread::sleep(std::time::Duration::from_secs(5));
    controller.stop()?;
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
| `detect-beat-offset` | No | Beat-grid phase detection in `samplerlib::algorithms` |
| `detect-musical-key` | No | Musical key detection for mono PCM |
| `process-voice-cue` | No | Spoken-cue alignment and dynamics processing |
| `wasm` | No | Sampler with CPAL's WebAudio backend for `wasm32-unknown-unknown` |

The algorithm features can be built without the sampler and its audio device
dependencies:

```toml
samplerlib = { version = "0.1.0", default-features = false, features = ["detect-beat-offset", "detect-musical-key", "process-voice-cue"] }
```

## Profile detection on an MP3

With `resources/example_key_F_sharp_bpm_78.mp3` in your checkout, run:

```sh
cargo run --release --example mp3_detection_profile --features detect-musical-key,detect-beat-offset
```

Pass `-- path/to/track.mp3 120` to use another file and supply its tempo in BPM.
The example decodes and mixes the audio to mono before timing each detector.
It reports the key family, beat offset in samples and milliseconds, wall time,
and peak live Rust heap use for each detector. On macOS and Linux it also reports
process CPU time for each detector and peak resident memory for the whole run,
including decoding.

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
- [Contributing](CONTRIBUTING.md): development setup and project checks.
- [Changelog](CHANGELOG.md)
- [Security policy](SECURITY.md)

## License

This project is distributed under the [GNU Affero General Public License v3.0
only](LICENSE) (`AGPL-3.0-only`).
