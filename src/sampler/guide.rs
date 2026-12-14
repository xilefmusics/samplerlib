use super::control::CountIn;
use super::cue::CueMatcher;
use super::{SamplerEvent, SectionJumpError};
use std::collections::HashMap;
use std::io;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct GuideId(pub u32);

#[derive(Clone, Debug)]
pub struct GuideConfig {
    pub id: String,
    pub sections: Vec<GuideSection>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuideSection {
    pub name: String,
    pub bars: u32,
}

pub struct GuideBank {
    guides: Vec<GuideConfig>,
    ids: HashMap<String, GuideId>,
}

pub struct GuideBankAddition {
    guides: Vec<Guide>,
    offset: usize,
    next: Option<Box<GuideBankAddition>>,
    ids: Vec<GuideId>,
}

struct Guide {
    config: GuideConfig,
    count_ins: Vec<CountIn>,
}

#[derive(Clone)]
struct GuideCursor {
    id: GuideId,
    started: bool,
    next_section: usize,
    section: Option<GuideSectionCursor>,
    next_section_looping: Option<bool>,
    jump_next: Option<usize>,
}

#[derive(Clone)]
struct GuideSectionCursor {
    index: usize,
    bars_remaining: u32,
    looping: bool,
}

pub struct GuidePlayer {
    additions: Option<Box<GuideBankAddition>>,
    guide_count: usize,
    cursor: Option<GuideCursor>,
}

impl GuideBank {
    pub fn load(configs: impl IntoIterator<Item = GuideConfig>) -> io::Result<Self> {
        let mut guides = Vec::new();
        let mut ids = HashMap::new();
        for config in configs {
            if config.id.trim().is_empty() {
                return Err(invalid("guide ID must be nonempty"));
            }
            if config.sections.is_empty() {
                return Err(invalid("a guide must contain at least one section"));
            }
            if config
                .sections
                .iter()
                .any(|section| section.name.trim().is_empty() || section.bars == 0)
            {
                return Err(invalid(
                    "guide sections must have a name and a positive bar count",
                ));
            }
            let id = GuideId(u32::try_from(guides.len()).map_err(|_| invalid("too many guides"))?);
            if ids.insert(config.id.clone(), id).is_some() {
                return Err(invalid(format!("duplicate guide ID {}", config.id)));
            }
            guides.push(config);
        }
        if guides.is_empty() {
            return Err(invalid("at least one guide must be configured"));
        }
        Ok(Self { guides, ids })
    }

    pub fn id(&self, id: &str) -> Option<GuideId> {
        self.ids.get(id).copied()
    }

    pub fn configs(&self) -> impl ExactSizeIterator<Item = &GuideConfig> {
        self.guides.iter()
    }

    pub fn len(&self) -> usize {
        self.guides.len()
    }

    pub fn is_empty(&self) -> bool {
        self.guides.is_empty()
    }
}

impl GuideBankAddition {
    pub fn new(bank: GuideBank, cue_matcher: Option<&CueMatcher>) -> Box<Self> {
        let ids = (0..bank.len()).map(|index| GuideId(index as u32)).collect();
        let guides = bank
            .guides
            .into_iter()
            .map(|config| prepare_guide(config, cue_matcher))
            .collect();
        Box::new(Self {
            guides,
            offset: 0,
            next: None,
            ids,
        })
    }
}

impl GuidePlayer {
    pub fn new(bank: Option<GuideBank>, cue_matcher: Option<&CueMatcher>) -> Self {
        let additions = bank.map(|bank| GuideBankAddition::new(bank, cue_matcher));
        let guide_count = additions
            .as_ref()
            .map_or(0, |addition| addition.guides.len());
        Self {
            additions,
            guide_count,
            cursor: None,
        }
    }

    pub fn append(&mut self, mut addition: Box<GuideBankAddition>) -> io::Result<Vec<GuideId>> {
        for guide in &addition.guides {
            if (0..self.guide_count).any(|index| {
                guide_in_banks(self.additions.as_deref(), GuideId(index as u32))
                    .config
                    .id
                    == guide.config.id
            }) {
                return Err(invalid(format!("duplicate guide ID {}", guide.config.id)));
            }
        }
        let total = self
            .guide_count
            .checked_add(addition.guides.len())
            .filter(|&count| count > 0 && u32::try_from(count - 1).is_ok())
            .ok_or_else(|| invalid("too many guides"))?;
        addition.offset = self.guide_count;
        let id_offset = u32::try_from(self.guide_count).map_err(|_| invalid("too many guides"))?;
        for id in &mut addition.ids {
            id.0 =
                id.0.checked_add(id_offset)
                    .ok_or_else(|| invalid("too many guides"))?;
        }
        self.guide_count = total;
        let ids = std::mem::take(&mut addition.ids);
        addition.next = self.additions.take();
        self.additions = Some(addition);
        Ok(ids)
    }

    pub fn len(&self) -> usize {
        self.guide_count
    }

    pub fn refresh_cues(&mut self, cue_matcher: Option<&CueMatcher>) {
        let mut addition = self.additions.as_deref_mut();
        while let Some(current) = addition {
            for guide in &mut current.guides {
                prepare_count_ins(guide, cue_matcher);
            }
            addition = current.next.as_deref_mut();
        }
    }

    pub fn select(&mut self, selection: Option<Option<GuideId>>) {
        if let Some(selection) = selection {
            self.cursor = selection.map(|id| GuideCursor {
                id,
                started: false,
                next_section: 0,
                section: None,
                next_section_looping: None,
                jump_next: None,
            });
        }
    }

