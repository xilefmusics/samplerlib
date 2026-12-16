use super::control::{
    click_interval, shortest_click_interval, AudioControls, CountIn, PendingCountIn,
};
use super::cue::CueMatcher;
use super::pad_worker::TrackUpdate;
use super::track::TrackPlayer;
use super::track::{TrackBank, TrackBankAddition};
use super::{
    ClickMode, Controls, CueBank, CueId, Meter, SamplerEvent, SectionJumpError, StereoBuffer,
    TrackId, TrackSelection, BUFFER_FRAMES,
};
use crate::sample::Sample;
use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::{Receiver, Sender, SyncSender};

type RoutedFrame = [[f32; 2]; 3];
const BUILTIN_SAMPLE_COUNT: usize = 2;
const HISTORY_BLOCKS: usize = 64;

pub enum RendererUpdate {
    SetClickHard(Sample, SyncSender<io::Result<()>>),
    SetClickSoft(Sample, SyncSender<io::Result<()>>),
    AddCues(CueBank, SyncSender<io::Result<usize>>),
}

pub type RendererLoader = Sender<RendererUpdate>;

pub struct MultiWriterRenderer {
    renderer: Renderer,
    blocks: VecDeque<RoutedBlock>,
    first_frame: u64,
    stop_frame: Option<u64>,
    outputs: Vec<Output>,
}

struct RoutedBlock {
    writers: [usize; 3],
    frames: [RoutedFrame; BUFFER_FRAMES],
}

struct Output {
    position: OutputPosition,
    routed_until: u64,
}

#[derive(Clone, Copy)]
struct OutputPosition {
    frame: u64,
    fraction: u64,
    rate: u64,
}

impl MultiWriterRenderer {
    pub fn new(renderer: Renderer, rates: Vec<u32>) -> Self {
        Self {
            renderer,
            blocks: VecDeque::with_capacity(HISTORY_BLOCKS),
            first_frame: 0,
            stop_frame: None,
            outputs: rates
                .into_iter()
                .map(|rate| Output {
                    position: OutputPosition {
                        frame: 0,
                        fraction: 0,
                        rate: u64::from(rate),
                    },
                    routed_until: 0,
                })
                .collect(),
        }
    }

    pub fn render(&mut self, output: usize, buffer: &mut StereoBuffer, controls: &Controls) {
        buffer.fill([0.0; 2]);
        self.renderer.apply_track_updates(controls);
        if !controls.is_playing() {
            return;
        }

        let mut position = self.outputs[output].position;
        if position.frame < self.first_frame {
            position.frame = self.first_frame;
            position.fraction = 0;
        }
        for sample in buffer {
            let last_frame = position.frame + u64::from(position.fraction != 0);
            self.render_through(last_frame, controls);
            if self.stop_frame.is_some_and(|stop| position.frame >= stop) {
                break;
            }
            let first = self.sample(position.frame, output);
            *sample = if position.fraction == 0 {
                first
            } else {
                let next = self.sample(last_frame, output);
                let fraction = position.fraction as f32 / position.rate as f32;
                std::array::from_fn(|channel| {
                    first[channel] + (next[channel] - first[channel]) * fraction
                })
            };
            position.fraction += u64::from(self.renderer.sample_rate);
            position.frame += position.fraction / position.rate;
            position.fraction %= position.rate;
        }
        self.outputs[output].position = position;
        if self.stop_frame.is_some()
            && self
                .outputs
                .iter()
                .all(|output| output.position.frame >= output.routed_until)
        {
            controls.stop();
        }
    }

