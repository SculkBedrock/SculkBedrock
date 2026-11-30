//! 集成测试：PRNG 确定性、版本包 `ExtentRegistry`、`DecorationLayerSolver` 依赖与屏蔽掩码、
//! 端到端三层 (`Base -> Structure -> Decoration`) 并发确定性与有界 spillover 验证。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::{BlockRuntimeId, Chunk, ChunkPosition};
use sc_world::generation::error::GenerationContractError;
use sc_world::generation::identity::OriginCell;
use sc_world::generation::view::{BaseSnapshot, GenerationView};
use sc_world::leveldb::block_hash::block_state_hash;
use sc_world::storage::{ChunkGenerationRequest, ChunkKey, WorldGenerator};
use sc_worldgen::layer2_structure::{StructureBoundingBox, StructureOccupancyMask};
use sc_worldgen::random::{LegacyRandom, RngSource, Xoroshiro128PlusPlus};
use sc_worldgen::{
    BuiltinWorldGenerator, CompiledPackAssets, CompiledWorldgen, WorldgenError,
    WorldgenPackSources, WorldgenSources,
};

fn pack_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40")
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

fn load_worldgen_sources() -> (WorldgenSources, Arc<CompiledPackAssets>) {
    let root = pack_root();
    let defs = root.join("definitions");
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
        feature_rules: load_json_tree(&defs.join("feature_rules")),
        worldgen_structure_sets: load_json_tree(&wg.join("structure_set")),
        ..Default::default()
    };
    (sources, Arc::new(CompiledPackAssets::compile(&pack)))
}

#[test]
fn random_sources_are_deterministic_across_instances() {
    let mut x1 = Xoroshiro128PlusPlus::from_seed(123456789);
    let mut x2 = Xoroshiro128PlusPlus::from_seed(123456789);
    for _ in 0..64 {
        assert_eq!(x1.next_i64(), x2.next_i64());
        assert_eq!(x1.next_f64().to_bits(), x2.next_f64().to_bits());
    }

    let mut l1 = LegacyRandom::new(-987654321);
    let mut l2 = LegacyRandom::new(-987654321);
    for _ in 0..64 {
        assert_eq!(l1.next_i32_bound(17), l2.next_i32_bound(17));
        assert_eq!(l1.next_gaussian().to_bits(), l2.next_gaussian().to_bits());
    }
}

#[test]
fn generation_view_reports_missing_neighbor_snapshot() {
    let chunk = Chunk::empty(ChunkPosition::new(0, 0), 0, -64, 319);
    let base = Arc::new(BaseSnapshot::new(
        0,
        ChunkPosition::new(0, 0),
        1,
        0x1111,
        -64,
        319,
        Arc::new(chunk),
        [64; 256],
    ));
    let view = GenerationView::with_snapshots(
        0,
        1,
        0x1111,
        -64,
        319,
        BlockRuntimeId(air_runtime_id()),
        vec![base],
    )
    .unwrap();

    let stone = block_state_hash("minecraft:stone", None);
    let _ = stone;
    let err = view.surface_height_at(16, 0).unwrap_err();
    assert!(matches!(
        err,
        GenerationContractError::MissingDependency { chunk_x: 1, chunk_z: 0, .. }
    ));
}

#[test]
fn decoration_solver_rejects_missing_neighbor_dependency() {
    let (sources, pack_assets) = load_worldgen_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);
    let gen = BuiltinWorldGenerator::new(&compiled, 2026);
    let center = gen.generate_base_snapshot(1, 0, 0);
    let incomplete_view = GenerationView::with_snapshots(
        0,
        1,
        gen.descriptor().fingerprint(),
        -64,
        319,
        BlockRuntimeId(air_runtime_id()),
        vec![center],
    )
    .unwrap();

    let err = gen
        .layer3()
        .solve_origin(OriginCell::new(0, 0), &incomplete_view, &[])
        .unwrap_err();
    assert!(
        matches!(err, WorldgenError::MissingDependency { stage: "decoration", .. }),
        "expected MissingDependency in layer3 when 3x3 base halo is incomplete, got {err:?}"
    );
}

