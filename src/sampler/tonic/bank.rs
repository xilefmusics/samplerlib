use super::{invalid, MusicalKey, PadId};
use crate::sample::{decode_wave, Sample};
use std::collections::HashMap;
use std::f64::consts::FRAC_PI_2;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopCrossfade {
    #[default]
    EqualPower,
    Linear,
}

#[derive(Clone, Debug)]
pub struct PadConfig {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub source_sample_rate: u32,
    pub root_key: MusicalKey,
    pub sample_start: usize,
    pub sample_end: usize,
    pub loop_start: usize,
    pub loop_end: usize,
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

    pub fn load(configs: impl IntoIterator<Item = PadConfig>) -> io::Result<Self> {
        let mut samples = Vec::new();
        let mut ids = HashMap::new();
        for config in configs {
            if config.id.trim().is_empty() || config.name.trim().is_empty() {
                return Err(invalid("pad ID and name must be nonempty"));
            }
            let index = u32::try_from(samples.len()).map_err(|_| invalid("too many pads"))?;
            if ids.insert(config.id.clone(), PadId(index)).is_some() {
                return Err(invalid(format!("duplicate pad ID {}", config.id)));
            }
            let sample = fs::read(&config.path)
                .and_then(|bytes| decode_wave(&bytes))
                .and_then(|(rate, channels, pcm)| PadSample::new(&config, rate, channels, pcm))
                .map_err(|error| {
                    io::Error::new(error.kind(), format!("{}: {error}", config.path.display()))
                })?;
            samples.push(sample);
        }
        if samples.is_empty() {
            return Err(invalid("at least one pad must be configured"));
        }
        Ok(Self { samples, ids })
    }

