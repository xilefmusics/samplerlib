use super::SamplerError;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClickMode {
    Soft,
    Hard,
    #[default]
    Weighted,
}

impl ClickMode {
    pub const ALL: [Self; 3] = [Self::Soft, Self::Hard, Self::Weighted];

    pub const fn to_str(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Hard => "hard",
            Self::Weighted => "weighted",
        }
    }

    pub const fn to_int(self) -> u8 {
        match self {
            Self::Soft => 0,
            Self::Hard => 1,
            Self::Weighted => 2,
        }
    }

    pub const fn from_int(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Soft),
            1 => Some(Self::Hard),
            2 => Some(Self::Weighted),
            _ => None,
        }
    }
}

impl fmt::Display for ClickMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str())
    }
}

impl AsRef<str> for ClickMode {
    fn as_ref(&self) -> &str {
        self.to_str()
    }
}

impl From<ClickMode> for String {
    fn from(value: ClickMode) -> Self {
        value.to_str().to_owned()
    }
}

impl From<ClickMode> for &'static str {
    fn from(value: ClickMode) -> Self {
        value.to_str()
    }
}

impl From<ClickMode> for u8 {
    fn from(value: ClickMode) -> Self {
        value.to_int()
    }
}

impl FromStr for ClickMode {
    type Err = SamplerError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();

        if value.eq_ignore_ascii_case("soft") {
            Ok(Self::Soft)
        } else if value.eq_ignore_ascii_case("hard") {
            Ok(Self::Hard)
        } else if value.eq_ignore_ascii_case("weighted") {
            Ok(Self::Weighted)
        } else {
            Err(SamplerError::InvalidClickMode)
        }
    }
}

impl TryFrom<&str> for ClickMode {
    type Error = SamplerError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<String> for ClickMode {
    type Error = SamplerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<u8> for ClickMode {
    type Error = SamplerError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::from_int(value).ok_or(SamplerError::InvalidClickMode)
    }
}
