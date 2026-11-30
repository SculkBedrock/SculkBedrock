//! 第二层 Terrain-Aware 求解器（Layer 2b）：检验 `GenerationView` 邻域依赖、跨区块拆片与强制 Seal。

use std::collections::BTreeMap;

use sc_world::chunk::ChunkPosition;
use sc_world::generation::error::GenerationContractError;
use sc_world::generation::identity::{
    checked_ordinal, FeatureId, FeatureType, FragmentId, GenerationStage, OriginCell,
};
use sc_world::generation::owner::{ChunkFragmentPayload, FragmentBlockWrite};
use sc_world::generation::view::GenerationView;

use crate::config::DimensionKind;
use crate::error::WorldgenError;
use crate::layer2_structure::jigsaw::CompiledJigsawLibrary;
use crate::layer2_structure::pieces::{classic, complex, PieceCollector, StructureBoundingBox};
use crate::layer2_structure::placement::{PlannedStructureStart, StructureKind, StructurePlanner};
use crate::schema::java_to_bedrock_map::{bedrock_biome_to_java, BiomeIdRegistry};

/// 目标区块上的结构物理占用区掩码，传递给 Layer 3 避免在建筑物内部插树/生湖。
#[derive(Clone, Debug, Default)]
pub struct StructureOccupancyMask {
    pub boxes: Vec<StructureBoundingBox>,
}

impl StructureOccupancyMask {
    #[inline]
    pub fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        self.boxes.iter().any(|b| b.contains(x, y, z))
    }

    pub fn merge_from(&mut self, other: &StructureOccupancyMask) {
        self.boxes.extend_from_slice(&other.boxes);
    }
}

/// 单个结构 OriginCell 求解后按目标区块投影的产物。
#[derive(Clone, Debug)]
pub struct StructureOriginResult {
    pub origin: OriginCell,
    /// 目标区块 `(target_x, target_z) -> fragments`
    pub fragments_by_target: BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>>,
    /// 目标区块 `(target_x, target_z) -> occupancy mask`
    pub occupancy_by_target: BTreeMap<(i32, i32), StructureOccupancyMask>,
    pub manifest_digest: u64,
}

/// Layer 2b 结构求解器（无共享锁，依赖只读 `GenerationView`）。
#[derive(Debug)]
pub struct StructureLayerSolver {
    pub dimension: DimensionKind,
    pub generator_fingerprint: u64,
    pub min_y: i32,
    pub max_y: i32,
    pub sea_level: i32,
    pub planner: StructurePlanner,
    pub jigsaw: CompiledJigsawLibrary,
    pub biome_ids: BiomeIdRegistry,
}

impl StructureLayerSolver {
    /// 针对单个源单元格 `origin` 求解其所负责的所有结构（缺任意脚印邻块 `BaseSnapshot` 立即返回 `MissingDependency`）。
    pub fn solve_origin(
        &self,
        origin: OriginCell,
        view: &GenerationView,
    ) -> Result<StructureOriginResult, WorldgenError> {
        let starts = self.planner.starts_at_chunk(origin.x, origin.z);
        let mut fragments_by_target: BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>> = BTreeMap::new();
        let mut occupancy_by_target: BTreeMap<(i32, i32), StructureOccupancyMask> = BTreeMap::new();

        if starts.is_empty() {
            return Ok(StructureOriginResult {
                origin,
                fragments_by_target,
                occupancy_by_target,
                manifest_digest: hash_origin_empty(origin, self.generator_fingerprint),
            });
        }

        // 先对最大半径做 GenerationView 严格缺块校验，绝不回退或静默空气
        let max_radius = starts
            .iter()
            .map(|s| s.kind.footprint_radius_chunks())
            .max()
            .unwrap_or(0);
        for dx in -max_radius..=max_radius {
            for dz in -max_radius..=max_radius {
                let wx = (origin.x + dx) * 16;
                let wz = (origin.z + dz) * 16;
                if let Err(err) = view.surface_height_at(wx, wz) {
                    return match err {
                        GenerationContractError::MissingDependency {
                            chunk_x, chunk_z, ..
                        } => Err(WorldgenError::MissingDependency {
                            stage: "structure",
                            chunk: ChunkPosition::new(chunk_x, chunk_z),
                        }),
                        other => Err(WorldgenError::ExtentViolation(other)),
                    };
                }
            }
        }

        for (ord_idx, start) in starts.iter().enumerate() {
            let ax = start.anchor_chunk.x * 16 + 8;
            let az = start.anchor_chunk.z * 16 + 8;
            let surface_y = view.surface_height_at(ax, az)?;
            let check_y = if start.kind == StructureKind::AncientCity {
                start.nominal_y_hint
            } else {
                surface_y
            };
            let anchor_biome_id = view.biome_at(ax, check_y, az)?;
            if !self.is_biome_eligible(start.kind, anchor_biome_id) {
                continue;
            }

            let mut collector = PieceCollector::default();
            self.assemble_structure(start, ax, surface_y, az, view, &mut collector)?;
            if collector.writes.is_empty() {
                continue;
            }

            let feature_type = map_structure_to_feature_type(start.kind);
            let feature_id = FeatureId {
                generator_fingerprint: self.generator_fingerprint,
                dimension: self.dimension.numeric_id(),
                stage: GenerationStage::Structure,
                feature_type,
                origin,
                candidate_ordinal: checked_ordinal(ord_idx)?,
            };

            let mut per_target_writes: BTreeMap<(i32, i32), Vec<FragmentBlockWrite>> = BTreeMap::new();
            for (wx, wy, wz, block) in collector.writes {
                if wy < self.min_y || wy > self.max_y {
                    continue;
                }
                let tcx = wx.div_euclid(16);
                let tcz = wz.div_euclid(16);
                let lx = wx.rem_euclid(16) as u8;
                let lz = wz.rem_euclid(16) as u8;
                per_target_writes
                    .entry((tcx, tcz))
                    .or_default()
                    .push(FragmentBlockWrite {
                        local_x: lx,
                        y: wy,
                        local_z: lz,
                        runtime_id: block.0,
                        layer: 0,
                    });
            }

            for ((tcx, tcz), writes) in per_target_writes {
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
                let mask = occupancy_by_target.entry((tcx, tcz)).or_default();
                for bx in &collector.boxes {
                    if bx.intersects_chunk(tcx, tcz) {
                        mask.boxes.push(*bx);
                    }
                }
            }
        }

        let manifest_digest = compute_manifest_digest(origin, &fragments_by_target);
        Ok(StructureOriginResult {
            origin,
            fragments_by_target,
            occupancy_by_target,
            manifest_digest,
        })
    }

