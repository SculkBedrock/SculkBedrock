//! 区块阶段确定性种子派生（Carve / Population / Decoration / Feature / Region）。
//!
//! 本模块的随机语义严格对齐 Java `WorldgenRandom`：
//! - `next(bits)` 取底层一次完整 `nextLong` 的**高** `bits` 位；
//! - `nextInt()` = `next(32)`；`nextLong()` = 两次 `next(32)` 按有符号拼接；
//! - `nextFloat()` = `next(24) * 2^-24`；`nextDouble()` = `(next(26) << 27 + next(27)) * 2^-53`；
//! - `nextInt(bound)` 使用原版拒绝采样（2 的幂走移位快路径）。
//!
//! 这与底层 `Xoroshiro128PlusPlus` 的**原始**语义（单次 64 位输出）不同，后者仅用于噪声
//! 采样（`ImprovedNoise`），两者不可混用。

use super::{LegacyRandom, RngSource, Xoroshiro128PlusPlus};

/// 对齐原版 `WorldgenRandom` 的区块级种子派生器。
#[derive(Clone, Debug)]
pub struct ChunkRandom {
    inner: InnerRng,
    next_next_gaussian: Option<f64>,
}

#[derive(Clone, Debug)]
enum InnerRng {
    Legacy(LegacyRandom),
    Xoroshiro(Xoroshiro128PlusPlus),
}

impl ChunkRandom {
    pub fn new(seed: i64, legacy: bool) -> Self {
        if legacy {
            Self {
                inner: InnerRng::Legacy(LegacyRandom::new(seed)),
                next_next_gaussian: None,
            }
        } else {
            Self {
                inner: InnerRng::Xoroshiro(Xoroshiro128PlusPlus::from_seed(seed)),
                next_next_gaussian: None,
            }
        }
    }

    /// 派生特定区块的雕琢器种子。
    pub fn set_carver_seed(&mut self, world_seed: i64, chunk_x: i32, chunk_z: i32) {
        self.set_seed(world_seed);
        let a = self.next_i64() | 1;
        let b = self.next_i64() | 1;
        let combined = (i64::from(chunk_x).wrapping_mul(a))
            ^ (i64::from(chunk_z).wrapping_mul(b))
            ^ world_seed;
        self.set_seed(combined);
    }

    /// 派生特定区块的表面装饰基准种子（返回 `population_seed`）。
    pub fn set_population_seed(&mut self, world_seed: i64, block_x: i32, block_z: i32) -> i64 {
        self.set_seed(world_seed);
        let a = self.next_i64() | 1;
        let b = self.next_i64() | 1;
        let pop_seed = (i64::from(block_x).wrapping_mul(a))
            .wrapping_add(i64::from(block_z).wrapping_mul(b))
            ^ world_seed;
        self.set_seed(pop_seed);
        pop_seed
    }

    /// 按 `(population_seed, step, index)` 派生确定性特征放置种子。
    pub fn set_decorator_seed(&mut self, population_seed: i64, index: i32, step: i32) {
        let salt = population_seed
            .wrapping_add(i64::from(index))
            .wrapping_add(10000i64.wrapping_mul(i64::from(step)));
        self.set_seed(salt);
    }

    /// 派生结构规划 Region 种子。
    pub fn set_region_seed(&mut self, world_seed: i64, region_x: i32, region_z: i32, salt: i32) {
        let combined = i64::from(region_x)
            .wrapping_mul(341873128712)
            .wrapping_add(i64::from(region_z).wrapping_mul(132897987541))
            .wrapping_add(world_seed)
            .wrapping_add(i64::from(salt));
        self.set_seed(combined);
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.next_next_gaussian = None;
        match &mut self.inner {
            InnerRng::Legacy(r) => r.set_seed(seed),
            InnerRng::Xoroshiro(r) => *r = Xoroshiro128PlusPlus::from_seed(seed),
        }
    }