    fn render_through(&mut self, frame: u64, controls: &Controls) {
        let mut next_frame = self.first_frame + (self.blocks.len() * BUFFER_FRAMES) as u64;
        while frame >= next_frame && self.stop_frame.is_none() {
            let writers = controls
                .audio()
                .expect("renderer requires audio controls")
                .writers();
            let [click, guide, track] = writers;
            let mut frames = [[[0.0; 2]; 3]; BUFFER_FRAMES];
            let written = self.renderer.render(controls, |index, samples| {
                frames[index] = samples;
            });
            let end = next_frame + written.frames as u64;
            if written.track_end > 0 {
                self.outputs[track].routed_until = next_frame + written.track_end as u64;
            }
            if written.frames > 0 {
                self.outputs[click].routed_until = end;
                self.outputs[guide].routed_until = end;
            }
            if written.frames < BUFFER_FRAMES {
                self.stop_frame = Some(end);
            }
            if self.blocks.len() == HISTORY_BLOCKS {
                self.blocks.pop_front();
                self.first_frame += BUFFER_FRAMES as u64;
            }
            self.blocks.push_back(RoutedBlock { writers, frames });
            next_frame += BUFFER_FRAMES as u64;
        }
    }

    fn sample(&self, frame: u64, output: usize) -> [f32; 2] {
        let offset = (frame - self.first_frame) as usize;
        let block = &self.blocks[offset / BUFFER_FRAMES];
        let mut mixed = [0.0; 2];
        for (writer, frame) in block
            .writers
            .into_iter()
            .zip(block.frames[offset % BUFFER_FRAMES])
        {
            if writer == output {
                mixed[0] += frame[0];
                mixed[1] += frame[1];
            }
        }
        mixed
    }
}

pub struct Renderer {
    samples: Vec<Vec<[f32; 2]>>,
    cues: Vec<PreparedCue>,
    count_in_cues: [Option<CueId>; 6],
    sample_rate: u32,
    step: usize,
    started: bool,
    count_in: Option<(Meter, CountIn)>,
    early_cue: Option<EarlyCue>,
    frames_until_click: f64,
    voices: Vec<Voice>,
    track: Option<TrackPlayer>,
    section: Option<(TrackId, usize)>,
    cue_matcher: Option<CueMatcher>,
    track_updates: Option<Receiver<TrackUpdate>>,
    renderer_updates: Option<Receiver<RendererUpdate>>,
}

pub struct RenderedSpan {
    pub frames: usize,
    pub track_end: usize,
}

struct Voice {
    sample: usize,
    frame: usize,
    early: bool,
}

struct EarlyCue {
    cue: CueId,
    frames_until_start: f64,
    started: bool,
}

struct PreparedCue {
    samples: Vec<f32>,
    anchor_sample: usize,
}

impl Renderer {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn new(
        click_hard: Option<&Sample>,
        click_soft: Option<&Sample>,
        sample_rate: u32,
        track_bank: Option<TrackBank>,
        cue_bank: Option<&CueBank>,
    ) -> io::Result<Self> {
        let builtins = [
            click_hard
                .map(|sample| prepare_sample(sample, sample_rate))
                .transpose()?
                .unwrap_or_default(),
            click_soft
                .map(|sample| prepare_sample(sample, sample_rate))
                .transpose()?
                .unwrap_or_default(),
        ];
        let samples = Vec::from(builtins);
        let mut cues = Vec::new();
        if let Some(bank) = cue_bank {
            cues.try_reserve_exact(bank.len())
                .map_err(io::Error::other)?;
            for cue in bank.samples() {
                cues.push(prepare_cue(cue, sample_rate)?);
            }
        }
        let min_interval = shortest_click_interval(sample_rate);
        let max_click_voices = samples[0]
            .len()
            .max(samples[1].len())
            .div_ceil(min_interval);
        let max_guide_voices = cues
            .iter()
            .map(|cue| cue.samples.len().div_ceil(min_interval))
            .max()
            .unwrap_or(0);
        let mut voices = Vec::new();
        voices
            .try_reserve_exact(max_click_voices + max_guide_voices)
            .map_err(io::Error::other)?;

        let cue_matcher = cue_bank.map(CueBank::matcher);
        let count_in_cues = cue_bank.map(CueBank::count_in_ids).unwrap_or([None; 6]);
        Ok(Self {
            samples,
            cues,
            count_in_cues,
            sample_rate,
            step: 0,
            started: false,
            count_in: None,
            early_cue: None,
            frames_until_click: 0.0,
            voices,
            track: Some(track_bank.map_or_else(
                || TrackPlayer::empty(sample_rate),
                |bank| TrackPlayer::new(bank, sample_rate, cue_matcher.as_ref()),
            )),
            section: None,
            cue_matcher,
            track_updates: None,
            renderer_updates: None,
        })
    }

