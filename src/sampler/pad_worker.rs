use super::devices::{RenderAhead, MAX_RENDER_AHEAD_BLOCKS};
use super::renderer::{RenderedSpan, Renderer};
use super::rt_queue::RtQueue;
use super::tonic::{PadEngine, PadSampleBank, TonicPadEqConfig};
use super::track::TrackBankAddition;
use super::{Controls, MixerChannel, PadId, StereoBuffer, TonicPadMessage, TrackId, BUFFER_FRAMES};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const HISTORY_BLOCKS: usize = 64;
const COMMANDS_PER_BLOCK: usize = 16;
const OUTPUT_WORDS: usize = BUFFER_FRAMES + 2;
const UNDERRUN_FADE: usize = 32;

pub enum TrackUpdate {
    Add(Box<TrackBankAddition>, SyncSender<io::Result<Vec<TrackId>>>),
}

pub enum PadUpdate {
    Add(PadSampleBank, SyncSender<io::Result<Vec<PadId>>>),
    SetEq(TonicPadEqConfig, SyncSender<io::Result<()>>),
}

pub type TrackLoader = Sender<TrackUpdate>;
pub type PadLoader = Sender<PadUpdate>;

pub struct PadWorker {
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PadWorker {
    #[cfg(test)]
    pub fn start(
        renderer: Renderer,
        pads: PadEngine,
        rates: Vec<u32>,
        controls: Arc<Controls>,
    ) -> io::Result<(Self, Vec<OutputReader>)> {
        let (_, updates) = std::sync::mpsc::channel();
        let bandwidth_rate = *rates.iter().min().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "audio writers are required")
        })?;
        Self::start_with_banks(
            renderer,
            Some(pads),
            rates,
            controls,
            updates,
            TonicPadEqConfig::default(),
            bandwidth_rate,
        )
    }

    pub fn start_with_banks(
        renderer: Renderer,
        pads: Option<PadEngine>,
        rates: Vec<u32>,
        controls: Arc<Controls>,
        updates: Receiver<PadUpdate>,
        pad_eq: TonicPadEqConfig,
        bandwidth_rate: u32,
    ) -> io::Result<(Self, Vec<OutputReader>)> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::with_capacity(rates.len());
        let mut outputs = Vec::with_capacity(rates.len());
        for rate in rates {
            let pipe = Arc::new(OutputPipe {
                queue: RtQueue::new(),
                render_ahead: Arc::new(RenderAhead::new()),
                demand: AtomicU64::new(0),
                consumed_through: AtomicU64::new(0),
            });
            readers.push(OutputReader {
                pipe: Arc::clone(&pipe),
                block: 0,
                last_frame: [0.0; 2],
                starved: false,
            });
            outputs.push(Output {
                pipe,
                rate: u64::from(rate),
                next_block: 0,
                offset: 0,
            });
        }
        let worker_shutdown = Arc::clone(&shutdown);
        let mut timeline = Timeline::new(
            renderer,
            pads,
            outputs.len(),
            Arc::clone(&shutdown),
            updates,
            pad_eq,
            bandwidth_rate,
        );
        let (ready, primed) = std::sync::mpsc::sync_channel(0);
        let thread = thread::Builder::new()
            .name("samplerlib-render".into())
            .spawn(move || {
                for (index, output) in outputs.iter_mut().enumerate() {
                    output.prepare(index, &mut timeline, &controls);
                }
                if ready.send(()).is_err() {
                    return;
                }

                while !worker_shutdown.load(Ordering::Acquire) && !controls.is_stopped() {
                    timeline.apply_pending_updates(&controls);
                    let mut prepared = false;
                    for (index, output) in outputs.iter_mut().enumerate() {
                        prepared |= output.prepare(index, &mut timeline, &controls);
                    }
                    if timeline.stop_frame.is_some()
                        && outputs
                            .iter()
                            .zip(&timeline.routed_until)
                            .all(|(output, &end)| {
                                output.pipe.consumed_through.load(Ordering::Acquire) >= end
                            })
                    {
                        controls.stop();
                        break;
                    }
                    if !prepared {
                        thread::park_timeout(Duration::from_micros(250));
                    }
                }
            })?;
        let worker = Self {
            shutdown,
            thread: Some(thread),
        };
        primed.recv().map_err(io::Error::other)?;
        Ok((worker, readers))
    }
}

