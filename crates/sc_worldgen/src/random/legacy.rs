//! 标准 Java 48 位线性同余随机器（LegacyRandomSource）。

use super::{hash_block_pos, PositionalFactory, RngSource};

const MULTIPLIER: u64 = 0x5DEE_CE66_Du64;
const INCREMENT: u64 = 11u64;
const MASK_48: u64 = (1u64 << 48) - 1;
const DOUBLE_UNIT: f64 = 1.0 / ((1u64 << 53) as f64);
const FLOAT_UNIT: f32 = 1.0 / ((1u32 << 24) as f32);

#[derive(Clone, Debug)]
pub struct LegacyRandom {
    seed: u64,
    next_next_gaussian: Option<f64>,
}

impl LegacyRandom {
    pub const fn new(seed: i64) -> Self {
        Self {
            seed: ((seed as u64) ^ MULTIPLIER) & MASK_48,
            next_next_gaussian: None,
        }
    }

    pub const fn from_raw_lcg_state(raw_state: u64) -> Self {
        Self {
            seed: raw_state & MASK_48,
            next_next_gaussian: None,
        }
    }

    #[inline]
    pub fn set_seed(&mut self, seed: i64) {
        self.seed = ((seed as u64) ^ MULTIPLIER) & MASK_48;
        self.next_next_gaussian = None;
    }

    #[inline]
    pub fn next_bits(&mut self, bits: u32) -> u32 {
        self.seed = self
            .seed
            .wrapping_mul(MULTIPLIER)
            .wrapping_add(INCREMENT)
            & MASK_48;
        (self.seed >> (48 - bits)) as u32
    }
}

impl RngSource for LegacyRandom {
    #[inline]
    fn next_i32(&mut self) -> i32 {
        self.next_bits(32) as i32
    }

    #[inline]
    fn next_i32_bound(&mut self, bound: i32) -> i32 {
        assert!(bound > 0, "bound must be positive");
        let b = bound as u32;
        if b.is_power_of_two() {
            return (((u64::from(b)) * u64::from(self.next_bits(31))) >> 31) as i32;
        }
        loop {
            let bits = self.next_bits(31);
            let val = bits % b;
            if (bits as i32).wrapping_sub(val as i32).wrapping_add(bound - 1) >= 0 {
                return val as i32;
            }
        }
    }

    #[inline]
    fn next_i64(&mut self) -> i64 {
        let hi = i64::from(self.next_bits(32) as i32);
        let lo = i64::from(self.next_bits(32) as i32);
        (hi << 32).wrapping_add(lo)
    }

    #[inline]
    fn next_bool(&mut self) -> bool {
        self.next_bits(1) != 0
    }

    #[inline]
    fn next_f32(&mut self) -> f32 {
        (self.next_bits(24) as f32) * FLOAT_UNIT
    }

    #[inline]
    fn next_f64(&mut self) -> f64 {
        let hi = u64::from(self.next_bits(26));
        let lo = u64::from(self.next_bits(27));
        ((hi << 27) + lo) as f64 * DOUBLE_UNIT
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
        PositionalFactory::Legacy(LegacyPositionalRandomFactory::new(self.next_i64()))
    }
}

impl LegacyRandom {
    #[inline]
    pub fn next_inbetween_i32(&mut self, min: i32, max: i32) -> i32 {
        if min >= max {
            return min;
        }
        self.next_i32_bound(max - min + 1) + min
    }

    #[inline]
    pub fn next_inbetween_f32(&mut self, min: f32, max: f32) -> f32 {
        self.next_f32() * (max - min) + min
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LegacyPositionalRandomFactory {
    seed: i64,
}

impl LegacyPositionalRandomFactory {
    pub const fn new(seed: i64) -> Self {
        Self { seed }
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32, z: i32) -> LegacyRandom {
        let pos_seed = hash_block_pos(x, y, z);
        LegacyRandom::new(pos_seed ^ self.seed)
    }

    pub fn from_hash_of(&self, name: &str) -> LegacyRandom {
        let mut h = 0i32;
        for u in name.encode_utf16() {
            h = h.wrapping_mul(31).wrapping_add(i32::from(u as i16));
        }
        LegacyRandom::new(i64::from(h) ^ self.seed)
    }
}