    pub fn set_renderer_updates(&mut self, updates: Receiver<RendererUpdate>) {
        self.renderer_updates = Some(updates);
    }

    pub fn set_track_updates(&mut self, updates: Receiver<TrackUpdate>) {
        self.track_updates = Some(updates);
    }

    pub fn apply_track_updates(&mut self, controls: &Controls) {
        loop {
            let update = match self.track_updates.as_ref() {
                Some(updates) => updates.try_recv().ok(),
                None => None,
            };
            let Some(TrackUpdate::Add(addition, response)) = update else {
                break;
            };
            let result = self.append_tracks(addition);
            if result.is_ok() {
                controls.set_track_count(self.track_count());
            }
            let _ = response.send(result);
        }
        self.apply_renderer_updates();
    }

    pub fn apply_renderer_updates(&mut self) {
        loop {
            let update = match self.renderer_updates.as_ref() {
                Some(updates) => updates.try_recv().ok(),
                None => None,
            };
            let Some(update) = update else {
                break;
            };
            match update {
                RendererUpdate::SetClickHard(sample, response) => {
                    let _ = response.send(self.set_click_sample(0, &sample));
                }
                RendererUpdate::SetClickSoft(sample, response) => {
                    let _ = response.send(self.set_click_sample(1, &sample));
                }
                RendererUpdate::AddCues(bank, response) => {
                    let result = self.append_cues(&bank);
                    let _ = response.send(result);
                }
            }
        }
    }

    fn set_click_sample(&mut self, index: usize, sample: &Sample) -> io::Result<()> {
        let replacement = prepare_sample(sample, self.sample_rate)?;
        let min_interval = shortest_click_interval(self.sample_rate);
        let max_click_voices = self.samples[0]
            .len()
            .max(self.samples[1].len())
            .max(replacement.len())
            .div_ceil(min_interval);
        let max_guide_voices = self
            .cues
            .iter()
            .map(|cue| cue.samples.len().div_ceil(min_interval))
            .max()
            .unwrap_or(0);
        let required = max_click_voices + max_guide_voices;
        if self.voices.capacity() < required {
            self.voices
                .try_reserve_exact(required - self.voices.len())
                .map_err(io::Error::other)?;
        }
        self.samples[index] = replacement;
        Ok(())
    }

