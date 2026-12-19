# samplerlib command line

[Play audio](#play-a-track) · [Add sections](#add-sections-and-spoken-cues) ·
[Control playback](#control-playback) · [Route outputs](#route-outputs) ·
[Analyze audio](#analyze-a-recording)

Build once from the repository root with the [native prerequisites](../CONTRIBUTING.md#development-setup).
The examples use the debug binary and your own WAV or MP3 files.

```sh
cargo build --features bin
./target/debug/samplerlib --help
./target/debug/samplerlib play --help
```

## Play a track

```sh
./target/debug/samplerlib play --track backing.mp3 --track-bpm 90 --bpm 96
```

This plays a 90 BPM recording at 96 BPM. The default 48 kHz device receives
all buses on its first stereo pair or a mono mix on a single-channel device.
Start with any combination of the following inputs.

| Input | Options |
| --- | --- |
| Backing | `--track backing.mp3` uses source defaults of 120 BPM and C. Set `--track-bpm` and `--track-key` to match the recording. |
| Metronome | Supply `--click-hard hard.wav`, `--click-soft soft.wav` or both for weighted clicks. |
| Pad | `--pad tonic.wav` loops the sample. Set `--pad-key` if its root differs from C. |
| Guide | `--guide-json arrangement.json` runs with or without backing. Add `--cuebank cues.cuebank` for speech. |

Use `--bpm` and `--key` for the target tempo and key. Startup keys use names
like `f-sharp`. Playback defaults to 4/4. Both 4/4 and `--meter 6/8` use
quarter-note BPM. See [offset conversion](#convert-analysis-offsets-for-playback)
when aligning a recording.

## Add sections and spoken cues

Save this as `arrangement.json`. Use a nonempty ID and at least one section.
Each section needs a positive whole number of bars.

```json
{
  "id": "song",
  "sections": [
    { "name": "Verse", "bars": 8 },
    { "name": "Chorus", "bars": 16 }
  ]
}
```

Match section names to entries in your [cue bank](cuebank.md) and include
number cues named `one` through `four` for 4/4 or through `six` for 6/8.
The opening count announces the first section before its downbeat.

```sh
./target/debug/samplerlib play \
  --click-hard hard.wav --click-soft soft.wav --pad tonic.wav --track backing.mp3 \
  --bpm 96 --track-bpm 90 --key d --track-key c \
  --track-offset-frames-till-first-beat 23194 --track-offset-beats-till-first-bar=-1 \
  --guide-json arrangement.json --cuebank cues.cuebank
```

## Control playback

In a terminal, `play` opens a command prompt below the arrangement on the left.
At 72 columns by 19 rows or larger, the middle column shows live Pad, Click,
Track, and Guide settings. Each box shows the bus level, mute status, and outputs.
In short windows, A/R shows attack and release in milliseconds.
The right pane shows timestamped playback events, output changes, and command
results. When standard input or output is redirected, playback prints a text log.

Type a command and press Enter. Use ↑ and ↓ for history, Page Up and Page Down
to browse the left pane, and Esc to clear the prompt and follow playback.

| Commands | Action |
| --- | --- |
| `help`, `sections` | Show controls or the numbered arrangement |
| `jump 2`, `jump Chorus`, `next`, `prev` | Count into the destination over the end of the current section, then jump the guide and linked track together. Numbers start at 1. Use a number for repeated names. |
| `loop`, `loop on`, `loop off` | Toggle, enable, or disable section repeat. The ↻ marker shows which section will repeat. If a jump is queued, these commands change whether its destination repeats. |
| `loop 2`, `loop Chorus` | Jump to a section and repeat it. A regular jump clears repeat. Looping requires `--guide-json`. |
| `pause`, `play`, `count` | Pause, resume, or request a count-in |
| `bpm 96`, `key Bb` | Set tempo (20–400 BPM) or key |
| `stop`, `quit` | Stop at the next bar while playing, or quit immediately with `quit` or Ctrl+C |

### Mix the four buses

| Commands | Action |
| --- | --- |
| `mute click`, `unmute track` | Mute or unmute any bus without changing its level. |
| `vol pad 0.5`, `gain guide -6` | Set the same bus level using linear volume (0–1) or decibels (0 dB is unity). Works with click, guide, track, or pad. |
| `pad on`, `pad off`, `pad brightness 0.4` | Start or fade out the pad, or set brightness from 0 to 1. |
| `pad attack 500`, `pad release 2000`, `track attack 0`, `track release 250` | Set fade times in nonnegative milliseconds. |
| `click on`, `click off`, `click hard`, `click soft`, `click weighted` | Enable or disable the click, or change mode at the next bar. Weighted mode needs both samples. |
| `guide on`, `guide off` | Enable or silence spoken cues while the arrangement continues. |
| `track toggle` | Stop or restart the track and arrangement together at the next bar. |

## Route outputs

| Commands | Action |
| --- | --- |
| `interfaces` | Refresh the numbered list of 48 kHz audio outputs. ▶ marks the selected interface. |
| `interface 2`, `interface default` | Switch to a listed output or the current system default during playback. |
| `interface 2 reset` | Switch to output 2 using its default mix, including previously disconnected buses. |
| `channels` | Show the interface, stream width, and output assignments. L and R mark stereo sides, M marks mono. Dim letters mark inactive or muted buses. |
| `route click 3` | Mix left and right to mono on output 3. |
| `route track 1 2` | Send left to output 1 and right to output 2. |
| `route pad off`, `route reset` | Disconnect one bus, or restore the startup mix for all buses. |

Interface numbers refer to the most recent list. Run `interfaces` again after
connecting new devices. The default mix adapts to mono or stereo. Custom
routes carry over when the new interface has enough channels. Otherwise
the current output stays selected until you change the routes or switch
with `reset`.

The footer shows the maximum output channel count at 48 kHz. TUI channel
numbers start at 1. Each `route` command replaces the selected bus's outputs
and leaves the others in place. Multiple buses can share an output. Choosing
a higher channel opens a wider stream if needed. If the interface rejects
the change, the previous mix stays in effect.

## Analyze a recording

Use the same file for each step. The example assumes 120 BPM, a beat offset
of 22,050 samples and the key of C. Substitute your results as you go.

```sh
./target/debug/samplerlib bpm track.wav
./target/debug/samplerlib beat-offset track.wav --bpm 120
./target/debug/samplerlib downbeat track.wav --bpm 120 --beat-offset 22050 --beats-per-bar 4
./target/debug/samplerlib musical-key track.wav
./target/debug/samplerlib chords track.wav --key 0 --bpm 120 --beat-offset 22050
```

- [Beat offset](beat_offset_detection.md) locates the pulse within a beat.
  [Downbeat](downbeat_detection.md) locates the bar relative to that grid.
- [Chord detection](guide.md#detect-chords) takes a major key as a pitch class
  (C = 0 through B = 11). It estimates bar alignment automatically.
  Use `--bar-offset=-1` to supply a known signed beat offset.
- Detectors read audio in chunks. Beat offset also uses a temporary PCM file
  for refinement. In Rust, `sample::AudioChunkReader::open` reports the source
  rate and channel count. Each `read_chunk()` returns up to 4,096 frames
  of interleaved `f32` samples.

### Convert analysis offsets for playback

Analysis counts samples at the original rate. Playback counts frames at
48 kHz. For example, 22,050 samples at 44.1 kHz is half a second, so pass
`--track-offset-frames-till-first-beat 24000`. Both playback offsets default
to zero.

In 4/4 with quarter-note analysis, copy the signed downbeat offset to
`--track-offset-beats-till-first-bar`. For 6/8 analysis with six eighth notes
per bar, halve the BPM and convert the offset to quarter notes. At 120 eighth
notes per minute, a three-eighth-note offset adds one quarter note and
24,000 frames. Starting with the half-second offset above gives this command.

```sh
./target/debug/samplerlib play --track track.wav --meter 6/8 --bpm 60 --track-bpm 60 \
  --track-offset-frames-till-first-beat 48000 --track-offset-beats-till-first-bar 1
```

## Prepare a spoken cue

```sh
./target/debug/samplerlib process-voice-cue intro.mp3 --output intro-processed.wav
```

This command processes the entire clip in memory and writes a WAV file.
Check the [review flags](process_voice_cue.md#results-and-review) before
adding the cue to a bank.
