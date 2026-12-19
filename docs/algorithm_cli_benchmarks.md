# Audio algorithm CLI benchmarks

These measurements cover tempo, beat offset, downbeat, key, and chord
analysis on two local recordings. The repository excludes the audio files.
Use the [CLI guide](cli.md#analyze-a-recording) to analyze your own files.

Measurements were taken on macOS arm64 with Rust 1.100.1 on 2026-12-17. The
release binary was built with `--no-default-features --features bin`. Each
algorithm ran once per recording, sequentially, with stdout and stderr
redirected to files. Wall time includes process startup, file reading, MP3
decoding, mono mixing, and algorithm processing; it excludes compilation,
Cargo startup, and terminal output. CPU time and peak resident set size (RSS)
are child-process resource measurements. RSS is shown in MiB (1 MiB =
1,048,576 bytes).

The default mode compares detected BPM, beat offset, key, and downbeat with
known references. Downbeat detection receives the reference BPM and beat
offset. Chord analysis also receives the reference BPM, beat offset, key, and
signed bar origin, so its coverage results do not measure a fully automatic
pipeline. The `Reference / inputs` column shows the relevant reference value
or chord inputs. Downbeat confidence is shown as `C/P/O/A`: overall, recurring
bar phase, signed bar origin, and alternative-candidate confidence.

| Recording | Algorithm | Result | Reference / inputs | Confidence | Wall | CPU | Peak RSS |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: |
| `center.mp3` | BPM | 264.0 BPM | 66 BPM | 0.266 | 4.75 s | 4.53 s | 46.3 MiB |
| `center.mp3` | Beat offset | 577 ms | 27,695 samples | 0.465 | 0.90 s | 0.89 s | 17.5 MiB |
| `center.mp3` | Downbeat | +3 beats; alternate +7; opposite −1 | +3 beats | C 0.118 / P 0.342 / O 0.071 / A 0.059 | 0.50 s | 0.49 s | 7.5 MiB |
| `center.mp3` | Key | A | A | 0.207 | 2.08 s | 2.07 s | 23.0 MiB |
| `center.mp3` | Chords | 512 beats, 8 chord labels | 66 BPM, key A | 0.073 | 4.70 s | 4.69 s | 10.3 MiB |
| `der_mich_sieht.mp3` | BPM | 156.0 BPM | 78 BPM | 0.236 | 2.92 s | 2.91 s | 38.3 MiB |
| `der_mich_sieht.mp3` | Beat offset | 483 ms | 23,194 samples | 0.413 | 0.71 s | 0.68 s | 14.3 MiB |
| `der_mich_sieht.mp3` | Downbeat | −1 beat; alternate −5; opposite +3 | −1 beat | C 0.050 / P 0.262 / O 0.007 / A 0.047 | 0.38 s | 0.37 s | 7.4 MiB |
| `der_mich_sieht.mp3` | Key | F# | F# | 0.242 | 1.56 s | 1.56 s | 18.8 MiB |
| `der_mich_sieht.mp3` | Chords | 463 beats, 8 chord labels | 78 BPM, key F# | 0.045 | 3.63 s | 3.61 s | 10.2 MiB |

Chord analysis reported these coverage summaries:

| Recording | Confident chords | Uncertain labels | Uncertain without label | Non-harmonic | Silence | Non-silent coverage | Unlabeled gaps | Fully unlabeled bars | Recognized changes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: |
| `center.mp3` | 316 | 129 | 4 | 61 | 2 | 87.3% (445/510) | 65 beats in 17; largest 21 | 11 | 96 |
| `der_mich_sieht.mp3` | 164 | 224 | 14 | 52 | 9 | 85.5% (388/454) | 66 beats in 25; largest 13 | 12 | 76 |

The track files are 48 kHz stereo. `center.mp3` is 465.433 seconds and
11,107,437 bytes; `der_mich_sieht.mp3` is 355.933 seconds and 8,094,597 bytes.
The BPM detector selected 264 BPM and 156 BPM, respectively; 66 BPM and 78 BPM
were also high-scoring candidates, matching the supplied reference tempos at
one quarter and one half of the selected rates, respectively.