    fn append_cues(&mut self, bank: &CueBank) -> io::Result<usize> {
        let offset = self.cues.len();
        let addition_matcher = bank.matcher().offset(offset)?;
        offset
            .checked_add(bank.len())
            .filter(|&count| count > 0 && u32::try_from(count - 1).is_ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "too many cues"))?;
        let mut cues = Vec::new();
        cues.try_reserve_exact(bank.len())
            .map_err(io::Error::other)?;
        for cue in bank.samples() {
            cues.push(prepare_cue(cue, self.sample_rate)?);
        }
        let min_interval = shortest_click_interval(self.sample_rate);
        let max_click_voices = self.samples[0]
            .len()
            .max(self.samples[1].len())
            .div_ceil(min_interval);
        let max_guide_voices = self
            .cues
            .iter()
            .chain(cues.iter())
            .map(|cue| cue.samples.len().div_ceil(min_interval))
            .max()
            .unwrap_or(0);
        let required = max_click_voices + max_guide_voices;
        if self.voices.capacity() < required {
            self.voices
                .try_reserve_exact(required - self.voices.len())
                .map_err(io::Error::other)?;
        }
        self.cues.append(&mut cues);
        let id_offset = u32::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many cues"))?;
        for (current, added) in self.count_in_cues.iter_mut().zip(bank.count_in_ids()) {
            if current.is_none() {
                *current = added.map(|cue| CueId(cue.0 + id_offset));
            }
        }
        if let Some(existing) = self.cue_matcher.as_mut() {
            existing.append(addition_matcher);
        } else {
            self.cue_matcher = Some(addition_matcher);
        }
        if let Some(track) = self.track.as_mut() {
            track.refresh_cues(self.cue_matcher.as_ref());
        }
        Ok(offset)
    }

    pub fn append_tracks(
        &mut self,
        addition: Box<TrackBankAddition>,
    ) -> io::Result<Vec<super::TrackId>> {
        self.track
            .as_mut()
            .expect("track player is initialized")
            .append(addition)
    }

    pub fn track_count(&self) -> usize {
        self.track.as_ref().map_or(0, TrackPlayer::len)
    }

    pub fn render(
        &mut self,
        controls: &Controls,
        mut write: impl FnMut(usize, RoutedFrame),
    ) -> RenderedSpan {
        let audio = controls.audio().expect("renderer requires audio controls");
        let (click_volume, guide_volume, mut track_volume) = audio.volumes();
        if let Some(track) = &mut self.track {
            track.set_key(controls.key());
        }
        let mut pattern = self
            .count_in
            .map(|(meter, _)| meter)
            .unwrap_or_else(|| audio.meter())
            .pattern();
        let mut click_mode = audio.click_mode();
        let mut bpm = controls.bpm();
        let mut interval = click_interval(bpm, self.sample_rate);
        let mut track_end = 0;
        self.step %= pattern.len();
        for index in 0..BUFFER_FRAMES {
            self.advance_early_cue();
            if self.frames_until_click <= 0.5 {
                if self.step == 0 {
                    if !controls.prepare_bar(self.started) {
                        return RenderedSpan {
                            frames: index,
                            track_end,
                        };
                    }
                    let (meter, bar_click_mode, bar_bpm) = self.start_bar(controls, audio);
                    track_volume = audio.volumes().2;
                    pattern = meter.pattern();
                    click_mode = bar_click_mode;
                    bpm = bar_bpm;
                    interval = click_interval(bpm, self.sample_rate);
                } else if let Some(track) = &mut self.track {
                    track.set_bpm(bpm);
                }
                let sample = match click_mode {
                    ClickMode::Hard => 0,
                    ClickMode::Soft => 1,
                    ClickMode::Weighted => pattern[self.step],
                };
                if !self.samples[sample].is_empty() {
                    self.voices.push(Voice {
                        sample,
                        frame: 0,
                        early: false,
                    });
                }
                let early_cue = if self.step == 0 {
                    self.early_cue.take()
                } else {
                    None
                };
                let already_started = early_cue.as_ref().is_some_and(|early| {
                    early.started
                        && matches!(self.count_in, Some((_, CountIn::Section(cue))) if cue == early.cue)
                });
                if self.step == 0 && !already_started {
                    if let Some(early) = early_cue.as_ref().filter(|early| early.started) {
                        self.cancel_early_cue(early.cue);
                    }
                }
                if let Some((meter, count_in)) = self.count_in {
                    let count = meter.count_in_pattern()[self.step];
                    if count != 0 {
                        let sample = match count_in {
                            CountIn::Section(cue) if self.step == 0 => {
                                Some(BUILTIN_SAMPLE_COUNT + cue.0 as usize)
                            }
                            _ => self
                                .count_in_cues
                                .get(count - 1)
                                .copied()
                                .flatten()
                                .map(|cue| BUILTIN_SAMPLE_COUNT + cue.0 as usize),
                        };
                        if let Some(sample) = sample {
                            if !already_started && !self.sample_is_empty(sample) {
                                self.voices.push(Voice {
                                    sample,
                                    frame: 0,
                                    early: false,
                                });
                            }
                        }
                    }
                }
                self.step = (self.step + 1) % pattern.len();
                self.frames_until_click += interval;
                self.started = true;
            }
            self.frames_until_click -= 1.0;
            self.plan_early_cue(controls, audio, pattern.len(), interval);
            let mut mixed = self.mix_voices(click_volume, guide_volume);
            if let Some([left, right]) = self.track.as_mut().and_then(TrackPlayer::next_frame) {
                mixed[2] = [left * track_volume, right * track_volume];
                track_end = index + 1;
            }
            write(index, mixed);
        }
        if let Some(track) = &self.track {
            controls.publish_track_status(track.playback_status());
        }
        RenderedSpan {
            frames: BUFFER_FRAMES,
            track_end,
        }
    }

    fn start_bar(&mut self, controls: &Controls, audio: &AudioControls) -> (Meter, ClickMode, f64) {
        let mut meter = audio.meter();
        let mut click_mode = audio.click_mode();
        let mut bpm = controls.bpm();
        let (mut selection, toggle_track) = controls.take_track_selection(self.started);
        if toggle_track {
            if let Some(track) = &self.track {
                selection = Some(track.toggle_selection(selection));
            }
        }
        let (mut manual_count_in, section_jump, section_loop, change) = if self.started {
            (
                audio.take_count_in(),
                controls.take_section_jump(),
                controls.take_section_loop(),
                controls.take_change(),
            )
        } else {
            (None, None, None, None)
        };
        let mut planned_jump = None;
        let mut applied_id = None;
        if let Some(change) = change {
            let changed_selection = change.track.map(TrackSelection::track).or(selection);
            let changed_meter = change.meter.unwrap_or(meter);
            let destination = change
                .section
                .map(|jump| {
                    self.track
                        .as_ref()
                        .ok_or(SectionJumpError::NoTrack)?
                        .section_frame(changed_selection, jump.index, changed_meter)
                        .map(|frame| (jump, frame))
                })
                .transpose();
            match destination {
                Ok(destination) => {
                    controls.apply_change_settings(change);
                    bpm = change.bpm.unwrap_or(bpm);
                    click_mode = change.click_mode.unwrap_or(click_mode);
                    meter = changed_meter;
                    selection = changed_selection;
                    planned_jump = destination;
                    applied_id = Some(change.id);
                }
                Err(reason) => controls.emit(SamplerEvent::NextBarSkipped {
                    id: change.id,
                    reason,
                }),
            }
        }

        if let Some(start) = controls.take_track_start() {
            controls
                .apply_track_start(start)
                .expect("track start requires audio controls");
            bpm = start.bpm;
            meter = start.meter;
            selection = Some(Some(start.track));
            if start.guide_count_in {
                manual_count_in = Some(super::control::CountIn::Plain);
            }
            if let Some(track) = &mut self.track {
                track.set_key(Some(start.key));
            }
        }

        let track_count_in = self.track.as_mut().and_then(|track| {
            if let Some(selection) = selection {
                track.select(
                    selection,
                    bpm,
                    meter,
                    &mut manual_count_in,
                    !audio.is_muted(super::MixerChannel::Guide),
                );
            } else {
                track.set_bpm(bpm);
            }
            if let Some((jump, frame)) = planned_jump {
                if let Some(index) = section_jump {
                    controls.emit(SamplerEvent::SectionJumpSkipped {
                        index,
                        reason: SectionJumpError::Superseded,
                    });
                }
                let count_in = track.jump_to_section(jump.index, frame, jump.looping);
                return Some(count_in);
            }
            if let Some(index) = section_jump {
                match track.section_frame(None, index, meter) {
                    Ok(frame) => {
                        let count_in =
                            track.jump_to_section(index, frame, section_loop.unwrap_or(false));
                        controls.emit(SamplerEvent::SectionJumped { index });
                        return Some(count_in);
                    }
                    Err(reason) => {
                        controls.emit(SamplerEvent::SectionJumpSkipped { index, reason })
                    }
                }
            }
            track.count_in_at_downbeat(section_loop)
        });
        self.count_in = manual_count_in
            .or(track_count_in)
            .map(|count_in| (meter, count_in));
        if let Some(id) = applied_id {
            controls.emit(SamplerEvent::NextBarApplied { id });
        }
        let track_status = self.track.as_ref().and_then(TrackPlayer::playback_status);
        controls.publish_track_status(track_status);
        let section =
            track_status.and_then(|track| track.section.map(|section| (track.id, section.index)));
        if section != self.section {
            self.section = section;
            controls.emit(SamplerEvent::SectionChanged { section });
        }
        (meter, click_mode, bpm)
    }

    fn mix_voices(&mut self, click_volume: f32, guide_volume: f32) -> RoutedFrame {
        let mut mixed = [[0.0; 2]; 3];
        self.voices.retain_mut(|voice| {
            let (left, right, output, volume, sample_len) = if voice.sample < BUILTIN_SAMPLE_COUNT {
                let sample = &self.samples[voice.sample];
                let Some(&[left, right]) = sample.get(voice.frame) else {
                    return false;
                };
                let (output, volume) = if voice.sample < BUILTIN_SAMPLE_COUNT {
                    (0, click_volume)
                } else {
                    (1, guide_volume)
                };
                (left, right, output, volume, sample.len())
            } else {
                let cue = &self.cues[voice.sample - BUILTIN_SAMPLE_COUNT];
                let Some(&sample) = cue.samples.get(voice.frame) else {
                    return false;
                };
                (sample, sample, 1, guide_volume, cue.samples.len())
            };
            mixed[output][0] += left * volume;
            mixed[output][1] += right * volume;
            voice.frame += 1;
            voice.frame < sample_len
        });
        mixed
    }

    fn sample_is_empty(&self, sample: usize) -> bool {
        if sample < BUILTIN_SAMPLE_COUNT {
            self.samples[sample].is_empty()
        } else {
            self.cues[sample - BUILTIN_SAMPLE_COUNT].samples.is_empty()
        }
    }

    fn advance_early_cue(&mut self) {
        let cue = match self.early_cue.as_mut() {
            Some(early) if !early.started && early.frames_until_start <= 0.0 => {
                early.started = true;
                Some(early.cue)
            }
            Some(early) if !early.started => {
                early.frames_until_start -= 1.0;
                None
            }
            _ => None,
        };
        if let Some(cue) = cue {
            let sample = BUILTIN_SAMPLE_COUNT + cue.0 as usize;
            if !self.sample_is_empty(sample) {
                self.voices.push(Voice {
                    sample,
                    frame: 0,
                    early: true,
                });
            }
        }
    }

    fn plan_early_cue(
        &mut self,
        controls: &Controls,
        audio: &AudioControls,
        pattern_len: usize,
        interval: f64,
    ) {
        let cue = match audio.pending_count_in() {
            Some(PendingCountIn::Section(cue)) => Some(cue),
            Some(PendingCountIn::Plain) => None,
            None => self
                .track
                .as_ref()
                .and_then(|track| track.next_count_in(controls.section_loop_pending()))
                .and_then(|count_in| match count_in {
                    CountIn::Section(cue) => Some(cue),
                    CountIn::Plain => None,
                }),
        };
        let Some(cue) = cue else {
            if let Some(early) = self.early_cue.take() {
                if early.started {
                    self.cancel_early_cue(early.cue);
                }
            }
            return;
        };
        if self
            .early_cue
            .as_ref()
            .is_some_and(|early| early.cue == cue)
        {
            return;
        }
        let anchor = self
            .cues
            .get(cue.0 as usize)
            .map_or(0, |cue| cue.anchor_sample);
        if anchor == 0 {
            if let Some(early) = self.early_cue.take() {
                if early.started {
                    self.cancel_early_cue(early.cue);
                }
            }
            return;
        }
        let steps_until_bar = if self.step == 0 {
            0
        } else {
            pattern_len.saturating_sub(self.step)
        };
        let frames_until_bar = self.frames_until_click.max(0.0) + steps_until_bar as f64 * interval;
        let frames_until_start = (frames_until_bar - anchor as f64 - 1.0).max(0.0);
        let started = frames_until_start == 0.0;
        if let Some(early) = self.early_cue.take() {
            if early.started {
                self.cancel_early_cue(early.cue);
            }
        }
        self.early_cue = Some(EarlyCue {
            cue,
            frames_until_start,
            started,
        });
        if started {
            let sample = BUILTIN_SAMPLE_COUNT + cue.0 as usize;
            if !self.sample_is_empty(sample) {
                self.voices.push(Voice {
                    sample,
                    frame: 0,
                    early: true,
                });
            }
        }
    }

    fn cancel_early_cue(&mut self, cue: CueId) {
        let sample = BUILTIN_SAMPLE_COUNT + cue.0 as usize;
        self.voices
            .retain(|voice| !(voice.early && voice.sample == sample));
    }
}

