//! 经典 SimplexNoise 与 End 外岛密度/生物群系距离函数。

use std::sync::OnceLock;

use crate::random::{DynamicRng, LegacyRandom, RngSource};
use crate::schema::java_to_bedrock_map::bedrock_biome_to_java;

const SQRT_3: f64 = 1.732_050_807_568_877_2;
const F2: f64 = 0.5 * (SQRT_3 - 1.0);
const G2: f64 = (3.0 - SQRT_3) / 6.0;
const F3: f64 = 1.0 / 3.0;
const G3: f64 = 1.0 / 6.0;

const SIMPLEX_GRADIENTS: [[i32; 3]; 16] = [
    [1, 1, 0],
    [-1, 1, 0],
    [1, -1, 0],
    [-1, -1, 0],
    [1, 0, 1],
    [-1, 0, 1],
    [1, 0, -1],
    [-1, 0, -1],
    [0, 1, 1],
    [0, -1, 1],
    [0, 1, -1],
    [0, -1, -1],
    [1, 1, 0],
    [0, -1, 1],
    [-1, 1, 0],
    [0, -1, -1],
];

/// 标准 2D/3D Simplex 噪声（供 End 外岛与表面特殊分布使用）。
#[derive(Clone, Debug)]
pub struct SimplexNoise {
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
    p: [u8; 256],
}

impl SimplexNoise {
    pub fn from_seed(seed: i64) -> Self {
        let mut rng = LegacyRandom::new(seed);
        rng.consume(17292);
        Self::new_legacy(&mut rng)
    }

    pub fn new_legacy<R: RngSource>(rng: &mut R) -> Self {
        let xo = rng.next_f64() * 256.0;
        let yo = rng.next_f64() * 256.0;
        let zo = rng.next_f64() * 256.0;
        let mut p = [0u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_i32_bound((256 - i) as i32) as usize;
            p.swap(i, j);
        }
        Self { xo, yo, zo, p }
    }

    pub fn new_dynamic(rng: &mut DynamicRng) -> Self {
        let xo = rng.next_f64() * 256.0;
        let yo = rng.next_f64() * 256.0;
        let zo = rng.next_f64() * 256.0;
        let mut p = [0u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_i32_bound((256 - i) as i32) as usize;
            p.swap(i, j);
        }
        Self { xo, yo, zo, p }
    }

    #[inline(always)]
    fn perm(&self, i: i32) -> i32 {
        i32::from(self.p[(i & 255) as usize])
    }

    #[inline(always)]
    fn corner_noise_2d(&self, grad_idx: usize, x: f64, y: f64, z: f64, r_sq: f64) -> f64 {
        let t = r_sq - x * x - y * y - z * z;
        if t < 0.0 {
            0.0
        } else {
            let t2 = t * t;
            let g = SIMPLEX_GRADIENTS[grad_idx];
            t2 * t2 * (f64::from(g[0]) * x + f64::from(g[1]) * y + f64::from(g[2]) * z)
        }
    }

    /// 2D Simplex 采样（精确对齐 Mojang `SimplexNoise.getValue(double, double)`）。
    pub fn sample_2d(&self, x: f64, z: f64) -> f64 {
        let s = (x + z) * F2;
        let i = (x + s).floor() as i32;
        let j = (z + s).floor() as i32;
        let t = f64::from(i + j) * G2;
        let x0 = x - (f64::from(i) - t);
        let z0 = z - (f64::from(j) - t);
        let (i1, j1) = if x0 > z0 { (1, 0) } else { (0, 1) };

        let x1 = x0 - f64::from(i1) + G2;
        let z1 = z0 - f64::from(j1) + G2;
        let x2 = x0 - 1.0 + 2.0 * G2;
        let z2 = z0 - 1.0 + 2.0 * G2;

        let gi0 = (self.perm(i + self.perm(j)) % 12) as usize;
        let gi1 = (self.perm(i + i1 + self.perm(j + j1)) % 12) as usize;
        let gi2 = (self.perm(i + 1 + self.perm(j + 1)) % 12) as usize;

        let n0 = self.corner_noise_2d(gi0, x0, z0, 0.0, 0.5);
        let n1 = self.corner_noise_2d(gi1, x1, z1, 0.0, 0.5);
        let n2 = self.corner_noise_2d(gi2, x2, z2, 0.0, 0.5);

        70.0 * (n0 + n1 + n2)
    }