#[test]
fn decoration_solver_respects_structure_occupancy_mask_and_extent_bounds() {
    let (sources, pack_assets) = load_worldgen_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);
    let gen = BuiltinWorldGenerator::new(&compiled, 777);

    let mut snaps = Vec::new();
    for dx in -1..=1 {
        for dz in -1..=1 {
            snaps.push(gen.generate_base_snapshot(1, dx, dz));
        }
    }
    let view = GenerationView::with_snapshots(
        0,
        1,
        gen.descriptor().fingerprint(),
        -64,
        319,
        BlockRuntimeId(air_runtime_id()),
        snaps,
    )
    .unwrap();

    // 使用巨型结构占用掩码遮罩 (0, 0) 全列 Y=[0..=300]，断言 Layer 3 不再污染室内同时仍生成深层地下特征
    let protected_box = StructureBoundingBox {
        min_x: 0,
        min_y: 0,
        min_z: 0,
        max_x: 15,
        max_y: 300,
        max_z: 15,
    };
    let mask = StructureOccupancyMask {
        boxes: vec![protected_box],
    };
    let origin = OriginCell::new(0, 0);
    let res = gen
        .layer3()
        .solve_origin(origin, &view, &[&mask])
        .expect("solve_origin with full 3x3 halo");

    assert!(
        !res.fragments_by_target.is_empty(),
        "expected underground/neighbor features even with center protected"
    );

    for ((tx, tz), frags) in &res.fragments_by_target {
        for frag in frags {
            let ext = gen
                .layer3()
                .extent_registry
                .extent_of(frag.fragment_id.feature.feature_type);
            assert!(
                (*tx - origin.x).abs() <= i32::from(ext.write_radius_chunks)
                    && (*tz - origin.z).abs() <= i32::from(ext.write_radius_chunks),
                "fragment target ({tx},{tz}) exceeded write_radius {} for {:?}",
                ext.write_radius_chunks,
                frag.fragment_id.feature.feature_type
            );
            for w in &frag.writes {
                let wx = tx * 16 + i32::from(w.local_x);
                let wz = tz * 16 + i32::from(w.local_z);
                assert!(
                    !protected_box.contains(wx, w.y, wz),
                    "Layer 3 decoration must NEVER overwrite StructureOccupancyMask at ({wx}, {}, {wz})",
                    w.y
                );
            }
        }
    }
}

