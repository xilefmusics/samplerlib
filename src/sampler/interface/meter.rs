use super::SamplerError;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Meter {
    #[default]
    FourFour,
    SixEight,
}

impl Meter {
    pub const ALL: [Self; 2] = [Self::FourFour, Self::SixEight];

    pub const fn to_str(self) -> &'static str {
        match self {
            Self::FourFour => "4/4",
            Self::SixEight => "6/8",
        }
    }

    pub const fn numerator(self) -> u8 {
        match self {
            Self::FourFour => 4,
            Self::SixEight => 6,
        }
    }

    pub const fn denominator(self) -> u8 {
        match self {
            Self::FourFour => 4,
            Self::SixEight => 8,
        }
    }

    pub const fn beats_per_bar(self) -> u8 {
        match self {
            Self::FourFour => 4,
            Self::SixEight => 2,
        }
    }

    pub const fn subdivisions_per_beat(self) -> u8 {
        match self {
            Self::FourFour => 2,
            Self::SixEight => 3,
        }
    }

    pub const fn is_compound(self) -> bool {
        matches!(self, Self::SixEight)
    }

    pub const fn is_simple(self) -> bool {
        !self.is_compound()
    }

    pub const fn to_int(self) -> u8 {
        match self {
            Self::FourFour => 0,
            Self::SixEight => 1,
        }
    }

    pub const fn from_int(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::FourFour),
            1 => Some(Self::SixEight),
            _ => None,
        }
    }
}

impl fmt::Display for Meter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str())
    }
}

impl AsRef<str> for Meter {
    fn as_ref(&self) -> &str {
        self.to_str()
    }
}

impl From<Meter> for String {
    fn from(value: Meter) -> Self {
        value.to_str().to_owned()
    }
}

impl From<Meter> for &'static str {
    fn from(value: Meter) -> Self {
        value.to_str()
    }
}

impl From<Meter> for u8 {
    fn from(value: Meter) -> Self {
        value.to_int()
    }
}

impl FromStr for Meter {
    type Err = SamplerError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "4/4" => Ok(Self::FourFour),
            "6/8" => Ok(Self::SixEight),
            _ => Err(SamplerError::InvalidMeter),
        }
    }
}

impl TryFrom<&str> for Meter {
    type Error = SamplerError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<String> for Meter {
    type Error = SamplerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<u8> for Meter {
    type Error = SamplerError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::from_int(value).ok_or(SamplerError::InvalidMeter)
    }
}
