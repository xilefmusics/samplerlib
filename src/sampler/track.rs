use super::control::{click_interval, validate_bpm, CountIn};
use super::{
    Meter, MusicalKey, SamplerEvent, SectionJumpError, TrackPhase, TrackPlaybackStatus,
    TrackSectionPosition,
};
use crate::sample::{decode_mp3, decode_wave, Sample};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::PathBuf;

const TRACK_CROSSFADE_MS: u64 = 5;
const SOURCE_FRAME_SCALE: u64 = 1 << 20;

mod stretch;

#[cfg(test)]
pub mod tests;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TrackId(pub u32);

#[derive(Clone, Debug)]
pub struct TrackConfig {
    pub id: String,
    pub path: PathBuf,
    pub bpm: f64,
    pub key: MusicalKey,
    pub offset: i64,
    pub offset_beats: i64,
    pub sections: Vec<TrackSection>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackSection {
    pub name: String,
    pub bars: u32,
}

pub struct TrackBank {
    tracks: Vec<Track>,
    ids: HashMap<String, TrackId>,
    section_count_in_timing: SectionCountInTiming,
    loop_count_in_on_final_bar: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionCountInTiming {
    AtStart,
    InRecording,
    BeforeStart,
}

pub struct TrackBankAddition {
    bank: TrackBank,
    offset: usize,
    next: Option<Box<TrackBankAddition>>,
    ids: Vec<TrackId>,
}

impl TrackBankAddition {
    pub fn new(mut bank: TrackBank, cue_matcher: Option<&super::cue::CueMatcher>) -> Box<Self> {
        prepare_section_count_ins(&mut bank, cue_matcher);
        let ids = (0..bank.len()).map(|index| TrackId(index as u32)).collect();
        Box::new(Self {
            bank,
            offset: 0,
            next: None,
            ids,
        })
    }
}

struct Track {
    config: TrackConfig,
    rate: u32,
    channels: usize,
    start_frame: i64,
    section_start_bars: Vec<u64>,
    section_count_ins: Vec<CountIn>,
    pcm: Vec<f32>,
}

impl TrackBank {
    pub fn load(configs: impl IntoIterator<Item = TrackConfig>) -> io::Result<Self> {
        let mut tracks = Vec::new();
        let mut ids = HashMap::new();
        for config in configs {
            validate_config(&config)?;
            let id = u32::try_from(tracks.len()).map_err(|_| invalid("too many tracks"))?;
            if ids.insert(config.id.clone(), TrackId(id)).is_some() {
                return Err(invalid(format!("duplicate track ID {}", config.id)));
            }
            tracks.push(Track::load(config)?);
        }
        if tracks.is_empty() {
            return Err(invalid("at least one track must be configured"));
        }
        Ok(Self {
            tracks,
            ids,
            section_count_in_timing: SectionCountInTiming::AtStart,
            loop_count_in_on_final_bar: false,
        })
    }

    pub fn from_sample(config: TrackConfig, sample: Sample) -> io::Result<Self> {
        validate_config(&config)?;
        let id = config.id.clone();
        Ok(Self {
            tracks: vec![Track::from_sample(config, sample)?],
            ids: HashMap::from([(id, TrackId(0))]),
            section_count_in_timing: SectionCountInTiming::AtStart,
            loop_count_in_on_final_bar: false,
        })
    }

    pub fn with_section_count_in_before_start(mut self) -> Self {
        self.section_count_in_timing = SectionCountInTiming::InRecording;
        self.loop_count_in_on_final_bar = true;
        self
    }

    pub fn with_generated_track_count_in(mut self) -> Self {
        self.section_count_in_timing = SectionCountInTiming::BeforeStart;
        self.loop_count_in_on_final_bar = true;
        self
    }

    pub fn with_loop_count_in_on_final_bar(mut self) -> Self {
        self.loop_count_in_on_final_bar = true;
        self
    }

