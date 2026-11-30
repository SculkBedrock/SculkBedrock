//! 集成测试：Java Datapack Schema 第一公民接口 & Vanilla-1.26.40 版本包全量编译验证。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sc_worldgen::{
    BuiltinWorldGenerator, CompiledPackAssets, CompiledWorldgen, WorldgenPackSources,
    WorldgenSchemaMode, WorldgenSources,
};

fn pack_root() -> PathBuf {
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

#[test]
fn vanilla_pack_compiles_all_seven_noise_settings_and_biome_params() {
    let defs = pack_root();
    let wg = defs.join("worldgen");
    let sources = WorldgenSources {
        density_functions: load_json_tree(&wg.join("density_function")),
        noises: load_json_tree(&wg.join("noise")),
        noise_settings: load_json_tree(&wg.join("noise_settings")),
        material_rules: load_json_tree(&wg.join("material_rule")),
        surface_rules: load_json_tree(&wg.join("surface_rule")),
        biome_parameters: load_json_tree(&wg.join("multi_noise_biome_source_parameter_list")),
    };
    let pack_sources = WorldgenPackSources {
        biome_ids_json: std::fs::read(defs.join("biome_ids.json")).ok(),
        ..Default::default()
    };
    let pack_assets = std::sync::Arc::new(CompiledPackAssets::compile(&pack_sources));
    assert!(pack_assets.biome_ids.len() >= 80);
    assert_eq!(pack_assets.biome_ids.resolve_id("minecraft:badlands"), 37);
    assert_eq!(pack_assets.biome_ids.resolve_id("minecraft:pale_garden"), 193);

    for root in [
        "minecraft:overworld",
        "minecraft:amplified",
        "minecraft:caves",
        "minecraft:end",
        "minecraft:floating_islands",
        "minecraft:large_biomes",
        "minecraft:nether",
    ] {
        let compiled = CompiledWorldgen::compile(&sources, root)
            .unwrap_or_else(|e| panic!("failed to compile `{root}`: {e}"))
            .with_pack_assets(pack_assets.clone());
        assert!(compiled.plan().node_count() > 0);
        let gen = BuiltinWorldGenerator::new(&compiled, 42);
        assert!(gen.find_land_spawn().is_some());
    }

    let overworld = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let ow_biomes = overworld
        .settings()
        .overworld_biomes
        .as_ref()
        .expect("overworld multi_noise JSON loaded from pack");
    assert_eq!(ow_biomes.biomes.len(), 7594);

    let nether_biomes = overworld
        .settings()
        .nether_biomes
        .as_ref()
        .expect("nether multi_noise JSON loaded from pack");
    assert_eq!(nether_biomes.biomes.len(), 5);
}

#[test]
fn strict_java_datapack_schema_compiles_without_legacy_aliases() {
    let mut sources = WorldgenSources::default();
    sources.noises.insert(
        "minecraft/test_noise".to_string(),
        br#"{"firstOctave":-4,"amplitudes":[1.0,0.5]}"#.to_vec(),
    );
    sources.density_functions.insert(
        "minecraft/java_shaped".to_string(),
        br#"{
          "type": "minecraft:flat_cache",
          "argument": {
            "type": "minecraft:add",
            "argument1": {
              "type": "minecraft:y_clamped_gradient",
              "from_y": -64,
              "to_y": 320,
              "from_value": 1.0,
              "to_value": -1.0
            },
            "argument2": {
              "type": "minecraft:noise",
              "noise": "minecraft:test_noise",
              "xz_scale": 0.25,
              "y_scale": 0.5
            }
          }
        }"#
        .to_vec(),
    );
    sources.noise_settings.insert(
        "minecraft/overworld".to_string(),
        br#"{
          "sea_level": 63,
          "disable_mob_generation": false,
          "aquifers_enabled": true,
          "ore_veins_enabled": true,
          "legacy_random_source": false,
          "default_block": {"Name": "minecraft:stone"},
          "default_fluid": {"Name": "minecraft:water"},
          "noise": {
            "min_y": -64,
            "height": 384,
            "size_horizontal": 1,
            "size_vertical": 2
          },
          "noise_router": {
            "barrier": 0.0,
            "fluid_level_floodedness": 0.0,
            "fluid_level_spread": 0.0,
            "lava": 0.0,
            "temperature": 0.0,
            "vegetation": 0.0,
            "continents": 0.0,
            "erosion": 0.0,
            "depth": 0.0,
            "ridges": 0.0,
            "initial_density_without_jaggedness": 0.0,
            "final_density": {
              "type": "minecraft:interpolated",
              "argument": "minecraft:java_shaped"
            },
            "vein_toggle": 0.0,
            "vein_ridged": 0.0,
            "vein_gap": 0.0
          },
          "surface_rule": {
            "type": "minecraft:block",
            "result_state": {"Name": "minecraft:grass_block"}
          }
        }"#
        .to_vec(),
    );

    let compiled = CompiledWorldgen::compile_with_mode(
        &sources,
        "minecraft:overworld",
        WorldgenSchemaMode::StrictJavaDatapack,
    )
    .expect("strict Java datapack JSON must compile");
    assert_eq!(compiled.settings().dimension.cell_size_xz, 4);
    assert_eq!(compiled.settings().dimension.cell_size_y, 8);
    assert!(compiled.settings().surface_rule.is_some());

    // Confirm legacy `left`/`right` is rejected when StrictJavaDatapack is enforced
    let mut bad = sources.clone();
    bad.density_functions.insert(
        "minecraft/java_shaped".to_string(),
        br#"{"type":"minecraft:add","left":1.0,"right":2.0}"#.to_vec(),
    );
    assert!(CompiledWorldgen::compile_with_mode(
        &bad,
        "minecraft:overworld",
        WorldgenSchemaMode::StrictJavaDatapack,
    )
    .is_err());
}
