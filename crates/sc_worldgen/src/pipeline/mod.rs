//! 三层世界生成调度管线、Worker 暂存池与 `sc_world::storage::WorldGenerator` 过渡桥接。
//!
//! Three-layer scheduling, thread-local scratch pools, and host compatibility shims.

pub mod orchestrator;
pub mod scratch;
pub mod timing;

pub use orchestrator::{ThreeLayerLocalOrchestrator, ThreeLayerTargetBundle};
pub use scratch::{ScratchBuffer, ScratchGuard, ScratchPool};
pub use timing::{StageScope, StageTimingSnapshot, StageTimings};

use std::sync::Arc;

use sc_world::chunk::{BlockRuntimeId, Chunk};
use sc_world::generation::descriptor::GeneratorDescriptor;
use sc_world::generation::identity::OriginCell;
use sc_world::generation::pipeline::{OccupancyAabb, StageOriginOutput, ThreeLayerRegionDriver};
use sc_world::generation::view::{BaseSnapshot, GenerationView};
use sc_world::storage::{
    ChunkGenerationRequest, ChunkKey, GeneratedChunk, WorldGenerator, WorldStorageError,
};

use crate::biome::find_spawn_xz;
use crate::block_map::BuiltinBlockIds;
use crate::density::ChunkNoiseSampler;
use crate::layer1_base::BaseLayerGenerator;
use crate::layer2_structure::{
    is_structure_biome_eligible, ChunkBeardifier, CompiledJigsawLibrary, StructureBoundingBox,
    StructureLayerSolver, StructureOccupancyMask, StructurePlanner,
};
use crate::layer3_decoration::{CompiledFeatureCatalog, DecorationLayerSolver, DecorationScope};
use crate::noise::SeededNoiseBank;
use crate::pack::loader::CompiledWorldgen;

/// 完整三层世界生成器（Base + Structure + Decoration），在兼容 `WorldGenerator` 接口的同时
/// 暴露 `layer1/layer2/layer3/orchestrator` 供 Phase 5 `RegionOwner` 异步流水线直接调度。
#[derive(Clone, Debug)]
pub struct BuiltinWorldGenerator {
    compiled: CompiledWorldgen,
    seed: i64,
    descriptor: GeneratorDescriptor,
    blocks: BuiltinBlockIds,
    noise_bank: Arc<SeededNoiseBank>,
    scratch_pool: Arc<ScratchPool>,
    layer1: Arc<BaseLayerGenerator>,
    layer2: Arc<StructureLayerSolver>,
    layer3: Arc<DecorationLayerSolver>,
    orchestrator: Arc<ThreeLayerLocalOrchestrator>,
    timings: Arc<StageTimings>,
}

impl BuiltinWorldGenerator {
    /// 绑定已编译世界生成定义与种子（生产默认：装饰按邻域聚合）。
    pub fn new(compiled: &CompiledWorldgen, seed: i64) -> Self {
        Self::new_with_scope(compiled, seed, DecorationScope::Neighborhood)
    }

