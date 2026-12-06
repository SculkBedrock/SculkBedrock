//! 数据驱动装饰引擎验收：目录编译、树木/矿石真实写入、确定性与种子敏感性。
//!
//! 全部断言基于官方 26.3 datapack 明文参数与 PumpkinMC 算法语义，不参考任何反编译产物。

mod common;

use std::sync::Arc;

use sc_world::block_dictionary::{BlockStateDictionary, resolve_or_register_default};
use sc_world::chunk::{BlockRuntimeId, Chunk, ChunkPosition};
use sc_world::generation::view::{BaseSnapshot, GenerationView};
use sc_worldgen::layer3_decoration::access::FeatureAccess;
use sc_worldgen::layer3_decoration::vanilla::catalog::parse_tree_config;
use sc_worldgen::layer3_decoration::vanilla::tree::generate_tree;
use sc_worldgen::layer3_decoration::{BlockTags, VanillaCatalog};
use sc_worldgen::random::ChunkRandom;
use sc_worldgen::{CompiledPackAssets, DimensionKind};

fn tags() -> BlockTags {
    BlockTags::from_sources(&common::synthetic_block_tags())
}

const OAK_JSON: &[u8] = br#"{
    "type": "minecraft:tree",
    "below_trunk_provider": "minecraft:soil_beneath_tree",
    "decorators": [],
    "foliage_placer": {"type": "minecraft:blob_foliage_placer", "height": 3, "offset": 0, "radius": 2},
    "foliage_provider": {"id": "minecraft:oak_leaves", "properties": {"distance": "7", "persistent": "false", "waterlogged": "false"}},
    "ignore_vines": true,
    "minimum_size": {"type": "minecraft:two_layers_feature_size"},
    "trunk_placer": {"type": "minecraft:straight_trunk_placer", "base_height": 4, "height_rand_a": 2, "height_rand_b": 0},
    "trunk_provider": {"id": "minecraft:oak_log", "properties": {"axis": "y"}}
}"#;

const FANCY_OAK_JSON: &[u8] = br#"{
    "type": "minecraft:tree",
    "below_trunk_provider": "minecraft:soil_beneath_tree",
    "decorators": [],
    "foliage_placer": {"type": "minecraft:fancy_foliage_placer", "height": 4, "offset": 4, "radius": 2},
    "foliage_provider": {"id": "minecraft:oak_leaves", "properties": {"distance": "7", "persistent": "false", "waterlogged": "false"}},
    "ignore_vines": true,
    "minimum_size": {"type": "minecraft:two_layers_feature_size", "limit": 0, "min_clipped_height": 4, "upper_size": 0},
    "trunk_placer": {"type": "minecraft:fancy_trunk_placer", "base_height": 3, "height_rand_a": 11, "height_rand_b": 0},
    "trunk_provider": {"id": "minecraft:oak_log", "properties": {"axis": "y"}}
}"#;

const ORE_DIRT_JSON: &[u8] = br#"{
    "type": "minecraft:ore",
    "discard_chance_on_air_exposure": 0.0,
    "size": 33,
    "targets": [{"state": "minecraft:dirt", "target": {"predicate_type": "minecraft:tag_match", "tag": "minecraft:base_stone_overworld"}}]
}"#;

/// 构造一个平坦测试世界：`min_y..=surface` 为石头，地表一层草方块，其余空气。
fn flat_view(surface: i32, min_y: i32, max_y: i32) -> GenerationView {
    let mut chunk = Chunk::empty(ChunkPosition::new(0, 0), 0, min_y, max_y);
    let stone = BlockRuntimeId(resolve_or_register_default("minecraft:stone"));
    let grass = BlockRuntimeId(resolve_or_register_default("minecraft:grass_block"));
    for x in 0..16u8 {
        for z in 0..16u8 {
            for y in min_y..=surface {
                let b = if y == surface { grass } else { stone };
                chunk.set_block_at(0, x, y, z, b);
            }
        }
    }
    let snap = Arc::new(BaseSnapshot::new(
        0,
        ChunkPosition::new(0, 0),
        1,
        0xdead_beef,
        min_y,
        max_y,
        Arc::new(chunk),
        [surface; 256],
    ));
    let snapshots = vec![snap];
    GenerationView::with_snapshots(
        0,
        1,
        0xdead_beef,
        min_y,
        max_y,
        BlockRuntimeId(resolve_or_register_default("minecraft:air")),
        snapshots,
    )
    .expect("view builds")
}

