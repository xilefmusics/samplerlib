mod control;
mod cue;
mod devices;
mod guide;
mod pad_worker;
mod renderer;
mod rt_queue;
mod scheduled;
mod status;
mod tonic;
mod track;

pub use control::Controls;
pub use control::{
    PendingCountIn, SamplerController, SamplerMessage, SamplerMessageQueue, SamplerSender,
    TransportState,
};
pub use cue::{CueBank, CueConfig, CueId};
pub use devices::AudioDevice;
pub use guide::{GuideBank, GuideConfig, GuideId, GuideSection};
pub use scheduled::{
    NextBarChange, SamplerEvent, SamplerEventReceiver, SectionJump, SectionJumpError,
    TrackSelection,
};
pub use status::{
    MixerChannel, MixerStatus, PadPlaybackStatus, PlaybackStatus, TrackPhase, TrackPlaybackStatus,
    TrackSectionPosition,
};
pub use tonic::{
    LoopCrossfade, MusicalKey, PadConfig, PadId, PadSampleBank, TonicPadEqConfig, TonicPadMessage,
};
pub use track::{TrackBank, TrackConfig, TrackId, TrackSection};

use crate::sample::{Sample, SamplePack, DEFAULT_SAMPLE_PACK};
use control::{validate_bpm, AudioControls, PadControls};
#[cfg(test)]
use devices::AudioDeviceWriter;
use devices::{default_output_device, list_audio_devices, AudioOutputManager};
use pad_worker::{PadLoader, PadUpdate, PadWorker, TrackLoader, TrackUpdate};
use renderer::{MultiWriterRenderer, Renderer, RendererLoader, RendererUpdate};
use std::error::Error;
use std::io;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

pub const BUFFER_FRAMES: usize = 128;
#[cfg(all(feature = "wasm", target_arch = "wasm32"))]
pub const DEFAULT_OUTPUT_BUFFER_FRAMES: u32 = 2_048;
#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
pub const DEFAULT_OUTPUT_BUFFER_FRAMES: u32 = BUFFER_FRAMES as u32;
const INTERNAL_RENDER_RATE: u32 = 48_000;
pub type StereoBuffer = [[f32; 2]; BUFFER_FRAMES];
pub type PlaybackError = Box<dyn Error + Send + Sync>;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AudioOutputRoute {
    pub device_id: Option<String>,
    pub channel_start: u16,
}

pub trait BufferedStereoWriter {
    type Playback: 'static;

    fn sample_rate(&self) -> u32;

    fn start(
        self,
        render: impl FnMut(&mut StereoBuffer) + Send + 'static,
    ) -> Result<Self::Playback, PlaybackError>;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Meter {
    #[default]
    FourFourEighths,
    SixEight,
}

impl Meter {
    pub fn eighth_notes_per_bar(self) -> usize {
        self.pattern().len()
    }

    fn pattern(self) -> &'static [usize] {
        match self {
            Self::FourFourEighths => &[0, 1, 0, 1, 0, 1, 0, 1],
            Self::SixEight => &[0, 1, 1, 0, 1, 1],
        }
    }

    fn count_in_pattern(self) -> &'static [usize] {
        match self {
            Self::FourFourEighths => &[1, 0, 2, 0, 3, 0, 4, 0],
            Self::SixEight => &[1, 2, 3, 2, 3, 3],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    Soft,
    Hard,
    #[default]
    Weighted,
}

pub struct Sampler {
    controls: Arc<Controls>,
    stop: Receiver<()>,
    events: Option<SamplerEventReceiver>,
    _pad_worker: Option<PadWorker>,
    track_loader: Option<TrackLoader>,
    pad_loader: Option<PadLoader>,
    renderer_loader: Option<RendererLoader>,
    cue_matcher: Mutex<Option<cue::CueMatcher>>,
    registries: Mutex<SamplerRegistries>,
    pad_eq_config: Mutex<TonicPadEqConfig>,
    output_manager: Option<AudioOutputManager>,
    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    routed_output_managers: Vec<AudioOutputManager>,
    #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
    wasm_timeline: Option<Arc<Mutex<pad_worker::Timeline>>>,
}

#[derive(Default)]
struct SamplerRegistries {
    tracks: Vec<TrackConfig>,
    guides: Vec<GuideConfig>,
    cues: Vec<CueConfig>,
    pads: Vec<PadConfig>,
}

struct ManagedOutput;

impl BufferedStereoWriter for ManagedOutput {
    type Playback = ();

    fn sample_rate(&self) -> u32 {
        INTERNAL_RENDER_RATE
    }

    fn start(
        self,
        _: impl FnMut(&mut StereoBuffer) + Send + 'static,
    ) -> Result<Self::Playback, PlaybackError> {
        Err(io::Error::other("managed output must be started by the sampler").into())
    }
}

impl Sampler {
    pub fn new() -> Result<Self, PlaybackError> {
        Self::new_with_output_buffer_frames(DEFAULT_OUTPUT_BUFFER_FRAMES)
    }

    pub fn new_with_output_buffer_frames(output_buffer_frames: u32) -> Result<Self, PlaybackError> {
        let device = default_output_device().ok_or("no default audio output device found")?;
        SamplerOptions::<ManagedOutput> {
            audio_writers: Vec::new(),
            managed_device: Some(device),
            audio_outputs: Vec::new(),
            output_buffer_frames,
            bpm: 120.0,
            meter: Meter::default(),
            mode: Mode::default(),
            sample_pack: None,
            pad_bank: Some(PadSampleBank::empty()),
            pad_eq: TonicPadEqConfig::default(),
            track_bank: None,
            guide_bank: None,
            cue_bank: None,
            message_queue: None,
            events: true,
        }
        .start()
        .map(|(sampler, _)| sampler)
    }

    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    pub fn new_with_audio_output_routes(
        routes: [AudioOutputRoute; 4],
    ) -> Result<Self, PlaybackError> {
        Self::new_with_audio_output_routes_and_buffer_frames(routes, DEFAULT_OUTPUT_BUFFER_FRAMES)
    }

    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    pub fn new_with_audio_output_routes_and_buffer_frames(
        routes: [AudioOutputRoute; 4],
        output_buffer_frames: u32,
    ) -> Result<Self, PlaybackError> {
        let audio_outputs = routes
            .into_iter()
            .map(resolve_audio_output_route)
            .collect::<Result<Vec<_>, _>>()?;
        let (sampler, _) = SamplerOptions::<ManagedOutput> {
            audio_writers: Vec::new(),
            managed_device: None,
            audio_outputs,
            output_buffer_frames,
            bpm: 120.0,
            meter: Meter::default(),
            mode: Mode::default(),
            sample_pack: None,
            pad_bank: Some(PadSampleBank::empty()),
            pad_eq: TonicPadEqConfig::default(),
            track_bank: None,
            guide_bank: None,
            cue_bank: None,
            message_queue: None,
            events: true,
        }
        .start()?;
        let controller = sampler.get_controller();
        controller.set_click_writer(0)?;
        controller.set_pad_writer(1)?;
        controller.set_guide_writer(2)?;
        controller.set_track_writer(3)?;
        Ok(sampler)
    }
}

impl Sampler {
    fn process_pending_updates(&self) {
        #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
        if let Some(timeline) = &self.wasm_timeline {
            timeline
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .apply_pending_updates(&self.controls);
        }
    }

    pub fn get_controller(&self) -> SamplerController {
        SamplerController {
            controls: Arc::downgrade(&self.controls),
        }
    }

    pub fn sender(&self) -> SamplerSender {
        SamplerSender {
            controls: Arc::downgrade(&self.controls),
        }
    }

    pub fn playback_status(&self) -> PlaybackStatus {
        self.controls.playback_status()
    }

    pub fn list_audio_devices(&self) -> Result<Vec<AudioDevice>, cpal::Error> {
        Ok(list_audio_devices()?
            .into_iter()
            .filter(|device| device.output_channel_count().is_ok())
            .collect())
    }

