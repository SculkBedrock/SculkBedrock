//! 全局 feature ordering 对齐 PumpkinMC `feature_order.rs` 的已知索引断言。

use std::path::PathBuf;

use sc_worldgen::layer3_decoration::{
    BiomeFeatureTable, FeatureOrderTable, OVERWORLD_BIOME_ORDER,
};
use sc_worldgen::schema::vanilla_feature::BiomeFeatures;

fn biome_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40/definitions/worldgen/biome")
}

fn load_table() -> BiomeFeatureTable {
    let mut table = BiomeFeatureTable::new();
    let Ok(entries) = std::fs::read_dir(biome_root()) else {
        panic!("biome dir missing");
    };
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

#[test]
fn overworld_global_feature_indices_match_pumpkinmc() {
    let table = load_table();
    let order = FeatureOrderTable::build(OVERWORLD_BIOME_ORDER, &table);
    assert_eq!(order.step_count(), 11);

    // PumpkinMC feature_order.rs 测试中的权威全局索引（step 9 = vegetal decoration）。
    let step9 = order.step_features(9);
    let dry_desert = step9.iter().position(|f| f == "minecraft:patch_dry_grass_desert");
    let dry_badlands = step9.iter().position(|f| f == "minecraft:patch_dry_grass_badlands");
    let jungle = step9.iter().position(|f| f == "minecraft:trees_jungle");
    eprintln!("step9 indices: dry_desert={dry_desert:?} dry_badlands={dry_badlands:?} jungle={jungle:?} total={}", step9.len());
    assert_eq!(dry_desert, Some(72), "PumpkinMC: patch_dry_grass_desert global index 72");
    assert_eq!(dry_badlands, Some(74), "PumpkinMC: patch_dry_grass_badlands global index 74");
    assert_eq!(jungle, Some(10), "PumpkinMC: trees_jungle global index 10");
}

#[test]
fn biome_selection_preserves_global_indices() {
    let table = load_table();
    let order = FeatureOrderTable::build(OVERWORLD_BIOME_ORDER, &table);
    let savanna_desert = order.select_with_biome_features(
        &table,
        &["minecraft:savanna", "minecraft:desert"],
        9,
    );
    assert!(savanna_desert.windows(2).all(|p| p[0].0 < p[1].0));
    assert!(savanna_desert.iter().any(|(i, f)| *i == 72 && f == "minecraft:patch_dry_grass_desert"));
    assert!(!savanna_desert.iter().any(|(_, f)| f == "minecraft:patch_dry_grass_badlands"));
    let savanna_grass = savanna_desert
        .iter()
        .find(|(_, f)| f == "minecraft:patch_grass_savanna")
        .expect("savanna grass selected");
    assert_eq!(savanna_grass.0, 15, "PumpkinMC: patch_grass_savanna global index 15");
}