impl Drop for PadWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

struct OutputPipe {
    queue: RtQueue<MAX_RENDER_AHEAD_BLOCKS, OUTPUT_WORDS>,
    render_ahead: Arc<RenderAhead>,
    demand: AtomicU64,
    consumed_through: AtomicU64,
}

pub struct OutputReader {
    pipe: Arc<OutputPipe>,
    block: u64,
    last_frame: [f32; 2],
    starved: bool,
}

impl OutputReader {
    #[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
    pub fn render_ahead(&self) -> Arc<RenderAhead> {
        Arc::clone(&self.pipe.render_ahead)
    }

    pub fn render(&mut self, buffer: &mut StereoBuffer, controls: &Controls) {
        buffer.fill([0.0; 2]);
        if controls.is_paused_or_stopped() {
            return;
        }

        let mut played = None;
        for _ in 0..MAX_RENDER_AHEAD_BLOCKS {
            let Some(words) = self.pipe.queue.pop_if(|tag| tag <= self.block) else {
                break;
            };
            if words[0] == self.block {
                for (frame, word) in buffer.iter_mut().zip(&words[2..]) {
                    *frame = [
                        f32::from_bits(*word as u32),
                        f32::from_bits((*word >> 32) as u32),
                    ];
                }
                played = Some(words[1]);
                break;
            }
        }

        if let Some(through) = played {
            if self.starved {
                for (index, frame) in buffer[..UNDERRUN_FADE].iter_mut().enumerate() {
                    let gain = index as f32 / UNDERRUN_FADE as f32;
                    *frame = frame.map(|sample| sample * gain);
                }
            }
            self.pipe.consumed_through.store(through, Ordering::Release);
        } else {
            for (index, frame) in buffer[..UNDERRUN_FADE].iter_mut().enumerate() {
                let gain = 1.0 - index as f32 / UNDERRUN_FADE as f32;
                *frame = self.last_frame.map(|sample| sample * gain);
            }
        }
        self.last_frame = buffer[BUFFER_FRAMES - 1];
        self.starved = played.is_none();
        self.block += 1;
        self.pipe.demand.store(self.block, Ordering::Release);
    }
}

struct Output {
    pipe: Arc<OutputPipe>,
    rate: u64,
    next_block: u64,
    offset: u64,
}

impl Output {
    fn prepare(&mut self, index: usize, timeline: &mut Timeline, controls: &Controls) -> bool {
        let demand = self.pipe.demand.load(Ordering::Acquire);
        let ahead = self.pipe.render_ahead.blocks();
        if self.next_block >= demand + ahead
            || self.pipe.queue.is_full()
            || controls.is_paused_or_stopped()
        {
            return false;
        }
        self.next_block = self.next_block.max(demand);
        let history_ahead = ((ahead - 1) * timeline.rate).div_ceil(self.rate) as usize;
        timeline.history_limit = timeline.history_limit.max(HISTORY_BLOCKS + history_ahead);

        let time = u128::from(self.next_block) * BUFFER_FRAMES as u128 * u128::from(timeline.rate);
        let mut frame = (time / u128::from(self.rate)) as u64 + self.offset;
        let mut fraction = (time % u128::from(self.rate)) as u64;
        if frame < timeline.first_frame {
            self.offset += timeline.first_frame - frame;
            frame = timeline.first_frame;
        }

        let mut words = [0; OUTPUT_WORDS];
        words[0] = self.next_block;
        for word in &mut words[2..] {
            let [left, right] = timeline.output(index, frame, fraction, self.rate, controls);
            *word = u64::from(left.to_bits()) | u64::from(right.to_bits()) << 32;
            fraction += timeline.rate;
            frame += fraction / self.rate;
            fraction %= self.rate;
        }
        words[1] = frame;
        let pushed = self.pipe.queue.push(words);
        debug_assert!(pushed);
        self.next_block += 1;
        true
    }
}

struct RoutedBlock {
    writers: [usize; 4],
    buses: [StereoBuffer; 4],
}