    pub fn is_biome_name_eligible(&self, kind: StructureKind, name: &str) -> bool {
        is_structure_biome_eligible(kind, name)
    }

    fn is_biome_eligible(&self, kind: StructureKind, biome_id: u32) -> bool {
        let Some(name) = self.biome_ids.name_of(biome_id) else {
            return true;
        };
        is_structure_biome_eligible(kind, name)
    }

    fn assemble_structure(
        &self,
        start: &PlannedStructureStart,
        ax: i32,
        surface_y: i32,
        az: i32,
        view: &GenerationView,
        out: &mut PieceCollector,
    ) -> Result<(), WorldgenError> {
        let base_y = match start.kind {
            StructureKind::AncientCity => -51,
            StructureKind::Stronghold => 12,
            StructureKind::TrialChambers => -18,
            StructureKind::Mineshaft => 24,
            StructureKind::TrailRuins => (surface_y - 6).max(32),
            StructureKind::OceanMonument => 36,
            StructureKind::BuriedTreasure => (surface_y - 3).max(self.min_y + 4),
            StructureKind::NetherFortress | StructureKind::BastionRemnant | StructureKind::NetherFossil => {
                surface_y.clamp(34, 88)
            }
            StructureKind::EndCity => surface_y.max(58),
            _ => surface_y.max(self.sea_level),
        };

        // 若包内显式挂载了该结构的展开模板（如 vanilla structures .mcstructure），优先拼装 Jigsaw
        let jigsaw_writes =
            self.jigsaw
                .try_assemble_root(&start.structure_id, ax, base_y, az, start.start_seed);
        if !jigsaw_writes.is_empty() {
            for (wx, wy, wz, b) in jigsaw_writes {
                out.set(wx, wy, wz, b);
            }
            out.register_box(ax - 12, base_y - 4, az - 12, ax + 12, base_y + 16, az + 12);
            return Ok(());
        }

        let biome_id = view.biome_at(ax, surface_y, az)?;
        let is_desert = self
            .biome_ids
            .name_of(biome_id)
            .is_some_and(|n| n.contains("desert"));

        match start.kind {
            StructureKind::DesertWell => classic::build_desert_well(out, ax, base_y, az),
            StructureKind::DesertPyramid => classic::build_desert_pyramid(out, ax, base_y, az),
            StructureKind::SwampHut => classic::build_swamp_hut(out, ax, base_y, az),
            StructureKind::JungleTemple => classic::build_jungle_temple(out, ax, base_y, az),
            StructureKind::Igloo => classic::build_igloo(out, ax, base_y, az),
            StructureKind::RuinedPortal => classic::build_ruined_portal(out, ax, base_y, az),
            StructureKind::Shipwreck => classic::build_shipwreck(out, ax, base_y.min(self.sea_level - 2), az),
            StructureKind::OceanRuin => classic::build_ocean_ruin(out, ax, base_y.min(self.sea_level - 2), az),
            StructureKind::BuriedTreasure => classic::build_buried_treasure(out, ax, base_y, az),
            StructureKind::NetherFossil => classic::build_nether_fossil(out, ax, base_y, az),
            StructureKind::Village => {
                let surface_fn = |x: i32, z: i32| -> i32 {
                    view.surface_height_at(x, z).unwrap_or(base_y)
                };
                complex::build_village(out, ax, az, &surface_fn, start.start_seed, is_desert);
            }
            StructureKind::PillagerOutpost => complex::build_pillager_outpost(out, ax, base_y, az),
            StructureKind::OceanMonument => complex::build_ocean_monument(out, ax, base_y, az),
            StructureKind::WoodlandMansion => complex::build_woodland_mansion(out, ax, base_y, az),
            StructureKind::Mineshaft => complex::build_mineshaft(out, ax, base_y, az, start.start_seed),
            StructureKind::Stronghold => complex::build_stronghold(out, ax, base_y, az),
            StructureKind::TrailRuins => complex::build_trail_ruins(out, ax, base_y, az),
            StructureKind::AncientCity => complex::build_ancient_city(out, ax, base_y, az),
            StructureKind::TrialChambers => complex::build_trial_chambers(out, ax, base_y, az),
            StructureKind::NetherFortress => complex::build_nether_fortress(out, ax, base_y, az),
            StructureKind::BastionRemnant => complex::build_bastion_remnant(out, ax, base_y, az),
            StructureKind::EndCity => complex::build_end_city(out, ax, base_y, az),
        }
        Ok(())
    }
}