fn block_name(rid: BlockRuntimeId) -> String {
    BlockStateDictionary::global()
        .get(rid.0)
        .map(|e| e.name.clone())
        .unwrap_or_default()
}

#[test]
fn vanilla_catalog_compiles_plains_features_as_supported() {
    let pack = common::synthetic_pack_sources();
    let assets = CompiledPackAssets::compile(&pack);
    let catalog = VanillaCatalog::compile(
        DimensionKind::Overworld,
        &assets.biome_ids,
        &assets.configured_features,
        &assets.placed_features,
        &assets.worldgen_biomes,
    )
    .expect("vanilla catalog compiles");

    assert_eq!(catalog.step_count(), 11, "must expose all 11 vanilla steps");
    let plains: std::collections::HashSet<String> =
        catalog.biome_table["minecraft:plains"].iter().flatten().cloned().collect();
    assert!(plains.contains("trees_plains"));
    assert!(plains.contains("flower_plains"));

    // 平原用到的特征类型必须全部被支持（否则会产生静默缺口）。
    for step in 0..catalog.step_count() {
        for (_, name) in catalog.select(&std::collections::HashSet::from(["minecraft:plains".to_string()]), step) {
            let supported = catalog.features.get(name).map(|c| c.supported).unwrap_or(false);
            assert!(supported, "plains feature {name} must be supported");
        }
    }
}

#[test]
fn oak_tree_places_logs_leaves_and_leaf_distances() {
    let cfg = parse_tree_config(OAK_JSON).expect("oak parses");
    let tags = tags();
    let view = flat_view(63, -64, 319);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
    let lava = BlockRuntimeId(resolve_or_register_default("minecraft:lava"));

    let mut rng = ChunkRandom::new(12345, false);
    let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
    let placed = generate_tree(&cfg, &mut access, &mut rng, &tags, (4, 64, 4));
    assert!(placed, "oak tree must be placed on flat grass");

    let writes = access.into_writes();
    let logs: Vec<_> = writes
        .iter()
        .filter(|(_, _, _, b)| block_name(*b) == "minecraft:oak_log")
        .collect();
    let leaves: Vec<_> = writes
        .iter()
        .filter(|(_, _, _, b)| block_name(*b) == "minecraft:oak_leaves")
        .collect();
    assert!(!logs.is_empty(), "oak must place logs");
    assert!(!leaves.is_empty(), "oak must place leaves");
    // 树干为竖直柱，且位于种植点上方。
    assert!(logs.iter().all(|(x, _, z, _)| *x == 4 && *z == 4));
    assert!(logs.iter().all(|(_, y, _, _)| *y >= 63));

    // 树叶 `distance` BFS：Bedrock 方块状态无 `distance` 属性时该更新为空操作，
    // 只有调色板确实暴露该属性时才断言写回（Java 侧属性，Bedrock 通常缺失）。
    let dict = BlockStateDictionary::global();
    let has_distance_prop = leaves.iter().any(|(_, _, _, b)| {
        dict.get(b.0)
            .and_then(|e| e.states.as_ref().map(|s| s.get("distance").is_some()))
            .unwrap_or(false)
    });
    if has_distance_prop {
        let mut distances = std::collections::BTreeSet::new();
        for (_, _, _, b) in &leaves {
            if let Some(entry) = dict.get(b.0) {
                if let Some(states) = &entry.states {
                    if let Some(sc_nbt::NbtValue::String(d)) = states.get("distance") {
                        distances.insert(d.clone());
                    }
                }
            }
        }
        assert!(
            distances.iter().any(|d| d != "7"),
            "leaf distance BFS must write non-default distances, got {distances:?}"
        );
    }
}

#[test]
fn tree_generation_is_deterministic_and_seed_sensitive() {
    let cfg = parse_tree_config(FANCY_OAK_JSON).expect("fancy oak parses");
    let tags = tags();
    let view = flat_view(63, -64, 319);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
    let lava = BlockRuntimeId(resolve_or_register_default("minecraft:lava"));

    let run = |seed: i64| {
        let mut rng = ChunkRandom::new(seed, false);
        let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
        generate_tree(&cfg, &mut access, &mut rng, &tags, (8, 64, 8));
        access.into_writes()
    };
    assert_eq!(run(7), run(7), "same seed must produce identical trees");
    assert_ne!(run(7), run(8), "different seeds must differ");
}