#[test]
fn three_layer_overworld_and_nether_e2e_deterministic_parallel() {
    let (sources, pack_assets) = load_worldgen_sources();
    let compiled_ow = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(Arc::clone(&pack_assets));
    let gen_seq = Arc::new(BuiltinWorldGenerator::new(&compiled_ow, 42));
    let gen_par = Arc::new(BuiltinWorldGenerator::new(&compiled_ow, 42));

    let test_coords = [(0, 0), (1, 0), (0, 1), (-1, -1)];
    let mut seq_chunks = Vec::new();
    for &(cx, cz) in &test_coords {
        let c = gen_seq
            .generate_chunk(ChunkGenerationRequest {
                key: ChunkKey::new(0, ChunkPosition::new(cx, cz)),
                min_y: -64,
                max_y: 319,
            })
            .unwrap()
            .expect("generated chunk");
        assert!(
            c.block_at(4, -64, 4).unwrap().0 == resolve_or_register_default("minecraft:bedrock"),
            "bedrock floor missing at ({cx},{cz})"
        );
        seq_chunks.push(c);
    }

    // 4 线程逆序并发生成，断言每格方块与单线程顺序完全逐字节一致
    let handles: Vec<_> = test_coords
        .iter()
        .rev()
        .map(|&(cx, cz)| {
            let g = Arc::clone(&gen_par);
            thread::spawn(move || {
                g.generate_chunk(ChunkGenerationRequest {
                    key: ChunkKey::new(0, ChunkPosition::new(cx, cz)),
                    min_y: -64,
                    max_y: 319,
                })
                .unwrap()
                .unwrap()
            })
        })
        .collect();
    let mut par_chunks: Vec<Chunk> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    par_chunks.reverse();

    for (idx, (seq_c, par_c)) in seq_chunks.iter().zip(par_chunks.iter()).enumerate() {
        for lx in [0u8, 5, 11, 15] {
            for lz in [0u8, 7, 13] {
                for y in [-64, -32, 0, 32, 64, 96] {
                    assert_eq!(
                        seq_c.block_at(lx, y, lz),
                        par_c.block_at(lx, y, lz),
                        "chunk #{idx} divergence at ({lx},{y},{lz})"
                    );
                }
            }
        }
    }

    // 下界端到端三层生成验证（验证基岩顶底 + 下界矿/装饰正常生成）
    let compiled_nether = CompiledWorldgen::compile(&sources, "minecraft:nether")
        .unwrap()
        .with_pack_assets(pack_assets);
    let gen_nether = BuiltinWorldGenerator::new(&compiled_nether, 999);
    let nether_chunk = gen_nether
        .generate_chunk(ChunkGenerationRequest {
            key: ChunkKey::new(1, ChunkPosition::new(0, 0)),
            min_y: 0,
            max_y: 127,
        })
        .unwrap()
        .expect("nether chunk");
    assert_eq!(
        nether_chunk.block_at(2, 0, 2).unwrap().0,
        resolve_or_register_default("minecraft:bedrock")
    );
    assert_eq!(
        nether_chunk.block_at(2, 127, 2).unwrap().0,
        resolve_or_register_default("minecraft:bedrock")
    );

    // 校验显式 spillover 限流器（当存在跨区块 outgoing fragments 时 max=0 会报错，而充足额度成功）
    let bundle = gen_seq.orchestrator().generate_target_bundle(0, 0).unwrap();
    if !bundle.outgoing_fragments.is_empty() {
        assert!(gen_seq
            .orchestrator()
            .generate_chunk_with_bounded_spillover(0, 0, 0)
            .is_err());
    }
    let bounded_ok = gen_seq
        .orchestrator()
        .generate_chunk_with_bounded_spillover(0, 0, 65536)
        .unwrap();
    assert_eq!(
        bounded_ok.chunk.block_at(3, -64, 3),
        seq_chunks[0].block_at(3, -64, 3)
    );
}

#[test]
fn phase5_world_chunk_provider_executor_and_region_owner_e2e() {
    use sc_world::chunk_executor::WorldChunkExecutor;
    use sc_world::generation::GenerationControlState;
    use sc_world::manager::MinecraftWorldId;
    use sc_world::storage::{InMemoryWorldStorage, WorldChunkProvider};

    let (sources, pack_assets) = load_worldgen_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);
    let generator = Arc::new(BuiltinWorldGenerator::new(&compiled, 12345));
    let descriptor = generator.descriptor().clone();

    let storage = Arc::new(InMemoryWorldStorage::default());
    let provider = WorldChunkProvider::new(storage)
        .with_generator_and_descriptor(generator.clone(), descriptor, 0)
        .expect("provider binds descriptor cleanly");
    assert!(provider.generation_coordinator().is_some());

    let world_id = MinecraftWorldId::random();
    let executor = WorldChunkExecutor::new(2).expect("chunk executor");

    // 提交 3 个不同 2x2 Region 的区块并发异步生成
    let coords = [(0, 0), (2, 0), (-1, -1)];
    let receivers: Vec<_> = coords
        .iter()
        .map(|&(cx, cz)| {
            let key = ChunkKey::new(0, ChunkPosition::new(cx, cz));
            let rx = executor
                .try_submit(world_id.clone(), provider.clone(), key, -64, 319)
                .expect("submit chunk load");
            (key, rx)
        })
        .collect();

    let coord = provider.generation_coordinator().unwrap();
    for (key, rx) in receivers {
        let outcome = rx.blocking_recv().expect("worker delivers outcome");
        let opt = outcome.as_ref().as_ref().expect("chunk generation ok");
        let col = opt.as_ref().expect("chunk column present");
        let cert = col.ready_certificate().expect("ready certificate set");
        cert.validate().expect("certificate valid");

        let (epoch, state, _) = coord.region_chunk_state(key).expect("region record");
        assert_eq!(epoch, 1);
        assert_eq!(state, GenerationControlState::Ready);

        // 与直调 BuiltinWorldGenerator::generate_chunk 逐体素对比验证无分歧
        let direct = generator
            .generate_chunk(ChunkGenerationRequest {
                key,
                min_y: -64,
                max_y: 319,
            })
            .unwrap()
            .unwrap();
        let guard = col.read();
        for lx in [0u8, 8, 15] {
            for lz in [0u8, 8, 15] {
                for y in [-64, 0, 64] {
                    assert_eq!(guard.block_at(lx, y, lz), direct.block_at(lx, y, lz));
                }
            }
        }
    }

    executor.shutdown();
    provider.shutdown_generation();
    let (epoch_after, _, _) = coord
        .region_chunk_state(ChunkKey::new(0, ChunkPosition::new(0, 0)))
        .unwrap();
    assert_eq!(epoch_after, 2, "shutdown fences active region epochs");
}

