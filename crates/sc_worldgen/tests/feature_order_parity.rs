//! 全局 feature ordering 对齐校验（自建测试表默认运行；完整原版包 PumpkinMC 索引对拍通过 `--ignored` 运行）。

mod common;

use sc_worldgen::layer3_decoration::{
    BiomeFeatureTable, FeatureOrderTable, OVERWORLD_BIOME_ORDER,
};
use sc_worldgen::schema::vanilla_feature::BiomeFeatures;

fn load_external_table() -> BiomeFeatureTable {
    let pack_root = common::resolve_external_pack_root().expect(
        "external version pack not found; set SCULK_VERSION_PACK_DIR or place a pack under version_packs/",
    );
    let biome_dir = pack_root.join("definitions/worldgen/biome");
    let mut table = BiomeFeatureTable::new();
    let entries = std::fs::read_dir(&biome_dir)
        .unwrap_or_else(|e| panic!("biome dir {} missing: {e}", biome_dir.display()));
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "json") {
            let bytes = std::fs::read(&p).unwrap();
            let b: BiomeFeatures = serde_json::from_slice(&bytes).unwrap();
            let name = format!("minecraft:{}", p.file_stem().unwrap().to_string_lossy());
            table.insert(name, b.features);
        }
    }
    table
}

fn build_synthetic_table() -> BiomeFeatureTable {
    let mut table = BiomeFeatureTable::new();
    let make_steps = |step9: &[&str]| -> Vec<Vec<String>> {
        let mut steps = vec![Vec::new(); 11];
        steps[9] = step9.iter().map(|s| (*s).to_string()).collect();
        steps
    };
    table.insert(
        "minecraft:plains".to_string(),
        make_steps(&["minecraft:trees_plains", "minecraft:patch_grass_plain"]),
    );
    table.insert(
        "minecraft:savanna".to_string(),
        make_steps(&["minecraft:patch_grass_savanna", "minecraft:trees_savanna"]),
    );
    table.insert(
        "minecraft:desert".to_string(),
        make_steps(&["minecraft:patch_dry_grass_desert", "minecraft:patch_cactus_desert"]),
    );
    table.insert(
        "minecraft:badlands".to_string(),
        make_steps(&["minecraft:patch_dry_grass_badlands"]),
    );
    table
}

#[test]
#[ignore = "requires external Vanilla worldgen pack; set SCULK_VERSION_PACK_DIR or place pack in version_packs/"]
fn overworld_global_feature_indices_match_pumpkinmc() {
    let table = load_external_table();
    let order = FeatureOrderTable::build(OVERWORLD_BIOME_ORDER, &table);
    assert_eq!(order.step_count(), 11);

    // PumpkinMC feature_order.rs 测试中的权威全局索引（step 9 = vegetal decoration）。
    let step9 = order.step_features(9);
    let dry_desert = step9.iter().position(|f| f == "minecraft:patch_dry_grass_desert");
    let dry_badlands = step9.iter().position(|f| f == "minecraft:patch_dry_grass_badlands");
    let jungle = step9.iter().position(|f| f == "minecraft:trees_jungle");
    assert_eq!(dry_desert, Some(72), "PumpkinMC: patch_dry_grass_desert global index 72");
    assert_eq!(dry_badlands, Some(74), "PumpkinMC: patch_dry_grass_badlands global index 74");
    assert_eq!(jungle, Some(10), "PumpkinMC: trees_jungle global index 10");
}

#[test]
fn biome_selection_preserves_global_indices() {
    let table = build_synthetic_table();
    let order = FeatureOrderTable::build(OVERWORLD_BIOME_ORDER, &table);
    assert_eq!(order.step_count(), 11);
    let savanna_desert = order.select_with_biome_features(
        &table,
        &["minecraft:savanna", "minecraft:desert"],
        9,
    );
    assert!(savanna_desert.windows(2).all(|p| p[0].0 < p[1].0));
    assert!(savanna_desert
        .iter()
        .any(|(_, f)| f == "minecraft:patch_dry_grass_desert"));
    assert!(!savanna_desert
        .iter()
        .any(|(_, f)| f == "minecraft:patch_dry_grass_badlands"));
    assert!(savanna_desert
        .iter()
        .any(|(_, f)| f == "minecraft:patch_grass_savanna"));
}