#[test]
fn ore_feature_places_configured_targets() {
    use sc_worldgen::layer3_decoration::vanilla::features::execute;
    use sc_worldgen::layer3_decoration::vanilla::ir::FeatureKind;
    use sc_worldgen::layer3_decoration::vanilla::RunCtx;

    // 直接解析 ore_dirt 配置：目标是 base_stone_overworld 标签内的方块。
    let v: serde_json::Value = serde_json::from_slice(ORE_DIRT_JSON).unwrap();
    let cfg = parse_ore_for_test(&v);
    let tags = tags();
    let view = flat_view(63, -64, 319);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
    let lava = BlockRuntimeId(resolve_or_register_default("minecraft:lava"));

    let biome_names = std::collections::HashMap::new();
    let biome_sets = std::collections::HashMap::new();
    let cold = std::collections::HashSet::new();
    let ctx = RunCtx {
        tags: &tags,
        biome_names: &biome_names,
        biome_feature_sets: &biome_sets,
        cold_biomes: &cold,
        min_y: -64,
        height: 384,
    };

    let mut rng = ChunkRandom::new(99, false);
    let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
    execute(&FeatureKind::Ore(cfg), &mut access, &mut rng, &ctx, "ore_dirt", (8, 20, 8));
    let writes = access.into_writes();
    assert!(
        writes.iter().any(|(_, _, _, b)| block_name(*b) == "minecraft:dirt"),
        "ore_dirt must replace stone with dirt"
    );
}

fn parse_ore_for_test(
    v: &serde_json::Value,
) -> sc_worldgen::layer3_decoration::vanilla::ir::OreConfig {
    use sc_worldgen::layer3_decoration::vanilla::ir::{OreConfig, OreTarget, RuleTest};
    let targets = v
        .get("targets")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .map(|t| OreTarget {
                    state: t.get("state").and_then(|s| s.as_str()).unwrap_or("minecraft:air").to_string(),
                    target: RuleTest::from_value(t.get("target").unwrap_or(&serde_json::Value::Null)),
                })
                .collect()
        })
        .unwrap_or_default();
    OreConfig {
        size: v.get("size").and_then(|s| s.as_i64()).unwrap_or(0) as i32,
        discard_chance_on_air_exposure: v
            .get("discard_chance_on_air_exposure")
            .and_then(|s| s.as_f64())
            .unwrap_or(0.0) as f32,
        targets,
    }
}

#[test]
fn land_grass_never_survives_in_or_on_water_and_seagrass_requires_water() {
    use sc_worldgen::layer3_decoration::vanilla::ir::can_survive;

    // 构造含水面与水底的视图：y=60 为沙子，y=61..=62 为水，y>=63 为空气；另有一列 y=62 为草方块。
    let mut chunk = Chunk::empty(ChunkPosition::new(0, 0), 0, -64, 319);
    let sand = BlockRuntimeId(resolve_or_register_default("minecraft:sand"));
    let grass_block = BlockRuntimeId(resolve_or_register_default("minecraft:grass_block"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));
    let lava = BlockRuntimeId(resolve_or_register_default("minecraft:lava"));
    for x in 0..16u8 {
        for z in 0..16u8 {
            if x < 8 {
                chunk.set_block_at(0, x, 60, z, sand);
                chunk.set_block_at(0, x, 61, z, water);
                chunk.set_block_at(0, x, 62, z, water);
            } else {
                chunk.set_block_at(0, x, 62, z, grass_block);
            }
        }
    }
    let snap = Arc::new(BaseSnapshot::new(
        0,
        ChunkPosition::new(0, 0),
        1,
        0x1234,
        -64,
        319,
        Arc::new(chunk),
        [62; 256],
    ));
    let view = GenerationView::with_snapshots(0, 1, 0x1234, -64, 319, air, vec![snap])
        .expect("view builds");
    let access = FeatureAccess::new(&view, -64, 319, air, water, lava);
    let tags = tags();

    // 陆生草/花/灌木在水中 (2,61,2) 与水面上 (2,63,2) 均不可存活，但在草方块上 (10,63,2) 可存活。
    for plant in [
        "minecraft:short_grass",
        "minecraft:tall_grass",
        "minecraft:fern",
        "minecraft:large_fern",
        "minecraft:dandelion",
        "minecraft:poppy",
        "minecraft:pink_petals",
        "minecraft:leaf_litter",
        "minecraft:bush",
    ] {
        assert!(
            !can_survive(plant, &access, (2, 61, 2), &tags),
            "{plant} must NOT survive underwater"
        );
        assert!(
            !can_survive(plant, &access, (2, 63, 2), &tags),
            "{plant} must NOT survive floating on water"
        );
        assert!(
            can_survive(plant, &access, (10, 63, 2), &tags),
            "{plant} must survive on grass_block"
        );
    }

    // 海草只能在水中实心底上存活，不能在空气中存活；睡莲只能在水面上存活。
    assert!(can_survive("minecraft:seagrass", &access, (2, 61, 2), &tags));
    assert!(!can_survive("minecraft:seagrass", &access, (10, 63, 2), &tags));
    assert!(can_survive("minecraft:lily_pad", &access, (2, 63, 2), &tags));
    assert!(!can_survive("minecraft:lily_pad", &access, (2, 61, 2), &tags));
}

