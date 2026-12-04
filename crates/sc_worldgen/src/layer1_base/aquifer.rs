//! PumpkinMC / Mojang 对齐的三维含水层与粗略地表高度估计系统
//! (`WorldAquiferSampler` / `SeaLevelAquiferSampler` / `SurfaceHeightEstimateSampler`)。

use ahash::AHashMap;

use sc_world::chunk::BlockRuntimeId;

use crate::block_map::BuiltinBlockIds;
use crate::density::{BeardifierSampler, ChunkNoiseSampler, DensityPlan, NodeId};
use crate::random::PositionalFactory;

const GRID_X: i32 = 16;
const GRID_Y: i32 = 12;
const GRID_Z: i32 = 16;
const MIN_HEIGHT_CELL: i32 = -32512;

const CHUNK_POS_OFFSETS: [(i32, i32); 13] = [
    (0, 0),
    (-2, -1),
    (-1, -1),
    (0, -1),
    (1, -1),
    (-3, 0),
    (-2, 0),
    (-1, 0),
    (1, 0),
    (-2, 1),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// 某处的液体状态（排他液位高度 `y < max_y` 与填充方块类型）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidLevel {
    pub max_y: i32,
    pub block: BlockRuntimeId,
}

impl FluidLevel {
    #[inline]
    pub const fn new(max_y: i32, block: BlockRuntimeId) -> Self {
        Self { max_y, block }
    }

    #[inline(always)]
    pub const fn block_at(&self, y: i32, air: BlockRuntimeId) -> BlockRuntimeId {
        if y < self.max_y {
            self.block
        } else {
            air
        }
    }
}

/// 标准全局双层基准液位（顶部 `sea_level` 水/岩浆 + `-54` 以下熔岩海）。
#[derive(Clone, Copy, Debug)]
struct StandardChunkFluidLevelSampler {
    top_fluid: FluidLevel,
    bottom_fluid: FluidLevel,
    bottom_y: i32,
}

impl StandardChunkFluidLevelSampler {
    #[inline]
    fn new(top_fluid: FluidLevel, bottom_fluid: FluidLevel) -> Self {
        let bottom_y = top_fluid.max_y.min(bottom_fluid.max_y);
        Self {
            top_fluid,
            bottom_fluid,
            bottom_y,
        }
    }

    #[inline(always)]
    fn get_fluid_level(&self, _x: i32, y: i32, _z: i32) -> &FluidLevel {
        if y < self.bottom_y {
            &self.bottom_fluid
        } else {
            &self.top_fluid
        }
    }
}

/// 4×4 Quart 对齐的粗略地表高度估计缓存（对齐 Pumpkin `SurfaceHeightEstimateSampler`）。
///
/// 键按 4 对齐，落在以区块为中心的固定窗口内：含水层每次流体位判定要查 13 个
/// `(x, z)` 角点、每个体素最多 4 个最近站点，哈希查找会成为逐体素热点。
/// 因此使用稠密窗口数组（O(1) 索引、零哈希），窗口外的罕见查询退回哈希表。
#[derive(Clone, Debug)]
pub struct SurfaceHeightEstimateSampler {
    surface_node: Option<NodeId>,
    minimum_y: i32,
    /// 稠密窗口原点（世界坐标，4 对齐）与边长（以 4 为格）。
    window_min_x: i32,
    window_min_z: i32,
    window_cells: usize,
    /// `window_cells²` 个槽位，`UNSET_HEIGHT` 表示未求值。
    window: Vec<i32>,
    /// 窗口外回退（极少触发）。
    overflow: AHashMap<(i32, i32), i32>,
}

const UNSET_HEIGHT: i32 = i32::MIN;
/// 窗口覆盖 `区块原点 ±64` 方块，足以容纳含水层 13 个 `<< 4` 偏移与地表估计扫描。
const HEIGHT_WINDOW_CELLS: usize = 32;

