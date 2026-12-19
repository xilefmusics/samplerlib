# samplerlib command line

Build from the repository root after installing the [native dependencies](../README.md#install).
The examples use a POSIX shell and your own WAV or MP3 files. Run the setup
once per shell to put the release binary on your path.

```sh
cargo build --release --features bin
export PATH="$PWD/target/release:$PATH"
samplerlib --help
```

- [Play a click, track, or pad](#play-a-click-track-or-pad)
- [Follow an arrangement](#follow-an-arrangement)
- [Analyze a recording](#analyze-a-recording)
- [Detect chords](#detect-chords)
- [Convert analysis to playback](#convert-analysis-to-playback)
- [Prepare a spoken cue](#prepare-a-spoken-cue)

## Play a click, track, or pad

Start with either click sample or supply both for weighted accents.
Playback defaults to 4/4 at 120 quarter notes per minute. Press Ctrl-C to exit.

```sh
samplerlib play --click-hard hard.wav --click-soft soft.wav --bpm 96
```

Combine sources in one command. This example plays a recording in C at
96 BPM, transposes it to D, and adds a pad recorded in F♯.

```sh
samplerlib play --track backing.mp3 --track-bpm 90 --track-key c \
  --track-offset-frames-till-first-beat 0 --track-offset-beats-till-first-bar 0 \
  --pad tonic.wav --pad-key f-sharp --bpm 96 --key d
```

| Input | What to supply |
| --- | --- |
| `--track` | Always include `--track-bpm`, `--track-key`, and both track offsets. Use two zeros if the recording starts on the first downbeat. |
| `--pad` | Include `--pad-key` for the recorded root. The CLI loops the sample with a 49,965-frame crossfade. Use at least 99,930 frames at 48 kHz. |
| `--bpm`, `--key` | Set the playback tempo and target key. Use names such as `c` or `f-sharp`. |
| `--meter` | Choose `4/4` or `6/8`. In 6/8 the hard click accents counts 1 and 4. |

## Follow an arrangement

Save this as `arrangement.json`. Each section lasts a whole number of bars.

```json
{
  "id": "song",
  "sections": [
    { "name": "Verse", "bars": 8 },
    { "name": "Chorus", "bars": 16 }
  ]
}
```

Use `--guide-json` with or without a track. Add a [cue bank](cuebank.md) for
spoken prompts. Match cue names to sections and include `one` through `four`
for 4/4 or `one` through `six` for 6/8. The guide announces the first section
during the lead-in and later sections during the preceding section's last bar.

```sh
samplerlib play --guide-json arrangement.json --cuebank cues.cuebank \
  --click-hard hard.wav --click-soft soft.wav --bpm 96
```

At the prompt, type a section number starting at 1 and press Enter to jump
when the current section finishes. Another number replaces the pending jump.
Enter `l` to loop the current section. Choosing a destination exits the loop.
Press Ctrl-D at an empty prompt to quit.

## Analyze a recording

Estimate tempo and key first. Check that the pulse matches the beat unit you
want to count. The BPM detector can select a multiple of the musical tempo
and does not identify the meter.

```sh
samplerlib bpm track.mp3
samplerlib musical-key track.mp3
```

For example, if you choose 78 BPM and the beat detector reports 23,194
samples, use that offset to find which beat begins a bar.

```sh
samplerlib beat-offset track.mp3 --bpm 78
samplerlib downbeat track.mp3 --bpm 78 --beat-offset 23194 --beats-per-bar 4
```

The [beat offset](beat_offset_detection.md) measures the phase within a
beat in mono samples at the file's original rate. The [downbeat](downbeat_detection.md)
adds a signed number of beats to locate the first bar. Detection reads audio
in chunks. Beat refinement also uses a temporary PCM file.

## Detect chords

Supply the [major key family](musical-key.md) as a pitch class from C = 0
through B = 11. For F♯ use 6. Both `chords` and `downbeat` accept 2–12 beats
per bar and default to 4. Chord analysis estimates bar alignment automatically.
If you know the first bar begins one beat before beat zero, pass `--bar-offset=-1`.

```sh
samplerlib chords track.mp3 --key 6 --bpm 78 --beat-offset 23194
samplerlib chords track.mp3 --key 6 --bpm 78 --beat-offset 23194 --bar-offset=-1
```

Each beat includes a Nashville chord label when the analysis supports one,
along with an observation class and confidence. Uncertain harmonic beats may
still carry a chord label; silence and non-harmonic observations remain
separate. The optional `--repetition-refinement` switch lets confident,
acoustically similar passages contribute limited evidence to uncertain beats
on a second decoding pass. Its output reports the eligible source passage
runs, source beats, supported target beats, and labels changed. It is off by
default because it adds work and has not been shown to improve results
consistently across recordings.

## Convert analysis to playback

Playback counts quarter notes in both meters. Analysis counts whichever
pulse you supply. Keep the same pulse across all analysis commands.

| Example | Analysis BPM | Beats per bar | Playback meter | Track BPM |
| --- | ---: | ---: | --- | ---: |
| 4/4, quarter notes | 78 | 4 | `4/4` | 78 |
| 6/8, eighth notes | 137 | 6 | `6/8` | 68.5 |

For 6/8, a bar offset of four eighth notes becomes two quarter notes.
For an odd offset, add the remaining signed eighth note to the frame offset.
One eighth note at 137 pulses per minute lasts `round(48000 × 60 / 137)`
frames. Convert the beat offset separately with
`round(offset × 48000 / file_sample_rate)`. For example, 11,025 samples at
44.1 kHz become 12,000 frames at the sampler's 48 kHz rate.

These commands use that example offset and assume a bar offset of four
eighth notes in a recording in C.

```sh
samplerlib downbeat song.wav --bpm 137 --beat-offset 11025 --beats-per-bar 6
samplerlib chords song.wav --key 0 --bpm 137 --beat-offset 11025 \
  --beats-per-bar 6 --bar-offset 4
samplerlib play --track song.wav --meter 6/8 --bpm 68.5 --track-bpm 68.5 \
  --track-key c --track-offset-frames-till-first-beat 12000 \
  --track-offset-beats-till-first-bar 2
```

## Prepare a spoken cue

```sh
samplerlib process-voice-cue intro.mp3 --output intro-processed.wav
```

This command processes the entire clip in memory. Listen to the result and
check the [review flags](process_voice_cue.md) before adding it to a bank.