pub struct Timeline {
    renderer: Renderer,
    pads: Option<PadEngine>,
    updates: Receiver<PadUpdate>,
    rate: u64,
    history: VecDeque<RoutedBlock>,
    history_limit: usize,
    first_frame: u64,
    next_frame: u64,
    routed_until: Vec<u64>,
    stop_frame: Option<u64>,
    shutdown: Arc<AtomicBool>,
    pad_eq: TonicPadEqConfig,
    bandwidth_rate: u32,
}

impl Timeline {
    pub fn new(
        renderer: Renderer,
        pads: Option<PadEngine>,
        outputs: usize,
        shutdown: Arc<AtomicBool>,
        updates: Receiver<PadUpdate>,
        pad_eq: TonicPadEqConfig,
        bandwidth_rate: u32,
    ) -> Self {
        Self {
            rate: u64::from(renderer.sample_rate()),
            renderer,
            pads,
            updates,
            history: VecDeque::with_capacity(HISTORY_BLOCKS),
            history_limit: HISTORY_BLOCKS,
            first_frame: 0,
            next_frame: 0,
            routed_until: vec![0; outputs],
            stop_frame: None,
            shutdown,
            pad_eq,
            bandwidth_rate,
        }
    }

    pub fn apply_pending_updates(&mut self, controls: &Controls) {
        self.renderer.apply_track_updates(controls);
        self.apply_updates(controls);
    }

    #[cfg(all(feature = "wasm", target_arch = "wasm32"))]
    pub fn render_block(&mut self, buffer: &mut StereoBuffer, controls: &Controls) {
        self.apply_pending_updates(controls);
        let start_frame = self.next_frame;
        for (index, frame) in buffer.iter_mut().enumerate() {
            *frame = self.output(0, start_frame + index as u64, 0, self.rate, controls);
        }
        if self.stop_frame.is_some_and(|stop| self.next_frame >= stop) {
            controls.stop();
        }
    }

    fn apply_updates(&mut self, controls: &Controls) {
        loop {
            let update = match self.updates.try_recv() {
                Ok(update) => update,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            };
            match update {
                PadUpdate::Add(bank, response) => {
                    let result = self.pad_eq.validate().and_then(|()| {
                        if let Some(pads) = &mut self.pads {
                            pads.append(bank)
                        } else {
                            let ids = (0..bank.len()).map(|index| PadId(index as u32)).collect();
                            self.pads = Some(PadEngine::new(
                                bank,
                                self.renderer.sample_rate(),
                                self.bandwidth_rate,
                                self.pad_eq,
                            ));
                            Ok(ids)
                        }
                    });
                    if let (Ok(_), Some(engine), Some(pads)) =
                        (&result, &self.pads, controls.pad_controls())
                    {
                        pads.publish_status(engine.playback_status());
                        pads.set_count(engine.len());
                    }
                    let _ = response.send(result);
                }
                PadUpdate::SetEq(config, response) => {
                    let result = config.validate().map(|()| {
                        self.pad_eq = config;
                        if let Some(pads) = &mut self.pads {
                            pads.set_eq_config(config);
                        }
                    });
                    let _ = response.send(result);
                }
            }
        }
    }

    fn output(
        &mut self,
        writer: usize,
        frame: u64,
        fraction: u64,
        rate: u64,
        controls: &Controls,
    ) -> [f32; 2] {
        let last = frame + u64::from(fraction != 0);
        while last >= self.next_frame
            && self.stop_frame.is_none()
            && !controls.is_stopped()
            && !self.shutdown.load(Ordering::Acquire)
        {
            self.render(controls);
        }
        let first = self.sample(writer, frame);
        if fraction == 0 {
            return first;
        }
        let second = self.sample(writer, last);
        let fraction = fraction as f32 / rate as f32;
        std::array::from_fn(|channel| {
            first[channel] + (second[channel] - first[channel]) * fraction
        })
    }

    fn sample(&self, writer: usize, frame: u64) -> [f32; 2] {
        if frame < self.first_frame
            || frame >= self.next_frame
            || self.stop_frame.is_some_and(|stop| frame >= stop)
        {
            return [0.0; 2];
        }
        let offset = (frame - self.first_frame) as usize;
        let block = &self.history[offset / BUFFER_FRAMES];
        let index = offset % BUFFER_FRAMES;
        let mut result = [0.0; 2];
        for (route, bus) in block.writers.iter().zip(&block.buses) {
            if *route == writer {
                for (channel, sample) in result.iter_mut().zip(bus[index]) {
                    *channel += sample;
                }
            }
        }
        result
    }

