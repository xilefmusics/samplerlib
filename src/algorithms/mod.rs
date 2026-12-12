#[cfg(feature = "detect-beat-offset")]
mod detect_beat_offset;
#[cfg(feature = "detect-musical-key")]
mod detect_musical_key;
#[cfg(feature = "process-voice-cue")]
mod process_voice_cue;

#[cfg(feature = "detect-beat-offset")]
pub use detect_beat_offset::{
    detect_beat_offset, DetectBeatOffsetConfig, DetectBeatOffsetError, DetectBeatOffsetResult,
};
#[cfg(feature = "detect-musical-key")]
pub use detect_musical_key::{
    detect_musical_key, DetectMusicalKeyConfig, DetectMusicalKeyError, DetectMusicalKeyResult,
    KeyScoringWeights, MusicalKey, MusicalKeyCandidate, MusicalKeySegment,
};
#[cfg(feature = "process-voice-cue")]
pub use process_voice_cue::{
    process_voice_cue, ProcessVoiceCueConfig, ProcessVoiceCueError, ProcessVoiceCueResult,
};
