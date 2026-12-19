use super::*;
use std::collections::HashMap;

struct Voice<'a> {
    id: Uuid,
    remaining: &'a [StereoFrame],
}

#[derive(Default)]
struct Voices<'a>(Vec<Voice<'a>>);

impl<'a> Voices<'a> {
    fn prepare(&mut self, length: usize) {
        let capacity = length.div_ceil(2400) + 2;
        self.0.reserve(capacity.saturating_sub(self.0.len()));
    }

    fn trigger(&mut self, id: Uuid, remaining: &'a [StereoFrame]) {
        if !remaining.is_empty() && self.0.len() < self.0.capacity() {
            self.0.push(Voice { id, remaining });
        }
    }

    fn mix(&mut self, out: &mut [StereoFrame], gain: f32, mono: bool) {
        out.fill([0.0; 2]);
        self.0.retain_mut(|v| {
            let n = out.len().min(v.remaining.len());
            for (dst, &[l, r]) in out.iter_mut().zip(v.remaining) {
                if mono {
                    let clamp = |x: f32| {
                        if x.is_finite() {
                            x.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        }
                    };
                    let value = (clamp(l) + clamp(r)) * (0.5 * gain);
                    dst[0] += value;
                    dst[1] += value;
                } else {
                    dst[0] += l * gain;
                    dst[1] += r * gain;
                }
            }
            v.remaining = &v.remaining[n..];
            !v.remaining.is_empty()
        });
    }
}

#[derive(Default)]
pub struct Click<'a> {
    hard: &'a [StereoFrame],
    soft: &'a [StereoFrame],
    pub mode: ClickMode,
    pub pending: Option<ClickMode>,
    pub disabled: bool,
    voices: Voices<'a>,
    pub gain: Gain,
}

impl Click<'_> {
    pub fn loaded(&self) -> bool {
        !self.hard.is_empty() || !self.soft.is_empty()
    }

    pub fn allows(&self, mode: ClickMode) -> bool {
        self.hard.is_empty() == self.soft.is_empty()
            || (mode == ClickMode::Hard && !self.hard.is_empty())
            || (mode == ClickMode::Soft && !self.soft.is_empty())
    }

    pub fn pulse(&mut self, beat: bool) {
        let hard = self.mode == ClickMode::Hard || (self.mode == ClickMode::Weighted && beat);
        self.voices
            .trigger(Uuid::nil(), if hard { self.hard } else { self.soft });
    }

    pub fn render(&mut self, out: &mut [StereoFrame]) {
        self.voices.mix(
            out,
            if self.disabled { 0.0 } else { self.gain.value },
            false,
        );
    }
}

impl<'a> ClickSampler<'a> for Sampler<'a> {
    fn click_register_hard(&mut self, samples: &'a [StereoFrame]) {
        if self.closed() {
            return;
        }
        self.click.voices.prepare(samples.len());
        self.click.hard = samples;
    }
    fn click_register_soft(&mut self, samples: &'a [StereoFrame]) {
        if self.closed() {
            return;
        }
        self.click.voices.prepare(samples.len());
        self.click.soft = samples;
    }
    fn click_set_active(&mut self, active: bool) {
        if !self.closed() && self.click.disabled == active {
            self.click.disabled = !active;
            self.emit(if active {
                SamplerEvent::ClickStarted
            } else {
                SamplerEvent::ClickStopped
            });
        }
    }
    fn click_active(&self) -> bool {
        !self.click.disabled
    }
    fn click_set_mode(&mut self, mode: ClickMode) {
        if !self.closed() && self.click.allows(mode) {
            self.replace(Slot::Click);
            self.click.pending = Some(mode);
        }
    }
    fn click_mode(&self) -> ClickMode {
        self.click.mode
    }
    fn click_set_gain_db(&mut self, db: f32) {
        if !self.closed() {
            self.click.gain.set(db);
        }
    }
    fn click_gain_db(&self) -> f32 {
        self.click.gain.db
    }
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Count(pub Option<Uuid>);