    /// 3D Simplex 采样（精确对齐 Mojang / Pumpkin `SimplexNoiseSampler::sample_3d`）。
    pub fn sample_3d(&self, x: f64, y: f64, z: f64) -> f64 {
        let e = (x + y + z) * F3;
        let i = (x + e).floor() as i32;
        let j = (y + e).floor() as i32;
        let k = (z + e).floor() as i32;

        let g = f64::from(i.wrapping_add(j).wrapping_add(k)) * G3;
        let n = x - (f64::from(i) - g);
        let o = y - (f64::from(j) - g);
        let p = z - (f64::from(k) - g);

        let (q, r, s, t, u, v) = if n >= o {
            if o >= p {
                (1, 0, 0, 1, 1, 0)
            } else if n >= p {
                (1, 0, 0, 1, 0, 1)
            } else {
                (0, 0, 1, 1, 0, 1)
            }
        } else if o < p {
            (0, 0, 1, 0, 1, 1)
        } else if n < p {
            (0, 1, 0, 0, 1, 1)
        } else {
            (0, 1, 0, 1, 1, 0)
        };

        let w = n - f64::from(q) + G3;
        let aa = o - f64::from(r) + G3;
        let ab = p - f64::from(s) + G3;

        let ac = n - f64::from(t) + F3;
        let ad = o - f64::from(u) + F3;
        let ae = p - f64::from(v) + F3;

        let af = n - 1.0 + 0.5;
        let ag = o - 1.0 + 0.5;
        let ah = p - 1.0 + 0.5;

        let ai = i & 0xFF;
        let aj = j & 0xFF;
        let ak = k & 0xFF;

        let al = self.perm(ai.wrapping_add(self.perm(aj.wrapping_add(self.perm(ak))))) % 12;
        let am = self.perm(
            ai.wrapping_add(q)
                .wrapping_add(self.perm(aj.wrapping_add(r).wrapping_add(self.perm(ak.wrapping_add(s))))),
        ) % 12;
        let an = self.perm(
            ai.wrapping_add(t)
                .wrapping_add(self.perm(aj.wrapping_add(u).wrapping_add(self.perm(ak.wrapping_add(v))))),
        ) % 12;
        let ao = self.perm(
            ai.wrapping_add(1)
                .wrapping_add(self.perm(aj.wrapping_add(1).wrapping_add(self.perm(ak.wrapping_add(1))))),
        ) % 12;

        let ap = self.corner_noise_2d(al as usize, n, o, p, 0.6);
        let aq = self.corner_noise_2d(am as usize, w, aa, ab, 0.6);
        let ar = self.corner_noise_2d(an as usize, ac, ad, ae, 0.6);
        let az = self.corner_noise_2d(ao as usize, af, ag, ah, 0.6);

        32.0 * (ap + aq + ar + az)
    }

    /// 计算 End 岛屿高度贡献值（对应 Java `EndIslandDensityFunction.getHeightValue`）。
    /// 当 `include_main_island` 为 true 时包含半径 1024 格内主岛凸起；否则仅算外岛浮空岛屿。
    pub fn end_islands_height(&self, x: i32, z: i32, include_main_island: bool) -> f32 {
        let cx = x / 2;
        let cz = z / 2;
        let ox = x % 2;
        let oz = z % 2;

        let mut h = if include_main_island {
            let d = ((x as f64) * (x as f64) + (z as f64) * (z as f64)).sqrt() as f32;
            (100.0 - d * 8.0).clamp(-100.0, 80.0)
        } else {
            -100.0f32
        };

        for dx in -12..=12 {
            for dz in -12..=12 {
                let gx = i64::from(cx + dx);
                let gz = i64::from(cz + dz);
                let dist_sq = gx * gx + gz * gz;
                if dist_sq > 4096 && (self.sample_2d(gx as f64, gz as f64) as f32) < -0.9 {
                    let size =
                        ((gx as f32).abs() * 3439.0 + (gz as f32).abs() * 147.0) % 13.0 + 9.0;
                    let rx = (ox - dx * 2) as f32;
                    let rz = (oz - dz * 2) as f32;
                    let candidate =
                        (100.0 - f64::from(rx * rx + rz * rz).sqrt() as f32 * size).clamp(-100.0, 80.0);
                    if candidate > h {
                        h = candidate;
                    }
                }
            }
        }
        h
    }

    /// 返回标准 `EndIslands` DensityFunction 归一化输出（`(height - 8.0) / 128.0`）。
    #[inline]
    pub fn sample_end_islands(&self, block_x: i32, block_z: i32, include_main_island: bool) -> f64 {
        let hx = block_x / 8;
        let hz = block_z / 8;
        f64::from((self.end_islands_height(hx, hz, include_main_island) - 8.0) / 128.0)
    }
}

/// 多八度 Simplex 噪声（精确对齐 Mojang / Pumpkin `OctaveSimplexNoiseSampler`）。
#[derive(Clone, Debug)]
pub struct OctaveSimplexNoise {
    octave_samplers: Vec<Option<SimplexNoise>>,
    persistence: f64,
    lacunarity: f64,
}

