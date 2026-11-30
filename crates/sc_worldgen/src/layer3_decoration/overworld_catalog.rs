//! Overworld 原版 / PumpkinMC 对齐的扩展装饰配置（岩石团块、沉积圆盘、各群系混合树、花草丛、水下植被与繁茂洞穴）。

use sc_world::block_dictionary::{resolve_or_register_default, resolve_or_register_with_state};
use sc_world::chunk::BlockRuntimeId;

use crate::layer3_decoration::features::{
    deepslate_ore_replaceables, stone_ore_replaceables, OreFeatureConfig, OreReplaceTarget,
    PatchVariant, RandomPatchConfig, TreeSpecies,
};
use crate::layer3_decoration::pack_features::{FeatureAction, PlacedFeatureSpec};
use crate::layer3_decoration::placement::{HeightDistribution, HeightmapKind, PlacementModifier};
use crate::layer3_decoration::step::DecorationStep;
use crate::schema::java_to_bedrock_map::BiomeIdRegistry;

#[inline]
fn blk(name: &str) -> BlockRuntimeId {
    BlockRuntimeId(resolve_or_register_default(name))
}

#[inline]
fn double_variant(weight: u32, name: &str) -> PatchVariant {
    PatchVariant {
        weight,
        lower: blk(name),
        upper: Some(BlockRuntimeId(resolve_or_register_with_state(
            name,
            "upper_block_bit",
            "true",
        ))),
    }
}

#[inline]
fn single_variant(weight: u32, name: &str) -> PatchVariant {
    PatchVariant {
        weight,
        lower: blk(name),
        upper: None,
    }
}

fn ids_of(reg: &BiomeIdRegistry, names: &[&str]) -> Vec<u32> {
    names.iter().map(|n| reg.resolve_id(n)).collect()
}

struct CatalogBuilder<'a> {
    reg: &'a BiomeIdRegistry,
    list: &'a mut Vec<PlacedFeatureSpec>,
    ord: &'a mut u32,
}

impl<'a> CatalogBuilder<'a> {
    fn push(
        &mut self,
        id: &str,
        step: DecorationStep,
        modifiers: Vec<PlacementModifier>,
        action: FeatureAction,
        biomes: &[&str],
    ) {
        let idx = *self.ord;
        *self.ord += 1;
        let allowed_biomes = if biomes.is_empty() {
            Vec::new()
        } else {
            ids_of(self.reg, biomes)
        };
        self.list.push(PlacedFeatureSpec {
            id: id.to_string(),
            step,
            feature_ordinal: idx,
            modifiers,
            action,
            allowed_biomes,
        });
    }

    fn push_rock_ore(
        &mut self,
        id: &str,
        replace_targets: Vec<u32>,
        block_name: &str,
        size: i32,
        placement: PlacementModifier,
        min_y: i32,
        max_y: i32,
    ) {
        self.push(
            id,
            DecorationStep::UndergroundOres,
            vec![
                placement,
                PlacementModifier::InSquare,
                PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y, max_y }),
            ],
            FeatureAction::Ore(OreFeatureConfig {
                size,
                discard_chance_on_air_exposure: 0.0,
                targets: vec![OreReplaceTarget {
                    replace_targets,
                    state: blk(block_name),
                }],
            }),
            &[],
        );
    }

    fn push_weighted_trees(
        &mut self,
        id: &str,
        count: i32,
        extra_chance: f32,
        heightmap: HeightmapKind,
        max_water_depth: i32,
        choices: Vec<(u32, TreeSpecies)>,
        biomes: &[&str],
    ) {
        let count_mod = if extra_chance > 0.0 {
            PlacementModifier::CountExtra {
                base: count,
                extra_chance,
                extra_count: 1,
            }
        } else {
            PlacementModifier::Count(count)
        };
        let action = if choices.len() == 1 {
            FeatureAction::Tree(choices[0].1)
        } else {
            FeatureAction::WeightedTree(choices)
        };
        self.push(
            id,
            DecorationStep::VegetalDecoration,
            vec![
                count_mod,
                PlacementModifier::InSquare,
                PlacementModifier::Heightmap(heightmap),
                PlacementModifier::SurfaceWaterDepthMax(max_water_depth),
            ],
            action,
            biomes,
        );
    }

    fn push_surface_patch(
        &mut self,
        id: &str,
        placement: PlacementModifier,
        cfg: RandomPatchConfig,
        biomes: &[&str],
    ) {
        self.push(
            id,
            DecorationStep::VegetalDecoration,
            vec![
                placement,
                PlacementModifier::InSquare,
                PlacementModifier::Heightmap(HeightmapKind::WorldSurface),
            ],
            FeatureAction::Patch(cfg),
            biomes,
        );
    }

    fn push_ocean_floor_patch(
        &mut self,
        id: &str,
        placement: PlacementModifier,
        cfg: RandomPatchConfig,
        biomes: &[&str],
    ) {
        self.push(
            id,
            DecorationStep::VegetalDecoration,
            vec![
                placement,
                PlacementModifier::InSquare,
                PlacementModifier::Heightmap(HeightmapKind::OceanFloor),
            ],
            FeatureAction::Patch(cfg),
            biomes,
        );
    }
}