impl SurfaceHeightEstimateSampler {
    pub fn new(plan: &DensityPlan, minimum_y: i32) -> Self {
        let surface_node = plan
            .slot("aquifer_surface_level")
            .or_else(|| plan.slot("preliminary_surface_level"))
            .or_else(|| plan.slot("initial_density_without_jaggedness"));
        Self {
            surface_node,
            minimum_y,
            window_min_x: 0,
            window_min_z: 0,
            window_cells: HEIGHT_WINDOW_CELLS,
            window: vec![UNSET_HEIGHT; HEIGHT_WINDOW_CELLS * HEIGHT_WINDOW_CELLS],
            overflow: AHashMap::new(),
        }
    }

    /// 绑定本区块坐标，重置稠密窗口（每区块一次，`4 KiB` 填充）。
    pub fn reset_for_chunk(&mut self, chunk_x: i32, chunk_z: i32) {
        self.window_min_x = (chunk_x << 4) - 64;
        self.window_min_z = (chunk_z << 4) - 64;
        self.window.fill(UNSET_HEIGHT);
        self.overflow.clear();
    }

    #[inline(always)]
    fn window_index(&self, aligned_x: i32, aligned_z: i32) -> Option<usize> {
        let cx = (aligned_x - self.window_min_x) >> 2;
        let cz = (aligned_z - self.window_min_z) >> 2;
        let n = self.window_cells as i32;
        if cx >= 0 && cx < n && cz >= 0 && cz < n {
            Some(cx as usize * self.window_cells + cz as usize)
        } else {
            None
        }
    }

    #[inline]
    pub fn estimate_height<B: BeardifierSampler>(
        &mut self,
        sampler: &mut ChunkNoiseSampler<'_, B>,
        block_x: i32,
        block_z: i32,
    ) -> i32 {
        let aligned_x = (block_x >> 2) << 2;
        let aligned_z = (block_z >> 2) << 2;
        let slot = self.window_index(aligned_x, aligned_z);
        if let Some(idx) = slot {
            let cached = self.window[idx];
            if cached != UNSET_HEIGHT {
                return cached;
            }
        } else if let Some(&est) = self.overflow.get(&(aligned_x, aligned_z)) {
            return est;
        }
        let est = match self.surface_node {
            Some(node) => sampler
                .sample_direct_f32(node, aligned_x, 0, aligned_z)
                .floor() as i32,
            None => self.minimum_y,
        };
        match slot {
            Some(idx) => self.window[idx] = est,
            None => {
                self.overflow.insert((aligned_x, aligned_z), est);
            }
        }
        est
    }
}

/// 区块局部含水层采样器（精确对齐 Pumpkin `WorldAquiferSampler` + `SeaLevelAquiferSampler`）。
pub struct NoiseAquiferSampler {
    enabled: bool,
    blocks: BuiltinBlockIds,
    fluid_level_sampler: StandardChunkFluidLevelSampler,
    barrier_node: Option<NodeId>,
    flooded_node: Option<NodeId>,
    spread_node: Option<NodeId>,
    lava_node: Option<NodeId>,
    erosion_node: Option<NodeId>,
    depth_node: Option<NodeId>,
    start_x: i32,
    start_y: i32,
    start_z: i32,
    size_y: usize,
    size_z: usize,
    levels: Vec<Option<FluidLevel>>,
    positions: Vec<[i32; 3]>,
    surface_level_sample_min_x: i32,
    surface_level_sample_min_z: i32,
    surface_level_sample_max_x: i32,
    surface_level_sample_max_z: i32,
    skip_sampling_above_y: Option<i32>,
    /// 逐列 12 站点缓存：站点坐标、`positions` 下标、`dx²+dz²`。
    ///
    /// 垂直列扫描时 `(scaled_x, scaled_y, scaled_z)` 每 12 格才变一次，
    /// 而 `dx²+dz²` 在列内完全恒定；原实现每个体素都重算 12 次。
    col_key: Option<AquiferColumnKey>,
    col_sites: [[i32; 3]; 12],
    col_indices: [usize; 12],
    col_dxz2: [i32; 12],
}

