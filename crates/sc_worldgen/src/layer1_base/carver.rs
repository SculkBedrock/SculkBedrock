//! PumpkinMC / Mojang 1:1 对齐的地下洞穴与峡谷雕琢器（`CaveCarver`, `CanyonCarver`, `CarvingMask`）。
//!
//! 严格满足 Layer 1 单区块独立性：围绕目标区块 `(cx ± 8, cz ± 8)` 按确定性 `LegacyRandom` 推导所有邻居雕琢，
//! 将命中当前区块 `(cx, cz)` 的体素写入 [`CarvingMask`]，最后逐连续垂直段复用水/熔岩含水层判据与表土恢复规则。

use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::LazyLock;

const SIN_SCALE: f64 = 10430.378350470453;
const SIN_MASK: i64 = 65535;

static MTH_SIN_LUT: LazyLock<[f32; 65536]> =
    LazyLock::new(|| std::array::from_fn(|i| (f64::from(i as u32) / SIN_SCALE).sin() as f32));

#[inline]
fn mth_sin(value: f32) -> f32 {
    MTH_SIN_LUT[((f64::from(value) * SIN_SCALE) as i64 & SIN_MASK) as usize]
}

#[inline]
fn mth_cos(value: f32) -> f32 {
    MTH_SIN_LUT[(((f64::from(value) * SIN_SCALE) + 16384.0) as i64 & SIN_MASK) as usize]
}

use sc_world::chunk::BlockRuntimeId;

use crate::biome::{ChunkBiomeCache, CompiledBiomeSource};
use crate::block_map::BuiltinBlockIds;
use crate::config::DimensionKind;
use crate::density::ChunkNoiseSampler;
use crate::random::{LegacyRandom, RngSource};

use super::aquifer::{NoiseAquiferSampler, SurfaceHeightEstimateSampler};
use super::surface::{estimate_corner_heights, scan_chunk_biomes, CompiledSurfaceSystem};
use super::FlatChunkGrid;

const CARVE_RANGE_CHUNKS: i32 = 8;

#[derive(Clone, Copy, Debug)]
enum CarverYOffset {
    AboveBottom(i32),
    BelowTop(i32),
    Absolute(i32),
}

