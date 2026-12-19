use super::dsp::Ramp;
use super::*;
use signalsmith_stretch::Stretch;

const CHUNK: usize = 128;
const FADE: usize = 240;

struct Processor {
    stretch: Stretch,
    scratch: Vec<StereoFrame>,
    output: [StereoFrame; CHUNK],
    next: usize,
    input: i64,
    remainder: f64,
    ready: bool,
}

impl Processor {
    fn new() -> Self {
        let stretch = Stretch::preset_default(2, SAMPLE_RATE);
        let capacity = 2 * (stretch.input_latency() + stretch.output_latency());
        Self {
            stretch,
            scratch: vec![[0.0; 2]; capacity.max(20 * CHUNK)],
            output: [[0.0; 2]; CHUNK],
            next: CHUNK,
            input: 0,
            remainder: 0.0,
            ready: false,
        }
    }

    fn read(&mut self, pcm: &[StereoFrame], n: usize) {
        let src = (self.input.max(0) as usize).min(pcm.len());
        let start = (self.input.saturating_neg().max(0) as usize).min(n);
        let size = (n - start).min(pcm.len() - src);
        self.scratch[..start].fill([0.0; 2]);
        self.scratch[start..start + size].copy_from_slice(&pcm[src..src + size]);
        self.scratch[start + size..n].fill([0.0; 2]);
        self.input += n as i64;
    }

    fn process(&mut self, pcm: &[StereoFrame], rate: f64, n: usize) {
        let exact = rate * n as f64 + self.remainder;
        let size = exact.round() as usize;
        self.remainder = exact - size as f64;
        self.read(pcm, size);
        self.stretch.process(
            self.scratch[..size].as_flattened(),
            self.output[..n].as_flattened_mut(),
        );
    }

    fn next(&mut self, pcm: &[StereoFrame], position: f64, rate: f64, pitch: i8) -> StereoFrame {
        if position < 0.0 || position >= pcm.len() as f64 {
            return [0.0; 2];
        }
        if rate == 1.0 && pitch == 0 {
            return pcm[position as usize];
        }
        if !self.ready {
            self.stretch.reset();
            self.stretch
                .set_transpose_factor_semitones(f32::from(pitch), None);
            let latency = self.stretch.input_latency();
            let mut preroll = self.stretch.output_latency();
            let seek = 2 * (latency + preroll);
            self.input = position.round() as i64 + latency as i64 - seek as i64;
            self.read(pcm, seek);
            self.stretch.seek(self.scratch[..seek].as_flattened(), rate);
            self.remainder = 0.0;
            while preroll > 0 {
                let n = preroll.min(CHUNK);
                self.process(pcm, rate, n);
                preroll -= n;
            }
            self.next = CHUNK;
            self.ready = true;
        }
        if self.next == CHUNK {
            self.process(pcm, rate, CHUNK);
            self.next = 0;
        }
        self.next += 1;
        self.output[self.next - 1]
    }
}

struct Pickup {
    section: usize,
    target: f64,
    remaining: u64,
    duration: u64,
}

impl Pickup {
    fn mix(&mut self, outgoing: StereoFrame, incoming: StereoFrame) -> StereoFrame {
        let elapsed = self.duration.saturating_sub(self.remaining);
        self.remaining = self.remaining.saturating_sub(1);
        if self.remaining == 0 {
            return incoming;
        }
        let t = elapsed as f32 / (self.duration - 1) as f32;
        let (head, tail) = (t * std::f32::consts::FRAC_PI_2).sin_cos();
        std::array::from_fn(|ch| outgoing[ch] * tail + incoming[ch] * head)
    }
}

pub struct Backing<'a> {
    assets: Vec<Track<'a>>,
    pub current: Option<Track<'a>>,
    processors: Option<Box<[Processor; 2]>>,
    pickup: Option<Pickup>,
    position: f64,
    rate: f64,
    pitch: i8,
    history: [StereoFrame; FADE],
    cursor: usize,
    fade: usize,
    envelope: Ramp,
    attack: f32,
    release: f32,
    pub gain: Gain,
    pub ended: bool,
    silent_since_end: bool,
}

impl Default for Backing<'_> {
    fn default() -> Self {
        Self {
            assets: Vec::new(),
            current: None,
            processors: None,
            pickup: None,
            position: 0.0,
            rate: 1.0,
            pitch: 0,
            history: [[0.0; 2]; FADE],
            cursor: 0,
            fade: FADE,
            envelope: Ramp::new(1.0),
            attack: 0.0,
            release: 0.0,
            gain: Gain::default(),
            ended: false,
            silent_since_end: false,
        }
    }
}

