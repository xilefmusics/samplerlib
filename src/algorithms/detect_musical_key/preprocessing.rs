use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

use super::types::DetectMusicalKeyError;

pub struct PreparedAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub clipping_fraction: f32,
}

pub fn prepare_audio(
    input: &[f32],
    input_rate: u32,
    target_rate: u32,
) -> Result<PreparedAudio, DetectMusicalKeyError> {
    if input.is_empty() {
        return Err(DetectMusicalKeyError::InsufficientAudio);
    }
    if input.iter().any(|sample| !sample.is_finite()) {
        return Err(DetectMusicalKeyError::InvalidAudio);
    }
    let mean = input.iter().map(|sample| f64::from(*sample)).sum::<f64>() / input.len() as f64;
    let mut centered = Vec::with_capacity(input.len());
    let mut energy = 0.0f64;
    let mut clipped = 0usize;
    for sample in input {
        let value = f64::from(*sample) - mean;
        energy += value * value;
        clipped += usize::from(sample.abs() >= 0.999);
        centered.push(value as f32);
    }
    let rms = (energy / input.len() as f64).sqrt();
    if !rms.is_finite() || rms <= 0.0 {
        return Ok(PreparedAudio {
            samples: Vec::new(),
            sample_rate: target_rate.min(input_rate),
            clipping_fraction: clipped as f32 / input.len() as f32,
        });
    }
    let gain = 0.12 / rms;
    for sample in &mut centered {
        *sample = (f64::from(*sample) * gain).clamp(-8.0, 8.0) as f32;
    }
    let analysis_rate = input_rate.min(target_rate);
    let samples = if analysis_rate == input_rate {
        centered
    } else {
        resample(&centered, input_rate, analysis_rate)?
    };
    Ok(PreparedAudio {
        samples,
        sample_rate: analysis_rate,
        clipping_fraction: clipped as f32 / input.len() as f32,
    })
}

fn resample(
    input: &[f32],
    input_rate: u32,
    output_rate: u32,
) -> Result<Vec<f32>, DetectMusicalKeyError> {
    const CHUNK_SIZE: usize = 4_096;
    let ratio = f64::from(output_rate) / f64::from(input_rate);
    let desired_len = ((input.len() as u128 * u128::from(output_rate) + u128::from(input_rate) / 2)
        / u128::from(input_rate)) as usize;
    let parameters = SincInterpolationParameters {
        sinc_len: 256,
        f_cutoff: 0.95,
        oversampling_factor: 128,
        interpolation: SincInterpolationType::Cubic,
        window: WindowFunction::BlackmanHarris2,
    };
    let mut resampler = SincFixedIn::<f32>::new(ratio, 8.0, parameters, CHUNK_SIZE, 1)
        .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
    let reserve_len = desired_len.saturating_add(CHUNK_SIZE * 4);
    let mut output = Vec::with_capacity(reserve_len.min(desired_len.saturating_add(CHUNK_SIZE)));
    let mut position = 0usize;
    while input.len().saturating_sub(position) >= CHUNK_SIZE {
        let channel = [&input[position..position + CHUNK_SIZE]];
        let chunk = resampler
            .process(&channel, None)
            .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
        output.extend_from_slice(&chunk[0]);
        position += CHUNK_SIZE;
    }
    if position < input.len() {
        let channel = [&input[position..]];
        let chunk = resampler
            .process_partial(Some(&channel), None)
            .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
        output.extend_from_slice(&chunk[0]);
    }
    while output.len() < desired_len {
        let chunk = resampler
            .process_partial::<&[f32]>(None, None)
            .map_err(|_| DetectMusicalKeyError::AnalysisFailed)?;
        if chunk[0].is_empty() {
            break;
        }
        output.extend_from_slice(&chunk[0]);
    }
    output.truncate(desired_len);
    if output.len() < desired_len {
        output.resize(desired_len, 0.0);
    }
    Ok(output)
}
