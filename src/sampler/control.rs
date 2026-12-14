use super::rt_queue::RtQueue;
use super::scheduled::{PlaybackEvents, TrackStart};
use super::status::AtomicSnapshot;
use super::{
    CueId, GuideId, Meter, MixerChannel, MixerStatus, Mode, MusicalKey, NextBarChange, PadId,
    PadPlaybackStatus, PlaybackStatus, SamplerEvent, TonicPadMessage, TrackId, TrackPlaybackStatus,
    TrackSelection,
};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};

const MIN_BPM: f64 = 20.0;
const MAX_BPM: f64 = 400.0;
pub const MAX_TEMPO_RATIO: f64 = MAX_BPM / MIN_BPM;
const NO_PENDING_VALUE: u8 = u8::MAX;
const PAD_COMMAND_CAPACITY: usize = 128;
const INITIAL_TRACK_CLOSED: u64 = u64::MAX;
const TOGGLE_TRACK: u64 = 1 << 63;
const GUIDE_SELECTION_CLEAR: u64 = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SamplerMessage {
    Start,
    Pause,
    SetBpm(f64),
    SetMeter(Meter),
    SetMode(Mode),
    CycleClickMode,
    SetClickVolume(f32),
    SetMuted(MixerChannel, bool),
    ToggleMute(MixerChannel),
    StartGuide,
    StopGuide,
    SetGuideVolume(f32),
    SetClickWriter(usize),
    SetGuideWriter(usize),
    SetPadWriter(usize),
    SetTrackWriter(usize),
    SetKey(MusicalKey),
    TonicPad(TonicPadMessage),
    SetTrack(Option<TrackId>),
    SetTrackNextBar(Option<TrackId>),
    SetGuide(Option<GuideId>),
    PlayTrackWithKeyAndBpm {
        track: TrackId,
        key: MusicalKey,
        bpm: f64,
        meter: Meter,
        audible: bool,
        guide_count_in: bool,
    },
    ToggleTrack,
    SetTrackVolume(f32),
    SetSectionLoop(bool),
    JumpToSectionNextBar(usize),
    JumpNext(usize),
    SetBpmNextBar(f64),
    SetMeterNextBar(Meter),
    SetModeNextBar(Mode),
    ApplyNextBar(NextBarChange),
    CountInNextBar,
    CountInSectionNextBar(CueId),
    Stop,
    StopNextBar,
}

#[derive(Clone, Copy)]
pub enum CountIn {
    Plain,
    Section(CueId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportState {
    Idle,
    Playing,
    Paused,
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingCountIn {
    Plain,
    Section(CueId),
}

#[derive(Clone)]
pub struct SamplerMessageQueue {
    state: Arc<Mutex<QueueState>>,
}

enum QueueState {
    Pending {
        messages: Vec<SamplerMessage>,
        pad_count: usize,
        change_pending: bool,
    },
    Attached(SamplerController),
}

impl Default for SamplerMessageQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl SamplerMessageQueue {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(QueueState::Pending {
                messages: Vec::new(),
                pad_count: 0,
                change_pending: false,
            })),
        }
    }

    pub fn send(&self, message: SamplerMessage) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("sampler message queue poisoned"))?;
        match &mut *state {
            QueueState::Pending {
                messages,
                pad_count,
                change_pending,
            } => {
                match message {
                    SamplerMessage::SetBpm(bpm) | SamplerMessage::SetBpmNextBar(bpm) => {
                        validate_bpm(bpm, None)?;
                    }
                    SamplerMessage::PlayTrackWithKeyAndBpm { bpm, .. } => {
                        validate_bpm(bpm, None)?;
                    }
                    SamplerMessage::SetClickVolume(volume)
                    | SamplerMessage::SetGuideVolume(volume)
                    | SamplerMessage::SetTrackVolume(volume) => validate_volume(volume)?,
                    SamplerMessage::TonicPad(message) => {
                        message.validate()?;
                        if *pad_count == PAD_COMMAND_CAPACITY {
                            return Err(pad_queue_full());
                        }
                        *pad_count += 1;
                    }
                    SamplerMessage::ApplyNextBar(change) => {
                        validate_next_bar_change(change, None)?;
                        if *change_pending {
                            return Err(next_bar_pending());
                        }
                        *change_pending = true;
                    }
                    _ => {}
                }
                messages.push(message);
                Ok(())
            }
            QueueState::Attached(controller) => controller.apply(message),
        }
    }

    pub fn attach(&self, controls: &Arc<Controls>) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("sampler message queue poisoned"))?;
        let QueueState::Pending { messages, .. } = &*state else {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "sampler message queue is already attached",
            ));
        };
        for &message in messages {
            controls.apply(message)?;
            if controls.is_stopped() {
                break;
            }
        }
        *state = QueueState::Attached(SamplerController {
            controls: Arc::downgrade(controls),
        });
        Ok(())
    }
}

#[derive(Clone)]
pub struct SamplerController {
    pub controls: Weak<Controls>,
}

impl SamplerController {
    pub fn playback_status(&self) -> io::Result<PlaybackStatus> {
        Ok(self.controls()?.playback_status())
    }

    pub fn transport_state(&self) -> io::Result<TransportState> {
        Ok(self.controls()?.playback_status().transport)
    }

    pub fn bpm(&self) -> io::Result<f64> {
        Ok(self.controls()?.bpm())
    }

    pub fn next_bpm(&self) -> io::Result<Option<f64>> {
        Ok(self.controls()?.next_bpm())
    }

    pub fn meter(&self) -> io::Result<Meter> {
        Ok(self.controls()?.audio()?.meter())
    }

    pub fn next_meter(&self) -> io::Result<Option<Meter>> {
        Ok(self.controls()?.audio()?.next_meter())
    }

    pub fn mode(&self) -> io::Result<Mode> {
        Ok(self.controls()?.audio()?.mode())
    }

    pub fn next_mode(&self) -> io::Result<Option<Mode>> {
        Ok(self.controls()?.audio()?.next_mode())
    }

    pub fn click_volume(&self) -> io::Result<f32> {
        Ok(self.controls()?.audio()?.volume(MixerChannel::Click))
    }

