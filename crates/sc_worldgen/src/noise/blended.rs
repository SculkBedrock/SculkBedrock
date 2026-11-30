//! PumpkinMC / Mojang 对齐的三叠加混成噪声（BlendedNoise / InterpolatedNoiseSampler）。

use crate::noise::perlin::ImprovedNoise;
use crate::random::RngSource;

const BLENDED_BASE_SCALE: f64 = 684.412;
const BLENDED_LIMIT_FACTOR: f64 = 0.999_984_74f32 as f64;
const BLENDED_MAIN_FACTOR: f64 = 12.75;
const BLENDED_LIMIT_FIRST_OCTAVE: i32 = -15;
const BLENDED_MAIN_FIRST_OCTAVE: i32 = -7;

#[derive(Clone, Debug)]
struct SmearedOctaveLayer {
    noise: ImprovedNoise,
    frequency: f64,
    fudge_y_scale: f64,
    amplitude: f32,
}

fn create_fbm<R: RngSource>(
    rng: &mut R,
    first_octave: i32,
    smear_scale_y: f64,
    value_factor: f64,
) -> Vec<SmearedOctaveLayer> {
    let octaves = -first_octave + 1;
    let mut factor = 1.0f64;
    let mut amp = value_factor / (2.0f64.powi(octaves) - 1.0);
    let mut layers = Vec::with_capacity(octaves as usize);
    for _ in (0..octaves).rev() {
        layers.push(SmearedOctaveLayer {
            noise: ImprovedNoise::new_rng(rng),
            frequency: factor,
            fudge_y_scale: smear_scale_y * factor,
            amplitude: amp as f32,
        });
        factor /= 2.0;
        amp *= 2.0;
    }
    layers
}

#[inline]
fn eval_smeared_stack(layers: &[SmearedOctaveLayer], x: f64, y: f64, z: f64) -> f32 {
    let mut acc = 0.0f32;
    for l in layers {
        let f = l.frequency;
        acc += l.amplitude * l.noise.sample_smeared_f32(x * f, y * f, z * f, l.fudge_y_scale);
    }
    acc
}

/// 经典 `BlendedNoise`（16 八度 min/max + 8 八度 selector，与 PumpkinMC `InterpolatedNoiseSampler` 逐位一致）。
#[derive(Clone, Debug)]
pub struct BlendedNoise {
    min_limit_layers: Vec<SmearedOctaveLayer>,
    max_limit_layers: Vec<SmearedOctaveLayer>,
    main_layers: Vec<SmearedOctaveLayer>,
    xz_multiplier: f64,
    y_multiplier: f64,
    main_xz_multiplier: f64,
    main_y_multiplier: f64,
    pub max_value: f64,
}

impl BlendedNoise {
    pub fn new<R: RngSource>(
        rng: &mut R,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        let xz_multiplier = BLENDED_BASE_SCALE * xz_scale;
        let y_multiplier = BLENDED_BASE_SCALE * y_scale;
        let limit_smear_scale_y = y_multiplier * smear_scale_multiplier;
        let main_smear_scale_y = limit_smear_scale_y / y_factor;

        let min_limit_layers = create_fbm(
            rng,
            BLENDED_LIMIT_FIRST_OCTAVE,
            limit_smear_scale_y,
            BLENDED_LIMIT_FACTOR,
        );
        let max_limit_layers = create_fbm(
            rng,
            BLENDED_LIMIT_FIRST_OCTAVE,
            limit_smear_scale_y,
            BLENDED_LIMIT_FACTOR,
        );
        let main_layers = create_fbm(
            rng,
            BLENDED_MAIN_FIRST_OCTAVE,
            main_smear_scale_y,
            BLENDED_MAIN_FACTOR,
        );

        let octaves = -BLENDED_LIMIT_FIRST_OCTAVE + 1;
        let mut factor = 1.0f64;
        let mut vfactor = BLENDED_LIMIT_FACTOR / (2.0f64.powi(octaves) - 1.0);
        let mut range = 0.0f32;
        for _ in (0..octaves).rev() {
            let layer_range = ((limit_smear_scale_y * factor).abs() + 2.0) as f32;
            range += layer_range * (vfactor as f32);
            factor /= 2.0;
            vfactor *= 2.0;
        }

        Self {
            min_limit_layers,
            max_limit_layers,
            main_layers,
            xz_multiplier,
            y_multiplier,
            main_xz_multiplier: xz_multiplier / xz_factor,
            main_y_multiplier: y_multiplier / y_factor,
            max_value: f64::from(range),
        }
    }

