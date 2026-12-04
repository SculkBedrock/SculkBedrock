//! 第一层（`Base`）：单区块纯地形、生物群系、含水层、巨大矿脉、表面规则与洞穴峡谷雕琢。
//!
//! 产出完全不包含结构物与地表树花装饰的不可变 [`BaseSnapshot`]。

pub mod aquifer;
pub mod carver;
pub mod ore_vein;
pub mod surface;

use std::sync::Arc;

use sc_world::chunk::{
    BlockRuntimeId, Chunk, ChunkPosition, PalettedBlockStorage, SUBCHUNK_VOLUME,
};
use sc_world::generation::view::BaseSnapshot;

use crate::biome::{ChunkBiomeCache, CompiledBiomeSource};
use crate::block_map::BuiltinBlockIds;
use crate::config::DimensionKind;
use crate::density::{BeardifierSampler, ChunkNoiseSampler, DensityVolume, ZeroBeardifier};
use crate::noise::SeededNoiseBank;
use crate::pack::loader::CompiledWorldgen;
use crate::pipeline::scratch::{ScratchBuffer, ScratchPool};

pub use aquifer::{NoiseAquiferSampler, SurfaceHeightEstimateSampler};
pub use carver::CarverSystem;
pub use ore_vein::OreVeinSampler;
pub use surface::CompiledSurfaceSystem;

/// Layer 1 基础地形生成器，线程安全，多 Worker 并发无锁共享。
#[derive(Clone, Debug)]
pub struct BaseLayerGenerator {
    pub compiled: CompiledWorldgen,
    pub seed: i64,
    pub blocks: BuiltinBlockIds,
    pub noises: Arc<SeededNoiseBank>,
    pub scratch_pool: Arc<ScratchPool>,
    pub biome_source: CompiledBiomeSource,
    pub ore_vein: OreVeinSampler,
    pub surface: CompiledSurfaceSystem,
    pub carver: CarverSystem,
}

impl BaseLayerGenerator {
    pub fn new(
        compiled: CompiledWorldgen,
        seed: i64,
        noises: Arc<SeededNoiseBank>,
        scratch_pool: Arc<ScratchPool>,
    ) -> Self {
        let blocks = BuiltinBlockIds::resolve_default();
        let settings = compiled.settings();
        let dim = &settings.dimension;
        let plan = compiled.plan();
        let biome_source = compiled.build_biome_source();
        let ore_vein = OreVeinSampler::from_plan(plan, dim.ore_veins_enabled, blocks);
        let surface = CompiledSurfaceSystem::compile(
            settings.surface_rule.as_ref(),
            biome_source.biome_name_list(),
            plan,
            &noises,
            blocks,
            dim.min_y,
            dim.height,
            dim.sea_level,
            dim.ore_veins_enabled,
            dim.dimension == DimensionKind::Overworld,
        );
        let carver = CarverSystem::new(
            seed,
            dim.dimension,
            dim.min_y,
            dim.height,
            dim.sea_level,
            dim.aquifers_enabled,
            biome_source.biome_name_list(),
            blocks,
        );

        Self {
            compiled,
            seed,
            blocks,
            noises,
            scratch_pool,
            biome_source,
            ore_vein,
            surface,
            carver,
        }
    }

    /// 完整执行 Layer 1（群系 Quart + 细胞密度/含水层/矿脉 + SurfaceRule + Carver + Voronoi Biome 写出）。
    pub fn generate_base_chunk(&self, cx: i32, cz: i32) -> (Chunk, [i32; 256]) {
        static ZERO: ZeroBeardifier = ZeroBeardifier;
        self.generate_base_chunk_with_beardifier(cx, cz, &ZERO)
    }

    /// 仅执行到 Noise 阶段（群系 Quart + `final_density` 批量采样 + 含水层），供阶段黄金验证复用。
    pub fn generate_noise_stage_chunk(&self, cx: i32, cz: i32) -> Chunk {
        static ZERO: ZeroBeardifier = ZeroBeardifier;
        self.generate_chunk_pipeline(cx, cz, &ZERO, false, false, false).0
    }

    /// 仅执行到 Surface 阶段（Noise + SurfaceRule，不执行 Carver），供阶段黄金验证复用。
    pub fn generate_surface_stage_chunk(&self, cx: i32, cz: i32) -> Chunk {
        static ZERO: ZeroBeardifier = ZeroBeardifier;
        self.generate_chunk_pipeline(cx, cz, &ZERO, false, true, false).0
    }

