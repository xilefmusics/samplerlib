# Musical key detection

Enable the optional `detect-musical-key` Cargo feature. The detector accepts mono `f32` PCM and a sample rate from 8 kHz to 192 kHz. It does not decode audio files or call other algorithms in this crate.

Use `MusicalKeyStreamAnalyzer` to process decoded chunks and finalize once per recording.

```rust
use samplerlib::algorithms::{
    DetectMusicalKeyConfig, DetectMusicalKeyError, DetectMusicalKeyResult,
    MusicalKeyStreamAnalyzer,
};

fn estimate_stream<'a>(
    chunks: impl IntoIterator<Item = &'a [f32]>,
    sample_rate: u32,
) -> Result<DetectMusicalKeyResult, DetectMusicalKeyError> {
    let config = DetectMusicalKeyConfig::default();
    let mut analyzer = MusicalKeyStreamAnalyzer::new(sample_rate, &config)?;
    for chunk in chunks {
        analyzer.process_chunk(chunk)?;
    }
    analyzer.finalize()
}
```

The stream API accepts chunks of any size, including empty chunks. It keeps
a rolling PCM window for FFT analysis and stores a compact spectrum for each
frame for whole-recording tuning and key-change scoring. Memory use grows with
recording duration. The analyzer needs at least one second of audio and rejects
non-finite samples.

The public key is one of twelve pitch classes. A relative minor and its relative major map to the same key family. Enharmonic spellings share one value; for example, D-flat is `MusicalKey::CSharp`. `key` and `confidence` are absent when evidence is insufficient. Confidence is a heuristic reliability score, not a calibrated probability. `candidates` are sorted by descending score and contain unique key families. Segment sample ranges are half-open and refer to the original input rate.

## Processing stages

The analyzer subtracts a running mean to remove DC, normalizes gain, and uses `rubato`'s windowed-sinc resampler only when the input rate exceeds the configured analysis rate. It does not upsample lower-rate input. Four planned real FFTs analyze frequency bands with Hann windows; their magnitudes are coherently normalized, interpolated onto a 36-bin-per-octave log-frequency axis, and cross-faded around band boundaries.

Tuning is estimated from interpolated log-spectrum peaks and a circular cent histogram. A five-frame median HPSS mask is computed on the compact log-frequency spectra and mixed with the original spectrum to retain short harmonic events. The HPCP path uses bounded local spectral whitening, fractional pitch-bin assignment, and harmonic weighting. A private sparse harmonic dictionary estimates MIDI 24–96 note activations with warm-started projected coordinate descent. Its reconstruction residual controls how much NNLS chroma contributes relative to HPCP. Bass and treble chroma are accumulated separately.

Key scoring merges major and relative-minor hypotheses before ranking families. It combines rotated Krumhansl-Kessler, Temperley, and Sha'ath profiles, a direct diatonic pitch-collection score, chord templates, transition patterns, bass evidence, and local consistency. Local evidence is smoothed with a twelve-state Viterbi decoder; weak short segments are suppressed. Profile values are documented in the cited references below. The profile blend and final source weights are heuristics and have not been tuned on a held-out music corpus.

Defaults use a 22,050 Hz analysis rate, 46 ms hop, tuning correction, HPSS, NNLS, twelve-second local windows, two-second local hops, and five key candidates. `KeyScoringWeights` can redistribute the source weights. The default minimum confidence is deliberately conservative; increase it to return fewer estimates or lower it when a tentative ranked result is useful.

## Evaluation harness

There is no annotated audio corpus in this repository. The release-mode evaluator accepts a tab-separated manifest with `expected_key`, `sample_rate`, and `path` columns. A key may use sharp or flat spelling. Use `?` or `unknown` for non-tonal recordings. Paths are relative to the manifest unless absolute. Each audio file is headerless mono little-endian `f32` PCM, so decoding and channel mixing can be done by the dataset-preparation tool without adding a decoder to the detector.

```text
expected_key<TAB>sample_rate<TAB>path
C<TAB>22050<TAB>audio/c-major.f32le
F#<TAB>44100<TAB>audio/f-sharp-minor.f32le
unknown<TAB>22050<TAB>audio/percussion.f32le
```

The evaluator reads up to 4,096 samples at a time. Manifest timings include
reading and converting the PCM data. Run the default evaluation with

```text
cargo run --release --example musical_key_evaluation --features detect-musical-key -- tracks.tsv
```

For a reproducible release-mode timing and allocation smoke check across all twelve families and their relative-minor progressions, run

```text
cargo run --release --example musical_key_evaluation --features detect-musical-key -- --synthetic
```

The generated signals provide a pipeline sanity check, not an estimate of real-recording accuracy.

The evaluator reports exact, top-two, top-three, non-tonal false-positive, elapsed-time, average-time, and peak tracked allocation metrics. `--ablation` runs stages A–H, toggling single versus multiple key profiles, tuning correction, HPSS, NNLS chroma, chord compatibility, progression scoring, and temporal scoring. Compare stages on separate development and held-out manifests; the built-in harness does not claim that a component improves accuracy. The allocation counter measures live Rust allocations in the evaluator process, not operating-system resident set size.

## References

- Krumhansl-Kessler probe-tone profiles: Carol L. Krumhansl, *Cognitive Foundations of Musical Pitch* (1990), profiles reproduced in [Humdrum's key-profile reference](https://extras.humdrum.org/man/keycor/) and [Partitura's key-identification implementation](https://partitura.readthedocs.io/en/v1.2.1/_modules/partitura/musicanalysis/key_identification.html).
- Temperley corpus profiles: David Temperley, *Music and Probability* (2007), Table 6.1; values also reproduced in [this thesis appendix](https://lutesocietyofamerica.org/wp-content/uploads/2025/03/Early-Seventeenth-Century-Harmonic-Practice-Tompkins.pdf#page=67).
- Sha'ath profiles: Ibrahim Sha'ath, [*Estimation of Key in Digital Music Recordings*](https://www.ibrahimshaath.co.uk/keyfinder/KeyFinder.pdf); the profile coefficients used here are also listed in [Essentia's key profile reference implementation](https://github.com/MTG/essentia/blob/master/src/algorithms/tonal/key.cpp).
- HPCP design reference: [Essentia KeyExtractor documentation](https://essentia.upf.edu/reference/std_KeyExtractor.html), including tuning correction, spectral whitening, and supported key profiles.
- NNLS chroma: Matthias Mauch and Simon Dixon, “Approximate Note Transcription for the Improved Identification of Difficult Chords,” ISMIR 2010.
- Harmonic-percussive separation: Jonathan D. Fitzgerald, “Harmonic/Percussive Separation Using Median Filtering,” DAFx 2010.

## Limitations

Key-family detection deliberately does not distinguish a major tonic from its relative minor. Very short, single-note, single-chord, percussion-only, noisy, modal, or heavily chromatic recordings can remain ambiguous. The chord recognizer is internal evidence, not a public chord transcription API. Key-change boundaries have local-window resolution and may lag a real modulation. Confidence and scoring weights need evaluation against annotated recordings before they should be treated as calibrated quality measures.