    pub fn set_audio_device(&self, device: &AudioDevice) -> io::Result<()> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        self.output_manager
            .as_ref()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "audio output is unavailable")
            })?
            .set_device(device)
    }

    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    pub fn set_audio_output_route(&self, index: usize, route: AudioOutputRoute) -> io::Result<()> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        let (device, channel_start) = resolve_audio_output_route(route)
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.routed_output_managers
            .get(index)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unknown audio output"))?
            .set_output_route(&device, channel_start)
    }

    pub fn list_tracks(&self) -> io::Result<Vec<TrackConfig>> {
        Ok(self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?
            .tracks
            .clone())
    }

    pub fn list_guides(&self) -> io::Result<Vec<GuideConfig>> {
        Ok(self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?
            .guides
            .clone())
    }

    pub fn list_cues(&self) -> io::Result<Vec<CueConfig>> {
        Ok(self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?
            .cues
            .clone())
    }

    pub fn list_pads(&self) -> io::Result<Vec<PadConfig>> {
        Ok(self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?
            .pads
            .clone())
    }

    pub fn tonic_pad_eq_config(&self) -> io::Result<TonicPadEqConfig> {
        self.pad_eq_config
            .lock()
            .map(|config| *config)
            .map_err(|_| io::Error::other("pad EQ config poisoned"))
    }

    pub fn wait_for_stop(self) -> Result<(), PlaybackError> {
        self.stop.recv()?;
        Ok(())
    }

    pub fn try_wait_for_stop(&self) -> Result<bool, PlaybackError> {
        match self.stop.try_recv() {
            Ok(()) => Ok(true),
            Err(mpsc::TryRecvError::Empty) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn take_events(&mut self) -> Option<SamplerEventReceiver> {
        self.events.take()
    }

    pub fn attach_message_queue(&self, queue: SamplerMessageQueue) -> io::Result<()> {
        queue.attach(&self.controls)
    }

    pub fn set_sample_pack(&self, sample_pack: SamplePack) -> io::Result<()> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        let has_hard_sample = sample_pack.click_hard.frames() > 0;
        let has_soft_sample = sample_pack.click_soft.frames() > 0;
        self.controls
            .audio()?
            .validate_sample_presence(has_hard_sample, has_soft_sample)?;
        let loader = self.renderer_loader.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "sample updates are unavailable")
        })?;
        let (response, result) = mpsc::sync_channel(1);
        loader
            .send(RendererUpdate::SetSamplePack(sample_pack, response))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))?;
        self.process_pending_updates();
        result
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))??;
        self.controls
            .audio()?
            .set_sample_presence(has_hard_sample, has_soft_sample);
        Ok(())
    }

    pub fn set_tonic_pad_eq_config(&self, config: TonicPadEqConfig) -> io::Result<()> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        config.validate()?;
        let mut current_config = self
            .pad_eq_config
            .lock()
            .map_err(|_| io::Error::other("pad EQ config poisoned"))?;
        let loader = self.pad_loader.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "pad updates are unavailable")
        })?;
        let (response, result) = mpsc::sync_channel(1);
        loader
            .send(PadUpdate::SetEq(config, response))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))?;
        self.process_pending_updates();
        result
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))??;
        *current_config = config;
        Ok(())
    }

    pub fn load_tracks(
        &self,
        configs: impl IntoIterator<Item = TrackConfig>,
    ) -> io::Result<Vec<TrackId>> {
        self.load_track_bank(TrackBank::load(configs)?)
    }

    pub fn register_track(&self, config: TrackConfig, sample: Sample) -> io::Result<TrackId> {
        self.load_track_bank(TrackBank::from_sample(config, sample)?)?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("registered track was not added"))
    }

    pub fn load_track_bank(&self, bank: TrackBank) -> io::Result<Vec<TrackId>> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        let loader = self.track_loader.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "runtime track loading requires an audio writer",
            )
        })?;
        let configs: Vec<_> = bank.configs().cloned().collect();
        let mut registries = self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?;
        let cue_matcher = self
            .cue_matcher
            .lock()
            .map_err(|_| io::Error::other("cue matcher poisoned"))?;
        let addition = track::TrackBankAddition::new(bank, cue_matcher.as_ref());
        let (response, result) = mpsc::sync_channel(1);
        loader
            .send(TrackUpdate::Add(addition, response))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))?;
        self.process_pending_updates();
        let ids = result
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))??;
        registries.tracks.extend(configs);
        Ok(ids)
    }

    pub fn load_guides(
        &self,
        configs: impl IntoIterator<Item = GuideConfig>,
    ) -> io::Result<Vec<GuideId>> {
        self.load_guide_bank(GuideBank::load(configs)?)
    }

    pub fn register_guide(&self, config: GuideConfig) -> io::Result<GuideId> {
        self.load_guides([config])?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("registered guide was not added"))
    }

    pub fn load_guide_bank(&self, bank: GuideBank) -> io::Result<Vec<GuideId>> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        let loader = self.renderer_loader.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "runtime guide loading requires an audio writer",
            )
        })?;
        let configs: Vec<_> = bank.configs().cloned().collect();
        let mut registries = self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?;
        let cue_matcher = self
            .cue_matcher
            .lock()
            .map_err(|_| io::Error::other("cue matcher poisoned"))?;
        let addition = guide::GuideBankAddition::new(bank, cue_matcher.as_ref());
        let (response, result) = mpsc::sync_channel(1);
        loader
            .send(RendererUpdate::AddGuides(addition, response))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))?;
        self.process_pending_updates();
        let ids = result
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))??;
        registries.guides.extend(configs);
        Ok(ids)
    }

    pub fn load_cues(
        &self,
        configs: impl IntoIterator<Item = CueConfig>,
    ) -> io::Result<Vec<CueId>> {
        self.register_sampler_cue_bank(CueBank::load(configs)?)
    }

    pub fn register_cue(&self, config: CueConfig, sample: Sample) -> io::Result<CueId> {
        self.register_sampler_cue_bank(CueBank::from_sample(config, sample)?)?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("registered cue was not added"))
    }

    pub fn register_cue_bank(&self, bank: crate::cuebank::CueBank) -> io::Result<Vec<CueId>> {
        self.register_sampler_cue_bank(CueBank::from_cuebank(bank)?)
    }

    fn register_sampler_cue_bank(&self, bank: CueBank) -> io::Result<Vec<CueId>> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        let loader = self.renderer_loader.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "cue updates are unavailable")
        })?;
        let count = bank.len();
        let configs: Vec<_> = bank.configs().cloned().collect();
        let last_id = count
            .checked_sub(1)
            .and_then(|index| u32::try_from(index).ok());
        let addition_matcher = bank.matcher();
        let mut registries = self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?;
        let mut cue_matcher = self
            .cue_matcher
            .lock()
            .map_err(|_| io::Error::other("cue matcher poisoned"))?;
        let (response, result) = mpsc::sync_channel(1);
        loader
            .send(RendererUpdate::AddCues(bank, response))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))?;
        self.process_pending_updates();
        let offset = result
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))??;
        if last_id
            .and_then(|last_id| offset.checked_add(last_id as usize))
            .and_then(|last_id| u32::try_from(last_id).ok())
            .is_none()
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "too many cues"));
        }
        let shifted_matcher = addition_matcher.offset(offset)?;
        if let Some(existing) = cue_matcher.as_mut() {
            existing.append(shifted_matcher);
        } else {
            *cue_matcher = Some(shifted_matcher);
        }
        self.controls.audio()?.set_cue_count(offset + count);
        let ids: Vec<_> = (0..count)
            .map(|index| CueId((offset + index) as u32))
            .collect();
        registries.cues.extend(configs);
        Ok(ids)
    }

    pub fn load_pads(
        &self,
        configs: impl IntoIterator<Item = PadConfig>,
    ) -> io::Result<Vec<PadId>> {
        let loader = self.pad_loader()?;
        let bank = PadSampleBank::load(configs)?;
        self.send_pad_bank(loader, bank)
    }

    pub fn register_pad(&self, config: PadConfig, sample: Sample) -> io::Result<PadId> {
        let loader = self.pad_loader()?;
        let bank = PadSampleBank::from_sample(config, sample)?;
        self.send_pad_bank(loader, bank)?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("registered pad was not added"))
    }

    fn pad_loader(&self) -> io::Result<&PadLoader> {
        if self.controls.is_stopped() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "sampler has stopped",
            ));
        }
        let loader = self.pad_loader.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "pad updates are unavailable")
        })?;
        Ok(loader)
    }

    fn send_pad_bank(&self, loader: &PadLoader, bank: PadSampleBank) -> io::Result<Vec<PadId>> {
        let configs: Vec<_> = bank.configs().cloned().collect();
        let mut registries = self
            .registries
            .lock()
            .map_err(|_| io::Error::other("sampler registry poisoned"))?;
        let (response, result) = mpsc::sync_channel(1);
        loader
            .send(PadUpdate::Add(bank, response))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))?;
        self.process_pending_updates();
        let ids = result
            .recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "sampler has stopped"))??;
        registries.pads.extend(configs);
        Ok(ids)
    }
}

struct SamplerOptions<W> {
    audio_writers: Vec<W>,
    managed_device: Option<AudioDevice>,
    audio_outputs: Vec<(AudioDevice, u16)>,
    output_buffer_frames: u32,
    bpm: f64,
    meter: Meter,
    mode: Mode,
    sample_pack: Option<SamplePack>,
    pad_bank: Option<PadSampleBank>,
    pad_eq: TonicPadEqConfig,
    track_bank: Option<TrackBank>,
    guide_bank: Option<GuideBank>,
    cue_bank: Option<CueBank>,
    message_queue: Option<SamplerMessageQueue>,
    events: bool,
}

#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
fn resolve_audio_output_route(
    route: AudioOutputRoute,
) -> Result<(AudioDevice, u16), PlaybackError> {
    let device = if let Some(device_id) = route.device_id.filter(|id| !id.is_empty()) {
        list_audio_devices()?
            .into_iter()
            .filter(|device| device.output_channel_count().is_ok())
            .find(|device| device.id().ok().as_deref() == Some(device_id.as_str()))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "audio output is unavailable"))?
    } else {
        default_output_device().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no audio output is available")
        })?
    };
    Ok((device, route.channel_start))
}

