//! `sc_worldgen` 吞吐基准（Phase 0 骨架 -> Phase 2/4 完整对比 Base vs Full 3-Layer CPS）。
//!
//! cargo bench -p sc_worldgen --bench worldgen_cps -- --threads 1,4 --chunks 64 --stage base

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use sc_world::chunk::ChunkPosition;
use sc_world::generation::pipeline::RegionGenerationCoordinator;
use sc_world::storage::{ChunkGenerationRequest, ChunkKey, WorldGenerator};
use sc_worldgen::{
    BuiltinWorldGenerator, CompiledPackAssets, CompiledWorldgen, WorldgenPackSources,
    WorldgenSources,
};

fn default_pack_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../version_packs/[SC原版版本包] Vanilla-1.26.40")
}

fn load_json_dir(dir: &Path) -> BTreeMap<String, Vec<u8>> {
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

fn main() {
    let mut chunks = 64usize;
    let mut threads_list = vec![1usize, 4usize];
    let mut stage = "base".to_string();
    let mut seed = 42i64;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--chunks" if i + 1 < args.len() => {
                chunks = args[i + 1].parse().unwrap_or(chunks);
                i += 2;
            }
            "--threads" if i + 1 < args.len() => {
                threads_list = args[i + 1]
                    .split(',')
                    .filter_map(|s| s.parse::<usize>().ok())
                    .filter(|&n| n > 0)
                    .collect();
                i += 2;
            }
            "--stage" if i + 1 < args.len() => {
                stage = args[i + 1].clone();
                i += 2;
            }
            "--seed" if i + 1 < args.len() => {
                seed = args[i + 1].parse().unwrap_or(seed);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let defs_root = default_pack_dir().join("definitions");
    let wg_root = defs_root.join("worldgen");
    let sources = WorldgenSources {
        density_functions: load_json_dir(&wg_root.join("density_function")),
        noises: load_json_dir(&wg_root.join("noise")),
        noise_settings: load_json_dir(&wg_root.join("noise_settings")),
        material_rules: load_json_dir(&wg_root.join("material_rule")),
        surface_rules: load_json_dir(&wg_root.join("surface_rule")),
        biome_parameters: load_json_dir(&wg_root.join("multi_noise_biome_source_parameter_list")),
    };
    let mut compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .expect("compile overworld worldgen");
    if stage != "base" {
        let pack = WorldgenPackSources {
            biome_ids_json: std::fs::read(defs_root.join("biome_ids.json")).ok(),
            configured_features: load_json_dir(&wg_root.join("configured_feature")),
            placed_features: load_json_dir(&wg_root.join("placed_feature")),
            worldgen_biomes: load_json_dir(&wg_root.join("biome")),
            block_tags: load_json_dir(&wg_root.join("block_tags")),
            block_state_providers: load_json_dir(&wg_root.join("block_state_provider")),
            worldgen_structure_sets: load_json_dir(&wg_root.join("structure_set")),
            ..Default::default()
        };
        compiled = compiled.with_pack_assets(Arc::new(CompiledPackAssets::compile(&pack)));
    }

    for &threads in &threads_list {
        let generator = Arc::new(BuiltinWorldGenerator::new(&compiled, seed));
        let coordinator = if stage == "region" {
            let driver = generator.three_layer_driver().expect("three layer driver");
            Some(Arc::new(RegionGenerationCoordinator::new(driver, None)))
        } else {
            None
        };
        let start = Instant::now();
        let per_thread = (chunks + threads - 1) / threads;
        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let gen_ref = Arc::clone(&generator);
            let coord_ref = coordinator.clone();
            let mode = stage.clone();
            handles.push(thread::spawn(move || {
                let start_idx = t * per_thread;
                let end_idx = ((t + 1) * per_thread).min(chunks);
                let mut produced = 0usize;
                for idx in start_idx..end_idx {
                    let cx = (idx % 8) as i32;
                    let cz = (idx / 8) as i32;
                    if mode == "base" {
                        let _ = gen_ref.generate_base_chunk(cx, cz);
                    } else if let Some(coord) = &coord_ref {
                        let _ = coord
                            .generate_column(ChunkKey::new(0, ChunkPosition::new(cx, cz)), -64, 319)
                            .expect("region generate");
                    } else {
                        let _ = gen_ref.generate_chunk(ChunkGenerationRequest {
                            key: ChunkKey::new(0, ChunkPosition::new(cx, cz)),
                            min_y: -64,
                            max_y: 319,
                        });
                    }
                    produced += 1;
                }
                produced
            }));
        }
        let mut total = 0usize;
        for h in handles {
            total += h.join().unwrap_or(0);
        }
        let elapsed = start.elapsed().as_secs_f64().max(1e-9);
        println!(
            "[worldgen_cps] stage={stage} threads={threads} chunks={total} elapsed={elapsed:.3}s cps={:.1}",
            total as f64 / elapsed
        );
    }
}
