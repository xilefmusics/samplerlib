#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum MusicalKey {
    C = 0,
    CSharp = 1,
    D = 2,
    DSharp = 3,
    E = 4,
    F = 5,
    FSharp = 6,
    G = 7,
    GSharp = 8,
    A = 9,
    ASharp = 10,
    B = 11,
}

impl MusicalKey {
    const ALL: [Self; 12] = [
        Self::C,
        Self::CSharp,
        Self::D,
        Self::DSharp,
        Self::E,
        Self::F,
        Self::FSharp,
        Self::G,
        Self::GSharp,
        Self::A,
        Self::ASharp,
        Self::B,
    ];

    pub fn from_pitch_class(pitch_class: usize) -> Self {
        Self::ALL[pitch_class % 12]
    }

    pub fn pitch_class(self) -> u8 {
        self as u8
    }
}

impl std::fmt::Display for MusicalKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::C => "C",
            Self::CSharp => "C#",
            Self::D => "D",
            Self::DSharp => "D#",
            Self::E => "E",
            Self::F => "F",
            Self::FSharp => "F#",
            Self::G => "G",
            Self::GSharp => "G#",
            Self::A => "A",
            Self::ASharp => "A#",
            Self::B => "B",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyScoringWeights {
    pub multi_profile: f64,
    pub diatonic: f64,
    pub chord_compatibility: f64,
    pub harmonic_progression: f64,
    pub bass: f64,
    pub temporal: f64,
}

impl Default for KeyScoringWeights {
    fn default() -> Self {
        Self {
            multi_profile: 0.25,
            diatonic: 0.25,
            chord_compatibility: 0.20,
            harmonic_progression: 0.10,
            bass: 0.10,
            temporal: 0.10,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectMusicalKeyConfig {
    pub analysis_sample_rate: u32,
    pub hop_ms: f64,
    pub tuning_correction: bool,
    pub harmonic_separation: bool,
    pub nnls_enabled: bool,
    pub use_multiple_key_profiles: bool,
    pub detect_key_changes: bool,
    pub local_window_seconds: f64,
    pub local_hop_seconds: f64,
    pub minimum_key_segment_seconds: f64,
    pub minimum_confidence: f64,
    pub maximum_candidates: usize,
    pub weights: KeyScoringWeights,
}

impl Default for DetectMusicalKeyConfig {
    fn default() -> Self {
        Self {
            analysis_sample_rate: 22_050,
            hop_ms: 46.0,
            tuning_correction: true,
            harmonic_separation: true,
            nnls_enabled: true,
            use_multiple_key_profiles: true,
            detect_key_changes: true,
            local_window_seconds: 12.0,
            local_hop_seconds: 2.0,
            minimum_key_segment_seconds: 8.0,
            minimum_confidence: 0.12,
            maximum_candidates: 5,
            weights: KeyScoringWeights::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectMusicalKeyError {
    InvalidSampleRate,
    InvalidAnalysisConfig,
    InsufficientAudio,
    InvalidAudio,
    AnalysisFailed,
}

impl std::fmt::Display for DetectMusicalKeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSampleRate => {
                formatter.write_str("sample rate must be between 8000 and 192000 Hz")
            }
            Self::InvalidAnalysisConfig => {
                formatter.write_str("musical key analysis config is outside supported limits")
            }
            Self::InsufficientAudio => {
                formatter.write_str("audio must contain at least one second of samples")
            }
            Self::InvalidAudio => formatter.write_str("audio samples must be finite and non-empty"),
            Self::AnalysisFailed => formatter.write_str("musical key analysis failed"),
        }
    }
}

impl std::error::Error for DetectMusicalKeyError {}

#[derive(Debug, Clone)]
pub struct DetectMusicalKeyResult {
    pub key: Option<MusicalKey>,
    pub confidence: Option<f64>,
    pub alternative_key: Option<MusicalKey>,
    pub candidates: Vec<MusicalKeyCandidate>,
    pub initial_key: Option<MusicalKey>,
    pub final_key: Option<MusicalKey>,
    pub tuning_frequency: Option<f64>,
    pub tuning_offset_cents: Option<f64>,
    pub tuning_confidence: Option<f64>,
    pub tonal_consistency: f64,
    pub harmonicity: f64,
    pub key_segments: Vec<MusicalKeySegment>,
}

#[derive(Debug, Clone)]
pub struct MusicalKeyCandidate {
    pub key: MusicalKey,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct MusicalKeySegment {
    pub start_sample: u64,
    pub end_sample: u64,
    pub key: MusicalKey,
    pub confidence: f64,
}

#[derive(Clone, Copy, Default)]
pub struct TonalFrame {
    pub sample_position: usize,
    pub hpcp: [f32; 12],
    pub chroma: [f32; 12],
    pub bass_chroma: [f32; 12],
    pub treble_chroma: [f32; 12],
    pub energy: f32,
    pub harmonicity: f32,
    pub spectral_reliability: f32,
    pub nnls_reliability: f32,
}

#[derive(Clone, Copy, Default)]
pub struct ChordCandidate {
    pub root: u8,
    pub quality: u8,
    pub likelihood: f32,
}

#[derive(Clone, Copy, Default)]
pub struct ChordEvent {
    pub sample_position: usize,
    pub confidence: f32,
    pub bass_root: u8,
    pub candidates: [ChordCandidate; 3],
}

#[derive(Clone, Copy, Default)]
pub struct TuningEstimate {
    pub offset_cents: f64,
    pub confidence: f64,
}