pub fn anchor(track: &Track<'_>) -> Option<i64> {
    let beats =
        (track.offset_beats_till_first_bar as f64 * track.frames_per_beat(SAMPLE_RATE)).round();
    if beats < i64::MIN as f64 || beats >= -(i64::MIN as f64) {
        return None;
    }
    track.first_beat_frame().checked_add(beats as i64)
}

impl<'a> Backing<'a> {
    pub fn start(&mut self, track: Track<'a>, position: f64, bpm: Bpm, key: Key) {
        self.current = Some(track);
        self.history.fill([0.0; 2]);
        self.envelope = Ramp::new(0.0);
        self.envelope.retarget(1.0, frames(self.attack));
        self.seek(position);
        self.tune(bpm, key);
        self.fade = FADE;
    }

    pub fn stop(&mut self) {
        self.cancel_pickup();
        if frames(self.release) == 0 || self.ended {
            self.current = None;
        } else {
            self.envelope.retarget(0.0, frames(self.release));
        }
    }

    pub fn seek(&mut self, position: f64) {
        self.pickup = None;
        if self.silent_since_end {
            self.history.fill([0.0; 2]);
            self.silent_since_end = false;
        }
        self.position = position;
        self.fade = 0;
        self.ended = false;
        if let Some(processors) = &mut self.processors {
            processors[0].ready = false;
        }
    }

    pub fn pickup_section(&self) -> Option<usize> {
        self.pickup.as_ref().map(|p| p.section)
    }

    pub fn cancel_pickup(&mut self) {
        if self.pickup.take().is_some() {
            self.fade = 0;
        }
    }

    pub fn begin_pickup(&mut self, section: usize, target: f64, remaining: u64) {
        let duration = remaining.min((target / self.rate) as u64);
        if duration < 2 || target > self.current.as_ref().unwrap().len() as f64 {
            return;
        }
        self.processors.as_mut().unwrap()[1].ready = false;
        self.pickup = Some(Pickup {
            section,
            target,
            remaining,
            duration,
        });
    }

    pub fn jump_to(&mut self, position: f64) {
        if self
            .pickup
            .as_ref()
            .is_some_and(|p| p.target == position && p.remaining == 0)
        {
            self.processors.as_mut().unwrap().swap(0, 1);
            self.pickup = None;
            self.position = position;
            self.ended = false;
            self.silent_since_end = false;
            self.fade = FADE;
        } else if self.position.round() != position || self.pickup.is_some() {
            self.seek(position);
        }
    }

    pub fn tune(&mut self, bpm: Bpm, key: Key) {
        let Some(track) = &self.current else { return };
        let rate = bpm.value() / track.bpm.value();
        let pitch = track.transpose_semitones(key);
        if self.rate != rate || self.pitch != pitch {
            self.cancel_pickup();
            self.rate = rate;
            self.pitch = pitch;
            if !self.ended {
                self.seek(self.position);
            }
        }
    }

