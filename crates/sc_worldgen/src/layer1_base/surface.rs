//! PumpkinMC / Mojang 对齐的表面材质规则系统
//! (`MaterialRuleContext` / `SurfaceTerrainBuilder` / 批量 `OreVein` 上下文)。

use sc_world::chunk::BlockRuntimeId;

use crate::biome::rtree::ResolvedBiome;
use crate::biome::{ChunkBiomeCache, VoronoiCornerCache};
use crate::block_map::{BuiltinBlockIds, BlockRegistryMap};
use crate::density::compiler::DensityOp;
use crate::density::{ChunkNoiseSampler, DensityPlan, DensityVolume, NodeId};
use crate::noise::simplex::compute_biome_temperature;
use crate::noise::{NoiseId, SeededNoiseBank};
use crate::random::{LegacyPositionalRandomFactory, LegacyRandom, PositionalFactory, RngSource};
use crate::schema::java_to_bedrock_map::{bedrock_biome_to_java, java_biome_to_bedrock};
use crate::schema::legacy_pack_adapter::canonical_resource_id;
use crate::schema::surface_rule::{CaveSurface, SurfaceConditionSpec, SurfaceRuleNode};

use super::aquifer::SurfaceHeightEstimateSampler;
use super::FlatChunkGrid;

const BANDS_LEN: usize = 192;

#[derive(Clone, Debug)]
pub struct OreVeinSpec {
    pub slot: usize,
    pub density: Option<NodeId>,
    pub min_y: i32,
    pub max_y: i32,
}