    /// 绑定已编译世界生成定义与种子，并指定装饰聚合范围。
    ///
    /// `DecorationScope::CenterOnly` 仅用于与 PumpkinMC 单区块特征流程逐位对拍。
    pub fn new_with_scope(
        compiled: &CompiledWorldgen,
        seed: i64,
        decoration_scope: DecorationScope,
    ) -> Self {
        let registry_fp = compiled
            .pack_assets()
            .map(|a| a.biome_ids.len() as u64)
            .unwrap_or(0);
        let descriptor = compiled.descriptor(seed, registry_fp);
        let noise_bank = Arc::new(
            compiled
                .build_noise_bank(seed)
                .expect("compiled worldgen must bind all referenced noises"),
        );
        let max_workers = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1).max(2))
            .unwrap_or(4);
        let scratch_pool = Arc::new(ScratchPool::new(Arc::clone(compiled.plan()), max_workers * 2));
        let layer1 = Arc::new(BaseLayerGenerator::new(
            compiled.clone(),
            seed,
            Arc::clone(&noise_bank),
            Arc::clone(&scratch_pool),
        ));
        let dim = &compiled.settings().dimension;
        let (
            pack_sets,
            pack_feature_rules,
            pack_placed_features,
            pack_configured_features,
            pack_worldgen_biomes,
            pack_block_tags,
            jigsaw,
            biome_ids,
        ) = match compiled.pack_assets() {
            Some(a) => (
                &a.structure_sets,
                &a.feature_rules,
                &a.placed_features,
                &a.configured_features,
                &a.worldgen_biomes,
                &a.block_tags,
                a.jigsaw.clone(),
                a.biome_ids.clone(),
            ),
            None => (
                &DEFAULT_EMPTY_MAP,
                &DEFAULT_EMPTY_MAP,
                &DEFAULT_EMPTY_MAP,
                &DEFAULT_EMPTY_MAP,
                &DEFAULT_EMPTY_MAP,
                &DEFAULT_EMPTY_MAP,
                CompiledJigsawLibrary::default(),
                crate::schema::java_to_bedrock_map::BiomeIdRegistry::default(),
            ),
        };
        let planner = StructurePlanner::build(seed, dim.dimension, pack_sets);
        let layer2 = Arc::new(StructureLayerSolver {
            dimension: dim.dimension,
            generator_fingerprint: descriptor.fingerprint(),
            min_y: dim.min_y,
            max_y: dim.max_y_inclusive(),
            sea_level: dim.sea_level,
            planner,
            jigsaw,
            biome_ids: biome_ids.clone(),
        });
        let feature_catalog = CompiledFeatureCatalog::build_with_data(
            dim.dimension,
            &biome_ids,
            pack_feature_rules,
            pack_placed_features,
            pack_configured_features,
            pack_worldgen_biomes,
            pack_block_tags,
        );
        let vanilla_structures = Arc::new(
            crate::layer2_structure::vanilla::VanillaStructureEngine::new(
                seed,
                dim.dimension,
                dim.min_y,
                dim.sea_level,
            ),
        );
        let layer1_for_biomes = Arc::clone(&layer1);
        let biome_sampler: crate::layer3_decoration::solver::BiomeNameSampler =
            Arc::new(move |wx, wy, wz| {
                layer1_for_biomes
                    .biome_dense_at(wx, wy, wz)
                    .and_then(|dense| layer1_for_biomes.biome_name_of(dense))
                    .map(str::to_string)
            });
        let layer3 = Arc::new(
            DecorationLayerSolver::new(
                seed,
                dim.dimension,
                descriptor.fingerprint(),
                dim.min_y,
                dim.max_y_inclusive(),
                dim.legacy_random_source,
                feature_catalog,
            )
            .with_vanilla_structures(vanilla_structures, biome_sampler),
        );
        let orchestrator = Arc::new(
            ThreeLayerLocalOrchestrator::new(
                dim.dimension,
                dim.min_y,
                dim.max_y_inclusive(),
                descriptor.fingerprint(),
                1,
                Arc::clone(&layer1),
                Arc::clone(&layer2),
                Arc::clone(&layer3),
            )
            .with_decoration_scope(decoration_scope),
        );
        let timings = Arc::clone(orchestrator.stage_timings());
        Self {
            compiled: compiled.clone(),
            seed,
            descriptor,
            blocks: BuiltinBlockIds::resolve_default(),
            noise_bank,
            scratch_pool,
            layer1,
            layer2,
            layer3,
            orchestrator,
            timings,
        }
    }

    /// 阶段耗时探针（默认关闭；基准/诊断调用 `enable()` 后生效）。
    pub fn stage_timings(&self) -> &Arc<StageTimings> {
        &self.timings
    }

    pub fn compiled(&self) -> &CompiledWorldgen {
        &self.compiled
    }

    pub fn noise_bank(&self) -> &Arc<SeededNoiseBank> {
        &self.noise_bank
    }

    pub fn scratch_pool(&self) -> &Arc<ScratchPool> {
        &self.scratch_pool
    }

    pub fn layer1(&self) -> &Arc<BaseLayerGenerator> {
        &self.layer1
    }

    pub fn layer2(&self) -> &Arc<StructureLayerSolver> {
        &self.layer2
    }

    pub fn layer3(&self) -> &Arc<DecorationLayerSolver> {
        &self.layer3
    }

    pub fn orchestrator(&self) -> &Arc<ThreeLayerLocalOrchestrator> {
        &self.orchestrator
    }

    pub fn seed(&self) -> i64 {
        self.seed
    }

    pub fn descriptor(&self) -> &GeneratorDescriptor {
        &self.descriptor
    }

    /// 按 `noise_settings.spawn_target` 运行与 PumpkinMC 一致的气候径向出生点定位。
    pub fn find_spawn_xz(&self) -> Option<(i32, i32)> {
        let targets = &self.compiled.settings().spec.spawn_target;
        if targets.is_empty() {
            return None;
        }
        let mut scratch = self.scratch_pool.acquire();
        let mut sampler = ChunkNoiseSampler::new(self.compiled.plan(), &self.layer1.noises, &mut scratch);
        find_spawn_xz(targets, &self.layer1.biome_source, &mut sampler)
    }

    /// 定位与 PumpkinMC 一致的气候目标出生点，并校准非水/非岩浆的干爽实体立足高度。
    pub fn find_land_spawn(&self) -> Option<(i32, i32, i32)> {
        let dim = &self.compiled.settings().dimension;
        let max_y = dim.max_y_inclusive();
        if let Some((sx, sz)) = self.find_spawn_xz() {
            let tcx = sx.div_euclid(16);
            let tcz = sz.div_euclid(16);
            let lx = sx.rem_euclid(16) as u8;
            let lz = sz.rem_euclid(16) as u8;
            if let Ok(chunk) = self.generate_three_layer_chunk(tcx, tcz) {
                if let Some(top_y) = chunk.highest_block_at(lx, lz, self.blocks.air) {
                    let top_blk = chunk.block_at(lx, top_y, lz).unwrap_or(self.blocks.air);
                    if top_y >= dim.sea_level
                        && top_blk != self.blocks.water
                        && top_blk != self.blocks.lava
                    {
                        return Some((sx, top_y + 1, sz));
                    }
                }
            }
            for r in 0..=4i32 {
                for dcx in -r..=r {
                    for dcz in -r..=r {
                        if r > 0 && dcx.abs() != r && dcz.abs() != r {
                            continue;
                        }
                        let cx = tcx + dcx;
                        let cz = tcz + dcz;
                        let (chunk, hm) = self.layer1.generate_base_chunk(cx, cz);
                        for clx in (2..14u8).step_by(4) {
                            for clz in (2..14u8).step_by(4) {
                                let top_y = hm[((clx as usize) << 4) | (clz as usize)];
                                if top_y >= dim.sea_level && top_y <= max_y {
                                    let top_blk =
                                        chunk.block_at(clx, top_y, clz).unwrap_or(self.blocks.air);
                                    if top_blk != self.blocks.water
                                        && top_blk != self.blocks.lava
                                        && top_blk != self.blocks.air
                                    {
                                        return Some((
                                            cx * 16 + i32::from(clx),
                                            top_y + 1,
                                            cz * 16 + i32::from(clz),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        for r in 0..=8i32 {
            for cx in -r..=r {
                for cz in -r..=r {
                    if r > 0 && cx.abs() != r && cz.abs() != r {
                        continue;
                    }
                    let (chunk, hm) = self.layer1.generate_base_chunk(cx, cz);
                    for lx in (2..14u8).step_by(4) {
                        for lz in (2..14u8).step_by(4) {
                            let top_y = hm[((lx as usize) << 4) | (lz as usize)];
                            if top_y >= dim.sea_level {
                                let top_blk = chunk.block_at(lx, top_y, lz).unwrap_or(self.blocks.air);
                                if top_blk != self.blocks.water
                                    && top_blk != self.blocks.lava
                                    && top_blk != self.blocks.air
                                {
                                    return Some((
                                        cx * 16 + i32::from(lx),
                                        top_y + 1,
                                        cz * 16 + i32::from(lz),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        Some((0, dim.sea_level + 1, 0))
    }

    /// 生成完整的三层最终区块（Layer 1 Base + Layer 2 Structure + Layer 3 Decoration）。
    pub fn generate_three_layer_chunk(&self, cx: i32, cz: i32) -> Result<Chunk, WorldStorageError> {
        self.orchestrator.generate_chunk(cx, cz)
    }

    /// 构造仅保留群系合法结构的 `Beardifier`，消除无效结构锚点产生的幽灵地形台地/坑洞。
    fn beardifier_for_chunk(&self, cx: i32, cz: i32) -> ChunkBeardifier {
        ChunkBeardifier::for_chunk_filtered(
            &self.layer2.planner,
            cx,
            cz,
            |kind, ax, gy, az| {
                self.layer1
                    .biome_dense_at(ax, gy, az)
                    .and_then(|dense| self.layer1.biome_name_of(dense))
                    .is_none_or(|name| is_structure_biome_eligible(kind, name))
            },
        )
    }

    /// 生成完整的 Layer 1 基础地形区块（注入 `Layer 2a` Beardifier 地形适配，含群系/含水层/矿脉/表面规则/雕琢器）。
    pub fn generate_base_chunk(&self, cx: i32, cz: i32) -> Chunk {
        let beard = self.beardifier_for_chunk(cx, cz);
        self.layer1
            .generate_base_chunk_with_beardifier(cx, cz, &beard)
            .0
    }

    /// 生成不可变 Layer 1 [`BaseSnapshot`]。
    pub fn generate_base_snapshot(&self, world_instance_id: u64, cx: i32, cz: i32) -> Arc<BaseSnapshot> {
        if world_instance_id == 1 {
            return self.orchestrator.get_or_build_base(cx, cz);
        }
        let dim = &self.compiled.settings().dimension;
        let beard = self.beardifier_for_chunk(cx, cz);
        let (chunk, height_map) =
            self.layer1
                .generate_base_chunk_with_beardifier(cx, cz, &beard);
        Arc::new(BaseSnapshot::new(
            dim.dimension.numeric_id(),
            sc_world::chunk::ChunkPosition::new(cx, cz),
            world_instance_id,
            self.descriptor.fingerprint(),
            dim.min_y,
            dim.max_y_inclusive(),
            Arc::new(chunk),
            height_map,
        ))
    }
}

static DEFAULT_EMPTY_MAP: std::collections::BTreeMap<String, Vec<u8>> =
    std::collections::BTreeMap::new();

impl WorldGenerator for BuiltinWorldGenerator {
    fn generate_chunk(&self, request: ChunkGenerationRequest) -> Result<Option<Chunk>, WorldStorageError> {
        Ok(Some(self.generate_three_layer_chunk(
            request.key.position.x,
            request.key.position.z,
        )?))
    }

    fn generate_chunk_with_spillover_bounded(
        &self,
        request: ChunkGenerationRequest,
        _max_spillover_writes: usize,
    ) -> Result<Option<GeneratedChunk>, WorldStorageError> {
        // 拉取式三层协调器已将邻域起源写入当前目标区块，无需重复投递悬空 spillover，避免触发巨型结构写计数上限或顺序依赖。
        let chunk = self.generate_three_layer_chunk(request.key.position.x, request.key.position.z)?;
        Ok(Some(GeneratedChunk {
            chunk,
            spillover: Vec::new(),
        }))
    }

    fn three_layer_driver(&self) -> Option<Arc<dyn ThreeLayerRegionDriver>> {
        Some(Arc::new(self.clone()))
    }
}

impl ThreeLayerRegionDriver for BuiltinWorldGenerator {
    fn generator_fingerprint(&self) -> u64 {
        self.descriptor.fingerprint()
    }

    fn air_block(&self) -> BlockRuntimeId {
        self.blocks.air
    }

    fn prepare_base_snapshot(
        &self,
        world_instance_id: u64,
        key: ChunkKey,
        min_y: i32,
        max_y: i32,
    ) -> Result<Arc<BaseSnapshot>, WorldStorageError> {
        let cx = key.position.x;
        let cz = key.position.z;
        let _scope = StageScope::new(&self.timings, |t| &t.base);
        let beard = self.beardifier_for_chunk(cx, cz);
        let (mut chunk, height_map) = self.layer1.generate_base_chunk_with_beardifier(cx, cz, &beard);
        if chunk.min_y != min_y || chunk.max_y != max_y || chunk.dimension != key.dimension {
            chunk = fit_chunk_to_bounds(chunk, key.dimension, min_y, max_y);
        }
        Ok(Arc::new(BaseSnapshot::new(
            key.dimension,
            key.position,
            world_instance_id,
            self.descriptor.fingerprint(),
            min_y,
            max_y,
            Arc::new(chunk),
            height_map,
        )))
    }

    fn structure_origins_in_halo(&self, cx: i32, cz: i32) -> Vec<(OriginCell, u8)> {
        let mut out = Vec::new();
        for ox in (cx - 2)..=(cx + 2) {
            for oz in (cz - 2)..=(cz + 2) {
                let starts = self.layer2.planner.starts_at_chunk(ox, oz);
                if starts.is_empty() {
                    continue;
                }
                let max_r = starts
                    .iter()
                    .map(|s| s.kind.footprint_radius_chunks())
                    .max()
                    .unwrap_or(0)
                    .max(0) as u8;
                out.push((OriginCell::new(ox, oz), max_r));
            }
        }
        out
    }

    fn solve_structure_origin(
        &self,
        origin: OriginCell,
        view: &GenerationView,
    ) -> Result<StageOriginOutput, WorldStorageError> {
        let _scope = StageScope::new(&self.timings, |t| &t.structure);
        let res = self
            .layer2
            .solve_origin(origin, view)
            .map_err(|e| WorldStorageError::backend(format!("layer2: {e}")))?;
        let occupancy_by_target = res
            .occupancy_by_target
            .into_iter()
            .map(|(k, mask)| {
                let boxes = mask
                    .boxes
                    .into_iter()
                    .map(|b| OccupancyAabb {
                        min_x: b.min_x,
                        min_y: b.min_y,
                        min_z: b.min_z,
                        max_x: b.max_x,
                        max_y: b.max_y,
                        max_z: b.max_z,
                    })
                    .collect();
                (k, boxes)
            })
            .collect();
        Ok(StageOriginOutput {
            origin: res.origin,
            manifest_digest: res.manifest_digest,
            fragments_by_target: res.fragments_by_target,
            occupancy_by_target,
        })
    }

    fn solve_decoration_origin(
        &self,
        origin: OriginCell,
        view: &GenerationView,
        occupancy_boxes: &[OccupancyAabb],
    ) -> Result<StageOriginOutput, WorldStorageError> {
        let _scope = StageScope::new(&self.timings, |t| &t.decoration);
        let mask = StructureOccupancyMask {
            boxes: occupancy_boxes
                .iter()
                .map(|b| StructureBoundingBox {
                    min_x: b.min_x,
                    min_y: b.min_y,
                    min_z: b.min_z,
                    max_x: b.max_x,
                    max_y: b.max_y,
                    max_z: b.max_z,
                })
                .collect(),
        };
        let masks = [&mask];
        let res = self
            .layer3
            .solve_origin(origin, view, &masks)
            .map_err(|e| WorldStorageError::backend(format!("layer3: {e}")))?;
        Ok(StageOriginOutput {
            origin: res.origin,
            manifest_digest: res.manifest_digest,
            fragments_by_target: res.fragments_by_target,
            occupancy_by_target: std::collections::BTreeMap::new(),
        })
    }

    fn decoration_depends_on_occupancy(&self) -> bool {
        self.layer3.catalog.vanilla.is_none()
    }
}

/// Adapts a generated base chunk from its noise column bounds to the hosting dimension's
/// vertical bounds (for example, padding End terrain `[0, 127]` to `[0, 255]` with empty air
/// subchunks and clamped top/bottom 3D biome sections).
fn fit_chunk_to_bounds(source: Chunk, target_dimension: i32, min_y: i32, max_y: i32) -> Chunk {
    if source.min_y == min_y && source.max_y == max_y && source.dimension == target_dimension {
        return source;
    }
    let mut out = Chunk::empty(source.position, target_dimension, min_y, max_y);
    let dst_count = out.subchunks.len();
    let dst_first_sy = min_y.div_euclid(sc_world::chunk::SUBCHUNK_SIZE);
    let src_first_sy = source.min_y.div_euclid(sc_world::chunk::SUBCHUNK_SIZE);
    let src_biomes = source.biomes;
    for sc in source.subchunks {
        let sy = i32::from(sc.index.y);
        let dst_idx = sy - dst_first_sy;
        if dst_idx >= 0 && (dst_idx as usize) < dst_count {
            out.subchunks[dst_idx as usize] = sc;
        }
    }
    if !src_biomes.is_empty() && dst_count > 0 {
        let mut out_biomes = Vec::with_capacity(dst_count);
        for dst_sc in &out.subchunks {
            let sy = i32::from(dst_sc.index.y);
            let rel = sy - src_first_sy;
            let biome = if rel < 0 {
                src_biomes.first()
            } else if (rel as usize) >= src_biomes.len() {
                src_biomes.last()
            } else {
                src_biomes.get(rel as usize)
            };
            if let Some(b) = biome {
                out_biomes.push(b.clone());
            }
        }
        out.biomes = out_biomes;
    }
    out.block_entities = source.block_entities;
    out.data_3d_heightmap = source.data_3d_heightmap;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_world::chunk::{ChunkPosition, PalettedBiomeStorage};

    #[test]
    fn fit_chunk_to_bounds_pads_end_column_to_full_dimension_height() {
        let mut src = Chunk::empty(ChunkPosition::new(6, 0), 2, 0, 127);
        src.set_block_at(0, 4, 48, 0, BlockRuntimeId(49));
        src.biomes = vec![PalettedBiomeStorage::single(9); src.subchunks.len()];

        let fitted = fit_chunk_to_bounds(src, 2, 0, 255);
        assert_eq!((fitted.min_y, fitted.max_y), (0, 255));
        assert_eq!(fitted.subchunks.len(), 16);
        assert_eq!(fitted.biomes.len(), 16);
        assert_eq!(fitted.block_at_layer(0, 4, 48, 0), Some(BlockRuntimeId(49)));
        assert_eq!(fitted.biomes[15], PalettedBiomeStorage::single(9));
    }
}