impl<W: BufferedStereoWriter> SamplerOptions<W> {
    fn start(self) -> Result<(Sampler, Vec<Box<dyn std::any::Any>>), PlaybackError> {
        let mut managed_device = self.managed_device;
        let output_buffer_frames = self.output_buffer_frames;
        if self.audio_writers.is_empty()
            && managed_device.is_none()
            && self.audio_outputs.is_empty()
        {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "no output writer configured").into(),
            );
        }
        let rates: Vec<_> = if managed_device.is_some() {
            vec![INTERNAL_RENDER_RATE]
        } else if !self.audio_outputs.is_empty() {
            self.audio_outputs
                .iter()
                .map(|(device, channel_start)| {
                    device
                        .buffered_stereo_writer_at_channel_start(
                            output_buffer_frames,
                            *channel_start,
                        )
                        .map(|writer| writer.sample_rate())
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            self.audio_writers
                .iter()
                .map(BufferedStereoWriter::sample_rate)
                .collect()
        };
        let min_rate = rates.iter().copied().min();
        let track_count = self.track_bank.as_ref().map_or(0, TrackBank::len);
        let guide_count = self.guide_bank.as_ref().map_or(0, GuideBank::len);
        let cue_count = self.cue_bank.as_ref().map_or(0, CueBank::len);
        let registries = SamplerRegistries {
            tracks: self
                .track_bank
                .as_ref()
                .map(|bank| bank.configs().cloned().collect())
                .unwrap_or_default(),
            guides: self
                .guide_bank
                .as_ref()
                .map(|bank| bank.configs().cloned().collect())
                .unwrap_or_default(),
            cues: self
                .cue_bank
                .as_ref()
                .map(|bank| bank.configs().cloned().collect())
                .unwrap_or_default(),
            pads: self
                .pad_bank
                .as_ref()
                .map(|bank| bank.configs().cloned().collect())
                .unwrap_or_default(),
        };
        let has_pad_bank = self.pad_bank.is_some();
        if track_count != 0 && min_rate.is_none_or(|rate| rate == 0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tracks require audio writers with nonzero sample rates",
            )
            .into());
        }
        if self.pad_bank.is_some() {
            if min_rate.is_none_or(|rate| rate == 0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "pads require audio writers with nonzero sample rates",
                )
                .into());
            }
            self.pad_eq.validate()?;
        }
        if cue_count != 0 && min_rate.is_none_or(|rate| rate == 0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cues require audio writers with nonzero sample rates",
            )
            .into());
        }
        validate_bpm(self.bpm, min_rate)?;
        let pack = self.sample_pack.as_ref().unwrap_or(&DEFAULT_SAMPLE_PACK);
        let audio_controls = min_rate
            .map(|rate| {
                AudioControls::new(
                    rate,
                    rates.len(),
                    self.meter,
                    self.mode,
                    pack.click_hard.frames() > 0,
                    pack.click_soft.frames() > 0,
                    cue_count,
                )
            })
            .transpose()?;
        let cue_matcher = self.cue_bank.as_ref().map(CueBank::matcher);
        let mut renderer = rates
            .iter()
            .copied()
            .max()
            .map(|rate| {
                Renderer::new(
                    pack,
                    rate,
                    self.track_bank,
                    self.guide_bank,
                    self.cue_bank.as_ref(),
                )
            })
            .transpose()?;
        let (track_loader, track_updates) = mpsc::channel();
        let (renderer_loader, renderer_updates) = mpsc::channel();
        let (pad_loader, pad_updates) = mpsc::channel();
        if let Some(renderer) = &mut renderer {
            renderer.set_track_updates(track_updates);
            renderer.set_renderer_updates(renderer_updates);
        }
        let (stop_sender, stop) = mpsc::channel();
        let events = self
            .events
            .then(|| Arc::new(scheduled::PlaybackEvents::default()));
        let controls = Arc::new(Controls::new(
            self.bpm,
            audio_controls,
            self.pad_bank
                .as_ref()
                .map(|bank| PadControls::new(bank.len())),
            track_count,
            guide_count,
            stop_sender,
            events.clone(),
        ));
        if let Some(queue) = self.message_queue {
            queue.attach(&controls)?;
        }
        let mut audio = Vec::with_capacity(rates.len());
        let mut output_manager = None;
        #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
        let mut routed_output_managers = Vec::with_capacity(self.audio_outputs.len());
        #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
        let mut audio_outputs = self.audio_outputs;
        #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
        let wasm_timeline = {
            let device = managed_device
                .take()
                .ok_or_else(|| io::Error::other("WebAssembly output requires a WebAudio device"))?;
            let renderer = renderer
                .take()
                .ok_or_else(|| io::Error::other("WebAssembly output requires a renderer"))?;
            let rate = renderer.sample_rate();
            let bandwidth_rate = min_rate.unwrap_or(INTERNAL_RENDER_RATE);
            let pads = self.pad_bank.and_then(|bank| {
                (!bank.is_empty())
                    .then(|| tonic::PadEngine::new(bank, rate, bandwidth_rate, self.pad_eq))
            });
            let timeline = Arc::new(Mutex::new(pad_worker::Timeline::new(
                renderer,
                pads,
                rates.len(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                pad_updates,
                self.pad_eq,
                bandwidth_rate,
            )));
            let output_timeline = Arc::clone(&timeline);
            let output_controls = Arc::clone(&controls);
            let render: Box<dyn FnMut(&mut StereoBuffer) + Send> = Box::new(move |buffer| {
                output_timeline
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .render_block(buffer, &output_controls);
            });
            output_manager = Some(AudioOutputManager::start(
                device,
                0,
                output_buffer_frames,
                INTERNAL_RENDER_RATE,
                render,
                None,
            )?);
            Some(timeline)
        };
        #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
        let pad_worker = if let Some(bank) = self.pad_bank {
            let output_rates = rates.clone();
            let renderer = renderer.expect("pads require a renderer");
            let pads = (!bank.is_empty()).then(|| {
                tonic::PadEngine::new(bank, renderer.sample_rate(), min_rate.unwrap(), self.pad_eq)
            });
            let (worker, mut readers) = PadWorker::start_with_banks(
                renderer,
                pads,
                rates,
                Arc::clone(&controls),
                pad_updates,
                self.pad_eq,
                min_rate.unwrap(),
            )?;
            if !audio_outputs.is_empty() {
                for (output, ((device, channel_start), mut reader)) in
                    audio_outputs.drain(..).zip(readers).enumerate()
                {
                    let controls = Arc::clone(&controls);
                    let render_ahead = reader.render_ahead();
                    let render: Box<dyn FnMut(&mut StereoBuffer) + Send> =
                        Box::new(move |buffer| reader.render(buffer, &controls));
                    routed_output_managers.push(AudioOutputManager::start(
                        device,
                        channel_start,
                        output_buffer_frames,
                        output_rates[output],
                        render,
                        Some(render_ahead),
                    )?);
                }
            } else if let Some(device) = managed_device.take() {
                let mut reader = readers.pop().expect("managed output requires one reader");
                let controls = Arc::clone(&controls);
                let render_ahead = reader.render_ahead();
                let render: Box<dyn FnMut(&mut StereoBuffer) + Send> =
                    Box::new(move |buffer| reader.render(buffer, &controls));
                output_manager = Some(AudioOutputManager::start(
                    device,
                    0,
                    output_buffer_frames,
                    INTERNAL_RENDER_RATE,
                    render,
                    Some(render_ahead),
                )?);
            } else {
                for (writer, mut reader) in self.audio_writers.into_iter().zip(readers) {
                    let controls = Arc::clone(&controls);
                    audio.push(Box::new(
                        writer.start(move |buffer| reader.render(buffer, &controls))?,
                    ) as Box<dyn std::any::Any>);
                }
            }
            Some(worker)
        } else if let Some(device) = managed_device.take() {
            let mut renderer = renderer.expect("managed output requires a renderer");
            let controls = Arc::clone(&controls);
            let render: Box<dyn FnMut(&mut StereoBuffer) + Send> = Box::new(move |buffer| {
                buffer.fill([0.0; 2]);
                renderer.apply_track_updates(&controls);
                if controls.is_playing() {
                    let written = renderer.render(&controls, |index, [click, guide, track]| {
                        buffer[index] = std::array::from_fn(|channel| {
                            click[channel] + guide[channel] + track[channel]
                        });
                    });
                    if written.frames < BUFFER_FRAMES {
                        controls.stop();
                    }
                }
            });
            output_manager = Some(AudioOutputManager::start(
                device,
                0,
                output_buffer_frames,
                INTERNAL_RENDER_RATE,
                render,
                None,
            )?);
            None
        } else if !audio_outputs.is_empty() {
            let output_rates = rates.clone();
            let renderer = Arc::new(Mutex::new(MultiWriterRenderer::new(
                renderer.expect("routed outputs require a renderer"),
                rates,
            )));
            for (output, (device, channel_start)) in audio_outputs.drain(..).enumerate() {
                let renderer = Arc::clone(&renderer);
                let controls = Arc::clone(&controls);
                let render: Box<dyn FnMut(&mut StereoBuffer) + Send> = Box::new(move |buffer| {
                    renderer.lock().unwrap().render(output, buffer, &controls);
                });
                routed_output_managers.push(AudioOutputManager::start(
                    device,
                    channel_start,
                    output_buffer_frames,
                    output_rates[output],
                    render,
                    None,
                )?);
            }
            None
        } else {
            let mut writers = self.audio_writers.into_iter();
            if let Some((first_writer, mut renderer)) = writers.next().zip(renderer) {
                if writers.len() == 0 {
                    let controls = Arc::clone(&controls);
                    let playback = first_writer.start(move |buffer| {
                        buffer.fill([0.0; 2]);
                        renderer.apply_track_updates(&controls);
                        if controls.is_playing() {
                            let written =
                                renderer.render(&controls, |index, [click, guide, track]| {
                                    buffer[index] = std::array::from_fn(|channel| {
                                        click[channel] + guide[channel] + track[channel]
                                    });
                                });
                            if written.frames < BUFFER_FRAMES {
                                controls.stop();
                            }
                        }
                    })?;
                    audio.push(Box::new(playback) as Box<dyn std::any::Any>);
                } else {
                    let renderer = Arc::new(Mutex::new(MultiWriterRenderer::new(renderer, rates)));
                    for (output, writer) in std::iter::once(first_writer).chain(writers).enumerate()
                    {
                        let renderer = Arc::clone(&renderer);
                        let controls = Arc::clone(&controls);
                        let playback = writer.start(move |buffer| {
                            renderer.lock().unwrap().render(output, buffer, &controls);
                        })?;
                        audio.push(Box::new(playback) as Box<dyn std::any::Any>);
                    }
                }
            }
            None
        };
        #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
        let pad_worker = None;
        Ok((
            Sampler {
                controls,
                stop,
                events: events.map(|events| SamplerEventReceiver { events }),
                _pad_worker: pad_worker,
                track_loader: Some(track_loader),
                pad_loader: has_pad_bank.then_some(pad_loader),
                renderer_loader: Some(renderer_loader),
                cue_matcher: Mutex::new(cue_matcher),
                registries: Mutex::new(registries),
                pad_eq_config: Mutex::new(self.pad_eq),
                output_manager,
                #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
                routed_output_managers,
                #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
                wasm_timeline,
            },
            audio,
        ))
    }
}