    /// 仅执行到 Carver 阶段（Noise + SurfaceRule + Carvers），供阶段黄金验证复用。
    pub fn generate_carvers_stage_chunk(&self, cx: i32, cz: i32) -> Chunk {
        static ZERO: ZeroBeardifier = ZeroBeardifier;
        self.generate_chunk_pipeline(cx, cz, &ZERO, false, true, true).0
    }

    /// 带显式 `BeardifierSampler` 执行 Layer 1（Phase 3 注入结构规划 `Layer 2a` 地形适应盒）。
    pub fn generate_base_chunk_with_beardifier<B: BeardifierSampler>(
        &self,
        cx: i32,
        cz: i32,
        beardifier: &B,
    ) -> (Chunk, [i32; 256]) {
        self.generate_chunk_pipeline(cx, cz, beardifier, true, true, true)
    }

    fn generate_chunk_pipeline<B: BeardifierSampler>(
        &self,
        cx: i32,
        cz: i32,
        beardifier: &B,
        run_ore_vein: bool,
        run_surface: bool,
        run_carver: bool,
    ) -> (Chunk, [i32; 256]) {
        let dim = &self.compiled.settings().dimension;
        let max_y = dim.max_y_inclusive();
        let height = dim.height.max(1) as usize;
        let mut scratch = self.scratch_pool.acquire();
        scratch.prepare_flat_blocks(height, self.blocks.air);
        let mut flat_buf = std::mem::take(&mut scratch.flat_blocks);
        let mut chunk = Chunk::empty(
            ChunkPosition::new(cx, cz),
            dim.dimension.numeric_id(),
            dim.min_y,
            max_y,
        );
        let mut height_map = [dim.min_y; 256];

        {
            let mut grid =
                FlatChunkGrid::new(cx, cz, dim.min_y, height, self.blocks.air, &mut flat_buf);
            let default_stone = match dim.dimension {
                DimensionKind::Nether => self.blocks.netherrack,
                DimensionKind::End => self.blocks.end_stone,
                DimensionKind::Overworld => self.blocks.stone,
            };
            let default_fluid = match dim.dimension {
                DimensionKind::Nether => self.blocks.lava,
                DimensionKind::End => self.blocks.air,
                DimensionKind::Overworld => self.blocks.water,
            };

            let (biome_cache, mut height_estimator, mut aquifer) = self.generate_noise_stage_inner(
                cx,
                cz,
                beardifier,
                default_stone,
                default_fluid,
                &mut scratch,
                &mut grid,
            );

            if run_surface {
                self.generate_surface_stage_inner(
                    cx,
                    cz,
                    run_ore_vein,
                    default_stone,
                    default_fluid,
                    &biome_cache,
                    &mut height_estimator,
                    &mut scratch,
                    &mut grid,
                );
            }

            if run_carver {
                let mut carver_sampler =
                    ChunkNoiseSampler::new(self.compiled.plan(), &self.noises, &mut scratch);
                self.carver.carve_chunk(
                    &mut grid,
                    &self.biome_source,
                    &biome_cache,
                    &mut carver_sampler,
                    &mut height_estimator,
                    &mut aquifer,
                    &self.surface,
                    default_fluid,
                );
            }

            pack_flat_blocks_to_chunk(&grid, &mut chunk, &mut scratch.pack_indices);
            if run_surface || run_carver {
                biome_cache.write_to_chunk(&mut chunk);
            }
            for col in 0..256usize {
                let t = grid.top_y[col];
                if t > dim.min_y {
                    height_map[col] = t - 1;
                }
            }
        }

        scratch.flat_blocks = flat_buf;
        (chunk, height_map)
    }

