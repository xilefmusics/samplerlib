# Streaming beat offset benchmarks

Run the synthetic benchmark with

```sh
cargo run --release --no-default-features --features detect-beat-offset --example beat_offset_benchmark
```

These measurements used an Apple M5 and Rust 1.99.1. The benchmark feeds
`BeatOffsetStreamAnalyzer` chunks of up to 4,096 mono samples and reads the
original slice during final refinement. Timings include ingestion and
finalization and exclude signal generation. Each table reports the median of
three runs.

## FFT hop comparison

All nine 30-second trials at 120 BPM returned the exact offset.

| Sample rate | 2 ms hop | 4 ms hop | 5 ms hop |
| --- | ---: | ---: | ---: |
| 44.1 kHz | 68.637 ms | 38.140 ms | 32.344 ms |
| 48 kHz | 67.493 ms | 37.912 ms | 31.833 ms |
| 96 kHz | 123.329 ms | 69.694 ms | 59.787 ms |

The default 5 ms hop was the fastest of the three settings at every sample rate.

## Duration and tempo refinement

These cases use 48 kHz audio generated at 120.1 BPM with a supplied tempo of
120 BPM. The offset error refers to the supplied tempo. The end-grid error
measures timing at the final beat using the refined grid when available.

| Duration | Refinement | Analysis time | Offset error | Estimated BPM | End-grid error |
| ---: | :---: | ---: | ---: | ---: | ---: |
| 30 s | off | 32.203 ms | 15.896 ms | — | 8.667 ms |
| 30 s | on | 33.023 ms | 15.896 ms | 120.099516 | 0.056 ms |
| 3 min | off | 189.725 ms | 51.625 ms | — | 97.834 ms |
| 3 min | on | 192.793 ms | 51.625 ms | 120.099985 | 0.001 ms |
| 5 min | off | 316.400 ms | 226.062 ms | — | 523.313 ms |
| 5 min | on | 321.088 ms | 226.062 ms | 120.099994 | 0.016 ms |
| 10 min | off | 640.581 ms | — | — | — |
| 10 min | on | 672.240 ms | — | 120.099999 | 0.006 ms |

At ten minutes, the supplied grid drifted too far for a reliable offset.
With refinement enabled the analyzer still recovered the corrected tempo
and offset.

## Synthetic accuracy

All 24 impulse trains returned the exact offset across 44.1, 48, and 96 kHz
at 60, 67, 73, 90, 120, 127, 150, and 180 BPM. Clicks and kicks also matched
exactly. The snare differed by one sample (0.021 ms).

With loud offbeat hi-hats and quiet kicks, the analyzer selected the hi-hats
at sample 16,321 with confidence 0.356. The expected kick phase at sample
4,320 appeared as the alternative. Equal eighth notes produced two phases
half a beat apart with confidence 0.242.