    #[inline]
    pub fn sample_f32(&self, x: i32, y: i32, z: i32) -> f32 {
        let fx = f64::from(x);
        let fy = f64::from(y);
        let fz = f64::from(z);
        let alpha = (eval_smeared_stack(
            &self.main_layers,
            fx * self.main_xz_multiplier,
            fy * self.main_y_multiplier,
            fz * self.main_xz_multiplier,
        ) + 0.5)
            .clamp(0.0, 1.0);

        if alpha == 0.0 {
            return eval_smeared_stack(
                &self.min_limit_layers,
                fx * self.xz_multiplier,
                fy * self.y_multiplier,
                fz * self.xz_multiplier,
            );
        }
        if alpha == 1.0 {
            return eval_smeared_stack(
                &self.max_limit_layers,
                fx * self.xz_multiplier,
                fy * self.y_multiplier,
                fz * self.xz_multiplier,
            );
        }
        let min_v = eval_smeared_stack(
            &self.min_limit_layers,
            fx * self.xz_multiplier,
            fy * self.y_multiplier,
            fz * self.xz_multiplier,
        );
        let max_v = eval_smeared_stack(
            &self.max_limit_layers,
            fx * self.xz_multiplier,
            fy * self.y_multiplier,
            fz * self.xz_multiplier,
        );
        min_v + alpha * (max_v - min_v)
    }

    #[inline]
    pub fn sample(&self, x: i32, y: i32, z: i32) -> f64 {
        f64::from(self.sample_f32(x, y, z))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sample_volume_f32(
        &self,
        buffer: &mut [f32],
        scratch_min: &mut Vec<f32>,
        scratch_max: &mut Vec<f32>,
        size_x: usize,
        size_y: usize,
        size_z: usize,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        step_x: i32,
        step_y: i32,
        step_z: i32,
    ) {
        let len = buffer.len();
        buffer.fill(0.0);
        for l in &self.main_layers {
            l.noise.add_smeared_to_volume_f32(
                buffer,
                size_x,
                size_y,
                size_z,
                min_x,
                min_y,
                min_z,
                step_x,
                step_y,
                step_z,
                self.main_xz_multiplier * l.frequency,
                self.main_y_multiplier * l.frequency,
                l.fudge_y_scale,
                l.amplitude,
            );
        }
        let mut all_min = true;
        let mut all_max = true;
        for v in buffer.iter_mut() {
            let a = (*v + 0.5).clamp(0.0, 1.0);
            *v = a;
            if a != 0.0 {
                all_min = false;
            }
            if a != 1.0 {
                all_max = false;
            }
        }
        if all_min {
            buffer.fill(0.0);
            for l in &self.min_limit_layers {
                l.noise.add_smeared_to_volume_f32(
                    buffer,
                    size_x,
                    size_y,
                    size_z,
                    min_x,
                    min_y,
                    min_z,
                    step_x,
                    step_y,
                    step_z,
                    self.xz_multiplier * l.frequency,
                    self.y_multiplier * l.frequency,
                    l.fudge_y_scale,
                    l.amplitude,
                );
            }
            return;
        }
        if all_max {
            buffer.fill(0.0);
            for l in &self.max_limit_layers {
                l.noise.add_smeared_to_volume_f32(
                    buffer,
                    size_x,
                    size_y,
                    size_z,
                    min_x,
                    min_y,
                    min_z,
                    step_x,
                    step_y,
                    step_z,
                    self.xz_multiplier * l.frequency,
                    self.y_multiplier * l.frequency,
                    l.fudge_y_scale,
                    l.amplitude,
                );
            }
            return;
        }
        scratch_min.resize(len, 0.0);
        scratch_min.fill(0.0);
        for l in &self.min_limit_layers {
            l.noise.add_smeared_to_volume_f32(
                scratch_min,
                size_x,
                size_y,
                size_z,
                min_x,
                min_y,
                min_z,
                step_x,
                step_y,
                step_z,
                self.xz_multiplier * l.frequency,
                self.y_multiplier * l.frequency,
                l.fudge_y_scale,
                l.amplitude,
            );
        }
        scratch_max.resize(len, 0.0);
        scratch_max.fill(0.0);
        for l in &self.max_limit_layers {
            l.noise.add_smeared_to_volume_f32(
                scratch_max,
                size_x,
                size_y,
                size_z,
                min_x,
                min_y,
                min_z,
                step_x,
                step_y,
                step_z,
                self.xz_multiplier * l.frequency,
                self.y_multiplier * l.frequency,
                l.fudge_y_scale,
                l.amplitude,
            );
        }
        for ((v, &mn), &mx) in buffer
            .iter_mut()
            .zip(scratch_min.iter())
            .zip(scratch_max.iter())
        {
            let a = *v;
            *v = if a == 0.0 {
                mn
            } else if a == 1.0 {
                mx
            } else {
                mn + a * (mx - mn)
            };
        }
    }
}