#[test]
fn real_chunks_have_no_land_grass_in_water_and_generate_seagrass() {
    use sc_world::storage::{ChunkGenerationRequest, ChunkKey, WorldGenerator};
    use sc_worldgen::{BuiltinWorldGenerator, CompiledWorldgen};

    let mut sources = common::synthetic_worldgen_sources();
    // 使水域明确处于 ocean 群系并保证水下海床 (y=50) 低于海平面 (y=63)。
    sources.biome_parameters.insert(
        "minecraft/overworld".to_string(),
        br#"{
            "biomes": [
                {"biome":"minecraft:ocean","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}}
            ]
        }"#.to_vec(),
    );
    let ow_str = std::str::from_utf8(&sources.noise_settings["minecraft/overworld"])
        .unwrap()
        .replace(r#""from_y": 0,"#, r#""from_y": -16,"#)
        .replace(r#""to_y": 160,"#, r#""to_y": 100,"#);
    sources.noise_settings.insert("minecraft/overworld".to_string(), ow_str.into_bytes());
    let pack = common::synthetic_pack_sources();
    let assets = Arc::new(CompiledPackAssets::compile(&pack));
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .expect("compile")
        .with_pack_assets(assets);
    let dim = compiled.settings().dimension.clone();
    let gen = BuiltinWorldGenerator::new(&compiled, 0);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));

    let mut seagrass_count = 0usize;
    let mut bad_land_plants: Vec<String> = Vec::new();
    for cx in -2..=2 {
        for cz in -2..=2 {
            let chunk = gen
                .generate_chunk(ChunkGenerationRequest {
                    key: ChunkKey::new(dim.dimension.numeric_id(), ChunkPosition::new(cx, cz)),
                    min_y: dim.min_y,
                    max_y: dim.max_y_inclusive(),
                })
                .expect("gen")
                .expect("chunk");
            for lx in 0..16u8 {
                for lz in 0..16u8 {
                    for y in 40..120 {
                        let n = block_name(chunk.block_at(lx, y, lz).unwrap_or(air));
                        if n == "minecraft:seagrass" || n == "minecraft:kelp" || n == "minecraft:kelp_plant" {
                            if n == "minecraft:seagrass" {
                                seagrass_count += 1;
                            }
                            assert_eq!(
                                block_name(chunk.block_at_layer(1, lx, y, lz).unwrap_or(air)),
                                "minecraft:water",
                                "generated {n} at ({},{y},{}) must be waterlogged on Bedrock Layer 1",
                                cx * 16 + lx as i32,
                                cz * 16 + lz as i32
                            );
                        }
                        if matches!(
                            n.as_str(),
                            "minecraft:short_grass"
                                | "minecraft:tall_grass"
                                | "minecraft:fern"
                                | "minecraft:large_fern"
                                | "minecraft:dandelion"
                                | "minecraft:poppy"
                                | "minecraft:bush"
                                | "minecraft:pink_petals"
                                | "minecraft:leaf_litter"
                        ) {
                            let below = block_name(chunk.block_at(lx, y - 1, lz).unwrap_or(air));
                            let above = block_name(chunk.block_at(lx, y + 1, lz).unwrap_or(air));
                            if below == "minecraft:water" || above == "minecraft:water" {
                                bad_land_plants.push(format!(
                                    "({},{y},{}) {n} below={below} above={above}",
                                    cx * 16 + lx as i32,
                                    cz * 16 + lz as i32
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        bad_land_plants.is_empty(),
        "land grass/flowers must not appear in or on water: {bad_land_plants:?}"
    );
    assert!(
        seagrass_count > 0,
        "OCEAN_FLOOR heightmap + weighted_random_selector fix must generate underwater seagrass"
    );
}

#[test]
fn all_tree_placers_generate_logs_and_leaves() {
    let tags = tags();
    let view = flat_view(63, -64, 319);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
    let lava = BlockRuntimeId(resolve_or_register_default("minecraft:lava"));

    let cherry: &[u8] = br#"{
        "type": "minecraft:tree",
        "below_trunk_provider": "minecraft:soil_beneath_tree",
        "decorators": [],
        "foliage_placer": {"type": "minecraft:cherry_foliage_placer", "corner_hole_chance": 0.25, "hanging_leaves_chance": 0.16666667, "hanging_leaves_extension_chance": 0.33333334, "height": 5, "offset": 0, "radius": 4, "wide_bottom_layer_hole_chance": 0.25},
        "foliage_provider": {"id": "minecraft:cherry_leaves", "properties": {"distance": "7", "persistent": "false", "waterlogged": "false"}},
        "ignore_vines": true,
        "minimum_size": {"type": "minecraft:two_layers_feature_size", "upper_size": 2},
        "trunk_placer": {"type": "minecraft:cherry_trunk_placer", "base_height": 7, "branch_count": 2, "branch_end_offset_from_top": 0, "branch_horizontal_length": 3, "branch_start_offset_from_top": {"min_inclusive": -4, "max_inclusive": -3}, "height_rand_a": 1, "height_rand_b": 0},
        "trunk_provider": {"id": "minecraft:cherry_log", "properties": {"axis": "y"}}
    }"#;
    let azalea: &[u8] = br#"{
        "type": "minecraft:tree",
        "below_trunk_provider": {"id": "minecraft:dirt_with_roots"},
        "decorators": [],
        "foliage_placer": {"type": "minecraft:random_spread_foliage_placer", "foliage_height": 2, "leaf_placement_attempts": 50, "offset": 0, "radius": 3},
        "foliage_provider": {"id": "minecraft:azalea_leaves"},
        "ignore_vines": false,
        "minimum_size": {"type": "minecraft:two_layers_feature_size"},
        "trunk_placer": {"type": "minecraft:bending_trunk_placer", "base_height": 4, "bend_length": 2, "height_rand_a": 2, "height_rand_b": 0, "min_height_for_leaves": 3},
        "trunk_provider": {"id": "minecraft:oak_log", "properties": {"axis": "y"}}
    }"#;
    let mangrove: &[u8] = br##"{
        "type": "minecraft:tree",
        "below_trunk_provider": "minecraft:soil_beneath_tree",
        "decorators": [],
        "foliage_placer": {"type": "minecraft:random_spread_foliage_placer", "foliage_height": 2, "leaf_placement_attempts": 70, "offset": 0, "radius": 3},
        "foliage_provider": {"id": "minecraft:mangrove_leaves"},
        "ignore_vines": true,
        "minimum_size": {"type": "minecraft:two_layers_feature_size", "limit": 2, "upper_size": 2},
        "root_placer": {
            "type": "minecraft:mangrove_root_placer",
            "mangrove_root_placement": {"can_grow_through": "#minecraft:mangrove_roots_can_grow_through", "max_root_length": 15, "max_root_width": 8, "muddy_roots_in": ["minecraft:mud"], "muddy_roots_provider": {"id": "minecraft:muddy_mangrove_roots"}, "random_skew_chance": 0.2},
            "root_provider": {"id": "minecraft:mangrove_roots"},
            "trunk_offset_y": 2
        },
        "trunk_placer": {"type": "minecraft:upwards_branching_trunk_placer", "base_height": 2, "can_grow_through": "#minecraft:mangrove_logs_can_grow_through", "extra_branch_length": 1, "extra_branch_steps": 2, "height_rand_a": 1, "height_rand_b": 4, "place_branch_per_log_probability": 0.5},
        "trunk_provider": {"id": "minecraft:mangrove_log", "properties": {"axis": "y"}}
    }"##;
    let orange_poplar: &[u8] = br#"{
        "type": "minecraft:tree",
        "below_trunk_provider": "minecraft:soil_beneath_tree",
        "decorators": [],
        "foliage_placer": {"type": "minecraft:poplar_foliage_placer", "height": 5, "offset": 0, "radius": 5, "side_hole_chance": 0.15},
        "foliage_provider": {"id": "minecraft:orange_poplar_leaves"},
        "ignore_vines": true,
        "minimum_size": {"type": "minecraft:two_layers_feature_size", "upper_size": 2},
        "trunk_placer": {"type": "minecraft:poplar_trunk_placer", "base_height": 7, "branch_amount": 2, "height_rand_a": 4, "height_rand_b": 0, "trunk_height_above_branches": 4},
        "trunk_provider": {"id": "minecraft:poplar_log", "properties": {"axis": "y"}}
    }"#;
    let dark_oak: &[u8] = br#"{
        "type": "minecraft:tree",
        "below_trunk_provider": "minecraft:soil_beneath_tree",
        "decorators": [],
        "foliage_placer": {"type": "minecraft:dark_oak_foliage_placer", "offset": 0, "radius": 0},
        "foliage_provider": {"id": "minecraft:dark_oak_leaves"},
        "ignore_vines": true,
        "minimum_size": {"type": "minecraft:three_layers_feature_size", "upper_size": 2},
        "trunk_placer": {"type": "minecraft:dark_oak_trunk_placer", "base_height": 6, "height_rand_a": 2, "height_rand_b": 1},
        "trunk_provider": {"id": "minecraft:dark_oak_log", "properties": {"axis": "y"}}
    }"#;
    let spruce: &[u8] = br#"{
        "type": "minecraft:tree",
        "below_trunk_provider": "minecraft:soil_beneath_tree",
        "decorators": [],
        "foliage_placer": {"type": "minecraft:spruce_foliage_placer", "offset": 1, "radius": 2, "trunk_height": 1},
        "foliage_provider": {"id": "minecraft:spruce_leaves"},
        "ignore_vines": true,
        "minimum_size": {"type": "minecraft:two_layers_feature_size", "limit": 2, "upper_size": 2},
        "trunk_placer": {"type": "minecraft:straight_trunk_placer", "base_height": 5, "height_rand_a": 2, "height_rand_b": 1},
        "trunk_provider": {"id": "minecraft:spruce_log", "properties": {"axis": "y"}}
    }"#;

    for (name, bytes, log_name, leaf_name) in [
        ("cherry.json", cherry, "minecraft:cherry_log", "minecraft:cherry_leaves"),
        ("azalea_tree.json", azalea, "minecraft:oak_log", "minecraft:azalea_leaves"),
        ("mangrove.json", mangrove, "minecraft:mangrove_log", "minecraft:mangrove_leaves"),
        ("orange_poplar.json", orange_poplar, "minecraft:poplar_log", "minecraft:orange_poplar_leaves"),
        ("dark_oak.json", dark_oak, "minecraft:dark_oak_log", "minecraft:dark_oak_leaves"),
        ("spruce.json", spruce, "minecraft:spruce_log", "minecraft:spruce_leaves"),
        ("fancy_oak.json", FANCY_OAK_JSON, "minecraft:oak_log", "minecraft:oak_leaves"),
    ] {
        let cfg = parse_tree_config(bytes).unwrap_or_else(|| panic!("{name} parses"));
        let mut rng = ChunkRandom::new(42, false);
        let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
        let placed = generate_tree(&cfg, &mut access, &mut rng, &tags, (8, 64, 8));
        assert!(placed, "{name} must generate on flat grass");
        let writes = access.into_writes();
        let logs = writes.iter().filter(|(_, _, _, b)| block_name(*b) == log_name).count();
        let leaves = writes.iter().filter(|(_, _, _, b)| block_name(*b) == leaf_name).count();
        assert!(logs > 0, "{name} must place {log_name}");
        assert!(leaves > 0, "{name} must place {leaf_name}");
    }
}

#[test]
fn bare_string_state_provider_and_new_features_work() {
    use sc_worldgen::layer3_decoration::vanilla::features::execute;
    use sc_worldgen::layer3_decoration::vanilla::ir::{
        FeatureKind, IntProvider, StateProvider,
    };
    use sc_worldgen::layer3_decoration::vanilla::RunCtx;

    let tags = tags();
    let view = flat_view(63, -64, 319);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));
    let lava = BlockRuntimeId(resolve_or_register_default("minecraft:lava"));

    // 裸字符串 StateProvider（如 taiga_grass.json 的 "minecraft:short_grass" / "minecraft:fern"）
    // 必须解析为对应方块，而非回退成空气。
    let mut rng = ChunkRandom::new(7, false);
    let access = FeatureAccess::new(&view, -64, 319, air, water, lava);
    let sp = StateProvider::Named("minecraft:fern".to_string());
    assert_eq!(block_name(sp.get(&mut rng, &access, (8, 64, 8), &tags)), "minecraft:fern");

    // 末地岛与下界替换团特征执行。
    let biome_names = std::collections::HashMap::new();
    let biome_sets = std::collections::HashMap::new();
    let cold = std::collections::HashSet::new();
    let ctx = RunCtx {
        tags: &tags,
        biome_names: &biome_names,
        biome_feature_sets: &biome_sets,
        cold_biomes: &cold,
        min_y: -64,
        height: 384,
    };
    let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
    assert!(execute(&FeatureKind::EndIsland, &mut access, &mut rng, &ctx, "end_island", (8, 80, 8)));
    assert!(
        access
            .into_writes()
            .iter()
            .any(|(_, _, _, b)| block_name(*b) == "minecraft:end_stone")
    );

    let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
    assert!(execute(
        &FeatureKind::ReplaceBlobs {
            state: StateProvider::Named("minecraft:basalt".to_string()),
            target: "minecraft:stone".to_string(),
            radius: IntProvider::Constant(2),
        },
        &mut access,
        &mut rng,
        &ctx,
        "basalt_blobs",
        (8, 30, 8),
    ));
    assert!(
        access
            .into_writes()
            .iter()
            .any(|(_, _, _, b)| block_name(*b) == "minecraft:basalt")
    );
}

