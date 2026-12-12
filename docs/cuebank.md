# CueBank

`samplerlib::cuebank::CueBank` stores named mono `f32` cues in memory and serializes them into a `.cuebank` byte buffer. File helpers are optional conveniences; `load` and `save` are the primary interfaces. A loaded bank contains decoded PCM and does not retain compressed data.

```rust
use std::sync::Arc;
use samplerlib::cuebank::{Cue, CueBank};

let mut bank = CueBank::new(48_000);
bank.insert(
    "chorus",
    Cue {
        samples: Arc::from(vec![0.0f32; 48_000]),
        anchor_sample: 1_440,
    },
)?;

let bytes = bank.save()?;
let loaded = CueBank::load(&bytes, 48_000)?;
let cue = loaded.get("chorus").unwrap();
```

Downloaded bytes can be passed directly to `CueBank::load(&bytes, engine_sample_rate)`. The module has no networking dependency.

Register a loaded bank with `Sampler::register_cue_bank`. The sampler keeps
the cues mono and resamples them to its render rate. It aligns each
`anchor_sample` with the cue's count-in beat by starting the full sample that
many frames early, so audio before the anchor plays as lead-in. WAV cues and
cues registered from `Sample` use anchor zero. For offline spoken-cue alignment
and guidance on choosing an anchor, see [voice cue processing](process_voice_cue.md).

## Binary layout

The file begins with a 16-byte little-endian header:

| Bytes | Field | Value |
| --- | --- | --- |
| 0–3 | Magic | `CUEB` |
| 4–5 | Version | `1` |
| 6 | Codec | `1` for Ogg Opus |
| 7 | Channels | `1` for mono |
| 8–11 | Sample rate | `48000` |
| 12–15 | Index length | UTF-8 JSON byte length |

The next section is compact JSON. Its root object maps each cue name directly to an entry with `offset`, `length`, `sample_count`, and `anchor_sample` fields. The final section is the audio payload: complete independent Ogg Opus streams concatenated in lexicographic cue-name order. Index offsets and lengths are relative to the beginning of that payload. Sample counts and anchors in the index use the 48 kHz timeline.

Each Opus stream uses mono audio, 48 kHz, a 32 kbit/s variable bitrate target, and 20 ms frames. Its Opus headers carry no cue names or comments. The encoder lookahead is recorded as Opus pre-skip, the final granule position describes the exact trimmed source duration, and the decoder removes pre-skip and frame padding before returning PCM.

Resampling uses an offline windowed sinc filter with zero extension at the clip boundaries, so its first output sample stays aligned with source sample zero. Output sample counts and anchor positions are rounded independently from their original timeline values, then the audio is clipped to the exact rounded length.

## Resource limits

The implementation applies these limits to loaded and saved banks:

| Resource | Limit |
| --- | ---: |
| Complete file | 64 MiB |
| JSON index | 4 MiB |
| Cues | 4,096 |
| Cue name | 256 UTF-8 bytes |
| Cue duration | 10 minutes |
| Decoded PCM held by a bank | 128 MiB |
| Target sample rate | 8,000–192,000 Hz |

Malformed headers, duplicate JSON names, invalid/overlapping ranges, bad Ogg streams, invalid anchors, non-finite samples, and resource-limit violations return `CueBankError`.