    fn render(&mut self, controls: &Controls) {
        let pad_controls = controls.pad_controls();
        if let Some(pads) = &mut self.pads {
            let pad_controls = pad_controls.expect("pad controls are required");
            for _ in 0..COMMANDS_PER_BLOCK {
                let Some(message) = pad_controls.receive() else {
                    break;
                };
                if let TonicPadMessage::SetKey(key) | TonicPadMessage::SetPadAndKey { key, .. } =
                    message
                {
                    controls.select_key(key);
                }
                pads.apply(message);
            }
        }

        let audio = controls.audio().expect("audio controls are required");
        let [click, guide, track] = audio.writers();
        let pad = pad_controls.map_or(0, |controls| controls.writer());
        let mut block = RoutedBlock {
            writers: [click, guide, track, pad],
            buses: [[[0.0; 2]; BUFFER_FRAMES]; 4],
        };
        let started = controls.has_started();
        let written = if started {
            self.renderer
                .render(controls, |index, [click, guide, track]| {
                    block.buses[0][index] = click;
                    block.buses[1][index] = guide;
                    block.buses[2][index] = track;
                })
        } else {
            RenderedSpan {
                frames: BUFFER_FRAMES,
                track_end: 0,
            }
        };
        let pad_active = self.pads.as_ref().is_some_and(PadEngine::active);
        let pad_muted = audio.is_muted(MixerChannel::Pad);
        if let Some(pads) = &mut self.pads {
            for frame in &mut block.buses[3][..written.frames] {
                let sample = pads.render();
                if !pad_muted {
                    *frame = sample;
                }
            }
            pad_controls
                .expect("pad controls are required")
                .publish_status(pads.playback_status());
        }
        let end = self.next_frame + written.frames as u64;
        if written.track_end > 0 {
            self.routed_until[track] = self.next_frame + written.track_end as u64;
        }
        if written.frames > 0 {
            if started {
                self.routed_until[click] = end;
                self.routed_until[guide] = end;
            }
            if pad_active {
                self.routed_until[pad] = end;
            }
        }
        if written.frames < BUFFER_FRAMES {
            self.stop_frame = Some(end);
        }
        if self.history.len() == self.history_limit {
            self.history.pop_front();
            self.first_frame += BUFFER_FRAMES as u64;
        }
        self.history.push_back(block);
        self.next_frame += BUFFER_FRAMES as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::Sample;
    use crate::sampler::control::{AudioControls, PadControls};
    use crate::sampler::track::tests::TestWavs;
    use crate::sampler::track::TrackBank;
    use crate::sampler::{
        ClickMode, CueBank, CueConfig, Meter, MusicalKey, PadId, PadSampleBank, SamplerEvent,
        SamplerMessage, SamplerMessageQueue, TonicPadEqConfig, TonicPadMessage,
    };
    use std::sync::mpsc::{self, Receiver};
    use std::time::Instant;

    fn start(
        rates: Vec<u32>,
        tracks: Option<TrackBank>,
        send: impl FnOnce(&SamplerMessageQueue),
    ) -> (
        PadWorker,
        Vec<OutputReader>,
        Arc<Controls>,
        SamplerMessageQueue,
        Receiver<SamplerEvent>,
    ) {
        let min = *rates.iter().min().unwrap();
        let max = *rates.iter().max().unwrap();
        let audio = AudioControls::new(
            min,
            rates.len(),
            Meter::default(),
            ClickMode::Hard,
            true,
            true,
            0,
        )
        .unwrap();
        let (stop, did_stop) = mpsc::channel();
        let controls = Arc::new(Controls::new(
            300.0,
            Some(audio),
            Some(PadControls::new(1)),
            tracks.as_ref().map_or(0, TrackBank::len),
            stop,
        ));
        let queue = SamplerMessageQueue::new();
        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::SetAttack {
                milliseconds: 5.0,
            }))
            .unwrap();
        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::Start))
            .unwrap();
        send(&queue);
        queue.attach(&controls).unwrap();
        let frame = [0.2, 0.0];
        let guide = [0.0, 0.3];
        let hard = Sample::from_samples(frame.repeat(256)).unwrap();
        let count_one = Sample::from_samples(guide.repeat(256)).unwrap();
        let count_cues = CueBank::from_sample(
            CueConfig {
                id: "one".into(),
                path: std::path::PathBuf::new(),
            },
            count_one,
        )
        .unwrap();
        let renderer = Renderer::new(Some(&hard), None, max, tracks, Some(&count_cues)).unwrap();
        let tone = (0..64)
            .flat_map(|frame| {
                let phase = std::f32::consts::TAU * 160.0 * frame as f32 / max as f32;
                [0.0, -0.05 * phase.sin()]
            })
            .collect();
        let bank = PadSampleBank::test_bank(max, vec![tone]);
        let pads = PadEngine::new(
            bank,
            max,
            min,
            TonicPadEqConfig {
                min_cutoff_hz: 100.0,
                ..TonicPadEqConfig::default()
            },
        );
        let (worker, readers) =
            PadWorker::start(renderer, pads, rates, Arc::clone(&controls)).unwrap();
        (worker, readers, controls, queue, did_stop)
    }

    fn next(reader: &mut OutputReader, controls: &Controls) -> StereoBuffer {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !controls.is_stopped() {
            let mut ready = false;
            reader.pipe.queue.pop_if(|tag| {
                ready = tag == reader.block;
                false
            });
            if ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "output block {} was not prepared",
                reader.block
            );
            thread::sleep(Duration::from_micros(250));
        }
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
        reader.render(&mut buffer, controls);
        buffer
    }

    #[test]
    fn queues_consecutive_blocks_for_large_output_callbacks() {
        let wavs = TestWavs::new();
        let pcm: Vec<i16> = (1..=4096).collect();
        let bank = TrackBank::from_test_files([wavs.track("burst", 2560, 1, &pcm, 0)]).unwrap();
        let track = bank.id("burst").unwrap();
        let (_worker, mut readers, controls, _, _) = start(vec![2560, 2560], Some(bank), |queue| {
            for message in [
                SamplerMessage::StopGuide,
                SamplerMessage::SetTrack(Some(track)),
                SamplerMessage::SetClickWriter(1),
                SamplerMessage::SetGuideWriter(1),
                SamplerMessage::SetPadWriter(1),
                SamplerMessage::Start,
            ] {
                queue.send(message).unwrap();
            }
        });
        let reader = &mut readers[0];
        let blocks_per_callback = 1024 / BUFFER_FRAMES + 1;
        reader.render_ahead().set_blocks(blocks_per_callback as u64);

        for callback in 0..2 {
            let deadline = Instant::now() + Duration::from_secs(2);
            while reader.pipe.queue.len() < blocks_per_callback {
                assert!(
                    Instant::now() < deadline,
                    "output callback was not prepared"
                );
                thread::sleep(Duration::from_micros(250));
            }
            for block in 0..blocks_per_callback {
                let offset = (callback * blocks_per_callback + block) * BUFFER_FRAMES;
                let expected = std::array::from_fn(|i| [f32::from(pcm[offset + i]) / 32768.0; 2]);
                let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
                reader.render(&mut buffer, &controls);
                assert_eq!(buffer, expected);
            }
        }
    }

    #[test]
    fn mute_gates_track_and_pad_without_changing_their_levels_or_playback() {
        let wavs = TestWavs::new();
        let bank =
            TrackBank::from_test_files([wavs.track("track", 2560, 1, &[8192; 8192], 0)]).unwrap();
        let track = bank.id("track").unwrap();
        let (_worker, mut readers, controls, queue, _stop) =
            start(vec![2560, 2560], Some(bank), |queue| {
                for message in [
                    SamplerMessage::SetMuted(MixerChannel::Click, true),
                    SamplerMessage::SetMuted(MixerChannel::Track, true),
                    SamplerMessage::SetMuted(MixerChannel::Pad, true),
                    SamplerMessage::StopGuide,
                    SamplerMessage::SetTrack(Some(track)),
                    SamplerMessage::SetPadWriter(1),
                    SamplerMessage::Start,
                ] {
                    queue.send(message).unwrap();
                }
            });
        queue.send(SamplerMessage::SetTrackVolume(0.5)).unwrap();
        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::SetVolume(0.5)))
            .unwrap();
        for _ in 0..4 {
            for reader in &mut readers {
                assert_eq!(next(reader, &controls), [[0.0; 2]; BUFFER_FRAMES]);
            }
        }
        let status = controls.playback_status();
        assert_eq!(status.track.unwrap().id, track);
        let pad = status.pad.unwrap();
        assert!(pad.playing);
        assert_eq!(pad.volume, 0.5);
        assert_eq!(status.mixer.unwrap().track_volume, 0.5);

        queue
            .send(SamplerMessage::ToggleMute(MixerChannel::Track))
            .unwrap();
        queue
            .send(SamplerMessage::ToggleMute(MixerChannel::Pad))
            .unwrap();
        for _ in 0..4 {
            let track = next(&mut readers[0], &controls);
            let pad = next(&mut readers[1], &controls);
            if track[0] == [0.125; 2] && pad.iter().any(|frame| frame[1].abs() > 0.001) {
                return;
            }
        }
        panic!("track and pad did not return after unmuting");
    }

    #[test]
    fn splits_all_three_routes_at_mixed_rates_then_combines_them_live() {
        let (_worker, mut readers, controls, queue, _stop) =
            start(vec![2560, 1280, 2560], None, |queue| {
                queue.send(SamplerMessage::SetGuideWriter(1)).unwrap();
                queue.send(SamplerMessage::SetPadWriter(2)).unwrap();
                queue.send(SamplerMessage::CountIn).unwrap();
                queue.send(SamplerMessage::Start).unwrap();
            });
        let mut guide = [[0.0; 2]; BUFFER_FRAMES];
        for block in 0..18 {
            let click = next(&mut readers[0], &controls);
            let pad = next(&mut readers[2], &controls);
            if block % 2 == 0 {
                guide = next(&mut readers[1], &controls);
            }
            assert!(click.iter().all(|frame| frame[1] == 0.0));
            assert!(pad.iter().all(|frame| frame[0] == 0.0));
            assert!(pad[32..].iter().any(|frame| frame[1] < -0.04));
            if block >= 16 {
                assert!(guide[2][1] > 0.1);
            } else {
                assert_eq!(guide, [[0.0; 2]; BUFFER_FRAMES]);
            }
        }

        queue.send(SamplerMessage::SetClickWriter(1)).unwrap();
        queue.send(SamplerMessage::SetPadWriter(1)).unwrap();
        queue.send(SamplerMessage::CountIn).unwrap();
        let mut shared_guide_mix = false;
        let mut shared_click_mix = false;
        let mut peak_shared_guide = 0.0_f32;
        for block in 18..36 {
            next(&mut readers[0], &controls);
            let pad = next(&mut readers[2], &controls);
            if block >= 22 {
                assert_eq!(pad, [[0.0; 2]; BUFFER_FRAMES]);
            }
            if block % 2 == 0 {
                let shared = next(&mut readers[1], &controls);
                peak_shared_guide = shared
                    .iter()
                    .fold(peak_shared_guide, |peak, frame| peak.max(frame[1]));
                shared_guide_mix |= shared
                    .iter()
                    .any(|frame| frame[1] > 0.12 && frame[1] < 0.16);
                shared_click_mix |= shared
                    .iter()
                    .any(|frame| frame[0] > 0.18 && frame[1] < -0.04);
            }
        }
        assert!(shared_guide_mix, "peak guide {peak_shared_guide}");
        assert!(shared_click_mix);
    }

    #[test]
    fn global_stop_waits_for_the_pad_route_to_consume_the_boundary() {
        let (_worker, mut readers, controls, queue, stop) =
            start(vec![2560, 2560], None, |queue| {
                queue.send(SamplerMessage::SetPadWriter(1)).unwrap();
                queue.send(SamplerMessage::Start).unwrap();
                queue.send(SamplerMessage::Stop).unwrap();
            });
        for _ in 0..17 {
            next(&mut readers[0], &controls);
        }
        assert_eq!(stop.try_recv(), Ok(SamplerEvent::Playing));
        assert_eq!(stop.try_recv(), Err(TryRecvError::Empty));
        for _ in 0..16 {
            let pad = next(&mut readers[1], &controls);
            assert!(pad[32..].iter().any(|frame| frame[1] < -0.04));
        }
        assert_eq!(
            stop.recv_timeout(Duration::from_secs(2)),
            Ok(SamplerEvent::Stopped)
        );
        assert_eq!(next(&mut readers[0], &controls), [[0.0; 2]; BUFFER_FRAMES]);
        assert!(queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::Start))
            .is_err());
    }

    #[test]
    fn resumes_the_backing_track_at_the_next_buffer_after_pause() {
        let wavs = TestWavs::new();
        let pcm: Vec<i16> = (1..=512).collect();
        let bank = TrackBank::from_test_files([wavs.track("test", 2560, 1, &pcm, 0)]).unwrap();
        let track = bank.id("test").unwrap();
        let (_worker, mut readers, controls, queue, stop) =
            start(vec![2560, 2560], Some(bank), |queue| {
                queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
                queue.send(SamplerMessage::SetClickWriter(1)).unwrap();
                queue.send(SamplerMessage::SetGuideWriter(1)).unwrap();
                queue.send(SamplerMessage::SetPadWriter(1)).unwrap();
                queue.send(SamplerMessage::Start).unwrap();
            });
        let mut guide_started = false;
        let mut track_started = false;
        for _ in 0..32 {
            let track = next(&mut readers[0], &controls);
            guide_started |= next(&mut readers[1], &controls)
                .iter()
                .any(|frame| *frame != [0.0; 2]);
            if track[0] != [0.0; 2] {
                assert_eq!(track[0], [1.0 / 32768.0; 2]);
                track_started = true;
                break;
            }
        }
        assert!(guide_started);
        assert!(track_started);

        queue.send(SamplerMessage::Pause).unwrap();
        for reader in &mut readers {
            let mut buffer = [[1.0; 2]; BUFFER_FRAMES];
            for _ in 0..3 {
                reader.render(&mut buffer, &controls);
                assert_eq!(buffer, [[0.0; 2]; BUFFER_FRAMES]);
            }
        }
        assert_eq!(stop.try_recv(), Ok(SamplerEvent::Playing));
        assert_eq!(stop.try_recv(), Ok(SamplerEvent::Paused));

        queue.send(SamplerMessage::Start).unwrap();
        let expected = std::array::from_fn(|i| [f32::from(pcm[BUFFER_FRAMES + i]) / 32768.0; 2]);
        assert_eq!(next(&mut readers[0], &controls), expected);
    }

    #[test]
    fn shares_key_commands_between_the_pad_and_track_on_the_render_worker() {
        let wavs = TestWavs::new();
        let rate = 2560;
        let pcm: Vec<i16> = (0..4096)
            .map(|frame| {
                let phase = std::f32::consts::TAU * 220.0 * frame as f32 / rate as f32;
                (phase.sin() * 12_000.0) as i16
            })
            .collect();
        let bank = TrackBank::from_test_files([wavs.track("test", rate, 1, &pcm, 0)]).unwrap();
        let track = bank.id("test").unwrap();
        let (_worker, mut readers, controls, queue, _) = start(vec![rate], Some(bank), |queue| {
            for message in [
                SamplerMessage::SetKey(MusicalKey::B),
                SamplerMessage::StopGuide,
                SamplerMessage::SetTrack(Some(track)),
                SamplerMessage::SetClickVolume(0.0),
                SamplerMessage::Start,
            ] {
                queue.send(message).unwrap();
            }
        });
        let reader = &mut readers[0];
        let mut audio = Vec::new();
        for _ in 0..8 {
            audio.extend(next(reader, &controls));
        }
        assert_eq!(controls.key(), Some(MusicalKey::B));
        let crossings = |frames: &[[f32; 2]]| {
            frames
                .windows(2)
                .filter(|pair| pair[0][0] <= 0.0 && pair[1][0] > 0.0)
                .count()
        };
        assert!((73..=75).contains(&crossings(&audio[256..])));

        queue
            .send(SamplerMessage::TonicPad(TonicPadMessage::SetPadAndKey {
                pad: PadId(0),
                key: MusicalKey::G,
            }))
            .unwrap();
        audio.clear();
        for _ in 0..8 {
            audio.extend(next(reader, &controls));
        }
        assert_eq!(controls.key(), Some(MusicalKey::G));
        assert!((58..=60).contains(&crossings(&audio[256..])));
    }

    #[test]
    fn mixes_the_track_on_the_pad_worker_and_drains_its_route_before_stop() {
        let wavs = TestWavs::new();
        let config = wavs.track("test", 2560, 1, &vec![4096; 3000], 1);
        let bank = TrackBank::from_test_files([config]).unwrap();
        let track = bank.id("test").unwrap();
        let (_worker, mut readers, controls, _, stop) =
            start(vec![2560, 2560], Some(bank), |queue| {
                queue.send(SamplerMessage::StopGuide).unwrap();
                queue.send(SamplerMessage::SetTrack(Some(track))).unwrap();
                queue.send(SamplerMessage::SetTrackWriter(1)).unwrap();
                queue.send(SamplerMessage::Start).unwrap();
                queue.send(SamplerMessage::Stop).unwrap();
            });
        for _ in 0..15 {
            let backing = next(&mut readers[1], &controls);
            assert!(backing.iter().all(|&frame| frame == [0.125; 2]));
            let click_and_pad = next(&mut readers[0], &controls);
            assert!(click_and_pad[32..].iter().any(|frame| frame[1] < -0.04));
        }
        for _ in 0..2 {
            next(&mut readers[0], &controls);
        }
        assert_eq!(stop.try_recv(), Ok(SamplerEvent::Playing));
        assert_eq!(stop.try_recv(), Err(TryRecvError::Empty));
        let last = next(&mut readers[1], &controls);
        assert!(last.iter().all(|frame| frame[0] == 0.125));
        assert_eq!(
            stop.recv_timeout(Duration::from_secs(2)),
            Ok(SamplerEvent::Stopped)
        );
        assert_eq!(next(&mut readers[1], &controls), [[0.0; 2]; BUFFER_FRAMES]);
    }

    #[test]
    fn queued_and_live_brightness_change_the_rendered_pad_bus() {
        let brightness = |value| SamplerMessage::TonicPad(TonicPadMessage::SetBrightness(value));
        let (_worker, mut readers, controls, queue, _stop) = start(vec![2560], None, |queue| {
            queue.send(brightness(-2.0)).unwrap();
        });
        let reader = &mut readers[0];
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
        for _ in 0..10 {
            buffer = next(reader, &controls);
        }
        let peak = |buffer: &StereoBuffer| {
            assert!(buffer.iter().all(|frame| frame[0] == 0.0));
            buffer
                .iter()
                .map(|frame| frame[1].abs())
                .fold(0.0, f32::max)
        };
        assert!((0.008..0.015).contains(&peak(&buffer)));

        queue.send(brightness(2.0)).unwrap();
        for _ in 0..10 {
            buffer = next(reader, &controls);
        }
        assert!(peak(&buffer) > 0.04);
    }

    #[test]
    fn reader_fades_on_an_underrun_and_skips_stale_blocks() {
        let (worker, mut readers, controls, _, _) = start(vec![2560], None, |_| {});
        drop(worker);
        let reader = &mut readers[0];
        let first = next(reader, &controls);
        let mut buffer = [[0.0; 2]; BUFFER_FRAMES];
        reader.render(&mut buffer, &controls);
        assert_eq!(buffer[0], first[BUFFER_FRAMES - 1]);
        assert_eq!(buffer[UNDERRUN_FADE], [0.0; 2]);

        let mut stale = [0; OUTPUT_WORDS];
        stale[0] = 1;
        assert!(reader.pipe.queue.push(stale));
        let mut recovered = [u64::from(1.0_f32.to_bits()); OUTPUT_WORDS];
        recovered[0] = 2;
        recovered[1] = (3 * BUFFER_FRAMES) as u64;
        assert!(reader.pipe.queue.push(recovered));
        reader.render(&mut buffer, &controls);
        assert_eq!(buffer[0], [0.0; 2]);
        assert_eq!(buffer[UNDERRUN_FADE], [1.0, 0.0]);
    }
}
