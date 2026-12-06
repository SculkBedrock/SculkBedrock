//! 集成测试：Java Datapack Schema 第一公民接口 & 多维度 NoiseSettings 编译验证。

mod common;

use sc_worldgen::{
    BuiltinWorldGenerator, CompiledPackAssets, CompiledWorldgen, WorldgenSchemaMode,
    WorldgenSources,
};

#[test]
fn vanilla_pack_compiles_all_seven_noise_settings_and_biome_params() {
    let mut sources = common::synthetic_worldgen_sources();
    let ow_bytes = sources.noise_settings["minecraft/overworld"].clone();
    for extra in [
        "minecraft/amplified",
        "minecraft/caves",
        "minecraft/floating_islands",
        "minecraft/large_biomes",
    ] {
        sources.noise_settings.insert(extra.to_string(), ow_bytes.clone());
    }
    let pack_sources = common::synthetic_pack_sources();
    let pack_assets = std::sync::Arc::new(CompiledPackAssets::compile(&pack_sources));
    assert!(pack_assets.biome_ids.len() >= 15);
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
        .expect("overworld multi_noise JSON loaded");
    assert!(ow_biomes.biomes.len() >= 10);

    let nether_biomes = overworld
        .settings()
        .nether_biomes
        .as_ref()
        .expect("nether multi_noise JSON loaded");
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
