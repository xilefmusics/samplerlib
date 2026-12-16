use super::control::{click_interval, validate_bpm, CountIn};
use super::{
    Meter, MusicalKey, SamplerEvent, SectionJumpError, TrackPhase, TrackPlaybackStatus,
    TrackSectionPosition,
};
use crate::sample::Sample;
#[cfg(test)]
use crate::sample::{decode_mp3, decode_wave};
#[cfg(test)]
use std::collections::HashMap;
use std::collections::VecDeque;
use std::f32::consts::FRAC_PI_2;
#[cfg(test)]
use std::fs;
use std::io;
#[cfg(test)]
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
    pub bpm: f64,
    pub key: MusicalKey,
    pub offset_frames_till_first_beat: i64,
    pub offset_beats_till_first_bar: i64,
    pub sections: Vec<TrackSection>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackSection {
    pub name: String,
    pub bars: u32,
}

impl TrackConfig {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            bpm: 120.0,
            key: MusicalKey::A,
            offset_frames_till_first_beat: 0,
            offset_beats_till_first_bar: 0,
            sections: Vec::new(),
        }
    }

    pub fn with_bpm(mut self, bpm: f64) -> Self {
        self.bpm = bpm;
        self
    }

    pub fn with_key(mut self, key: MusicalKey) -> Self {
        self.key = key;
        self
    }

    pub fn with_offset(
        mut self,
        offset_frames_till_first_beat: i64,
        offset_beats_till_first_bar: i64,
    ) -> Self {
        self.offset_frames_till_first_beat = offset_frames_till_first_beat;
        self.offset_beats_till_first_bar = offset_beats_till_first_bar;
        self
    }

    pub fn with_sections(mut self, sections: impl IntoIterator<Item = TrackSection>) -> Self {
        self.sections = sections.into_iter().collect();
        self
    }
}

pub(super) struct TrackBank {
    tracks: Vec<Track>,
    #[cfg(test)]
    ids: HashMap<String, TrackId>,
}

pub(super) struct TrackBankAddition {
    bank: TrackBank,
    offset: usize,
    next: Option<Box<TrackBankAddition>>,
    ids: Vec<TrackId>,
}

impl TrackBankAddition {
    pub(super) fn new(
        mut bank: TrackBank,
        cue_matcher: Option<&super::cue::CueMatcher>,
    ) -> Box<Self> {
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
    pcm: Option<Vec<f32>>,
}

impl TrackBank {
    #[cfg(test)]
    pub(super) fn from_test_files(
        configs: impl IntoIterator<Item = tests::TestTrackConfig>,
    ) -> io::Result<Self> {
        let mut tracks = Vec::new();
        let mut ids = HashMap::new();
        for file_config in configs {
            validate_config(&file_config.config)?;
            let id = u32::try_from(tracks.len()).map_err(|_| invalid("too many tracks"))?;
            if ids
                .insert(file_config.config.id.clone(), TrackId(id))
                .is_some()
            {
                return Err(invalid(format!(
                    "duplicate track ID {}",
                    file_config.config.id
                )));
            }
            tracks.push(Track::load(file_config)?);
        }
        if tracks.is_empty() {
            return Err(invalid("at least one track must be configured"));
        }
        Ok(Self { tracks, ids })
    }

    pub(super) fn from_track(
        config: TrackConfig,
        sample: Option<Sample>,
        sample_rate: u32,
    ) -> io::Result<Self> {
        validate_config(&config)?;
        #[cfg(test)]
        let id = config.id.clone();
        let track = match sample {
            Some(sample) => Track::from_sample(config, sample)?,
            None => {
                if config.sections.is_empty() {
                    return Err(invalid(
                        "a track without audio must contain at least one section",
                    ));
                }
                Track::without_audio(config, sample_rate)?
            }
        };
        Ok(Self {
            tracks: vec![track],
            #[cfg(test)]
            ids: HashMap::from([(id, TrackId(0))]),
        })
    }

    #[cfg(test)]
    pub fn id(&self, id: &str) -> Option<TrackId> {
        self.ids.get(id).copied()
    }

    pub fn configs(&self) -> impl ExactSizeIterator<Item = &TrackConfig> {
        self.tracks.iter().map(|track| &track.config)
    }

