//! PumpkinMC / Mojang 对齐的双重 Perlin 噪声（NormalNoise / DoublePerlinNoise）。

use crate::noise::perlin::ImprovedNoise;
use crate::random::{PositionalFactory, RngSource};
use crate::schema::noise::NoiseParameters;

/// 第二重采样器的空间频率错位系数，消除周期性网纹。
pub const INPUT_FACTOR: f64 = 1.018_126_888_217_522_7;
const STANDARD_DEVIATION: f64 = 0.270_224_783_124_521_1;
const TARGET_DEVIATION: f64 = 0.333_333_333_333_333_3;
const PERSISTENCE: f64 = 0.5;
const LACUNARITY: f64 = 2.0;

#[inline]
pub fn expected_deviation(octave_span: i32) -> f64 {
    0.1 * (1.0 + 1.0 / f64::from(octave_span + 1))
}

#[derive(Clone, Copy, Debug)]
struct OctaveInfo {
    index: i32,
    frequency: f64,
    amplitude: f64,
}

fn build_octaves(
    base_octave: i32,
    base_amplitude: f64,
    amplitudes: &[f64],
) -> Vec<OctaveInfo> {
    let octave_count = amplitudes.len();
    if octave_count == 0 {
        return Vec::new();
    }
    let mut frequency = LACUNARITY.powi(base_octave);
    let mut amplitude = base_amplitude
        * (PERSISTENCE.powi(-(octave_count as i32 - 1))
            / (PERSISTENCE.powi(-(octave_count as i32)) - 1.0));
    let mut octaves = Vec::with_capacity(octave_count);
    for (i, &modifier) in amplitudes.iter().enumerate() {
        if modifier != 0.0 {
            octaves.push(OctaveInfo {
                index: base_octave + i as i32,
                frequency,
                amplitude: amplitude * modifier,
            });
        }
        frequency *= LACUNARITY;
        amplitude *= PERSISTENCE;
    }
    octaves
}

fn estimate_deviation(octaves: &[OctaveInfo]) -> f64 {
    let mut variance = 0.0f64;
    for octave in octaves {
        let layer_deviation = STANDARD_DEVIATION * octave.amplitude.abs();
        variance += layer_deviation * layer_deviation;
    }
    variance.sqrt()
}

fn compute_normalization_factor(target_amplitude: f64, octaves: &[OctaveInfo]) -> f64 {
    let input_deviation = estimate_deviation(octaves);
    if input_deviation == 0.0 {
        0.0
    } else {
        let input_sum_deviation = input_deviation * 2.0f64.sqrt();
        let target_deviation = target_amplitude * TARGET_DEVIATION;
        target_deviation / input_sum_deviation
    }
}

fn parity_normalization_factor(base_amplitude: f64, amplitudes: &[f64]) -> f64 {
    let mut min_octave = i32::MAX;
    let mut max_octave = i32::MIN;
    for (i, &amp) in amplitudes.iter().enumerate() {
        if amp != 0.0 {
            min_octave = min_octave.min(i as i32);
            max_octave = max_octave.max(i as i32);
        }
    }
    if min_octave > max_octave {
        return 0.0;
    }
    base_amplitude * 0.5 * TARGET_DEVIATION / expected_deviation(max_octave - min_octave)
}

/// 计算 PumpkinMC 标准 `parity_base_amplitude`，用于兼容 `base_amplitude` 预烘焙格式。
pub fn parity_base_amplitude(base_octave: i32, amplitudes: &[f64]) -> f64 {
    let octaves = build_octaves(base_octave, 1.0, amplitudes);
    let target_amplitude: f64 = octaves.iter().map(|o| o.amplitude.abs()).sum();
    let new_normalization_factor = compute_normalization_factor(target_amplitude, &octaves);
    if new_normalization_factor == 0.0 {
        1.0
    } else {
        parity_normalization_factor(1.0, amplitudes) / new_normalization_factor
    }
}