/// 12 站点缓存的有效性键（列坐标 + 站点格坐标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AquiferColumnKey {
    wx: i32,
    wz: i32,
    scaled_x: i32,
    scaled_y: i32,
    scaled_z: i32,
}

impl NoiseAquiferSampler {
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_for_chunk(
        plan: &DensityPlan,
        aquifer_positional: &PositionalFactory,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
        sea_level: i32,
        enabled: bool,
        default_fluid: BlockRuntimeId,
        blocks: BuiltinBlockIds,
    ) -> Self {
        let top_fluid = FluidLevel::new(sea_level, default_fluid);
        let bottom_fluid = FluidLevel::new(-54, blocks.lava);
        let fluid_level_sampler = StandardChunkFluidLevelSampler::new(top_fluid, bottom_fluid);

        let barrier_node = plan.slot("barrier");
        let flooded_node = plan.slot("fluid_level_floodedness");
        let spread_node = plan.slot("fluid_level_spread");
        let lava_node = plan.slot("lava");
        let erosion_node = plan.slot("erosion");
        let depth_node = plan.slot("depth");

        if !enabled {
            return Self {
                enabled: false,
                blocks,
                fluid_level_sampler,
                barrier_node,
                flooded_node,
                spread_node,
                lava_node,
                erosion_node,
                depth_node,
                start_x: 0,
                start_y: 0,
                start_z: 0,
                size_y: 0,
                size_z: 0,
                levels: Vec::new(),
                positions: Vec::new(),
                surface_level_sample_min_x: 0,
                surface_level_sample_min_z: 0,
                surface_level_sample_max_x: 0,
                surface_level_sample_max_z: 0,
                skip_sampling_above_y: None,
                col_key: None,
                col_sites: [[0; 3]; 12],
                col_indices: [0; 12],
                col_dxz2: [0; 12],
            };
        }

        let start_x = (chunk_x << 4).div_euclid(GRID_X) - 1;
        let end_x = ((chunk_x << 4) + 15).div_euclid(GRID_X) + 1;
        let size_x = (end_x - start_x) as usize + 1;

        let start_y = min_y.div_euclid(GRID_Y) - 1;
        let end_y = (min_y + height).div_euclid(GRID_Y) + 1;
        let size_y = (end_y - start_y) as usize + 1;

        let start_z = (chunk_z << 4).div_euclid(GRID_Z) - 1;
        let end_z = ((chunk_z << 4) + 15).div_euclid(GRID_Z) + 1;
        let size_z = (end_z - start_z) as usize + 1;

        let surface_level_sample_min_x = start_x << 4;
        let surface_level_sample_min_z = start_z << 4;
        let surface_level_sample_max_x = (end_x << 4) + 9;
        let surface_level_sample_max_z = (end_z << 4) + 9;

        let cache_size = size_x * size_y * size_z;
        let mut positions = vec![[0i32; 3]; cache_size];
        for ox in 0..size_x {
            let gx = start_x + ox as i32;
            for oy in 0..size_y {
                let gy = start_y + oy as i32;
                for oz in 0..size_z {
                    let gz = start_z + oz as i32;
                    let mut rng = aquifer_positional.at(gx, gy, gz);
                    let rx = gx * GRID_X + rng.next_i32_bound(10);
                    let ry = gy * GRID_Y + rng.next_i32_bound(9);
                    let rz = gz * GRID_Z + rng.next_i32_bound(10);
                    let idx = (ox * size_z + oz) * size_y + oy;
                    positions[idx] = [rx, ry, rz];
                }
            }
        }

        Self {
            enabled: true,
            blocks,
            fluid_level_sampler,
            barrier_node,
            flooded_node,
            spread_node,
            lava_node,
            erosion_node,
            depth_node,
            start_x,
            start_y,
            start_z,
            size_y,
            size_z,
            levels: vec![None; cache_size],
            positions,
            surface_level_sample_min_x,
            surface_level_sample_min_z,
            surface_level_sample_max_x,
            surface_level_sample_max_z,
            skip_sampling_above_y: None,
            col_key: None,
            col_sites: [[0; 3]; 12],
            col_indices: [0; 12],
            col_dxz2: [0; 12],
        }
    }