    pub fn id(&self, id: &str) -> Option<TrackId> {
        self.ids.get(id).copied()
    }

    pub fn configs(&self) -> impl ExactSizeIterator<Item = &TrackConfig> {
        self.tracks.iter().map(|track| &track.config)
    }

    pub fn sections(&self, id: TrackId) -> Option<&[TrackSection]> {
        self.tracks
            .get(id.0 as usize)
            .map(|track| track.config.sections.as_slice())
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

impl Track {
    fn load(config: TrackConfig) -> io::Result<Self> {
        let mp3 = config
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"));
        let (rate, channels, pcm) = fs::read(&config.path)
            .and_then(|bytes| {
                if mp3 {
                    decode_mp3(bytes)
                } else {
                    decode_wave(&bytes)
                }
            })
            .map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", config.path.display()))
            })?;
        Self::from_pcm(config, rate, channels, pcm)
    }

    fn from_sample(config: TrackConfig, sample: Sample) -> io::Result<Self> {
        Self::from_pcm(
            config,
            sample.sample_rate(),
            sample.channels(),
            sample.into_samples(),
        )
    }

    fn from_pcm(config: TrackConfig, rate: u32, channels: u16, pcm: Vec<f32>) -> io::Result<Self> {
        if !matches!(channels, 1 | 2) {
            return Err(invalid(format!(
                "{}: track audio must be mono or stereo",
                config.path.display()
            )));
        }
        let channels = usize::from(channels);
        let beat_frames =
            (config.offset_beats as f64 * 60.0 * f64::from(rate) / config.bpm).round();
        if !(i64::MIN as f64..i64::MAX as f64).contains(&beat_frames) {
            return Err(invalid(format!(
                "{}: beat offset exceeds the supported source frame range",
                config.path.display()
            )));
        }
        let start_frame = config
            .offset
            .checked_add(beat_frames as i64)
            .filter(|&frame| frame < (pcm.len() / channels) as i64)
            .ok_or_else(|| {
                invalid(format!(
                    "{}: combined track offset must precede the end of the audio file and fit in a signed frame count",
                    config.path.display()
                ))
            })?;
        let section_start_bars = config
            .sections
            .iter()
            .scan(0_u64, |bar, section| {
                let start = *bar;
                *bar = bar.saturating_add(u64::from(section.bars));
                Some(start)
            })
            .collect();
        Ok(Self {
            config,
            rate,
            channels,
            start_frame,
            section_start_bars,
            section_count_ins: Vec::new(),
            pcm,
        })
    }

    fn section_start_frame(&self, index: usize, meter: Meter) -> Option<i64> {
        let bar = *self.section_start_bars.get(index)?;
        let frames_per_bar =
            click_interval(self.config.bpm, self.rate) * meter.eighth_notes_per_bar() as f64;
        let frame = i128::from(self.start_frame) + (bar as f64 * frames_per_bar).round() as i128;
        i64::try_from(frame)
            .ok()
            .filter(|&frame| frame < (self.pcm.len() / self.channels) as i64)
    }

    fn frame(&self, index: usize) -> [f32; 2] {
        let i = index * self.channels;
        [self.pcm[i], self.pcm[i + self.channels - 1]]
    }