/// 判断给定群系名称（Java 或 Bedrock 命名皆可）是否允许放置指定结构类型。
pub fn is_structure_biome_eligible(kind: StructureKind, name: &str) -> bool {
    let normalized = bedrock_biome_to_java(name);
    let lower = normalized.to_ascii_lowercase();
    match kind {
        StructureKind::DesertWell | StructureKind::DesertPyramid => lower.contains("desert"),
        StructureKind::JungleTemple => lower.contains("jungle") && !lower.contains("sparse"),
        StructureKind::SwampHut => lower.contains("swamp") && !lower.contains("mangrove"),
        StructureKind::Igloo => lower.contains("snowy_plains") || lower.contains("snowy_taiga") || lower.contains("snowy_slopes"),
        StructureKind::OceanMonument => lower.contains("deep") && lower.contains("ocean"),
        StructureKind::WoodlandMansion => lower.contains("dark_forest"),
        StructureKind::AncientCity => lower.contains("deep_dark"),
        StructureKind::Village | StructureKind::PillagerOutpost => {
            !lower.contains("old_growth")
                && !lower.contains("ocean")
                && !lower.contains("river")
                && (lower.contains("plains")
                    || lower.contains("desert")
                    || lower.contains("savanna")
                    || lower.contains("taiga")
                    || lower.contains("meadow"))
        }
        StructureKind::Shipwreck => lower.contains("ocean") || lower.contains("beach"),
        StructureKind::OceanRuin => lower.contains("ocean"),
        StructureKind::BuriedTreasure => lower.contains("beach") || lower.contains("stony_shore"),
        StructureKind::TrailRuins => {
            lower.contains("taiga") || lower.contains("jungle") || lower.contains("birch")
        }
        StructureKind::TrialChambers => !lower.contains("deep_dark"),
        StructureKind::RuinedPortal
        | StructureKind::Mineshaft
        | StructureKind::Stronghold
        | StructureKind::NetherFortress
        | StructureKind::BastionRemnant => true,
        StructureKind::NetherFossil => lower.contains("soul_sand") || lower.contains("soulsand"),
        StructureKind::EndCity => !lower.contains("small_end_islands"),
    }
}

fn map_structure_to_feature_type(kind: StructureKind) -> FeatureType {
    match kind {
        StructureKind::DesertWell => FeatureType::DesertWell,
        StructureKind::SwampHut => FeatureType::SwampHut,
        StructureKind::Village => FeatureType::Village,
        StructureKind::Stronghold => FeatureType::Stronghold,
        StructureKind::OceanMonument => FeatureType::Monument,
        StructureKind::WoodlandMansion => FeatureType::Mansion,
        StructureKind::AncientCity => FeatureType::AncientCity,
        StructureKind::TrialChambers => FeatureType::TrialChambers,
        _ => FeatureType::RegionalStructure,
    }
}

fn hash_origin_empty(origin: OriginCell, fp: u64) -> u64 {
    let mut h = fp ^ 0x5354_5255_4354_3030;
    h ^= (origin.x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= (origin.z as u64).rotate_left(19);
    h
}

fn compute_manifest_digest(
    origin: OriginCell,
    frags: &BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>>,
) -> u64 {
    let mut h = hash_origin_empty(origin, 0xCAFE_BEEF);
    for ((tx, tz), list) in frags {
        h = h.wrapping_mul(0x1000_0000_01B3) ^ (*tx as u64);
        h = h.wrapping_mul(0x1000_0000_01B3) ^ (*tz as u64);
        h = h.wrapping_mul(0x1000_0000_01B3) ^ (list.len() as u64);
    }
    h
}