    pub fn guide_volume(&self) -> io::Result<f32> {
        Ok(self.controls()?.audio()?.volume(MixerChannel::Guide))
    }

    pub fn track_volume(&self) -> io::Result<f32> {
        Ok(self.controls()?.audio()?.volume(MixerChannel::Track))
    }

    pub fn is_muted(&self, channel: MixerChannel) -> io::Result<bool> {
        Ok(self.controls()?.audio()?.is_muted(channel))
    }

    pub fn guide_enabled(&self) -> io::Result<bool> {
        Ok(!self.is_muted(MixerChannel::Guide)?)
    }

    #[cfg(test)]
    pub fn click_writer(&self) -> io::Result<usize> {
        Ok(self.controls()?.audio()?.writer(MixerChannel::Click))
    }

    #[cfg(test)]
    pub fn guide_writer(&self) -> io::Result<usize> {
        Ok(self.controls()?.audio()?.writer(MixerChannel::Guide))
    }

    #[cfg(test)]
    pub fn track_writer(&self) -> io::Result<usize> {
        Ok(self.controls()?.audio()?.writer(MixerChannel::Track))
    }

    #[cfg(test)]
    pub fn pad_writer(&self) -> io::Result<usize> {
        Ok(self.controls()?.pads()?.writer())
    }

    pub fn key(&self) -> io::Result<Option<MusicalKey>> {
        let controls = self.controls()?;
        let status = controls.playback_status();
        Ok(status
            .pad
            .map(|pad| pad.key)
            .or_else(|| status.track.map(|track| track.key))
            .or_else(|| controls.key()))
    }

    pub fn pad_status(&self) -> io::Result<Option<PadPlaybackStatus>> {
        Ok(self.controls()?.playback_status().pad)
    }

    pub fn selected_pad(&self) -> io::Result<Option<PadId>> {
        Ok(self.pad_status()?.map(|pad| pad.id))
    }

    pub fn pad_volume(&self) -> io::Result<Option<f32>> {
        Ok(self.pad_status()?.map(|pad| pad.volume))
    }

    pub fn pad_brightness(&self) -> io::Result<Option<f32>> {
        Ok(self.pad_status()?.map(|pad| pad.brightness))
    }

    pub fn pad_attack(&self) -> io::Result<Option<f32>> {
        Ok(self.pad_status()?.map(|pad| pad.attack_ms))
    }

    pub fn pad_release(&self) -> io::Result<Option<f32>> {
        Ok(self.pad_status()?.map(|pad| pad.release_ms))
    }

    pub fn pad_playing(&self) -> io::Result<Option<bool>> {
        Ok(self.pad_status()?.map(|pad| pad.playing))
    }

    pub fn track_status(&self) -> io::Result<Option<TrackPlaybackStatus>> {
        Ok(self.controls()?.playback_status().track)
    }

    pub fn pending_track(&self) -> io::Result<Option<TrackSelection>> {
        Ok(self.controls()?.playback_status().pending_track)
    }

    pub fn track_count(&self) -> io::Result<usize> {
        Ok(self.controls()?.track_count())
    }

    pub fn guide_count(&self) -> io::Result<usize> {
        Ok(self.controls()?.guide_count())
    }

    pub fn section_loop_pending(&self) -> io::Result<Option<bool>> {
        Ok(self.controls()?.section_loop_pending())
    }

    pub fn next_section_jump(&self) -> io::Result<Option<usize>> {
        Ok(self.controls()?.next_section_jump())
    }

    pub fn pending_count_in(&self) -> io::Result<Option<PendingCountIn>> {
        Ok(self.controls()?.audio()?.pending_count_in())
    }

    pub fn track_toggle_pending(&self) -> io::Result<bool> {
        Ok(self.controls()?.playback_status().track_toggle_pending)
    }

    pub fn stop_next_bar_pending(&self) -> io::Result<bool> {
        Ok(self.controls()?.stop_next_bar.load(Ordering::Relaxed))
    }

    pub fn start(&self) -> io::Result<()> {
        self.apply(SamplerMessage::Start)
    }

    pub fn pause(&self) -> io::Result<()> {
        self.apply(SamplerMessage::Pause)
    }

    pub fn stop(&self) -> io::Result<()> {
        self.apply(SamplerMessage::Stop)
    }

    pub fn stop_next_bar(&self) -> io::Result<()> {
        self.apply(SamplerMessage::StopNextBar)
    }

    pub fn set_bpm(&self, bpm: f64) -> io::Result<()> {
        self.apply(SamplerMessage::SetBpm(bpm))
    }

    pub fn set_bpm_next_bar(&self, bpm: f64) -> io::Result<()> {
        self.apply(SamplerMessage::SetBpmNextBar(bpm))
    }

    pub fn set_meter(&self, meter: Meter) -> io::Result<()> {
        self.apply(SamplerMessage::SetMeter(meter))
    }

    pub fn set_meter_next_bar(&self, meter: Meter) -> io::Result<()> {
        self.apply(SamplerMessage::SetMeterNextBar(meter))
    }

    pub fn set_mode(&self, mode: Mode) -> io::Result<()> {
        self.apply(SamplerMessage::SetMode(mode))
    }

    pub fn set_mode_next_bar(&self, mode: Mode) -> io::Result<()> {
        self.apply(SamplerMessage::SetModeNextBar(mode))
    }

    pub fn cycle_click_mode(&self) -> io::Result<()> {
        self.apply(SamplerMessage::CycleClickMode)
    }

    pub fn set_click_volume(&self, volume: f32) -> io::Result<()> {
        self.apply(SamplerMessage::SetClickVolume(volume))
    }

    pub fn set_muted(&self, channel: MixerChannel, muted: bool) -> io::Result<()> {
        self.apply(SamplerMessage::SetMuted(channel, muted))
    }

    pub fn toggle_mute(&self, channel: MixerChannel) -> io::Result<()> {
        self.apply(SamplerMessage::ToggleMute(channel))
    }

    pub fn start_guide(&self) -> io::Result<()> {
        self.apply(SamplerMessage::StartGuide)
    }

    pub fn stop_guide(&self) -> io::Result<()> {
        self.apply(SamplerMessage::StopGuide)
    }