    fn sample_at(&self, position: TrackPosition, denominator: u64) -> Option<[f32; 2]> {
        let frame = usize::try_from(position.frame).ok()?;
        let end = self.pcm.len() / self.channels;
        if frame >= end {
            return None;
        }
        let first = self.frame(frame);
        if position.fraction == 0 {
            return Some(first);
        }
        let second = self.frame((frame + 1).min(end - 1));
        let fraction = position.fraction as f32 / denominator as f32;
        Some(std::array::from_fn(|channel| {
            first[channel] + (second[channel] - first[channel]) * fraction
        }))
    }
}

fn validate_config(config: &TrackConfig) -> io::Result<()> {
    if config.id.trim().is_empty() {
        return Err(invalid("track ID must be nonempty"));
    }
    validate_bpm(config.bpm, None)?;
    for section in &config.sections {
        if section.name.trim().is_empty() || section.bars == 0 {
            return Err(invalid(format!(
                "track {}: sections require a name and at least one bar",
                config.id
            )));
        }
    }
    Ok(())
}

pub struct TrackPlayer {
    bank: Option<TrackBank>,
    additions: Option<Box<TrackBankAddition>>,
    track_count: usize,
    position_denominator: u64,
    key: Option<MusicalKey>,
    stretch: stretch::TrackStretch,
    crossfade_frames: usize,
    history: VecDeque<[f32; 2]>,
    cursor: Option<TrackCursor>,
    last_track: TrackId,
}

#[derive(Clone)]
struct TrackCursor {
    id: TrackId,
    section_count_in_before_start: bool,
    loop_count_in_on_final_bar: bool,
    position: TrackPosition,
    playback_rate: f64,
    source_step: u64,
    semitones: i8,
    crossfade: Option<usize>,
    lead_in_pending: bool,
    lead_in_bars_to_wait: u64,
    deferred_count_in: Option<CountIn>,
    initial_count_in_complete: bool,
    next_section: usize,
    next_section_looping: Option<bool>,
    jump_next: Option<usize>,
    section: Option<SectionCursor>,
}

#[derive(Clone, Copy)]
struct TrackPosition {
    frame: i64,
    fraction: u64,
}

impl TrackPosition {
    fn advance(&mut self, step: u64, denominator: u64) {
        self.fraction += step;
        self.frame += (self.fraction / denominator) as i64;
        self.fraction %= denominator;
    }

    fn shifted(self, frames: i64, step: u64, denominator: u64) -> Self {
        let fraction = i128::from(self.fraction) + i128::from(frames) * i128::from(step);
        let rate = i128::from(denominator);
        let frame = i128::from(self.frame) + fraction.div_euclid(rate);
        Self {
            frame: frame.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
            fraction: fraction.rem_euclid(rate) as u64,
        }
    }
}

#[derive(Clone)]
struct SectionCursor {
    start: TrackPosition,
    bars_remaining: u32,
    looping: bool,
    next_section_count_in: bool,
}

impl TrackCursor {
    fn seek_to_section(&mut self, position: TrackPosition) {
        self.crossfade = Some(0);
        self.position = position;
    }

    fn start_section(&mut self, bars: u32, looping: bool) {
        self.next_section += 1;
        self.section = Some(SectionCursor {
            start: self.position,
            bars_remaining: bars - 1,
            looping,
            next_section_count_in: false,
        });
    }
}

impl TrackPlayer {
    pub fn new(bank: TrackBank, rate: u32, cue_matcher: Option<&super::cue::CueMatcher>) -> Self {
        Self::with_bank(Some(bank), rate, cue_matcher)
    }

    pub fn empty(rate: u32) -> Self {
        Self::with_bank(None, rate, None)
    }

    fn with_bank(
        mut bank: Option<TrackBank>,
        rate: u32,
        cue_matcher: Option<&super::cue::CueMatcher>,
    ) -> Self {
        if let Some(bank) = &mut bank {
            prepare_section_count_ins(bank, cue_matcher);
        }
        let track_count = bank.as_ref().map_or(0, TrackBank::len);
        let crossfade_frames = (u64::from(rate) * TRACK_CROSSFADE_MS / 1_000).max(2) as usize;
        Self {
            bank,
            additions: None,
            track_count,
            position_denominator: u64::from(rate) * SOURCE_FRAME_SCALE,
            key: None,
            stretch: stretch::TrackStretch::new(rate),
            crossfade_frames,
            history: VecDeque::with_capacity(crossfade_frames * 2),
            cursor: None,
            last_track: TrackId(0),
        }
    }