    pub fn render(&mut self, out: &mut [StereoFrame]) -> Option<(usize, Uuid)> {
        let Some(track) = &self.current else {
            out.fill([0.0; 2]);
            return None;
        };
        if self.ended && self.pickup.is_none() {
            self.silent_since_end = true;
            out.fill([0.0; 2]);
            return None;
        }
        let pcm = track.samples;
        let direct = self.rate == 1.0 && self.pitch == 0;
        if direct
            && self.pickup.is_none()
            && self.position >= 0.0
            && self.fade == FADE
            && self.envelope.remaining() == 0
            && self.envelope.target == 1.0
        {
            let start = (self.position as usize).min(pcm.len());
            let n = out.len().min(pcm.len() - start);
            let input = &pcm[start..start + n];
            let history = &input[n.saturating_sub(FADE)..];
            let first = history.len().min(FADE - self.cursor);
            self.history[self.cursor..self.cursor + first].copy_from_slice(&history[..first]);
            self.history[..history.len() - first].copy_from_slice(&history[first..]);
            self.cursor = (self.cursor + history.len()) % FADE;
            if self.gain.value == 1.0 {
                out[..n].copy_from_slice(input);
            } else {
                for (dst, sample) in out.iter_mut().zip(input) {
                    *dst = sample.map(|x| x * self.gain.value);
                }
            }
            out[n..].fill([0.0; 2]);
            self.position += n as f64;
            self.ended = start + n == pcm.len();
            self.silent_since_end = n < out.len();
            return self.ended.then_some((n, track.id));
        }
        let mut end = None;
        let processors = self.processors.as_mut().unwrap();
        for (i, dst) in out.iter_mut().enumerate() {
            let mut sample = processors[0].next(pcm, self.position, self.rate, self.pitch);
            if let Some(pickup) = &mut self.pickup {
                let position = pickup.target - pickup.remaining as f64 * self.rate;
                let incoming = processors[1].next(pcm, position, self.rate, self.pitch);
                sample = pickup.mix(sample, incoming);
            }
            let audible = self.position >= 0.0;
            self.position += self.rate;
            if self.fade < FADE {
                let t = self.fade as f32 / (FADE - 1) as f32;
                let weight = t * t * (3.0 - 2.0 * t);
                let old = self.history[(self.cursor + FADE - 1 - self.fade) % FADE];
                sample = std::array::from_fn(|ch| old[ch] + (sample[ch] - old[ch]) * weight);
                self.fade += 1;
            } else {
                self.history[self.cursor] = sample;
                self.cursor = (self.cursor + 1) % FADE;
            }
            let gain = self.gain.value * self.envelope.value();
            *dst = sample.map(|v| v * gain);
            if audible || self.envelope.target == 0.0 {
                self.envelope.advance();
            }
            let released = self.envelope.target == 0.0 && self.envelope.remaining() == 0;
            if released || (self.pickup.is_none() && self.position >= pcm.len() as f64) {
                end = Some((i + 1, track.id));
                self.ended = true;
                self.silent_since_end = i + 1 < out.len();
                out[i + 1..].fill([0.0; 2]);
                if self.envelope.target == 0.0 {
                    self.current = None;
                }
                break;
            }
        }
        end
    }
}

impl<'a> TrackSampler<'a> for Sampler<'a> {
    fn track_register(&mut self, track: Track<'a>) -> Result<(), SamplerError> {
        self.ensure_open()?;
        if !track.is_valid()
            || !valid_bpm(track.bpm)
            || anchor(&track).is_none_or(|v| v >= track.len() as i64)
        {
            return Err(SamplerError::InvalidAsset(track.id));
        }
        if self.track_get(track.id).is_some() {
            return Err(SamplerError::DuplicateId(track.id));
        }
        self.backing
            .processors
            .get_or_insert_with(|| Box::new([Processor::new(), Processor::new()]));
        self.backing.assets.push(track);
        Ok(())
    }

    fn track_unregister(&mut self, id: Uuid) -> Result<(), SamplerError> {
        self.ensure_open()?;
        let i = find(self.track_list(), id, |v| v.id)?;
        if self.reserved(Slot::Track, id)
            || self.track_current().is_some_and(|t| t.id == id)
            || self.guide_list().iter().any(|g| g.track_id == Some(id))
        {
            return Err(SamplerError::AssetInUse(id));
        }
        self.backing.assets.remove(i);
        if self.backing.assets.is_empty() {
            self.backing.processors = None;
        }
        self.forget(id, Slot::Track);
        Ok(())
    }

    fn track_list(&self) -> &[Track<'a>] {
        &self.backing.assets
    }
    fn track_get(&self, id: Uuid) -> Option<&Track<'a>> {
        self.track_list().iter().find(|t| t.id == id)
    }
    fn track_switch(&mut self, id: Option<Uuid>) -> Result<(), SamplerError> {
        self.schedule(
            Transition {
                track: id.into(),
                ..Default::default()
            },
            Slot::Track,
        )
    }
    fn track_pending(&self) -> PendingSwitch {
        self.pending_switch(Slot::Track)
    }
    fn track_current(&self) -> Option<&Track<'a>> {
        self.backing.current.as_ref()
    }
    fn track_set_attack_ms(&mut self, ms: f32) {
        if !self.closed() && valid_ms(ms) {
            self.backing.attack = ms;
        }
    }
    fn track_attack_ms(&self) -> f32 {
        self.backing.attack
    }
    fn track_set_release_ms(&mut self, ms: f32) {
        if !self.closed() && valid_ms(ms) {
            self.backing.release = ms;
        }
    }
    fn track_release_ms(&self) -> f32 {
        self.backing.release
    }
    fn track_set_gain_db(&mut self, db: f32) {
        if !self.closed() {
            self.backing.gain.set(db);
        }
    }
    fn track_gain_db(&self) -> f32 {
        self.backing.gain.db
    }
}
