# Spoken voice cue processing

`process_voice_cue` is an optional offline utility for preparing short spoken
count-ins and section cues. It accepts WAV or MP3 bytes and returns a 24-bit
PCM WAV byte buffer with the processed audio and measurements. It does not
write files or register cues for you.

Enable the `process-voice-cue` Cargo feature. It can be used without the
sampler feature:

```toml
samplerlib = { version = "0.4.0", default-features = false, features = ["process-voice-cue"] }
```

Process an audio file in memory and inspect the review result before using it:

```rust,no_run
use samplerlib::algorithms::{process_voice_cue, ProcessVoiceCueConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = std::fs::read("intro.mp3")?;
    let result = process_voice_cue(&input, &ProcessVoiceCueConfig::natural())?;

    if result.needs_review {
        eprintln!("Review this cue: {:?}", result.review_reasons);
    }
    std::fs::write("intro-processed.wav", &result.bytes)?;
    Ok(())
}
```

The processor resamples to the configured output rate, finds the active region
and a likely voice onset, trims excess silence while retaining small margins,
and aligns that onset to `target_anchor_ms + anchor_correction_ms`. Optional
time compression shortens only the lead-in before the detected onset. Attack
and release shaping, active-level normalization, and a peak ceiling are applied
to the result. The output keeps the input channel count and defaults to 48 kHz.

## Settings

`ProcessVoiceCueConfig::default()` uses the following settings:

| Setting | Default | Accepted values |
| --- | ---: | --- |
| `attack` | `0.90` | Finite `0.0..=1.0` |
| `release` | `0.90` | Finite `0.0..=1.0` |
| `punch` | `0.70` | Finite `0.0..=1.0` |
| `tightness` | `0.80` | Finite `0.0..=1.0` |
| `target_anchor_ms` | `50.0` | Finite `0..=5000` ms |
| `anchor_correction_ms` | `0.0` | Finite `-5000..=5000` ms |
| `target_rms_db` | `-18.0` | Finite `-90..=0` dBFS |
| `peak_ceiling_db` | `-1.0` | Finite `-24..=0` dBFS |
| `preserve_consonants` | `true` | `true` or `false` |
| `enable_time_compression` | `true` | `true` or `false` |
| `output_sample_rate` | `48000` | `8000..=192000` Hz |

`natural()`, `tight()`, and `hard()` provide starting points with different
attack, release, punch, and tightness settings. Each preset uses the same
anchor, loudness, peak, and sample-rate defaults; override fields when needed.
Time compression is bounded to protect the lead-in. When the requested anchor
cannot be reached within those limits, the result reports that for review.

## Results and review

`ProcessVoiceCueResult` includes the WAV bytes, input and output durations,
original and processed anchor positions, a verified anchor estimate and its
confidence, peak and RMS levels, output sample rate and channel count, and the
applied time-compression ratio. `rms_target_met` indicates whether active RMS
finished within 1.5 dB of the target.

Check `needs_review` and `review_reasons` as part of your preparation workflow.
Reasons can include low anchor confidence, a missed anchor target, disagreement
between the mapped and verified anchors, a time-compression safety limit,
insufficient meaningful audio, or an RMS target limited by the peak ceiling.
These are review signals rather than automatic acceptance decisions.

If the processed cue will be stored in a `CueBank` and its detected voice onset
should land on the count-in beat, use `verified_anchor_ms` converted to sample
frames for `Cue.anchor_sample`. That preserves the audio before the onset as a
lead-in. See the [CueBank guide](cuebank.md) for anchors and registration.

The input must contain meaningful audio activity. Empty, silent, or otherwise
insufficient material returns `ProcessVoiceCueError`; this utility does not
transcribe speech or determine which words were spoken.