    pub fn append(&mut self, mut addition: Box<TrackBankAddition>) -> io::Result<Vec<TrackId>> {
        for config in addition.bank.configs() {
            if (0..self.track_count).any(|index| {
                track_in_banks(self.bank.as_ref(), &self.additions, TrackId(index as u32))
                    .config
                    .id
                    == config.id
            }) {
                return Err(invalid(format!("duplicate track ID {}", config.id)));
            }
        }
        let total = self
            .track_count
            .checked_add(addition.bank.len())
            .filter(|&count| count > 0 && u32::try_from(count - 1).is_ok())
            .ok_or_else(|| invalid("too many tracks"))?;
        addition.offset = self.track_count;
        let id_offset = u32::try_from(self.track_count).map_err(|_| invalid("too many tracks"))?;
        for id in &mut addition.ids {
            id.0 =
                id.0.checked_add(id_offset)
                    .ok_or_else(|| invalid("too many tracks"))?;
        }
        self.track_count = total;
        addition.next = self.additions.take();
        let ids = std::mem::take(&mut addition.ids);
        self.additions = Some(addition);
        Ok(ids)
    }

    pub fn len(&self) -> usize {
        self.track_count
    }

    pub fn playback_status(&self) -> Option<TrackPlaybackStatus> {
        let cursor = self.cursor.as_ref()?;
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        let section = cursor.section.as_ref().map(|section| {
            let index = cursor.next_section - 1;
            TrackSectionPosition {
                index,
                bar: track.config.sections[index].bars - section.bars_remaining,
                looping: section.looping,
            }
        });
        let phase = if cursor.position.frame >= (track.pcm.len() / track.channels) as i64 {
            TrackPhase::Finished
        } else if section.is_some() {
            TrackPhase::Section
        } else if cursor.lead_in_pending || cursor.initial_count_in_complete {
            TrackPhase::CountIn
        } else {
            TrackPhase::Tail
        };
        Some(TrackPlaybackStatus {
            id: cursor.id,
            key: self.key.unwrap_or(track.config.key),
            phase,
            section,
        })
    }

    pub fn set_key(&mut self, key: Option<MusicalKey>) {
        if self.key == key {
            return;
        }
        self.key = key;
        if let Some(cursor) = &mut self.cursor {
            let semitones = track_semitones(
                key,
                track_in_banks(self.bank.as_ref(), &self.additions, cursor.id)
                    .config
                    .key,
            );
            if cursor.semitones != semitones {
                cursor.semitones = semitones;
                if !self.history.is_empty() {
                    cursor.crossfade = Some(0);
                }
                self.stretch.invalidate();
            }
        }
    }

    pub fn set_bpm(&mut self, bpm: f64) {
        let Some(cursor) = &mut self.cursor else {
            return;
        };
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        let playback_rate = bpm / track.config.bpm;
        if cursor.playback_rate != playback_rate {
            cursor.playback_rate = playback_rate;
            cursor.source_step = source_step(track.rate, playback_rate);
            if !self.history.is_empty() {
                cursor.crossfade = Some(0);
            }
            self.stretch.invalidate();
        }
    }

