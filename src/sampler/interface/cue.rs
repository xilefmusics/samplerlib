use super::{Bpm, SamplerError, StereoFrame, Uuid};
use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Cue<'a> {
    pub id: Uuid,
    pub samples: &'a [StereoFrame],
}

impl Cue<'_> {
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn duration(&self, sample_rate: u32) -> f64 {
        self.len() as f64 / sample_rate as f64
    }

    pub fn is_valid(&self) -> bool {
        !self.id.is_nil() && !self.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CueCountInEvent {
    Silence,
    Number(u8),
    Title,
}

impl fmt::Display for CueCountInEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Silence => f.write_str("."),
            Self::Number(number) => write!(f, "{number}"),
            Self::Title => f.write_str("<title>"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CueCountIn<'a> {
    events: Cow<'a, [CueCountInEvent]>,
}

impl<'a> CueCountIn<'a> {
    pub fn new(events: &'a [CueCountInEvent]) -> Self {
        Self {
            events: Cow::Borrowed(events),
        }
    }

    pub fn events(&self) -> &[CueCountInEvent] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn get(&self, pulse: usize) -> Option<CueCountInEvent> {
        self.events.get(pulse).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = CueCountInEvent> + '_ {
        self.events.iter().copied()
    }

    pub fn contains_title(&self) -> bool {
        self.events.contains(&CueCountInEvent::Title)
    }

    pub fn duration(&self, bpm: Bpm) -> f64 {
        self.len() as f64 * bpm.seconds_per_beat()
    }
}

impl Default for CueCountIn<'_> {
    fn default() -> Self {
        Self::new(&[
            CueCountInEvent::Number(1),
            CueCountInEvent::Number(2),
            CueCountInEvent::Number(3),
            CueCountInEvent::Number(4),
        ])
    }
}

impl fmt::Display for CueCountIn<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, event) in self.events.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }

            write!(f, "{event}")?;
        }

        Ok(())
    }
}

impl FromStr for CueCountIn<'_> {
    type Err = SamplerError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let tokens = value
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|token| !token.is_empty());
        let mut events = Vec::with_capacity(tokens.clone().count());
        for (index, token) in tokens.enumerate() {
            events.push(match token {
                "." => Ok(CueCountInEvent::Silence),
                "<title>" => Ok(CueCountInEvent::Title),
                "1" => Ok(CueCountInEvent::Number(1)),
                "2" => Ok(CueCountInEvent::Number(2)),
                "3" => Ok(CueCountInEvent::Number(3)),
                "4" => Ok(CueCountInEvent::Number(4)),
                "5" => Ok(CueCountInEvent::Number(5)),
                "6" => Ok(CueCountInEvent::Number(6)),
                _ => Err(SamplerError::InvalidCueCountInToken {
                    index,
                    token: token.to_owned(),
                }),
            }?);
        }

        if events.is_empty() {
            return Err(SamplerError::EmptyCueCountIn);
        }

        Ok(Self {
            events: Cow::Owned(events),
        })
    }
}

impl TryFrom<&str> for CueCountIn<'_> {
    type Error = SamplerError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<String> for CueCountIn<'_> {
    type Error = SamplerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<CueCountIn<'_>> for String {
    fn from(value: CueCountIn<'_>) -> Self {
        value.to_string()
    }
}

impl AsRef<[CueCountInEvent]> for CueCountIn<'_> {
    fn as_ref(&self) -> &[CueCountInEvent] {
        self.events()
    }
}
