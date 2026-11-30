//! 编译期版本包 `biome_features.json` / `feature_rules/` / Java `placed_feature` 适配与原版各群系完整装饰表。

use std::collections::{BTreeMap, HashMap};

use sc_world::block_dictionary::resolve_or_register_default;
use sc_world::chunk::BlockRuntimeId;
use serde_json::Value;

use crate::config::DimensionKind;
use crate::layer3_decoration::features::{
    deepslate_ore_replaceables, netherrack_ore_replaceables, stone_ore_replaceables,
    OreFeatureConfig, OreReplaceTarget, RandomPatchConfig, TreeSpecies,
};
use crate::layer3_decoration::placement::{HeightDistribution, HeightmapKind, PlacementModifier};
use crate::layer3_decoration::step::DecorationStep;
use crate::schema::java_to_bedrock_map::BiomeIdRegistry;

#[derive(Clone, Debug)]
pub enum FeatureAction {
    Ore(OreFeatureConfig),
    Tree(TreeSpecies),
    WeightedTree(Vec<(u32, TreeSpecies)>),
    Patch(RandomPatchConfig),
    Disk { state: BlockRuntimeId, radius: i32, half_height: i32 },
    Lake { fluid: BlockRuntimeId, barrier: BlockRuntimeId },
    Spring(BlockRuntimeId),
    Geode,
    BasaltColumn,
    GlowstoneBlob,
    IceSpike,
    ForestRock,
    LushCavePatch,
    DripstoneCluster,
    Dungeon,
    FreezeTopLayer,
}

#[derive(Clone, Debug)]
pub struct PlacedFeatureSpec {
    pub id: String,
    pub step: DecorationStep,
    pub feature_ordinal: u32,
    pub modifiers: Vec<PlacementModifier>,
    pub action: FeatureAction,
    /// 允许出现的生物群系 Bedrock 数字 ID 列表；空集合表示全局适用（如矿物/湖/泉）。
    pub allowed_biomes: Vec<u32>,
}

/// 维度内编译期准备完毕的全部有序特征集合 + 寒冷结冰群系清单。
#[derive(Clone, Debug)]
pub struct CompiledFeatureCatalog {
    pub features: Vec<PlacedFeatureSpec>,
    pub cold_biome_ids: Vec<u32>,
    pub loaded_pack_rule_count: usize,
    /// 数据驱动目录（版本包提供 `placed_feature` + `biome` 时存在）。
    pub vanilla: Option<std::sync::Arc<crate::layer3_decoration::VanillaCatalog>>,
    /// 方块标签（`would_survive` / 谓词求值所需）。
    pub tags: std::sync::Arc<crate::layer3_decoration::BlockTags>,
}

#[inline]
fn blk(name: &str) -> BlockRuntimeId {
    BlockRuntimeId(resolve_or_register_default(name))
}

