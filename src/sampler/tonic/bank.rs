use super::{invalid, MusicalKey, PadId};
use crate::sample::Sample;
use std::collections::HashMap;
use std::f64::consts::FRAC_PI_2;
use std::io;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopCrossfade {
    #[default]
    EqualPower,
    Linear,
}

#[derive(Clone, Debug)]
pub struct PadConfig {
    pub id: String,
    pub key: MusicalKey,
    pub loop_crossfade_frames: usize,
    pub crossfade: LoopCrossfade,
    pub gain_db: f32,
}

pub struct PadSampleBank {
    pub samples: Vec<PadSample>,
    ids: HashMap<String, PadId>,
}

pub struct PadSample {
    pub config: PadConfig,
    pub rate: u32,
    pub pcm: Vec<f32>,
    pub peak: f64,
    pub gain: f64,
}

impl PadSampleBank {
    pub fn empty() -> Self {
        Self {
            samples: Vec::new(),
            ids: HashMap::new(),
        }
    }

    pub fn from_sample(config: PadConfig, sample: Sample) -> io::Result<Self> {
        if config.id.trim().is_empty() {
            return Err(invalid("pad ID must be nonempty"));
        }
        let id = config.id.clone();
        let pad = PadSample::new(
            &config,
            sample.sample_rate(),
            sample.channels(),
            sample.into_samples(),
        )?;
        Ok(Self {
            samples: vec![pad],
            ids: HashMap::from([(id, PadId(0))]),
        })
    }

    pub fn configs(&self) -> impl ExactSizeIterator<Item = &PadConfig> {
        self.samples.iter().map(|sample| &sample.config)
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn append(&mut self, bank: Self) -> io::Result<Vec<PadId>> {
        let offset = self.samples.len();
        let total = offset
            .checked_add(bank.samples.len())
            .filter(|&count| count > 0 && u32::try_from(count - 1).is_ok())
            .ok_or_else(|| invalid("too many pads"))?;
        for sample in &bank.samples {
            if self.ids.contains_key(&sample.config.id) {
                return Err(invalid(format!("duplicate pad ID {}", sample.config.id)));
            }
        }
        self.samples
            .try_reserve(bank.samples.len())
            .map_err(io::Error::other)?;
        self.ids
            .try_reserve(bank.samples.len())
            .map_err(io::Error::other)?;
        let ids = (offset..total)
            .map(|index| PadId(index as u32))
            .collect::<Vec<_>>();
        for (index, sample) in bank.samples.into_iter().enumerate() {
            let id = PadId((offset + index) as u32);
            self.ids.insert(sample.config.id.clone(), id);
            self.samples.push(sample);
        }
        Ok(ids)
    }
}

impl PadSample {
    pub fn new(
        config: &PadConfig,
        rate: u32,
        channels: u16,
        mut pcm: Vec<f32>,
    ) -> io::Result<Self> {
        if channels != 2 || rate == 0 {
            return Err(invalid(
                "pad audio must be stereo and have a nonzero sample rate",
            ));
        }
        let frame_count = pcm.len() / 2;
        if frame_count == 0
            || !pcm.len().is_multiple_of(2)
            || config.loop_crossfade_frames > frame_count / 2
        {
            return Err(invalid("invalid pad sample or loop crossfade"));
        }
        let gain = 10.0_f64.powf(f64::from(config.gain_db) / 20.0);
        if !config.gain_db.is_finite() || !gain.is_finite() || gain > f64::from(f32::MAX) {
            return Err(invalid("pad gain is out of range"));
        }

        let length = config.loop_crossfade_frames;
        for offset in 0..length {
            let t = offset as f64 / length as f64;
            let (tail_gain, head_gain) = match config.crossfade {
                LoopCrossfade::EqualPower => {
                    let (head, tail) = (t * FRAC_PI_2).sin_cos();
                    (tail as f32, head as f32)
                }
                LoopCrossfade::Linear => ((1.0 - t) as f32, t as f32),
            };
            let tail = 2 * (frame_count - length + offset);
            let head = 2 * offset;
            for channel in 0..2 {
                pcm[tail + channel] =
                    pcm[tail + channel] * tail_gain + pcm[head + channel] * head_gain;
            }
        }
        let peak = pcm
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        Ok(Self {
            config: config.clone(),
            rate,
            pcm,
            peak: f64::from(peak),
            gain,
        })
    }

    pub fn frame(&self, index: usize) -> [f32; 2] {
        [self.pcm[2 * index], self.pcm[2 * index + 1]]
    }
}

#[cfg(test)]
pub fn test_config() -> PadConfig {
    PadConfig {
        id: "test".into(),
        key: MusicalKey::FSharp,
        loop_crossfade_frames: 0,
        crossfade: LoopCrossfade::EqualPower,
        gain_db: 0.0,
    }
}

#[cfg(test)]
impl PadSampleBank {
    pub fn test_bank(rate: u32, pads: Vec<Vec<f32>>) -> Self {
        let samples = pads
            .into_iter()
            .map(|pcm| {
                let config = test_config();
                PadSample::new(&config, rate, 2, pcm).unwrap()
            })
            .collect();
        Self {
            samples,
            ids: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::Sample;

    #[test]
    fn registers_samples_and_checks_rate_channels_and_boundaries() {
        let pcm: Vec<_> = (0..32)
            .flat_map(|frame| [frame as f32 / 64.0, -0.25])
            .collect();
        let config = test_config();
        let bank =
            PadSampleBank::from_sample(config.clone(), Sample::from_samples(pcm.clone()).unwrap())
                .unwrap();
        assert_eq!(bank.configs().next().unwrap().id, "test");
        assert_eq!(bank.samples[0].pcm, pcm);

        let duplicate =
            PadSampleBank::from_sample(config.clone(), Sample::from_samples(pcm.clone()).unwrap())
                .unwrap();
        let mut bank = bank;
        assert!(bank.append(duplicate).is_err());
        assert!(PadSample::new(&config, 0, 2, pcm.clone()).is_err());
        assert!(PadSample::new(&config, 48_000, 1, pcm.clone()).is_err());
        for malformed in [
            PadConfig {
                loop_crossfade_frames: 17,
                ..config.clone()
            },
            PadConfig {
                gain_db: f32::NAN,
                ..config
            },
        ] {
            assert!(PadSample::new(&malformed, 48_000, 2, pcm.clone()).is_err());
        }
    }
}
