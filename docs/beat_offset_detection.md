# Beat offset detection

Beat offset detection is provided by the optional `detect-beat-offset` Cargo
feature. Enable it in your dependency or build with
`--no-default-features --features detect-beat-offset` to use the algorithm
without the sampler.

`detect_beat_offset` estimates the phase of a constant beat grid in mono `f32` audio. The offset is measured in samples from the start of the supplied audio and wraps within the period implied by the supplied BPM. It identifies beat phase; it does not identify a bar downbeat.

```rust
use samplerlib::algorithms::{detect_beat_offset, DetectBeatOffsetConfig};

let config = DetectBeatOffsetConfig::default();
let result = detect_beat_offset(&audio, 48_000, 120.0, &config)?;
let offset = result.offset.ok_or(samplerlib::algorithms::DetectBeatOffsetError::BeatOffsetNotFound)?;
let confidence = result.confidence.unwrap_or_default();
println!("offset={offset} samples, confidence={confidence:.2}");
# Ok::<(), samplerlib::algorithms::DetectBeatOffsetError>(())
```

The supported sample rate range is 8,000–192,000 Hz and the supported tempo range is 20–300 BPM. Short, silent, stationary, or otherwise insufficiently rhythmic input returns `BeatOffsetNotFound`. Non-finite audio samples are treated as zero. Confidence is a bounded heuristic score, not a calibrated probability. `alternative_offset` is present when another distinct phase has meaningful support.

The default analysis uses a 5 ms spectral hop and retains the original audio samples for transient refinement. `DetectBeatOffsetConfig` allows the hop to be set between 1 and 20 ms. Smaller hops increase analysis time; the synthetic hop sweep found the same exact offset at 2, 4, and 5 ms.

Tempo refinement is opt-in. `maximum_tempo_deviation_bpm` defaults to 0.5 BPM and accepts values from 0 to 5 BPM. The returned result's `offset`, `confidence`, `alternative_offset`, and `phase_consistency` are optional and, when present, stay tied to the supplied BPM. When sufficient long-term evidence supports a correction within the configured bound, `estimated_bpm`, `estimated_offset`, and `tempo_deviation_bpm` describe the separate refined grid; the deviation is estimated BPM minus supplied BPM. The result can contain a refined grid even when the supplied BPM is too inaccurate to produce a reliable primary estimate. Refinement requires at least one minute of audio, at least 24 detected onsets, and at least 30 seconds of event coverage. It is not a tempo map and does not model deliberate tempo changes.

For compound meters such as 6/8, supply the BPM for the intended pulse, such as the dotted quarter note. Equal subdivisions can make the beat phase ambiguous; in that case, use `alternative_offset` and confidence to decide whether the phase is sufficiently clear for synchronization.