impl CompiledFeatureCatalog {
    pub fn build(
        dimension: DimensionKind,
        biome_ids: &BiomeIdRegistry,
        pack_feature_rules: &BTreeMap<String, Vec<u8>>,
        pack_placed_features: &BTreeMap<String, Vec<u8>>,
    ) -> Self {
        Self::build_with_data(
            dimension,
            biome_ids,
            pack_feature_rules,
            pack_placed_features,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
    }

    /// 带数据驱动资产的完整构建入口。
    #[allow(clippy::too_many_arguments)]
    pub fn build_with_data(
        dimension: DimensionKind,
        biome_ids: &BiomeIdRegistry,
        pack_feature_rules: &BTreeMap<String, Vec<u8>>,
        pack_placed_features: &BTreeMap<String, Vec<u8>>,
        configured_features: &BTreeMap<String, Vec<u8>>,
        worldgen_biomes: &BTreeMap<String, Vec<u8>>,
        block_tags: &BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let mut pack_rule_overrides: HashMap<String, (DecorationStep, i32)> = HashMap::new();
        for (name, bytes) in pack_feature_rules {
            if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
                if let Some(root) = v.get("minecraft:feature_rules") {
                    let pass = root
                        .pointer("/conditions/placement_pass")
                        .and_then(Value::as_str)
                        .map(DecorationStep::from_bedrock_pass)
                        .unwrap_or(DecorationStep::VegetalDecoration);
                    let iters = root
                        .pointer("/distribution/iterations")
                        .and_then(Value::as_i64)
                        .unwrap_or(1) as i32;
                    pack_rule_overrides.insert(name.clone(), (pass, iters.max(1)));
                }
            }
        }
        let loaded_pack_rule_count = pack_rule_overrides.len() + pack_placed_features.len();

        let features = match dimension {
            DimensionKind::Overworld => build_overworld_catalog(biome_ids),
            DimensionKind::Nether => build_nether_catalog(biome_ids),
            DimensionKind::End => build_end_catalog(biome_ids),
        };

        let cold_names = [
            "minecraft:snowy_plains",
            "minecraft:ice_spikes",
            "minecraft:snowy_taiga",
            "minecraft:snowy_beach",
            "minecraft:frozen_river",
            "minecraft:frozen_ocean",
            "minecraft:deep_frozen_ocean",
            "minecraft:grove",
            "minecraft:snowy_slopes",
            "minecraft:frozen_peaks",
            "minecraft:jagged_peaks",
        ];
        let cold_biome_ids = cold_names.iter().map(|n| biome_ids.resolve_id(n)).collect();

        let tags = std::sync::Arc::new(crate::layer3_decoration::BlockTags::from_sources(block_tags));
        let vanilla = crate::layer3_decoration::VanillaCatalog::compile(
            dimension,
            biome_ids,
            configured_features,
            pack_placed_features,
            worldgen_biomes,
        )
        .map(std::sync::Arc::new);

        Self {
            features,
            cold_biome_ids,
            loaded_pack_rule_count,
            vanilla,
            tags,
        }
    }
}

fn ids_of(reg: &BiomeIdRegistry, names: &[&str]) -> Vec<u32> {
    names.iter().map(|n| reg.resolve_id(n)).collect()
}

