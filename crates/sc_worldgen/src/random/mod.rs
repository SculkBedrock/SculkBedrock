//! PumpkinMC / 原版对齐的确定性随机数生成体系（Legacy 48-bit LCG & Xoroshiro128++）。
//!
//! Deterministic PRNG suite matching Mojang/PumpkinMC `LegacyRandom`, `Xoroshiro128++`,
//! coordinate-seeded `PositionalRandomFactory`, and `ChunkRandom` seed derivation.

pub mod chunk_random;
pub mod legacy;
pub mod xoroshiro;

pub use chunk_random::ChunkRandom;
pub use legacy::{LegacyPositionalRandomFactory, LegacyRandom};
pub use xoroshiro::{Xoroshiro128PlusPlus, XoroshiroPositionalRandomFactory};

/// 基础伪随机数源 trait。
pub trait RngSource: Clone + Send + Sync {
    fn next_i32(&mut self) -> i32;
    fn next_i32_bound(&mut self, bound: i32) -> i32;
    fn next_i64(&mut self) -> i64;
    fn next_bool(&mut self) -> bool;
    fn next_f32(&mut self) -> f32;
    fn next_f64(&mut self) -> f64;
    fn next_gaussian(&mut self) -> f64;

    /// 跨步推进 `count` 次底层生成调用。
    fn consume(&mut self, count: usize) {
        for _ in 0..count {
            self.next_i32();
        }
    }

    /// 按世界方块坐标分裂得到确定性子随机器。
    fn fork_positional(&mut self) -> PositionalFactory;
}

/// 运行时统一动态分发的坐标定位随机器（按需持有 Legacy 或 Xoroshiro）。
#[derive(Clone, Debug)]
pub enum PositionalFactory {
    Legacy(LegacyPositionalRandomFactory),
    Xoroshiro(XoroshiroPositionalRandomFactory),
}

impl PositionalFactory {
    pub fn from_seed(seed: i64, legacy: bool) -> Self {
        if legacy {
            Self::Legacy(LegacyPositionalRandomFactory::new(seed))
        } else {
            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
            rng.fork_positional()
        }
    }

    pub fn at(&self, x: i32, y: i32, z: i32) -> DynamicRng {
        match self {
            Self::Legacy(f) => DynamicRng::Legacy(f.at(x, y, z)),
            Self::Xoroshiro(f) => DynamicRng::Xoroshiro(f.at(x, y, z)),
        }
    }

    pub fn from_hash_of(&self, name: &str) -> DynamicRng {
        match self {
            Self::Legacy(f) => DynamicRng::Legacy(f.from_hash_of(name)),
            Self::Xoroshiro(f) => DynamicRng::Xoroshiro(f.from_hash_of(name)),
        }
    }
}

/// 枚举派生的动态 RNG，避开热路径 trait-object 虚调用开销。
#[derive(Clone, Debug)]
pub enum DynamicRng {
    Legacy(LegacyRandom),
    Xoroshiro(Xoroshiro128PlusPlus),
}

impl DynamicRng {
    #[inline]
    pub fn next_i32(&mut self) -> i32 {
        match self {
            Self::Legacy(r) => r.next_i32(),
            Self::Xoroshiro(r) => r.next_i32(),
        }
    }

    #[inline]
    pub fn next_i32_bound(&mut self, bound: i32) -> i32 {
        match self {
            Self::Legacy(r) => r.next_i32_bound(bound),
            Self::Xoroshiro(r) => r.next_i32_bound(bound),
        }
    }

    #[inline]
    pub fn next_i64(&mut self) -> i64 {
        match self {
            Self::Legacy(r) => r.next_i64(),
            Self::Xoroshiro(r) => r.next_i64(),
        }
    }

    #[inline]
    pub fn next_bool(&mut self) -> bool {
        match self {
            Self::Legacy(r) => r.next_bool(),
            Self::Xoroshiro(r) => r.next_bool(),
        }
    }

    #[inline]
    pub fn next_inbetween_i32(&mut self, min: i32, max: i32) -> i32 {
        if min >= max {
            min
        } else {
            self.next_i32_bound(max - min + 1) + min
        }
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        match self {
            Self::Legacy(r) => r.next_f32(),
            Self::Xoroshiro(r) => r.next_f32(),
        }
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        match self {
            Self::Legacy(r) => r.next_f64(),
            Self::Xoroshiro(r) => r.next_f64(),
        }
    }

    #[inline]
    pub fn consume(&mut self, count: usize) {
        match self {
            Self::Legacy(r) => r.consume(count),
            Self::Xoroshiro(r) => r.consume(count),
        }
    }

    #[inline]
    pub fn fork_positional(&mut self) -> PositionalFactory {
        match self {
            Self::Legacy(r) => r.fork_positional(),
            Self::Xoroshiro(r) => r.fork_positional(),
        }
    }
}

/// Mojang 确定性坐标哈希（`Mth.getSeed(x, y, z)`）。
#[inline]
pub const fn hash_block_pos(x: i32, y: i32, z: i32) -> i64 {
    let mut l = (x.wrapping_mul(3129871) as i64)
        ^ ((z as i64).wrapping_mul(116129781))
        ^ (y as i64);
    l = l
        .wrapping_mul(l)
        .wrapping_mul(42317861)
        .wrapping_add(l.wrapping_mul(11));
    l >> 16
}