    pub fn set_guide_volume(&self, volume: f32) -> io::Result<()> {
        self.apply(SamplerMessage::SetGuideVolume(volume))
    }

    pub fn set_click_writer(&self, index: usize) -> io::Result<()> {
        self.apply(SamplerMessage::SetClickWriter(index))
    }

    pub fn set_guide_writer(&self, index: usize) -> io::Result<()> {
        self.apply(SamplerMessage::SetGuideWriter(index))
    }

    pub fn set_pad_writer(&self, index: usize) -> io::Result<()> {
        self.apply(SamplerMessage::SetPadWriter(index))
    }

    pub fn set_track_writer(&self, index: usize) -> io::Result<()> {
        self.apply(SamplerMessage::SetTrackWriter(index))
    }

    pub fn set_key(&self, key: MusicalKey) -> io::Result<()> {
        self.apply(SamplerMessage::SetKey(key))
    }

    pub fn set_pad(&self, pad: PadId) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::SetPad(pad)))
    }

    pub fn set_pad_and_key(&self, pad: PadId, key: MusicalKey) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::SetPadAndKey {
            pad,
            key,
        }))
    }

    pub fn set_pad_volume(&self, volume: f32) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::SetVolume(volume)))
    }

    pub fn set_pad_brightness(&self, brightness: f32) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::SetBrightness(
            brightness,
        )))
    }

    pub fn set_pad_attack(&self, milliseconds: f32) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::SetAttack {
            milliseconds,
        }))
    }

    pub fn set_pad_release(&self, milliseconds: f32) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::SetRelease {
            milliseconds,
        }))
    }

    pub fn start_pad(&self) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::Start))
    }

    pub fn stop_pad(&self) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::Stop))
    }

    pub fn toggle_pad(&self) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::Toggle))
    }

    pub fn next_pad(&self) -> io::Result<()> {
        self.apply(SamplerMessage::TonicPad(TonicPadMessage::NextPad))
    }

    pub fn set_track(&self, track: Option<TrackId>) -> io::Result<()> {
        self.apply(SamplerMessage::SetTrack(track))
    }

    pub fn set_guide(&self, guide: Option<GuideId>) -> io::Result<()> {
        self.apply(SamplerMessage::SetGuide(guide))
    }

    pub fn play_track(&self, track: TrackId) -> io::Result<()> {
        self.set_track(Some(track))?;
        self.start()
    }

    pub fn play_track_with_key_and_bpm(
        &self,
        track: TrackId,
        key: MusicalKey,
        bpm: f64,
        meter: Meter,
        audible: bool,
        guide_count_in: bool,
    ) -> io::Result<()> {
        self.apply(SamplerMessage::PlayTrackWithKeyAndBpm {
            track,
            key,
            bpm,
            meter,
            audible,
            guide_count_in,
        })
    }

    pub fn set_track_next_bar(&self, track: Option<TrackId>) -> io::Result<()> {
        self.apply(SamplerMessage::SetTrackNextBar(track))
    }

    pub fn toggle_track(&self) -> io::Result<()> {
        self.apply(SamplerMessage::ToggleTrack)
    }

    pub fn set_track_volume(&self, volume: f32) -> io::Result<()> {
        self.apply(SamplerMessage::SetTrackVolume(volume))
    }

    pub fn set_section_loop(&self, enabled: bool) -> io::Result<()> {
        self.apply(SamplerMessage::SetSectionLoop(enabled))
    }

    pub fn loop_current_section(&self) -> io::Result<()> {
        self.set_section_loop(true)
    }

    pub fn jump_to_section_next_bar(&self, index: usize) -> io::Result<()> {
        self.apply(SamplerMessage::JumpToSectionNextBar(index))
    }

    pub fn jump_next(&self, index: usize) -> io::Result<()> {
        self.apply(SamplerMessage::JumpNext(index))
    }

    pub fn apply_next_bar(&self, change: NextBarChange) -> io::Result<()> {
        self.apply(SamplerMessage::ApplyNextBar(change))
    }

    pub fn count_in_next_bar(&self) -> io::Result<()> {
        self.apply(SamplerMessage::CountInNextBar)
    }

    pub fn count_in_section_next_bar(&self, cue: CueId) -> io::Result<()> {
        self.apply(SamplerMessage::CountInSectionNextBar(cue))
    }

    fn apply(&self, message: SamplerMessage) -> io::Result<()> {
        self.controls()?.apply(message)
    }

    fn controls(&self) -> io::Result<Arc<Controls>> {
        let controls = self
            .controls
            .upgrade()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has been dropped"))?;
        Ok(controls)
    }
}

#[derive(Clone)]
pub struct SamplerSender {
    pub controls: Weak<Controls>,
}

impl SamplerSender {
    pub fn send(&self, message: SamplerMessage) -> io::Result<()> {
        let controls = self
            .controls
            .upgrade()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has been dropped"))?;
        controls.apply(message)
    }
}

pub struct Controls {
    bpm: AtomicU64,
    next_bpm: AtomicU64,
    next_bar_change: RtQueue<1, 7>,
    next_bar_producers: Mutex<()>,
    events: Option<Arc<PlaybackEvents>>,
    audio: Option<AudioControls>,
    pads: Option<PadControls>,
    track_count: AtomicUsize,
    guide_count: AtomicUsize,
    track_status: AtomicSnapshot<6>,
    key: AtomicU8,
    initial_track: AtomicU64,
    next_track: AtomicU64,
    next_guide: AtomicU64,
    track_start: RtQueue<1, 6>,
    section_loop: AtomicU8,
    next_section_jump: AtomicUsize,
    jump_next: AtomicUsize,
    transport: AtomicU8,
    stop_next_bar: AtomicBool,
    stop: Sender<()>,
}