    #[inline]
    pub fn next_i32(&mut self) -> i32 {
        match &mut self.inner {
            InnerRng::Legacy(r) => r.next_i32(),
            InnerRng::Xoroshiro(r) => (r.next_u64() >> 32) as i32,
        }
    }

    #[inline]
    pub fn next_i32_bound(&mut self, bound: i32) -> i32 {
        debug_assert!(bound > 0, "bound must be positive");
        match &mut self.inner {
            InnerRng::Legacy(r) => r.next_i32_bound(bound),
            InnerRng::Xoroshiro(r) => {
                // 原版 `nextInt(bound)`：2 的幂走移位快路径，否则拒绝采样。
                if bound & (bound - 1) == 0 {
                    return ((i64::from(bound) * (r.next_u64() >> 33) as i64) >> 31) as i32;
                }
                loop {
                    let value = (r.next_u64() >> 33) as i32;
                    let result = value % bound;
                    if value.wrapping_sub(result).wrapping_add(bound - 1) >= 0 {
                        return result;
                    }
                }
            }
        }
    }

    #[inline]
    pub fn next_i64(&mut self) -> i64 {
        match &mut self.inner {
            InnerRng::Legacy(r) => r.next_i64(),
            InnerRng::Xoroshiro(r) => {
                // 原版 `WorldgenRandom.nextLong()`：两次 `next(32)` 按有符号拼接。
                let high = (r.next_u64() >> 32) as i32;
                let low = (r.next_u64() >> 32) as i32;
                (i64::from(high) << 32).wrapping_add(i64::from(low))
            }
        }
    }

    #[inline]
    pub fn next_bool(&mut self) -> bool {
        match &mut self.inner {
            InnerRng::Legacy(r) => r.next_bool(),
            InnerRng::Xoroshiro(r) => (r.next_u64() >> 63) != 0,
        }
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        match &mut self.inner {
            InnerRng::Legacy(r) => r.next_f32(),
            InnerRng::Xoroshiro(r) => (r.next_u64() >> 40) as f32 * 5.960_464_5e-8,
        }
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        match &mut self.inner {
            InnerRng::Legacy(r) => r.next_f64(),
            InnerRng::Xoroshiro(r) => {
                let high = r.next_u64() >> 38; // next(26)
                let low = r.next_u64() >> 37; // next(27)
                ((high << 27) + low) as f64 * 1.110_223_024_625_156_5e-16
            }
        }
    }

    /// 标准正态分布采样（与 `RandomSupport.nextGaussian` 一致）。
    #[inline]
    pub fn next_gaussian(&mut self) -> f64 {
        if let Some(value) = self.next_next_gaussian.take() {
            return value;
        }
        loop {
            let x = self.next_f64() * 2.0 - 1.0;
            let y = self.next_f64() * 2.0 - 1.0;
            let r2 = x * x + y * y;
            if r2 < 1.0 && r2 != 0.0 {
                let scale = (-2.0 * r2.ln() / r2).sqrt();
                self.next_next_gaussian = Some(y * scale);
                return x * scale;
            }
        }
    }

    /// 派生一个原版 `NormalNoise`（`DoublePerlinNoiseSampler::new(rand, first_octave, amplitudes, false)`），
    /// 供 `GeodeFeature` 等需要从装饰 RNG 派生噪声的特征使用。
    pub fn create_normal_noise(
        &mut self,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> crate::noise::double_perlin::DoublePerlinNoise {
        let params = crate::schema::noise::NoiseParameters {
            first_octave,
            amplitudes: amplitudes.to_vec(),
        };
        match &mut self.inner {
            InnerRng::Legacy(r) => {
                crate::noise::double_perlin::DoublePerlinNoise::from_random_source(r, &params)
            }
            InnerRng::Xoroshiro(r) => {
                crate::noise::double_perlin::DoublePerlinNoise::from_random_source(r, &params)
            }
        }
    }
}