/// 追加与 PumpkinMC / 原版对齐的岩石层、粘土/砾石圆盘、全群系混合树、花草、蘑菇及水下植物。
pub(crate) fn append_overworld_features(
    reg: &BiomeIdRegistry,
    list: &mut Vec<PlacedFeatureSpec>,
    ord: &mut u32,
) {
    let stone_rep = stone_ore_replaceables();
    let deep_rep = deepslate_ore_replaceables();
    let mut b = CatalogBuilder { reg, list, ord };

    // 1. 地表奇观（苔石巨砾 / 冰刺）
    b.push(
        "minecraft:forest_rock",
        DecorationStep::LocalModifications,
        vec![
            PlacementModifier::Count(2),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::WorldSurface),
        ],
        FeatureAction::ForestRock,
        &["minecraft:old_growth_pine_taiga", "minecraft:old_growth_spruce_taiga"],
    );
    b.push(
        "minecraft:ice_spike",
        DecorationStep::SurfaceStructures,
        vec![
            PlacementModifier::Count(3),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::WorldSurface),
        ],
        FeatureAction::IceSpike,
        &["minecraft:ice_spikes"],
    );

    // 2. 地下石质团块 / 绿宝石 / 繁茂粘土与额外恶地金矿
    b.push_rock_ore("minecraft:ore_dirt", stone_rep.clone(), "minecraft:dirt", 33, PlacementModifier::Count(7), 0, 160);
    b.push_rock_ore("minecraft:ore_gravel", stone_rep.clone(), "minecraft:gravel", 33, PlacementModifier::Count(14), -64, 319);
    b.push_rock_ore("minecraft:ore_granite_upper", stone_rep.clone(), "minecraft:granite", 64, PlacementModifier::RarityFilter(6), 64, 128);
    b.push_rock_ore("minecraft:ore_granite_lower", stone_rep.clone(), "minecraft:granite", 64, PlacementModifier::Count(2), 0, 60);
    b.push_rock_ore("minecraft:ore_diorite_upper", stone_rep.clone(), "minecraft:diorite", 64, PlacementModifier::RarityFilter(6), 64, 128);
    b.push_rock_ore("minecraft:ore_diorite_lower", stone_rep.clone(), "minecraft:diorite", 64, PlacementModifier::Count(2), 0, 60);
    b.push_rock_ore("minecraft:ore_andesite_upper", stone_rep.clone(), "minecraft:andesite", 64, PlacementModifier::RarityFilter(6), 64, 128);
    b.push_rock_ore("minecraft:ore_andesite_lower", stone_rep.clone(), "minecraft:andesite", 64, PlacementModifier::Count(2), 0, 60);
    b.push_rock_ore("minecraft:ore_tuff_deep", deep_rep.clone(), "minecraft:tuff", 64, PlacementModifier::Count(2), -64, 0);

    b.push(
        "minecraft:ore_emerald",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(48),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Trapezoid {
                min_y: -16,
                max_y: 480,
                plateau: 0,
            }),
        ],
        FeatureAction::Ore(OreFeatureConfig {
            size: 1,
            discard_chance_on_air_exposure: 0.0,
            targets: vec![
                OreReplaceTarget {
                    replace_targets: stone_rep.clone(),
                    state: blk("minecraft:emerald_ore"),
                },
                OreReplaceTarget {
                    replace_targets: deep_rep.clone(),
                    state: blk("minecraft:deepslate_emerald_ore"),
                },
            ],
        }),
        &[
            "minecraft:windswept_hills",
            "minecraft:windswept_gravelly_hills",
            "minecraft:windswept_forest",
            "minecraft:meadow",
            "minecraft:cherry_grove",
            "minecraft:grove",
            "minecraft:snowy_slopes",
            "minecraft:jagged_peaks",
            "minecraft:frozen_peaks",
            "minecraft:stony_peaks",
        ],
    );
    b.push(
        "minecraft:ore_gold_extra",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(50),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: 32, max_y: 256 }),
        ],
        FeatureAction::Ore(OreFeatureConfig {
            size: 9,
            discard_chance_on_air_exposure: 0.5,
            targets: vec![OreReplaceTarget {
                replace_targets: stone_rep,
                state: blk("minecraft:gold_ore"),
            }],
        }),
        &["minecraft:badlands", "minecraft:wooded_badlands", "minecraft:eroded_badlands"],
    );
    b.push(
        "minecraft:ore_clay_lush",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(32),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: -64, max_y: 256 }),
        ],
        FeatureAction::Ore(OreFeatureConfig {
            size: 24,
            discard_chance_on_air_exposure: 0.0,
            targets: vec![OreReplaceTarget {
                replace_targets: vec![resolve_or_register_default("minecraft:stone"), resolve_or_register_default("minecraft:deepslate")],
                state: blk("minecraft:clay"),
            }],
        }),
        &["minecraft:lush_caves"],
    );

    // 3. 河床 / 海床圆盘沉积（Sand / Clay / Gravel）
    b.push(
        "minecraft:disk_clay",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(1),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::OceanFloor),
        ],
        FeatureAction::Disk {
            state: blk("minecraft:clay"),
            radius: 3,
            half_height: 1,
        },
        &[],
    );
    b.push(
        "minecraft:disk_gravel",
        DecorationStep::UndergroundOres,
        vec![
            PlacementModifier::Count(1),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::OceanFloor),
        ],
        FeatureAction::Disk {
            state: blk("minecraft:gravel"),
            radius: 4,
            half_height: 2,
        },
        &[],
    );

    // 4. 繁茂洞穴地下装饰（苔藓块 / 苔藓地毯 / 杜鹃 / 发光浆果藤 / 杜鹃树）
    b.push(
        "minecraft:lush_caves_vegetation",
        DecorationStep::UndergroundDecoration,
        vec![
            PlacementModifier::Count(40),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: -50, max_y: 80 }),
        ],
        FeatureAction::LushCavePatch,
        &["minecraft:lush_caves"],
    );
    b.push(
        "minecraft:rooted_azalea_tree",
        DecorationStep::UndergroundDecoration,
        vec![
            PlacementModifier::Count(1),
            PlacementModifier::InSquare,
            PlacementModifier::HeightRange(HeightDistribution::Uniform { min_y: -32, max_y: 56 }),
            PlacementModifier::RequireAirAndSolidBelow,
        ],
        FeatureAction::Tree(TreeSpecies::Azalea),
        &["minecraft:lush_caves"],
    );

    // 5. 全主世界群系树木（VegetalDecoration：先于花草执行，确保树干/树叶完整且不被花草覆盖）
    b.push_weighted_trees(
        "minecraft:trees_plains",
        0,
        0.05,
        HeightmapKind::WorldSurface,
        0,
        vec![(2, TreeSpecies::Oak), (1, TreeSpecies::FancyOak)],
        &["minecraft:plains", "minecraft:sunflower_plains"],
    );
    b.push_weighted_trees(
        "minecraft:trees_birch_and_oak_leaf_litter",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(7, TreeSpecies::Oak), (2, TreeSpecies::Birch), (1, TreeSpecies::FancyOak)],
        &["minecraft:forest", "minecraft:dappled_forest"],
    );
    b.push_weighted_trees(
        "minecraft:trees_birch",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::Birch)],
        &["minecraft:birch_forest"],
    );
    b.push_weighted_trees(
        "minecraft:birch_tall",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(4, TreeSpecies::TallBirch), (1, TreeSpecies::Birch)],
        &["minecraft:old_growth_birch_forest"],
    );
    b.push_weighted_trees(
        "minecraft:trees_flower_forest",
        6,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(6, TreeSpecies::Oak), (2, TreeSpecies::Birch), (2, TreeSpecies::FancyOak)],
        &["minecraft:flower_forest"],
    );
    b.push_weighted_trees(
        "minecraft:trees_taiga",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::Spruce)],
        &["minecraft:taiga", "minecraft:snowy_taiga"],
    );
    b.push_weighted_trees(
        "minecraft:trees_old_growth_pine_taiga",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::MegaSpruce), (2, TreeSpecies::Spruce)],
        &["minecraft:old_growth_pine_taiga", "minecraft:old_growth_spruce_taiga"],
    );
    b.push_weighted_trees(
        "minecraft:trees_grove",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::Spruce)],
        &["minecraft:grove"],
    );
    b.push_weighted_trees(
        "minecraft:trees_snowy",
        0,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::Spruce)],
        &["minecraft:snowy_plains", "minecraft:ice_spikes"],
    );
    b.push_weighted_trees(
        "minecraft:trees_savanna",
        1,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(4, TreeSpecies::Acacia), (1, TreeSpecies::Oak)],
        &["minecraft:savanna", "minecraft:savanna_plateau", "minecraft:windswept_savanna"],
    );
    b.push_weighted_trees(
        "minecraft:dark_forest_vegetation",
        16,
        0.0,
        HeightmapKind::WorldSurface,
        0,
        vec![
            (26, TreeSpecies::DarkOak),
            (8, TreeSpecies::Birch),
            (4, TreeSpecies::Oak),
            (1, TreeSpecies::HugeBrownMushroom),
            (1, TreeSpecies::HugeRedMushroom),
        ],
        &["minecraft:dark_forest"],
    );
    b.push_weighted_trees(
        "minecraft:pale_garden_vegetation",
        16,
        0.0,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::PaleOak)],
        &["minecraft:pale_garden"],
    );
    b.push_weighted_trees(
        "minecraft:trees_cherry",
        10,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::Cherry)],
        &["minecraft:cherry_grove"],
    );
    b.push(
        "minecraft:trees_meadow",
        DecorationStep::VegetalDecoration,
        vec![
            PlacementModifier::RarityFilter(100),
            PlacementModifier::InSquare,
            PlacementModifier::Heightmap(HeightmapKind::WorldSurface),
            PlacementModifier::SurfaceWaterDepthMax(0),
        ],
        FeatureAction::WeightedTree(vec![(1, TreeSpecies::FancyOak), (1, TreeSpecies::Birch)]),
        &["minecraft:meadow"],
    );
    b.push_weighted_trees(
        "minecraft:trees_windswept_hills",
        0,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(2, TreeSpecies::Spruce), (1, TreeSpecies::Oak)],
        &["minecraft:windswept_hills", "minecraft:windswept_gravelly_hills"],
    );
    b.push_weighted_trees(
        "minecraft:trees_windswept_forest",
        3,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(2, TreeSpecies::Spruce), (1, TreeSpecies::Oak)],
        &["minecraft:windswept_forest"],
    );
    b.push_weighted_trees(
        "minecraft:trees_water",
        0,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(9, TreeSpecies::Oak), (1, TreeSpecies::FancyOak)],
        &[
            "minecraft:river",
            "minecraft:frozen_river",
            "minecraft:ocean",
            "minecraft:cold_ocean",
            "minecraft:lukewarm_ocean",
            "minecraft:warm_ocean",
            "minecraft:deep_ocean",
            "minecraft:deep_cold_ocean",
            "minecraft:deep_lukewarm_ocean",
            "minecraft:deep_frozen_ocean",
        ],
    );
    b.push_weighted_trees(
        "minecraft:trees_badlands",
        5,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::Oak)],
        &["minecraft:wooded_badlands"],
    );
    b.push_weighted_trees(
        "minecraft:trees_jungle",
        24,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![
            (5, TreeSpecies::JungleBush),
            (3, TreeSpecies::Jungle),
            (1, TreeSpecies::MegaJungle),
            (1, TreeSpecies::FancyOak),
        ],
        &["minecraft:jungle", "minecraft:bamboo_jungle"],
    );
    b.push_weighted_trees(
        "minecraft:trees_sparse_jungle",
        2,
        0.1,
        HeightmapKind::WorldSurface,
        0,
        vec![
            (5, TreeSpecies::JungleBush),
            (4, TreeSpecies::Jungle),
            (1, TreeSpecies::FancyOak),
        ],
        &["minecraft:sparse_jungle"],
    );
    b.push_weighted_trees(
        "minecraft:trees_swamp",
        2,
        0.1,
        HeightmapKind::OceanFloor,
        2,
        vec![(1, TreeSpecies::SwampOak)],
        &["minecraft:swamp"],
    );
    b.push_weighted_trees(
        "minecraft:trees_mangrove",
        10,
        0.1,
        HeightmapKind::OceanFloor,
        3,
        vec![(1, TreeSpecies::Mangrove)],
        &["minecraft:mangrove_swamp"],
    );
    b.push_weighted_trees(
        "minecraft:mushroom_island_vegetation",
        1,
        0.0,
        HeightmapKind::WorldSurface,
        0,
        vec![(1, TreeSpecies::HugeRedMushroom), (1, TreeSpecies::HugeBrownMushroom)],
        &["minecraft:mushroom_fields"],
    );

    // 6. 高株植物（竹子 / 仙人掌 / 甘蔗 / 南瓜 / 西瓜 / 蘑菇）
    b.push_surface_patch(
        "minecraft:bamboo_dense",
        PlacementModifier::Count(10),
        RandomPatchConfig::single(4, 3, 2, blk("minecraft:bamboo")).with_tall_range(4, 10),
        &["minecraft:bamboo_jungle"],
    );
    b.push_surface_patch(
        "minecraft:bamboo_light",
        PlacementModifier::RarityFilter(4),
        RandomPatchConfig::single(4, 3, 2, blk("minecraft:bamboo")).with_tall_range(3, 7),
        &["minecraft:jungle"],
    );
    b.push_surface_patch(
        "minecraft:patch_cactus_desert",
        PlacementModifier::Count(4),
        RandomPatchConfig::single(10, 7, 3, blk("minecraft:cactus")).with_tall_range(1, 3),
        &["minecraft:desert"],
    );
    b.push_surface_patch(
        "minecraft:patch_cactus_badlands",
        PlacementModifier::Count(2),
        RandomPatchConfig::single(10, 7, 3, blk("minecraft:cactus")).with_tall_range(1, 3),
        &["minecraft:badlands", "minecraft:eroded_badlands", "minecraft:wooded_badlands"],
    );
    b.push_surface_patch(
        "minecraft:patch_sugar_cane",
        PlacementModifier::Count(4),
        RandomPatchConfig::single(12, 6, 2, blk("minecraft:reeds"))
            .with_tall_range(1, 3)
            .with_near_water(),
        &[],
    );
    b.push_surface_patch(
        "minecraft:patch_pumpkin",
        PlacementModifier::RarityFilter(64),
        RandomPatchConfig::single(8, 5, 2, blk("minecraft:pumpkin")),
        &[
            "minecraft:plains",
            "minecraft:sunflower_plains",
            "minecraft:forest",
            "minecraft:birch_forest",
            "minecraft:dark_forest",
            "minecraft:taiga",
            "minecraft:savanna",
            "minecraft:jungle",
            "minecraft:swamp",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_melon",
        PlacementModifier::RarityFilter(6),
        RandomPatchConfig::single(12, 6, 2, blk("minecraft:melon_block")),
        &["minecraft:jungle", "minecraft:sparse_jungle", "minecraft:bamboo_jungle"],
    );
    b.push_surface_patch(
        "minecraft:patch_mushrooms_surface",
        PlacementModifier::RarityFilter(4),
        RandomPatchConfig::weighted(
            12,
            6,
            2,
            vec![
                single_variant(1, "minecraft:brown_mushroom"),
                single_variant(1, "minecraft:red_mushroom"),
            ],
        ),
        &[
            "minecraft:swamp",
            "minecraft:dark_forest",
            "minecraft:old_growth_pine_taiga",
            "minecraft:old_growth_spruce_taiga",
            "minecraft:mushroom_fields",
        ],
    );

    // 7. 花卉与野花（在草丛之前生成，确保不被草覆盖）
    b.push_surface_patch(
        "minecraft:flower_plains",
        PlacementModifier::Count(6),
        RandomPatchConfig::weighted(
            48,
            7,
            3,
            vec![
                single_variant(4, "minecraft:dandelion"),
                single_variant(3, "minecraft:poppy"),
                single_variant(3, "minecraft:azure_bluet"),
                single_variant(2, "minecraft:oxeye_daisy"),
                single_variant(2, "minecraft:cornflower"),
                single_variant(1, "minecraft:red_tulip"),
                single_variant(1, "minecraft:orange_tulip"),
                single_variant(1, "minecraft:white_tulip"),
                single_variant(1, "minecraft:pink_tulip"),
            ],
        ),
        &["minecraft:plains", "minecraft:sunflower_plains"],
    );
    b.push_surface_patch(
        "minecraft:patch_sunflower",
        PlacementModifier::Count(2),
        RandomPatchConfig::weighted(24, 6, 2, vec![double_variant(1, "minecraft:sunflower")]),
        &["minecraft:sunflower_plains"],
    );
    b.push_surface_patch(
        "minecraft:flower_forest",
        PlacementModifier::Count(10),
        RandomPatchConfig::weighted(
            48,
            7,
            3,
            vec![
                single_variant(3, "minecraft:dandelion"),
                single_variant(3, "minecraft:poppy"),
                single_variant(3, "minecraft:allium"),
                single_variant(3, "minecraft:azure_bluet"),
                single_variant(2, "minecraft:red_tulip"),
                single_variant(2, "minecraft:orange_tulip"),
                single_variant(2, "minecraft:white_tulip"),
                single_variant(2, "minecraft:pink_tulip"),
                single_variant(3, "minecraft:oxeye_daisy"),
                single_variant(3, "minecraft:cornflower"),
                single_variant(3, "minecraft:lily_of_the_valley"),
                double_variant(2, "minecraft:lilac"),
                double_variant(2, "minecraft:rose_bush"),
                double_variant(2, "minecraft:peony"),
            ],
        ),
        &["minecraft:flower_forest"],
    );
    b.push_surface_patch(
        "minecraft:forest_flowers",
        PlacementModifier::RarityFilter(3),
        RandomPatchConfig::weighted(
            32,
            6,
            2,
            vec![
                double_variant(2, "minecraft:lilac"),
                double_variant(2, "minecraft:rose_bush"),
                double_variant(2, "minecraft:peony"),
                single_variant(2, "minecraft:lily_of_the_valley"),
            ],
        ),
        &[
            "minecraft:forest",
            "minecraft:birch_forest",
            "minecraft:old_growth_birch_forest",
            "minecraft:dark_forest",
        ],
    );
    b.push_surface_patch(
        "minecraft:flower_default",
        PlacementModifier::RarityFilter(6),
        RandomPatchConfig::weighted(
            40,
            7,
            3,
            vec![
                single_variant(2, "minecraft:poppy"),
                single_variant(1, "minecraft:dandelion"),
            ],
        ),
        &[
            "minecraft:forest",
            "minecraft:birch_forest",
            "minecraft:old_growth_birch_forest",
            "minecraft:dark_forest",
            "minecraft:taiga",
            "minecraft:snowy_taiga",
            "minecraft:old_growth_pine_taiga",
            "minecraft:old_growth_spruce_taiga",
            "minecraft:savanna",
            "minecraft:savanna_plateau",
            "minecraft:windswept_savanna",
            "minecraft:windswept_hills",
            "minecraft:windswept_gravelly_hills",
            "minecraft:windswept_forest",
            "minecraft:jungle",
            "minecraft:sparse_jungle",
            "minecraft:river",
            "minecraft:beach",
            "minecraft:snowy_plains",
        ],
    );
    b.push_surface_patch(
        "minecraft:flower_meadow",
        PlacementModifier::Count(8),
        RandomPatchConfig::weighted(
            48,
            7,
            3,
            vec![
                single_variant(3, "minecraft:cornflower"),
                single_variant(2, "minecraft:poppy"),
                single_variant(2, "minecraft:oxeye_daisy"),
                single_variant(2, "minecraft:dandelion"),
                single_variant(2, "minecraft:azure_bluet"),
                single_variant(2, "minecraft:allium"),
            ],
        ),
        &["minecraft:meadow"],
    );
    b.push_surface_patch(
        "minecraft:flower_swamp",
        PlacementModifier::Count(2),
        RandomPatchConfig::single(48, 7, 3, blk("minecraft:blue_orchid")),
        &["minecraft:swamp"],
    );
    b.push_surface_patch(
        "minecraft:flower_cherry",
        PlacementModifier::Count(8),
        RandomPatchConfig::single(64, 6, 2, blk("minecraft:pink_petals")),
        &["minecraft:cherry_grove"],
    );
    b.push_surface_patch(
        "minecraft:wildflowers_birch_meadow",
        PlacementModifier::Count(3),
        RandomPatchConfig::single(48, 6, 2, blk("minecraft:wildflowers")),
        &["minecraft:birch_forest", "minecraft:old_growth_birch_forest", "minecraft:meadow"],
    );
    b.push_surface_patch(
        "minecraft:flower_pale_garden",
        PlacementModifier::RarityFilter(4),
        RandomPatchConfig::single(24, 6, 2, blk("minecraft:closed_eyeblossom")),
        &["minecraft:pale_garden"],
    );

    // 8. 高草、蕨、普通草丛、落叶堆、灌木、枯死灌木、甜浆果
    b.push_surface_patch(
        "minecraft:patch_tall_grass",
        PlacementModifier::Count(2),
        RandomPatchConfig::weighted(24, 6, 2, vec![double_variant(1, "minecraft:tall_grass")]),
        &[
            "minecraft:plains",
            "minecraft:sunflower_plains",
            "minecraft:savanna",
            "minecraft:savanna_plateau",
            "minecraft:meadow",
            "minecraft:cherry_grove",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_large_fern",
        PlacementModifier::RarityFilter(3),
        RandomPatchConfig::weighted(24, 6, 2, vec![double_variant(1, "minecraft:large_fern")]),
        &[
            "minecraft:taiga",
            "minecraft:snowy_taiga",
            "minecraft:old_growth_pine_taiga",
            "minecraft:old_growth_spruce_taiga",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_bush",
        PlacementModifier::RarityFilter(3),
        RandomPatchConfig::single(20, 6, 2, blk("minecraft:bush")),
        &[
            "minecraft:plains",
            "minecraft:forest",
            "minecraft:birch_forest",
            "minecraft:old_growth_birch_forest",
            "minecraft:windswept_forest",
            "minecraft:river",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_plain",
        PlacementModifier::Count(7),
        RandomPatchConfig::single(32, 7, 3, blk("minecraft:short_grass")),
        &[
            "minecraft:plains",
            "minecraft:sunflower_plains",
            "minecraft:meadow",
            "minecraft:cherry_grove",
            "minecraft:flower_forest",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_forest",
        PlacementModifier::Count(4),
        RandomPatchConfig::single(32, 7, 3, blk("minecraft:short_grass")),
        &[
            "minecraft:forest",
            "minecraft:birch_forest",
            "minecraft:old_growth_birch_forest",
            "minecraft:dark_forest",
            "minecraft:pale_garden",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_leaf_litter",
        PlacementModifier::Count(3),
        RandomPatchConfig::single(24, 6, 2, blk("minecraft:leaf_litter")),
        &["minecraft:forest", "minecraft:dark_forest", "minecraft:wooded_badlands"],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_taiga",
        PlacementModifier::Count(7),
        RandomPatchConfig::weighted(
            32,
            7,
            3,
            vec![
                single_variant(4, "minecraft:fern"),
                single_variant(1, "minecraft:short_grass"),
            ],
        ),
        &[
            "minecraft:taiga",
            "minecraft:snowy_taiga",
            "minecraft:old_growth_pine_taiga",
            "minecraft:old_growth_spruce_taiga",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_savanna",
        PlacementModifier::Count(14),
        RandomPatchConfig::single(32, 7, 3, blk("minecraft:short_grass")),
        &["minecraft:savanna", "minecraft:savanna_plateau", "minecraft:windswept_savanna"],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_jungle",
        PlacementModifier::Count(16),
        RandomPatchConfig::weighted(
            32,
            7,
            3,
            vec![
                single_variant(3, "minecraft:short_grass"),
                single_variant(1, "minecraft:fern"),
            ],
        ),
        &["minecraft:jungle", "minecraft:sparse_jungle", "minecraft:bamboo_jungle"],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_swamp",
        PlacementModifier::Count(5),
        RandomPatchConfig::single(32, 7, 3, blk("minecraft:short_grass")),
        &["minecraft:swamp", "minecraft:mangrove_swamp"],
    );
    b.push_surface_patch(
        "minecraft:patch_grass_sparse",
        PlacementModifier::Count(1),
        RandomPatchConfig::single(24, 7, 3, blk("minecraft:short_grass")),
        &[
            "minecraft:badlands",
            "minecraft:eroded_badlands",
            "minecraft:wooded_badlands",
            "minecraft:desert",
            "minecraft:beach",
            "minecraft:river",
            "minecraft:ocean",
            "minecraft:snowy_plains",
            "minecraft:windswept_hills",
            "minecraft:windswept_gravelly_hills",
            "minecraft:windswept_forest",
        ],
    );
    b.push_surface_patch(
        "minecraft:patch_dead_bush_badlands",
        PlacementModifier::Count(10),
        RandomPatchConfig::single(12, 7, 3, blk("minecraft:deadbush")),
        &["minecraft:badlands", "minecraft:eroded_badlands", "minecraft:wooded_badlands"],
    );
    b.push_surface_patch(
        "minecraft:patch_dead_bush",
        PlacementModifier::Count(2),
        RandomPatchConfig::single(12, 7, 3, blk("minecraft:deadbush")),
        &["minecraft:desert", "minecraft:swamp", "minecraft:old_growth_pine_taiga"],
    );
    b.push_surface_patch(
        "minecraft:patch_sweet_berry",
        PlacementModifier::RarityFilter(12),
        RandomPatchConfig::single(24, 6, 2, blk("minecraft:sweet_berry_bush")),
        &[
            "minecraft:taiga",
            "minecraft:snowy_taiga",
            "minecraft:old_growth_pine_taiga",
            "minecraft:old_growth_spruce_taiga",
        ],
    );

    // 9. 水面 / 水下植被（睡莲 / 海草 / 海带 / 海泡菜）
    b.push_surface_patch(
        "minecraft:patch_waterlily",
        PlacementModifier::Count(4),
        RandomPatchConfig::single(10, 7, 1, blk("minecraft:waterlily")).with_water_surface(),
        &["minecraft:swamp", "minecraft:mangrove_swamp"],
    );
    let seagrass_default = BlockRuntimeId(resolve_or_register_with_state(
        "minecraft:seagrass",
        "sea_grass_type",
        "default",
    ));
    let seagrass_bot = BlockRuntimeId(resolve_or_register_with_state(
        "minecraft:seagrass",
        "sea_grass_type",
        "double_bot",
    ));
    let seagrass_top = BlockRuntimeId(resolve_or_register_with_state(
        "minecraft:seagrass",
        "sea_grass_type",
        "double_top",
    ));
    b.push_ocean_floor_patch(
        "minecraft:seagrass_water",
        PlacementModifier::Count(12),
        RandomPatchConfig::weighted(
            6,
            5,
            2,
            vec![
                PatchVariant {
                    weight: 4,
                    lower: seagrass_default,
                    upper: None,
                },
                PatchVariant {
                    weight: 1,
                    lower: seagrass_bot,
                    upper: Some(seagrass_top),
                },
            ],
        )
        .with_underwater(),
        &[
            "minecraft:river",
            "minecraft:swamp",
            "minecraft:mangrove_swamp",
            "minecraft:ocean",
            "minecraft:deep_ocean",
            "minecraft:cold_ocean",
            "minecraft:deep_cold_ocean",
            "minecraft:lukewarm_ocean",
            "minecraft:deep_lukewarm_ocean",
            "minecraft:warm_ocean",
        ],
    );
    b.push_ocean_floor_patch(
        "minecraft:kelp_cold",
        PlacementModifier::Count(8),
        RandomPatchConfig::single(4, 4, 1, blk("minecraft:kelp"))
            .with_underwater()
            .with_tall_range(2, 8),
        &[
            "minecraft:ocean",
            "minecraft:deep_ocean",
            "minecraft:cold_ocean",
            "minecraft:deep_cold_ocean",
            "minecraft:lukewarm_ocean",
            "minecraft:deep_lukewarm_ocean",
        ],
    );
    b.push_ocean_floor_patch(
        "minecraft:sea_pickle",
        PlacementModifier::RarityFilter(4),
        RandomPatchConfig::single(8, 5, 1, blk("minecraft:sea_pickle")).with_underwater(),
        &["minecraft:warm_ocean"],
    );
}