impl Controls {
    pub fn new(
        bpm: f64,
        audio: Option<AudioControls>,
        pads: Option<PadControls>,
        track_count: usize,
        guide_count: usize,
        stop: Sender<()>,
        events: Option<Arc<PlaybackEvents>>,
    ) -> Self {
        Self {
            bpm: AtomicU64::new(bpm.to_bits()),
            next_bpm: AtomicU64::new(0),
            next_bar_change: RtQueue::new(),
            next_bar_producers: Mutex::new(()),
            events,
            audio,
            pads,
            track_count: AtomicUsize::new(track_count),
            guide_count: AtomicUsize::new(guide_count),
            track_status: AtomicSnapshot::new(),
            key: AtomicU8::new(NO_PENDING_VALUE),
            initial_track: AtomicU64::new(0),
            next_track: AtomicU64::new(0),
            next_guide: AtomicU64::new(0),
            track_start: RtQueue::new(),
            section_loop: AtomicU8::new(NO_PENDING_VALUE),
            next_section_jump: AtomicUsize::new(0),
            jump_next: AtomicUsize::new(0),
            transport: AtomicU8::new(TransportState::Idle as u8),
            stop_next_bar: AtomicBool::new(false),
            stop,
        }
    }

    fn apply(&self, message: SamplerMessage) -> io::Result<()> {
        match message {
            SamplerMessage::Stop => self.stop(),
            SamplerMessage::Start => self.update_transport(TransportState::Playing)?,
            SamplerMessage::Pause => self.update_transport(TransportState::Paused)?,
            _ if self.is_stopped() => return Err(stopped_error()),
            SamplerMessage::StopNextBar => self.stop_next_bar.store(true, Ordering::Relaxed),
            SamplerMessage::ApplyNextBar(change) => self.queue_next_bar_change(change)?,
            SamplerMessage::CountInNextBar => {
                self.audio()?.queue_count_in(CountIn::Plain)?;
            }
            SamplerMessage::CountInSectionNextBar(cue) => {
                self.audio()?.queue_count_in(CountIn::Section(cue))?;
            }
            SamplerMessage::SetBpm(bpm) | SamplerMessage::SetBpmNextBar(bpm) => {
                validate_bpm(bpm, self.audio.as_ref().map(|audio| audio.sample_rate))?;
                let target = match message {
                    SamplerMessage::SetBpmNextBar(_) => &self.next_bpm,
                    _ => &self.bpm,
                };
                target.store(bpm.to_bits(), Ordering::Relaxed);
            }
            SamplerMessage::SetMeter(meter) => {
                self.audio()?.meter.store(meter as u8, Ordering::Relaxed);
            }
            SamplerMessage::SetMeterNextBar(meter) => {
                self.audio()?
                    .next_meter
                    .store(meter as u8, Ordering::Relaxed);
            }
            SamplerMessage::SetMode(mode) | SamplerMessage::SetModeNextBar(mode) => {
                let audio = self.audio()?;
                audio.validate_mode(mode)?;
                let target = match message {
                    SamplerMessage::SetModeNextBar(_) => &audio.next_mode,
                    _ => &audio.mode,
                };
                target.store(mode as u8, Ordering::Relaxed);
            }
            SamplerMessage::CycleClickMode => self.audio()?.cycle_mode(),
            SamplerMessage::StartGuide | SamplerMessage::StopGuide => {
                self.audio()?.set_muted(
                    MixerChannel::Guide,
                    matches!(message, SamplerMessage::StopGuide),
                );
            }
            SamplerMessage::SetMuted(channel, muted) => self.audio()?.set_muted(channel, muted),
            SamplerMessage::ToggleMute(channel) => {
                self.audio()?
                    .muted_channels
                    .fetch_xor(channel.mask(), Ordering::Relaxed);
            }
            SamplerMessage::SetClickVolume(volume)
            | SamplerMessage::SetGuideVolume(volume)
            | SamplerMessage::SetTrackVolume(volume) => {
                let audio = self.audio()?;
                validate_volume(volume)?;
                let target = match message {
                    SamplerMessage::SetGuideVolume(_) => &audio.guide_volume,
                    SamplerMessage::SetTrackVolume(_) => &audio.track_volume,
                    _ => &audio.click_volume,
                };
                target.store(volume.to_bits(), Ordering::Relaxed);
            }
            SamplerMessage::SetClickWriter(index)
            | SamplerMessage::SetGuideWriter(index)
            | SamplerMessage::SetTrackWriter(index) => {
                let audio = self.audio()?;
                audio.validate_writer(index)?;
                let target = match message {
                    SamplerMessage::SetGuideWriter(_) => &audio.guide_writer,
                    SamplerMessage::SetTrackWriter(_) => &audio.track_writer,
                    _ => &audio.click_writer,
                };
                target.store(index, Ordering::Relaxed);
            }
            SamplerMessage::SetPadWriter(index) => {
                let pads = self.pad_controls().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "no pad sample bank configured")
                })?;
                self.audio()?.validate_writer(index)?;
                pads.writer.store(index, Ordering::Relaxed);
            }
            SamplerMessage::SetKey(key)
            | SamplerMessage::TonicPad(TonicPadMessage::SetKey(key)) => {
                if self.pads.as_ref().is_some_and(PadControls::is_configured) {
                    let pads = self.pads.as_ref().unwrap();
                    pads.send(TonicPadMessage::SetKey(key))?;
                } else {
                    self.require_track_bank()?;
                    self.select_key(key);
                }
            }
            SamplerMessage::TonicPad(message) => self.pads()?.send(message)?,
            SamplerMessage::SetSectionLoop(enabled) => {
                self.require_section_bank()?;
                self.section_loop
                    .store(u8::from(enabled), Ordering::Relaxed);
            }
            SamplerMessage::JumpToSectionNextBar(index) => {
                self.require_section_bank()?;
                let pending = index.checked_add(1).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "section index is too large")
                })?;
                self.next_section_jump.store(pending, Ordering::Relaxed);
            }
            SamplerMessage::JumpNext(index) => {
                self.require_section_bank()?;
                let pending = index.checked_add(1).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "section index is too large")
                })?;
                self.jump_next.store(pending, Ordering::Relaxed);
            }
            SamplerMessage::SetTrack(track) | SamplerMessage::SetTrackNextBar(track) => {
                self.validate_track_selection(track)?;
                let selection = track.map_or(1, |id| u64::from(id.0) + 2);
                if matches!(message, SamplerMessage::SetTrack(_))
                    && self.queue_initial_track(|_| selection)
                {
                    return Ok(());
                }
                self.next_track.store(selection, Ordering::Relaxed);
            }
            SamplerMessage::SetGuide(guide) => {
                self.validate_guide_selection(guide)?;
                self.next_guide.store(
                    guide.map_or(GUIDE_SELECTION_CLEAR, |id| u64::from(id.0) + 2),
                    Ordering::Relaxed,
                );
            }
            SamplerMessage::PlayTrackWithKeyAndBpm {
                track,
                key,
                bpm,
                meter,
                audible,
                guide_count_in,
            } => {
                self.validate_track_selection(Some(track))?;
                validate_bpm(bpm, self.audio.as_ref().map(|audio| audio.sample_rate))?;
                if self.next_bar_change.is_full() || self.track_start.is_full() {
                    return Err(next_bar_pending());
                }
                self.audio()?.set_muted(MixerChannel::Track, true);
                self.select_key(key);
                if self.pads.as_ref().is_some_and(PadControls::is_configured) {
                    self.pads
                        .as_ref()
                        .unwrap()
                        .send(TonicPadMessage::SetKey(key))?;
                }
                if !self.track_start.push(
                    TrackStart {
                        track,
                        key,
                        bpm,
                        meter,
                        audible,
                        guide_count_in,
                    }
                    .encode(),
                ) {
                    return Err(next_bar_pending());
                }
                self.update_transport(TransportState::Playing)?;
            }
            SamplerMessage::ToggleTrack => {
                self.require_track_bank()?;
                if !self.queue_initial_track(|pending| pending ^ TOGGLE_TRACK) {
                    self.next_track.fetch_xor(TOGGLE_TRACK, Ordering::Relaxed);
                }
            }
        }
        Ok(())
    }

    fn queue_next_bar_change(&self, change: NextBarChange) -> io::Result<()> {
        validate_next_bar_change(change, self.audio.as_ref().map(|audio| audio.sample_rate))?;
        if change.meter.is_some() {
            self.audio()?;
        }
        if let Some(mode) = change.mode {
            self.audio()?.validate_mode(mode)?;
        }
        if let Some(selection) = change.track {
            self.validate_track_selection(selection.track())?;
        }
        if change.section.is_some() {
            self.require_section_bank()?;
        }
        let _producer = self
            .next_bar_producers
            .lock()
            .map_err(|_| io::Error::other("next-bar command queue poisoned"))?;
        if !self.next_bar_change.push(change.encode()) {
            return Err(next_bar_pending());
        }
        Ok(())
    }

    fn update_transport(&self, target: TransportState) -> io::Result<()> {
        let mut state = self.transport.load(Ordering::Acquire);
        loop {
            if state == TransportState::Stopped as u8 {
                return Err(stopped_error());
            }
            if state == target as u8
                || (state == TransportState::Idle as u8 && matches!(target, TransportState::Paused))
            {
                return Ok(());
            }
            match self.transport.compare_exchange_weak(
                state,
                target as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(());
                }
                Err(current) => state = current,
            }
        }
    }

    pub fn stop(&self) {
        if self
            .transport
            .swap(TransportState::Stopped as u8, Ordering::AcqRel)
            != TransportState::Stopped as u8
        {
            let _ = self.stop.send(());
        }
    }

    pub fn is_playing(&self) -> bool {
        self.transport.load(Ordering::Acquire) == TransportState::Playing as u8
    }

    pub fn is_paused_or_stopped(&self) -> bool {
        let state = self.transport.load(Ordering::Acquire);
        state == TransportState::Paused as u8 || state == TransportState::Stopped as u8
    }

    pub fn has_started(&self) -> bool {
        let state = self.transport.load(Ordering::Acquire);
        state == TransportState::Playing as u8 || state == TransportState::Paused as u8
    }

    pub fn is_stopped(&self) -> bool {
        self.transport.load(Ordering::Acquire) == TransportState::Stopped as u8
    }

    pub fn bpm(&self) -> f64 {
        f64::from_bits(self.bpm.load(Ordering::Relaxed))
    }

    pub fn playback_status(&self) -> PlaybackStatus {
        let transport = match self.transport.load(Ordering::Acquire) {
            value if value == TransportState::Playing as u8 => TransportState::Playing,
            value if value == TransportState::Paused as u8 => TransportState::Paused,
            value if value == TransportState::Stopped as u8 => TransportState::Stopped,
            _ => TransportState::Idle,
        };
        let initial_track = self.initial_track.load(Ordering::Relaxed);
        let next_track = self.next_track.load(Ordering::Relaxed);
        let pending_track = if matches!(initial_track, 0 | INITIAL_TRACK_CLOSED) {
            next_track
        } else {
            initial_track
        };
        PlaybackStatus {
            transport,
            bpm: self.bpm(),
            mixer: self.audio.as_ref().map(AudioControls::mixer_status),
            pad: self
                .pads
                .as_ref()
                .and_then(|pads| PadPlaybackStatus::decode(pads.status.read())),
            track: TrackPlaybackStatus::decode(self.track_status.read()),
            pending_track: decode_track_selection(pending_track),
            track_toggle_pending: pending_track & TOGGLE_TRACK != 0,
        }
    }

    fn next_bpm(&self) -> Option<f64> {
        match self.next_bpm.load(Ordering::Relaxed) {
            0 => None,
            value => Some(f64::from_bits(value)),
        }
    }

    pub fn publish_track_status(&self, track: Option<TrackPlaybackStatus>) {
        self.track_status
            .publish(track.map_or([0; 6], TrackPlaybackStatus::encode));
    }

    pub fn prepare_bar(&self) -> bool {
        if self.stop_next_bar.load(Ordering::Relaxed) || self.is_stopped() {
            return false;
        }
        let next_bpm = self.next_bpm.swap(0, Ordering::Relaxed);
        if next_bpm != 0 {
            self.bpm.store(next_bpm, Ordering::Relaxed);
        }
        if let Some(audio) = &self.audio {
            audio.begin_bar();
        }
        true
    }

    pub fn take_next_bar_change(&self) -> Option<NextBarChange> {
        self.next_bar_change.pop().map(NextBarChange::decode)
    }

    pub fn apply_next_bar_settings(&self, change: NextBarChange) {
        if let Some(bpm) = change.bpm {
            self.bpm.store(bpm.to_bits(), Ordering::Relaxed);
        }
        if let Some(audio) = &self.audio {
            if let Some(meter) = change.meter {
                audio.meter.store(meter as u8, Ordering::Relaxed);
            }
            if let Some(mode) = change.mode {
                audio.mode.store(mode as u8, Ordering::Relaxed);
            }
        }
    }

    pub fn emit(&self, event: SamplerEvent) {
        if let Some(events) = &self.events {
            events.push(event);
        }
    }

    pub fn audio(&self) -> io::Result<&AudioControls> {
        self.audio
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no audio writer configured"))
    }

    pub fn pads(&self) -> io::Result<&PadControls> {
        self.pads
            .as_ref()
            .filter(|pads| pads.is_configured())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "no pad sample bank configured")
            })
    }

    pub fn pad_controls(&self) -> Option<&PadControls> {
        self.pads.as_ref()
    }

    pub fn select_key(&self, key: MusicalKey) {
        self.key.store(key as u8, Ordering::Relaxed);
    }

    pub fn key(&self) -> Option<MusicalKey> {
        MusicalKey::ALL
            .get(self.key.load(Ordering::Relaxed) as usize)
            .copied()
    }

    fn track_count(&self) -> usize {
        self.track_count.load(Ordering::Acquire)
    }

    pub fn section_loop_pending(&self) -> Option<bool> {
        match self.section_loop.load(Ordering::Relaxed) {
            NO_PENDING_VALUE => None,
            enabled => Some(enabled != 0),
        }
    }

    fn next_section_jump(&self) -> Option<usize> {
        self.next_section_jump
            .load(Ordering::Relaxed)
            .checked_sub(1)
    }

    fn require_track_bank(&self) -> io::Result<()> {
        if self.track_count.load(Ordering::Acquire) == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no track bank configured",
            ));
        }
        Ok(())
    }

    fn require_section_bank(&self) -> io::Result<()> {
        if self.track_count.load(Ordering::Acquire) == 0
            && self.guide_count.load(Ordering::Acquire) == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no track or guide bank configured",
            ));
        }
        Ok(())
    }

    fn validate_guide_selection(&self, guide: Option<GuideId>) -> io::Result<()> {
        if guide.is_some_and(|id| id.0 as usize >= self.guide_count.load(Ordering::Acquire)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown guide ID",
            ));
        }
        Ok(())
    }

    fn validate_track_selection(&self, track: Option<TrackId>) -> io::Result<()> {
        self.require_track_bank()?;
        if track.is_some_and(|id| id.0 as usize >= self.track_count.load(Ordering::Acquire)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown track ID",
            ));
        }
        Ok(())
    }

    pub fn set_track_count(&self, count: usize) {
        self.track_count.store(count, Ordering::Release);
    }

    pub fn set_guide_count(&self, count: usize) {
        self.guide_count.store(count, Ordering::Release);
    }

    pub fn guide_count(&self) -> usize {
        self.guide_count.load(Ordering::Acquire)
    }

    pub fn pending_guide_selection(&self) -> Option<Option<GuideId>> {
        decode_guide_selection(self.next_guide.load(Ordering::Relaxed))
    }

    pub fn take_guide_selection(&self) -> Option<Option<GuideId>> {
        decode_guide_selection(self.next_guide.swap(0, Ordering::Relaxed))
    }

    pub fn take_section_loop(&self) -> Option<bool> {
        match self.section_loop.swap(NO_PENDING_VALUE, Ordering::Relaxed) {
            NO_PENDING_VALUE => None,
            enabled => Some(enabled != 0),
        }
    }

    pub fn take_section_jump(&self) -> Option<usize> {
        self.next_section_jump
            .swap(0, Ordering::Relaxed)
            .checked_sub(1)
    }

    pub fn take_jump_next(&self) -> Option<usize> {
        self.jump_next.swap(0, Ordering::Relaxed).checked_sub(1)
    }

    fn queue_initial_track(&self, update: impl Fn(u64) -> u64) -> bool {
        let mut pending = self.initial_track.load(Ordering::Relaxed);
        while pending != INITIAL_TRACK_CLOSED {
            match self.initial_track.compare_exchange(
                pending,
                update(pending),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(current) => pending = current,
            }
        }
        false
    }

    pub fn take_track_selection(&self, started: bool) -> (Option<Option<TrackId>>, bool) {
        let selection = if started {
            self.next_track.swap(0, Ordering::Relaxed)
        } else {
            self.initial_track
                .swap(INITIAL_TRACK_CLOSED, Ordering::Relaxed)
        };
        (
            decode_track_selection(selection).map(TrackSelection::track),
            selection != INITIAL_TRACK_CLOSED && selection & TOGGLE_TRACK != 0,
        )
    }

    pub fn take_track_start(&self) -> Option<TrackStart> {
        self.track_start.pop().map(TrackStart::decode)
    }

    pub fn apply_track_start(&self, start: TrackStart) -> io::Result<()> {
        self.bpm.store(start.bpm.to_bits(), Ordering::Relaxed);
        self.audio()?
            .meter
            .store(start.meter as u8, Ordering::Relaxed);
        self.audio()?.set_muted(MixerChannel::Track, !start.audible);
        self.select_key(start.key);
        Ok(())
    }
}

