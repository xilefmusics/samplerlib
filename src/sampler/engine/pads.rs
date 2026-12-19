use super::dsp::{eq::TonicPadEq, Cursor, Kernel, Ramp};
use super::*;

struct Voice {
    pad: usize,
    step: f64,
    kernel: Option<usize>,
    cursor: Cursor,
    gain: Ramp,
    retiring: bool,
}

pub struct Pads<'a> {
    assets: Vec<Pad<'a>>,
    levels: Vec<(f32, f32)>,
    kernels: Vec<Kernel>,
    voices: [Option<Voice>; 4],
    selected: Option<usize>,
    key: Key,
    playing: bool,
    dirty: bool,
    eq: TonicPadEq,
    volume: Ramp,
    attack: f32,
    release: f32,
    db: f32,
}

impl Default for Pads<'_> {
    fn default() -> Self {
        Self {
            assets: Vec::new(),
            levels: Vec::new(),
            kernels: Vec::new(),
            voices: Default::default(),
            selected: None,
            key: Key::default(),
            playing: false,
            dirty: false,
            eq: TonicPadEq::new(SAMPLE_RATE, SAMPLE_RATE, Default::default()),
            volume: Ramp::new(1.0),
            attack: 5039.0,
            release: 5039.0,
            db: 0.0,
        }
    }
}

impl Pads<'_> {
    pub fn active(&self) -> bool {
        self.playing || self.voices.iter().any(Option::is_some) || self.eq.has_tail()
    }

    pub fn set_key(&mut self, key: Key) {
        self.dirty |= self.playing && key.to_int() != self.key.to_int();
        self.key = key;
    }

    fn release_voices(&mut self) {
        for slot in &mut self.voices {
            if let Some(voice) = slot {
                if voice.gain.value() == 0.0 {
                    *slot = None;
                } else if voice.gain.target != 0.0 {
                    voice.gain.retarget(0.0, frames(self.release.max(5.0)));
                }
            }
        }
    }

    fn reconcile(&mut self) {
        let Some(pad) = self.selected else { return };
        let Some(slot) = self.voices.iter().position(Option::is_none) else {
            if !self.voices.iter().flatten().any(|v| v.retiring) {
                if let Some(voice) = self
                    .voices
                    .iter_mut()
                    .flatten()
                    .filter(|v| v.gain.target == 0.0)
                    .min_by(|a, b| a.gain.value().total_cmp(&b.gain.value()))
                {
                    if voice.gain.remaining() > frames(10.0) {
                        voice.gain.retarget(0.0, frames(10.0));
                    }
                    voice.retiring = true;
                }
            }
            return;
        };
        self.release_voices();
        let semitones = self.key.to_int() as i8 - self.assets[pad].key.to_int() as i8;
        let mut gain = Ramp::new(0.0);
        gain.retarget(1.0, frames(self.attack.max(5.0)));
        self.voices[slot] = Some(Voice {
            pad,
            step: 2f64.powf(f64::from(semitones) / 12.0),
            kernel: usize::try_from(semitones - 1).ok(),
            cursor: Cursor::default(),
            gain,
            retiring: false,
        });
        self.dirty = false;
    }

    pub fn set_gain(&mut self, value: f32, db: f32) {
        self.db = db;
        if self.volume.target != value {
            self.volume.retarget(value, frames(20.0));
        }
    }

    pub fn render(&mut self, out: &mut [StereoFrame]) {
        if !self.active() && self.volume.remaining() == 0 {
            out.fill([0.0; 2]);
            return;
        }
        for frame in out {
            if self.dirty {
                self.reconcile();
            }
            let mut mixed = [0.0; 2];
            let mut peak = 0.0;
            for slot in &mut self.voices {
                let Some(v) = slot else { continue };
                let asset = &self.assets[v.pad];
                let (gain, bound) = self.levels[v.pad];
                let envelope = v.gain.value();
                peak += envelope * bound;
                if gain != 0.0 {
                    let sample = match v.kernel {
                        Some(k) => self.kernels[k].read(asset, &v.cursor),
                        None => v.cursor.linear(asset),
                    };
                    for i in 0..2 {
                        mixed[i] += sample[i] * (gain * envelope);
                    }
                }
                v.cursor.advance(asset, v.step);
                v.gain.advance();
                if v.gain.target == 0.0 && v.gain.remaining() == 0 {
                    *slot = None;
                }
            }
            if peak > 0.75 {
                mixed = mixed.map(|v| v * (0.75 / peak));
            }
            let gain = self.volume.value();
            *frame = self.eq.process_frame(mixed).map(|v| v * gain);
            self.volume.advance();
        }
    }
}

impl Sampler<'_> {
    pub fn pad_set_eq(&mut self, config: TonicPadEqConfig) -> Result<(), SamplerError> {
        self.ensure_open()?;
        config
            .validate()
            .map_err(|_| SamplerError::InvalidParameter)?;
        self.pads.eq = TonicPadEq::new(SAMPLE_RATE, SAMPLE_RATE, config);
        Ok(())
    }

    pub fn pad_select(&mut self, id: Uuid) -> Result<(), SamplerError> {
        self.ensure_open()?;
        let index = find(&self.pads.assets, id, |p| p.id)?;
        if self.pads.selected != Some(index) {
            let playing = self.pad_active();
            if playing {
                self.pad_set_active(false);
            }
            self.pads.selected = Some(index);
            if playing {
                self.pad_set_active(true);
            }
        }
        Ok(())
    }
}