#[derive(Clone, Debug)]
struct NormalNoiseLayer {
    noise: ImprovedNoise,
    frequency: f64,
    amplitude: f32,
}

/// 组合两套八度谱的 [`ImprovedNoise`] 并按 PumpkinMC `NormalNoise` 精确归一化与 `f32` 求和。
#[derive(Clone, Debug)]
pub struct DoublePerlinNoise {
    layers: Vec<NormalNoiseLayer>,
    pub max_value: f64,
}

impl DoublePerlinNoise {
    pub fn from_parameters(
        factory: &PositionalFactory,
        noise_name: &str,
        params: &NoiseParameters,
    ) -> Self {
        let mut seeded_rng = factory.from_hash_of(noise_name);
        let fork = |rng: &mut crate::random::DynamicRng| -> PositionalFactory {
            match rng {
                crate::random::DynamicRng::Legacy(r) => r.fork_positional(),
                crate::random::DynamicRng::Xoroshiro(r) => r.fork_positional(),
            }
        };

        let base_amplitude = parity_base_amplitude(params.first_octave, &params.amplitudes);
        let octaves = build_octaves(params.first_octave, base_amplitude, &params.amplitudes);
        let target_amplitude: f64 = octaves.iter().map(|o| o.amplitude.abs()).sum();
        let normalization_factor = compute_normalization_factor(target_amplitude, &octaves);

        let first_random = fork(&mut seeded_rng);
        let second_random = fork(&mut seeded_rng);
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for octave in &octaves {
            let seed = format!("octave_{}", octave.index);
            let value_factor = (normalization_factor * octave.amplitude) as f32;
            layers.push(NormalNoiseLayer {
                noise: ImprovedNoise::new_dynamic(&mut first_random.from_hash_of(&seed)),
                frequency: octave.frequency,
                amplitude: value_factor,
            });
            layers.push(NormalNoiseLayer {
                noise: ImprovedNoise::new_dynamic(&mut second_random.from_hash_of(&seed)),
                frequency: octave.frequency * INPUT_FACTOR,
                amplitude: value_factor,
            });
        }
        let max_f32 = (target_amplitude * TARGET_DEVIATION * 6.0) as f32;
        Self {
            layers,
            max_value: f64::from(max_f32),
        }
    }

    /// 以「直接播种的随机源」构造现代 `NormalNoise`（原版 `NormalNoise.create(RandomSource, params)`）。
    ///
    /// 与 [`Self::from_parameters`] 的差别：后者先按资源 id 做一次位置哈希（噪声路由表路径），
    /// 本函数直接对传入 RNG 做两次 `forkPositional`，对应数据驱动 provider（如 `noise_threshold`）
    /// 用 `LegacyRandomSource(seed)` 构造噪声的语义。
    pub fn from_random_source<R: RngSource>(rng: &mut R, params: &NoiseParameters) -> Self {
        let base_amplitude = parity_base_amplitude(params.first_octave, &params.amplitudes);
        let octaves = build_octaves(params.first_octave, base_amplitude, &params.amplitudes);
        let target_amplitude: f64 = octaves.iter().map(|o| o.amplitude.abs()).sum();
        let normalization_factor = compute_normalization_factor(target_amplitude, &octaves);

        let first_random = rng.fork_positional();
        let second_random = rng.fork_positional();
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for octave in &octaves {
            let seed = format!("octave_{}", octave.index);
            let value_factor = (normalization_factor * octave.amplitude) as f32;
            layers.push(NormalNoiseLayer {
                noise: ImprovedNoise::new_dynamic(&mut first_random.from_hash_of(&seed)),
                frequency: octave.frequency,
                amplitude: value_factor,
            });
            layers.push(NormalNoiseLayer {
                noise: ImprovedNoise::new_dynamic(&mut second_random.from_hash_of(&seed)),
                frequency: octave.frequency * INPUT_FACTOR,
                amplitude: value_factor,
            });
        }
        let max_f32 = (target_amplitude * TARGET_DEVIATION * 6.0) as f32;
        Self {
            layers,
            max_value: f64::from(max_f32),
        }
    }