fn decode_track_selection(value: u64) -> Option<TrackSelection> {
    if value == INITIAL_TRACK_CLOSED {
        return None;
    }
    match value & !TOGGLE_TRACK {
        0 => None,
        1 => Some(TrackSelection::Clear),
        value => Some(TrackSelection::Select(TrackId((value - 2) as u32))),
    }
}

fn decode_guide_selection(value: u64) -> Option<Option<GuideId>> {
    match value {
        0 => None,
        GUIDE_SELECTION_CLEAR => Some(None),
        value => Some(Some(GuideId((value - 2) as u32))),
    }
}

pub struct PadControls {
    count: AtomicUsize,
    writer: AtomicUsize,
    producers: Mutex<()>,
    queue: RtQueue<PAD_COMMAND_CAPACITY, 1>,
    status: AtomicSnapshot<8>,
}

impl PadControls {
    pub fn new(count: usize) -> Self {
        Self {
            count: AtomicUsize::new(count),
            writer: AtomicUsize::new(0),
            producers: Mutex::new(()),
            queue: RtQueue::new(),
            status: AtomicSnapshot::new(),
        }
    }

    fn send(&self, message: TonicPadMessage) -> io::Result<()> {
        let count = self.count.load(Ordering::Acquire);
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no pad sample bank configured",
            ));
        }
        message.validate()?;
        if message.pad().is_some_and(|pad| pad.0 as usize >= count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown pad ID",
            ));
        }
        let _producer = self
            .producers
            .lock()
            .map_err(|_| io::Error::other("pad command queue poisoned"))?;
        if !self.queue.push([message.encode()]) {
            return Err(pad_queue_full());
        }
        Ok(())
    }

    pub fn set_count(&self, count: usize) {
        self.count.store(count, Ordering::Release);
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    fn is_configured(&self) -> bool {
        self.count() > 0
    }

    pub fn receive(&self) -> Option<TonicPadMessage> {
        self.queue
            .pop()
            .map(|[value]| TonicPadMessage::decode(value))
    }

    pub fn writer(&self) -> usize {
        self.writer.load(Ordering::Relaxed)
    }

    pub fn publish_status(&self, pad: PadPlaybackStatus) {
        self.status.publish(pad.encode());
    }
}