impl CarverYOffset {
    #[inline]
    const fn get_y(self, min_y: i32, height: i32) -> i32 {
        match self {
            Self::AboveBottom(off) => min_y + off,
            Self::BelowTop(off) => (min_y + height - 1) - off,
            Self::Absolute(y) => y,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum CarverConfigKind {
    OverworldCave {
        probability: f32,
        y_min: CarverYOffset,
        y_max: CarverYOffset,
    },
    NetherCave,
    OverworldCanyon,
}

impl CarverConfigKind {
    #[inline]
    const fn probability(self) -> f32 {
        match self {
            Self::OverworldCave { probability, .. } => probability,
            Self::NetherCave => 0.2,
            Self::OverworldCanyon => 0.01,
        }
    }
}

const OVERWORLD_CARVERS: &[CarverConfigKind] = &[
    CarverConfigKind::OverworldCave {
        probability: 0.15,
        y_min: CarverYOffset::AboveBottom(8),
        y_max: CarverYOffset::Absolute(180),
    },
    CarverConfigKind::OverworldCave {
        probability: 0.07,
        y_min: CarverYOffset::AboveBottom(8),
        y_max: CarverYOffset::Absolute(47),
    },
    CarverConfigKind::OverworldCanyon,
];

const NETHER_CARVERS: &[CarverConfigKind] = &[CarverConfigKind::NetherCave];
const EMPTY_CARVERS: &[CarverConfigKind] = &[];

#[inline]
fn uniform_f32(rng: &mut LegacyRandom, min: f32, max: f32) -> f32 {
    rng.next_f32() * (max - min) + min
}

#[inline]
fn trapezoid_f32(rng: &mut LegacyRandom, min: f32, max: f32, plateau: f32) -> f32 {
    let range = max - min;
    let plateau_start = (range - plateau) / 2.0;
    let plateau_end = range - plateau_start;
    min + rng.next_f32() * plateau_end + rng.next_f32() * plateau_start
}

#[inline]
fn very_biased_to_bottom_i32(rng: &mut LegacyRandom, min: i32, max: i32) -> i32 {
    if min > max {
        return min;
    }
    let range = max - min + 1;
    let b1 = rng.next_i32_bound(range) + 1;
    let b2 = rng.next_i32_bound(b1) + 1;
    min + rng.next_i32_bound(b2)
}

#[inline]
fn large_feature_seed(world_seed: i64, chunk_x: i32, chunk_z: i32) -> i64 {
    let mut rng = LegacyRandom::new(world_seed);
    let x_scale = rng.next_i64();
    let z_scale = rng.next_i64();
    i64::from(chunk_x).wrapping_mul(x_scale) ^ i64::from(chunk_z).wrapping_mul(z_scale) ^ world_seed
}

/// 位图式雕琢掩码（精确对齐 Pumpkin `CarvingMask` 存储与按列自底向上 span 访问序）。
struct CarvingMask {
    min_y: i32,
    max_y: i32,
    height: usize,
    bits: Vec<u64>,
}

impl CarvingMask {
    fn new(min_y: i32, max_y: i32) -> Self {
        let height = ((max_y - min_y) + 1).max(0) as usize;
        let num_u64s = (256 * height).div_ceil(64);
        Self {
            min_y,
            max_y,
            height,
            bits: vec![0u64; num_u64s],
        }
    }

    #[inline]
    fn set(&mut self, lx: usize, wy: i32, lz: usize) {
        if wy < self.min_y || wy > self.max_y || lx >= 16 || lz >= 16 {
            return;
        }
        let idx = (wy - self.min_y) as usize + ((lz + (lx << 4)) * self.height);
        self.bits[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.bits.iter().all(|&w| w == 0)
    }

    fn next_set_bit(&self, from: usize) -> Option<usize> {
        let total = 256 * self.height;
        if from >= total {
            return None;
        }
        let mut word_idx = from >> 6;
        let mut word = self.bits[word_idx] & (!0u64 << (from & 63));
        loop {
            if word != 0 {
                let idx = (word_idx << 6) + word.trailing_zeros() as usize;
                return (idx < total).then_some(idx);
            }
            word_idx += 1;
            if word_idx >= self.bits.len() {
                return None;
            }
            word = self.bits[word_idx];
        }
    }

    fn next_clear_bit(&self, from: usize) -> usize {
        let total = 256 * self.height;
        if from >= total {
            return total;
        }
        let mut word_idx = from >> 6;
        let mut word = (!self.bits[word_idx]) & (!0u64 << (from & 63));
        loop {
            if word != 0 {
                let idx = (word_idx << 6) + word.trailing_zeros() as usize;
                return idx.min(total);
            }
            word_idx += 1;
            if word_idx >= self.bits.len() {
                return total;
            }
            word = !self.bits[word_idx];
        }
    }

    fn visit<F>(&self, mut visitor: F)
    where
        F: FnMut(u8, u8, i32, i32),
    {
        let total = 256 * self.height;
        let mut next_set = self.next_set_bit(0);
        while let Some(start_idx) = next_set {
            let end_idx = self.next_clear_bit(start_idx) - 1;
            let start_col = start_idx / self.height;
            let end_col = end_idx / self.height;
            for col in start_col..=end_col {
                let lx = ((col >> 4) & 15) as u8;
                let lz = (col & 15) as u8;
                let col_base = col * self.height;
                let bottom_y = (start_idx.saturating_sub(col_base) as i32).max(0) + self.min_y;
                let top_y =
                    ((end_idx - col_base) as i32).min(self.height as i32 - 1) + self.min_y;
                visitor(lx, lz, bottom_y, top_y);
            }
            if end_idx + 1 >= total {
                break;
            }
            next_set = self.next_set_bit(end_idx + 1);
        }
    }
}

/// 雕琢器执行器。
#[derive(Clone, Debug)]
pub struct CarverSystem {
    pub seed: i64,
    pub dimension: DimensionKind,
    pub min_y: i32,
    pub height: i32,
    pub sea_level: i32,
    pub aquifers_enabled: bool,
    pub blocks: BuiltinBlockIds,
    uniform_carvers: Option<&'static [CarverConfigKind]>,
    void_biome_idx: Option<u16>,
}

impl CarverSystem {
    pub fn new(
        seed: i64,
        dimension: DimensionKind,
        min_y: i32,
        height: i32,
        sea_level: i32,
        aquifers_enabled: bool,
        biome_names: &[String],
        blocks: BuiltinBlockIds,
    ) -> Self {
        let void_biome_idx = biome_names
            .iter()
            .position(|n| n == "minecraft:the_void")
            .map(|i| i as u16);

        let uniform_carvers = match dimension {
            DimensionKind::End => Some(EMPTY_CARVERS),
            DimensionKind::Nether => Some(NETHER_CARVERS),
            DimensionKind::Overworld => {
                if void_biome_idx.is_none() {
                    Some(OVERWORLD_CARVERS)
                } else {
                    None
                }
            }
        };

        Self {
            seed,
            dimension,
            min_y,
            height,
            sea_level,
            aquifers_enabled,
            blocks,
            uniform_carvers,
            void_biome_idx,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn carve_chunk(
        &self,
        grid: &mut FlatChunkGrid<'_>,
        biome_source: &CompiledBiomeSource,
        biome_cache: &ChunkBiomeCache,
        sampler: &mut ChunkNoiseSampler<'_>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
        aquifer: &mut NoiseAquiferSampler,
        surface: &CompiledSurfaceSystem,
        default_fluid: BlockRuntimeId,
    ) {
        if let Some(uc) = self.uniform_carvers {
            if uc.is_empty() {
                return;
            }
        }

        let target_cx = grid.cx;
        let target_cz = grid.cz;
        let mask_min_y = self.min_y + 1;
        let protected_blocks_on_top = 7;
        let mask_max_y = (self.min_y + self.height - 1) - protected_blocks_on_top;
        if mask_min_y > mask_max_y {
            return;
        }
        let mut mask = CarvingMask::new(mask_min_y, mask_max_y);
        let mut biome_hint = None;

        for dx in -CARVE_RANGE_CHUNKS..=CARVE_RANGE_CHUNKS {
            for dz in -CARVE_RANGE_CHUNKS..=CARVE_RANGE_CHUNKS {
                let carver_cx = target_cx + dx;
                let carver_cz = target_cz + dz;

                let carvers: &[CarverConfigKind] = if let Some(uc) = self.uniform_carvers {
                    uc
                } else {
                    let rb = biome_source.sample_quart(
                        sampler,
                        carver_cx << 2,
                        0,
                        carver_cz << 2,
                        &mut biome_hint,
                    );
                    if self.void_biome_idx == Some(rb.dense_idx) {
                        EMPTY_CARVERS
                    } else {
                        match self.dimension {
                            DimensionKind::Nether => NETHER_CARVERS,
                            DimensionKind::Overworld => OVERWORLD_CARVERS,
                            DimensionKind::End => EMPTY_CARVERS,
                        }
                    }
                };

                for (index, &config) in carvers.iter().enumerate() {
                    let seed =
                        large_feature_seed(self.seed.wrapping_add(index as i64), carver_cx, carver_cz);
                    let mut rng = LegacyRandom::new(seed);
                    if rng.next_f32() > config.probability() {
                        continue;
                    }

                    match config {
                        CarverConfigKind::OverworldCave { y_min, y_max, .. } => {
                            self.carve_cave(
                                &mut mask,
                                &mut rng,
                                target_cx,
                                target_cz,
                                carver_cx,
                                carver_cz,
                                y_min,
                                y_max,
                                true,
                            );
                        }
                        CarverConfigKind::NetherCave => {
                            self.carve_cave(
                                &mut mask,
                                &mut rng,
                                target_cx,
                                target_cz,
                                carver_cx,
                                carver_cz,
                                CarverYOffset::Absolute(0),
                                CarverYOffset::BelowTop(1),
                                false,
                            );
                        }
                        CarverConfigKind::OverworldCanyon => {
                            self.carve_canyon(
                                &mut mask,
                                &mut rng,
                                target_cx,
                                target_cz,
                                carver_cx,
                                carver_cz,
                            );
                        }
                    }
                }
            }
        }

        if mask.is_empty() {
            return;
        }

        self.apply_carving_mask(
            grid,
            &mask,
            biome_cache,
            sampler,
            height_estimator,
            aquifer,
            surface,
            default_fluid,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn carve_cave(
        &self,
        mask: &mut CarvingMask,
        rng: &mut LegacyRandom,
        target_cx: i32,
        target_cz: i32,
        carver_cx: i32,
        carver_cz: i32,
        y_min: CarverYOffset,
        y_max: CarverYOffset,
        overworld_params: bool,
    ) {
        let max_distance = (4 * 2 - 1) << 4; // 112
        let count_max = if overworld_params { 14 } else { 9 };
        let cave_count = very_biased_to_bottom_i32(rng, 0, count_max);
        let lo_y = y_min.get_y(self.min_y, self.height);
        let hi_y = y_max.get_y(self.min_y, self.height);

        for _ in 0..cave_count {
            let x = (carver_cx << 4) + rng.next_i32_bound(16);
            let y = rng.next_inbetween_i32(lo_y, hi_y) as f64;
            let z = (carver_cz << 4) + rng.next_i32_bound(16);

            let (horiz_mult, vert_mult, start_vert_mult, floor_level) = if overworld_params {
                (
                    f64::from(uniform_f32(rng, 0.7, 1.4)),
                    f64::from(uniform_f32(rng, 0.8, 1.3)),
                    1.0f64,
                    f64::from(uniform_f32(rng, -1.0, -0.4)),
                )
            } else {
                (1.0f64, 1.0f64, 5.0f64, -0.7f64)
            };

            let tunnels = if rng.next_i32_bound(4) == 0 {
                let room_vert_mult = if overworld_params {
                    f64::from(uniform_f32(rng, 0.1, 0.9))
                } else {
                    0.5f64
                };
                let thickness = 1.0 + rng.next_f32() * 6.0;
                let room_horiz = 1.5 + f64::from(mth_sin(FRAC_PI_2) * thickness);
                let room_vert = room_horiz * room_vert_mult;
                carve_ellipsoid(
                    target_cx,
                    target_cz,
                    mask,
                    x as f64 + 1.0,
                    y,
                    z as f64,
                    room_horiz,
                    room_vert,
                    |xd, yd, zd, _| yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0,
                );
                1 + rng.next_i32_bound(4)
            } else {
                1
            };

            for _ in 0..tunnels {
                let horiz_rot = rng.next_f32() * PI * 2.0;
                let vert_rot = (rng.next_f32() - 0.5) / 4.0;
                let mut thickness = if overworld_params {
                    trapezoid_f32(rng, 0.0, 3.0, 1.0)
                } else {
                    trapezoid_f32(rng, 0.0, 6.0, 2.0)
                };
                if overworld_params && rng.next_i32_bound(10) == 0 {
                    thickness *= rng.next_f32() * rng.next_f32() * 3.0 + 1.0;
                }
                let dist = max_distance - rng.next_i32_bound(max_distance / 4);
                let tunnel_seed = rng.next_i64();

                create_tunnel(
                    target_cx,
                    target_cz,
                    mask,
                    tunnel_seed,
                    x as f64,
                    y,
                    z as f64,
                    horiz_mult,
                    vert_mult,
                    thickness,
                    horiz_rot,
                    vert_rot,
                    0,
                    dist,
                    start_vert_mult,
                    floor_level,
                );
            }
        }
    }

    fn carve_canyon(
        &self,
        mask: &mut CarvingMask,
        rng: &mut LegacyRandom,
        target_cx: i32,
        target_cz: i32,
        carver_cx: i32,
        carver_cz: i32,
    ) {
        let max_distance = (4 * 2 - 1) * 16; // 112
        let x = (carver_cx << 4) + rng.next_i32_bound(16);
        let y = rng.next_inbetween_i32(10, 67);
        let z = (carver_cz << 4) + rng.next_i32_bound(16);

        let horiz_rot = rng.next_f32() * PI * 2.0;
        let mut vert_rot = uniform_f32(rng, -0.125, 0.125);
        let y_scale = 3.0f64;
        let thickness = trapezoid_f32(rng, 0.0, 6.0, 2.0);
        let distance = (max_distance as f32 * uniform_f32(rng, 0.75, 1.0)) as i32;
        let tunnel_seed = rng.next_i64();

        let mut tunnel_rng = LegacyRandom::new(tunnel_seed);
        let mut width_factors = vec![0.0f32; self.height as usize];
        let mut width_factor = 1.0f32;
        for (y_index, slot) in width_factors.iter_mut().enumerate() {
            if y_index == 0 || tunnel_rng.next_i32_bound(3) == 0 {
                width_factor = 1.0 + tunnel_rng.next_f32() * tunnel_rng.next_f32();
            }
            *slot = width_factor * width_factor;
        }

        let mut cx = x as f64;
        let mut cy = y as f64;
        let mut cz = z as f64;
        let mut h_rot = horiz_rot;
        let mut y_rota = 0.0f32;
        let mut x_rota = 0.0f32;

        for current_step in 0..distance {
            let progress = current_step as f32 * PI / distance as f32;
            let mut horiz_rad = 1.5 + f64::from(mth_sin(progress) * thickness);
            let mut vert_rad = horiz_rad * y_scale;
            horiz_rad *= f64::from(uniform_f32(&mut tunnel_rng, 0.75, 1.0));
            // vertical_radius_default_factor = 1.0, vertical_radius_center_factor = 0.0 => factor = 1.0
            vert_rad *= f64::from(tunnel_rng.next_inbetween_f32(0.75, 1.0));

            let xc = mth_cos(vert_rot);
            let xs = mth_sin(vert_rot);
            cx += f64::from(mth_cos(h_rot) * xc);
            cy += f64::from(xs);
            cz += f64::from(mth_sin(h_rot) * xc);

            vert_rot = (vert_rot * 0.7) + (x_rota * 0.05);
            h_rot += y_rota * 0.05;
            x_rota = (x_rota * 0.8)
                + ((tunnel_rng.next_f32() - tunnel_rng.next_f32()) * tunnel_rng.next_f32() * 2.0);
            y_rota = (y_rota * 0.5)
                + ((tunnel_rng.next_f32() - tunnel_rng.next_f32()) * tunnel_rng.next_f32() * 4.0);

            if tunnel_rng.next_i32_bound(4) != 0 {
                if !can_reach(target_cx, target_cz, cx, cz, current_step, distance, thickness) {
                    return;
                }
                let min_gen_y = self.min_y;
                carve_ellipsoid(
                    target_cx,
                    target_cz,
                    mask,
                    cx,
                    cy,
                    cz,
                    horiz_rad,
                    vert_rad,
                    |xd, yd, zd, world_y| {
                        let y_index = (world_y - min_gen_y) as usize;
                        if y_index == 0 {
                            return true;
                        }
                        (xd * xd + zd * zd) * f64::from(width_factors[y_index - 1])
                            + (yd * yd) / 6.0
                            >= 1.0
                    },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_carving_mask(
        &self,
        grid: &mut FlatChunkGrid<'_>,
        mask: &CarvingMask,
        biome_cache: &ChunkBiomeCache,
        sampler: &mut ChunkNoiseSampler<'_>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
        aquifer: &mut NoiseAquiferSampler,
        surface: &CompiledSurfaceSystem,
        default_fluid: BlockRuntimeId,
    ) {
        let base_bx = grid.cx << 4;
        let base_bz = grid.cz << 4;
        let overworld = self.aquifers_enabled;
        let (biome_present, single_biome) = if overworld {
            scan_chunk_biomes(biome_cache)
        } else {
            ([0u64; 4], None)
        };
        let corner_est = if overworld {
            estimate_corner_heights(sampler, height_estimator, base_bx, base_bz)
        } else {
            [0; 4]
        };
        let mut voronoi_cache = crate::biome::VoronoiCornerCache::new();

        mask.visit(|lx, lz, bottom_y, top_y| {
            let mut has_grass = false;
            let wx = base_bx + i32::from(lx);
            let wz = base_bz + i32::from(lz);

            for wy in (bottom_y..=top_y).rev() {
                let current = grid.get(lx, wy, lz);
                if current == self.blocks.bedrock {
                    continue;
                }
                if current == self.blocks.grass_block || current == self.blocks.mycelium {
                    has_grass = true;
                }

                let carved_state = if overworld {
                    aquifer.compute_substance(sampler, height_estimator, wx, wy, wz, 0.0)
                } else if wy < self.sea_level {
                    Some(default_fluid)
                } else {
                    Some(self.blocks.air)
                };

                let Some(state) = carved_state else {
                    continue;
                };

                if current != state {
                    grid.set(lx, wy, lz, state);
                }

                if overworld && has_grass {
                    let below_y = wy - 1;
                    if grid.get(lx, below_y, lz) == self.blocks.dirt {
                        let under_fluid = state == self.blocks.water || state == self.blocks.lava;
                        if let Some(top_mat) = surface.eval_carver_top_material(
                            grid,
                            biome_cache,
                            &mut voronoi_cache,
                            &biome_present,
                            single_biome,
                            &corner_est,
                            sampler,
                            lx,
                            below_y,
                            lz,
                            under_fluid,
                        ) {
                            grid.set(lx, below_y, lz, top_mat);
                        }
                    }
                }
            }
        });
    }
}

#[inline]
fn can_reach(
    target_cx: i32,
    target_cz: i32,
    x: f64,
    z: f64,
    current_step: i32,
    total_steps: i32,
    thickness: f32,
) -> bool {
    let x_mid = (target_cx << 4) as f64 + 8.0;
    let z_mid = (target_cz << 4) as f64 + 8.0;
    let xd = x - x_mid;
    let zd = z - z_mid;
    let remaining = (total_steps - current_step) as f64;
    let rr = (thickness + 2.0 + 16.0) as f64;
    (xd * xd + zd * zd) - (remaining * remaining) <= rr * rr
}

#[allow(clippy::too_many_arguments)]
fn carve_ellipsoid<S>(
    target_cx: i32,
    target_cz: i32,
    mask: &mut CarvingMask,
    x: f64,
    y: f64,
    z: f64,
    horizontal_radius: f64,
    vertical_radius: f64,
    skip_checker: S,
) where
    S: Fn(f64, f64, f64, i32) -> bool,
{
    let center_x = (target_cx << 4) as f64 + 8.0;
    let center_z = (target_cz << 4) as f64 + 8.0;
    let max_delta = 16.0 + horizontal_radius * 2.0;
    if (x - center_x).abs() > max_delta || (z - center_z).abs() > max_delta {
        return;
    }

    let chunk_min_x = target_cx << 4;
    let chunk_min_z = target_cz << 4;

    let min_x_idx = (((x - horizontal_radius).floor() as i32 - chunk_min_x) - 1).max(0) as usize;
    let max_x_idx = ((x + horizontal_radius).floor() as i32 - chunk_min_x).clamp(0, 15) as usize;
    let min_y = ((y - vertical_radius).floor() as i32 - 1).max(mask.min_y);
    let max_y = ((y + vertical_radius).floor() as i32 + 1).min(mask.max_y);
    let min_z_idx = (((z - horizontal_radius).floor() as i32 - chunk_min_z) - 1).max(0) as usize;
    let max_z_idx = ((z + horizontal_radius).floor() as i32 - chunk_min_z).clamp(0, 15) as usize;

    for xi in min_x_idx..=max_x_idx {
        let wx = chunk_min_x + xi as i32;
        let xd = (wx as f64 + 0.5 - x) / horizontal_radius;

        for zi in min_z_idx..=max_z_idx {
            let wz = chunk_min_z + zi as i32;
            let zd = (wz as f64 + 0.5 - z) / horizontal_radius;
            if xd * xd + zd * zd < 1.0 {
                for wy in (min_y + 1..=max_y).rev() {
                    let yd = (wy as f64 - 0.5 - y) / vertical_radius;
                    if !skip_checker(xd, yd, zd, wy) {
                        mask.set(xi, wy, zi);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_tunnel(
    target_cx: i32,
    target_cz: i32,
    mask: &mut CarvingMask,
    tunnel_seed: i64,
    mut x: f64,
    mut y: f64,
    mut z: f64,
    horiz_mult: f64,
    vert_mult: f64,
    thickness: f32,
    mut horiz_rot: f32,
    mut vert_rot: f32,
    step: i32,
    dist: i32,
    y_scale: f64,
    floor_level: f64,
) {
    let mut rng = LegacyRandom::new(tunnel_seed);
    let split_point = rng.next_i32_bound(dist / 2) + dist / 4;
    let is_steep = rng.next_i32_bound(6) == 0;
    let mut y_rota = 0.0f32;
    let mut x_rota = 0.0f32;

    for current_step in step..dist {
        let progress_arg = PI * current_step as f32 / dist as f32;
        let horizontal_radius = 1.5 + f64::from(mth_sin(progress_arg) * thickness);
        let vertical_radius = horizontal_radius * y_scale;
        let cos_x = mth_cos(vert_rot);
        x += f64::from(mth_cos(horiz_rot) * cos_x);
        y += f64::from(mth_sin(vert_rot));
        z += f64::from(mth_sin(horiz_rot) * cos_x);

        vert_rot = (vert_rot * if is_steep { 0.92 } else { 0.7 }) + (x_rota * 0.1);
        horiz_rot += y_rota * 0.1;
        x_rota = (x_rota * 0.9) + ((rng.next_f32() - rng.next_f32()) * rng.next_f32() * 2.0);
        y_rota = (y_rota * 0.75) + ((rng.next_f32() - rng.next_f32()) * rng.next_f32() * 4.0);

        if current_step == split_point && thickness > 1.0 {
            create_tunnel(
                target_cx,
                target_cz,
                mask,
                rng.next_i64(),
                x,
                y,
                z,
                horiz_mult,
                vert_mult,
                rng.next_f32() * 0.5 + 0.5,
                horiz_rot - FRAC_PI_2,
                vert_rot / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            create_tunnel(
                target_cx,
                target_cz,
                mask,
                rng.next_i64(),
                x,
                y,
                z,
                horiz_mult,
                vert_mult,
                rng.next_f32() * 0.5 + 0.5,
                horiz_rot + FRAC_PI_2,
                vert_rot / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            return;
        }

        if rng.next_i32_bound(4) != 0 {
            if !can_reach(target_cx, target_cz, x, z, current_step, dist, thickness) {
                return;
            }
            carve_ellipsoid(
                target_cx,
                target_cz,
                mask,
                x,
                y,
                z,
                horizontal_radius * horiz_mult,
                vertical_radius * vert_mult,
                |xd, yd, zd, _| yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0,
            );
        }
    }
}