#[derive(Default)]
pub struct Speech<'a> {
    cues: Vec<Cue<'a>>,
    metadata: Vec<(String, usize)>,
    numbers: [Option<Uuid>; 6],
    titles: HashMap<Uuid, (String, Option<Uuid>)>,
    pattern: CueCountIn<'a>,
    custom: bool,
    pub manual: Option<Count>,
    pub bar_count: Option<Count>,
    count: Option<(Count, usize)>,
    early: Option<Uuid>,
    max_anchor: usize,
    voices: Voices<'a>,
    pub gain: Gain,
    pub disabled: bool,
}

impl Speech<'_> {
    fn refresh(&mut self) {
        self.max_anchor = self
            .metadata
            .iter()
            .map(|(_, anchor)| *anchor)
            .max()
            .unwrap_or(0);
        self.numbers = ["one", "two", "three", "four", "five", "six"].map(|name| {
            self.metadata
                .iter()
                .position(|(n, _)| n == name)
                .map(|i| self.cues[i].id)
        });
        for (section, id) in self.titles.values_mut() {
            *id = self
                .metadata
                .iter()
                .enumerate()
                .filter(|(_, (n, _))| !n.is_empty() && section.starts_with(n.as_str()))
                .max_by_key(|(_, (n, _))| n.len())
                .map(|(i, _)| self.cues[i].id);
        }
    }

    pub fn title(&self, id: Uuid) -> Count {
        Count(
            self.titles
                .get(&id)
                .and_then(|v| v.1)
                .or_else(|| self.cues.iter().any(|c| c.id == id).then_some(id)),
        )
    }

    pub fn count_beats(&self, meter: Meter) -> usize {
        if self.custom {
            self.pattern.len()
        } else {
            usize::from(meter.beats_per_bar())
        }
    }

    pub fn begin_beat(&mut self, beat: u8, count: Option<Count>, outgoing: Option<(Count, usize)>) {
        if beat == 0 {
            self.bar_count = count;
        }
        self.count = self.bar_count.map(|c| (c, usize::from(beat))).or(outgoing);
        if let Some((Count(title), 0)) = self.count {
            if self.early != title {
                self.cancel_early();
            }
        } else if beat == 0 {
            self.cancel_early();
        }
    }

    fn cancel_early(&mut self) {
        if let Some(id) = self.early.take() {
            self.voices.0.retain(|v| v.id != id);
        }
    }

    pub fn needs_preview(&self, until: u64, size: usize) -> bool {
        self.early.is_some() || self.max_anchor > 0 && until <= self.max_anchor as u64 + size as u64
    }

    pub fn preroll(&mut self, count: Option<Count>, until: u64) -> Option<usize> {
        let id = count.and_then(|c| c.0);
        if self.early != id || self.disabled {
            self.cancel_early();
        }
        let id = id?;
        if self.early.is_some()
            || self.disabled
            || (self.custom && self.pattern.get(0) != Some(CueCountInEvent::Title))
        {
            return None;
        }
        let i = self.cues.iter().position(|c| c.id == id)?;
        let anchor = self.metadata[i].1;
        if anchor == 0 {
            return None;
        }
        let lead = anchor as u64 + 1;
        if until > lead {
            return Some((until - lead) as usize);
        }
        self.voices
            .trigger(id, &self.cues[i].samples[(lead - until) as usize..]);
        self.early = Some(id);
        None
    }

    pub fn pulse(&mut self, pulse: u8, meter: Meter, timing: Timing) {
        let Some((Count(title), beat)) = self.count else {
            return;
        };
        let divisions = usize::from(meter.subdivisions_per_beat());
        let subdivision = usize::from(pulse) % divisions;
        let index = if !self.custom && timing == Timing::Sampler && meter == Meter::SixEight {
            beat * divisions + subdivision
        } else if subdivision == 0 {
            beat
        } else {
            return;
        };
        let event = if self.custom {
            self.pattern.get(index)
        } else if index == 0 && title.is_some() {
            Some(CueCountInEvent::Title)
        } else {
            Some(CueCountInEvent::Number(index as u8 + 1))
        };
        let id = match event {
            Some(CueCountInEvent::Title) => title.or(self.numbers[0]),
            Some(CueCountInEvent::Number(n @ 1..=6)) => self.numbers[n as usize - 1],
            _ => None,
        };
        if index == 0 && self.early.take().is_some() {
            return;
        }
        if let Some(cue) = id.and_then(|id| self.cues.iter().find(|c| c.id == id)) {
            self.voices.trigger(cue.id, cue.samples);
        }
    }

    pub fn render(&mut self, out: &mut [StereoFrame]) {
        self.voices
            .mix(out, if self.disabled { 0.0 } else { self.gain.value }, true);
    }
}