fn pad_queue_full() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "pad command queue is full")
}

fn stopped_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped")
}

pub struct AudioControls {
    sample_rate: u32,
    writer_count: usize,
    has_hard_sample: AtomicBool,
    has_soft_sample: AtomicBool,
    meter: AtomicU8,
    mode: AtomicU8,
    click_volume: AtomicU32,
    muted_channels: AtomicU8,
    guide_volume: AtomicU32,
    track_volume: AtomicU32,
    click_writer: AtomicUsize,
    guide_writer: AtomicUsize,
    track_writer: AtomicUsize,
    next_meter: AtomicU8,
    next_mode: AtomicU8,
    cue_count: AtomicUsize,
    count_in_next_bar: AtomicU64,
}

impl AudioControls {
    pub fn new(
        sample_rate: u32,
        writer_count: usize,
        meter: Meter,
        mode: Mode,
        has_hard_sample: bool,
        has_soft_sample: bool,
        cue_count: usize,
    ) -> io::Result<Self> {
        let audio = Self {
            sample_rate,
            writer_count,
            has_hard_sample: AtomicBool::new(has_hard_sample),
            has_soft_sample: AtomicBool::new(has_soft_sample),
            meter: AtomicU8::new(meter as u8),
            mode: AtomicU8::new(mode as u8),
            click_volume: AtomicU32::new(1.0_f32.to_bits()),
            muted_channels: AtomicU8::new(0),
            guide_volume: AtomicU32::new(1.0_f32.to_bits()),
            track_volume: AtomicU32::new(1.0_f32.to_bits()),
            click_writer: AtomicUsize::new(0),
            guide_writer: AtomicUsize::new(0),
            track_writer: AtomicUsize::new(0),
            next_meter: AtomicU8::new(NO_PENDING_VALUE),
            next_mode: AtomicU8::new(NO_PENDING_VALUE),
            cue_count: AtomicUsize::new(cue_count),
            count_in_next_bar: AtomicU64::new(0),
        };
        audio.validate_mode(mode)?;
        Ok(audio)
    }

