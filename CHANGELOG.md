# Changelog

Notable changes to samplerlib are recorded here.

## Unreleased

## 0.4.1

- Add `Router::interface_for_sink` so browser apps can reuse an existing
  audio output device ID without reopening the device picker.

## 0.4.0

- Breaking change — `sampler::Sampler` now renders four 48 kHz stereo buses
  from borrowed assets. Use `SamplerControl` for transport and controller
  access, and `router::Router` for native or browser output.
- Add Web Audio playback on WebAssembly with output device and channel
  selection where supported.
- Crossfade section jumps during the count-in.
- Add chord and downbeat detection to the library and CLI.
- Support 6/8 playback and configurable beats per bar for chord detection
  in the CLI.
- Enable `sampler`, `router` and `sampler-assets` independently or use the
  defaults for all three. Both playback modules re-export `shared` audio types.

## 0.3.1

- Add CLI controls to jump to a guide section or loop the current section.
- Fix section jumps so they take effect after the current section ends, with
  the latest requested destination taking precedence.

## 0.3.0

- Breaking change — Refactor sampler configuration and event listening around
  per-source registration, rename `Mode` to `ClickMode`, and replace guide
  banks with cue based registration.
- Add the `play` CLI command for playback with click, pad, track, and guide
  inputs.
- Fix a listener disconnection race during sampler shutdown.

## 0.2.1

- Breaking change — beat offset and musical key detection now use
  `BeatOffsetStreamAnalyzer` and `MusicalKeyStreamAnalyzer` exclusively.
  Feed mono PCM through `process_chunk` and call `finalize` at the end.
  The Cargo feature names are unchanged.

## 0.1.1

- Add an MP3 profiling example for musical key and beat offset detection.
- Refine musical key detection by preserving harmonic separation during
  whitening, centering chroma bins, and correcting cadence scoring.
- Update repository links to point to `xilefmusics/samplerlib`.

## 0.1.0

First release of `samplerlib`.

- Play backing tracks, spoken cues, tonic pads, and a 4/4 or 6/8 metronome
  through one sampler. Schedule tempo changes, count-ins, and section jumps on
  bar boundaries.
- Load WAV and MP3 samples, adjust the tempo and pitch of backing tracks, and
  loop track sections with optional guide cues.
- Store named cues and timing anchors in the compressed `.cuebank` format.
- Play transposable tonic pads with looping, crossfades, and controls for
  volume and brightness.
- Route click, pad, guide, and track audio to separate native outputs. Play
  through WebAudio with the `wasm` feature.
- Enable beat-grid offset detection, musical key detection, or spoken-cue
  preparation independently of the sampler.

