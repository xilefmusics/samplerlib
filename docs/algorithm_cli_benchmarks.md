# Audio algorithm CLI benchmarks

These timings cover the `bpm`, `beat-offset`, and `musical-key` CLI commands on
the bundled `resources/example_key_F_sharp_bpm_78.mp3` track. The file is
355.933 seconds long, 48 kHz stereo, and 8,094,597 bytes (7.72 MiB).

Measurements were taken on macOS arm64 with Rust 1.100.1, using the release
binary built with `--no-default-features --features bin`. Each command was run
three times, sequentially, with stdout and stderr redirected to `/dev/null`.
The table reports median wall time and median peak resident set size (RSS).
Wall time includes process startup, file reading, MP3 decoding, mono mixing,
and algorithm processing; it excludes compilation, Cargo startup, and terminal
output. Peak RSS comes from each child process's `wait4` resource report and is
shown in MiB (1 MiB = 1,048,576 bytes).

| Command | Median wall time | Peak RSS before streaming | Peak RSS after streaming | Result on this track |
| --- | ---: | ---: | ---: | --- |
| `bpm` | 3.07 s | 230.7 MiB | 35.0 MiB (36,651,008 bytes) | 156 BPM selected; 78 BPM was the next candidate |
| `beat-offset --bpm 78` | 0.75 s | 213.5 MiB | 12.5 MiB (13,139,968 bytes) | 483.21 ms offset, confidence 0.413 |
| `musical-key` | 1.61 s | 217.8 MiB | 14.5 MiB (15,237,120 bytes) | F#, confidence 0.122 |

The detector commands now decode and downmix audio packet by packet. Beat
offset writes mono PCM to a temporary file so final phase refinement can read
the required sample windows without keeping the whole recording in RAM. The
temporary file is removed when the command exits; it occupies about 65.2 MiB
on disk for this track. Results on the benchmark track match the pre-streaming
CLI.

BPM still uses more than 20 MiB because its analyzer retains per-frame feature
history for analysis over the full recording. The input PCM buffers are no
longer the source of the high peak. The beat-offset analyzer also retains
duration-scaled analysis features, while key detection retains spectral
features; both stay below 20 MiB on this track.

Build once, then time the binary directly to avoid including Cargo's startup or
any build work in the measurement:

```sh
cargo build --release --no-default-features --features bin
/usr/bin/time -p target/release/samplerlib bpm resources/example_key_F_sharp_bpm_78.mp3
/usr/bin/time -p target/release/samplerlib beat-offset --bpm 78 resources/example_key_F_sharp_bpm_78.mp3
/usr/bin/time -p target/release/samplerlib musical-key resources/example_key_F_sharp_bpm_78.mp3
```

On macOS, `/usr/bin/time -l` reports maximum resident set size. The measurements
above used `wait4` resource usage because this environment restricts the sysctl
query used by `time -l`.

For comparison, timing `cargo run --release` includes the Cargo process as well
as the command. In one run it took 11.473 seconds of wall time while reporting
0.70 seconds user CPU and 0.26 seconds system CPU. Direct runs of the release
binary took 0.65–0.66 seconds for beat offset, so most of that wall time was
outside the algorithm's CPU work. This timing alone does not identify which
Cargo or system wait accounted for the difference.