    fn begin_bar(&self) {
        for (next, current) in [
            (&self.next_meter, &self.meter),
            (&self.next_mode, &self.mode),
        ] {
            let value = next.swap(NO_PENDING_VALUE, Ordering::Relaxed);
            if value != NO_PENDING_VALUE {
                current.store(value, Ordering::Relaxed);
            }
        }
    }

    fn validate_mode(&self, mode: Mode) -> io::Result<()> {
        if self.supports_mode(mode) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "click sample must contain at least one frame",
            ))
        }
    }

    fn supports_mode(&self, mode: Mode) -> bool {
        Self::supports_samples(
            mode,
            self.has_hard_sample.load(Ordering::Relaxed),
            self.has_soft_sample.load(Ordering::Relaxed),
        )
    }

    fn supports_samples(mode: Mode, has_hard_sample: bool, has_soft_sample: bool) -> bool {
        match (has_hard_sample, has_soft_sample) {
            (true, false) => mode == Mode::Hard,
            (false, true) => mode == Mode::Soft,
            _ => true,
        }
    }

    pub fn validate_sample_presence(
        &self,
        has_hard_sample: bool,
        has_soft_sample: bool,
    ) -> io::Result<()> {
        let mode = self.mode();
        if Self::supports_samples(mode, has_hard_sample, has_soft_sample) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the selected click mode requires available click samples",
            ))
        }
    }

    pub fn set_sample_presence(&self, has_hard_sample: bool, has_soft_sample: bool) {
        self.has_hard_sample
            .store(has_hard_sample, Ordering::Relaxed);
        self.has_soft_sample
            .store(has_soft_sample, Ordering::Relaxed);
    }

    pub fn set_cue_count(&self, cue_count: usize) {
        self.cue_count.store(cue_count, Ordering::Relaxed);
    }

    fn cycle_mode(&self) {
        let modes = [Mode::Soft, Mode::Hard, Mode::Weighted];
        let mut current = self.mode.load(Ordering::Relaxed);
        loop {
            let Some(next) = (1..=modes.len())
                .map(|step| modes[(usize::from(current) + step) % modes.len()])
                .find(|&mode| self.supports_mode(mode))
            else {
                return;
            };
            match self.mode.compare_exchange_weak(
                current,
                next as u8,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn meter(&self) -> Meter {
        match self.meter.load(Ordering::Relaxed) {
            value if value == Meter::SixEight as u8 => Meter::SixEight,
            _ => Meter::FourFourEighths,
        }
    }

    fn next_meter(&self) -> Option<Meter> {
        match self.next_meter.load(Ordering::Relaxed) {
            NO_PENDING_VALUE => None,
            value if value == Meter::SixEight as u8 => Some(Meter::SixEight),
            _ => Some(Meter::FourFourEighths),
        }
    }

    fn next_mode(&self) -> Option<Mode> {
        match self.next_mode.load(Ordering::Relaxed) {
            NO_PENDING_VALUE => None,
            value if value == Mode::Soft as u8 => Some(Mode::Soft),
            value if value == Mode::Hard as u8 => Some(Mode::Hard),
            _ => Some(Mode::Weighted),
        }
    }

    pub fn pending_count_in(&self) -> Option<PendingCountIn> {
        match self.count_in_next_bar.load(Ordering::Relaxed) {
            0 => None,
            1 => Some(PendingCountIn::Plain),
            pending => Some(PendingCountIn::Section(CueId((pending - 2) as u32))),
        }
    }

    fn volume(&self, channel: MixerChannel) -> f32 {
        let value = match channel {
            MixerChannel::Click => &self.click_volume,
            MixerChannel::Guide => &self.guide_volume,
            MixerChannel::Track => &self.track_volume,
            MixerChannel::Pad => unreachable!(),
        };
        f32::from_bits(value.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    fn writer(&self, channel: MixerChannel) -> usize {
        let value = match channel {
            MixerChannel::Click => &self.click_writer,
            MixerChannel::Guide => &self.guide_writer,
            MixerChannel::Track => &self.track_writer,
            MixerChannel::Pad => unreachable!(),
        };
        value.load(Ordering::Relaxed)
    }

    fn queue_count_in(&self, count_in: CountIn) -> io::Result<()> {
        let pending = match count_in {
            CountIn::Plain => 1,
            CountIn::Section(_) if self.cue_count.load(Ordering::Relaxed) == 0 => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no cue bank configured",
                ));
            }
            CountIn::Section(id) if id.0 as usize >= self.cue_count.load(Ordering::Relaxed) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unknown cue ID",
                ));
            }
            CountIn::Section(id) => u64::from(id.0) + 2,
        };
        self.count_in_next_bar.store(pending, Ordering::Relaxed);
        Ok(())
    }

    pub fn take_count_in(&self) -> Option<CountIn> {
        match self.count_in_next_bar.swap(0, Ordering::Relaxed) {
            0 => None,
            1 => Some(CountIn::Plain),
            pending => Some(CountIn::Section(CueId((pending - 2) as u32))),
        }
    }

    pub fn volumes(&self) -> (f32, f32, f32) {
        let muted_channels = self.muted_channels.load(Ordering::Relaxed);
        let gain = |channel: MixerChannel, level: &AtomicU32| {
            if muted_channels & channel.mask() == 0 {
                f32::from_bits(level.load(Ordering::Relaxed))
            } else {
                0.0
            }
        };
        (
            gain(MixerChannel::Click, &self.click_volume),
            gain(MixerChannel::Guide, &self.guide_volume),
            gain(MixerChannel::Track, &self.track_volume),
        )
    }

    pub fn is_muted(&self, channel: MixerChannel) -> bool {
        self.muted_channels.load(Ordering::Relaxed) & channel.mask() != 0
    }

    fn set_muted(&self, channel: MixerChannel, muted: bool) {
        if muted {
            self.muted_channels
                .fetch_or(channel.mask(), Ordering::Relaxed);
        } else {
            self.muted_channels
                .fetch_and(!channel.mask(), Ordering::Relaxed);
        }
    }

    fn validate_writer(&self, index: usize) -> io::Result<()> {
        if index >= self.writer_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "writer index must be in the audio writer list",
            ));
        }
        Ok(())
    }

    fn mixer_status(&self) -> MixerStatus {
        let muted_channels = self.muted_channels.load(Ordering::Relaxed);
        MixerStatus {
            meter: self.meter(),
            mode: self.mode(),
            click_volume: f32::from_bits(self.click_volume.load(Ordering::Relaxed)),
            guide_enabled: muted_channels & MixerChannel::Guide.mask() == 0,
            guide_volume: f32::from_bits(self.guide_volume.load(Ordering::Relaxed)),
            track_volume: f32::from_bits(self.track_volume.load(Ordering::Relaxed)),
            muted_channels,
        }
    }

    pub fn writers(&self) -> [usize; 3] {
        [
            self.click_writer.load(Ordering::Relaxed),
            self.guide_writer.load(Ordering::Relaxed),
            self.track_writer.load(Ordering::Relaxed),
        ]
    }

    pub fn mode(&self) -> Mode {
        match self.mode.load(Ordering::Relaxed) {
            value if value == Mode::Soft as u8 => Mode::Soft,
            value if value == Mode::Hard as u8 => Mode::Hard,
            _ => Mode::Weighted,
        }
    }
}