    pub fn select(
        &mut self,
        id: Option<TrackId>,
        bpm: f64,
        meter: Meter,
        manual_count_in: &mut Option<CountIn>,
        guide_enabled: bool,
    ) {
        self.stretch.invalidate();
        self.history.clear();
        self.cursor = id.map(|id| {
            self.last_track = id;
            let (count_in_timing, loop_count_in_on_final_bar) =
                track_count_in_settings(self.bank.as_ref(), &self.additions, id);
            let track = track_in_banks(self.bank.as_ref(), &self.additions, id);
            let playback_rate = bpm / track.config.bpm;
            let generated = count_in_timing == SectionCountInTiming::BeforeStart;
            let lead_in_pending = manual_count_in.is_some()
                || !track.config.sections.is_empty()
                || (generated && guide_enabled);
            let bar_frames =
                click_interval(track.config.bpm, track.rate) * meter.eighth_notes_per_bar() as f64;
            let lead_in_bars = if lead_in_pending && generated {
                (track.start_frame as f64 / bar_frames).ceil().max(1.0) as u64
            } else if lead_in_pending && count_in_timing == SectionCountInTiming::AtStart {
                1
            } else {
                0
            };
            let lead_in_frames = (lead_in_bars as f64 * bar_frames).round() as i128;
            let start_frame = if generated && !lead_in_pending {
                track.start_frame.min(0)
            } else {
                i128::from(track.start_frame)
                    .saturating_sub(lead_in_frames)
                    .max(i128::from(i64::MIN)) as i64
            };
            let lead_in_bars_to_wait = lead_in_bars.saturating_sub(1);
            TrackCursor {
                id,
                section_count_in_before_start: count_in_timing != SectionCountInTiming::AtStart,
                loop_count_in_on_final_bar,
                position: TrackPosition {
                    frame: start_frame,
                    fraction: 0,
                },
                playback_rate,
                source_step: source_step(track.rate, playback_rate),
                semitones: track_semitones(self.key, track.config.key),
                crossfade: None,
                lead_in_pending,
                lead_in_bars_to_wait,
                deferred_count_in: if lead_in_bars_to_wait > 0 {
                    manual_count_in.take()
                } else {
                    None
                },
                initial_count_in_complete: false,
                next_section: 0,
                next_section_looping: None,
                jump_next: None,
                section: None,
            }
        });
    }

    pub fn toggle_selection(&self, selection: Option<Option<TrackId>>) -> Option<TrackId> {
        let playing = selection.unwrap_or_else(|| {
            self.playback_status()
                .filter(|status| status.phase != TrackPhase::Finished)
                .map(|status| status.id)
        });
        if playing.is_some() {
            None
        } else {
            Some(self.last_track)
        }
    }

    pub fn section_frame(
        &self,
        selection: Option<Option<TrackId>>,
        index: usize,
        meter: Meter,
    ) -> Result<i64, SectionJumpError> {
        let id = selection
            .unwrap_or_else(|| self.cursor.as_ref().map(|cursor| cursor.id))
            .ok_or(SectionJumpError::NoTrack)?;
        let track = track_in_banks(self.bank.as_ref(), &self.additions, id);
        if index >= track.config.sections.len() {
            return Err(SectionJumpError::UnknownSection);
        }
        let frame = track
            .section_start_frame(index, meter)
            .ok_or(SectionJumpError::UnplayableSection)?;
        if track_count_in_settings(self.bank.as_ref(), &self.additions, id).0
            == SectionCountInTiming::InRecording
        {
            let lead_in = (click_interval(track.config.bpm, track.rate)
                * meter.eighth_notes_per_bar() as f64)
                .round() as i128;
            i64::try_from(i128::from(frame) + lead_in)
                .ok()
                .filter(|&frame| frame < (track.pcm.len() / track.channels) as i64)
                .ok_or(SectionJumpError::UnplayableSection)
        } else {
            Ok(frame)
        }
    }

    pub fn jump_to_section(&mut self, index: usize, frame: i64, looping: bool) -> CountIn {
        let cursor = self
            .cursor
            .as_mut()
            .expect("section jump requires a selected track");
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        cursor.seek_to_section(TrackPosition { frame, fraction: 0 });
        self.stretch.invalidate();
        cursor.lead_in_pending = false;
        cursor.lead_in_bars_to_wait = 0;
        cursor.deferred_count_in = None;
        cursor.initial_count_in_complete = false;
        cursor.next_section = index;
        cursor.next_section_looping = None;
        cursor.jump_next = None;
        cursor.start_section(track.config.sections[index].bars, looping);
        track.section_count_ins[index]
    }

    pub fn schedule_jump_next(&mut self, index: usize) {
        if let Some(cursor) = &mut self.cursor {
            cursor.jump_next = Some(index);
        }
    }

