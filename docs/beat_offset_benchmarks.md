# Beat offset detection benchmarks

## Method

The release benchmark uses deterministic synthetic impulse, click, kick, snare, offbeat-hat, and subdivision patterns. Analysis timings exclude audio buffer generation. Matrix timings are the median of three runs. The matched before-and-after comparison alternated five release runs of each version and reports the median. Real-time factor is analysis time divided by the signal duration. No real-audio fixtures were present in the repository, so these results describe synthetic signals only. Peak memory was not measured.

The original implementation was taken from the repository baseline. Its matched case is a 48 kHz, four-minute, 120 BPM signal with 480 impulses and offset 4,320 samples. Updated release measurements used the same example source in an isolated temporary crate with the detector module included by path and `realfft` 3.5.1 resolved offline.

## FFT hop comparison

Thirty-second, 120 BPM impulse trains at an exact supplied BPM all returned the exact offset. Times are three-run release medians on the same host.

| Sample rate | 2 ms hop | 4 ms hop | 5 ms hop |
| --- | ---: | ---: | ---: |
| 44.1 kHz | 49.696 ms | 26.787 ms | 22.061 ms |
| 48 kHz | 48.150 ms | 25.698 ms | 21.287 ms |
| 96 kHz | 83.660 ms | 47.442 ms | 40.197 ms |

The 5 ms hop was the fastest tested setting and matched the other hops on these exact synthetic onset cases. The default remains 5 ms; the options API permits denser analysis hops from 1 to 20 ms.

## Duration and tempo refinement

These cases use 48 kHz audio generated at 120.1 BPM while metadata supplies 120 BPM. Grid end error is measured at the last generated beat. At 30 seconds the tempo correction is intentionally withheld because the coverage requirement is not met. Times are three-run release medians.

| Duration | Refinement | Analysis time | Result for supplied BPM | Estimated BPM | End-grid error |
| ---: | :---: | ---: | :--- | ---: | ---: |
| 30 s | off | 21.858 ms | offset error 12.500 ms | — | 12.063 ms |
| 30 s | on | 21.848 ms | offset error 12.500 ms | — | 12.063 ms |
| 3 min | off | 127.287 ms | offset error 51.625 ms | — | 97.834 ms |
| 3 min | on | 131.707 ms | offset error 51.625 ms | 120.100010 BPM | 0.015 ms |
| 5 min | off | 215.994 ms | offset error 139.458 ms | — | 609.917 ms |
| 5 min | on | 223.060 ms | offset error 139.458 ms | 120.100022 BPM | 0.033 ms |
| 10 min | off | 423.629 ms | no result | — | — |
| 10 min | on | 433.816 ms | no supplied-BPM result | 120.099965 BPM | 0.092 ms |

At 96 kHz, the 10-minute refinement case took 793.167 ms (real-time factor 0.00132) and produced an end-grid error of 0.103 ms. The report keeps the supplied-BPM result optional and separate from the refined BPM and offset. A long signal can therefore provide a refined grid even when the supplied grid has smeared too far to return a reliable phase.

## Before and after

| Case | Original median | Updated median | Speedup | Offset error |
| --- | ---: | ---: | ---: | ---: |
| 4 min, 48 kHz, 120 BPM impulse train | 580.007 ms | 173.275 ms | 3.35× | 0 samples both |

Across the synthetic accuracy sweep, impulse trains at 44.1, 48, and 96 kHz and 60, 67, 73, 90, 120, 127, 150, and 180 BPM returned zero-sample offset error. The click and kick cases returned the exact offset; the snare case returned a one-sample error (0.021 ms). Offbeat hats retained the kick-supported phase and reported an alternative at lower confidence (0.417); equal eighth-note pulses returned low confidence (0.279).