fn build_overworld_catalog(reg: &BiomeIdRegistry) -> Vec<PlacedFeatureSpec> {
    let stone_rep = stone_ore_replaceables();
    let deep_rep = deepslate_ore_replaceables();
    let mut list = Vec::new();
    let mut ord = 0u32;
    let mut push = |id: &str,
                    step: DecorationStep,
                    modifiers: Vec<PlacementModifier>,
                    action: FeatureAction,
                    allowed_biomes: Vec<u32>| {
        list.push(PlacedFeatureSpec {
            id: id.to_string(),
            step,
            feature_ordinal: ord,
            modifiers,
            action,
            allowed_biomes,
        });
        ord += 1;
    };

    // 1. Lakes & Springs & Dungeons & Geodes
    push(
        "minecraft:lake_lava_surface",
        DecorationStep::Lakes,
        vec![
            PlacementModifier::RarityFilter(200),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::WorldSurface),
        ],
        FeatureAction::Lake {
            fluid: blk("minecraft:lava"),
            barrier: blk("minecraft:stone"),
        },
        Vec::new(),
    );
    push(
        "minecraft:amethyst_geode",
        DecorationStep::LocalModifications,
        vec![
            PlacementModifier::RarityFilter(24),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform {
                min_y: -58,
                max_y: 30,
            }),
        ],
        FeatureAction::Geode,
        Vec::new(),
    );
    push(
        "minecraft:monster_room",
        DecorationStep::UndergroundStructures,
        vec![
            PlacementModifier::Count(4),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform {
                min_y: -50,
                max_y: 60,
            }),
        ],
        FeatureAction::Dungeon,
        Vec::new(),
    );

    // 2. Ores (Coal / Copper / Iron / Gold / Redstone / Diamond / Lapis / Emerald / Tuff)
    let ore = |block: &str, deepslate_block: &str, size: i32, discard: f32| OreFeatureConfig {
        size,
        discard_chance_on_air_exposure: discard,
        targets: vec![
            OreReplaceTarget {
                replace_targets: stone_rep.clone(),
                state: blk(block),
            },
            OreReplaceTarget {
                replace_targets: deep_rep.clone(),
                state: blk(deepslate_block),
            },
        ],
    };

    push(
        "minecraft:ore_coal_upper",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(20),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform {
                min_y: 136,
                max_y: 256,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:coal_ore", "minecraft:deepslate_coal_ore", 17, 0.0)),
        Vec::new(),
    );
    push(
        "minecraft:ore_coal_lower",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(16),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: 0,
                max_y: 192,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:coal_ore", "minecraft:deepslate_coal_ore", 17, 0.5)),
        Vec::new(),
    );
    push(
        "minecraft:ore_iron_middle",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(10),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: -24,
                max_y: 56,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:iron_ore", "minecraft:deepslate_iron_ore", 9, 0.0)),
        Vec::new(),
    );
    push(
        "minecraft:ore_copper",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(16),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: -16,
                max_y: 112,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:copper_ore", "minecraft:deepslate_copper_ore", 10, 0.0)),
        Vec::new(),
    );
    push(
        "minecraft:ore_gold",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(4),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: -64,
                max_y: 32,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:gold_ore", "minecraft:deepslate_gold_ore", 9, 0.5)),
        Vec::new(),
    );
    push(
        "minecraft:ore_redstone",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(8),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::BiasedToBottom {
                min_y: -64,
                max_y: 15,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:redstone_ore", "minecraft:deepslate_redstone_ore", 8, 0.0)),
        Vec::new(),
    );
    push(
        "minecraft:ore_diamond",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(7),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: -64,
                max_y: 16,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:diamond_ore", "minecraft:deepslate_diamond_ore", 6, 0.5)),
        Vec::new(),
    );
    push(
        "minecraft:ore_lapis",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(2),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: -32,
                max_y: 32,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(ore("minecraft:lapis_ore", "minecraft:deepslate_lapis_ore", 7, 0.0)),
        Vec::new(),
    );

    // 3. Dripstone Caves
    push(
        "minecraft:dripstone_cluster",
        DecorationStep::UndergroundDecoration,
        vec![
            PlacementModifier::Count(24),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: -50, max_y: 48 }),
        ],
        FeatureAction::DripstoneCluster,
        ids_of(reg, &["minecraft:dripstone_caves"]),
    );

    // 4. Springs
    push(
        "minecraft:spring_water",
        DecorationStep::FluidSprings,
        vec![
            PlacementModifier::Count(25),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::BiasedToBottom {
                min_y: -60,
                max_y: 192,
            }),
        ],
        FeatureAction::Spring(blk("minecraft:water")),
        Vec::new(),
    );
    push(
        "minecraft:spring_lava",
        DecorationStep::FluidSprings,
        vec![
            PlacementModifier::Count(20),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::VeryBiasedToBottom {
                min_y: -60,
                max_y: 64,
            }),
        ],
        FeatureAction::Spring(blk("minecraft:lava")),
        Vec::new(),
    );

    // 5. Sand / Clay / Gravel Disks
    push(
        "minecraft:disk_sand",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(3),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::OceanFloor),
        ],
        FeatureAction::Disk {
            state: blk("minecraft:sand"),
            radius: 3,
            half_height: 2,
        },
        Vec::new(),
    );

    // 6. TopLayerModification (Snow & Frozen Water)
    push(
        "minecraft:freeze_top_layer",
        DecorationStep::TopLayerModification,
        vec![],
        FeatureAction::FreezeTopLayer,
        Vec::new(),
    );
    drop(push);

    // 7. 岩石 / 圆盘 / 全群系树木 / 花草 / 水下植被（由 overworld_catalog 统一构建并按 DecorationStep 排序）
    crate::layer3_decoration::overworld_catalog::append_overworld_features(reg, &mut list, &mut ord);

    list.sort_by_key(|s| s.step);
    for (idx, spec) in list.iter_mut().enumerate() {
        spec.feature_ordinal = idx as u32;
    }

    list
}

