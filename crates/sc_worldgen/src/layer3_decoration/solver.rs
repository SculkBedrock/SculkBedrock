//! 第三层（`Decoration`）求解器：数据驱动特征执行、结构占用掩码避让、`ExtentRegistry`
//! 预算校验与跨区块碎片投影。
//!
//! 两条路径：
//! - **数据驱动**（`catalog.vanilla` 存在）：按原版 11 step 与全局 feature index 播种，
//!   通过 [`FeatureAccess`] 真实读写方块，语义与 PumpkinMC 一致；
//! - **旧回退**（数据缺失）：使用手写近似目录，保持确定性但不保证与原版一致。
//!
//! 两条路径都只产出 `Fragment` 写入，不直接持有 Region 锁。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use sc_world::block_dictionary::resolve_or_register_default;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition, PalettedBiomeStorage};
use sc_world::generation::error::GenerationContractError;
use sc_world::generation::extent::{builtin_registry, ExtentRegistry};
use sc_world::generation::identity::{
    checked_ordinal, FeatureId, FragmentId, GenerationStage, OriginCell,
};
use sc_world::generation::owner::{ChunkFragmentPayload, FragmentBlockWrite};
use sc_world::generation::view::GenerationView;

use crate::config::DimensionKind;
use crate::error::WorldgenError;
use crate::layer2_structure::vanilla::VanillaStructureEngine;
use crate::layer2_structure::StructureOccupancyMask;
use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::features::{
    apply_freeze_top_layer_with_overrides, place_basalt_columns, place_disk,
    place_dripstone_cluster, place_forest_rock, place_geode, place_glowstone_cluster,
    place_ice_spike, place_lake, place_lush_cave_patch, place_monster_dungeon, place_ore_vein,
    place_random_patch, place_spring, place_tree_feature, TreeSpecies,
};
use crate::layer3_decoration::pack_features::{CompiledFeatureCatalog, FeatureAction};
use crate::layer3_decoration::placement::{evaluate_placements_into, view_biome};
use crate::layer3_decoration::vanilla::{RunCtx, VanillaCatalog, placement as vanilla_placement};
use crate::layer3_decoration::DecorationStep;
use crate::random::ChunkRandom;

/// 单个装饰 OriginCell 执行完成后，按目标区块划分的碎片集合与摘要。
#[derive(Clone, Debug)]
pub struct DecorationOriginResult {
    pub origin: OriginCell,
    pub fragments_by_target: BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>>,
    pub manifest_digest: u64,
}

pub type BiomeNameSampler = Arc<dyn Fn(i32, i32, i32) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct DecorationLayerSolver {
    pub seed: i64,
    pub dimension: DimensionKind,
    pub generator_fingerprint: u64,
    pub min_y: i32,
    pub max_y: i32,
    pub legacy_random_source: bool,
    pub catalog: CompiledFeatureCatalog,
    pub extent_registry: ExtentRegistry,
    pub vanilla_structures: Option<Arc<VanillaStructureEngine>>,
    pub biome_sampler: Option<BiomeNameSampler>,
}

impl std::fmt::Debug for DecorationLayerSolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecorationLayerSolver")
            .field("seed", &self.seed)
            .field("dimension", &self.dimension)
            .field("vanilla_structures", &self.vanilla_structures.is_some())
            .finish()
    }
}

impl DecorationLayerSolver {
    pub fn new(
        seed: i64,
        dimension: DimensionKind,
        generator_fingerprint: u64,
        min_y: i32,
        max_y: i32,
        legacy_random_source: bool,
        catalog: CompiledFeatureCatalog,
    ) -> Self {
        Self {
            seed,
            dimension,
            generator_fingerprint,
            min_y,
            max_y,
            legacy_random_source,
            catalog,
            extent_registry: builtin_registry(),
            vanilla_structures: None,
            biome_sampler: None,
        }
    }

    pub fn with_vanilla_structures(
        mut self,
        engine: Arc<VanillaStructureEngine>,
        biome_sampler: BiomeNameSampler,
    ) -> Self {
        self.vanilla_structures = Some(engine);
        self.biome_sampler = Some(biome_sampler);
        self
    }