    /// 按需惰性求值区块及周边地表高度上限，决定可跳过 12-点采样的最高 Y。
    ///
    /// 返回 `y` 之后，任何 `wy > y` 的低密度体素都只可能是「海平面以下的水」或空气：
    /// 调用方可以据此跳过 [`Self::compute_substance`]，结果与逐体素判定完全一致。
    #[inline]
    pub fn skip_sampling_above_y<B: BeardifierSampler>(
        &mut self,
        sampler: &mut ChunkNoiseSampler<'_, B>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
    ) -> i32 {
        if let Some(y) = self.skip_sampling_above_y {
            return y;
        }
        let mut max_surface_level = i32::MIN;
        let mut z = self.surface_level_sample_min_z;
        while z <= self.surface_level_sample_max_z {
            let mut x = self.surface_level_sample_min_x;
            while x <= self.surface_level_sample_max_x {
                let level = height_estimator.estimate_height(sampler, x, z);
                if level > max_surface_level {
                    max_surface_level = level;
                }
                x += 4;
            }
            z += 4;
        }
        let adjusted = max_surface_level + 8;
        let skip_grid_y = (adjusted + GRID_Y).div_euclid(GRID_Y) + 1;
        let y = skip_grid_y * GRID_Y + 11 - 1;
        self.skip_sampling_above_y = Some(y);
        y
    }

    /// 含水层是否启用（未启用时 [`Self::skip_sampling_above_y`] 的阈值无意义）。
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[inline]
    fn checked_index(&self, gx: i32, gy: i32, gz: i32) -> Option<usize> {
        let lx = usize::try_from(gx - self.start_x).ok()?;
        let ly = usize::try_from(gy - self.start_y).ok()?;
        let lz = usize::try_from(gz - self.start_z).ok()?;
        if ly >= self.size_y || lz >= self.size_z {
            return None;
        }
        let idx = (lx * self.size_z + lz) * self.size_y + ly;
        (idx < self.positions.len()).then_some(idx)
    }

    /// 返回 12 个站点在 `positions` / `levels` 中的**精确下标**（与坐标同序）。
    ///
    /// 下标即 `positions` 的数组位置，可直接用于 `levels[idx]`，
    /// 免去 `get_water_level` 每次重新 `div_euclid` + `checked_index` 反查。
    #[inline]
    fn random_position_indices(&self, gx: i32, gy: i32, gz: i32) -> Option<[usize; 12]> {
        let sy = self.size_y;
        let syz = self.size_y * self.size_z;
        let i00 = self.checked_index(gx, gy - 1, gz)?;
        let i01 = i00 + sy;
        let i10 = i00 + syz;
        let i11 = i10 + sy;
        if i11 + 2 >= self.positions.len() {
            return None;
        }
        Some([
            i11 + 2,
            i10 + 2,
            i01 + 2,
            i00 + 2,
            i11 + 1,
            i10 + 1,
            i01 + 1,
            i00 + 1,
            i11,
            i10,
            i01,
            i00,
        ])
    }

    #[inline(always)]
    fn max_distance(dist_sq_a: i32, dist_sq_b: i32) -> f32 {
        1.0 - ((dist_sq_b - dist_sq_a).abs() as f32) / 25.0
    }

    /// 已持有站点在 `positions` 中的下标时直接复用（跳过坐标反查）。
    fn get_water_level_at<B: BeardifierSampler>(
        &mut self,
        idx: usize,
        sampler: &mut ChunkNoiseSampler<'_, B>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
    ) -> FluidLevel {
        if let Some(cached) = self.levels[idx] {
            return cached;
        }
        let site_pos = self.positions[idx];
        let sampled = self.compute_fluid_level(
            site_pos[0],
            site_pos[1],
            site_pos[2],
            sampler,
            height_estimator,
        );
        self.levels[idx] = Some(sampled);
        sampled
    }

