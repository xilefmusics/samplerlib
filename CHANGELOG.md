# Changelog

Notable changes to samplerlib are recorded here.

## Unreleased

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