#[test]
fn overworld_spawn_finder_and_beardifier_filter_match_vanilla_parity() {
    let (sources, pack_assets) = load_worldgen_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);

    let gen_user_seed = BuiltinWorldGenerator::new(&compiled, -4046542736718616516i64);
    assert_eq!(gen_user_seed.find_spawn_xz(), Some((29, 14)));
    let (sx, sy, sz) = gen_user_seed.find_land_spawn().expect("land spawn present");
    assert_eq!((sx, sz), (29, 14));
    assert!(sy >= 64, "spawn Y must sit on dry ground above sea level, got {sy}");

    // 校验 Beardifier 群系过滤：(9, 0) 的非丛林神庙假锚点不得篡改河流区块 (8, 0) 的基础地形
    let base_80 = gen_user_seed.generate_base_chunk(8, 0);
    let (raw_80, _) = gen_user_seed.layer1().generate_base_chunk(8, 0);
    for lx in 0..16u8 {
        for lz in 0..16u8 {
            for y in 40..=90 {
                assert_eq!(
                    base_80.block_at(lx, y, lz),
                    raw_80.block_at(lx, y, lz),
                    "invalid structure beardifier distorted chunk (8, 0) at ({lx}, {y}, {lz})"
                );
            }
        }
    }

    // 校验 (5, 4) 非深暗之域不得误刷远古城市
    let chunk_54 = gen_user_seed
        .generate_chunk(ChunkGenerationRequest {
            key: ChunkKey::new(0, ChunkPosition::new(5, 4)),
            min_y: -64,
            max_y: 319,
        })
        .unwrap()
        .unwrap();
    let reinforced = resolve_or_register_default("minecraft:reinforced_deepslate");
    for lx in 0..16u8 {
        for lz in 0..16u8 {
            assert_ne!(
                chunk_54.block_at(lx, -51, lz).map(|b| b.0),
                Some(reinforced),
                "ancient city must not spawn outside deep_dark"
            );
        }
    }

    let gen_zero = BuiltinWorldGenerator::new(&compiled, 0);
    assert_eq!(gen_zero.find_spawn_xz(), Some((-31, 6)));
    let (zx, zy, zz) = gen_zero.find_land_spawn().expect("zero-seed land spawn");
    assert_eq!((zx, zz), (-31, 6));
    assert!(zy >= 64);
}