    #[cfg(test)]
    pub fn sections(&self, id: TrackId) -> Option<&[TrackSection]> {
        self.tracks
            .get(id.0 as usize)
            .map(|track| track.config.sections.as_slice())
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }
}

impl Track {
    #[cfg(test)]
    fn load(file_config: tests::TestTrackConfig) -> io::Result<Self> {
        let tests::TestTrackConfig { config, path } = file_config;
        let mp3 = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"));
        let (rate, channels, pcm) = fs::read(&path)
            .and_then(|bytes| {
                if mp3 {
                    decode_mp3(bytes)
                } else {
                    decode_wave(&bytes)
                }
            })
            .map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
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
                "track {}: audio must be mono or stereo",
                config.id
            )));
        }
        let channels = usize::from(channels);
        let beat_frames = (config.offset_beats_till_first_bar as f64 * 60.0 * f64::from(rate)
            / config.bpm)
            .round();
        if !(i64::MIN as f64..i64::MAX as f64).contains(&beat_frames) {
            return Err(invalid(format!(
                "track {}: beat offset exceeds the supported source frame range",
                config.id
            )));
        }
        let start_frame = config
            .offset_frames_till_first_beat
            .checked_add(beat_frames as i64)
            .filter(|&frame| frame < (pcm.len() / channels) as i64)
            .ok_or_else(|| {
                invalid(format!(
                    "track {}: combined offset must precede the end of the audio and fit in a signed frame count",
                    config.id
                ))
            })?;
        let section_start_bars = section_start_bars(&config);
        Ok(Self {
            config,
            rate,
            channels,
            start_frame,
            section_start_bars,
            section_count_ins: Vec::new(),
            pcm: Some(pcm),
        })
    }

    fn without_audio(config: TrackConfig, rate: u32) -> io::Result<Self> {
        if rate == 0 {
            return Err(invalid("track sample rate must be nonzero"));
        }
        let section_start_bars = section_start_bars(&config);
        Ok(Self {
            config,
            rate,
            channels: 2,
            start_frame: 0,
            section_start_bars,
            section_count_ins: Vec::new(),
            pcm: None,
        })
    }

    fn section_start_frame(&self, index: usize, meter: Meter) -> Option<i64> {
        let bar = *self.section_start_bars.get(index)?;
        let frames_per_bar =
            click_interval(self.config.bpm, self.rate) * meter.eighth_notes_per_bar() as f64;
        let frame = i128::from(self.start_frame) + (bar as f64 * frames_per_bar).round() as i128;
        i64::try_from(frame).ok()
    }

    fn frame(&self, index: usize) -> [f32; 2] {
        let i = index * self.channels;
        let pcm = self
            .pcm
            .as_ref()
            .expect("audio frame requires track samples");
        [pcm[i], pcm[i + self.channels - 1]]
    }

    fn sample_at(&self, position: TrackPosition, denominator: u64) -> Option<[f32; 2]> {
        let pcm = self.pcm.as_ref()?;
        let frame = usize::try_from(position.frame).ok()?;
        let end = pcm.len() / self.channels;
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

fn section_start_bars(config: &TrackConfig) -> Vec<u64> {
    config
        .sections
        .iter()
        .scan(0_u64, |bar, section| {
            let start = *bar;
            *bar = bar.saturating_add(u64::from(section.bars));
            Some(start)
        })
        .collect()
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
    sample_rate: u32,
    position_denominator: u64,
    key: Option<MusicalKey>,
    stretch: stretch::TrackStretch,
    transition_stretch: stretch::TrackStretch,
    crossfade_frames: usize,
    history: VecDeque<[f32; 2]>,
    cursor: Option<TrackCursor>,
    section_crossfade: Option<SectionCrossfade>,
    last_track: TrackId,
}

#[derive(Clone)]
struct TrackCursor {
    id: TrackId,
    position: TrackPosition,
    playback_rate: f64,
    source_step: u64,
    semitones: i8,
    crossfade: Option<usize>,
    lead_in_pending: bool,
    lead_in_bars_to_wait: u64,
    deferred_count_in: Option<CountIn>,
    manual_count_in_pending: bool,
    initial_count_in_complete: bool,
    next_section: usize,
    next_section_looping: Option<bool>,
    jump_next: Option<usize>,
    section: Option<SectionCursor>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct TrackPosition {
    frame: i64,
    fraction: u64,
}

struct SectionCrossfade {
    position: TrackPosition,
    elapsed: usize,
    frames: usize,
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
        if self.position != position {
            self.crossfade = Some(0);
        }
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
            sample_rate: rate,
            position_denominator: u64::from(rate) * SOURCE_FRAME_SCALE,
            key: None,
            stretch: stretch::TrackStretch::new(rate),
            transition_stretch: stretch::TrackStretch::new(rate),
            crossfade_frames,
            history: VecDeque::with_capacity(crossfade_frames * 2),
            cursor: None,
            section_crossfade: None,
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

    pub fn refresh_cues(&mut self, cue_matcher: Option<&super::cue::CueMatcher>) {
        if let Some(bank) = &mut self.bank {
            prepare_section_count_ins(bank, cue_matcher);
        }
        let mut addition = self.additions.as_deref_mut();
        while let Some(current) = addition {
            prepare_section_count_ins(&mut current.bank, cue_matcher);
            addition = current.next.as_deref_mut();
        }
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
        let phase = if section.is_some() {
            TrackPhase::Section
        } else if track
            .pcm
            .as_ref()
            .is_some_and(|pcm| cursor.position.frame >= (pcm.len() / track.channels) as i64)
        {
            TrackPhase::Finished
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
        let section_crossfade = self.section_crossfade.is_some();
        if let Some(cursor) = &mut self.cursor {
            let semitones = track_semitones(
                key,
                track_in_banks(self.bank.as_ref(), &self.additions, cursor.id)
                    .config
                    .key,
            );
            if cursor.semitones != semitones {
                cursor.semitones = semitones;
                if section_crossfade {
                    cursor.crossfade = None;
                } else if !self.history.is_empty() {
                    cursor.crossfade = Some(0);
                }
                self.stretch.invalidate();
                self.transition_stretch.invalidate();
            }
        }
    }

    pub fn set_bpm(&mut self, bpm: f64) {
        let section_crossfade = self.section_crossfade.is_some();
        let Some(cursor) = &mut self.cursor else {
            return;
        };
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        let playback_rate = bpm / track.config.bpm;
        if cursor.playback_rate != playback_rate {
            cursor.playback_rate = playback_rate;
            cursor.source_step = source_step(track.rate, playback_rate);
            if section_crossfade {
                cursor.crossfade = None;
            } else if !self.history.is_empty() {
                cursor.crossfade = Some(0);
            }
            self.stretch.invalidate();
            self.transition_stretch.invalidate();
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
        self.section_crossfade = None;
        self.cursor = id.map(|id| {
            self.last_track = id;
            let track = track_in_banks(self.bank.as_ref(), &self.additions, id);
            let playback_rate = bpm / track.config.bpm;
            let lead_in_pending =
                manual_count_in.is_some() || !track.config.sections.is_empty() || guide_enabled;
            let bar_frames =
                click_interval(track.config.bpm, track.rate) * meter.eighth_notes_per_bar() as f64;
            let lead_in_bars = if lead_in_pending {
                (track.start_frame as f64 / bar_frames).ceil().max(1.0) as u64
            } else {
                0
            };
            let lead_in_frames = (lead_in_bars as f64 * bar_frames).round() as i128;
            let start_frame = if !lead_in_pending {
                track.start_frame.min(0)
            } else {
                i128::from(track.start_frame)
                    .saturating_sub(lead_in_frames)
                    .max(i128::from(i64::MIN)) as i64
            };
            let lead_in_bars_to_wait = lead_in_bars.saturating_sub(1);
            TrackCursor {
                id,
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
                manual_count_in_pending: manual_count_in.is_some(),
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
        Ok(frame)
    }

    pub fn jump_to_section(&mut self, index: usize, frame: i64, looping: bool) -> CountIn {
        self.section_crossfade = None;
        self.transition_stretch.invalidate();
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

    pub fn schedule_jump_to_section(&mut self, index: usize) {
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
            cursor.manual_count_in_pending = false;
            return (count_in, None);
        }
        cursor.initial_count_in_complete = false;
        let mut section_counted_downbeat = false;
        let mut start_crossfade = false;
        let completed = if let Some(current) = &mut cursor.section {
            let has_next_section = cursor.next_section < track.config.sections.len();
            let next_section_count_in = current.next_section_count_in
                || (!current.looping && current.bars_remaining == 1 && has_next_section);
            if let Some(enabled) = section_loop {
                if next_section_count_in {
                    cursor.next_section_looping = Some(enabled);
                } else {
                    current.looping = enabled;
                }
            }
            if current.bars_remaining > 0 {
                current.bars_remaining -= 1;
                current.next_section_count_in =
                    !current.looping && current.bars_remaining == 0 && has_next_section;
                section_counted_downbeat = true;
                start_crossfade = current.bars_remaining == 0 && !current.looping;
                false
            } else if current.looping {
                let index = cursor.next_section - 1;
                let start = current.start;
                current.bars_remaining = track.config.sections[index].bars - 1;
                cursor.seek_to_section(start);
                self.stretch.invalidate();
                return (final_bar_count_in(cursor, track), None);
            } else {
                true
            }
        } else {
            false
        };

        if section_counted_downbeat {
            let count_in = final_bar_count_in(cursor, track);
            if start_crossfade {
                if let Some(index) = section_transition_target(cursor, track) {
                    if let Some(frame) = track.section_start_frame(index, meter) {
                        let bpm = track.config.bpm * cursor.playback_rate;
                        let frames = (click_interval(bpm, self.sample_rate)
                            * meter.eighth_notes_per_bar() as f64)
                            .round()
                            .max(2.0) as usize;
                        start_section_crossfade(
                            &mut self.section_crossfade,
                            &mut self.transition_stretch,
                            cursor,
                            TrackPosition { frame, fraction: 0 },
                            frames,
                            self.position_denominator,
                        );
                    }
                }
            }
            return (count_in, None);
        }

        let mut section_jump_event = None;
        if completed {
            cursor.section = None;
            if let Some(index) = cursor.jump_next.take() {
                let destination = track
                    .config
                    .sections
                    .get(index)
                    .zip(track.section_start_frame(index, meter));
                if let Some((section, frame)) = destination {
                    let position = TrackPosition { frame, fraction: 0 };
                    let already_at_destination = cursor.position == position;
                    cursor.seek_to_section(position);
                    if !already_at_destination {
                        self.stretch.invalidate();
                    }
                    cursor.lead_in_pending = false;
                    cursor.next_section = index;
                    cursor.next_section_looping = None;
                    cursor.start_section(section.bars, false);
                    return (None, Some(SamplerEvent::SectionJumped { index }));
                }
                let reason = if index >= track.config.sections.len() {
                    SectionJumpError::UnknownSection
                } else {
                    SectionJumpError::UnplayableSection
                };
                section_jump_event = Some(SamplerEvent::SectionJumpSkipped { index, reason });
            }
        }

        cursor.section = None;
        let Some(section) = track.config.sections.get(cursor.next_section) else {
            return (None, section_jump_event);
        };
        let looping = cursor
            .next_section_looping
            .take()
            .or_else(|| (!completed).then_some(section_loop).flatten())
            .unwrap_or(false);
        cursor.start_section(section.bars, looping);
        (final_bar_count_in(cursor, track), section_jump_event)
    }

    pub fn next_count_in(&self, section_loop: Option<bool>) -> Option<CountIn> {
        let mut cursor = self.cursor.as_ref()?.clone();
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        peek_count_in_at_downbeat(&mut cursor, track, section_loop)
    }

    pub fn next_frame(&mut self) -> Option<[f32; 2]> {
        let cursor = self.cursor.as_mut()?;
        let track = track_in_banks(self.bank.as_ref(), &self.additions, cursor.id);
        let pcm = track.pcm.as_ref()?;
        let end = pcm.len() / track.channels;
        let output = if let Some(mut transition) = self.section_crossfade.take() {
            let outgoing = track_frame(
                track,
                cursor.position,
                self.position_denominator,
                cursor.semitones,
                cursor.playback_rate,
                &mut self.stretch,
                end as i64,
            );
            cursor
                .position
                .advance(cursor.source_step, self.position_denominator);
            let incoming = track_frame(
                track,
                transition.position,
                self.position_denominator,
                cursor.semitones,
                cursor.playback_rate,
                &mut self.transition_stretch,
                end as i64,
            );
            transition
                .position
                .advance(cursor.source_step, self.position_denominator);
            let progress = transition.elapsed as f32 / (transition.frames - 1) as f32;
            let (outgoing_gain, incoming_gain) =
                ((progress * FRAC_PI_2).cos(), (progress * FRAC_PI_2).sin());
            if transition.elapsed + 1 == transition.frames {
                cursor.position = transition.position;
                std::mem::swap(&mut self.stretch, &mut self.transition_stretch);
            } else {
                transition.elapsed += 1;
                self.section_crossfade = Some(transition);
            }
            if outgoing.is_some() || incoming.is_some() {
                let outgoing = outgoing.unwrap_or_default();
                let incoming = incoming.unwrap_or_default();
                Some(std::array::from_fn(|channel| {
                    outgoing[channel] * outgoing_gain + incoming[channel] * incoming_gain
                }))
            } else {
                None
            }
        } else {
            if cursor.position.frame >= end as i64 {
                self.history.clear();
                cursor.crossfade = None;
                return None;
            }
            let incoming = track_frame(
                track,
                cursor.position,
                self.position_denominator,
                cursor.semitones,
                cursor.playback_rate,
                &mut self.stretch,
                end as i64,
            );
            cursor
                .position
                .advance(cursor.source_step, self.position_denominator);
            if let Some(elapsed) = cursor.crossfade {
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
            }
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

fn section_transition_target(cursor: &TrackCursor, track: &Track) -> Option<usize> {
    let current = cursor.next_section.checked_sub(1)?;
    let target = cursor.jump_next.unwrap_or(cursor.next_section);
    (target != current && target < track.config.sections.len()).then_some(target)
}

fn start_section_crossfade(
    crossfade: &mut Option<SectionCrossfade>,
    stretch: &mut stretch::TrackStretch,
    cursor: &mut TrackCursor,
    target: TrackPosition,
    frames: usize,
    denominator: u64,
) {
    let frames = frames.min(i64::MAX as usize);
    let position = target.shifted(-(frames as i64), cursor.source_step, denominator);
    if position == cursor.position {
        return;
    }
    stretch.invalidate();
    cursor.crossfade = None;
    *crossfade = Some(SectionCrossfade {
        position,
        elapsed: 0,
        frames,
    });
}

fn track_frame(
    track: &Track,
    position: TrackPosition,
    denominator: u64,
    semitones: i8,
    playback_rate: f64,
    stretch: &mut stretch::TrackStretch,
    end: i64,
) -> Option<[f32; 2]> {
    if position.frame < 0 || position.frame >= end {
        None
    } else if semitones == 0 && playback_rate == 1.0 {
        track.sample_at(position, denominator)
    } else {
        Some(stretch.next(track, position, denominator, semitones, playback_rate))
    }
}

fn final_bar_count_in(cursor: &TrackCursor, track: &Track) -> Option<CountIn> {
    let current = cursor.section.as_ref()?;
    if current.bars_remaining != 0 {
        return None;
    }
    if current.looping {
        return Some(track.section_count_ins[cursor.next_section - 1]);
    }
    cursor
        .jump_next
        .and_then(|index| track.section_count_ins.get(index).copied())
        .or_else(|| track.section_count_ins.get(cursor.next_section).copied())
}

fn opening_count_in(cursor: &TrackCursor, track: &Track) -> Option<CountIn> {
    cursor.deferred_count_in.or_else(|| {
        (!cursor.manual_count_in_pending).then(|| {
            track
                .section_count_ins
                .first()
                .copied()
                .unwrap_or(CountIn::Plain)
        })
    })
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

    if let Some(current) = &mut cursor.section {
        let has_next_section = cursor.next_section < track.config.sections.len();
        let next_section_count_in = current.next_section_count_in
            || (!current.looping && current.bars_remaining == 1 && has_next_section);
        if let Some(enabled) = section_loop {
            if next_section_count_in {
                cursor.next_section_looping = Some(enabled);
            } else {
                current.looping = enabled;
            }
        }
        if current.bars_remaining > 0 {
            current.bars_remaining -= 1;
            current.next_section_count_in =
                !current.looping && current.bars_remaining == 0 && has_next_section;
            return final_bar_count_in(cursor, track);
        }
        if current.looping {
            let index = cursor.next_section - 1;
            current.bars_remaining = track.config.sections[index].bars - 1;
            return final_bar_count_in(cursor, track);
        }
    }

    let index = cursor.next_section;
    let section = track.config.sections.get(index)?;
    let looping = cursor.next_section_looping.take().unwrap_or(false);
    cursor.start_section(section.bars, looping);
    final_bar_count_in(cursor, track)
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