#[cfg(test)]
pub struct TestSampler<P> {
    sampler: Sampler,
    audio: TestAudio<P>,
    _playback: std::marker::PhantomData<P>,
}

#[cfg(test)]
struct TestAudio<P> {
    writers: Vec<Box<dyn std::any::Any>>,
    _playback: std::marker::PhantomData<P>,
}

#[cfg(test)]
impl<P: 'static> TestAudio<P> {
    fn new(writers: Vec<Box<dyn std::any::Any>>) -> Self {
        Self {
            writers,
            _playback: std::marker::PhantomData,
        }
    }

    fn get(&self, index: usize) -> Option<&dyn std::any::Any> {
        self.writers.get(index).map(Box::as_ref)
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut P> {
        self.writers.iter_mut().map(|writer| {
            writer
                .downcast_mut()
                .expect("audio playback type does not match")
        })
    }
}

#[cfg(test)]
impl<P: 'static> std::ops::Index<usize> for TestAudio<P> {
    type Output = P;

    fn index(&self, index: usize) -> &Self::Output {
        self.writers[index]
            .downcast_ref()
            .expect("audio playback type does not match")
    }
}

#[cfg(test)]
impl<P: 'static> std::ops::IndexMut<usize> for TestAudio<P> {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        self.writers[index]
            .downcast_mut()
            .expect("audio playback type does not match")
    }
}

#[cfg(test)]
impl<P: 'static> TestSampler<P> {
    pub fn audio_playback(&self) -> Option<&P> {
        let [click_writer, _, _] = self.sampler.controls.audio().ok()?.writers();
        self.audio_playback_at(click_writer)
    }

    pub fn audio_playback_at(&self, writer_index: usize) -> Option<&P> {
        self.audio.get(writer_index)?.downcast_ref::<P>()
    }

    pub fn wait_for_stop(self) -> Result<(), PlaybackError> {
        self.sampler.wait_for_stop()
    }
}

#[cfg(test)]
impl<P> std::ops::Deref for TestSampler<P> {
    type Target = Sampler;

    fn deref(&self) -> &Self::Target {
        &self.sampler
    }
}

#[cfg(test)]
impl<P> std::ops::DerefMut for TestSampler<P> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sampler
    }
}

#[cfg(test)]
pub struct SamplerBuilder<W = AudioDeviceWriter> {
    audio_writers: Vec<W>,
    managed_device: Option<AudioDevice>,
    audio_outputs: Vec<(AudioDevice, u16)>,
    bpm: f64,
    meter: Meter,
    mode: Mode,
    sample_pack: Option<SamplePack>,
    pad_bank: Option<PadSampleBank>,
    pad_eq: TonicPadEqConfig,
    track_bank: Option<TrackBank>,
    guide_bank: Option<GuideBank>,
    cue_bank: Option<CueBank>,
    message_queue: Option<SamplerMessageQueue>,
    events: bool,
}

#[cfg(test)]
impl Sampler {
    pub fn builder() -> SamplerBuilder {
        SamplerBuilder {
            audio_writers: Vec::new(),
            managed_device: None,
            audio_outputs: Vec::new(),
            bpm: 120.0,
            meter: Meter::default(),
            mode: Mode::default(),
            sample_pack: None,
            pad_bank: None,
            pad_eq: TonicPadEqConfig::default(),
            track_bank: None,
            guide_bank: None,
            cue_bank: None,
            message_queue: None,
            events: false,
        }
    }
}

#[cfg(test)]
impl<W> SamplerBuilder<W> {
    pub fn with_audio_writer<A: BufferedStereoWriter>(self, writer: A) -> SamplerBuilder<A> {
        self.with_audio_writers(vec![writer])
    }

    pub fn with_audio_writers<A: BufferedStereoWriter>(self, writers: Vec<A>) -> SamplerBuilder<A> {
        SamplerBuilder {
            audio_writers: writers,
            managed_device: self.managed_device,
            audio_outputs: self.audio_outputs,
            bpm: self.bpm,
            meter: self.meter,
            mode: self.mode,
            sample_pack: self.sample_pack,
            pad_bank: self.pad_bank,
            pad_eq: self.pad_eq,
            track_bank: self.track_bank,
            guide_bank: self.guide_bank,
            cue_bank: self.cue_bank,
            message_queue: self.message_queue,
            events: self.events,
        }
    }

    pub fn with_message_queue(mut self, queue: SamplerMessageQueue) -> Self {
        self.message_queue = Some(queue);
        self
    }

    pub fn with_events(mut self) -> Self {
        self.events = true;
        self
    }

    pub fn with_sample_pack(mut self, sample_pack: SamplePack) -> Self {
        self.sample_pack = Some(sample_pack);
        self
    }

    pub fn with_tonic_pad_bank(mut self, bank: PadSampleBank) -> Self {
        self.pad_bank = Some(bank);
        self
    }

    pub fn with_tonic_pad_eq_config(mut self, config: TonicPadEqConfig) -> Self {
        self.pad_eq = config;
        self
    }

    pub fn with_track_bank(mut self, bank: TrackBank) -> Self {
        self.track_bank = Some(bank);
        self
    }

    pub fn with_guide_bank(mut self, bank: GuideBank) -> Self {
        self.guide_bank = Some(bank);
        self
    }

    pub fn with_cue_bank(mut self, bank: CueBank) -> Self {
        self.cue_bank = Some(bank);
        self
    }

    pub fn with_bpm(mut self, bpm: f64) -> Self {
        self.bpm = bpm;
        self
    }

    pub fn with_meter(mut self, meter: Meter) -> Self {
        self.meter = meter;
        self
    }

    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }
}