#[test]
fn overworld_trees_flowers_vegetation_and_bedrock_palette_names_generate() {
    use sc_world::block_dictionary::BlockStateDictionary;

    let (sources, pack_assets) = load_worldgen_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);

    let count_blocks = |chunk: &Chunk, name: &str| -> usize {
        let id = resolve_or_register_default(name);
        let mut n = 0usize;
        for lx in 0..16u8 {
            for lz in 0..16u8 {
                for y in -64..=200 {
                    if chunk.block_at(lx, y, lz).is_some_and(|b| b.0 == id) {
                        n += 1;
                    }
                }
            }
        }
        n
    };

    // Seed 0: 森林 (-2, 0) 有橡树+白桦，平原 (8, 8) 有多种花与草，河流/林边 (0, 0) 有甘蔗(reeds)和海草
    let gen_zero = BuiltinWorldGenerator::new(&compiled, 0);
    let forest = gen_zero
        .generate_chunk(ChunkGenerationRequest {
            key: ChunkKey::new(0, ChunkPosition::new(-2, 0)),
            min_y: -64,
            max_y: 319,
        })
        .unwrap()
        .unwrap();
    assert!(count_blocks(&forest, "minecraft:oak_log") > 0, "forest missing oak_log");
    assert!(count_blocks(&forest, "minecraft:oak_leaves") > 0, "forest missing oak_leaves");
    assert!(count_blocks(&forest, "minecraft:birch_log") > 0, "forest missing birch_log");
    assert!(count_blocks(&forest, "minecraft:short_grass") > 0, "forest missing short_grass");
    assert!(count_blocks(&forest, "minecraft:granite") > 0, "underground missing granite");

    let plains = gen_zero
        .generate_chunk(ChunkGenerationRequest {
            key: ChunkKey::new(0, ChunkPosition::new(8, 8)),
            min_y: -64,
            max_y: 319,
        })
        .unwrap()
        .unwrap();
    let flower_total = [
        "minecraft:dandelion",
        "minecraft:poppy",
        "minecraft:cornflower",
        "minecraft:oxeye_daisy",
        "minecraft:azure_bluet",
        "minecraft:red_tulip",
    ]
    .iter()
    .map(|f| count_blocks(&plains, f))
    .sum::<usize>();
    assert!(flower_total > 0, "plains chunk (8, 8) missing flowers");
    assert!(count_blocks(&plains, "minecraft:short_grass") > 0, "plains missing short_grass");

    let river_chunk = gen_zero
        .generate_chunk(ChunkGenerationRequest {
            key: ChunkKey::new(0, ChunkPosition::new(0, 0)),
            min_y: -64,
            max_y: 319,
        })
        .unwrap()
        .unwrap();
    assert!(count_blocks(&river_chunk, "minecraft:reeds") > 0, "riverbank should use Bedrock minecraft:reeds");

    // Seed -4046542736718616516：针叶林区域应产出云杉与地表植被。
    //
    // 注意：26.3 的 `minecraft:taiga` 第 9 步只含 `patch_grass_taiga_2`（短草）与
    // `patch_large_fern`，不再有蕨（fern）斑块；且单个区块可能整块是海滩/古老松林，
    // 因此按 3x3 区域汇总断言，避免依赖单区块运气。
    let gen_user = BuiltinWorldGenerator::new(&compiled, -4046542736718616516i64);
    let (mut spruce_logs, mut spruce_leaves, mut ground_veg) = (0usize, 0usize, 0usize);
    for cx in 0..3 {
        for cz in 0..3 {
            let chunk = gen_user
                .generate_chunk(ChunkGenerationRequest {
                    key: ChunkKey::new(0, ChunkPosition::new(cx, cz)),
                    min_y: -64,
                    max_y: 319,
                })
                .unwrap()
                .unwrap();
            spruce_logs += count_blocks(&chunk, "minecraft:spruce_log");
            spruce_leaves += count_blocks(&chunk, "minecraft:spruce_leaves");
            ground_veg += count_blocks(&chunk, "minecraft:short_grass")
                + count_blocks(&chunk, "minecraft:large_fern");
        }
    }
    assert!(spruce_logs > 0, "taiga region missing spruce_log");
    assert!(spruce_leaves > 0, "taiga region missing spruce_leaves");
    assert!(ground_veg > 0, "taiga region missing ground vegetation");

    // 确认未使用基岩调色板不存在的裸名称 (sugar_cane / rooted_dirt / dirt_path)
    let dict = BlockStateDictionary::global();
    assert!(dict.first_hash_of("minecraft:sugar_cane").is_none());
    assert!(dict.first_hash_of("minecraft:rooted_dirt").is_none());
    assert!(dict.first_hash_of("minecraft:dirt_path").is_none());
}