fn next_bar_pending() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "a coordinated next-bar change is already pending",
    )
}

fn validate_next_bar_change(change: NextBarChange, sample_rate: Option<u32>) -> io::Result<()> {
    if let Some(bpm) = change.bpm {
        validate_bpm(bpm, sample_rate)?;
    }
    if change.track == Some(TrackSelection::Clear) && change.section.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot jump to a section while clearing the track",
        ));
    }
    Ok(())
}

fn validate_volume(volume: f32) -> io::Result<()> {
    if !(0.0..=1.0).contains(&volume) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "volume must be between 0.0 and 1.0",
        ));
    }
    Ok(())
}

pub fn click_interval(bpm: f64, sample_rate: u32) -> f64 {
    f64::from(sample_rate) * 60.0 / (bpm * 2.0)
}

pub fn shortest_click_interval(sample_rate: u32) -> usize {
    click_interval(MAX_BPM, sample_rate).floor().max(1.0) as usize
}

pub fn validate_bpm(bpm: f64, sample_rate: Option<u32>) -> io::Result<()> {
    if !(MIN_BPM..=MAX_BPM).contains(&bpm) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "tempo must be between 20 and 400 BPM",
        ));
    }
    if sample_rate.is_some_and(|rate| click_interval(bpm, rate) < 1.0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "output sample rate is too low for the requested tempo",
        ));
    }
    Ok(())
}
