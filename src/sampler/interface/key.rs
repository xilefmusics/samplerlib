use super::SamplerError;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    #[default]
    C,
    Cs,
    Db,
    D,
    Ds,
    Eb,
    E,
    F,
    Fs,
    Gb,
    G,
    Gs,
    Ab,
    A,
    As,
    Bb,
    B,
}

impl Key {
    pub const ALL: [Self; 17] = [
        Self::C,
        Self::Cs,
        Self::Db,
        Self::D,
        Self::Ds,
        Self::Eb,
        Self::E,
        Self::F,
        Self::Fs,
        Self::Gb,
        Self::G,
        Self::Gs,
        Self::Ab,
        Self::A,
        Self::As,
        Self::Bb,
        Self::B,
    ];

    pub const fn to_str(self) -> &'static str {
        match self {
            Self::C => "C",
            Self::Cs => "C#",
            Self::Db => "Db",
            Self::D => "D",
            Self::Ds => "D#",
            Self::Eb => "Eb",
            Self::E => "E",
            Self::F => "F",
            Self::Fs => "F#",
            Self::Gb => "Gb",
            Self::G => "G",
            Self::Gs => "G#",
            Self::Ab => "Ab",
            Self::A => "A",
            Self::As => "A#",
            Self::Bb => "Bb",
            Self::B => "B",
        }
    }

    pub const fn to_int(self) -> u8 {
        match self {
            Self::C => 0,
            Self::Cs | Self::Db => 1,
            Self::D => 2,
            Self::Ds | Self::Eb => 3,
            Self::E => 4,
            Self::F => 5,
            Self::Fs | Self::Gb => 6,
            Self::G => 7,
            Self::Gs | Self::Ab => 8,
            Self::A => 9,
            Self::As | Self::Bb => 10,
            Self::B => 11,
        }
    }

    pub const fn from_int(value: u8) -> Self {
        match value % 12 {
            0 => Self::C,
            1 => Self::Db,
            2 => Self::D,
            3 => Self::Eb,
            4 => Self::E,
            5 => Self::F,
            6 => Self::Fs,
            7 => Self::G,
            8 => Self::Ab,
            9 => Self::A,
            10 => Self::Bb,
            11 => Self::B,
            _ => unreachable!(),
        }
    }

    pub const fn transpose(self, semitones: i32) -> Self {
        if semitones % 12 == 0 {
            return self;
        }

        let value = self.to_int() as i32 + semitones % 12;
        Self::from_int(value.rem_euclid(12) as u8)
    }

    pub const fn is_enharmonic(self, other: Self) -> bool {
        self.to_int() == other.to_int()
    }

    pub const fn is_sharp(self) -> bool {
        matches!(self, Self::Cs | Self::Ds | Self::Fs | Self::Gs | Self::As)
    }

    pub const fn is_flat(self) -> bool {
        matches!(self, Self::Db | Self::Eb | Self::Gb | Self::Ab | Self::Bb)
    }

    pub const fn as_sharp(self) -> Self {
        match self {
            Self::Db => Self::Cs,
            Self::Eb => Self::Ds,
            Self::Gb => Self::Fs,
            Self::Ab => Self::Gs,
            Self::Bb => Self::As,
            other => other,
        }
    }

    pub const fn as_flat(self) -> Self {
        match self {
            Self::Cs => Self::Db,
            Self::Ds => Self::Eb,
            Self::Fs => Self::Gb,
            Self::Gs => Self::Ab,
            Self::As => Self::Bb,
            other => other,
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str())
    }
}

impl AsRef<str> for Key {
    fn as_ref(&self) -> &str {
        self.to_str()
    }
}

impl From<Key> for u8 {
    fn from(key: Key) -> Self {
        key.to_int()
    }
}

impl From<u8> for Key {
    fn from(value: u8) -> Self {
        Self::from_int(value)
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.to_str().to_owned()
    }
}

impl From<Key> for &'static str {
    fn from(key: Key) -> Self {
        key.to_str()
    }
}

impl FromStr for Key {
    type Err = SamplerError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        let aliases: &[(Self, &[&str])] = &[
            (Self::Cs, &["c♯", "cs"]),
            (Self::Db, &["d♭"]),
            (Self::Ds, &["d♯", "ds"]),
            (Self::Eb, &["e♭"]),
            (Self::Fs, &["f♯", "fs"]),
            (Self::Gb, &["g♭"]),
            (Self::Gs, &["g♯", "gs"]),
            (Self::Ab, &["a♭"]),
            (Self::As, &["a♯", "as"]),
            (Self::Bb, &["b♭"]),
        ];

        Self::ALL
            .into_iter()
            .find(|key| value.eq_ignore_ascii_case(key.to_str()))
            .or_else(|| {
                aliases
                    .iter()
                    .find(|(_, names)| names.iter().any(|name| value.eq_ignore_ascii_case(name)))
                    .map(|(key, _)| *key)
            })
            .ok_or(SamplerError::InvalidKey)
    }
}

impl TryFrom<&str> for Key {
    type Error = SamplerError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<String> for Key {
    type Error = SamplerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}
