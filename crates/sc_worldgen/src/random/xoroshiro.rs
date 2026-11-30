//! Xoroshiro128++ 与 Stafford13 种子混合、MD5 命名空间派生（对齐 Mojang/PumpkinMC）。

use md5::{Digest, Md5};

use super::{hash_block_pos, PositionalFactory, RngSource};

const GOLDEN_RATIO_64: u64 = 0x9E37_79B9_7F4A_7C15;
const SILVER_RATIO_64: u64 = 0x6A09_E667_F3BC_C909;
const DOUBLE_UNIT: f64 = 1.0 / ((1u64 << 53) as f64);
const FLOAT_UNIT: f32 = 1.0 / ((1u32 << 24) as f32);

/// Stafford variant 13 SplitMix64 mixing function.
#[inline]
pub const fn mix_stafford_13(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// 将 64 位世界种子扩展为非零 128 位 Xoroshiro 种子对。
#[inline]
pub const fn upgrade_seed_to_128bit(seed: i64) -> (u64, u64) {
    let s = seed as u64;
    let lo_unmixed = s ^ SILVER_RATIO_64;
    let hi_unmixed = lo_unmixed.wrapping_add(GOLDEN_RATIO_64);
    let mut lo = mix_stafford_13(lo_unmixed);
    let mut hi = mix_stafford_13(hi_unmixed);
    if (lo | hi) == 0 {
        lo = GOLDEN_RATIO_64;
        hi = SILVER_RATIO_64;
    }
    (lo, hi)
}

#[derive(Clone, Debug)]
pub struct Xoroshiro128PlusPlus {
    seed_lo: u64,
    seed_hi: u64,
    next_next_gaussian: Option<f64>,
}

impl Xoroshiro128PlusPlus {
    pub const fn new(mut seed_lo: u64, mut seed_hi: u64) -> Self {
        if (seed_lo | seed_hi) == 0 {
            seed_lo = GOLDEN_RATIO_64;
            seed_hi = SILVER_RATIO_64;
        }
        Self {
            seed_lo,
            seed_hi,
            next_next_gaussian: None,
        }
    }

    pub const fn from_seed(seed: i64) -> Self {
        let (lo, hi) = upgrade_seed_to_128bit(seed);
        Self::new(lo, hi)
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let s0 = self.seed_lo;
        let mut s1 = self.seed_hi;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.seed_lo = s0.rotate_left(49) ^ s1 ^ (s1 << 21);
        self.seed_hi = s1.rotate_left(28);
        result
    }

    #[inline]
    fn next_bits(&mut self, bits: u32) -> u64 {
        self.next_u64() >> (64 - bits)
    }
}

impl RngSource for Xoroshiro128PlusPlus {
    #[inline]
    fn next_i32(&mut self) -> i32 {
        self.next_u64() as i32
    }

    #[inline]
    fn next_i32_bound(&mut self, bound: i32) -> i32 {
        assert!(bound > 0, "bound must be positive");
        let b = u64::from(bound as u32);
        let mut product = u64::from(self.next_u64() as u32) * b;
        let mut lo = product as u32;
        if lo < b as u32 {
            let thresh = (u32::MAX - (b as u32) + 1) % (b as u32);
            while lo < thresh {
                product = u64::from(self.next_u64() as u32) * b;
                lo = product as u32;
            }
        }
        (product >> 32) as i32
    }

    #[inline]
    fn next_i64(&mut self) -> i64 {
        self.next_u64() as i64
    }

    #[inline]
    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) != 0
    }

    #[inline]
    fn next_f32(&mut self) -> f32 {
        (self.next_bits(24) as f32) * FLOAT_UNIT
    }

    #[inline]
    fn next_f64(&mut self) -> f64 {
        (self.next_bits(53) as f64) * DOUBLE_UNIT
    }

    fn next_gaussian(&mut self) -> f64 {
        if let Some(g) = self.next_next_gaussian.take() {
            return g;
        }
        loop {
            let v1 = 2.0 * self.next_f64() - 1.0;
            let v2 = 2.0 * self.next_f64() - 1.0;
            let s = v1 * v1 + v2 * v2;
            if s < 1.0 && s != 0.0 {
                let multiplier = (-2.0 * s.ln() / s).sqrt();
                self.next_next_gaussian = Some(v2 * multiplier);
                return v1 * multiplier;
            }
        }
    }

    fn fork_positional(&mut self) -> PositionalFactory {
        let lo = self.next_u64();
        let hi = self.next_u64();
        PositionalFactory::Xoroshiro(XoroshiroPositionalRandomFactory::new(lo, hi))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct XoroshiroPositionalRandomFactory {
    seed_lo: u64,
    seed_hi: u64,
}

impl XoroshiroPositionalRandomFactory {
    pub const fn new(seed_lo: u64, seed_hi: u64) -> Self {
        Self { seed_lo, seed_hi }
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32, z: i32) -> Xoroshiro128PlusPlus {
        let pos = hash_block_pos(x, y, z) as u64;
        Xoroshiro128PlusPlus::new(pos ^ self.seed_lo, self.seed_hi)
    }

    pub fn from_hash_of(&self, name: &str) -> Xoroshiro128PlusPlus {
        let digest = Md5::digest(name.as_bytes());
        let lo = u64::from_be_bytes(digest[0..8].try_into().expect("md5 8 bytes"));
        let hi = u64::from_be_bytes(digest[8..16].try_into().expect("md5 8 bytes"));
        Xoroshiro128PlusPlus::new(lo ^ self.seed_lo, hi ^ self.seed_hi)
    }
}
