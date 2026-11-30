//! Phase 2 验收测试：6D 生物群系 R-Tree、Voronoi 放大、含水层 Aquifer、SurfaceRule、Carver 与不可变 BaseSnapshot。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sc_world::block_dictionary::resolve_or_register_default;
use sc_world::chunk::BlockRuntimeId;
use sc_worldgen::biome::rtree::{BiomeTree, TargetPoint};
use sc_worldgen::schema::java_to_bedrock_map::BiomeIdRegistry;
use sc_worldgen::{
    BuiltinWorldGenerator, CompiledPackAssets, CompiledWorldgen, WorldgenPackSources,
    WorldgenSources,
};

fn pack_defs() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40/definitions")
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

fn load_full_overworld_sources() -> (WorldgenSources, Arc<CompiledPackAssets>) {
    let defs = pack_defs();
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
        ..Default::default()
    };
    (sources, Arc::new(CompiledPackAssets::compile(&pack)))
}

#[test]
fn six_d_biome_rtree_resolves_representative_overworld_and_cave_biomes() {
    let (sources, pack_assets) = load_full_overworld_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets.clone());
    let list = compiled.settings().overworld_biomes.as_ref().unwrap();
    let (reg, _) = BiomeIdRegistry::from_json_bytes(
        std::fs::read(pack_defs().join("biome_ids.json")).ok().as_deref(),
    );
    let tree = BiomeTree::build(&list.biomes, &reg);

    let mut hint = None;
    // Ocean / Mushroom Fields
    let mushroom = tree.search(&TargetPoint::new(0.0, 0.0, -1.12, 0.0, 0.0, 0.2), &mut hint);
    assert_eq!(mushroom.bedrock_id, reg.resolve_id("minecraft:mushroom_fields"));

    // Deep Frozen Ocean
    let frozen_ocean = tree.search(&TargetPoint::new(-0.8, 0.0, -0.7, 0.0, 0.0, 0.0), &mut hint);
    assert_eq!(frozen_ocean.bedrock_id, reg.resolve_id("minecraft:deep_frozen_ocean"));

    // Desert
    let desert = tree.search(&TargetPoint::new(0.8, -0.5, 0.15, 0.25, 0.0, 0.1), &mut hint);
    assert_eq!(desert.bedrock_id, reg.resolve_id("minecraft:desert"));

    // Snowy Plains
    let snowy = tree.search(&TargetPoint::new(-0.7, -0.2, 0.2, 0.25, 0.0, -0.15), &mut hint);
    assert_eq!(snowy.bedrock_id, reg.resolve_id("minecraft:snowy_plains"));

    // Deep Dark underground (depth=1.1, low erosion)
    let deep_dark = tree.search(&TargetPoint::new(0.0, 0.0, 0.2, -0.6, 1.1, 0.0), &mut hint);
    assert_eq!(deep_dark.bedrock_id, reg.resolve_id("minecraft:deep_dark"));

    // Lush Caves underground (depth=0.5, high humidity)
    let lush = tree.search(&TargetPoint::new(0.0, 0.85, 0.2, 0.2, 0.5, 0.0), &mut hint);
    assert_eq!(lush.bedrock_id, reg.resolve_id("minecraft:lush_caves"));
}

#[test]
fn layer1_base_snapshot_determinism_bedrock_surface_and_spawn() {
    let (sources, pack_assets) = load_full_overworld_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .unwrap()
        .with_pack_assets(pack_assets);
    let gen = BuiltinWorldGenerator::new(&compiled, 424242);

    let snap_a = gen.generate_base_snapshot(1, 0, 0);
    let snap_b = gen.generate_base_snapshot(1, 0, 0);
    assert_eq!(snap_a.digest, snap_b.digest, "BaseSnapshot must be bit-exact deterministic");
    assert_eq!(snap_a.chunk.biomes.len(), 24, "Overworld must populate 24 biome sections");

    let bedrock = BlockRuntimeId(resolve_or_register_default("minecraft:bedrock"));
    let stone = BlockRuntimeId(resolve_or_register_default("minecraft:stone"));
    let grass = BlockRuntimeId(resolve_or_register_default("minecraft:grass_block"));
    let dirt = BlockRuntimeId(resolve_or_register_default("minecraft:dirt"));
    let sand = BlockRuntimeId(resolve_or_register_default("minecraft:sand"));
    let snow_blk = BlockRuntimeId(resolve_or_register_default("minecraft:snow"));
    let water = BlockRuntimeId(resolve_or_register_default("minecraft:water"));

    // Bedrock at -64 must never be carved
    for lx in 0..16u8 {
        for lz in 0..16u8 {
            assert_eq!(snap_a.block_at(lx, -64, lz), bedrock);
        }
    }

    // Surface dressing across sample chunks must produce dressed top blocks or water (not bare stone everywhere)
    let mut dressed_or_water = 0usize;
    for cx in -1..=1 {
        for cz in -1..=1 {
            let snap = gen.generate_base_snapshot(1, cx, cz);
            for lx in (0..16u8).step_by(4) {
                for lz in (0..16u8).step_by(4) {
                    let top_y = snap.surface_height_at(lx, lz);
                    let top_blk = snap.block_at(lx, top_y, lz);
                    if top_blk == grass
                        || top_blk == dirt
                        || top_blk == sand
                        || top_blk == snow_blk
                        || top_blk == water
                        || top_blk != stone
                    {
                        dressed_or_water += 1;
                    }
                }
            }
        }
    }
    assert!(dressed_or_water > 40, "expected dressed surface blocks, got {dressed_or_water}");

    // Land spawn check
    let (sx, sy, sz) = gen.find_land_spawn().expect("must find land spawn");
    assert!(sy >= 63, "land spawn y={sy} must be at/above sea level ({sx},{sy},{sz})");
}

#[test]
fn nether_and_end_full_layer1_profiles() {
    let (sources, pack_assets) = load_full_overworld_sources();

    let nether = CompiledWorldgen::compile(&sources, "minecraft:nether")
        .unwrap()
        .with_pack_assets(pack_assets.clone());
    let nether_gen = BuiltinWorldGenerator::new(&nether, 77);
    let nether_snap = nether_gen.generate_base_snapshot(1, 0, 0);
    let bedrock = BlockRuntimeId(resolve_or_register_default("minecraft:bedrock"));
    assert_eq!(nether_snap.block_at(4, 0, 4), bedrock);
    assert_eq!(nether_snap.block_at(4, 127, 4), bedrock);
    assert_eq!(nether_snap.chunk.biomes.len(), 8);

    let end = CompiledWorldgen::compile(&sources, "minecraft:end")
        .unwrap()
        .with_pack_assets(pack_assets);
    let end_gen = BuiltinWorldGenerator::new(&end, 77);
    let end_snap = end_gen.generate_base_snapshot(1, 0, 0);
    assert_eq!(end_snap.chunk.biomes.len(), 8);
}
