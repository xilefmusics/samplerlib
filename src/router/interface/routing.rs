use super::{AudioBlock, AudioSource, Bus, OutputError, StereoFrame};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Route {
    pub bus: Bus,
    pub channel: u16,
    pub left_gain: f32,
    pub right_gain: f32,
}

impl Route {
    pub const fn mono(bus: Bus, channel: u16) -> Self {
        Self {
            bus,
            channel,
            left_gain: 0.5,
            right_gain: 0.5,
        }
    }
}

const fn pairs(stride: u16) -> [Route; 8] {
    let mut routes = [Route::mono(Bus::Click, 0); 8];
    let mut i = 0;
    while i < 4 {
        let channel = i as u16 * stride;
        let bus = Bus::ALL[i];
        routes[2 * i] = Route {
            bus,
            channel,
            left_gain: 1.,
            right_gain: 0.,
        };
        routes[2 * i + 1] = Route {
            bus,
            channel: channel + 1,
            left_gain: 0.,
            right_gain: 1.,
        };
        i += 1;
    }
    routes
}

#[derive(Debug, Clone)]
enum Mix {
    Stereo,
    SeparateStereo,
    SeparateMono,
    Mono(Arc<[Route; 4]>),
    Custom(Arc<[Route]>),
}

#[derive(Debug, Clone)]
pub struct Routing {
    channels: u16,
    mix: Mix,
}

impl PartialEq for Routing {
    fn eq(&self, other: &Self) -> bool {
        self.channels == other.channels && self.routes() == other.routes()
    }
}

impl Routing {
    pub fn new(channels: u16, routes: Vec<Route>) -> Result<Self, OutputError> {
        if channels == 0 {
            return Err(OutputError::NoChannels);
        }
        for route in &routes {
            if route.channel >= channels {
                return Err(OutputError::InvalidChannel(route.channel));
            }
            if !route.left_gain.is_finite() || !route.right_gain.is_finite() {
                return Err(OutputError::InvalidGain);
            }
        }
        Ok(Self {
            channels,
            mix: Mix::Custom(routes.into()),
        })
    }

    pub fn mono(channels: u16, channel: u16) -> Result<Self, OutputError> {
        if channels == 0 {
            return Err(OutputError::NoChannels);
        }
        if channel >= channels {
            return Err(OutputError::InvalidChannel(channel));
        }
        Ok(Self {
            channels,
            mix: Mix::Mono(Arc::new(Bus::ALL.map(|bus| Route::mono(bus, channel)))),
        })
    }

    pub fn separate_mono() -> Self {
        Self {
            channels: 4,
            mix: Mix::SeparateMono,
        }
    }

    pub fn stereo() -> Self {
        Self {
            channels: 2,
            mix: Mix::Stereo,
        }
    }

    pub fn separate_stereo() -> Self {
        Self {
            channels: 8,
            mix: Mix::SeparateStereo,
        }
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn routes(&self) -> &[Route] {
        const STEREO: [Route; 8] = pairs(0);
        const SEPARATE: [Route; 8] = pairs(2);
        const MONO: [Route; 4] = [
            Route::mono(Bus::Click, 0),
            Route::mono(Bus::Guide, 1),
            Route::mono(Bus::Track, 2),
            Route::mono(Bus::Pad, 3),
        ];
        match &self.mix {
            Mix::Stereo => &STEREO,
            Mix::SeparateStereo => &SEPARATE,
            Mix::SeparateMono => &MONO,
            Mix::Mono(routes) => routes.as_slice(),
            Mix::Custom(routes) => routes,
        }
    }

    pub fn mix(&self, block: AudioBlock<'_>, interleaved: &mut [f32]) -> Result<(), OutputError> {
        let inputs = block.into_slices();
        self.check_length(inputs[0].len(), interleaved.len())?;
        self.mix_slices(inputs, interleaved);
        Ok(())
    }

    pub fn render_and_mix(
        &self,
        source: &mut dyn AudioSource,
        block: AudioBlock<'_>,
        interleaved: &mut [f32],
    ) -> Result<(), OutputError> {
        let [click, guide, track, pad] = block.into_slices();
        self.check_length(click.len(), interleaved.len())?;
        source.render(
            AudioBlock::new(click, guide, track, pad)
                .map_err(|_| OutputError::BufferLengthMismatch)?,
        );
        self.mix_slices([click, guide, track, pad], interleaved);
        Ok(())
    }

    fn check_length(&self, frames: usize, samples: usize) -> Result<(), OutputError> {
        if frames.checked_mul(usize::from(self.channels)) != Some(samples) {
            return Err(OutputError::BufferLengthMismatch);
        }
        Ok(())
    }

    fn mix_slices(&self, inputs: [&mut [StereoFrame]; 4], interleaved: &mut [f32]) {
        let width = usize::from(self.channels);
        let [click, guide, track, pad] = inputs;
        let frames = click
            .iter()
            .zip(guide.iter())
            .zip(track.iter())
            .zip(pad.iter())
            .map(|(((a, b), c), d)| [*a, *b, *c, *d]);
        let mono = |[left, right]: StereoFrame| left * 0.5 + right * 0.5;
        match &self.mix {
            Mix::Stereo => {
                for (out, [a, b, c, d]) in interleaved.as_chunks_mut::<2>().0.iter_mut().zip(frames)
                {
                    *out = [a[0] + b[0] + c[0] + d[0], a[1] + b[1] + c[1] + d[1]];
                }
            }
            Mix::SeparateStereo => {
                for (out, [a, b, c, d]) in interleaved.as_chunks_mut::<8>().0.iter_mut().zip(frames)
                {
                    *out = [a[0], a[1], b[0], b[1], c[0], c[1], d[0], d[1]];
                }
            }
            Mix::SeparateMono => {
                for (out, [a, b, c, d]) in interleaved.as_chunks_mut::<4>().0.iter_mut().zip(frames)
                {
                    *out = [mono(a), mono(b), mono(c), mono(d)];
                }
            }
            Mix::Mono(routes) => {
                let channel = usize::from(routes[0].channel);
                if width > 1 {
                    interleaved.fill(0.0);
                }
                for (out, [a, b, c, d]) in interleaved.chunks_exact_mut(width).zip(frames) {
                    out[channel] = mono(a) + mono(b) + mono(c) + mono(d);
                }
            }
            Mix::Custom(routes) => {
                let inputs = [click, guide, track, pad];
                interleaved.fill(0.0);
                for route in routes.iter() {
                    let input = &inputs[route.bus as usize];
                    for ([left, right], frame) in
                        input.iter().zip(interleaved.chunks_exact_mut(width))
                    {
                        frame[usize::from(route.channel)] +=
                            left * route.left_gain + right * route.right_gain;
                    }
                }
            }
        }
    }
}
