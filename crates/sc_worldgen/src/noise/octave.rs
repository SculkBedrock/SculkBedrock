//! 多八度 Perlin FBM 采样器（对齐 Mojang/PumpkinMC `PerlinNoise`）。

use crate::noise::perlin::ImprovedNoise;
use crate::random::{PositionalFactory, RngSource};

const ROUND_OFF: f64 = 33_554_432.0; // 2^25，用于远程坐标防精度丢失折返

#[inline(always)]
pub fn wrap_coordinate(v: f64) -> f64 {
    v - (v / ROUND_OFF + 0.5).floor() * ROUND_OFF
}

/// 单个有效八度条目：提前跳过 `amplitude == 0.0` 八度，保持连续数组遍历。
#[derive(Clone, Debug)]
struct OctaveEntry {
    noise: ImprovedNoise,
    input_factor: f64,
    value_factor: f64,
}

/// 多八度叠加 Perlin 噪声（同时支持现代 Xoroshiro MD5 分裂与旧版 Legacy 跳过构造）。
#[derive(Clone, Debug)]
pub struct OctavePerlinNoise {
    entries: Vec<OctaveEntry>,
    pub first_octave: i32,
    pub max_value: f64,
}

impl OctavePerlinNoise {
    /// 现代构造方式（Mojang 1.18+ / Xoroshiro 维度使用 `PositionalFactory::from_hash_of("octave_{n}")`）。
    pub fn new_hashed(
        factory: &PositionalFactory,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> Self {
        let len = amplitudes.len();
        let lowest_freq_input_factor = 2.0f64.powi(first_octave);
        let lowest_freq_value_factor = 2.0f64.powi((len as i32) - 1)
            / (2.0f64.powi(len as i32) - 1.0).max(1.0);

        let mut entries = Vec::with_capacity(len);
        let mut input_factor = lowest_freq_input_factor;
        let mut value_factor = lowest_freq_value_factor;
        let mut max_value = 0.0f64;

        for (i, &amp) in amplitudes.iter().enumerate() {
            if amp != 0.0 {
                let octave_num = first_octave + i as i32;
                let mut octave_rng = factory.from_hash_of(&format!("octave_{octave_num}"));
                let noise = ImprovedNoise::new_dynamic(&mut octave_rng);
                let scaled_val = amp * value_factor;
                max_value += 2.0 * scaled_val.abs();
                entries.push(OctaveEntry {
                    noise,
                    input_factor,
                    value_factor: scaled_val,
                });
            }
            input_factor *= 2.0;
            value_factor *= 0.5;
        }

        Self {
            entries,
            first_octave,
            max_value,
        }
    }

    /// 旧版顺序构造方式（LegacyRandom 依次构造或跳过零振幅八度）。
    pub fn new_legacy<R: RngSource>(
        rng: &mut R,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> Self {
        let len = amplitudes.len();
        if len == 0 {
            return Self {
                entries: Vec::new(),
                first_octave,
                max_value: 0.0,
            };
        }
        let zero_octave_idx = (-first_octave) as isize;
        let mut octave_noises: Vec<Option<ImprovedNoise>> = vec![None; len];

        let make_from_rng = |r: &mut R| -> ImprovedNoise {
            let xo = r.next_f64() * 256.0;
            let yo = r.next_f64() * 256.0;
            let zo = r.next_f64() * 256.0;
            let mut p = [0u8; 256];
            for (k, slot) in p.iter_mut().enumerate() {
                *slot = k as u8;
            }
            for k in 0..256 {
                let j = k + r.next_i32_bound((256 - k) as i32) as usize;
                p.swap(k, j);
            }
            ImprovedNoise { xo, yo, zo, p }
        };

        let mid = make_from_rng(rng);
        if zero_octave_idx >= 0 && (zero_octave_idx as usize) < len && amplitudes[zero_octave_idx as usize] != 0.0 {
            octave_noises[zero_octave_idx as usize] = Some(mid);
        }

        for i in (0..len).rev() {
            if (i as isize) >= zero_octave_idx || octave_noises[i].is_some() {
                continue;
            }
            if amplitudes[i] != 0.0 {
                octave_noises[i] = Some(make_from_rng(rng));
            } else {
                rng.consume(262);
            }
        }
        for i in 0..len {
            if (i as isize) <= zero_octave_idx || octave_noises[i].is_some() {
                continue;
            }
            if amplitudes[i] != 0.0 {
                octave_noises[i] = Some(make_from_rng(rng));
            } else {
                rng.consume(262);
            }
        }

        let lowest_freq_input_factor = 2.0f64.powi(first_octave);
        let lowest_freq_value_factor = 2.0f64.powi((len as i32) - 1)
            / (2.0f64.powi(len as i32) - 1.0).max(1.0);

        let mut entries = Vec::with_capacity(len);
        let mut input_factor = lowest_freq_input_factor;
        let mut value_factor = lowest_freq_value_factor;
        let mut max_value = 0.0f64;

        for (i, noise_opt) in octave_noises.into_iter().enumerate() {
            if let Some(noise) = noise_opt {
                let scaled_val = amplitudes[i] * value_factor;
                max_value += 2.0 * scaled_val.abs();
                entries.push(OctaveEntry {
                    noise,
                    input_factor,
                    value_factor: scaled_val,
                });
            }
            input_factor *= 2.0;
            value_factor *= 0.5;
        }

        Self {
            entries,
            first_octave,
            max_value,
        }
    }

    #[inline]
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        self.sample_with_params(x, y, z, 0.0, 0.0, false)
    }

    #[inline]
    pub fn sample_with_params(
        &self,
        x: f64,
        y: f64,
        z: f64,
        y_scale: f64,
        y_max: f64,
        use_fixed_y: bool,
    ) -> f64 {
        let mut acc = 0.0f64;
        for entry in &self.entries {
            let sx = wrap_coordinate(x * entry.input_factor);
            let sy = if use_fixed_y {
                -entry.noise.yo
            } else {
                wrap_coordinate(y * entry.input_factor)
            };
            let sz = wrap_coordinate(z * entry.input_factor);
            let sample = entry.noise.noise(
                sx,
                sy,
                sz,
                y_scale * entry.input_factor,
                y_max * entry.input_factor,
            );
            acc += entry.value_factor * sample;
        }
        acc
    }

    /// 取指定绝对八度序号的噪声实例（供 BlendedNoise 等按八度逐层叠加使用）。
    #[inline]
    pub fn sample_single_octave(
        &self,
        index: usize,
        x: f64,
        y: f64,
        z: f64,
        y_scale: f64,
        y_max: f64,
    ) -> Option<f64> {
        self.entries
            .get(index)
            .map(|e| e.noise.noise(wrap_coordinate(x), wrap_coordinate(y), wrap_coordinate(z), y_scale, y_max))
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }
}
