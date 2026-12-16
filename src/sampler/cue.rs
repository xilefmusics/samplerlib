use crate::sample::Sample;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CueId(pub u32);

#[derive(Clone, Debug)]
pub struct CueConfig {
    pub id: String,
    pub path: PathBuf,
}

pub struct CueBank {
    cues: Vec<(CueConfig, CueSample)>,
    ids: HashMap<String, CueId>,
}

pub struct CueSample {
    pub samples: Arc<[f32]>,
    pub sample_rate: u32,
    pub anchor_sample: usize,
}

#[derive(Clone)]
pub struct CueMatcher(Vec<(String, CueId)>);

impl CueBank {
    pub fn load(configs: impl IntoIterator<Item = CueConfig>) -> io::Result<Self> {
        let mut cues = Vec::new();
        let mut ids = HashMap::new();
        for config in configs {
            if config.id.trim().is_empty() {
                return Err(invalid("cue ID must be nonempty"));
            }
            let id = u32::try_from(cues.len()).map_err(|_| invalid("too many cues"))?;
            if ids.insert(config.id.clone(), CueId(id)).is_some() {
                return Err(invalid(format!("duplicate cue ID {}", config.id)));
            }
            let sample = Sample::load_from_wave(&config.path).map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", config.path.display()))
            })?;
            cues.push((
                config,
                CueSample {
                    samples: mono_from_sample(&sample)?,
                    sample_rate: sample.sample_rate(),
                    anchor_sample: 0,
                },
            ));
        }
        if cues.is_empty() {
            return Err(invalid("at least one cue must be configured"));
        }
        Ok(Self { cues, ids })
    }

    pub fn from_sample(config: CueConfig, sample: Sample) -> io::Result<Self> {
        if config.id.trim().is_empty() {
            return Err(invalid("cue ID must be nonempty"));
        }
        let ids = HashMap::from([(config.id.clone(), CueId(0))]);
        let cue = CueSample {
            samples: mono_from_sample(&sample)?,
            sample_rate: sample.sample_rate(),
            anchor_sample: 0,
        };
        Ok(Self {
            cues: vec![(config, cue)],
            ids,
        })
    }

    pub fn from_cuebank(bank: crate::cuebank::CueBank) -> io::Result<Self> {
        let mut entries: Vec<_> = bank.iter().collect();
        entries.sort_unstable_by_key(|(name, _)| *name);
        if entries.is_empty() {
            return Err(invalid("at least one cue must be configured"));
        }

        let mut cues = Vec::new();
        let mut ids = HashMap::new();
        for (name, cue) in entries {
            if name.trim().is_empty() {
                return Err(invalid("cue ID must be nonempty"));
            }
            let id = u32::try_from(cues.len()).map_err(|_| invalid("too many cues"))?;
            let config = CueConfig {
                id: name.to_owned(),
                path: PathBuf::new(),
            };
            ids.insert(config.id.clone(), CueId(id));
            cues.push((
                config,
                CueSample {
                    samples: cue.samples.clone(),
                    sample_rate: bank.sample_rate(),
                    anchor_sample: cue.anchor_sample,
                },
            ));
        }
        Ok(Self { cues, ids })
    }

    pub fn id(&self, id: &str) -> Option<CueId> {
        self.ids.get(id).copied()
    }

    pub(super) fn count_in_ids(&self) -> [Option<CueId>; 6] {
        ["one", "two", "three", "four", "five", "six"].map(|number| {
            self.cues
                .iter()
                .find(|(config, _)| normalize(&config.id) == number)
                .and_then(|(config, _)| self.id(&config.id))
        })
    }

    #[cfg(test)]
    pub(super) fn append_bank(&mut self, bank: Self) -> io::Result<()> {
        let total = self
            .cues
            .len()
            .checked_add(bank.cues.len())
            .filter(|&count| count > 0 && u32::try_from(count - 1).is_ok())
            .ok_or_else(|| invalid("too many cues"))?;
        let mut names = std::collections::HashSet::new();
        for (config, _) in &bank.cues {
            if self.ids.contains_key(&config.id) || !names.insert(&config.id) {
                return Err(invalid(format!("duplicate cue ID {}", config.id)));
            }
        }
        self.cues
            .try_reserve(total - self.cues.len())
            .map_err(io::Error::other)?;
        self.ids.reserve(bank.cues.len());
        for (config, sample) in bank.cues {
            let id = CueId(u32::try_from(self.cues.len()).map_err(|_| invalid("too many cues"))?);
            self.ids.insert(config.id.clone(), id);
            self.cues.push((config, sample));
        }
        Ok(())
    }

    pub fn matcher(&self) -> CueMatcher {
        CueMatcher(
            self.configs()
                .filter_map(|config| {
                    let cue = normalize(&config.id);
                    (!cue.is_empty()).then_some((cue, self.id(&config.id).unwrap()))
                })
                .collect(),
        )
    }

    pub fn configs(&self) -> impl ExactSizeIterator<Item = &CueConfig> {
        self.cues.iter().map(|(config, _)| config)
    }

    pub fn load_bundled_from(directory: impl AsRef<Path>) -> io::Result<Self> {
        Self::load(Self::bundled_configs(directory))
    }

    pub fn bundled_configs(
        directory: impl AsRef<Path>,
    ) -> impl ExactSizeIterator<Item = CueConfig> {
        let directory = directory.as_ref().to_owned();
        [
            "all-in",
            "breakdown",
            "bridge",
            "build",
            "chorus",
            "drums-in",
            "ending",
            "intro",
            "refrain",
            "slowly-build",
            "tag",
            "verse-1",
            "verse-2",
        ]
        .into_iter()
        .map(move |id| CueConfig {
            id: id.into(),
            path: directory.join(format!("guide_{}.wav", id.replace('-', "_"))),
        })
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    pub fn samples(&self) -> impl Iterator<Item = &CueSample> {
        self.cues.iter().map(|(_, sample)| sample)
    }
}

impl CueMatcher {
    pub fn offset(mut self, offset: usize) -> io::Result<Self> {
        for (_, id) in &mut self.0 {
            id.0 =
                id.0.checked_add(u32::try_from(offset).map_err(|_| invalid("too many cues"))?)
                    .ok_or_else(|| invalid("too many cues"))?;
        }
        Ok(self)
    }

    pub fn append(&mut self, matcher: Self) {
        self.0.extend(matcher.0);
    }

    pub fn for_section(&self, name: &str) -> Option<CueId> {
        let name = normalize(name);
        self.0
            .iter()
            .filter_map(|(cue, id)| name.starts_with(cue).then_some((cue.len(), *id)))
            .max_by_key(|(length, _)| *length)
            .map(|(_, id)| id)
    }
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn mono_from_sample(sample: &Sample) -> io::Result<Arc<[f32]>> {
    let mut mono = Vec::new();
    mono.try_reserve_exact(sample.frames())
        .map_err(|_| invalid("cue sample is too large to allocate"))?;
    for &[left, right] in sample.samples().as_chunks::<2>().0 {
        let left = if left.is_finite() {
            left.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let right = if right.is_finite() {
            right.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        mono.push((left + right) * 0.5);
    }
    Ok(Arc::from(mono))
}
