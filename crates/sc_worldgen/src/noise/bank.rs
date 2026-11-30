//! 按世界种子预分配的只读噪声仓库（热路径纯整数下标 O(1) 访存）。

use std::collections::BTreeMap;

use crate::noise::blended::BlendedNoise;
use crate::noise::double_perlin::DoublePerlinNoise;
use crate::noise::simplex::SimplexNoise;
use crate::random::{LegacyRandom, PositionalFactory, RngSource};
use crate::schema::noise::NoiseParameters;

/// 编译期分配的连续噪声索引 ID。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NoiseId(pub u32);

/// 编译期分配的 BlendedNoise 索引 ID。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendedId(pub u32);

/// 单实例只读噪声集合，由种子 + `CompiledWorldgen` 一次性构建，供所有 Worker 共享。
#[derive(Clone, Debug)]
pub struct SeededNoiseBank {
    pub seed: i64,
    pub legacy_random_source: bool,
    pub positional: PositionalFactory,
    pub surface_positional: PositionalFactory,
    pub aquifer_positional: PositionalFactory,
    pub ore_positional: PositionalFactory,
    pub double_perlins: Vec<DoublePerlinNoise>,
    pub double_perlin_names: BTreeMap<String, NoiseId>,
    pub blendeds: Vec<BlendedNoise>,
    pub end_islands: SimplexNoise,
}

impl SeededNoiseBank {
    pub fn build(
        seed: i64,
        legacy_random_source: bool,
        noise_table: &[(String, NoiseParameters)],
        blended_specs: &[(f64, f64, f64, f64, f64)],
    ) -> Self {
        let positional = PositionalFactory::from_seed(seed, legacy_random_source);
        let base_xoroshiro = if !legacy_random_source {
            positional.clone()
        } else {
            PositionalFactory::from_seed(seed, false)
        };
        let surface_positional = base_xoroshiro.clone();
        let aquifer_positional = base_xoroshiro
            .from_hash_of("minecraft:aquifer")
            .fork_positional();
        let ore_positional = base_xoroshiro.from_hash_of("minecraft:ore").fork_positional();

        let mut double_perlins = Vec::with_capacity(noise_table.len());
        let mut double_perlin_names = BTreeMap::new();
        for (idx, (name, params)) in noise_table.iter().enumerate() {
            let dp = if name == "minecraft:nether/temperature" {
                let mut r = LegacyRandom::new(seed);
                DoublePerlinNoise::from_legacy_fbm(&mut r, params)
            } else if name == "minecraft:nether/vegetation" {
                let mut r = LegacyRandom::new(seed.wrapping_add(1));
                DoublePerlinNoise::from_legacy_fbm(&mut r, params)
            } else if legacy_random_source {
                let mut root = LegacyRandom::new(seed);
                let factory_seed = root.next_i64();
                let legacy_factory = PositionalFactory::from_seed(factory_seed, true);
                DoublePerlinNoise::from_parameters(&legacy_factory, name, params)
            } else {
                DoublePerlinNoise::from_parameters(&positional, name, params)
            };
            double_perlins.push(dp);
            double_perlin_names.insert(name.clone(), NoiseId(idx as u32));
        }

        let mut blendeds = Vec::with_capacity(blended_specs.len());
        if legacy_random_source {
            for &(xz_scale, y_scale, xz_factor, y_factor, smear) in blended_specs {
                let mut rng = LegacyRandom::new(seed);
                blendeds.push(BlendedNoise::new(
                    &mut rng,
                    xz_scale,
                    y_scale,
                    xz_factor,
                    y_factor,
                    smear,
                ));
            }
        } else {
            for &(xz_scale, y_scale, xz_factor, y_factor, smear) in blended_specs {
                let b = match positional.from_hash_of("minecraft:terrain") {
                    crate::random::DynamicRng::Legacy(mut r) => {
                        BlendedNoise::new(&mut r, xz_scale, y_scale, xz_factor, y_factor, smear)
                    }
                    crate::random::DynamicRng::Xoroshiro(mut r) => {
                        BlendedNoise::new(&mut r, xz_scale, y_scale, xz_factor, y_factor, smear)
                    }
                };
                blendeds.push(b);
            }
        }

        let end_islands = SimplexNoise::from_seed(seed);

        Self {
            seed,
            legacy_random_source,
            positional,
            surface_positional,
            aquifer_positional,
            ore_positional,
            double_perlins,
            double_perlin_names,
            blendeds,
            end_islands,
        }
    }

    #[inline(always)]
    pub fn double_perlin(&self, id: NoiseId) -> &DoublePerlinNoise {
        &self.double_perlins[id.0 as usize]
    }

    #[inline(always)]
    pub fn blended(&self, id: BlendedId) -> &BlendedNoise {
        &self.blendeds[id.0 as usize]
    }

    #[inline(always)]
    pub fn sample_double_perlin(&self, id: NoiseId, x: f64, y: f64, z: f64) -> f64 {
        self.double_perlins[id.0 as usize].sample(x, y, z)
    }

    #[inline(always)]
    pub fn sample_double_perlin_f32(&self, id: NoiseId, x: f64, y: f64, z: f64) -> f32 {
        self.double_perlins[id.0 as usize].sample_f32(x, y, z)
    }

    #[inline(always)]
    pub fn sample_blended(&self, id: BlendedId, x: i32, y: i32, z: i32) -> f64 {
        self.blendeds[id.0 as usize].sample(x, y, z)
    }

    #[inline(always)]
    pub fn sample_blended_f32(&self, id: BlendedId, x: i32, y: i32, z: i32) -> f32 {
        self.blendeds[id.0 as usize].sample_f32(x, y, z)
    }

    pub fn id_of(&self, name: &str) -> Option<NoiseId> {
        self.double_perlin_names.get(name).copied()
    }
}
