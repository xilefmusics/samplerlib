# Musical downbeat detection

The optional `detect-downbeat` feature provides `DownbeatStreamAnalyzer` and
`detect_downbeat` through `samplerlib::algorithms`. The analyzer accepts the
sample rate, known BPM, [beat offset](beat_offset_detection.md) in original-rate samples, and a
`DetectDownbeatConfig` containing the meter. It processes mono PCM in chunks
and retains beat-level acoustic features rather than the recording.

The result reports `offset_beats_till_first_bar` using the sampler's signed
`TrackConfig` convention. Copy it directly when the analysis beat is a
quarter note. For eighth-note grids, [convert the offset for playback](cli.md#convert-analysis-to-playback).

A negative offset places the first bar before beat-grid index zero. A positive
offset places it after that many beats. Values separated by the meter share a
recurring bar phase but can describe different musical origins. The result
includes recurring-phase confidence, signed-origin decision margin, and
normalized score weights for the selected candidate, its actual runner-up,
and the strongest candidate with the opposite sign when available. These
score weights rank the hypotheses; they are not calibrated probabilities.

Chord analysis accepts the bar phase and a separate prior strength through
`DetectChordsConfig.downbeat_position` and
`DetectChordsConfig.downbeat_prior_strength`. The CLI scales the prior by the
measured phase confidence for automatic alignment; an explicitly supplied
signed offset uses full prior strength by default. The prior adds a bounded
preference for segment starts at the configured bar boundary.

The detector combines per-beat attack energy, broadband change, low-frequency
attack energy, and beat-synchronous chroma novelty. It also retains the audio
before the first beat-grid position and compares its level and harmonic
continuity with the opening beats when ranking signed origins. Features are
normalized in short groups before being accumulated by meter position, so a
loud passage does not determine the phase for an entire recording. A recording
alone may not reveal whether its opening beats are a pickup, an incomplete bar,
or an introduction; low origin confidence and competing signed candidates
represent that ambiguity.

The `downbeat` command requires BPM and beat-grid offset:

```sh
cargo run --no-default-features --features bin -- downbeat track.mp3 \
  --bpm 78 --beat-offset 23194 --beats-per-bar 4
```

The `chords` command estimates alignment automatically. Pass `--bar-offset`
with a signed whole-beat value to provide a known alignment explicitly and
override that estimate. When forwarding an automatic result from a separate
analysis pass, also pass `--bar-offset-confidence` to preserve its measured
phase confidence:

```sh
cargo run --no-default-features --features bin -- chords track.mp3 \
  --key 6 --bpm 78 --beat-offset 23194 --bar-offset=-1
cargo run --no-default-features --features bin -- chords track.mp3 \
  --key 6 --bpm 78 --beat-offset 23194 --bar-offset=3 \
  --bar-offset-confidence 0.34
```