/// 预编译后的表面条件（全部引用转为整数 ID 与 256-bit 掩码，热路径零分配）。
#[derive(Clone, Debug)]
pub enum CompiledCondition {
    BiomeMask {
        dense_ids: Vec<u16>,
        bitset: [u64; 4],
    },
    StoneDepth {
        offset: i32,
        add_surface_depth: bool,
        secondary_depth_range: i32,
        surface_type: CaveSurface,
    },
    Water {
        offset: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    YAbove {
        anchor_y: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    NoiseThreshold {
        noise: Option<NoiseId>,
        min: f64,
        max: f64,
        is_3d: bool,
    },
    VerticalGradient {
        positional: PositionalFactory,
        true_at_and_below: i32,
        false_at_and_above: i32,
    },
    Steep,
    Hole,
    AbovePreliminarySurface,
    Temperature,
    Not(Box<CompiledCondition>),
    AlwaysFalse,
}

/// 预编译后的表面规则节点。
#[derive(Clone, Debug)]
pub enum CompiledRule {
    Sequence(Vec<CompiledRule>),
    Condition {
        cond: CompiledCondition,
        then_run: Box<CompiledRule>,
    },
    Block(BlockRuntimeId),
    Bandlands,
    OreVein {
        vein_slot: usize,
        min_y: i32,
        max_y: i32,
        filler_block: BlockRuntimeId,
        filler_gap: Option<NodeId>,
        ore_block: BlockRuntimeId,
        raw_ore_block: BlockRuntimeId,
        raw_ore_chance: f32,
        richness: Option<NodeId>,
    },
}

/// 每个种子实例化一次的不可变表面系统（持有陶瓦条带、风蚀恶地/冰山地形器、预编译规则与噪声绑定）。
#[derive(Clone, Debug)]
pub struct CompiledSurfaceSystem {
    pub blocks: BuiltinBlockIds,
    pub root_rule: Option<CompiledRule>,
    pub ore_vein_specs: Vec<OreVeinSpec>,
    pub ore_veins_enabled: bool,
    pub surface_noise: Option<NoiseId>,
    pub surface_secondary_noise: Option<NoiseId>,
    pub clay_bands_offset_noise: Option<NoiseId>,
    pub badlands_pillar_noise: Option<NoiseId>,
    pub badlands_surface_noise: Option<NoiseId>,
    pub badlands_pillar_roof_noise: Option<NoiseId>,
    pub iceberg_pillar_noise: Option<NoiseId>,
    pub iceberg_pillar_roof_noise: Option<NoiseId>,
    pub iceberg_surface_noise: Option<NoiseId>,
    pub clay_bands: [BlockRuntimeId; BANDS_LEN],
    pub prelim_surface_node: Option<NodeId>,
    pub biome_names: Vec<String>,
    pub eroded_badlands_idx: Option<u16>,
    pub frozen_ocean_idx: Option<u16>,
    pub deep_frozen_ocean_idx: Option<u16>,
    pub legacy_factory: Option<LegacyPositionalRandomFactory>,
    pub min_y: i32,
    pub height: i32,
    pub max_y: i32,
    pub sea_level: i32,
    pub legacy_random_source: bool,
    pub is_overworld: bool,
}

impl CompiledSurfaceSystem {
    #[allow(clippy::too_many_arguments)]
    pub fn compile(
        rule: Option<&SurfaceRuleNode>,
        biome_names: &[String],
        plan: &DensityPlan,
        bank: &SeededNoiseBank,
        blocks: BuiltinBlockIds,
        min_y: i32,
        height: i32,
        sea_level: i32,
        ore_veins_enabled: bool,
        is_overworld: bool,
    ) -> Self {
        let mut block_map = BlockRegistryMap::new();
        let clay_bands = generate_clay_bands(&bank.surface_positional, &mut block_map);
        let mut ore_vein_specs = Vec::new();
        let root_rule = rule.map(|r| {
            compile_rule_node(
                r,
                biome_names,
                plan,
                bank,
                &mut block_map,
                &mut ore_vein_specs,
                min_y,
                height,
            )
        });
        let find_biome_idx = |target: &str| -> Option<u16> {
            let target_bed = java_biome_to_bedrock(target);
            biome_names
                .iter()
                .position(|n| {
                    let c = canonical_resource_id(n);
                    c == target || java_biome_to_bedrock(&c) == target_bed
                })
                .map(|i| i as u16)
        };
        let legacy_factory = if bank.legacy_random_source {
            let mut root = LegacyRandom::new(bank.seed);
            Some(LegacyPositionalRandomFactory::new(root.next_i64()))
        } else {
            None
        };

        Self {
            blocks,
            root_rule,
            ore_vein_specs,
            ore_veins_enabled,
            surface_noise: bank.id_of("minecraft:surface"),
            surface_secondary_noise: bank.id_of("minecraft:surface_secondary"),
            clay_bands_offset_noise: bank.id_of("minecraft:clay_bands_offset"),
            badlands_pillar_noise: bank.id_of("minecraft:badlands_pillar"),
            badlands_surface_noise: bank.id_of("minecraft:badlands_surface"),
            badlands_pillar_roof_noise: bank.id_of("minecraft:badlands_pillar_roof"),
            iceberg_pillar_noise: bank.id_of("minecraft:iceberg_pillar"),
            iceberg_pillar_roof_noise: bank.id_of("minecraft:iceberg_pillar_roof"),
            iceberg_surface_noise: bank.id_of("minecraft:iceberg_surface"),
            clay_bands,
            prelim_surface_node: plan
                .slot("aquifer_surface_level")
                .or_else(|| plan.slot("preliminary_surface_level"))
                .or_else(|| plan.slot("initial_density_without_jaggedness")),
            biome_names: biome_names.to_vec(),
            eroded_badlands_idx: find_biome_idx("minecraft:eroded_badlands"),
            frozen_ocean_idx: find_biome_idx("minecraft:frozen_ocean"),
            deep_frozen_ocean_idx: find_biome_idx("minecraft:deep_frozen_ocean"),
            legacy_factory,
            min_y,
            height,
            max_y: min_y + height - 1,
            sea_level,
            legacy_random_source: bank.legacy_random_source,
            is_overworld,
        }
    }

    /// 对整块区块应用地表材质规则与恶地石柱/冻洋冰山/基岩/深板岩/表土。
    pub fn build_surface(
        &self,
        grid: &mut FlatChunkGrid<'_>,
        biomes: &ChunkBiomeCache,
        sampler: &mut ChunkNoiseSampler<'_>,
        height_estimator: &mut SurfaceHeightEstimateSampler,
        default_stone: BlockRuntimeId,
        default_fluid: BlockRuntimeId,
    ) {
        let Some(root_rule) = &self.root_rule else {
            return;
        };

        let cx = grid.cx;
        let cz = grid.cz;
        let base_bx = cx * 16;
        let base_bz = cz * 16;

        // 1. 扫描本区块 Quart 群系集合：构建 256-bit 存在位图 + 判定是否整块为单一群系（避免无效 Voronoi 查表）
        let (biome_present, single_biome) = scan_chunk_biomes(biomes);
        // 1b. 按本区块实际出现的群系位图对规则树做一次常量折叠剪枝：
        //     把 100+ 节点的全维度规则树剪枝为仅含本区块 1~3 个群系的相关分支（约 6~10 节点）。
        let Some(pruned_rule) = prune_rule_for_chunk(root_rule, &biome_present, self.ore_veins_enabled) else {
            return;
        };
        let active_rule = &pruned_rule;
        let has_biome_idx = |opt: Option<u16>| -> bool {
            opt.is_some_and(|i| {
                let ui = i as usize;
                ui < 256 && (biome_present[ui >> 6] & (1u64 << (ui & 63))) != 0
            })
        };
        let has_eroded_badlands = has_biome_idx(self.eroded_badlands_idx);
        let has_frozen_ocean =
            has_biome_idx(self.frozen_ocean_idx) || has_biome_idx(self.deep_frozen_ocean_idx);
        let check_column_biome = has_eroded_badlands || has_frozen_ocean;

        // 2. 预计算矿脉 3D `DensityVolume`（仅在 Overworld 且开启 `ore_veins_enabled` 时按矿脉 Y 区间采样）
        let mut vein_bufs: Vec<(i32, i32, Vec<f32>)> = Vec::with_capacity(self.ore_vein_specs.len());
        if self.ore_veins_enabled && !self.ore_vein_specs.is_empty() {
            for spec in &self.ore_vein_specs {
                let y0 = spec.min_y.max(self.min_y);
                let y1 = spec.max_y.min(self.max_y + 1);
                if y0 < y1 {
                    if let Some(node_id) = spec.density {
                        let vol = DensityVolume::with_block_step(
                            16,
                            (y1 - y0) as usize,
                            16,
                            base_bx,
                            y0,
                            base_bz,
                        );
                        let mut buf = sampler.scratch.take_volume_buffer(vol.size());
                        sampler.sample_volume(node_id, &mut buf, &vol, 4, 8);
                        vein_bufs.push((y0, y1, buf));
                    } else {
                        vein_bufs.push((y0, y0, Vec::new()));
                    }
                } else {
                    vein_bufs.push((y0, y0, Vec::new()));
                }
            }
        }

        // 3. 预计算 Chunk 四角粗表面高度（所有 256 列共享，用于 AbovePreliminarySurface）
        let corner_est = estimate_corner_heights(sampler, height_estimator, base_bx, base_bz);
        let mut voronoi_cache = VoronoiCornerCache::new();

        // 4. 逐列执行：Badlands 石柱 -> top_block 更新 -> 自顶向下 SurfaceRule 替换 -> FrozenOcean 冰山
        for lx in 0..16u8 {
            let wx = base_bx + i32::from(lx);
            for lz in 0..16u8 {
                let wz = base_bz + i32::from(lz);
                let mut top_block = grid.highest_exclusive(lx, lz);

                let biome_y = if self.legacy_random_source {
                    0
                } else {
                    top_block
                };
                let col_biome_idx = if check_column_biome {
                    let rb = single_biome
                        .unwrap_or_else(|| biomes.biome_at_block_cached(&mut voronoi_cache, lx, biome_y, lz));
                    if self.eroded_badlands_idx == Some(rb.dense_idx) {
                        self.place_badlands_pillar(
                            grid,
                            sampler.noises,
                            lx,
                            lz,
                            wx,
                            wz,
                            top_block,
                            default_stone,
                        );
                        top_block = grid.highest_exclusive(lx, lz);
                    }
                    Some(rb.dense_idx)
                } else {
                    None
                };

                let run_depth = self.compute_run_depth(sampler.noises, wx, wz);
                let surface_min_y = compute_surface_min_y(&corner_est, lx, lz, run_depth);

                let mut stone_depth_above = 0i32;
                let mut min_solid_y = i32::MAX;
                let mut fluid_height = i32::MIN;
                let loop_start_y = top_block.min(self.max_y);
                {
                    // 每列只构造一次求值上下文，逐方块仅更新位置/深度字段：
                    // 逐方块重建 20+ 字段结构体在整列 130+ 个实心方块上会累积成热点。
                    let mut ctx = ColumnEvalCtx {
                        system: self,
                        biomes,
                        voronoi_cache: &mut voronoi_cache,
                        single_biome,
                        biome_present: &biome_present,
                        sampler,
                        vein_bufs: &vein_bufs,
                        lx,
                        lz,
                        wx,
                        wz,
                        wy: self.min_y,
                        run_depth,
                        stone_depth_above: 0,
                        stone_depth_below: 0,
                        fluid_height: i32::MIN,
                        surface_min_y,
                        secondary_depth_cache: None,
                        steep_cache: None,
                        noise_2d_cache: [(NoiseId(0), 0.0); 8],
                        noise_2d_len: 0,
                        cached_biome: None,
                    };
                    for wy in (self.min_y..=loop_start_y).rev() {
                        let blk = grid.get(lx, wy, lz);
                        if blk == self.blocks.air {
                            stone_depth_above = 0;
                            fluid_height = i32::MIN;
                            continue;
                        }
                        if blk == self.blocks.water
                            || blk == self.blocks.lava
                            || (default_fluid == self.blocks.water
                                || default_fluid == self.blocks.lava)
                                && blk == default_fluid
                        {
                            if fluid_height == i32::MIN {
                                fluid_height = wy + 1;
                            }
                            continue;
                        }

                        if min_solid_y >= wy {
                            let shift = self.min_y << 4;
                            min_solid_y = shift;
                            for search_y in ((self.min_y - 1)..wy).rev() {
                                if search_y < self.min_y {
                                    min_solid_y = search_y + 1;
                                    break;
                                }
                                let sb = grid.get(lx, search_y, lz);
                                if sb == self.blocks.air
                                    || sb == self.blocks.water
                                    || sb == self.blocks.lava
                                {
                                    min_solid_y = search_y + 1;
                                    break;
                                }
                            }
                        }

                        stone_depth_above += 1;
                        ctx.wy = wy;
                        ctx.stone_depth_above = stone_depth_above;
                        ctx.stone_depth_below = wy - min_solid_y + 1;
                        ctx.fluid_height = fluid_height;
                        // 只有群系依赖 `wy`（Voronoi 放大含垂直抖动），必须逐方块失效；
                        // `secondary_depth`（采样 `(wx, 0, wz)`）、`is_steep`（只读相邻列
                        // `highest_exclusive`，而本列写入全是固→固替换、不改变列顶）、
                        // `noise_2d`（同样采样 `(wx, 0, wz)`）三者整列恒定，按列复用。
                        ctx.cached_biome = None;

                        if let Some(new_blk) = eval_rule(active_rule, &mut ctx, grid) {
                            grid.set(lx, wy, lz, new_blk);
                        }
                    }
                }

                if let Some(bi) = col_biome_idx {
                    let is_frozen = self.frozen_ocean_idx == Some(bi)
                        || self.deep_frozen_ocean_idx == Some(bi);
                    if is_frozen {
                        let biome_name = &self.biome_names[bi as usize];
                        self.place_iceberg(
                            grid,
                            sampler.noises,
                            biome_name,
                            lx,
                            lz,
                            wx,
                            wz,
                            surface_min_y,
                            top_block,
                        );
                    }
                }
            }
        }

        for (_, _, buf) in vein_bufs {
            if !buf.is_empty() {
                sampler.scratch.return_volume_buffer(buf);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_badlands_pillar(
        &self,
        grid: &mut FlatChunkGrid<'_>,
        noises: &SeededNoiseBank,
        lx: u8,
        lz: u8,
        wx: i32,
        wz: i32,
        surface_y: i32,
        default_stone: BlockRuntimeId,
    ) {
        let surface_noise = self
            .badlands_surface_noise
            .map(|nid| {
                (f64::from(noises.sample_double_perlin_f32(nid, f64::from(wx), 0.0, f64::from(wz)))
                    * 8.25)
                    .abs()
            })
            .unwrap_or(0.0);
        let pillar_noise = self
            .badlands_pillar_noise
            .map(|nid| {
                f64::from(noises.sample_double_perlin_f32(
                    nid,
                    f64::from(wx) * 0.2,
                    0.0,
                    f64::from(wz) * 0.2,
                )) * 15.0
            })
            .unwrap_or(0.0);
        let threshold = surface_noise.min(pillar_noise);
        if threshold <= 0.0 {
            return;
        }
        let pillar_roof_noise = self
            .badlands_pillar_roof_noise
            .map(|nid| {
                (f64::from(noises.sample_double_perlin_f32(
                    nid,
                    f64::from(wx) * 0.75,
                    0.0,
                    f64::from(wz) * 0.75,
                )) * 1.5)
                    .abs()
            })
            .unwrap_or(0.0);
        let scaled_threshold = threshold * threshold * 2.5;
        let transformed_roof = (pillar_roof_noise * 50.0).ceil() + 24.0;
        let elevation = 64.0 + scaled_threshold.min(transformed_roof);
        let elevation_y = elevation.floor() as i32;
        if surface_y <= elevation_y {
            let max_scan = elevation_y.min(self.max_y);
            for wy in (self.min_y..=max_scan).rev() {
                let blk = grid.get(lx, wy, lz);
                if blk == default_stone {
                    break;
                }
                if blk == self.blocks.water {
                    return;
                }
            }
            for wy in (self.min_y..=max_scan).rev() {
                let blk = grid.get(lx, wy, lz);
                if blk != self.blocks.air {
                    break;
                }
                grid.set(lx, wy, lz, default_stone);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_iceberg(
        &self,
        grid: &mut FlatChunkGrid<'_>,
        noises: &SeededNoiseBank,
        biome_name: &str,
        lx: u8,
        lz: u8,
        wx: i32,
        wz: i32,
        estimated_surface_y: i32,
        current_top_y: i32,
    ) {
        let iceberg_surface_noise = self
            .iceberg_surface_noise
            .map(|nid| {
                (f64::from(noises.sample_double_perlin_f32(nid, f64::from(wx), 0.0, f64::from(wz)))
                    * 8.25)
                    .abs()
            })
            .unwrap_or(0.0);
        let iceberg_pillar_noise = self
            .iceberg_pillar_noise
            .map(|nid| {
                f64::from(noises.sample_double_perlin_f32(
                    nid,
                    f64::from(wx) * 1.28,
                    0.0,
                    f64::from(wz) * 1.28,
                )) * 15.0
            })
            .unwrap_or(0.0);
        let threshold = iceberg_surface_noise.min(iceberg_pillar_noise);
        if threshold <= 1.8 {
            return;
        }
        let iceberg_pillar_roof_noise = self
            .iceberg_pillar_roof_noise
            .map(|nid| {
                (f64::from(noises.sample_double_perlin_f32(
                    nid,
                    f64::from(wx) * 1.17,
                    0.0,
                    f64::from(wz) * 1.17,
                )) * 1.5)
                    .abs()
            })
            .unwrap_or(0.0);
        let scaled_threshold = threshold * threshold * 1.2;
        let scaled_roof_noise = (iceberg_pillar_roof_noise * 40.0).ceil() + 14.0;
        let mut block_threshold = scaled_threshold.min(scaled_roof_noise);
        let temperature =
            compute_biome_temperature(biome_name, f64::from(wx), self.sea_level, f64::from(wz), self.sea_level);
        if temperature > 0.1f32 {
            block_threshold -= 2.0;
        }
        let (top_block, bottom_block) = if block_threshold > 2.0 {
            let value = self.sea_level as f32 - block_threshold as f32 - 7.0;
            (block_threshold as i32 + self.sea_level, value as i32)
        } else {
            (0, 0)
        };
        let mut rand = noises.surface_positional.at(wx, 0, wz);
        let snow_block_count = 2 + rand.next_i32_bound(4);
        let snow_bottom = self.sea_level + 18 + rand.next_i32_bound(10);
        let mut snow_blocks = 0;

        let top_y = current_top_y.max(top_block + 1).min(self.max_y);
        let start_y = estimated_surface_y.max(self.min_y);
        for wy in (start_y..=top_y).rev() {
            let blk = grid.get(lx, wy, lz);
            if (blk == self.blocks.air && wy < top_block && rand.next_f64() > 0.01)
                || (blk == self.blocks.water
                    && wy > bottom_block
                    && wy < self.sea_level
                    && bottom_block != 0
                    && rand.next_f64() > 0.15)
            {
                if snow_blocks <= snow_block_count && wy > snow_bottom {
                    grid.set(lx, wy, lz, self.blocks.snow_block);
                    snow_blocks += 1;
                } else {
                    grid.set(lx, wy, lz, self.blocks.packed_ice);
                }
            }
        }
    }

    #[inline]
    pub fn compute_run_depth(&self, noises: &SeededNoiseBank, wx: i32, wz: i32) -> i32 {
        let surface_noise = self
            .surface_noise
            .map(|nid| noises.sample_double_perlin_f32(nid, f64::from(wx), 0.0, f64::from(wz)))
            .unwrap_or(0.0);
        let rand_val = if let Some(ref lf) = self.legacy_factory {
            lf.at(wx, 0, wz).next_f64()
        } else {
            noises.surface_positional.at(wx, 0, wz).next_f64()
        };
        (f64::from(surface_noise) * 2.75 + 3.0 + rand_val * 0.25) as i32
    }

    /// 供 Carver `carve_top_material` 复用：按单格表面位置 `(wx, wy, wz)` 求解应恢复的表层方块（如 GrassBlock/Podzol/Sand）。
    #[allow(clippy::too_many_arguments)]
    pub fn eval_carver_top_material(
        &self,
        grid: &FlatChunkGrid<'_>,
        biomes: &ChunkBiomeCache,
        voronoi_cache: &mut VoronoiCornerCache,
        biome_present: &[u64; 4],
        single_biome: Option<ResolvedBiome>,
        corner_est: &[i32; 4],
        sampler: &mut ChunkNoiseSampler<'_>,
        lx: u8,
        wy: i32,
        lz: u8,
        under_fluid: bool,
    ) -> Option<BlockRuntimeId> {
        let root_rule = self.root_rule.as_ref()?;
        let wx = (grid.cx << 4) + i32::from(lx);
        let wz = (grid.cz << 4) + i32::from(lz);
        let run_depth = self.compute_run_depth(sampler.noises, wx, wz);
        let surface_min_y = compute_surface_min_y(corner_est, lx, lz, run_depth);
        let mut ctx = ColumnEvalCtx {
            system: self,
            biomes,
            voronoi_cache,
            single_biome,
            biome_present,
            sampler,
            vein_bufs: &[],
            lx,
            lz,
            wx,
            wy,
            wz,
            run_depth,
            stone_depth_above: 1,
            stone_depth_below: 1,
            fluid_height: if under_fluid { wy + 1 } else { i32::MIN },
            surface_min_y,
            secondary_depth_cache: None,
            steep_cache: None,
            noise_2d_cache: [(NoiseId(0), 0.0); 8],
            noise_2d_len: 0,
            cached_biome: None,
        };
        eval_rule(root_rule, &mut ctx, grid)
    }
}

#[inline]
pub fn scan_chunk_biomes(biomes: &ChunkBiomeCache) -> ([u64; 4], Option<ResolvedBiome>) {
    let mut biome_present = [0u64; 4];
    let mut single_biome: Option<ResolvedBiome> = biomes.quarts.first().copied();
    let mut all_same = single_biome.is_some();
    for &q in &biomes.quarts {
        let di = q.dense_idx as usize;
        if di < 256 {
            biome_present[di >> 6] |= 1u64 << (di & 63);
        }
        if let Some(sb) = single_biome {
            if q.dense_idx != sb.dense_idx || q.bedrock_id != sb.bedrock_id {
                all_same = false;
            }
        }
    }
    if !all_same {
        single_biome = None;
    }
    (biome_present, single_biome)
}

#[inline]
pub fn estimate_corner_heights(
    sampler: &mut ChunkNoiseSampler<'_>,
    height_estimator: &mut SurfaceHeightEstimateSampler,
    base_bx: i32,
    base_bz: i32,
) -> [i32; 4] {
    [
        height_estimator.estimate_height(sampler, base_bx, base_bz),
        height_estimator.estimate_height(sampler, base_bx + 16, base_bz),
        height_estimator.estimate_height(sampler, base_bx, base_bz + 16),
        height_estimator.estimate_height(sampler, base_bx + 16, base_bz + 16),
    ]
}

#[inline]
fn compute_surface_min_y(corner_est: &[i32; 4], lx: u8, lz: u8, run_depth: i32) -> i32 {
    let surface_est = lerp2(
        (f32::from(lx) / 16.0) as f64,
        (f32::from(lz) / 16.0) as f64,
        f64::from(corner_est[0]),
        f64::from(corner_est[1]),
        f64::from(corner_est[2]),
        f64::from(corner_est[3]),
    )
    .floor() as i32;
    surface_est.saturating_add(run_depth) - 8
}

struct ColumnEvalCtx<'a, 'b> {
    system: &'a CompiledSurfaceSystem,
    biomes: &'a ChunkBiomeCache,
    voronoi_cache: &'a mut VoronoiCornerCache,
    single_biome: Option<ResolvedBiome>,
    biome_present: &'a [u64; 4],
    sampler: &'a mut ChunkNoiseSampler<'b>,
    vein_bufs: &'a [(i32, i32, Vec<f32>)],
    lx: u8,
    lz: u8,
    wx: i32,
    wy: i32,
    wz: i32,
    run_depth: i32,
    stone_depth_above: i32,
    stone_depth_below: i32,
    fluid_height: i32,
    surface_min_y: i32,
    secondary_depth_cache: Option<f32>,
    steep_cache: Option<bool>,
    noise_2d_cache: [(NoiseId, f64); 8],
    noise_2d_len: usize,
    cached_biome: Option<ResolvedBiome>,
}

impl<'a, 'b> ColumnEvalCtx<'a, 'b> {
    #[inline]
    fn sample_noise_2d_cached(&mut self, nid: NoiseId) -> f64 {
        let len = self.noise_2d_len;
        for &(id, val) in &self.noise_2d_cache[..len] {
            if id == nid {
                return val;
            }
        }
        let v = f64::from(self.sampler.noises.sample_double_perlin_f32(
            nid,
            f64::from(self.wx),
            0.0,
            f64::from(self.wz),
        ));
        if len < self.noise_2d_cache.len() {
            self.noise_2d_cache[len] = (nid, v);
            self.noise_2d_len = len + 1;
        }
        v
    }
    #[inline]
    fn biome(&mut self) -> ResolvedBiome {
        if let Some(b) = self.cached_biome {
            return b;
        }
        let b = self
            .single_biome
            .unwrap_or_else(|| self.biomes.biome_at_block_cached(self.voronoi_cache, self.lx, self.wy, self.lz));
        self.cached_biome = Some(b);
        b
    }

    #[inline]
    fn secondary_depth(&mut self) -> f32 {
        if let Some(v) = self.secondary_depth_cache {
            return v;
        }
        let v = self
            .system
            .surface_secondary_noise
            .map(|nid| {
                self.sampler
                    .noises
                    .sample_double_perlin_f32(nid, f64::from(self.wx), 0.0, f64::from(self.wz))
            })
            .unwrap_or(0.0);
        self.secondary_depth_cache = Some(v);
        v
    }

    #[inline]
    fn is_steep(&mut self, grid: &FlatChunkGrid<'_>) -> bool {
        if let Some(v) = self.steep_cache {
            return v;
        }
        let lx = self.lx as i32;
        let lz = self.lz as i32;
        let top = |cx: i32, cz: i32| grid.highest_exclusive(cx as u8, cz as u8);
        let z_sub = 0.max(lz - 1);
        let z_add = 15.min(lz + 1);
        let steep = if top(lx, z_add) >= top(lx, z_sub) + 4 {
            true
        } else {
            let x_sub = 0.max(lx - 1);
            let x_add = 15.min(lx + 1);
            top(x_sub, lz) >= top(x_add, lz) + 4
        };
        self.steep_cache = Some(steep);
        steep
    }
}

fn eval_rule(
    rule: &CompiledRule,
    ctx: &mut ColumnEvalCtx<'_, '_>,
    grid: &FlatChunkGrid<'_>,
) -> Option<BlockRuntimeId> {
    match rule {
        CompiledRule::Block(blk) => Some(*blk),
        CompiledRule::Bandlands => Some(pick_terracotta_band(ctx)),
        CompiledRule::Sequence(items) => {
            for r in items {
                if let Some(b) = eval_rule(r, ctx, grid) {
                    return Some(b);
                }
            }
            None
        }
        CompiledRule::Condition { cond, then_run } => {
            if eval_condition(cond, ctx, grid) {
                eval_rule(then_run, ctx, grid)
            } else {
                None
            }
        }
        CompiledRule::OreVein {
            vein_slot,
            min_y,
            max_y,
            filler_block,
            filler_gap,
            ore_block,
            raw_ore_block,
            raw_ore_chance,
            richness,
        } => {
            if !ctx.system.ore_veins_enabled || ctx.wy < *min_y || ctx.wy >= *max_y {
                return None;
            }
            let Some((y0, y1, buf)) = ctx.vein_bufs.get(*vein_slot) else {
                return None;
            };
            if ctx.wy < *y0 || ctx.wy >= *y1 || buf.is_empty() {
                return None;
            }
            let h = (*y1 - *y0) as usize;
            let idx = (usize::from(ctx.lz) * 16 + usize::from(ctx.lx)) * h + (ctx.wy - *y0) as usize;
            let density = buf[idx];
            if density <= 0.0 {
                return None;
            }
            let mut rng = ctx
                .sampler
                .noises
                .ore_positional
                .at(ctx.wx, ctx.wy, ctx.wz);
            if rng.next_f32() > density {
                return None;
            }
            let rich = richness
                .map(|id| ctx.sampler.sample_direct_f32(id, ctx.wx, ctx.wy, ctx.wz))
                .unwrap_or(0.0);
            if rng.next_f32() < rich {
                let gap = filler_gap
                    .map(|id| ctx.sampler.sample_direct_f32(id, ctx.wx, ctx.wy, ctx.wz))
                    .unwrap_or(-1.0);
                if gap < 0.0 {
                    return Some(if rng.next_f32() < *raw_ore_chance {
                        *raw_ore_block
                    } else {
                        *ore_block
                    });
                }
            }
            Some(*filler_block)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkCondConst {
    AlwaysTrue,
    AlwaysFalse,
    Dynamic,
}

fn eval_condition_chunk_const(
    cond: &CompiledCondition,
    biome_present: &[u64; 4],
) -> ChunkCondConst {
    match cond {
        CompiledCondition::AlwaysFalse => ChunkCondConst::AlwaysFalse,
        CompiledCondition::BiomeMask { dense_ids, bitset } => {
            // Only fold when all biome indices fit in the 256-bit mask.
            if dense_ids.iter().any(|&id| id >= 256) {
                return ChunkCondConst::Dynamic;
            }
            let overlaps = (biome_present[0] & bitset[0])
                | (biome_present[1] & bitset[1])
                | (biome_present[2] & bitset[2])
                | (biome_present[3] & bitset[3]);
            if overlaps == 0 {
                return ChunkCondConst::AlwaysFalse;
            }
            let outside = (biome_present[0] & !bitset[0])
                | (biome_present[1] & !bitset[1])
                | (biome_present[2] & !bitset[2])
                | (biome_present[3] & !bitset[3]);
            if outside == 0 {
                ChunkCondConst::AlwaysTrue
            } else {
                ChunkCondConst::Dynamic
            }
        }
        CompiledCondition::Not(inner) => match eval_condition_chunk_const(inner, biome_present) {
            ChunkCondConst::AlwaysTrue => ChunkCondConst::AlwaysFalse,
            ChunkCondConst::AlwaysFalse => ChunkCondConst::AlwaysTrue,
            ChunkCondConst::Dynamic => ChunkCondConst::Dynamic,
        },
        _ => ChunkCondConst::Dynamic,
    }
}

fn prune_rule_for_chunk(
    rule: &CompiledRule,
    biome_present: &[u64; 4],
    ore_veins_enabled: bool,
) -> Option<CompiledRule> {
    match rule {
        CompiledRule::Block(b) => Some(CompiledRule::Block(*b)),
        CompiledRule::Bandlands => Some(CompiledRule::Bandlands),
        CompiledRule::OreVein { .. } => {
            if ore_veins_enabled {
                Some(rule.clone())
            } else {
                None
            }
        }
        CompiledRule::Condition { cond, then_run } => {
            match eval_condition_chunk_const(cond, biome_present) {
                ChunkCondConst::AlwaysFalse => None,
                ChunkCondConst::AlwaysTrue => {
                    prune_rule_for_chunk(then_run, biome_present, ore_veins_enabled)
                }
                ChunkCondConst::Dynamic => {
                    let pruned =
                        prune_rule_for_chunk(then_run, biome_present, ore_veins_enabled)?;
                    Some(CompiledRule::Condition {
                        cond: cond.clone(),
                        then_run: Box::new(pruned),
                    })
                }
            }
        }
        CompiledRule::Sequence(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Some(pruned) =
                    prune_rule_for_chunk(item, biome_present, ore_veins_enabled)
                {
                    let is_unconditional =
                        matches!(pruned, CompiledRule::Block(_) | CompiledRule::Bandlands);
                    out.push(pruned);
                    if is_unconditional {
                        break;
                    }
                }
            }
            match out.len() {
                0 => None,
                1 => out.into_iter().next(),
                _ => Some(CompiledRule::Sequence(out)),
            }
        }
    }
}

fn eval_condition(
    cond: &CompiledCondition,
    ctx: &mut ColumnEvalCtx<'_, '_>,
    grid: &FlatChunkGrid<'_>,
) -> bool {
    match cond {
        CompiledCondition::BiomeMask { dense_ids, bitset } => {
            let overlaps = (ctx.biome_present[0] & bitset[0])
                | (ctx.biome_present[1] & bitset[1])
                | (ctx.biome_present[2] & bitset[2])
                | (ctx.biome_present[3] & bitset[3]);
            if overlaps == 0 {
                return false;
            }
            let outside = (ctx.biome_present[0] & !bitset[0])
                | (ctx.biome_present[1] & !bitset[1])
                | (ctx.biome_present[2] & !bitset[2])
                | (ctx.biome_present[3] & !bitset[3]);
            if outside == 0 {
                return true;
            }
            let cur = ctx.biome().dense_idx;
            let ui = cur as usize;
            if ui < 256 {
                (bitset[ui >> 6] & (1u64 << (ui & 63))) != 0
            } else {
                dense_ids.contains(&cur)
            }
        }
        CompiledCondition::StoneDepth {
            offset,
            add_surface_depth,
            secondary_depth_range,
            surface_type,
        } => {
            let stone_depth = match surface_type {
                CaveSurface::Ceiling => ctx.stone_depth_below,
                CaveSurface::Floor => ctx.stone_depth_above,
            };
            let depth = if *add_surface_depth { ctx.run_depth } else { 0 };
            let depth_range = if *secondary_depth_range == 0 {
                0
            } else {
                let sec = f64::from(ctx.secondary_depth());
                (((sec + 1.0) * 0.5) * f64::from(*secondary_depth_range)) as i32
            };
            stone_depth <= 1 + *offset + depth + depth_range
        }
        CompiledCondition::Water {
            offset,
            surface_depth_multiplier,
            add_stone_depth,
        } => {
            ctx.fluid_height == i32::MIN
                || ctx.wy + (if *add_stone_depth { ctx.stone_depth_above } else { 0 })
                    >= ctx.fluid_height + *offset + ctx.run_depth * *surface_depth_multiplier
        }
        CompiledCondition::YAbove {
            anchor_y,
            surface_depth_multiplier,
            add_stone_depth,
        } => {
            ctx.wy + (if *add_stone_depth { ctx.stone_depth_above } else { 0 })
                >= *anchor_y + ctx.run_depth * *surface_depth_multiplier
        }
        CompiledCondition::NoiseThreshold {
            noise,
            min,
            max,
            is_3d,
        } => {
            let Some(nid) = noise else {
                return false;
            };
            let v = if *is_3d {
                f64::from(ctx.sampler.noises.sample_double_perlin_f32(
                    *nid,
                    f64::from(ctx.wx),
                    f64::from(ctx.wy),
                    f64::from(ctx.wz),
                ))
            } else {
                ctx.sample_noise_2d_cached(*nid)
            };
            v >= *min && v <= *max
        }
        CompiledCondition::VerticalGradient {
            positional,
            true_at_and_below,
            false_at_and_above,
        } => {
            if ctx.wy <= *true_at_and_below {
                return true;
            }
            if ctx.wy >= *false_at_and_above {
                return false;
            }
            let mapped = 1.0f32
                + -((ctx.wy as f32 - *true_at_and_below as f32)
                    / (*false_at_and_above as f32 - *true_at_and_below as f32));
            positional.at(ctx.wx, ctx.wy, ctx.wz).next_f32() < mapped
        }
        CompiledCondition::Steep => ctx.is_steep(grid),
        CompiledCondition::Hole => ctx.run_depth <= 0,
        CompiledCondition::AbovePreliminarySurface => ctx.wy >= ctx.surface_min_y,
        CompiledCondition::Temperature => {
            let bi = ctx.biome().dense_idx as usize;
            let name = ctx
                .system
                .biome_names
                .get(bi)
                .map(String::as_str)
                .unwrap_or("minecraft:plains");
            compute_biome_temperature(
                name,
                f64::from(ctx.wx),
                ctx.wy,
                f64::from(ctx.wz),
                ctx.system.sea_level,
            ) < 0.15f32
        }
        CompiledCondition::Not(inner) => !eval_condition(inner, ctx, grid),
        CompiledCondition::AlwaysFalse => false,
    }
}

#[inline(always)]
fn lerp2(dx: f64, dz: f64, x0z0: f64, x1z0: f64, x0z1: f64, x1z1: f64) -> f64 {
    let a = x0z0 + dx * (x1z0 - x0z0);
    let b = x0z1 + dx * (x1z1 - x0z1);
    a + dz * (b - a)
}

fn pick_terracotta_band(ctx: &ColumnEvalCtx<'_, '_>) -> BlockRuntimeId {
    let offset = ctx
        .system
        .clay_bands_offset_noise
        .map(|nid| {
            (f64::from(ctx.sampler.noises.sample_double_perlin_f32(
                nid,
                f64::from(ctx.wx),
                0.0,
                f64::from(ctx.wz),
            )) * 4.0)
                .round() as i32
        })
        .unwrap_or(0);
    let idx = (ctx.wy + offset).rem_euclid(BANDS_LEN as i32) as usize;
    ctx.system.clay_bands[idx]
}

fn generate_clay_bands(
    positional: &PositionalFactory,
    block_map: &mut BlockRegistryMap,
) -> [BlockRuntimeId; BANDS_LEN] {
    let terracotta = block_map.resolve_name("minecraft:terracotta");
    let orange = block_map.resolve_name("minecraft:orange_terracotta");
    let yellow = block_map.resolve_name("minecraft:yellow_terracotta");
    let brown = block_map.resolve_name("minecraft:brown_terracotta");
    let red = block_map.resolve_name("minecraft:red_terracotta");
    let light_gray = block_map.resolve_name("minecraft:light_gray_terracotta");
    let white = block_map.resolve_name("minecraft:white_terracotta");

    let mut bands = [terracotta; BANDS_LEN];
    let mut rng = positional.from_hash_of("minecraft:clay_bands");

    let mut i = 0usize;
    while i < BANDS_LEN {
        i += rng.next_i32_bound(5) as usize + 1;
        if i >= BANDS_LEN {
            break;
        }
        bands[i] = orange;
        i += 1;
    }

    let mut paint_runs = |min_band_size: i32, block: BlockRuntimeId| {
        let band_count = rng.next_inbetween_i32(6, 15);
        for _ in 0..band_count {
            let band_width = min_band_size + rng.next_i32_bound(3);
            let start_index = rng.next_i32_bound(BANDS_LEN as i32);
            for m in 0..band_width {
                if start_index + m < BANDS_LEN as i32 {
                    bands[(start_index + m) as usize] = block;
                } else {
                    break;
                }
            }
        }
    };

    paint_runs(1, yellow);
    paint_runs(2, brown);
    paint_runs(1, red);

    let band_count = rng.next_inbetween_i32(9, 15);
    let mut current_band = 0i32;
    let mut index = 0usize;
    while current_band < band_count && index < BANDS_LEN {
        bands[index] = white;
        if index > 1 && rng.next_bool() {
            bands[index - 1] = light_gray;
        }
        if index + 1 < BANDS_LEN && rng.next_bool() {
            bands[index + 1] = light_gray;
        }
        index += rng.next_i32_bound(16) as usize + 4;
        current_band += 1;
    }

    bands
}

fn infer_ore_y_range(plan: &DensityPlan, node: Option<NodeId>, min_y: i32, height: i32) -> (i32, i32) {
    if let Some(nid) = node {
        if let DensityOp::RangeChoice {
            min_inclusive,
            max_exclusive,
            ..
        } = plan.ops[nid.0 as usize]
        {
            let lo = min_inclusive.ceil() as i32;
            let hi = max_exclusive.ceil() as i32;
            if lo >= min_y && hi <= min_y + height && lo < hi {
                return (lo, hi);
            }
        }
    }
    (min_y, min_y + height)
}

#[allow(clippy::too_many_arguments)]
fn compile_rule_node(
    node: &SurfaceRuleNode,
    biome_names: &[String],
    plan: &DensityPlan,
    bank: &SeededNoiseBank,
    block_map: &mut BlockRegistryMap,
    ore_vein_specs: &mut Vec<OreVeinSpec>,
    min_y: i32,
    height: i32,
) -> CompiledRule {
    match node {
        SurfaceRuleNode::Reference(_) => CompiledRule::Sequence(Vec::new()),
        SurfaceRuleNode::Sequence { sequence } => CompiledRule::Sequence(
            sequence
                .iter()
                .map(|c| {
                    compile_rule_node(
                        c,
                        biome_names,
                        plan,
                        bank,
                        block_map,
                        ore_vein_specs,
                        min_y,
                        height,
                    )
                })
                .collect(),
        ),
        SurfaceRuleNode::Condition { if_true, then_run } => CompiledRule::Condition {
            cond: compile_condition(if_true, biome_names, bank, min_y, height),
            then_run: Box::new(compile_rule_node(
                then_run,
                biome_names,
                plan,
                bank,
                block_map,
                ore_vein_specs,
                min_y,
                height,
            )),
        },
        SurfaceRuleNode::Block { result_state } => {
            let idx = block_map.intern(result_state);
            CompiledRule::Block(block_map.runtime_id(idx))
        }
        SurfaceRuleNode::Bandlands => CompiledRule::Bandlands,
        SurfaceRuleNode::OreVein {
            density,
            filler_block,
            filler_gap,
            ore_block,
            raw_ore_block,
            raw_ore_chance,
            richness,
        } => {
            let slot_val = |k: &str| plan.slot(&canonical_resource_id(k));
            let density_id = slot_val(density);
            let (vy_min, vy_max) = infer_ore_y_range(plan, density_id, min_y, height);
            let slot = ore_vein_specs.len();
            ore_vein_specs.push(OreVeinSpec {
                slot,
                density: density_id,
                min_y: vy_min,
                max_y: vy_max,
            });
            let f_idx = block_map.intern(filler_block);
            let o_idx = block_map.intern(ore_block);
            let r_idx = block_map.intern(raw_ore_block);
            CompiledRule::OreVein {
                vein_slot: slot,
                min_y: vy_min,
                max_y: vy_max,
                filler_block: block_map.runtime_id(f_idx),
                filler_gap: slot_val(filler_gap),
                ore_block: block_map.runtime_id(o_idx),
                raw_ore_block: block_map.runtime_id(r_idx),
                raw_ore_chance: *raw_ore_chance as f32,
                richness: slot_val(richness),
            }
        }
    }
}

fn compile_condition(
    cond: &SurfaceConditionSpec,
    biome_names: &[String],
    bank: &SeededNoiseBank,
    min_y: i32,
    height: i32,
) -> CompiledCondition {
    match cond {
        SurfaceConditionSpec::Reference(_) => CompiledCondition::AlwaysFalse,
        SurfaceConditionSpec::Biome { biome_is } => {
            let mut matched = Vec::new();
            let mut bitset = [0u64; 4];
            for (idx, b_name) in biome_names.iter().enumerate() {
                let b_java = canonical_resource_id(bedrock_biome_to_java(b_name));
                let hit = biome_is.iter().any(|target| {
                    let tc = canonical_resource_id(bedrock_biome_to_java(target));
                    tc == b_java
                });
                if hit {
                    matched.push(idx as u16);
                    if idx < 256 {
                        bitset[idx >> 6] |= 1u64 << (idx & 63);
                    }
                }
            }
            CompiledCondition::BiomeMask {
                dense_ids: matched,
                bitset,
            }
        }
        SurfaceConditionSpec::StoneDepth {
            offset,
            add_surface_depth,
            secondary_depth_range,
            surface_type,
        } => CompiledCondition::StoneDepth {
            offset: *offset,
            add_surface_depth: *add_surface_depth,
            secondary_depth_range: *secondary_depth_range,
            surface_type: *surface_type,
        },
        SurfaceConditionSpec::Water {
            offset,
            surface_depth_multiplier,
            add_stone_depth,
        } => CompiledCondition::Water {
            offset: *offset,
            surface_depth_multiplier: *surface_depth_multiplier,
            add_stone_depth: *add_stone_depth,
        },
        SurfaceConditionSpec::YAbove {
            anchor,
            surface_depth_multiplier,
            add_stone_depth,
        } => CompiledCondition::YAbove {
            anchor_y: anchor.resolve_y(min_y, height),
            surface_depth_multiplier: *surface_depth_multiplier,
            add_stone_depth: *add_stone_depth,
        },
        SurfaceConditionSpec::NoiseThreshold {
            noise,
            min_threshold,
            max_threshold,
            is_3d,
        } => CompiledCondition::NoiseThreshold {
            noise: bank.id_of(&canonical_resource_id(noise)),
            min: *min_threshold,
            max: *max_threshold,
            is_3d: *is_3d,
        },
        SurfaceConditionSpec::VerticalGradient {
            random_name,
            true_at_and_below,
            false_at_and_above,
        } => {
            let positional = if bank.legacy_random_source {
                let mut root = LegacyRandom::new(bank.seed);
                let root_seed = root.next_i64();
                let fac = LegacyPositionalRandomFactory::new(root_seed);
                let mut derived = fac.from_hash_of(random_name);
                let derived_seed = derived.next_i64();
                PositionalFactory::Legacy(LegacyPositionalRandomFactory::new(derived_seed))
            } else {
                bank.surface_positional
                    .from_hash_of(random_name)
                    .fork_positional()
            };
            CompiledCondition::VerticalGradient {
                positional,
                true_at_and_below: true_at_and_below.resolve_y(min_y, height),
                false_at_and_above: false_at_and_above.resolve_y(min_y, height),
            }
        }
        SurfaceConditionSpec::Steep => CompiledCondition::Steep,
        SurfaceConditionSpec::Hole => CompiledCondition::Hole,
        SurfaceConditionSpec::AbovePreliminarySurface => CompiledCondition::AbovePreliminarySurface,
        SurfaceConditionSpec::Temperature => CompiledCondition::Temperature,
        SurfaceConditionSpec::Not { invert } => CompiledCondition::Not(Box::new(
            compile_condition(invert, biome_names, bank, min_y, height),
        )),
    }
}