    fn generate_noise_stage_inner<B: BeardifierSampler>(
        &self,
        cx: i32,
        cz: i32,
        beardifier: &B,
        default_stone: BlockRuntimeId,
        default_fluid: BlockRuntimeId,
        scratch: &mut ScratchBuffer,
        grid: &mut FlatChunkGrid<'_>,
    ) -> (
        ChunkBiomeCache,
        SurfaceHeightEstimateSampler,
        NoiseAquiferSampler,
    ) {
        let dim = &self.compiled.settings().dimension;
        let plan = self.compiled.plan();

        // 1. 采样 4x4x4 Quart 生物群系网格（含 ±1 边缘以支持 Voronoi 缩放）
        let biome_cache = ChunkBiomeCache::generate(
            &self.biome_source,
            self.seed,
            plan,
            &self.noises,
            scratch,
            cx,
            cz,
            dim.min_y,
            dim.height,
        );

        // 2. 初始化本区块含水层站点与粗地表高度估计缓存（惰性计算站点液位）
        let mut aquifer = NoiseAquiferSampler::prepare_for_chunk(
            plan,
            &self.noises.aquifer_positional,
            cx,
            cz,
            dim.min_y,
            dim.height,
            dim.sea_level,
            dim.aquifers_enabled,
            default_fluid,
            self.blocks,
        );
        let mut height_estimator = SurfaceHeightEstimateSampler::new(plan, dim.min_y);
        height_estimator.reset_for_chunk(cx, cz);

        // 3. `sample_volume` 批量计算 `final_density` + 含水层填充岩土/水体/熔岩
        if let Some(final_id) = plan.slot("final_density") {
            let height = dim.height.max(1) as usize;
            let chunk_vol =
                DensityVolume::with_block_step(16, height, 16, cx * 16, dim.min_y, cz * 16);
            let mut density_buf = scratch.take_volume_buffer(chunk_vol.size());
            {
                let mut sampler = ChunkNoiseSampler::with_beardifier(
                    plan,
                    &self.noises,
                    scratch,
                    beardifier,
                );
                sampler.sample_volume(
                    final_id,
                    &mut density_buf,
                    &chunk_vol,
                    dim.cell_size_xz,
                    dim.cell_size_y,
                );
            }

            let mut aq_sampler = ChunkNoiseSampler::new(plan, &self.noises, scratch);
            // 原版 `AquiferSampler.skipSamplingAboveY`：阈值以上的低密度体素只可能是海平面水或空气。
            // 把阈值求值提到逐体素循环外（同一区块内结果恒定），逐体素只做一次整数比较。
            let aquifer_skip_above = if aquifer.is_enabled() {
                aquifer.skip_sampling_above_y(&mut aq_sampler, &mut height_estimator)
            } else {
                i32::MIN
            };
            let base_x = cx * 16;
            let base_z = cz * 16;
            for lz in 0..16usize {
                let wz = base_z + lz as i32;
                for lx in 0..16usize {
                    let wx = base_x + lx as i32;
                    let col_base = (lz * 16 + lx) * height;
                    for ly in (0..height).rev() {
                        let wy = dim.min_y + ly as i32;
                        let density = density_buf[col_base + ly];
                        if density > 0.0 {
                            grid.set(lx as u8, wy, lz as u8, default_stone);
                        } else if wy > aquifer_skip_above {
                            // 与 `compute_substance` 的 `wy > skip_above` 分支逐位等价：
                            // 该高度上 `get_fluid_level` 恒为顶层流体，`block_at` 仅在 `wy < sea_level` 时返回水。
                            if wy < dim.sea_level {
                                grid.set(lx as u8, wy, lz as u8, default_fluid);
                            }
                        } else if let Some(blk) = aquifer.compute_substance(
                            &mut aq_sampler,
                            &mut height_estimator,
                            wx,
                            wy,
                            wz,
                            density,
                        ) {
                            if blk != self.blocks.air {
                                grid.set(lx as u8, wy, lz as u8, blk);
                            }
                        } else {
                            grid.set(lx as u8, wy, lz as u8, default_stone);
                        }
                    }
                }
            }

            scratch.return_volume_buffer(density_buf);
        }

        (biome_cache, height_estimator, aquifer)
    }

    #[allow(clippy::too_many_arguments)]
    fn generate_surface_stage_inner(
        &self,
        cx: i32,
        cz: i32,
        apply_extra_ore_vein: bool,
        default_stone: BlockRuntimeId,
        default_fluid: BlockRuntimeId,
        biome_cache: &ChunkBiomeCache,
        height_estimator: &mut SurfaceHeightEstimateSampler,
        scratch: &mut ScratchBuffer,
        grid: &mut FlatChunkGrid<'_>,
    ) {
        let dim = &self.compiled.settings().dimension;
        let max_y = dim.max_y_inclusive();
        let plan = self.compiled.plan();

        if apply_extra_ore_vein && dim.ore_veins_enabled && plan.slot("vein_toggle").is_some() {
            let mut vein_sampler = ChunkNoiseSampler::new(plan, &self.noises, scratch);
            for lx in 0..16u8 {
                let wx = cx * 16 + i32::from(lx);
                for lz in 0..16u8 {
                    let wz = cz * 16 + i32::from(lz);
                    for wy in (dim.min_y + 1)..=(50.min(max_y)) {
                        if grid.get(lx, wy, lz) == default_stone {
                            if let Some(ore) = self.ore_vein.sample(&mut vein_sampler, wx, wy, wz) {
                                grid.set(lx, wy, lz, ore);
                            }
                        }
                    }
                }
            }
        }

        {
            let mut surf_sampler = ChunkNoiseSampler::new(plan, &self.noises, scratch);
            self.surface.build_surface(
                grid,
                biome_cache,
                &mut surf_sampler,
                height_estimator,
                default_stone,
                default_fluid,
            );
        }
    }