    pub fn count_in_at_downbeat(
        &mut self,
        section_loop: Option<bool>,
        meter: Meter,
    ) -> (Option<CountIn>, Option<SamplerEvent>) {
        let Some(cursor) = self.cursor.as_mut() else {
            return (None, None);
        };
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        let section_count_in_before_start = cursor.section_count_in_before_start;
        let loop_count_in_on_final_bar = cursor.loop_count_in_on_final_bar;
        if cursor.lead_in_pending {
            if section_loop.is_some() && !track.config.sections.is_empty() {
                cursor.next_section_looping = section_loop;
            }
            if cursor.lead_in_bars_to_wait > 0 {
                cursor.lead_in_bars_to_wait -= 1;
                return (None, None);
            }
            cursor.lead_in_pending = false;
            cursor.initial_count_in_complete = true;
            let count_in = opening_count_in(cursor, track);
            cursor.deferred_count_in = None;
            return (count_in, None);
        }
        let initial_count_in_complete = std::mem::take(&mut cursor.initial_count_in_complete);
        let mut section_jump_event = None;
        let completed = if let Some(current) = &mut cursor.section {
            let has_next_section = cursor.next_section < track.config.sections.len();
            let next_section_count_in = current.next_section_count_in
                || (section_count_in_before_start
                    && !current.looping
                    && current.bars_remaining == 1
                    && has_next_section);
            if let Some(enabled) = section_loop {
                if next_section_count_in {
                    cursor.next_section_looping = Some(enabled);
                } else {
                    current.looping = enabled;
                }
            }
            if current.bars_remaining > 0 {
                current.bars_remaining -= 1;
                current.next_section_count_in = section_count_in_before_start
                    && !current.looping
                    && current.bars_remaining == 0
                    && has_next_section;
                return (final_bar_count_in(cursor, track), None);
            }
            if current.looping {
                let index = cursor.next_section - 1;
                let start = current.start;
                current.bars_remaining = track.config.sections[index].bars - 1;
                cursor.seek_to_section(start);
                self.stretch.invalidate();
                let count_in = if loop_count_in_on_final_bar {
                    final_bar_count_in(cursor, track)
                } else {
                    Some(track.section_count_ins[index])
                };
                return (count_in, None);
            }
            true
        } else {
            false
        };

        if completed {
            cursor.section = None;
            if let Some(index) = cursor.jump_next.take() {
                let destination = if index >= track.config.sections.len() {
                    Err(SectionJumpError::UnknownSection)
                } else {
                    track
                        .section_start_frame(index, meter)
                        .ok_or(SectionJumpError::UnplayableSection)
                };
                match destination {
                    Ok(frame) => {
                        cursor.seek_to_section(TrackPosition { frame, fraction: 0 });
                        self.stretch.invalidate();
                        cursor.lead_in_pending = false;
                        cursor.next_section = index;
                        cursor.next_section_looping = None;
                        cursor.start_section(track.config.sections[index].bars, false);
                        return (
                            (!section_count_in_before_start)
                                .then_some(track.section_count_ins[index]),
                            Some(SamplerEvent::SectionJumped { index }),
                        );
                    }
                    Err(reason) => {
                        section_jump_event =
                            Some(SamplerEvent::SectionJumpSkipped { index, reason });
                    }
                }
            }
        }

        cursor.section = None;
        if cursor.position.frame >= (track.pcm.len() / track.channels) as i64 {
            return (None, section_jump_event);
        }
        let index = cursor.next_section;
        let Some(section) = track.config.sections.get(index) else {
            return (None, section_jump_event);
        };
        let looping = cursor
            .next_section_looping
            .take()
            .or_else(|| (!completed).then_some(section_loop).flatten())
            .unwrap_or(false);
        cursor.start_section(section.bars, looping);
        let count_in = if initial_count_in_complete && index == 0 && !section_count_in_before_start
        {
            None
        } else if section_count_in_before_start {
            final_bar_count_in(cursor, track)
        } else {
            Some(track.section_count_ins[index])
        };
        (count_in, section_jump_event)
    }