    pub fn from_sample(config: PadConfig, sample: Sample) -> io::Result<Self> {
        if config.id.trim().is_empty() || config.name.trim().is_empty() {
            return Err(invalid("pad ID and name must be nonempty"));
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

    pub fn id(&self, id: &str) -> Option<PadId> {
        self.ids.get(id).copied()
    }

    pub fn configs(&self) -> impl ExactSizeIterator<Item = &PadConfig> {
        self.samples.iter().map(|sample| &sample.config)
    }

    pub fn load_bundled_from(directory: impl AsRef<Path>) -> io::Result<Self> {
        Self::load(Self::bundled_configs(directory))
    }

    pub fn bundled_configs(
        directory: impl AsRef<Path>,
    ) -> impl ExactSizeIterator<Item = PadConfig> {
        let directory = directory.as_ref().to_owned();
        [
            ("warm", "Warm", "01_warm_2", 3055816, 122446, 3004896),
            ("bright", "Bright", "02_bright_3", 3076277, 220500, 2877827),
            ("dark", "Dark", "03_dark_2", 2938893, 308700, 2773518),
            ("choir", "Choir", "04_choir_2", 2949670, 187425, 2663020),
            ("organ", "Organ", "05_organ", 2873850, 374850, 2631300),
            ("guitar", "Guitar", "06_guitar", 2880052, 308700, 2615452),
            ("strings", "Strings", "07_strings", 2913586, 363825, 2715136),
            ("pure", "Pure", "08_pure", 2856976, 330750, 2504176),
            (
                "evolving",
                "Evolving",
                "09_evolving",
                2829201,
                441000,
                2630751,
            ),
            (
                "reverse-piano",
                "Reverse Piano",
                "10_rev_piano",
                3091015,
                804825,
                2506690,
            ),
            ("simple", "Simple", "11_simple", 2870111, 187425, 2550386),
            ("classic", "Classic", "12_classic", 2866500, 385875, 2634975),
        ]
        .into_iter()
        .map(
            move |(id, name, filename, sample_end, loop_start, loop_end)| PadConfig {
                id: id.into(),
                name: name.into(),
                path: directory.join(format!("tonic_{filename}.wav")),
                source_sample_rate: 44_100,
                root_key: MusicalKey::FSharp,
                sample_start: 0,
                sample_end,
                loop_start,
                loop_end,
                loop_crossfade_frames: 49_965,
                crossfade: LoopCrossfade::EqualPower,
                gain_db: if id == "warm" { 7.0 } else { 0.0 },
            },
        )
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
        if channels != 2 || rate == 0 || rate != config.source_sample_rate {
            return Err(invalid(
                "pad WAV must be stereo and match the configured sample rate",
            ));
        }
        if !(config.sample_start <= config.loop_start
            && config.loop_start < config.loop_end
            && config.loop_end <= config.sample_end
            && config.sample_end <= pcm.len() / 2
            && config.loop_crossfade_frames <= (config.loop_end - config.loop_start) / 2)
        {
            return Err(invalid("invalid pad sample or loop bounds"));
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
            let tail = 2 * (config.loop_end - length + offset);
            let head = 2 * (config.loop_start + offset);
            for channel in 0..2 {
                pcm[tail + channel] =
                    pcm[tail + channel] * tail_gain + pcm[head + channel] * head_gain;
            }
        }
        let peak = pcm[2 * config.sample_start..2 * config.loop_end]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        Ok(Self {
            config: config.clone(),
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
pub fn test_config(rate: u32, length: usize) -> PadConfig {
    PadConfig {
        id: "test".into(),
        name: "Test".into(),
        path: PathBuf::new(),
        source_sample_rate: rate,
        root_key: MusicalKey::FSharp,
        sample_start: 0,
        sample_end: length,
        loop_start: 0,
        loop_end: length,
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
                let config = test_config(rate, pcm.len() / 2);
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn loads_generated_wav_and_checks_rate_channels_and_boundaries() {
        static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "samplerlib-pad-{}-{}.wav",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed),
        ));
        let pcm: Vec<_> = (0..32)
            .flat_map(|frame| [frame as f32 / 64.0, -0.25])
            .collect();
        Sample::from_samples(pcm.clone())
            .unwrap()
            .save_to_wave(&path)
            .unwrap();
        let config = PadConfig {
            path: path.clone(),
            ..test_config(48_000, 32)
        };

        let bank = PadSampleBank::load([config.clone()]).unwrap();
        assert_eq!(bank.id("test"), Some(PadId(0)));
        assert_eq!(bank.samples[0].pcm, pcm);
        let mut extensible = fs::read(&path).unwrap();
        extensible[16..20].copy_from_slice(&40u32.to_le_bytes());
        extensible[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
        extensible.splice(
            36..36,
            [
                22, 0, 32, 0, 3, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38,
                0x9b, 0x71,
            ],
        );
        let riff_size = (extensible.len() - 8) as u32;
        extensible[4..8].copy_from_slice(&riff_size.to_le_bytes());
        fs::write(&path, extensible).unwrap();
        assert_eq!(
            PadSampleBank::load([config.clone()]).unwrap().samples[0].pcm,
            pcm
        );
        assert!(PadSampleBank::load([config.clone(), config.clone()]).is_err());
        let bad_rate = PadConfig {
            source_sample_rate: 44_100,
            ..config.clone()
        };
        assert!(PadSampleBank::load([bad_rate]).is_err());
        assert!(PadSample::new(&config, 48_000, 1, pcm.clone()).is_err());
        for malformed in [
            PadConfig {
                sample_start: 1,
                ..config.clone()
            },
            PadConfig {
                loop_end: 33,
                ..config.clone()
            },
            PadConfig {
                loop_start: 32,
                ..config.clone()
            },
            PadConfig {
                loop_crossfade_frames: 17,
                ..config.clone()
            },
            PadConfig {
                sample_end: 33,
                ..config.clone()
            },
            PadConfig {
                gain_db: f32::NAN,
                ..config
            },
        ] {
            assert!(PadSample::new(&malformed, 48_000, 2, pcm.clone()).is_err());
        }
        fs::remove_file(path).unwrap();
    }
}