impl<'a> Sampler<'a> {
    pub fn register_named_cue(
        &mut self,
        cue: Cue<'a>,
        name: &str,
        anchor: usize,
    ) -> Result<(), SamplerError> {
        if name.trim().is_empty() {
            return Err(SamplerError::InvalidAsset(cue.id));
        }
        self.add_cue(cue, normalize(name), anchor)
    }

    fn add_cue(&mut self, cue: Cue<'a>, name: String, anchor: usize) -> Result<(), SamplerError> {
        self.ensure_open()?;
        if !cue.is_valid() || anchor >= cue.len() {
            return Err(SamplerError::InvalidAsset(cue.id));
        }
        if self.cue_get(cue.id).is_some() {
            return Err(SamplerError::DuplicateId(cue.id));
        }
        self.speech.voices.prepare(cue.len());
        self.speech.cues.push(cue);
        self.speech.metadata.push((name, anchor));
        self.speech.refresh();
        Ok(())
    }

    pub fn set_section_name(&mut self, id: Uuid, name: &str) -> Result<(), SamplerError> {
        self.ensure_open()?;
        if name.trim().is_empty() {
            return Err(SamplerError::InvalidSection(id));
        }
        if !self
            .guide_list()
            .iter()
            .any(|g| g.sections.iter().any(|s| s.id == id))
        {
            return Err(SamplerError::NotFound(id));
        }
        self.speech.titles.insert(id, (normalize(name), None));
        self.speech.refresh();
        Ok(())
    }
}

impl<'a> CueSampler<'a> for Sampler<'a> {
    fn cue_register(&mut self, cue: Cue<'a>) -> Result<(), SamplerError> {
        self.add_cue(cue, String::new(), 0)
    }
    fn cue_unregister(&mut self, id: Uuid) -> Result<(), SamplerError> {
        self.ensure_open()?;
        let i = find(&self.speech.cues, id, |v| v.id)?;
        let speech = &mut self.speech;
        if speech.voices.0.iter().any(|v| v.id == id)
            || speech.manual == Some(Count(Some(id)))
            || speech
                .count
                .is_some_and(|(count, _)| count == Count(Some(id)))
        {
            return Err(SamplerError::AssetInUse(id));
        }
        speech.cues.remove(i);
        speech.metadata.remove(i);
        speech.refresh();
        Ok(())
    }
    fn cue_list(&self) -> &[Cue<'a>] {
        &self.speech.cues
    }
    fn cue_get(&self, id: Uuid) -> Option<&Cue<'a>> {
        self.cue_list().iter().find(|c| c.id == id)
    }
    fn cue_set_count_in(&mut self, pattern: CueCountIn<'a>) {
        if !self.closed() && !pattern.is_empty() {
            self.speech.pattern = pattern;
            self.speech.custom = true;
        }
    }
    fn cue_count_in(&self) -> &CueCountIn<'a> {
        &self.speech.pattern
    }
}