    /// 构筑供 Layer 2 与 Layer 3 消费的不可变 [`BaseSnapshot`]。
    pub fn generate_snapshot(
        &self,
        world_instance_id: u64,
        generator_fingerprint: u64,
        cx: i32,
        cz: i32,
    ) -> Arc<BaseSnapshot> {
        let dim = &self.compiled.settings().dimension;
        let (chunk, height_map) = self.generate_base_chunk(cx, cz);
        Arc::new(BaseSnapshot::new(
            dim.dimension.numeric_id(),
            ChunkPosition::new(cx, cz),
            world_instance_id,
            generator_fingerprint,
            dim.min_y,
            dim.max_y_inclusive(),
            Arc::new(chunk),
            height_map,
        ))
    }

    /// 按世界坐标查询对应 Quart 的 Java 生物群系名称（用于 Beardifier / 出生点等快速过滤）。
    pub fn biome_name_at(&self, wx: i32, wy: i32, wz: i32) -> Option<&str> {
        self.biome_dense_at(wx, wy, wz)
            .and_then(|dense| self.biome_name_of(dense))
    }

    /// 按世界坐标查询对应 Quart 的生物群系稠密索引（避免 `String` 分配与全局暂存池争用）。
    ///
    /// 使用线程本地暂存缓冲区：该查询在 Beardifier 群系过滤与结构起源判定中被高频调用，
    /// 走共享 `ScratchPool` 会在多 Worker 下形成全局互斥热点。
    pub fn biome_dense_at(&self, wx: i32, wy: i32, wz: i32) -> Option<u16> {
        thread_local! {
            static BIOME_SCRATCH: std::cell::RefCell<Option<Box<ScratchBuffer>>> =
                const { std::cell::RefCell::new(None) };
        }
        BIOME_SCRATCH.with(|cell| {
            let mut slot = cell.borrow_mut();
            let plan = self.compiled.plan();
            let buf = slot.get_or_insert_with(|| Box::new(ScratchBuffer::for_plan(plan)));
            buf.reset_chunk_caches();
            let mut sampler = ChunkNoiseSampler::new(plan, &self.noises, buf);
            let mut hint = None;
            let resolved =
                self.biome_source
                    .sample_quart(&mut sampler, wx >> 2, wy >> 2, wz >> 2, &mut hint);
            Some(resolved.dense_idx)
        })
    }

    /// 稠密索引 → Java 生物群系名称。
    #[inline]
    pub fn biome_name_of(&self, dense_idx: u16) -> Option<&str> {
        self.biome_source
            .biome_name_list()
            .get(usize::from(dense_idx))
            .map(String::as_str)
    }
}

/// 暂存 Layer 1 生成期间整列方块（列连续 XZY：`col = (lx << 4) | lz`，索引 `col * height + ly`）与每列最高非空气 Y（exclusive）。
pub struct FlatChunkGrid<'a> {
    pub cx: i32,
    pub cz: i32,
    pub min_y: i32,
    pub height: usize,
    pub air: BlockRuntimeId,
    pub blocks: &'a mut [BlockRuntimeId],
    /// 每列最高非空气 `wy + 1`（全空气列为 `min_y`），与 `chunk.highest_block_at(lx, lz, air).map_or(min_y, |y| y + 1)` 一致。
    pub top_y: [i32; 256],
}

impl<'a> FlatChunkGrid<'a> {
    #[inline]
    pub fn new(
        cx: i32,
        cz: i32,
        min_y: i32,
        height: usize,
        air: BlockRuntimeId,
        blocks: &'a mut [BlockRuntimeId],
    ) -> Self {
        Self {
            cx,
            cz,
            min_y,
            height,
            air,
            blocks,
            top_y: [min_y; 256],
        }
    }