impl OctaveSimplexNoise {
    pub fn new<R: RngSource>(random: &mut R, octaves: &[i32]) -> Self {
        let mut sorted: Vec<i32> = octaves.to_vec();
        sorted.sort();

        let (Some(&first), Some(&last)) = (sorted.first(), sorted.last()) else {
            return Self {
                octave_samplers: Vec::new(),
                persistence: 0.0,
                lacunarity: 0.0,
            };
        };
        let i = -first;
        let j = last;
        let k = i.wrapping_add(j).wrapping_add(1);

        let sampler = SimplexNoise::new_legacy(random);
        let l = j;
        let mut samplers: Vec<Option<SimplexNoise>> = Vec::with_capacity(k as usize);
        for _ in 0..k {
            samplers.push(None);
        }

        for m in (j + 1)..k {
            if m >= 0 && sorted.contains(&(l - m)) {
                samplers[m as usize] = Some(SimplexNoise::new_legacy(random));
            } else {
                random.consume(262);
            }
        }

        if j > 0 {
            let sample = sampler.sample_3d(sampler.xo, sampler.yo, sampler.zo);
            let n = (sample * f64::from(9.223372E18f32)) as i64;
            let mut inner = LegacyRandom::new(n);

            for o in (0..l).rev() {
                if o < k && sorted.contains(&(l - o)) {
                    samplers[o as usize] = Some(SimplexNoise::new_legacy(&mut inner));
                } else {
                    inner.consume(262);
                }
            }
        }

        if j >= 0 && j < k && sorted.contains(&0) {
            samplers[j as usize] = Some(sampler);
        }

        Self {
            octave_samplers: samplers,
            persistence: 1.0 / (2.0_f64.powi(k) - 1.0),
            lacunarity: 2.0_f64.powi(j),
        }
    }

    pub fn sample(&self, x: f64, y: f64, use_origin: bool) -> f64 {
        let mut d = 0.0;
        let mut e = self.lacunarity;
        let mut f = self.persistence;

        for sampler in &self.octave_samplers {
            if let Some(sampler) = sampler {
                d += sampler.sample_2d(
                    x * e + if use_origin { sampler.xo } else { 0.0 },
                    y * e + if use_origin { sampler.yo } else { 0.0 },
                ) * f;
            }
            e /= 2.0;
            f *= 2.0;
        }
        d
    }
}

fn temperature_noise() -> &'static OctaveSimplexNoise {
    static INSTANCE: OnceLock<OctaveSimplexNoise> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let mut rand = LegacyRandom::new(1234);
        OctaveSimplexNoise::new(&mut rand, &[0])
    })
}

fn frozen_ocean_noise() -> &'static OctaveSimplexNoise {
    static INSTANCE: OnceLock<OctaveSimplexNoise> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let mut rand = LegacyRandom::new(3456);
        OctaveSimplexNoise::new(&mut rand, &[-2, -1, 0])
    })
}

/// 原版 `Biome.FOLIAGE_NOISE`：`OctaveSimplexNoise(LegacyRandomSource(2345), [0])`。
///
/// 供 `noise_based_count` / `noise_threshold_count` 放置修饰器求值（花丛、植被密度）。
pub fn foliage_noise() -> &'static OctaveSimplexNoise {
    static INSTANCE: OnceLock<OctaveSimplexNoise> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let mut rand = LegacyRandom::new(2345);
        OctaveSimplexNoise::new(&mut rand, &[0])
    })
}