    /// 供旧版 `legacy = true`（如 Nether `temperature` / `vegetation`）使用的顺序八度 `NormalNoise` 构造。
    pub fn from_legacy_fbm<R: RngSource>(rng: &mut R, params: &NoiseParameters) -> Self {
        let octaves_info = build_octaves(params.first_octave, 1.0, &params.amplitudes);
        let mut target_amplitude: f64 = octaves_info.iter().map(|o| o.amplitude.abs()).sum();
        let mut normalization_factor = compute_normalization_factor(target_amplitude, &octaves_info);
        if normalization_factor != 0.0 {
            let parity = parity_normalization_factor(1.0, &params.amplitudes);
            target_amplitude *= parity / normalization_factor;
            normalization_factor = parity;
        }
        let value_factor = normalization_factor as f32;

        let make_legacy_stack = |r: &mut R| -> Vec<NormalNoiseLayer> {
            let len = params.amplitudes.len();
            if len == 0 {
                return Vec::new();
            }
            let zero_idx = -params.first_octave;
            let mut levels: Vec<Option<ImprovedNoise>> = vec![None; len];
            let zero_oct = ImprovedNoise::new_rng(r);
            if zero_idx >= 0 && (zero_idx as usize) < len && params.amplitudes[zero_idx as usize] != 0.0 {
                levels[zero_idx as usize] = Some(zero_oct);
            }
            for i in (0..zero_idx).rev() {
                if (i as usize) < len {
                    if params.amplitudes[i as usize] == 0.0 {
                        r.consume(262);
                    } else {
                        levels[i as usize] = Some(ImprovedNoise::new_rng(r));
                    }
                } else {
                    r.consume(262);
                }
            }
            let mut factor = LACUNARITY.powi(-zero_idx);
            let mut vfactor = LACUNARITY.powi(len as i32 - 1) / (LACUNARITY.powi(len as i32) - 1.0);
            let mut stack = Vec::with_capacity(len);
            for (i, oct_opt) in levels.into_iter().enumerate() {
                if let Some(noise) = oct_opt {
                    stack.push(NormalNoiseLayer {
                        noise,
                        frequency: factor,
                        amplitude: (vfactor * params.amplitudes[i]) as f32 * value_factor,
                    });
                }
                factor *= LACUNARITY;
                vfactor /= LACUNARITY;
            }
            stack
        };

        let first = make_legacy_stack(rng);
        let second = make_legacy_stack(rng);
        let mut layers = Vec::with_capacity(first.len() + second.len());
        layers.extend(first);
        for mut l in second {
            l.frequency *= INPUT_FACTOR;
            layers.push(l);
        }
        let max_f32 = (target_amplitude * TARGET_DEVIATION * 6.0) as f32;
        Self {
            layers,
            max_value: f64::from(max_f32),
        }
    }

    #[inline]
    pub fn sample_f32(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut value = 0.0f32;
        for layer in &self.layers {
            let f = layer.frequency;
            value += layer.amplitude * layer.noise.sample_f32(x * f, y * f, z * f);
        }
        value
    }

    #[inline]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        f64::from(self.sample_f32(x, y, z))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_to_volume_f32(
        &self,
        buffer: &mut [f32],
        size_x: usize,
        size_y: usize,
        size_z: usize,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        step_x: i32,
        step_y: i32,
        step_z: i32,
        xz_scale: f64,
        y_scale: f64,
        amplitude: f32,
    ) {
        for layer in &self.layers {
            let f = layer.frequency;
            layer.noise.add_to_volume_f32(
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
                xz_scale * f,
                y_scale * f,
                amplitude * layer.amplitude,
            );
        }
    }
}