pub trait PadSwitch {
    fn commit_pad(&mut self, switch: PendingSwitch);
}

impl PadSwitch for Sampler<'_> {
    fn commit_pad(&mut self, switch: PendingSwitch) {
        match switch {
            PendingSwitch::Start(id) => {
                if self.pad_select(id).is_ok() {
                    self.pad_set_active(true);
                }
            }
            PendingSwitch::Stop => self.pad_set_active(false),
            PendingSwitch::None => {}
        }
    }
}

impl<'a> PadSampler<'a> for Sampler<'a> {
    fn pad_register(&mut self, pad: Pad<'a>) -> Result<(), SamplerError> {
        self.ensure_open()?;
        if !pad.is_valid() {
            return Err(SamplerError::InvalidAsset(pad.id));
        }
        if self.pad_get(pad.id).is_some() {
            return Err(SamplerError::DuplicateId(pad.id));
        }
        let mut peak = 0.0f32;
        for &v in pad.samples.as_flattened() {
            if !v.is_finite() {
                return Err(SamplerError::InvalidAsset(pad.id));
            }
            peak = peak.max(v.abs());
        }
        let pads = &mut self.pads;
        let up = 11 - pad.key.to_int() as usize;
        while pads.kernels.len() < up {
            let ratio = 2f64.powf((pads.kernels.len() + 1) as f64 / 12.0);
            pads.kernels.push(Kernel::new(0.90 / ratio, 32));
        }
        let kernel_peak = pads.kernels[..up]
            .iter()
            .map(|k| k.peak_bound)
            .fold(1.0, f64::max);
        let overlap = if pad.has_crossfade() && pad.crossfade == LoopCrossfade::EqualPower {
            std::f64::consts::SQRT_2
        } else {
            1.0
        };
        let bound = f64::from(peak) * kernel_peak * overlap;
        let gain = if peak == 0.0 {
            0.0
        } else {
            f64::from(pad.gain_linear()).min(0.75 / bound)
        };
        pads.levels.push((gain as f32, (gain * bound) as f32));
        if pads.selected.is_none() {
            pads.selected = Some(pads.assets.len());
            pads.key = if self.key_explicit { self.key } else { pad.key };
            if !self.key_explicit && self.track_current().is_none() {
                self.key = pad.key;
            }
        }
        self.pads.assets.push(pad);
        Ok(())
    }

    fn pad_unregister(&mut self, id: Uuid) -> Result<(), SamplerError> {
        self.ensure_open()?;
        let index = find(&self.pads.assets, id, |p| p.id)?;
        if self.reserved(Slot::Pad, id)
            || self.pads.voices.iter().flatten().any(|v| v.pad == index)
            || (self.pad_active() && self.pads.selected == Some(index))
        {
            return Err(SamplerError::AssetInUse(id));
        }
        let pads = &mut self.pads;
        pads.assets.remove(index);
        pads.levels.remove(index);
        for v in pads.voices.iter_mut().flatten() {
            if v.pad > index {
                v.pad -= 1;
            }
        }
        pads.selected = pads.selected.and_then(|i| {
            if i == index {
                None
            } else {
                Some(i - usize::from(i > index))
            }
        });
        Ok(())
    }

    fn pad_list(&self) -> &[Pad<'a>] {
        &self.pads.assets
    }
    fn pad_get(&self, id: Uuid) -> Option<&Pad<'a>> {
        self.pad_list().iter().find(|p| p.id == id)
    }
    fn pad_switch(&mut self, id: Option<Uuid>) -> Result<(), SamplerError> {
        self.schedule(
            Transition {
                pad: id.into(),
                ..Default::default()
            },
            Slot::Pad,
        )
    }
    fn pad_pending(&self) -> PendingSwitch {
        self.pending_switch(Slot::Pad)
    }
    fn pad_current(&self) -> Option<&Pad<'a>> {
        self.pads.selected.map(|i| &self.pads.assets[i])
    }
    fn pad_set_active(&mut self, active: bool) {
        if self.closed() || self.pads.playing == active {
            return;
        }
        let Some(id) = self.pad_current().map(|p| p.id) else {
            return;
        };
        self.pads.playing = active;
        self.pads.dirty = active;
        if active {
            self.emit(SamplerEvent::PadStarted { id });
        } else {
            self.pads.release_voices();
            self.emit(SamplerEvent::PadStopped { id });
        }
    }
    fn pad_active(&self) -> bool {
        !self.closed() && self.pads.playing
    }
    fn pad_set_attack_ms(&mut self, ms: f32) {
        if !self.closed() && valid_ms(ms) {
            self.pads.attack = ms;
        }
    }
    fn pad_attack_ms(&self) -> f32 {
        self.pads.attack
    }
    fn pad_set_release_ms(&mut self, ms: f32) {
        if !self.closed() && valid_ms(ms) {
            self.pads.release = ms;
        }
    }
    fn pad_release_ms(&self) -> f32 {
        self.pads.release
    }
    fn pad_set_brightness(&mut self, brightness: f32) {
        if !self.closed() {
            self.pads.eq.set_brightness(brightness);
        }
    }
    fn pad_brightness(&self) -> f32 {
        self.pads.eq.brightness()
    }
    fn pad_set_gain_db(&mut self, db: f32) {
        if !self.closed() && valid_db(db) && self.pads.db != db {
            self.pads.set_gain(linear(db), db);
        }
    }
    fn pad_gain_db(&self) -> f32 {
        self.pads.db
    }
}
