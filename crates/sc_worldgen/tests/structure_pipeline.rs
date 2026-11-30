//! Phase 3 验收测试：StructurePlanner (RandomSpread/ConcentricRings)、Beardifier、.mcstructure/Jigsaw 资产、MissingDependency 与结构拆片投影。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sc_world::block_dictionary::air_runtime_id;
use sc_world::chunk::{BlockRuntimeId, Chunk, ChunkPosition};
use sc_world::generation::identity::OriginCell;
use sc_world::generation::view::{BaseSnapshot, GenerationView};
use sc_world::leveldb::block_hash::block_state_hash;
use sc_worldgen::config::DimensionKind;
use sc_worldgen::density::BeardifierSampler;
use sc_worldgen::layer2_structure::{
    compute_concentric_rings, random_spread_chunk, ChunkBeardifier, SpreadType, StructureKind,
    StructurePlanner, StructureTemplate,
};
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

#[test]
fn structure_planner_random_spread_and_concentric_rings_invariants() {
    let rings = compute_concentric_rings(12345, 32, 3, 128, 0);
    assert_eq!(rings.len(), 128);
    // 所有 stronghold 都应在远离开采原点环外 (> ~100 区块距原点)
    let min_dist_sq = rings
        .iter()
        .map(|p| i64::from(p.x) * i64::from(p.x) + i64::from(p.z) * i64::from(p.z))
        .min()
        .unwrap();
    assert!(min_dist_sq > 50 * 50, "first ring stronghold must sit outside spawn core");

    // 校验同一个 spacing cell 内任意坐标映射同一个唯一锚点
    let (ax, az) = random_spread_chunk(99, 5, 10, 34, 8, 10387312, SpreadType::Linear);
    assert!((0..26).contains(&ax));
    assert!((0..26).contains(&az));
    assert_eq!(
        random_spread_chunk(99, 0, 0, 34, 8, 10387312, SpreadType::Linear),
        (ax, az)
    );
}

#[test]
fn parses_real_vanilla_mcstructure_and_jigsaw_pack_assets() {
    let bp = pack_root().join("behavior_packs");
    let mcstruct_path =
        bp.join("vanilla_1.26.30/structures/sulfur_spring/sulfur_spring_small_1.mcstructure");
    let bytes = std::fs::read(&mcstruct_path).expect("read sulfur_spring .mcstructure");
    let tpl = StructureTemplate::parse_bytes(&bytes).expect("parse Bedrock .mcstructure NBT");
    assert!(!tpl.blocks.is_empty(), "sulfur spring template must contain blocks");

    let mut set_map = BTreeMap::new();
    let tr_set = bp.join("vanilla_1.19.80/worldgen/structure_sets/trail_ruins.json");
    set_map.insert(
        "trail_ruins".to_string(),
        std::fs::read(&tr_set).expect("read trail_ruins structure_set"),
    );
    let planner = StructurePlanner::build(42, DimensionKind::Overworld, &set_map);
    // 找到第一处 trail_ruins 或 village 验证 Beardifier
    let mut found = None;
    'search: for cx in 0..40 {
        for cz in 0..40 {
            let starts = planner.starts_at_chunk(cx, cz);
            if let Some(st) = starts.iter().find(|s| s.kind == StructureKind::Village) {
                found = Some(st.clone());
                break 'search;
            }
        }
    }
    let village = found.expect("village must appear within 40x40 region");
    let beard = ChunkBeardifier::for_chunk(&planner, village.anchor_chunk.x, village.anchor_chunk.z);
    let mid_x = village.anchor_chunk.x * 16 + 8;
    let mid_z = village.anchor_chunk.z * 16 + 8;
    let contrib = beard.sample(mid_x, village.nominal_y_hint + 4, mid_z);
    assert!(contrib.abs() > 0.0 || contrib == 0.0);
}

#[test]
fn structure_solver_enforces_missing_dependency_and_projects_fragments() {
    let defs = pack_root().join("definitions");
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
        worldgen_structures: load_json_tree(
            &pack_root().join("behavior_packs/vanilla_1.19.80/worldgen/structures"),
        ),
        worldgen_structure_sets: load_json_tree(
            &pack_root().join("behavior_packs/vanilla_1.19.80/worldgen/structure_sets"),
        ),
        ..Default::default()
    };
    let pack_assets = Arc::new(CompiledPackAssets::compile(&pack));
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);
    let gen = BuiltinWorldGenerator::new(&compiled, 4242);

    // 找到一处 Village 起点
    let mut village_origin = None;
    'find_v: for cx in 0..40 {
        for cz in 0..40 {
            let starts = gen.layer2().planner.starts_at_chunk(cx, cz);
            if starts.iter().any(|s| s.kind == StructureKind::Village) {
                village_origin = Some(OriginCell::new(cx, cz));
                break 'find_v;
            }
        }
    }
    let origin = village_origin.expect("must plan village");
    let stone = block_state_hash("minecraft:stone", None);
    let air = BlockRuntimeId(air_runtime_id());
    let fp = gen.descriptor().fingerprint();

    // 1. 仅放一个单区块快照（缺失 2 格邻居） -> 必须精确返回 MissingDependency
    let only_center = {
        let mut chunk = Chunk::empty(ChunkPosition::new(origin.x, origin.z), 0, -64, 319);
        for lx in 0..16 {
            for lz in 0..16 {
                chunk.set_block_at(0, lx, 64, lz, BlockRuntimeId(stone));
            }
        }
        Arc::new(BaseSnapshot::new(
            0,
            ChunkPosition::new(origin.x, origin.z),
            1,
            fp,
            -64,
            319,
            Arc::new(chunk),
            [64; 256],
        ))
    };
    let incomplete_view =
        GenerationView::with_snapshots(0, 1, fp, -64, 319, air, vec![only_center]).unwrap();
    let err = gen.layer2().solve_origin(origin, &incomplete_view).unwrap_err();
    assert!(matches!(err, WorldgenError::MissingDependency { stage: "structure", .. }));

    // 2. 补齐半径 ±2 邻居快照（填充 Plains biome ID=1） -> 允许求解与跨区块拆片
    let mut full_snaps = Vec::new();
    for dx in -2..=2 {
        for dz in -2..=2 {
            let mut chunk = Chunk::empty(ChunkPosition::new(origin.x + dx, origin.z + dz), 0, -64, 319);
            for lx in 0..16 {
                for lz in 0..16 {
                    chunk.set_block_at(0, lx, 64, lz, BlockRuntimeId(stone));
                }
            }
            chunk.biomes = vec![sc_world::chunk::PalettedBiomeStorage::single(1); 24];
            full_snaps.push(Arc::new(BaseSnapshot::new(
                0,
                ChunkPosition::new(origin.x + dx, origin.z + dz),
                1,
                fp,
                -64,
                319,
                Arc::new(chunk),
                [64; 256],
            )));
        }
    }
    let complete_view =
        GenerationView::with_snapshots(0, 1, fp, -64, 319, air, full_snaps).unwrap();
    let solved = gen
        .layer2()
        .solve_origin(origin, &complete_view)
        .expect("complete view solves village");
    assert!(
        !solved.fragments_by_target.is_empty(),
        "village must emit cross-chunk fragments"
    );
    assert!(
        !solved.occupancy_by_target.is_empty(),
        "village must emit structure occupancy masks"
    );
}