#[test]
fn real_chunks_tree_heights_and_grounding_audit() {
    use sc_world::storage::{ChunkGenerationRequest, ChunkKey, WorldGenerator};
    use sc_worldgen::{BuiltinWorldGenerator, CompiledWorldgen};

    let sources = common::synthetic_worldgen_sources();
    let pack = common::synthetic_pack_sources();
    let assets = Arc::new(CompiledPackAssets::compile(&pack));
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .expect("compile overworld")
        .with_pack_assets(assets);
    let dim = compiled.settings().dimension.clone();
    let gen = BuiltinWorldGenerator::new(&compiled, 0);

    let mut total_trees = 0usize;
    let mut water_or_grass_trunks = Vec::new();
    for (cx, cz) in [(-9, 12), (99, 70), (0, 0), (2, 2)] {
        let chunk = gen
            .generate_chunk(ChunkGenerationRequest {
                key: ChunkKey::new(dim.dimension.numeric_id(), ChunkPosition::new(cx, cz)),
                min_y: dim.min_y,
                max_y: dim.max_y_inclusive(),
            })
            .unwrap()
            .unwrap();
        for lx in 0..16u8 {
            for lz in 0..16u8 {
                let mut y = dim.min_y + 1;
                while y < dim.max_y_inclusive() {
                    let b = chunk.block_at(lx, y, lz).unwrap();
                    let name = block_name(b);
                    if name.ends_with("_log") {
                        let start_y = y;
                        while y < dim.max_y_inclusive()
                            && block_name(chunk.block_at(lx, y, lz).unwrap()) == name
                        {
                            y += 1;
                        }
                        let run_h = y - start_y;
                        let below = block_name(chunk.block_at(lx, start_y - 1, lz).unwrap());
                        total_trees += 1;
                        // 回归守卫：forest 群系（ID 4）不得被 dappled_forest 劫持生成杨树。
                        if (cx, cz) == (-9, 12) || (cx, cz) == (0, 0) {
                            assert!(
                                !name.contains("poplar"),
                                "forest chunk ({cx},{cz}) unexpectedly generated {name}"
                            );
                        }
                        // 垂直主干不得直接坐落在水或短草上（排除矿井地下支撑柱和悬空树枝）。
                        if start_y >= 62
                            && run_h >= 3
                            && matches!(below.as_str(), "minecraft:water" | "minecraft:short_grass")
                        {
                            water_or_grass_trunks.push((cx, cz, lx, start_y, lz, name, below));
                        }
                    } else {
                        y += 1;
                    }
                }
            }
        }
    }
    assert!(total_trees > 0, "expected real chunks to contain trees");
    assert!(
        water_or_grass_trunks.is_empty(),
        "found tree trunks grounded on water/short_grass: {water_or_grass_trunks:?}"
    );
}