fn prepare_sample(sample: &Sample, sample_rate: u32) -> io::Result<Vec<[f32; 2]>> {
    if sample.frames() == 0 {
        return Ok(Vec::new());
    }
    let ratio = f64::from(sample.sample_rate()) / f64::from(sample_rate);
    let output_frames = ((sample.frames() as f64 / ratio).round() as usize).max(1);
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(output_frames)
        .map_err(io::Error::other)?;

    let source = sample.samples();
    for frame in 0..output_frames {
        let position = (frame as f64 * ratio).min((sample.frames() - 1) as f64);
        let first = position as usize;
        let second = (first + 1).min(sample.frames() - 1);
        let fraction = (position - first as f64) as f32;
        frames.push(std::array::from_fn(|channel| {
            let a = normalize(source[first * 2 + channel]);
            let b = normalize(source[second * 2 + channel]);
            a + (b - a) * fraction
        }));
    }
    Ok(frames)
}

fn prepare_cue(cue: &super::cue::CueSample, sample_rate: u32) -> io::Result<PreparedCue> {
    let frames = if cue.samples.is_empty() {
        Vec::new()
    } else {
        let ratio = f64::from(cue.sample_rate) / f64::from(sample_rate);
        let output_frames = ((cue.samples.len() as f64 / ratio).round() as usize).max(1);
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(output_frames)
            .map_err(io::Error::other)?;
        for frame in 0..output_frames {
            let position = (frame as f64 * ratio).min((cue.samples.len() - 1) as f64);
            let first = position as usize;
            let second = (first + 1).min(cue.samples.len() - 1);
            let fraction = (position - first as f64) as f32;
            let a = normalize(cue.samples[first]);
            let b = normalize(cue.samples[second]);
            frames.push(a + (b - a) * fraction);
        }
        frames
    };
    let anchor_sample = if cue.sample_rate == sample_rate {
        cue.anchor_sample
    } else {
        let scaled = (cue.anchor_sample as u128)
            .checked_mul(u128::from(sample_rate))
            .and_then(|amount| amount.checked_add(u128::from(cue.sample_rate) / 2))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "cue anchor is too large")
            })?
            / u128::from(cue.sample_rate);
        usize::try_from(scaled)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "cue anchor is too large"))?
    }
    .min(frames.len().saturating_sub(1));
    Ok(PreparedCue {
        samples: frames,
        anchor_sample,
    })
}

fn normalize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}
