#[cfg(feature = "detect-beat-offset")]
pub mod detect_beat_offset_stream;
#[cfg(feature = "detect-bpm")]
mod detect_bpm;
#[cfg(feature = "detect-chords")]
pub mod detect_chords;
#[cfg(feature = "detect-downbeat")]
pub mod detect_downbeat;
#[cfg(feature = "detect-musical-key")]
pub mod detect_musical_key_stream;
#[cfg(feature = "process-voice-cue")]
mod process_voice_cue;

#[cfg(feature = "detect-beat-offset")]
pub use detect_beat_offset_stream::{
    BeatOffsetStreamAnalyzer, DetectBeatOffsetConfig, DetectBeatOffsetError,
    DetectBeatOffsetResult, PcmSampleSource,
};
#[cfg(feature = "detect-bpm")]
pub use detect_bpm::{
    detect_bpm, BpmStreamAnalyzer, DetectBpmConfig, DetectBpmError, DetectBpmResult,
    TempoCandidate, TempoSegment,
};
#[cfg(feature = "detect-chords")]
pub use detect_chords::{
    detect_chords, BeatChord, BeatObservation, Chord, ChordSegment, ChordStreamAnalyzer,
    DetectChordsConfig, DetectChordsError, DetectChordsResult, RepetitionRefinementStats,
};
#[cfg(feature = "detect-downbeat")]
pub use detect_downbeat::{
    detect_downbeat, DetectDownbeatConfig, DetectDownbeatError, DetectDownbeatResult,
    DownbeatStreamAnalyzer,
};
#[cfg(feature = "detect-musical-key")]
pub use detect_musical_key_stream::{
    DetectMusicalKeyConfig, DetectMusicalKeyError, DetectMusicalKeyResult, KeyScoringWeights,
    MusicalKey, MusicalKeyCandidate, MusicalKeySegment, MusicalKeyStreamAnalyzer,
};
#[cfg(feature = "process-voice-cue")]
pub use process_voice_cue::{
    process_voice_cue, ProcessVoiceCueConfig, ProcessVoiceCueError, ProcessVoiceCueResult,
};