    pub fn next_count_in(&self, section_loop: Option<bool>) -> Option<CountIn> {
        let mut cursor = self.cursor.as_ref()?.clone();
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        peek_count_in_at_downbeat(&mut cursor, track, section_loop)
    }

    pub fn next_frame(&mut self) -> Option<[f32; 2]> {
        let cursor = self.cursor.as_mut()?;
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        let end = track.pcm.len() / track.channels;
        let position = &mut cursor.position;
        if position.frame >= end as i64 {
            self.history.clear();
            cursor.crossfade = None;
            return None;
        }
        let incoming = if position.frame < 0 {
            None
        } else if cursor.semitones == 0 && cursor.playback_rate == 1.0 {
            track.sample_at(*position, self.position_denominator)
        } else {
            Some(self.stretch.next(
                track,
                *position,
                self.position_denominator,
                cursor.semitones,
                cursor.playback_rate,
            ))
        };
        position.advance(cursor.source_step, self.position_denominator);
        let output = if let Some(elapsed) = cursor.crossfade {
            let outgoing = self.history.iter().rev().nth(elapsed * 2).copied();
            cursor.crossfade = (elapsed + 1 < self.crossfade_frames).then_some(elapsed + 1);
            let progress = elapsed as f32 / (self.crossfade_frames - 1) as f32;
            let weight = progress * progress * (3.0 - 2.0 * progress);
            if incoming.is_some() || outgoing.is_some() {
                let outgoing = outgoing.unwrap_or_default();
                let incoming = incoming.unwrap_or_default();
                Some(std::array::from_fn(|channel| {
                    outgoing[channel] * (1.0 - weight) + incoming[channel] * weight
                }))
            } else {
                None
            }
        } else {
            incoming
        };
        if let Some(frame) = output {
            if self.history.len() == self.crossfade_frames * 2 {
                self.history.pop_front();
            }
            self.history.push_back(frame);
        } else {
            self.history.clear();
        }
        output
    }
}

fn track_in_banks<'a>(
    bank: Option<&'a TrackBank>,
    additions: &'a Option<Box<TrackBankAddition>>,
    id: TrackId,
) -> &'a Track {
    let index = id.0 as usize;
    if let Some(track) = bank.and_then(|bank| bank.tracks.get(index)) {
        return track;
    }
    let mut addition = additions.as_deref();
    while let Some(current) = addition {
        if let Some(track) = index
            .checked_sub(current.offset)
            .and_then(|local| current.bank.tracks.get(local))
        {
            return track;
        }
        addition = current.next.as_deref();
    }
    unreachable!("track ID must be validated before selection")
}

fn track_count_in_settings(
    bank: Option<&TrackBank>,
    additions: &Option<Box<TrackBankAddition>>,
    id: TrackId,
) -> (SectionCountInTiming, bool) {
    let index = id.0 as usize;
    if let Some(bank) = bank {
        if index < bank.tracks.len() {
            return (
                bank.section_count_in_timing,
                bank.loop_count_in_on_final_bar,
            );
        }
    }
    let mut addition = additions.as_deref();
    while let Some(current) = addition {
        if index
            .checked_sub(current.offset)
            .is_some_and(|local| local < current.bank.tracks.len())
        {
            return (
                current.bank.section_count_in_timing,
                current.bank.loop_count_in_on_final_bar,
            );
        }
        addition = current.next.as_deref();
    }
    unreachable!("track ID must be validated before selection")
}

fn final_bar_count_in(cursor: &TrackCursor, track: &Track) -> Option<CountIn> {
    let current = cursor.section.as_ref()?;
    if current.bars_remaining != 0 {
        return None;
    }
    if current.looping {
        return cursor
            .loop_count_in_on_final_bar
            .then(|| track.section_count_ins[cursor.next_section - 1]);
    }
    if cursor.section_count_in_before_start {
        if let Some(count_in) = cursor
            .jump_next
            .and_then(|index| track.section_count_ins.get(index).copied())
        {
            return Some(count_in);
        }
        return track.section_count_ins.get(cursor.next_section).copied();
    }
    None
}

