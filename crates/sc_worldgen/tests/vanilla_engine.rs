//! 数据驱动装饰引擎验收：目录编译、树木/矿石真实写入、确定性与种子敏感性。
//!
//! 全部断言基于官方 26.3 datapack 明文参数与 PumpkinMC 算法语义，不参考任何反编译产物。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sc_world::block_dictionary::{BlockStateDictionary, resolve_or_register_default};
use sc_world::chunk::{BlockRuntimeId, Chunk, ChunkPosition};
use sc_world::generation::view::{BaseSnapshot, GenerationView};
use sc_worldgen::layer3_decoration::access::FeatureAccess;
use sc_worldgen::layer3_decoration::vanilla::catalog::parse_tree_config;
use sc_worldgen::layer3_decoration::vanilla::tree::generate_tree;
use sc_worldgen::layer3_decoration::BlockTags;
use sc_worldgen::random::ChunkRandom;
use sc_worldgen::layer3_decoration::VanillaCatalog;
use sc_worldgen::{CompiledPackAssets, DimensionKind, WorldgenPackSources};

fn wg_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40/definitions/worldgen")
}

fn load_json_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn visit(base: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                visit(base, &p, out);
            } else if p.extension().is_some_and(|e| e == "json") {
                if let Ok(rel) = p.strip_prefix(base) {
                    let key = rel.with_extension("").to_string_lossy().replace('\\', "/");
                    if let Ok(bytes) = std::fs::read(&p) {
                        out.insert(key, bytes);
                    }
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(dir, dir, &mut out);
    out
}

fn tags() -> BlockTags {
    BlockTags::from_sources(&load_json_tree(&wg_root().join("block_tags")))
}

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
    let defs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40/definitions");
    let wg = defs.join("worldgen");
    let pack = WorldgenPackSources {
        biome_ids_json: std::fs::read(defs.join("biome_ids.json")).ok(),
        configured_features: load_json_tree(&wg.join("configured_feature")),
        placed_features: load_json_tree(&wg.join("placed_feature")),
        worldgen_biomes: load_json_tree(&wg.join("biome")),
        block_tags: load_json_tree(&wg.join("block_tags")),
        block_state_providers: load_json_tree(&wg.join("block_state_provider")),
        ..Default::default()
    };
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
    let bytes = std::fs::read(wg_root().join("configured_feature/oak.json")).unwrap();
    let cfg = parse_tree_config(&bytes).expect("oak parses");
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
    let bytes = std::fs::read(wg_root().join("configured_feature/fancy_oak.json")).unwrap();
    let cfg = parse_tree_config(&bytes).expect("fancy oak parses");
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
    let bytes = std::fs::read(wg_root().join("configured_feature/ore_dirt.json")).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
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
    use sc_worldgen::{BuiltinWorldGenerator, CompiledWorldgen, WorldgenSources};

    let defs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40/definitions");
    let wg = defs.join("worldgen");
    let sources = WorldgenSources {
        density_functions: load_json_tree(&wg.join("density_function")),
        noises: load_json_tree(&wg.join("noise")),
        noise_settings: load_json_tree(&wg.join("noise_settings")),
        material_rules: load_json_tree(&wg.join("material_rule")),
        surface_rules: load_json_tree(&wg.join("surface_rule")),
        biome_parameters: load_json_tree(&wg.join("multi_noise_biome_source_parameter_list")),
    };
    let pack = WorldgenPackSources {
        biome_ids_json: std::fs::read(defs.join("biome_ids.json")).ok(),
        configured_features: load_json_tree(&wg.join("configured_feature")),
        placed_features: load_json_tree(&wg.join("placed_feature")),
        worldgen_biomes: load_json_tree(&wg.join("biome")),
        block_tags: load_json_tree(&wg.join("block_tags")),
        block_state_providers: load_json_tree(&wg.join("block_state_provider")),
        worldgen_structure_sets: load_json_tree(&wg.join("structure_set")),
        ..Default::default()
    };
    let assets = Arc::new(CompiledPackAssets::compile(&pack));
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .expect("compile")
        .with_pack_assets(assets);
    let dim = compiled.settings().dimension.clone();
    let gen = BuiltinWorldGenerator::new(&compiled, 0);
    let air = BlockRuntimeId(resolve_or_register_default("minecraft:air"));

    let mut seagrass_count = 0usize;
    let mut bad_land_plants: Vec<String> = Vec::new();
    // 覆盖 seed=0 海洋 (-1..=1, -1..=1) 与平原 (7..=9, 7..=9)
    for &(cx, cz) in &[
        (-1, -1), (0, 0), (1, 0), (0, 1),
        (7, 8), (8, 8), (9, 8), (8, 9),
    ] {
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

    for (file, log_name, leaf_name) in [
        ("cherry.json", "minecraft:cherry_log", "minecraft:cherry_leaves"),
        ("azalea_tree.json", "minecraft:oak_log", "minecraft:azalea_leaves"),
        ("mangrove.json", "minecraft:mangrove_log", "minecraft:mangrove_leaves"),
        ("orange_poplar.json", "minecraft:poplar_log", "minecraft:orange_poplar_leaves"),
        ("dark_oak.json", "minecraft:dark_oak_log", "minecraft:dark_oak_leaves"),
        ("spruce.json", "minecraft:spruce_log", "minecraft:spruce_leaves"),
        ("fancy_oak.json", "minecraft:oak_log", "minecraft:oak_leaves"),
    ] {
        let bytes = std::fs::read(wg_root().join("configured_feature").join(file)).unwrap();
        let cfg = parse_tree_config(&bytes).unwrap_or_else(|| panic!("{file} parses"));
        let mut rng = ChunkRandom::new(42, false);
        let mut access = FeatureAccess::new(&view, -64, 319, air, water, lava);
        let placed = generate_tree(&cfg, &mut access, &mut rng, &tags, (8, 64, 8));
        assert!(placed, "{file} must generate on flat grass");
        let writes = access.into_writes();
        let logs = writes.iter().filter(|(_, _, _, b)| block_name(*b) == log_name).count();
        let leaves = writes.iter().filter(|(_, _, _, b)| block_name(*b) == leaf_name).count();
        assert!(logs > 0, "{file} must place {log_name}");
        assert!(leaves > 0, "{file} must place {leaf_name}");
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
    use sc_worldgen::{BuiltinWorldGenerator, CompiledWorldgen, WorldgenSources};

    let wg = wg_root();
    let defs = wg.parent().unwrap();
    let sources = WorldgenSources {
        density_functions: load_json_tree(&wg.join("density_function")),
        noises: load_json_tree(&wg.join("noise")),
        noise_settings: load_json_tree(&wg.join("noise_settings")),
        material_rules: load_json_tree(&wg.join("material_rule")),
        surface_rules: load_json_tree(&wg.join("surface_rule")),
        biome_parameters: load_json_tree(&wg.join("multi_noise_biome_source_parameter_list")),
    };
    let pack = WorldgenPackSources {
        biome_ids_json: std::fs::read(defs.join("biome_ids.json")).ok(),
        configured_features: load_json_tree(&wg.join("configured_feature")),
        placed_features: load_json_tree(&wg.join("placed_feature")),
        worldgen_biomes: load_json_tree(&wg.join("biome")),
        block_tags: load_json_tree(&wg.join("block_tags")),
        block_state_providers: load_json_tree(&wg.join("block_state_provider")),
        worldgen_structure_sets: load_json_tree(&wg.join("structure_set")),
        ..Default::default()
    };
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