    #[allow(dead_code)]
    fn get_water_level<B: BeardifierSampler>(
        &mut self,
        site_pos: [i32; 3],
        sampler: &mut ChunkNoiseSampler<'_, B>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
    ) -> FluidLevel {
        let gx = site_pos[0].div_euclid(GRID_X);
        let gy = site_pos[1].div_euclid(GRID_Y);
        let gz = site_pos[2].div_euclid(GRID_Z);
        if let Some(idx) = self.checked_index(gx, gy, gz) {
            if let Some(cached) = self.levels[idx] {
                return cached;
            }
            let sampled = self.compute_fluid_level(
                site_pos[0],
                site_pos[1],
                site_pos[2],
                sampler,
                height_estimator,
            );
            self.levels[idx] = Some(sampled);
            sampled
        } else {
            self.compute_fluid_level(
                site_pos[0],
                site_pos[1],
                site_pos[2],
                sampler,
                height_estimator,
            )
        }
    }

    fn compute_fluid_level<B: BeardifierSampler>(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        sampler: &mut ChunkNoiseSampler<'_, B>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
    ) -> FluidLevel {
        let fluid_level = *self
            .fluid_level_sampler
            .get_fluid_level(block_x, block_y, block_z);
        let j = block_y + 12;
        let k = block_y - 12;
        let mut bl = false;
        let mut min_surface_estimate = i32::MAX;

        for &(offset_x, offset_z) in &CHUNK_POS_OFFSETS {
            let x = block_x + (offset_x << 4);
            let z = block_z + (offset_z << 4);
            let n = height_estimator.estimate_height(sampler, x, z);
            let o = n + 8;
            let bl2 = offset_x == 0 && offset_z == 0;
            if bl2 && k > o {
                return fluid_level;
            }
            let bl3 = j > o;
            if bl3 || bl2 {
                let fl = self.fluid_level_sampler.get_fluid_level(x, o, z);
                if fl.block_at(o, self.blocks.air) != self.blocks.air {
                    if bl2 {
                        bl = true;
                    }
                    if bl3 {
                        return *fl;
                    }
                }
            }
            min_surface_estimate = min_surface_estimate.min(n);
        }

        let level_y = self.compute_fluid_block_y(
            block_x,
            block_y,
            block_z,
            fluid_level,
            min_surface_estimate,
            bl,
            sampler,
        );
        let block =
            self.compute_fluid_block_state(block_x, block_y, block_z, fluid_level, level_y, sampler);
        FluidLevel::new(level_y, block)
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_fluid_block_y<B: BeardifierSampler>(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        default_level: FluidLevel,
        surface_height_estimate: i32,
        map_y: bool,
        sampler: &mut ChunkNoiseSampler<'_, B>,
    ) -> i32 {
        let erosion = self
            .erosion_node
            .map(|id| sampler.sample_direct_f32(id, block_x, block_y, block_z))
            .unwrap_or(0.0);
        let depth = self
            .depth_node
            .map(|id| sampler.sample_direct_f32(id, block_x, block_y, block_z))
            .unwrap_or(0.0);
        let is_deep_dark = erosion < -0.225 && depth > 0.9;

        let (d, e) = if is_deep_dark {
            (-1.0f32, -1.0f32)
        } else {
            let top_y = surface_height_estimate + 8 - block_y;
            let f = if map_y {
                clamped_map_f32(top_y as f32, 0.0, 64.0, 1.0, 0.0)
            } else {
                0.0
            };
            let g = self
                .flooded_node
                .map(|id| sampler.sample_direct_f32(id, block_x, block_y, block_z))
                .unwrap_or(0.0)
                .clamp(-1.0, 1.0);
            let h = map_f32(f, 1.0, 0.0, -0.3, 0.8);
            let k = map_f32(f, 1.0, 0.0, -0.8, 0.4);
            (g - k, g - h)
        };

        if e > 0.0 {
            default_level.max_y
        } else if d > 0.0 {
            let x = block_x.div_euclid(16);
            let y = block_y.div_euclid(40);
            let z = block_z.div_euclid(16);
            let local_y = y * 40 + 20;
            let sample = self
                .spread_node
                .map(|id| sampler.sample_direct_f32(id, x, y, z))
                .unwrap_or(0.0)
                * 10.0;
            let stepped = (sample / 3.0).floor() as i32 * 3;
            surface_height_estimate.min(local_y + stepped)
        } else {
            MIN_HEIGHT_CELL
        }
    }

    fn compute_fluid_block_state<B: BeardifierSampler>(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        default_level: FluidLevel,
        level: i32,
        sampler: &mut ChunkNoiseSampler<'_, B>,
    ) -> BlockRuntimeId {
        if level <= -10 && level != MIN_HEIGHT_CELL && default_level.block != self.blocks.lava {
            let x = block_x.div_euclid(64);
            let y = block_y.div_euclid(40);
            let z = block_z.div_euclid(64);
            let sample = self
                .lava_node
                .map(|id| sampler.sample_direct_f32(id, x, y, z))
                .unwrap_or(0.0);
            if sample.abs() > 0.3 {
                return self.blocks.lava;
            }
        }
        default_level.block
    }

    fn calculate_density<B: BeardifierSampler>(
        &self,
        barrier_sample: &mut Option<f32>,
        wx: i32,
        wy: i32,
        wz: i32,
        sampler: &mut ChunkNoiseSampler<'_, B>,
        level_1: FluidLevel,
        level_2: FluidLevel,
    ) -> f32 {
        let air = self.blocks.air;
        let b1 = level_1.block_at(wy, air);
        let b2 = level_2.block_at(wy, air);
        if (b1 == self.blocks.lava && b2 == self.blocks.water)
            || (b1 == self.blocks.water && b2 == self.blocks.lava)
        {
            return 2.0;
        }
        let level_diff = (level_1.max_y - level_2.max_y).abs();
        if level_diff == 0 {
            return 0.0;
        }
        let avg_level = 0.5 * (level_1.max_y + level_2.max_y) as f32;
        let scaled_level = wy as f32 + 0.5 - avg_level;
        let halved_diff = level_diff as f32 / 2.0;
        let o = halved_diff - scaled_level.abs();
        let q = if scaled_level > 0.0 {
            if o > 0.0 {
                o / 1.5
            } else {
                o / 2.5
            }
        } else {
            let p = 3.0 + o;
            if p > 0.0 {
                p / 3.0
            } else {
                p / 10.0
            }
        };
        let r = if (-2.0..=2.0).contains(&q) {
            *barrier_sample.get_or_insert_with(|| {
                self.barrier_node
                    .map(|id| sampler.sample_direct_f32(id, wx, wy, wz))
                    .unwrap_or(0.0)
            })
        } else {
            0.0
        };
        2.0 * (r + q)
    }

    /// 给定低密度体素坐标，返回 `Some(air | water | lava)` 或 `None`（由岩壁阻隔成固体）。
    pub fn compute_substance<B: BeardifierSampler>(
        &mut self,
        sampler: &mut ChunkNoiseSampler<'_, B>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
        wx: i32,
        wy: i32,
        wz: i32,
        density: f32,
    ) -> Option<BlockRuntimeId> {
        if density > 0.0 {
            return None;
        }
        let fluid_level = *self.fluid_level_sampler.get_fluid_level(wx, wy, wz);
        if !self.enabled {
            return Some(fluid_level.block_at(wy, self.blocks.air));
        }
        let skip_above = self.skip_sampling_above_y(sampler, height_estimator);
        if wy > skip_above {
            return Some(fluid_level.block_at(wy, self.blocks.air));
        }
        if fluid_level.block_at(wy, self.blocks.air) == self.blocks.lava {
            return Some(self.blocks.lava);
        }

        let scaled_x = (wx - 5).div_euclid(GRID_X);
        let scaled_y = (wy + 1).div_euclid(GRID_Y);
        let scaled_z = (wz - 5).div_euclid(GRID_Z);
        // 12 站点与 `dx²+dz²` 在同一列、同一站点格内恒定：命中列缓存时逐体素只剩 12 次
        // `dy²` 与比较（原先每体素重做 12 次 div + 数组拷贝 + `dx²+dz²`）。
        let key = AquiferColumnKey {
            wx,
            wz,
            scaled_x,
            scaled_y,
            scaled_z,
        };
        if self.col_key != Some(key) {
            let Some(indices) = self.random_position_indices(scaled_x, scaled_y, scaled_z) else {
                return Some(fluid_level.block_at(wy, self.blocks.air));
            };
            self.col_key = Some(key);
            for (slot, &idx) in indices.iter().enumerate() {
                let p = self.positions[idx];
                self.col_sites[slot] = p;
                self.col_indices[slot] = idx;
                let dx = p[0] - wx;
                let dz = p[2] - wz;
                self.col_dxz2[slot] = dx * dx + dz * dz;
            }
        }

        // 仅需前 3 近站点（第 4 近在原实现中从未被读取），保持严格 `>` 比较语义。
        let mut nearest = [([0i32; 3], i32::MAX, 0usize); 3];
        for slot in 0..12 {
            let p = self.col_sites[slot];
            let dy = p[1] - wy;
            let h = self.col_dxz2[slot] + dy * dy;
            if nearest[2].1 > h {
                nearest[2] = (p, h, self.col_indices[slot]);
                if nearest[1].1 > h {
                    nearest[2] = nearest[1];
                    nearest[1] = (p, h, self.col_indices[slot]);
                }
                if nearest[0].1 > h {
                    nearest[1] = nearest[0];
                    nearest[0] = (p, h, self.col_indices[slot]);
                }
            }
        }

        let fluid_level2 = self.get_water_level_at(nearest[0].2, sampler, height_estimator);
        let block_state = fluid_level2.block_at(wy, self.blocks.air);
        let sim12 = Self::max_distance(nearest[0].1, nearest[1].1);
        if sim12 <= 0.0 {
            return Some(block_state);
        }
        if block_state == self.blocks.water
            && self
                .fluid_level_sampler
                .get_fluid_level(wx, wy - 1, wz)
                .block_at(wy - 1, self.blocks.air)
                == self.blocks.lava
        {
            return Some(block_state);
        }

        let mut barrier_sample = None;
        let fluid_level3 = self.get_water_level_at(nearest[1].2, sampler, height_estimator);
        let barrier12 = sim12
            * self.calculate_density(
                &mut barrier_sample,
                wx,
                wy,
                wz,
                sampler,
                fluid_level2,
                fluid_level3,
            );
        if density + barrier12 > 0.0 {
            return None;
        }

        let fluid_level4 = self.get_water_level_at(nearest[2].2, sampler, height_estimator);
        let sim13 = Self::max_distance(nearest[0].1, nearest[2].1);
        if sim13 > 0.0 {
            let barrier13 = sim12
                * sim13
                * self.calculate_density(
                    &mut barrier_sample,
                    wx,
                    wy,
                    wz,
                    sampler,
                    fluid_level2,
                    fluid_level4,
                );
            if density + barrier13 > 0.0 {
                return None;
            }
        }

        let sim23 = Self::max_distance(nearest[1].1, nearest[2].1);
        if sim23 > 0.0 {
            let barrier23 = sim12
                * sim23
                * self.calculate_density(
                    &mut barrier_sample,
                    wx,
                    wy,
                    wz,
                    sampler,
                    fluid_level3,
                    fluid_level4,
                );
            if density + barrier23 > 0.0 {
                return None;
            }
        }

        Some(block_state)
    }
}

#[inline(always)]
fn clamped_map_f32(value: f32, old_start: f32, old_end: f32, new_start: f32, new_end: f32) -> f32 {
    if value < old_start {
        new_start
    } else if value > old_end {
        new_end
    } else {
        map_f32(value, old_start, old_end, new_start, new_end)
    }
}

#[inline(always)]
fn map_f32(value: f32, old_start: f32, old_end: f32, new_start: f32, new_end: f32) -> f32 {
    let delta = (value - old_start) / (old_end - old_start);
    new_start + delta * (new_end - new_start)
}