fn opening_count_in(cursor: &TrackCursor, track: &Track) -> Option<CountIn> {
    cursor
        .deferred_count_in
        .or_else(|| track.section_count_ins.first().copied())
        .or(cursor
            .section_count_in_before_start
            .then_some(CountIn::Plain))
}

fn peek_count_in_at_downbeat(
    cursor: &mut TrackCursor,
    track: &Track,
    section_loop: Option<bool>,
) -> Option<CountIn> {
    if cursor.lead_in_pending {
        return (cursor.lead_in_bars_to_wait == 0)
            .then(|| opening_count_in(cursor, track))
            .flatten();
    }

    let section_count_in_before_start = cursor.section_count_in_before_start;
    let loop_count_in_on_final_bar = cursor.loop_count_in_on_final_bar;
    let mut completed = false;
    if let Some(current) = &mut cursor.section {
        let has_next_section = cursor.next_section < track.config.sections.len();
        let next_section_count_in = current.next_section_count_in
            || (section_count_in_before_start
                && !current.looping
                && current.bars_remaining == 1
                && has_next_section);
        if let Some(enabled) = section_loop {
            if next_section_count_in {
                cursor.next_section_looping = Some(enabled);
            } else {
                current.looping = enabled;
            }
        }
        if current.bars_remaining > 0 {
            current.bars_remaining -= 1;
            current.next_section_count_in = section_count_in_before_start
                && !current.looping
                && current.bars_remaining == 0
                && has_next_section;
            return final_bar_count_in(cursor, track);
        }
        if current.looping {
            let index = cursor.next_section - 1;
            current.bars_remaining = track.config.sections[index].bars - 1;
            return if loop_count_in_on_final_bar {
                final_bar_count_in(cursor, track)
            } else {
                Some(track.section_count_ins[index])
            };
        }
        completed = true;
    }

    if completed {
        cursor.section = None;
        if let Some(index) = cursor.jump_next.take() {
            let section = track.config.sections.get(index)?;
            cursor.next_section = index;
            cursor.next_section_looping = None;
            cursor.start_section(section.bars, false);
            return (!section_count_in_before_start).then_some(track.section_count_ins[index]);
        }
    }

    if cursor.position.frame >= (track.pcm.len() / track.channels) as i64 {
        return None;
    }
    let index = cursor.next_section;
    let section = track.config.sections.get(index)?;
    let looping = cursor.next_section_looping.take().unwrap_or(false);
    cursor.start_section(section.bars, looping);
    let initial_count_in_complete = cursor.initial_count_in_complete;
    cursor.initial_count_in_complete = false;
    if initial_count_in_complete && index == 0 && !section_count_in_before_start {
        None
    } else if section_count_in_before_start {
        final_bar_count_in(cursor, track)
    } else {
        Some(track.section_count_ins[index])
    }
}

fn prepare_section_count_ins(bank: &mut TrackBank, cue_matcher: Option<&super::cue::CueMatcher>) {
    prepare_section_count_ins_from(bank, 0, cue_matcher);
}

fn prepare_section_count_ins_from(
    bank: &mut TrackBank,
    start: usize,
    cue_matcher: Option<&super::cue::CueMatcher>,
) {
    for track in bank.tracks.iter_mut().skip(start) {
        track.section_count_ins = track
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
}

fn source_step(rate: u32, playback_rate: f64) -> u64 {
    ((u64::from(rate) * SOURCE_FRAME_SCALE) as f64 * playback_rate).round() as u64
}

fn track_semitones(key: Option<MusicalKey>, original: MusicalKey) -> i8 {
    key.map_or(0, |key| {
        (key.semitones_from(original) + 6).rem_euclid(12) - 6
    })
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