/// 返回原版群系 `(base_temperature, is_frozen_ocean_modifier)`（精确对齐 Pumpkin `Biome::weather`）。
#[inline]
pub fn biome_weather_temperature(biome_name: &str) -> (f32, bool) {
    let java_name = bedrock_biome_to_java(biome_name);
    match java_name {
        "minecraft:badlands" => (2.0f32, false),
        "minecraft:bamboo_jungle" => (0.95f32, false),
        "minecraft:basalt_deltas" => (2.0f32, false),
        "minecraft:beach" => (0.8f32, false),
        "minecraft:birch_forest" => (0.6f32, false),
        "minecraft:cherry_grove" => (0.5f32, false),
        "minecraft:cold_ocean" => (0.5f32, false),
        "minecraft:crimson_forest" => (2.0f32, false),
        "minecraft:dappled_forest" => (0.6f32, false),
        "minecraft:dark_forest" => (0.7f32, false),
        "minecraft:deep_cold_ocean" => (0.5f32, false),
        "minecraft:deep_dark" => (0.8f32, false),
        "minecraft:deep_frozen_ocean" => (0.5f32, true),
        "minecraft:deep_lukewarm_ocean" => (0.5f32, false),
        "minecraft:deep_ocean" => (0.5f32, false),
        "minecraft:desert" => (2.0f32, false),
        "minecraft:dripstone_caves" => (0.8f32, false),
        "minecraft:end_barrens" => (0.5f32, false),
        "minecraft:end_highlands" => (0.5f32, false),
        "minecraft:end_midlands" => (0.5f32, false),
        "minecraft:eroded_badlands" => (2.0f32, false),
        "minecraft:flower_forest" => (0.7f32, false),
        "minecraft:forest" => (0.7f32, false),
        "minecraft:frozen_ocean" => (0.0f32, true),
        "minecraft:frozen_peaks" => (-0.7f32, false),
        "minecraft:frozen_river" => (0.0f32, false),
        "minecraft:grove" => (-0.2f32, false),
        "minecraft:ice_spikes" => (0.0f32, false),
        "minecraft:jagged_peaks" => (-0.7f32, false),
        "minecraft:jungle" => (0.95f32, false),
        "minecraft:lukewarm_ocean" => (0.5f32, false),
        "minecraft:lush_caves" => (0.5f32, false),
        "minecraft:mangrove_swamp" => (0.8f32, false),
        "minecraft:meadow" => (0.5f32, false),
        "minecraft:mushroom_fields" => (0.9f32, false),
        "minecraft:nether_wastes" => (2.0f32, false),
        "minecraft:ocean" => (0.5f32, false),
        "minecraft:old_growth_birch_forest" => (0.6f32, false),
        "minecraft:old_growth_pine_taiga" => (0.3f32, false),
        "minecraft:old_growth_spruce_taiga" => (0.25f32, false),
        "minecraft:pale_garden" => (0.7f32, false),
        "minecraft:plains" => (0.8f32, false),
        "minecraft:river" => (0.5f32, false),
        "minecraft:savanna" => (2.0f32, false),
        "minecraft:savanna_plateau" => (2.0f32, false),
        "minecraft:small_end_islands" => (0.5f32, false),
        "minecraft:snowy_beach" => (0.05f32, false),
        "minecraft:snowy_plains" => (0.0f32, false),
        "minecraft:snowy_slopes" => (-0.3f32, false),
        "minecraft:snowy_taiga" => (-0.5f32, false),
        "minecraft:soul_sand_valley" => (2.0f32, false),
        "minecraft:sparse_jungle" => (0.95f32, false),
        "minecraft:stony_peaks" => (1.0f32, false),
        "minecraft:stony_shore" => (0.2f32, false),
        "minecraft:sulfur_caves" => (0.8f32, false),
        "minecraft:sunflower_plains" => (0.8f32, false),
        "minecraft:swamp" => (0.8f32, false),
        "minecraft:taiga" => (0.25f32, false),
        "minecraft:the_end" => (0.5f32, false),
        "minecraft:the_void" => (0.5f32, false),
        "minecraft:warm_ocean" => (0.5f32, false),
        "minecraft:warped_forest" => (2.0f32, false),
        "minecraft:windswept_forest" => (0.2f32, false),
        "minecraft:windswept_gravelly_hills" => (0.2f32, false),
        "minecraft:windswept_hills" => (0.2f32, false),
        "minecraft:windswept_savanna" => (2.0f32, false),
        "minecraft:wooded_badlands" => (2.0f32, false),
        _ => (0.8f32, false),
    }
}

/// 计算指定群系在世界坐标 `(x, y, z)` 处的有效温度（对齐 Pumpkin `Weather::compute_temperature`）。
#[inline]
pub fn compute_biome_temperature(biome_name: &str, x: f64, y: i32, z: f64, sea_level: i32) -> f32 {
    let (base_temp, frozen) = biome_weather_temperature(biome_name);
    let modified = if frozen {
        let frozen_ocean_sample = frozen_ocean_noise().sample(x * 0.05, z * 0.05, false) * 7.0;
        let foliage_sample = foliage_noise().sample(x * 0.2, z * 0.2, false);
        if frozen_ocean_sample + foliage_sample < 0.3 {
            let foliage_sample2 = foliage_noise().sample(x * 0.09, z * 0.09, false);
            if foliage_sample2 < 0.8 {
                0.2f32
            } else {
                base_temp
            }
        } else {
            base_temp
        }
    } else {
        base_temp
    };
    let offset_sea_level = sea_level + 17;
    if y > offset_sea_level {
        let temp_noise = (temperature_noise().sample(x / 8.0, z / 8.0, false) * 8.0) as f32;
        modified - (temp_noise + y as f32 - offset_sea_level as f32) * 0.05f32 / 40.0f32
    } else {
        modified
    }
}