#[cfg(test)]
impl<W: BufferedStereoWriter> SamplerBuilder<W> {
    pub fn build(self) -> Result<TestSampler<W::Playback>, PlaybackError> {
        let (sampler, audio) = SamplerOptions {
            audio_writers: self.audio_writers,
            managed_device: self.managed_device,
            audio_outputs: self.audio_outputs,
            output_buffer_frames: DEFAULT_OUTPUT_BUFFER_FRAMES,
            bpm: self.bpm,
            meter: self.meter,
            mode: self.mode,
            sample_pack: self.sample_pack,
            pad_bank: self.pad_bank,
            pad_eq: self.pad_eq,
            track_bank: self.track_bank,
            guide_bank: self.guide_bank,
            cue_bank: self.cue_bank,
            message_queue: self.message_queue,
            events: self.events,
        }
        .start()?;
        Ok(TestSampler {
            sampler,
            audio: TestAudio::new(audio),
            _playback: std::marker::PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::track::tests::TestWavs;
    use super::*;
    use crate::sample::Sample;

    fn test_cues(wavs: &TestWavs) -> CueBank {
        CueBank::load([CueConfig {
            id: "intro".into(),
            path: wavs.track("intro", 48_000, 1, &[12_288], 0).path,
        }])
        .unwrap()
    }

    #[test]
    fn renders_a_loaded_guide_without_loading_a_track() {
        let wavs = TestWavs::new();
        let verse = wavs.track("verse", 1_280, 1, &[8_192; 128], 0);
        let chorus = wavs.track("chorus", 1_280, 1, &[16_384; 128], 0);
        let cues = CueBank::load([
            CueConfig {
                id: "verse".into(),
                path: verse.path,
            },
            CueConfig {
                id: "chorus".into(),
                path: chorus.path,
            },
        ])
        .unwrap();
        let guides = GuideBank::load([GuideConfig {
            id: "song".into(),
            sections: vec![
                GuideSection {
                    name: "Verse".into(),
                    bars: 1,
                },
                GuideSection {
                    name: "Chorus".into(),
                    bars: 1,
                },
            ],
        }])
        .unwrap();
        let guide = guides.id("song").unwrap();
        let mut sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .with_mode(Mode::Hard)
            .with_guide_bank(guides)
            .with_cue_bank(cues)
            .with_sample_pack(click_pack(vec![0.5; 2], vec![0.25; 2]))
            .build()
            .unwrap();
        let controller = sampler.get_controller();
        controller.set_click_volume(0.0).unwrap();
        controller.set_guide(Some(guide)).unwrap();
        controller.start().unwrap();

        let mut rendered = Vec::new();
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
        for _ in 0..44 {
            sampler.audio[0](&mut buffer);
            rendered.extend_from_slice(&buffer);
        }

        let onsets: Vec<_> = rendered
            .iter()
            .enumerate()
            .filter(|(index, frame)| {
                **frame != [0.0; 2] && (*index == 0 || rendered[*index - 1] == [0.0; 2])
            })
            .map(|(index, _)| index)
            .collect();
        assert_eq!(onsets, [0, 5_120]);
        assert_eq!(rendered[0], [0.25; 2]);
        assert_eq!(rendered[5_120], [0.5; 2]);
        assert!(sampler.list_tracks().unwrap().is_empty());
        assert_eq!(sampler.list_guides().unwrap().len(), 1);
        assert_eq!(controller.playback_status().unwrap().track, None);
    }

    fn click_pack(hard: Vec<f32>, soft: Vec<f32>) -> SamplePack {
        SamplePack {
            click_hard: Sample::from_samples(hard).unwrap(),
            click_soft: Sample::from_samples(soft).unwrap(),
            ..SamplePack::default()
        }
    }

    struct RecordingWriter {
        sample_rate: u32,
        blocks: usize,
    }

    impl BufferedStereoWriter for RecordingWriter {
        type Playback = Vec<[f32; 2]>;

        fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        fn start(
            self,
            mut render: impl FnMut(&mut StereoBuffer) + Send + 'static,
        ) -> Result<Self::Playback, PlaybackError> {
            let mut frames = Vec::new();
            let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
            for _ in 0..self.blocks {
                render(&mut buffer);
                frames.extend_from_slice(&buffer);
            }
            Ok(frames)
        }
    }

    #[test]
    fn configures_output_routes_before_samples_are_loaded() {
        let sampler = Sampler::builder()
            .with_tonic_pad_bank(PadSampleBank::empty())
            .with_audio_writers(
                (0..4)
                    .map(|_| RecordingWriter {
                        sample_rate: 48_000,
                        blocks: 0,
                    })
                    .collect(),
            )
            .build()
            .unwrap();
        let controller = sampler.get_controller();
        controller.set_click_writer(0).unwrap();
        controller.set_pad_writer(1).unwrap();
        controller.set_guide_writer(2).unwrap();
        controller.set_track_writer(3).unwrap();
        assert_eq!(sampler.controls.audio().unwrap().writers(), [0, 2, 3]);
        assert_eq!(sampler.controls.pad_controls().unwrap().writer(), 1);
    }

    #[test]
    fn routes_click_and_guide_to_split_or_shared_writers() {
        for guide_index in [0, 1] {
            let queue = SamplerMessageQueue::new();
            queue.send(SamplerMessage::SetClickWriter(1)).unwrap();
            queue
                .send(SamplerMessage::SetGuideWriter(guide_index))
                .unwrap();
            queue.send(SamplerMessage::CountInNextBar).unwrap();
            queue.send(SamplerMessage::Start).unwrap();
            let sampler = Sampler::builder()
                .with_message_queue(queue)
                .with_audio_writers(vec![
                    RecordingWriter {
                        sample_rate: 1_280,
                        blocks: 12,
                    },
                    RecordingWriter {
                        sample_rate: 2_560,
                        blocks: 20,
                    },
                ])
                .with_bpm(300.0)
                .with_mode(Mode::Hard)
                .with_sample_pack(SamplePack {
                    guide_count_one: Sample::from_samples(vec![0.25; 2]).unwrap(),
                    ..click_pack(vec![0.5; 2], vec![])
                })
                .build()
                .unwrap();

            let click = sampler.audio_playback_at(1).unwrap();
            assert!(std::ptr::eq(click, sampler.audio_playback().unwrap()));
            assert_eq!(click[0], [0.5; 2]);
            assert_eq!(click[256], [0.5; 2]);
            if guide_index == 0 {
                let guide = sampler.audio_playback_at(0).unwrap();
                assert!(guide[..1024].iter().all(|frame| *frame == [0.0; 2]));
                assert_eq!(guide[1024], [0.25; 2]);
                assert_eq!(guide[1152], [0.0; 2]);
                assert_eq!(click[2048], [0.5; 2]);
            } else {
                let unused = sampler.audio_playback_at(0).unwrap();
                assert!(unused.iter().all(|frame| *frame == [0.0; 2]));
                assert_eq!(click[2048], [0.75; 2]);
            }
        }
    }

    #[test]
    fn rejects_out_of_range_writer_messages_at_build_and_during_playback() {
        let sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .build()
            .unwrap();
        let sender = sampler.sender();
        sender.send(SamplerMessage::Start).unwrap();
        for message in [
            SamplerMessage::SetClickWriter(1),
            SamplerMessage::SetGuideWriter(usize::MAX),
        ] {
            let queue = SamplerMessageQueue::new();
            queue.send(message).unwrap();
            let result = Sampler::builder()
                .with_audio_writer(CallbackWriter)
                .with_message_queue(queue)
                .build();
            let error = result.err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::InvalidInput,
            );
            assert_eq!(
                sender.send(message).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn builds_a_shared_output_and_accepts_live_pad_messages() {
        let queue = SamplerMessageQueue::new();
        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::SetAttack {
                milliseconds: 5.0,
            }))
            .unwrap();
        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::Start))
            .unwrap();
        queue.send(SamplerMessage::Start).unwrap();
        let tone = (0..256)
            .flat_map(|frame| {
                [
                    0.0,
                    -0.05 * (std::f32::consts::TAU * frame as f32 / 8.0).sin(),
                ]
            })
            .collect();
        let bank = PadSampleBank::test_bank(1_280, vec![tone]);
        let sampler = Sampler::builder()
            .with_audio_writer(RecordingWriter {
                sample_rate: 1_280,
                blocks: 1,
            })
            .with_sample_pack(click_pack([0.25, 0.0].repeat(48_000 / 40), vec![0.1; 2]))
            .with_tonic_pad_bank(bank)
            .with_message_queue(queue.clone())
            .build()
            .unwrap();

        assert_eq!(sampler.audio_playback().unwrap()[0], [0.25, 0.0]);
        let frames = sampler.audio_playback().unwrap();
        assert!(frames[8..16]
            .iter()
            .any(|frame| frame[0] == 0.25 && frame[1].abs() > 0.02));
        assert!(frames[64..]
            .iter()
            .any(|frame| frame[0] == 0.0 && frame[1].abs() > 0.04));
        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::SetKey(
                MusicalKey::B,
            )))
            .unwrap();
        let sender = sampler.sender();
        assert_eq!(
            sender
                .send(SamplerMessage::SetPadWriter(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            sender
                .send(SamplerMessage::TonicPad(TonicPadMessage::SetVolume(
                    f32::NAN
                )))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput,
        );
        sender
            .send(SamplerMessage::TonicPad(TonicPadMessage::Stop))
            .unwrap();
        assert!(sampler.controls.is_playing());
    }

    #[test]
    fn bounds_pending_pad_messages_and_requires_a_bank() {
        let queue = SamplerMessageQueue::new();
        let message = SamplerMessage::TonicPad(TonicPadMessage::Start);
        for _ in 0..128 {
            queue.send(message).unwrap();
        }
        assert_eq!(
            queue.send(message).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .build()
            .unwrap();
        assert_eq!(
            sampler.sender().send(message).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn validates_brightness_messages_and_builder_configuration() {
        let queue = SamplerMessageQueue::new();
        let brightness = |value| SamplerMessage::TonicPad(TonicPadMessage::SetBrightness(value));
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                queue.send(brightness(value)).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        queue.send(brightness(-0.2)).unwrap();
        let bank = || PadSampleBank::test_bank(1_280, vec![[0.0; 2].repeat(256)]);
        let config = TonicPadEqConfig::default();
        for invalid in [
            TonicPadEqConfig {
                initial_brightness: 2.0,
                ..config
            },
            TonicPadEqConfig {
                min_cutoff_hz: 0.0,
                ..config
            },
            TonicPadEqConfig {
                min_cutoff_hz: config.max_cutoff_hz,
                ..config
            },
            TonicPadEqConfig {
                max_cutoff_hz: f64::INFINITY,
                ..config
            },
            TonicPadEqConfig {
                smoothing_time_ms: f64::NAN,
                ..config
            },
            TonicPadEqConfig {
                smoothing_time_ms: 0.0,
                ..config
            },
        ] {
            let result = Sampler::builder()
                .with_tonic_pad_eq_config(invalid)
                .with_message_queue(queue.clone())
                .with_tonic_pad_bank(bank())
                .with_audio_writer(RecordingWriter {
                    sample_rate: 1_280,
                    blocks: 1,
                })
                .build();
            let error = result.err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::InvalidInput
            );
        }

        let sampler = Sampler::builder()
            .with_tonic_pad_eq_config(TonicPadEqConfig {
                initial_brightness: 0.5,
                ..config
            })
            .with_message_queue(queue)
            .with_tonic_pad_bank(bank())
            .with_audio_writer(RecordingWriter {
                sample_rate: 1_280,
                blocks: 1,
            })
            .build()
            .unwrap();
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                sampler.sender().send(brightness(value)).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        sampler.sender().send(brightness(1.2)).unwrap();
    }

    #[test]
    fn configured_initial_brightness_filters_the_first_playback_block() {
        let peak = |initial_brightness| {
            let queue = SamplerMessageQueue::new();
            queue
                .send(SamplerMessage::TonicPad(TonicPadMessage::SetAttack {
                    milliseconds: 5.0,
                }))
                .unwrap();
            queue
                .send(SamplerMessage::TonicPad(TonicPadMessage::Start))
                .unwrap();
            let tone = (0..256)
                .flat_map(|frame| {
                    let phase = std::f32::consts::TAU * frame as f32 / 8.0;
                    [0.05 * phase.sin(), 0.0]
                })
                .collect();
            let sampler = Sampler::builder()
                .with_tonic_pad_eq_config(TonicPadEqConfig {
                    initial_brightness,
                    min_cutoff_hz: 90.0,
                    max_cutoff_hz: 400.0,
                    ..TonicPadEqConfig::default()
                })
                .with_message_queue(queue)
                .with_tonic_pad_bank(PadSampleBank::test_bank(1_280, vec![tone]))
                .with_audio_writer(RecordingWriter {
                    sample_rate: 1_280,
                    blocks: 1,
                })
                .build()
                .unwrap();
            sampler.audio_playback().unwrap()[64..]
                .iter()
                .map(|frame| frame[0].abs())
                .fold(0.0, f32::max)
        };
        assert!(peak(0.0) < 0.01);
        assert!(peak(1.0) > 0.04);
    }

    #[test]
    fn queued_start_plays_with_the_selected_meter_and_samples() {
        let sample_pack = click_pack(vec![0.75; 2], vec![0.25; 2]);
        let bpm = 137.0;
        let sample_rate = 44_100;

        for (meter, accents_every) in [(Meter::FourFourEighths, 2), (Meter::SixEight, 3)] {
            let queue = SamplerMessageQueue::new();
            queue.send(SamplerMessage::Start).unwrap();
            let interval = f64::from(sample_rate) * 60.0 / (bpm * 2.0);
            let expected: Vec<_> = (0..32)
                .map(|step| {
                    let sample = if step % accents_every == 0 {
                        0.75
                    } else {
                        0.25
                    };
                    ((f64::from(step) * interval).round() as usize, sample)
                })
                .collect();
            let sampler = Sampler::builder()
                .with_sample_pack(sample_pack.clone())
                .with_message_queue(queue)
                .with_audio_writer(RecordingWriter {
                    sample_rate,
                    blocks: (expected.last().unwrap().0 + 1).div_ceil(BUFFER_FRAMES),
                })
                .with_bpm(bpm)
                .with_meter(meter)
                .build()
                .unwrap();
            let actual: Vec<_> = sampler
                .audio_playback()
                .unwrap()
                .iter()
                .enumerate()
                .filter(|&(_, frame)| *frame != [0.0; 2])
                .map(|(index, frame)| (index, frame[0]))
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn overlapping_samples_keep_the_previous_tail() {
        let queue = SamplerMessageQueue::new();
        queue.send(SamplerMessage::Start).unwrap();
        let sampler = Sampler::builder()
            .with_message_queue(queue)
            .with_audio_writer(RecordingWriter {
                sample_rate: 48_000,
                blocks: 29,
            })
            .with_bpm(400.0)
            .with_meter(Meter::SixEight)
            .with_sample_pack(click_pack(vec![0.75; 2 * 3601], vec![0.5, -0.5]))
            .build()
            .unwrap();

        let audio = sampler.audio_playback().unwrap();
        assert_eq!(audio[3600], [1.25, 0.25]);
        assert_eq!(audio[3601], [0.0; 2]);
    }

    #[test]
    fn mode_selects_clicks_without_changing_subdivision_timing() {
        let hard = [0.75, 0.5];
        let soft = [0.25, -0.25];
        for (mode, expected) in [
            (Mode::Soft, [soft; 6]),
            (Mode::Hard, [hard; 6]),
            (Mode::Weighted, [hard, soft, soft, hard, soft, soft]),
        ] {
            let queue = SamplerMessageQueue::new();
            queue.send(SamplerMessage::Start).unwrap();
            let sampler = Sampler::builder()
                .with_message_queue(queue)
                .with_audio_writer(RecordingWriter {
                    sample_rate: 48_000,
                    blocks: 900,
                })
                .with_bpm(75.0)
                .with_meter(Meter::SixEight)
                .with_sample_pack(click_pack(hard.to_vec(), soft.to_vec()))
                .with_mode(mode)
                .build()
                .unwrap();
            let clicks: Vec<_> = sampler
                .audio_playback()
                .unwrap()
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, frame)| frame != [0.0; 2])
                .collect();

            let expected: Vec<_> = expected
                .into_iter()
                .enumerate()
                .map(|(step, sample)| (step * 19_200, sample))
                .collect();
            assert_eq!(clicks, expected);
        }
    }

    struct CallbackWriter;

    impl BufferedStereoWriter for CallbackWriter {
        type Playback = Box<dyn FnMut(&mut StereoBuffer) + Send>;

        fn sample_rate(&self) -> u32 {
            1_280
        }

        fn start(
            self,
            render: impl FnMut(&mut StereoBuffer) + Send + 'static,
        ) -> Result<Self::Playback, PlaybackError> {
            Ok(Box::new(render))
        }
    }

    #[test]
    fn split_outputs_both_reach_the_stop_boundary() {
        let mut sampler = Sampler::builder()
            .with_audio_writers(vec![CallbackWriter, CallbackWriter, CallbackWriter])
            .with_bpm(300.0)
            .with_sample_pack(SamplePack {
                guide_count_one: Sample::from_samples(vec![0.25; 2]).unwrap(),
                ..click_pack(vec![0.5; 2], vec![0.125; 2])
            })
            .build()
            .unwrap();
        let sender = sampler.sender();
        sender.send(SamplerMessage::SetGuideWriter(1)).unwrap();
        sender.send(SamplerMessage::CountInNextBar).unwrap();
        sender.send(SamplerMessage::Start).unwrap();
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
        for _ in 0..9 {
            sampler.audio[0](&mut buffer);
        }
        sender.send(SamplerMessage::StopNextBar).unwrap();
        for _ in 9..17 {
            sampler.audio[0](&mut buffer);
        }
        assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);
        assert!(sampler.stop.try_recv().is_err());

        for _ in 0..9 {
            sampler.audio[1](&mut buffer);
        }
        assert_eq!(buffer[0], [0.25; 2]);
        for _ in 9..16 {
            sampler.audio[1](&mut buffer);
        }
        assert_eq!(sampler.stop.try_recv(), Ok(()));
    }

    #[test]
    fn switches_writers_mid_playback_without_restarting_samples() {
        let mut sampler = Sampler::builder()
            .with_audio_writers(vec![CallbackWriter, CallbackWriter, CallbackWriter])
            .with_bpm(300.0)
            .with_mode(Mode::Hard)
            .with_sample_pack(SamplePack {
                guide_count_one: Sample::from_samples(vec![0.25; 19_200]).unwrap(),
                ..click_pack(vec![0.5; 2], vec![])
            })
            .build()
            .unwrap();
        let sender = sampler.sender();
        sender.send(SamplerMessage::CountInNextBar).unwrap();
        sender.send(SamplerMessage::Start).unwrap();

        let mut buffers = [[[0.0; 2]; BUFFER_FRAMES]; 3];
        for (writer, buffer) in sampler.audio.iter_mut().zip(&mut buffers) {
            writer(buffer);
        }
        assert_eq!(
            buffers.map(|buffer| buffer[0]),
            [[0.5; 2], [0.0; 2], [0.0; 2]]
        );

        sender.send(SamplerMessage::SetClickWriter(2)).unwrap();
        for _ in 1..=8 {
            for (writer, buffer) in sampler.audio.iter_mut().zip(&mut buffers) {
                writer(buffer);
            }
        }
        assert_eq!(
            buffers.map(|buffer| buffer[0]),
            [[0.25; 2], [0.0; 2], [0.5; 2]]
        );
        assert!(std::ptr::eq(
            sampler.audio_playback().unwrap(),
            sampler.audio_playback_at(2).unwrap()
        ));

        sender.send(SamplerMessage::SetGuideWriter(2)).unwrap();
        for (writer, buffer) in sampler.audio.iter_mut().zip(&mut buffers) {
            writer(buffer);
        }
        assert_eq!(
            buffers.map(|buffer| buffer[0]),
            [[0.0; 2], [0.0; 2], [0.75; 2]]
        );
        assert_eq!(buffers[2][1], [0.25; 2]);
    }

    #[test]
    fn waits_for_start_without_advancing_audio() {
        let mut sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .with_sample_pack(click_pack(vec![0.75; 2], vec![0.25; 2]))
            .build()
            .unwrap();
        let sender = sampler.sender();
        let render = &mut sampler.audio[0];
        let mut buffer = [[1.0; 2]; BUFFER_FRAMES];

        for _ in 0..3 {
            render(&mut buffer);
            assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);
        }

        sender.send(SamplerMessage::Start).unwrap();
        render(&mut buffer);
        assert_eq!(buffer[0], [0.75; 2]);
        assert!(buffer[1..].iter().all(|frame| *frame == [0.0; 2]));

        sender.send(SamplerMessage::Pause).unwrap();
        for _ in 0..3 {
            render(&mut buffer);
            assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);
        }

        sender.send(SamplerMessage::Start).unwrap();
        sender.send(SamplerMessage::Start).unwrap();
        render(&mut buffer);
        assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);
        render(&mut buffer);
        assert_eq!(buffer[64], [0.25; 2]);
    }

    #[test]
    fn can_stop_before_start() {
        let sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .build()
            .unwrap();
        let sender = sampler.sender();
        sender.send(SamplerMessage::Stop).unwrap();
        assert_eq!(
            sender.send(SamplerMessage::Start).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        sampler.wait_for_stop().unwrap();
    }

    #[test]
    fn stop_next_bar_silences_audio_at_the_downbeat() {
        for (meter, boundary, queue_before_build) in [
            (Meter::SixEight, 1843, true),
            (Meter::FourFourEighths, 2458, false),
        ] {
            let queue = SamplerMessageQueue::new();
            if queue_before_build {
                queue.send(SamplerMessage::StopNextBar).unwrap();
            }
            let mut sampler = Sampler::builder()
                .with_message_queue(queue.clone())
                .with_audio_writer(CallbackWriter)
                .with_meter(meter)
                .with_bpm(125.0)
                .with_sample_pack(click_pack(vec![0.75; 2], vec![0.25; 30_000]))
                .build()
                .unwrap();
            let controls = Arc::clone(&sampler.controls);
            let render = &mut sampler.audio[0];
            let mut buffer = [[1.0; 2]; BUFFER_FRAMES];
            render(&mut buffer);
            assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);

            queue.send(SamplerMessage::Start).unwrap();
            render(&mut buffer);
            assert_eq!(buffer[0], [0.75; 2]);
            if !queue_before_build {
                queue.send(SamplerMessage::StopNextBar).unwrap();
            }
            for _ in 1..boundary / BUFFER_FRAMES {
                render(&mut buffer);
            }
            assert!(controls.is_playing());

            render(&mut buffer);
            let (before, after) = buffer.split_at(boundary % BUFFER_FRAMES);
            assert!(before.iter().all(|frame| *frame == [0.25; 2]));
            assert!(after.iter().all(|frame| *frame == [0.0; 2]));
            assert!(controls.is_stopped());
            sampler.wait_for_stop().unwrap();
        }
    }

    #[test]
    fn applies_controls_sent_from_another_thread_during_playback() {
        let queue = SamplerMessageQueue::new();
        let mut sampler = Sampler::builder()
            .with_message_queue(queue.clone())
            .with_audio_writer(CallbackWriter)
            .with_sample_pack(click_pack(vec![0.75; 2], vec![0.25; 2]))
            .build()
            .unwrap();
        queue.send(SamplerMessage::Start).unwrap();
        let controls = Arc::clone(&sampler.controls);
        let mut frames = Vec::new();
        let mut render_block = || {
            let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
            sampler.audio[0](&mut buffer);
            frames.extend(buffer);
        };
        render_block();

        let thread_sender = queue.clone();
        std::thread::spawn(move || {
            thread_sender.send(SamplerMessage::SetBpm(300.0)).unwrap();
            thread_sender
                .send(SamplerMessage::SetMeter(Meter::SixEight))
                .unwrap();
            thread_sender
                .send(SamplerMessage::SetMode(Mode::Hard))
                .unwrap();
            assert_eq!(
                thread_sender
                    .send(SamplerMessage::SetBpm(f64::NAN))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput,
            );
        })
        .join()
        .unwrap();
        assert_eq!(controls.audio().unwrap().meter(), Meter::SixEight);
        render_block();
        render_block();
        queue.send(SamplerMessage::SetMode(Mode::Weighted)).unwrap();
        render_block();
        render_block();
        queue.send(SamplerMessage::Stop).unwrap();
        render_block();

        let clicks: Vec<_> = frames
            .iter()
            .enumerate()
            .filter(|&(_, frame)| *frame != [0.0; 2])
            .map(|(index, frame)| (index, frame[0]))
            .collect();
        assert_eq!(clicks, [(0, 0.75), (320, 0.75), (448, 0.25), (576, 0.75)]);
        sampler.wait_for_stop().unwrap();
        assert_eq!(
            queue
                .send(SamplerMessage::SetBpm(120.0))
                .unwrap_err()
                .kind(),
            io::ErrorKind::BrokenPipe,
        );
    }

    #[test]
    fn queues_settings_before_build_and_wakes_the_sampler_thread_on_stop() {
        use std::thread;
        use std::time::Duration;

        let queue = SamplerMessageQueue::new();
        queue.send(SamplerMessage::SetMode(Mode::Hard)).unwrap();
        queue.send(SamplerMessage::SetMode(Mode::Soft)).unwrap();
        queue.send(SamplerMessage::Start).unwrap();
        let sampler_queue = queue.clone();
        let (ready, started) = mpsc::channel();
        let (exited, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            let sampler = Sampler::builder()
                .with_audio_writer(RecordingWriter {
                    sample_rate: 48_000,
                    blocks: 1,
                })
                .with_sample_pack(click_pack(vec![0.75; 2], vec![0.25; 2]))
                .with_message_queue(sampler_queue)
                .build()
                .unwrap();
            ready.send(sampler.audio_playback().unwrap()[0]).unwrap();
            sampler.wait_for_stop().unwrap();
            exited.send(()).unwrap();
        });

        assert_eq!(
            started.recv_timeout(Duration::from_secs(2)).unwrap(),
            [0.25; 2]
        );
        queue.send(SamplerMessage::Stop).unwrap();
        done.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn next_bar_changes_apply_at_the_downbeat_even_inside_a_buffer() {
        let queue = SamplerMessageQueue::new();
        queue
            .send(SamplerMessage::SetModeNextBar(Mode::Soft))
            .unwrap();
        let mut sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .with_message_queue(queue.clone())
            .with_sample_pack(click_pack(vec![0.75; 2], vec![0.25; 2]))
            .with_bpm(125.0)
            .build()
            .unwrap();
        queue.send(SamplerMessage::Start).unwrap();
        let mut frames = Vec::new();
        let mut render_blocks = |blocks: usize| {
            let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
            for _ in 0..blocks {
                sampler.audio[0](&mut buffer);
                frames.extend(buffer);
            }
        };
        render_blocks(1);
        queue.send(SamplerMessage::SetBpmNextBar(200.0)).unwrap();
        queue.send(SamplerMessage::SetBpmNextBar(300.0)).unwrap();
        queue
            .send(SamplerMessage::SetMeterNextBar(Meter::SixEight))
            .unwrap();
        render_blocks(19);
        queue
            .send(SamplerMessage::SetModeNextBar(Mode::Hard))
            .unwrap();
        render_blocks(6);

        let clicks: Vec<_> = frames
            .iter()
            .enumerate()
            .filter(|&(_, frame)| *frame != [0.0; 2])
            .map(|(index, frame)| (index, frame[0]))
            .collect();
        let expected = [
            (0, 0.75),
            (307, 0.25),
            (614, 0.75),
            (922, 0.25),
            (1229, 0.75),
            (1536, 0.25),
            (1843, 0.75),
            (2150, 0.25),
            (2458, 0.25),
            (2586, 0.25),
            (2714, 0.25),
            (2842, 0.25),
            (2970, 0.25),
            (3098, 0.25),
            (3226, 0.75),
        ];
        assert_eq!(clicks, expected);
    }

    #[test]
    fn count_in_plays_for_one_bar_at_the_next_downbeat() {
        for (next_meter, guide_levels, queued_before_build) in [
            (
                Meter::FourFourEighths,
                &[0.0625, 0.0, 0.125, 0.0, 0.1875, 0.0, 0.25, 0.0][..],
                false,
            ),
            (
                Meter::SixEight,
                &[0.0625, 0.125, 0.1875, 0.125, 0.1875, 0.1875][..],
                true,
            ),
        ] {
            let queue = SamplerMessageQueue::new();
            if queued_before_build {
                queue.send(SamplerMessage::CountInNextBar).unwrap();
            }
            let mut sampler = Sampler::builder()
                .with_message_queue(queue.clone())
                .with_audio_writer(CallbackWriter)
                .with_bpm(125.0)
                .with_mode(Mode::Hard)
                .with_sample_pack(SamplePack {
                    guide_count_one: Sample::from_samples(vec![0.0625; 2]).unwrap(),
                    guide_count_two: Sample::from_samples(vec![0.125; 2]).unwrap(),
                    guide_count_three: Sample::from_samples(vec![0.1875; 2]).unwrap(),
                    guide_count_four: Sample::from_samples(vec![0.25; 2]).unwrap(),
                    ..click_pack(vec![0.5; 2], vec![0.25; 2])
                })
                .build()
                .unwrap();
            queue.send(SamplerMessage::Start).unwrap();
            let sender = sampler.sender();
            let render = &mut sampler.audio[0];
            let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
            render(&mut buffer);
            let mut frames = buffer.to_vec();
            if !queued_before_build {
                sender.send(SamplerMessage::CountInNextBar).unwrap();
            }
            queue
                .send(SamplerMessage::SetMeterNextBar(next_meter))
                .unwrap();
            for _ in 1..60 {
                render(&mut buffer);
                frames.extend(buffer);
            }

            let actual: Vec<_> = frames
                .iter()
                .enumerate()
                .filter(|&(_, frame)| *frame != [0.0; 2])
                .map(|(index, frame)| (index, *frame))
                .collect();
            let expected: Vec<_> = [0.0; 8]
                .into_iter()
                .chain(guide_levels.iter().copied())
                .chain(std::iter::repeat(0.0))
                .take(25)
                .enumerate()
                .map(|(step, guide)| {
                    let frame = (step as f64 * 307.2).round() as usize;
                    (frame, [0.5 + guide; 2])
                })
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn section_count_in_replaces_one_for_a_single_bar() {
        let wavs = TestWavs::new();
        for (next_meter, guide_levels, queued_before_build) in [
            (
                Meter::FourFourEighths,
                &[0.375, 0.0, 0.125, 0.0, 0.1875, 0.0, 0.25, 0.0][..],
                true,
            ),
            (
                Meter::SixEight,
                &[0.375, 0.125, 0.1875, 0.125, 0.1875, 0.1875][..],
                false,
            ),
        ] {
            let bank = test_cues(&wavs);
            let intro = bank.id("intro").unwrap();
            let section = SamplerMessage::CountInSectionNextBar(intro);
            let messages = SamplerMessageQueue::new();
            messages.send(SamplerMessage::CountInNextBar).unwrap();
            if queued_before_build {
                messages.send(section).unwrap();
            }
            messages
                .send(SamplerMessage::SetMeterNextBar(next_meter))
                .unwrap();
            messages.send(SamplerMessage::SetGuideWriter(1)).unwrap();
            messages.send(SamplerMessage::SetGuideVolume(0.5)).unwrap();
            let mut sampler = Sampler::builder()
                .with_message_queue(messages.clone())
                .with_cue_bank(bank)
                .with_audio_writers(vec![CallbackWriter, CallbackWriter])
                .with_bpm(125.0)
                .with_mode(Mode::Hard)
                .with_sample_pack(SamplePack {
                    guide_count_one: Sample::from_samples(vec![0.0625; 2]).unwrap(),
                    guide_count_two: Sample::from_samples(vec![0.125; 2]).unwrap(),
                    guide_count_three: Sample::from_samples(vec![0.1875; 2]).unwrap(),
                    guide_count_four: Sample::from_samples(vec![0.25; 2]).unwrap(),
                    ..click_pack(vec![0.5; 2], vec![])
                })
                .build()
                .unwrap();
            let sender = sampler.sender();
            sender.send(SamplerMessage::Start).unwrap();
            let mut click = [[0.0; 2]; BUFFER_FRAMES];
            let mut guide = [[0.0; 2]; BUFFER_FRAMES];
            let mut spoken = Vec::new();
            for block in 0..60 {
                if block == 1 && !queued_before_build {
                    sender.send(section).unwrap();
                }
                sampler.audio[0](&mut click);
                sampler.audio[1](&mut guide);
                assert!(click
                    .iter()
                    .all(|&frame| frame == [0.0; 2] || frame == [0.5; 2]));
                spoken.extend(guide);
            }
            let actual: Vec<_> = spoken
                .into_iter()
                .enumerate()
                .filter(|&(_, frame)| frame != [0.0; 2])
                .collect();
            let expected: Vec<_> = guide_levels
                .iter()
                .enumerate()
                .filter(|&(_, &level)| level != 0.0)
                .map(|(step, &level)| {
                    (
                        ((step + 8) as f64 * 307.2).round() as usize,
                        [level * 0.5; 2],
                    )
                })
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn validates_custom_cue_configs() {
        let wavs = TestWavs::new();
        let bank = test_cues(&wavs);
        let intro = bank.configs().next().unwrap();
        assert!(CueBank::load([]).is_err());
        assert!(CueBank::load([intro.clone(), intro.clone()]).is_err());
        assert!(CueBank::load([CueConfig {
            id: " ".into(),
            ..intro.clone()
        }])
        .is_err());
        assert!(CueBank::load([CueConfig {
            path: intro.path.with_file_name("missing.wav"),
            ..intro.clone()
        }])
        .is_err());
        std::fs::write(&intro.path, b"invalid WAV").unwrap();
        assert!(CueBank::load([intro.clone()]).is_err());
    }

    #[test]
    fn validates_section_count_in_requests() {
        let wavs = TestWavs::new();
        let bank = test_cues(&wavs);
        let intro = bank.id("intro").unwrap();
        let sampler = Sampler::builder()
            .with_audio_writer(CallbackWriter)
            .build()
            .unwrap();
        assert_eq!(
            sampler
                .sender()
                .send(SamplerMessage::CountInSectionNextBar(intro))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );

        let messages = SamplerMessageQueue::new();
        let unknown = SamplerMessage::CountInSectionNextBar(CueId(1));
        messages.send(unknown).unwrap();
        let result = Sampler::builder()
            .with_message_queue(messages)
            .with_audio_writer(CallbackWriter)
            .with_cue_bank(bank)
            .build();
        assert_eq!(
            result
                .err()
                .unwrap()
                .downcast::<io::Error>()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn click_volume_and_guide_controls_apply_independently_to_playing_samples() {
        let queue = SamplerMessageQueue::new();
        queue.send(SamplerMessage::SetClickVolume(0.5)).unwrap();
        queue.send(SamplerMessage::CountInNextBar).unwrap();
        queue.send(SamplerMessage::Start).unwrap();
        let mut sampler = Sampler::builder()
            .with_message_queue(queue.clone())
            .with_audio_writer(CallbackWriter)
            .with_bpm(150.0)
            .with_sample_pack(SamplePack {
                guide_count_one: Sample::from_samples(vec![0.25; 2 * 19_200]).unwrap(),
                ..click_pack(vec![0.5; 2 * 9600], vec![0.25; 2])
            })
            .build()
            .unwrap();
        let sender = sampler.sender();
        let render = &mut sampler.audio[0];
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];

        render(&mut buffer);
        assert_eq!(buffer[0], [0.25; 2]);
        render(&mut buffer);
        render(&mut buffer);
        assert_eq!(buffer[0], [0.125; 2]);

        for _ in 3..16 {
            render(&mut buffer);
        }
        render(&mut buffer);
        assert_eq!(buffer, [[0.5; 2]; BUFFER_FRAMES]);

        sender.send(SamplerMessage::StopGuide).unwrap();
        render(&mut buffer);
        assert_eq!(buffer, [[0.25; 2]; BUFFER_FRAMES]);

        queue.send(SamplerMessage::SetGuideVolume(0.5)).unwrap();
        sender
            .send(SamplerMessage::ToggleMute(MixerChannel::Click))
            .unwrap();
        sender.send(SamplerMessage::SetClickVolume(0.25)).unwrap();
        render(&mut buffer);
        assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);

        sender.send(SamplerMessage::StartGuide).unwrap();
        render(&mut buffer);
        assert_eq!(buffer, [[0.125; 2]; BUFFER_FRAMES]);

        sender.send(SamplerMessage::StopGuide).unwrap();
        sender
            .send(SamplerMessage::ToggleMute(MixerChannel::Click))
            .unwrap();
        render(&mut buffer);
        assert_eq!(buffer[BUFFER_FRAMES - 1], [0.125; 2]);
    }

    #[test]
    fn rejects_invalid_queued_and_live_volumes() {
        let queue = SamplerMessageQueue::new();
        let invalid_messages =
            [-0.01, 1.01, f32::NAN, f32::INFINITY]
                .into_iter()
                .flat_map(|volume| {
                    [
                        SamplerMessage::SetClickVolume(volume),
                        SamplerMessage::SetGuideVolume(volume),
                        SamplerMessage::SetTrackVolume(volume),
                    ]
                });
        for message in invalid_messages.clone() {
            assert_eq!(
                queue.send(message).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }

        let sampler = Sampler::builder()
            .with_message_queue(queue)
            .with_audio_writer(CallbackWriter)
            .build()
            .unwrap();
        let sender = sampler.sender();
        for message in invalid_messages {
            assert_eq!(
                sender.send(message).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(sampler.controls.audio().unwrap().volumes(), (1.0, 1.0, 1.0));
    }

    #[test]
    fn rejects_live_settings_the_audio_writer_cannot_play() {
        let sampler = Sampler::builder()
            .with_audio_writer(RecordingWriter {
                sample_rate: 10,
                blocks: 0,
            })
            .with_sample_pack(click_pack(vec![0.75; 2], Vec::new()))
            .with_mode(Mode::Hard)
            .build()
            .unwrap();
        let sender = sampler.sender();

        for message in [
            SamplerMessage::SetBpm(400.0),
            SamplerMessage::SetMode(Mode::Soft),
            SamplerMessage::SetBpmNextBar(400.0),
            SamplerMessage::SetModeNextBar(Mode::Soft),
        ] {
            assert_eq!(
                sender.send(message).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(sampler.controls.bpm(), 120.0);
        assert_eq!(sampler.controls.audio().unwrap().mode(), Mode::Hard);
    }
}