    pub fn is_active(&self) -> bool {
        self.cursor.is_some()
    }

    pub fn section_exists(&self, index: usize) -> bool {
        self.cursor.as_ref().is_some_and(|cursor| {
            index
                < guide_in_banks(self.additions.as_deref(), cursor.id)
                    .config
                    .sections
                    .len()
        })
    }

    pub fn jump_to_section(
        &mut self,
        index: usize,
        looping: bool,
    ) -> Result<CountIn, SectionJumpError> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Err(SectionJumpError::NoTrack);
        };
        let guide = guide_in_banks(self.additions.as_deref(), cursor.id);
        let Some(section) = guide.config.sections.get(index) else {
            return Err(SectionJumpError::UnknownSection);
        };
        cursor.started = true;
        cursor.next_section = index + 1;
        cursor.next_section_looping = None;
        cursor.jump_next = None;
        cursor.section = Some(GuideSectionCursor {
            index,
            bars_remaining: section.bars - 1,
            looping,
        });
        Ok(guide.count_ins[index])
    }

    pub fn schedule_jump_next(&mut self, index: usize) {
        if let Some(cursor) = &mut self.cursor {
            cursor.jump_next = Some(index);
        }
    }

    pub fn count_in_at_downbeat(
        &mut self,
        section_loop: Option<bool>,
    ) -> (Option<CountIn>, Option<SamplerEvent>) {
        let Some(cursor) = self.cursor.as_mut() else {
            return (None, None);
        };
        let guide = guide_in_banks(self.additions.as_deref(), cursor.id);
        if !cursor.started {
            cursor.started = true;
            return (guide.count_ins.first().copied(), None);
        }
        if let Some(enabled) = section_loop {
            if let Some(section) = &mut cursor.section {
                section.looping = enabled;
            } else {
                cursor.next_section_looping = Some(enabled);
            }
        }
        if let Some(section) = &mut cursor.section {
            if section.bars_remaining > 0 {
                section.bars_remaining -= 1;
                return (None, None);
            }
            if section.looping {
                let index = section.index;
                section.bars_remaining = guide.config.sections[index].bars - 1;
                return (Some(guide.count_ins[index]), None);
            }
        }
        let completed = cursor.section.take().is_some();
        let mut event = None;
        let index = if let Some(index) = cursor.jump_next.take() {
            if index < guide.config.sections.len() {
                event = Some(SamplerEvent::SectionJumped { index });
                index
            } else {
                event = Some(SamplerEvent::SectionJumpSkipped {
                    index,
                    reason: SectionJumpError::UnknownSection,
                });
                cursor.next_section
            }
        } else {
            cursor.next_section
        };
        let Some(section) = guide.config.sections.get(index) else {
            return (None, event);
        };
        let looping = cursor.next_section_looping.take().unwrap_or(false);
        cursor.next_section = index + 1;
        cursor.section = Some(GuideSectionCursor {
            index,
            bars_remaining: section.bars - 1,
            looping,
        });
        let count_in = if index == 0 && !completed && cursor.next_section == 1 {
            None
        } else {
            Some(guide.count_ins[index])
        };
        (count_in, event)
    }

    pub fn next_count_in(&self, section_loop: Option<bool>) -> Option<CountIn> {
        let cursor = self.cursor.as_ref()?;
        let guide = guide_in_banks(self.additions.as_deref(), cursor.id);
        if !cursor.started {
            return guide.count_ins.first().copied();
        }
        if let Some(section) = &cursor.section {
            let looping = section_loop.unwrap_or(section.looping);
            if section.bars_remaining == 0 {
                if looping {
                    return Some(guide.count_ins[section.index]);
                }
                return guide
                    .count_ins
                    .get(cursor.jump_next.unwrap_or(cursor.next_section))
                    .copied();
            }
            return None;
        }
        if cursor.next_section == 0 {
            None
        } else {
            guide.count_ins.get(cursor.next_section).copied()
        }
    }

    pub fn next_count_in_for(
        &self,
        pending_selection: Option<Option<GuideId>>,
        section_loop: Option<bool>,
    ) -> Option<CountIn> {
        match pending_selection {
            Some(Some(id)) => guide_in_banks(self.additions.as_deref(), id)
                .count_ins
                .first()
                .copied(),
            Some(None) => None,
            None => self.next_count_in(section_loop),
        }
    }
}

fn prepare_guide(config: GuideConfig, cue_matcher: Option<&CueMatcher>) -> Guide {
    let mut guide = Guide {
        config,
        count_ins: Vec::new(),
    };
    prepare_count_ins(&mut guide, cue_matcher);
    guide
}

fn prepare_count_ins(guide: &mut Guide, cue_matcher: Option<&CueMatcher>) {
    guide.count_ins = guide
        .config
        .sections
        .iter()
        .map(|section| {
            cue_matcher
                .and_then(|matcher| matcher.for_section(&section.name))
                .map_or(CountIn::Plain, CountIn::Section)
        })
        .collect();
}

fn guide_in_banks(additions: Option<&GuideBankAddition>, id: GuideId) -> &Guide {
    let index = id.0 as usize;
    let mut addition = additions;
    while let Some(current) = addition {
        if let Some(guide) = index
            .checked_sub(current.offset)
            .and_then(|local| current.guides.get(local))
        {
            return guide;
        }
        addition = current.next.as_deref();
    }
    unreachable!("guide ID must be validated before selection")
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