    /// 求解单个装饰起源单元格 `origin`。
    pub fn solve_origin(
        &self,
        origin: OriginCell,
        view: &GenerationView,
        occupancy_masks: &[&StructureOccupancyMask],
    ) -> Result<DecorationOriginResult, WorldgenError> {
        self.require_neighborhood(origin, view)?;
        if let Some(vanilla) = &self.catalog.vanilla {
            // 原版 1.18+ 与 PumpkinMC 在全部维度（含下界/末地）的装饰阶段统一使用
            // Xoroshiro (`WorldgenRandom`) 计算 population_seed 与 decorator_seed。
            let mut wg_rng = ChunkRandom::new(self.seed, false);
            let wg_pop_seed = wg_rng.set_population_seed(self.seed, origin.x * 16, origin.z * 16);
            return self.solve_origin_data_driven(origin, view, vanilla, wg_pop_seed);
        }
        let mut rng = ChunkRandom::new(self.seed, self.legacy_random_source);
        let pop_seed = rng.set_population_seed(self.seed, origin.x * 16, origin.z * 16);
        self.solve_origin_legacy(origin, view, occupancy_masks, rng, pop_seed)
    }

    /// 校验 decoration 所需的 3x3 基础快照均已就位。
    fn require_neighborhood(
        &self,
        origin: OriginCell,
        view: &GenerationView,
    ) -> Result<(), WorldgenError> {
        for dx in -1..=1 {
            for dz in -1..=1 {
                let wx = (origin.x + dx) * 16;
                let wz = (origin.z + dz) * 16;
                if let Err(err) = view.surface_height_at(wx, wz) {
                    return match err {
                        GenerationContractError::MissingDependency {
                            chunk_x, chunk_z, ..
                        } => Err(WorldgenError::MissingDependency {
                            stage: "decoration",
                            chunk: ChunkPosition::new(chunk_x, chunk_z),
                        }),
                        other => Err(WorldgenError::ExtentViolation(other)),
                    };
                }
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 数据驱动路径
    // -----------------------------------------------------------------------

    fn solve_origin_data_driven(
        &self,
        origin: OriginCell,
        view: &GenerationView,
        vanilla: &VanillaCatalog,
        pop_seed: i64,
    ) -> Result<DecorationOriginResult, WorldgenError> {
        let empty_props = BTreeMap::new();
        let air = super::vanilla::ir::resolve_state("minecraft:air", &empty_props);
        let water = super::vanilla::ir::resolve_state("minecraft:water", &empty_props);
        let lava = super::vanilla::ir::resolve_state("minecraft:lava", &empty_props);
        let sea_level = match self.dimension {
            DimensionKind::Overworld => 63,
            DimensionKind::Nether => 32,
            DimensionKind::End => 0,
        };
        let mut access = FeatureAccess::new_at_origin(
            view,
            origin.x,
            origin.z,
            self.min_y,
            self.max_y,
            air,
            water,
            lava,
        )
        .with_sea_level(sea_level);

        // 原版：取 3x3 区块邻域内出现过的所有生物群系。
        // 邻域 9 个区块 × 每区块 24 段，绝大多数段是同一群系：先 `contains` 再插入，
        // 避免每次都为已存在的名字克隆一个 `String`。
        let mut possible: std::collections::HashSet<String> = std::collections::HashSet::new();
        for dx in -1..=1 {
            for dz in -1..=1 {
                let Some(snap) = view.snapshot(origin.x + dx, origin.z + dz) else {
                    continue;
                };
                for storage in &snap.chunk.biomes {
                    match storage {
                        PalettedBiomeStorage::Single(id) => {
                            if let Some(name) = vanilla.biome_names.get(id) {
                                if !possible.contains(name) {
                                    possible.insert(name.clone());
                                }
                            }
                        }
                        PalettedBiomeStorage::Paletted { palette, .. } => {
                            for id in palette {
                                if let Some(name) = vanilla.biome_names.get(id) {
                                    if !possible.contains(name) {
                                        possible.insert(name.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let ctx = RunCtx {
            tags: &self.catalog.tags,
            biome_names: &vanilla.biome_names,
            biome_feature_sets: &vanilla.biome_feature_sets,
            cold_biomes: &vanilla.cold_biomes,
            min_y: self.min_y,
            height: self.max_y - self.min_y + 1,
        };
        let origin_pos = (origin.x * 16, self.min_y, origin.z * 16);
        let mut rng = ChunkRandom::new(self.seed, false);
        let mut fragments_by_target: BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>> =
            BTreeMap::new();

        for step in 0..vanilla.step_count() {
            let feature_type = DecorationStep::ALL
                .get(step)
                .map(|s| s.to_feature_type())
                .unwrap_or(sc_world::generation::identity::FeatureType::GroundDecoration);
            if let Some(struct_engine) = &self.vanilla_structures {
                let mark = access.log_len();
                let fallback_biome = |_x: i32, _y: i32, _z: i32| -> Option<String> { None };
                let sampler_ref: &dyn Fn(i32, i32, i32) -> Option<String> = match &self.biome_sampler
                {
                    Some(cb) => cb.as_ref(),
                    None => &fallback_biome,
                };
                struct_engine.generate_structure_step(
                    step,
                    &mut access,
                    &self.catalog.tags,
                    pop_seed,
                    origin.x,
                    origin.z,
                    sampler_ref,
                );
                let writes = access.collect_since(mark);
                if !writes.is_empty() {
                    let seq_ordinal = (step as u32) << 16;
                    self.project_feature(
                        origin,
                        feature_type,
                        seq_ordinal,
                        writes,
                        &mut fragments_by_target,
                    )?;
                }
            }
            for (global_index, name) in vanilla.select(&possible, step) {
                let Some(compiled) = vanilla.features.get(name) else {
                    continue;
                };
                if !compiled.supported {
                    continue;
                }
                let mark = access.log_len();
                rng.set_decorator_seed(pop_seed, global_index as i32, step as i32);
                vanilla_placement::run_placed(
                    &compiled.placed,
                    &mut access,
                    &mut rng,
                    &ctx,
                    name,
                    origin_pos,
                );
                let writes = access.collect_since(mark);
                if writes.is_empty() {
                    continue;
                }
                let seq_ordinal = ((step as u32) << 16) | ((global_index as u32) + 1);
                self.project_feature(
                    origin,
                    feature_type,
                    seq_ordinal,
                    writes,
                    &mut fragments_by_target,
                )?;
            }
        }

        let manifest_digest = compute_decoration_digest(origin, &fragments_by_target);
        Ok(DecorationOriginResult {
            origin,
            fragments_by_target,
            manifest_digest,
        })
    }

    /// 把单个特征的写入投影为按目标区块分组的 Fragment（写半径固定 1，覆盖原版外溢）。
    fn project_feature(
        &self,
        origin: OriginCell,
        feature_type: sc_world::generation::identity::FeatureType,
        candidate_ordinal: u32,
        writes: Vec<(i32, i32, i32, BlockRuntimeId)>,
        fragments_by_target: &mut BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>>,
    ) -> Result<(), WorldgenError> {
        const WRITE_RADIUS: i32 = 1;
        // 写半径固定 1 ⇒ 目标区块只可能是 origin 的 3×3 邻域共 9 个。
        // 用定长槽位数组替代每特征一次的 `BTreeMap` 分配；按 (dx, dz) 行主序迭代，
        // 与 `BTreeMap<(i32, i32), _>` 的排序序完全一致，`part_index` 与碎片顺序不变。
        let mut per_target: [Vec<FragmentBlockWrite>; 9] = Default::default();
        for (wx, wy, wz, block) in writes {
            if wy < self.min_y || wy > self.max_y {
                continue;
            }
            let tcx = wx.div_euclid(16);
            let tcz = wz.div_euclid(16);
            let dx = tcx - origin.x;
            let dz = tcz - origin.z;
            if dx.abs() > WRITE_RADIUS || dz.abs() > WRITE_RADIUS {
                continue;
            }
            let slot = ((dx + WRITE_RADIUS) * 3 + (dz + WRITE_RADIUS)) as usize;
            per_target[slot].push(FragmentBlockWrite {
                local_x: wx.rem_euclid(16) as u8,
                y: wy,
                local_z: wz.rem_euclid(16) as u8,
                runtime_id: block.0,
                layer: 0,
            });
        }
        let feature_id = FeatureId {
            generator_fingerprint: self.generator_fingerprint,
            dimension: self.dimension.numeric_id(),
            stage: GenerationStage::Decoration,
            feature_type,
            origin,
            candidate_ordinal: checked_ordinal(candidate_ordinal as usize)?,
        };
        for (slot, writes) in per_target.into_iter().enumerate() {
            if writes.is_empty() {
                continue;
            }
            let dx = (slot / 3) as i32 - WRITE_RADIUS;
            let dz = (slot % 3) as i32 - WRITE_RADIUS;
            let tcx = origin.x + dx;
            let tcz = origin.z + dz;
            let target_frags = fragments_by_target.entry((tcx, tcz)).or_default();
            let part_index = target_frags.len() as u32;
            target_frags.push(ChunkFragmentPayload {
                fragment_id: FragmentId {
                    feature: feature_id,
                    target_x: tcx,
                    target_z: tcz,
                    part_index,
                },
                writes,
            });
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 旧回退路径（数据缺失时）
    // -----------------------------------------------------------------------

    fn solve_origin_legacy(
        &self,
        origin: OriginCell,
        view: &GenerationView,
        occupancy_masks: &[&StructureOccupancyMask],
        mut rng: ChunkRandom,
        pop_seed: i64,
    ) -> Result<DecorationOriginResult, WorldgenError> {
        let mut origin_biomes: Vec<u32> = Vec::with_capacity(8);
        let mut origin_biomes_complete = false;
        if let Some(snap) = view.snapshots().get(&(origin.x, origin.z)) {
            if !snap.chunk.biomes.is_empty() && snap.chunk.biomes.len() >= snap.chunk.subchunks.len()
            {
                origin_biomes_complete = true;
                for storage in &snap.chunk.biomes {
                    match storage {
                        PalettedBiomeStorage::Single(id) => {
                            if !origin_biomes.contains(id) {
                                origin_biomes.push(*id);
                            }
                        }
                        PalettedBiomeStorage::Paletted { palette, .. } => {
                            for id in palette {
                                if !origin_biomes.contains(id) {
                                    origin_biomes.push(*id);
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut fragments_by_target: BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>> =
            BTreeMap::new();
        let mut raw_writes: Vec<(i32, i32, i32, BlockRuntimeId)> = Vec::new();
        let mut cand_positions: Vec<(i32, i32, i32)> = Vec::with_capacity(64);
        let mut scratch_positions: Vec<(i32, i32, i32)> = Vec::with_capacity(64);
        let mut placed_non_ore: HashMap<(i32, i32, i32), BlockRuntimeId> =
            HashMap::with_capacity(256);
        let mut surface_top: HashMap<(i32, i32), (i32, BlockRuntimeId)> =
            HashMap::with_capacity(128);
        let water_id = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
        let grass_id = BlockRuntimeId(resolve_or_register_default("minecraft:grass_block"));
        let dirt_id = BlockRuntimeId(resolve_or_register_default("minecraft:dirt"));
        let sand_id = BlockRuntimeId(resolve_or_register_default("minecraft:sand"));
        let gravel_id = BlockRuntimeId(resolve_or_register_default("minecraft:gravel"));
        let clay_id = BlockRuntimeId(resolve_or_register_default("minecraft:clay"));
        let moss_id = BlockRuntimeId(resolve_or_register_default("minecraft:moss_block"));

        for spec in &self.catalog.features {
            if origin_biomes_complete
                && !spec.allowed_biomes.is_empty()
                && !spec.allowed_biomes.iter().any(|b| origin_biomes.contains(b))
            {
                continue;
            }

            rng.set_decorator_seed(pop_seed, spec.feature_ordinal as i32, spec.step as i32);

            let feature_type = spec.step.to_feature_type();
            let extent = self.extent_registry.extent_of(feature_type).clone();
            let write_r = extent.write_radius_chunks as i32;
            let max_writes_per_cand = extent.max_writes_per_candidate as usize;

            if matches!(spec.action, FeatureAction::FreezeTopLayer) {
                cand_positions.clear();
                cand_positions.push((origin.x * 16, 0, origin.z * 16));
            } else {
                evaluate_placements_into(
                    &spec.modifiers,
                    origin.x,
                    origin.z,
                    self.min_y,
                    self.max_y,
                    &mut rng,
                    view,
                    &mut cand_positions,
                    &mut scratch_positions,
                )?;
            }

            if cand_positions.is_empty() {
                continue;
            }

            raw_writes.clear();
            for &(wx, wy, wz) in &cand_positions {
                if !spec.allowed_biomes.is_empty() {
                    let sy = wy.clamp(self.min_y, self.max_y);
                    let biome_here = view_biome(view, wx, sy, wz)?;
                    if !spec.allowed_biomes.contains(&biome_here) {
                        continue;
                    }
                }
                if !matches!(
                    spec.action,
                    FeatureAction::Ore(_)
                        | FeatureAction::FreezeTopLayer
                        | FeatureAction::Spring(_)
                ) && occupancy_masks.iter().any(|m| m.contains(wx, wy, wz))
                {
                    continue;
                }

                let start_len = raw_writes.len();
                match &spec.action {
                    FeatureAction::Ore(cfg) => {
                        place_ore_vein(cfg, wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::Tree(species) => {
                        if !placed_non_ore.contains_key(&(wx, wy, wz)) {
                            place_tree_feature(*species, wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                        }
                    }
                    FeatureAction::WeightedTree(choices) => {
                        if !placed_non_ore.contains_key(&(wx, wy, wz)) {
                            if let Some(species) = pick_weighted_tree(choices, &mut rng) {
                                place_tree_feature(
                                    species,
                                    wx,
                                    wy,
                                    wz,
                                    &mut rng,
                                    view,
                                    &mut raw_writes,
                                )?;
                            }
                        }
                    }
                    FeatureAction::Patch(cfg) => {
                        place_random_patch(cfg, wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::Disk {
                        state,
                        radius,
                        half_height,
                    } => {
                        place_disk(*state, *radius, *half_height, wx, wy, wz, view, &mut raw_writes)?;
                    }
                    FeatureAction::Lake { fluid, barrier } => {
                        place_lake(
                            *fluid,
                            *barrier,
                            wx,
                            wy,
                            wz,
                            &mut rng,
                            view,
                            occupancy_masks,
                            &mut raw_writes,
                        )?;
                    }
                    FeatureAction::Spring(fluid) => {
                        place_spring(*fluid, wx, wy, wz, view, &mut raw_writes)?;
                    }
                    FeatureAction::Geode => {
                        place_geode(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::BasaltColumn => {
                        place_basalt_columns(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::GlowstoneBlob => {
                        place_glowstone_cluster(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::IceSpike => {
                        place_ice_spike(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::ForestRock => {
                        place_forest_rock(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::LushCavePatch => {
                        place_lush_cave_patch(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::DripstoneCluster => {
                        place_dripstone_cluster(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::Dungeon => {
                        place_monster_dungeon(wx, wy, wz, &mut rng, view, &mut raw_writes)?;
                    }
                    FeatureAction::FreezeTopLayer => {
                        apply_freeze_top_layer_with_overrides(
                            origin.x,
                            origin.z,
                            view,
                            &self.catalog.cold_biome_ids,
                            &surface_top,
                            &mut raw_writes,
                        )?;
                    }
                }
                if raw_writes.len().saturating_sub(start_len) > max_writes_per_cand {
                    raw_writes.truncate(start_len + max_writes_per_cand);
                }
            }

            if raw_writes.is_empty() {
                continue;
            }

            let is_non_ore =
                !matches!(spec.action, FeatureAction::Ore(_) | FeatureAction::Spring(_));
            let is_patch = matches!(spec.action, FeatureAction::Patch(_));
            let is_freeze = matches!(spec.action, FeatureAction::FreezeTopLayer);
            let is_underwater_patch = matches!(
                &spec.action,
                FeatureAction::Patch(cfg) if cfg.allow_underwater || cfg.water_surface
            );

            let feature_id = FeatureId {
                generator_fingerprint: self.generator_fingerprint,
                dimension: self.dimension.numeric_id(),
                stage: GenerationStage::Decoration,
                feature_type,
                origin,
                candidate_ordinal: checked_ordinal(spec.feature_ordinal as usize)?,
            };

            let mut per_target: BTreeMap<(i32, i32), Vec<FragmentBlockWrite>> = BTreeMap::new();
            for &(wx, wy, wz, block) in &raw_writes {
                if wy < self.min_y || wy > self.max_y {
                    continue;
                }
                let tcx = wx.div_euclid(16);
                let tcz = wz.div_euclid(16);
                if (tcx - origin.x).abs() > write_r || (tcz - origin.z).abs() > write_r {
                    continue;
                }
                if occupancy_masks.iter().any(|m| m.contains(wx, wy, wz)) {
                    continue;
                }
                if is_patch {
                    if placed_non_ore.contains_key(&(wx, wy, wz)) {
                        continue;
                    }
                    if let Some(&below_ov) = placed_non_ore.get(&(wx, wy - 1, wz)) {
                        let ok_below = if is_underwater_patch {
                            below_ov == water_id
                                || below_ov == sand_id
                                || below_ov == dirt_id
                                || below_ov == clay_id
                                || below_ov == gravel_id
                        } else {
                            below_ov == grass_id
                                || below_ov == dirt_id
                                || below_ov == sand_id
                                || below_ov == moss_id
                        };
                        if !ok_below {
                            continue;
                        }
                    }
                } else if is_freeze && placed_non_ore.contains_key(&(wx, wy, wz)) {
                    continue;
                }
                if is_non_ore {
                    placed_non_ore.insert((wx, wy, wz), block);
                    surface_top
                        .entry((wx, wz))
                        .and_modify(|e| {
                            if wy >= e.0 {
                                *e = (wy, block);
                            }
                        })
                        .or_insert((wy, block));
                }
                per_target
                    .entry((tcx, tcz))
                    .or_default()
                    .push(FragmentBlockWrite {
                        local_x: wx.rem_euclid(16) as u8,
                        y: wy,
                        local_z: wz.rem_euclid(16) as u8,
                        runtime_id: block.0,
                        layer: 0,
                    });
            }

            for ((tcx, tcz), writes) in per_target {
                let target_frags = fragments_by_target.entry((tcx, tcz)).or_default();
                let part_index = target_frags.len() as u32;
                target_frags.push(ChunkFragmentPayload {
                    fragment_id: FragmentId {
                        feature: feature_id,
                        target_x: tcx,
                        target_z: tcz,
                        part_index,
                    },
                    writes,
                });
            }
        }

        let manifest_digest = compute_decoration_digest(origin, &fragments_by_target);
        Ok(DecorationOriginResult {
            origin,
            fragments_by_target,
            manifest_digest,
        })
    }
}

/// 供测试：`DecorationStep` → `FeatureType` 映射（数据驱动路径统一使用）。
pub fn step_feature_type(step: DecorationStep) -> sc_world::generation::identity::FeatureType {
    step.to_feature_type()
}

fn pick_weighted_tree(choices: &[(u32, TreeSpecies)], rng: &mut ChunkRandom) -> Option<TreeSpecies> {
    if choices.is_empty() {
        return None;
    }
    let total: u32 = choices.iter().map(|(w, _)| (*w).max(1)).sum();
    let mut roll = rng.next_i32_bound(total.max(1) as i32) as u32;
    for &(w, sp) in choices {
        let weight = w.max(1);
        if roll < weight {
            return Some(sp);
        }
        roll -= weight;
    }
    choices.last().map(|(_, sp)| *sp)
}

fn compute_decoration_digest(
    origin: OriginCell,
    frags: &BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>>,
) -> u64 {
    let mut h = 0x4445_434F_5230_0000u64 ^ (origin.x as u64).wrapping_mul(0x9E37_79B9);
    h ^= (origin.z as u64).rotate_left(17);
    for ((tx, tz), list) in frags {
        h = h.wrapping_mul(0x1000_0000_01B3) ^ (*tx as u64);
        h = h.wrapping_mul(0x1000_0000_01B3) ^ (*tz as u64);
        h = h.wrapping_mul(0x1000_0000_01B3) ^ (list.len() as u64);
    }
    h
}
