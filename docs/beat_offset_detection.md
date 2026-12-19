# Beat offset detection

Beat offset detection is provided by the optional `detect-beat-offset` Cargo
feature. Enable it in your dependency or build with
`--no-default-features --features detect-beat-offset` to use the algorithm
without the sampler.

Use `BeatOffsetStreamAnalyzer` to estimate the phase of a constant beat grid in
mono `f32` audio. The offset counts samples from the start of the stream and
wraps within one beat at the supplied BPM. It identifies beat phase without
determining the first beat of a bar. Pass the result to [downbeat detection](downbeat_detection.md) at the same
sample rate. [Convert the offset to 48 kHz](cli.md#convert-analysis-offsets-for-playback)
before using it for playback.

```rust
use samplerlib::algorithms::{
    BeatOffsetStreamAnalyzer, DetectBeatOffsetConfig, DetectBeatOffsetError,
    DetectBeatOffsetResult, PcmSampleSource,
};

fn estimate<'a>(
    chunks: impl IntoIterator<Item = &'a [f32]>,
    source: &mut impl PcmSampleSource,
    sample_rate: u32,
    bpm: f64,
) -> Result<DetectBeatOffsetResult, DetectBeatOffsetError> {
    let config = DetectBeatOffsetConfig::default();
    let mut analyzer = BeatOffsetStreamAnalyzer::new(sample_rate, bpm, &config)?;
    for chunk in chunks {
        analyzer.process_chunk(chunk)?;
    }
    analyzer.finalize(source)
}
```

The analyzer supports 8,000–192,000 Hz and 20–300 BPM. It treats non-finite
samples as zero. Short, silent, stationary, or insufficiently rhythmic input
can return `BeatOffsetNotFound`. Confidence is a heuristic score.
`alternative_offset` indicates another phase with meaningful support.

The default spectral hop is 5 ms. Set `DetectBeatOffsetConfig::fft_hop_ms`
between 1 and 20 ms. Smaller hops increase analysis time.

## Finalizing the stream

For sample-level refinement, `finalize` rereads short windows around likely
beats through `PcmSampleSource::read_samples(offset, destination)`. Offsets are
in mono samples. The source must provide the same samples in the same order as
the chunks. Partial reads are supported. I/O errors and unexpected EOF are
reported to the caller.

A borrowed `&[f32]` implements `PcmSampleSource`. For a slice bound as
`let mut audio: &[f32] = &samples;`, call
`estimate(audio.chunks(4_096), &mut audio, 48_000, 120.0)`.
For a non-seekable decoder, write each chunk to a temporary PCM file for
refinement. To skip rereading the PCM, call
`analyzer.finalize_without_pcm_refinement()` instead. This uses only the stored
features and can reduce timing precision.

FFT windows are centered on their sample positions, so ingestion waits for enough future samples before processing each frame. At end of input, finalization zero-pads only beyond the actual end of the signal. Global band normalization, onset extraction, and candidate scoring also happen at finalization because they depend on statistics over the complete recording.

The analyzer does not keep the complete decoded PCM signal. Its PCM working storage is bounded by the FFT window and the maximum refinement window, or `O(FFT window size + refinement window size)`. Compact spectral frames, bass energy buckets, and onset events grow with recording duration. This reduces PCM storage from `O(number of samples)` to a fixed working buffer while retaining feature memory of `O(number of frames + number of bass buckets + number of onsets)`.

Tempo refinement is opt-in. Set `refine_tempo` to `true` and choose a
`maximum_tempo_deviation_bpm` between 0 and 5 BPM. The default bound is 0.5 BPM.
The optional `offset`, `confidence`, `alternative_offset`, and `phase_consistency`
describe the supplied BPM. When a different constant tempo improves alignment
and has enough support across the recording, `estimated_bpm`, `estimated_offset`,
and `tempo_deviation_bpm` describe the refined grid. The deviation equals the
estimated BPM minus the supplied BPM. A refined grid can be available even when
the supplied BPM yields no reliable primary estimate.

For compound meters such as 6/8, supply the BPM for the intended pulse, such as
the dotted quarter note. Equal subdivisions can make the beat phase ambiguous.
Check `alternative_offset` and confidence before using the phase for synchronization.
