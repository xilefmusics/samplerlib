use std::f64::consts::PI;
use std::io;

#[cfg(test)]
mod tests;

const MAX_CUTOFF_RATIO: f64 = 0.45;
const MAX_CONTROL_RATE: u32 = 4_000;
const LOG_CUTOFF_TOLERANCE: f64 = 1e-6;
const STATE_FLOOR: f64 = 1e-24;
const TAIL_FLOOR: f64 = 1e-8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TonicPadEqConfig {
    pub initial_brightness: f32,
    pub min_cutoff_hz: f64,
    pub max_cutoff_hz: f64,
    pub smoothing_time_ms: f64,
}

impl Default for TonicPadEqConfig {
    fn default() -> Self {
        Self {
            initial_brightness: 1.0,
            min_cutoff_hz: 250.0,
            max_cutoff_hz: 15_000.0,
            smoothing_time_ms: 50.0,
        }
    }
}

impl TonicPadEqConfig {
    pub fn validate(self) -> io::Result<()> {
        let error = if !(0.0..=1.0).contains(&self.initial_brightness) {
            "initial pad brightness must be between 0.0 and 1.0"
        } else if !self.min_cutoff_hz.is_finite()
            || !self.max_cutoff_hz.is_finite()
            || self.min_cutoff_hz <= 0.0
            || self.min_cutoff_hz >= self.max_cutoff_hz
        {
            "pad EQ cutoffs must be finite, positive, and increasing"
        } else if !self.smoothing_time_ms.is_finite() || self.smoothing_time_ms <= 0.0 {
            "pad brightness smoothing time must be finite and positive"
        } else {
            return Ok(());
        };
        Err(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

pub struct TonicPadEq {
    fixed: [Biquad; 7],
    low_pass: LowPass,
    channels: [ChannelState; 2],
    cutoff: SmoothedCutoff,
    brightness: f32,
    sample_rate: f64,
}

impl TonicPadEq {
    pub fn new(render_rate: u32, bandwidth_rate: u32, config: TonicPadEqConfig) -> Self {
        let sample_rate = f64::from(render_rate);
        let cutoff = SmoothedCutoff::new(render_rate, bandwidth_rate, config);
        let high_pass = |section| {
            let pole_angle = PI * f64::from(2 * section + 1) / 16.0;
            Biquad::high_pass(sample_rate, 72.0, 0.5 / pole_angle.sin())
        };
        Self {
            fixed: [
                high_pass(3),
                high_pass(2),
                high_pass(1),
                high_pass(0),
                Biquad::low_shelf(sample_rate, 81.5, -5.0, 1.0),
                Biquad::peak(sample_rate, 830.0, -2.0, 0.30),
                Biquad::peak(sample_rate, 2180.0, -2.2, 0.20),
            ],
            low_pass: LowPass::new(sample_rate, cutoff.current_log_hz.exp()),
            channels: [ChannelState::default(); 2],
            cutoff,
            brightness: config.initial_brightness,
            sample_rate,
        }
    }

    pub fn set_brightness(&mut self, brightness: f32) {
        if brightness.is_finite() {
            self.brightness = brightness.clamp(0.0, 1.0);
            self.cutoff.target_log_hz = self.cutoff.log_hz(self.brightness);
        }
    }

    pub fn brightness(&self) -> f32 {
        self.brightness
    }

    pub fn process_frame(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if let Some(hz) = self.cutoff.advance() {
            self.low_pass = LowPass::new(self.sample_rate, hz);
        }

        std::array::from_fn(|channel| {
            let state = &mut self.channels[channel];
            let mut sample = f64::from(frame[channel]);
            if !sample.is_finite() {
                sample = 0.0;
            }
            for (filter, delays) in self.fixed.iter().zip(&mut state.fixed) {
                sample = filter.process(sample, delays);
            }
            let output = flush(self.low_pass.process(sample, state)) as f32;
            if output.is_finite() {
                output
            } else {
                *state = ChannelState::default();
                0.0
            }
        })
    }

    pub fn has_tail(&self) -> bool {
        self.channels.iter().any(ChannelState::has_tail)
    }
}

struct SmoothedCutoff {
    min_log_hz: f64,
    log_span: f64,
    safe_log_hz: [f64; 2],
    current_log_hz: f64,
    target_log_hz: f64,
    smoothing_amount: f64,
    interval: u32,
    frames_remaining: u32,
}

impl SmoothedCutoff {
    fn new(render_rate: u32, bandwidth_rate: u32, config: TonicPadEqConfig) -> Self {
        let interval = render_rate.div_ceil(MAX_CONTROL_RATE);
        let elapsed_ms = 1000.0 * f64::from(interval) / f64::from(render_rate);
        let max_hz = MAX_CUTOFF_RATIO * f64::from(bandwidth_rate.min(render_rate));
        let min_hz = (f64::from(render_rate) * 1e-6).min(max_hz);
        let min_log_hz = config.min_cutoff_hz.ln();
        let mut cutoff = Self {
            min_log_hz,
            log_span: config.max_cutoff_hz.ln() - min_log_hz,
            safe_log_hz: [min_hz.ln(), max_hz.ln()],
            current_log_hz: 0.0,
            target_log_hz: 0.0,
            smoothing_amount: -(-elapsed_ms / config.smoothing_time_ms).exp_m1(),
            interval,
            frames_remaining: interval,
        };
        cutoff.target_log_hz = cutoff.log_hz(config.initial_brightness);
        cutoff.current_log_hz = cutoff.target_log_hz;
        cutoff
    }

    fn log_hz(&self, brightness: f32) -> f64 {
        (self.min_log_hz + f64::from(brightness.clamp(0.0, 1.0)) * self.log_span)
            .clamp(self.safe_log_hz[0], self.safe_log_hz[1])
    }

    fn advance(&mut self) -> Option<f64> {
        self.frames_remaining -= 1;
        if self.frames_remaining != 0 {
            return None;
        }
        self.frames_remaining = self.interval;
        let difference = self.target_log_hz - self.current_log_hz;
        let next = if difference.abs() <= LOG_CUTOFF_TOLERANCE {
            self.target_log_hz
        } else {
            self.current_log_hz + self.smoothing_amount * difference
        };
        if next == self.current_log_hz {
            return None;
        }
        self.current_log_hz = next;
        Some(next.exp())
    }
}

#[derive(Clone, Copy, Default)]
struct ChannelState {
    fixed: [[f64; 2]; 7],
    first_order: f64,
    band: f64,
    low: f64,
}

impl ChannelState {
    fn has_tail(&self) -> bool {
        self.fixed
            .iter()
            .flatten()
            .copied()
            .chain([self.first_order, self.band, self.low])
            .any(|value| value.abs() > TAIL_FLOOR)
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: b.map(|value| value / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
        }
    }

    fn angle(sample_rate: f64, hz: f64) -> f64 {
        2.0 * PI * (hz / sample_rate).min(MAX_CUTOFF_RATIO)
    }

    fn high_pass(sample_rate: f64, hz: f64, q: f64) -> Self {
        let (sin, cos) = Self::angle(sample_rate, hz).sin_cos();
        let alpha = sin / (2.0 * q);
        Self::new(
            [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn low_shelf(sample_rate: f64, hz: f64, gain_db: f64, q: f64) -> Self {
        let (sin, cos) = Self::angle(sample_rate, hz).sin_cos();
        let gain = 10.0_f64.powf(gain_db / 40.0);
        let plus = gain + 1.0;
        let minus = gain - 1.0;
        let damping = gain.sqrt() * sin / q;
        Self::new(
            [
                gain * (plus - minus * cos + damping),
                2.0 * gain * (minus - plus * cos),
                gain * (plus - minus * cos - damping),
            ],
            [
                plus + minus * cos + damping,
                -2.0 * (minus + plus * cos),
                plus + minus * cos - damping,
            ],
        )
    }

    fn peak(sample_rate: f64, hz: f64, gain_db: f64, q: f64) -> Self {
        let (sin, cos) = Self::angle(sample_rate, hz).sin_cos();
        let alpha = sin / (2.0 * q);
        let gain = 10.0_f64.powf(gain_db / 40.0);
        Self::new(
            [1.0 + alpha * gain, -2.0 * cos, 1.0 - alpha * gain],
            [1.0 + alpha / gain, -2.0 * cos, 1.0 - alpha / gain],
        )
    }

    fn process(&self, input: f64, delays: &mut [f64; 2]) -> f64 {
        let output = self.b[0] * input + delays[0];
        delays[0] = flush(self.b[1] * input - self.a[0] * output + delays[1]);
        delays[1] = flush(self.b[2] * input - self.a[1] * output);
        output
    }
}

struct LowPass {
    first_order_gain: f64,
    band_feedback: f64,
    band_gain: f64,
    low_gain: f64,
}

impl LowPass {
    fn new(sample_rate: f64, hz: f64) -> Self {
        let prewarped = (PI * hz / sample_rate).tan();
        let damping = prewarped * (prewarped + 1.0);
        let normalization = 1.0 / (1.0 + damping);
        Self {
            first_order_gain: prewarped / (1.0 + prewarped),
            band_feedback: -damping * normalization,
            band_gain: prewarped * normalization,
            low_gain: prewarped * prewarped * normalization,
        }
    }

    fn process(&self, input: f64, state: &mut ChannelState) -> f64 {
        let first_step = self.first_order_gain * (input - state.first_order);
        let first_output = state.first_order + first_step;
        state.first_order = flush(first_output + first_step);

        let difference = first_output - state.low;
        let band_step = self.band_feedback * state.band + self.band_gain * difference;
        let low_step = self.band_gain * state.band + self.low_gain * difference;
        let output = state.low + low_step;
        state.band = flush(state.band + 2.0 * band_step);
        state.low = flush(output + low_step);
        output
    }
}

fn flush(value: f64) -> f64 {
    if value.abs() < STATE_FLOOR {
        0.0
    } else {
        value
    }
}