    #[inline(always)]
    pub fn get(&self, lx: u8, wy: i32, lz: u8) -> BlockRuntimeId {
        let ly = wy - self.min_y;
        if ly < 0 || (ly as usize) >= self.height || lx >= 16 || lz >= 16 {
            return self.air;
        }
        let col = ((lx as usize) << 4) | (lz as usize);
        self.blocks[col * self.height + (ly as usize)]
    }

    #[inline(always)]
    pub fn set(&mut self, lx: u8, wy: i32, lz: u8, value: BlockRuntimeId) {
        let ly = wy - self.min_y;
        if ly < 0 || (ly as usize) >= self.height || lx >= 16 || lz >= 16 {
            return;
        }
        let col = ((lx as usize) << 4) | (lz as usize);
        let base = col * self.height;
        self.blocks[base + (ly as usize)] = value;
        if value != self.air {
            let next_y = wy + 1;
            if next_y > self.top_y[col] {
                self.top_y[col] = next_y;
            }
        } else if wy + 1 == self.top_y[col] {
            let mut top = self.min_y;
            let mut scan_ly = ly as usize;
            while scan_ly > 0 {
                scan_ly -= 1;
                if self.blocks[base + scan_ly] != self.air {
                    top = self.min_y + (scan_ly as i32) + 1;
                    break;
                }
            }
            self.top_y[col] = top;
        }
    }

    #[inline(always)]
    pub fn highest_exclusive(&self, lx: u8, lz: u8) -> i32 {
        if lx >= 16 || lz >= 16 {
            return self.min_y;
        }
        self.top_y[((lx as usize) << 4) | (lz as usize)]
    }
}

/// 将 Layer 1 的列连续 `FlatChunkGrid` 一次性按 SubChunk 调色板/位打包进 `Chunk`（全空气段直接跳过）。
fn pack_flat_blocks_to_chunk(
    grid: &FlatChunkGrid<'_>,
    chunk: &mut Chunk,
    scratch_indices: &mut Vec<u16>,
) {
    let max_top_y = grid.top_y.iter().copied().max().unwrap_or(grid.min_y);
    if max_top_y <= grid.min_y {
        return;
    }
    scratch_indices.resize(SUBCHUNK_VOLUME, 0);
    let mut palette: Vec<BlockRuntimeId> = Vec::with_capacity(16);

    for (sec_idx, subchunk) in chunk.subchunks.iter_mut().enumerate() {
        let y_offset = sec_idx * 16;
        if y_offset >= grid.height {
            break;
        }
        let sec_min_y = grid.min_y + (y_offset as i32);
        if sec_min_y >= max_top_y {
            break;
        }
        let sec_len = (grid.height - y_offset).min(16);

        palette.clear();
        let first_blk = grid.blocks[y_offset];
        palette.push(first_blk);
        let mut last_id = first_blk;
        let mut last_idx = 0u16;

        for col in 0..256usize {
            let src_start = col * grid.height + y_offset;
            let src = &grid.blocks[src_start..src_start + sec_len];
            let dst_start = col * 16;
            let dst = &mut scratch_indices[dst_start..dst_start + sec_len];
            for (d, &blk) in dst.iter_mut().zip(src.iter()) {
                if blk == last_id {
                    *d = last_idx;
                } else {
                    let idx = if let Some(pos) = palette.iter().position(|&p| p == blk) {
                        pos as u16
                    } else {
                        let pos = palette.len() as u16;
                        palette.push(blk);
                        pos
                    };
                    last_id = blk;
                    last_idx = idx;
                    *d = idx;
                }
            }
            if sec_len < 16 {
                let air_idx = if grid.air == last_id {
                    last_idx
                } else if let Some(pos) = palette.iter().position(|&p| p == grid.air) {
                    pos as u16
                } else {
                    let pos = palette.len() as u16;
                    palette.push(grid.air);
                    pos
                };
                scratch_indices[dst_start + sec_len..dst_start + 16].fill(air_idx);
            }
        }

        if palette.len() == 1 {
            if palette[0] != grid.air {
                subchunk.layers.clear();
                subchunk.layers.push(PalettedBlockStorage::single(palette[0]));
            }
        } else {
            let storage = PalettedBlockStorage::from_indices(
                palette.clone(),
                &scratch_indices[..SUBCHUNK_VOLUME],
            );
            subchunk.layers.clear();
            subchunk.layers.push(storage);
        }
    }
}