fn build_nether_catalog(reg: &BiomeIdRegistry) -> Vec<PlacedFeatureSpec> {
    let n_rep = netherrack_ore_replaceables();
    vec![
        PlacedFeatureSpec {
            id: "minecraft:ore_quartz_nether".to_string(),
            step: DecorationStep::UndergroundOres,
            feature_ordinal: 0,
            modifiers: vec![
                PlacementModifier::Count(16),
                PlacementModifier::InSquare,
                PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: 10, max_y: 117 }),
            ],
            action: FeatureAction::Ore(OreFeatureConfig {
                size: 14,
                discard_chance_on_air_exposure: 0.0,
                targets: vec![OreReplaceTarget {
                    replace_targets: n_rep.clone(),
                    state: blk("minecraft:quartz_ore"),
                }],
            }),
            allowed_biomes: Vec::new(),
        },
        PlacedFeatureSpec {
            id: "minecraft:ore_nether_gold".to_string(),
            step: DecorationStep::UndergroundOres,
            feature_ordinal: 1,
            modifiers: vec![
                PlacementModifier::Count(10),
                PlacementModifier::InSquare,
                PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: 10, max_y: 117 }),
            ],
            action: FeatureAction::Ore(OreFeatureConfig {
                size: 10,
                discard_chance_on_air_exposure: 0.0,
                targets: vec![OreReplaceTarget {
                    replace_targets: n_rep,
                    state: blk("minecraft:nether_gold_ore"),
                }],
            }),
            allowed_biomes: Vec::new(),
        },
        PlacedFeatureSpec {
            id: "minecraft:glowstone_extra".to_string(),
            step: DecorationStep::UndergroundDecoration,
            feature_ordinal: 2,
            modifiers: vec![
                PlacementModifier::Count(8),
                PlacementModifier::InSquare,
                PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: 35, max_y: 120 }),
            ],
            action: FeatureAction::GlowstoneBlob,
            allowed_biomes: Vec::new(),
        },
        PlacedFeatureSpec {
            id: "minecraft:basalt_columns".to_string(),
            step: DecorationStep::SurfaceStructures,
            feature_ordinal: 3,
            modifiers: vec![
                PlacementModifier::Count(6),
                PlacementModifier::InSquare,
                PlacementModifier::CountOnEveryLayer(2),
            ],
            action: FeatureAction::BasaltColumn,
            allowed_biomes: ids_of(reg, &["minecraft:basalt_deltas"]),
        },
        PlacedFeatureSpec {
            id: "minecraft:crimson_fungi".to_string(),
            step: DecorationStep::VegetalDecoration,
            feature_ordinal: 4,
            modifiers: vec![
                PlacementModifier::Count(4),
                PlacementModifier::InSquare,
                PlacementModifier::CountOnEveryLayer(2),
            ],
            action: FeatureAction::Tree(TreeSpecies::CrimsonFungus),
            allowed_biomes: ids_of(reg, &["minecraft:crimson_forest"]),
        },
        PlacedFeatureSpec {
            id: "minecraft:warped_fungi".to_string(),
            step: DecorationStep::VegetalDecoration,
            feature_ordinal: 5,
            modifiers: vec![
                PlacementModifier::Count(4),
                PlacementModifier::InSquare,
                PlacementModifier::CountOnEveryLayer(2),
            ],
            action: FeatureAction::Tree(TreeSpecies::WarpedFungus),
            allowed_biomes: ids_of(reg, &["minecraft:warped_forest"]),
        },
    ]
}

fn build_end_catalog(reg: &BiomeIdRegistry) -> Vec<PlacedFeatureSpec> {
    vec![PlacedFeatureSpec {
        id: "minecraft:chorus_plant".to_string(),
        step: DecorationStep::VegetalDecoration,
        feature_ordinal: 0,
        modifiers: vec![
            PlacementModifier::CountExtra {
                base: 0,
                extra_chance: 0.35,
                extra_count: 2,
            },
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::WorldSurface),
        ],
        action: FeatureAction::Tree(TreeSpecies::ChorusPlant),
        allowed_biomes: ids_of(reg, &["minecraft:end_highlands"]),
    }]
}
