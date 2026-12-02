//! `sc_worldgen` 实服同款进服吞吐基准（默认 `--stage live`：完整版本包资产 + `WorldChunkProvider` +
//! `RegionGenerationCoordinator` + `WorldChunkExecutor` 圆形登录视距螺旋）。
//!
//! 用法示例：
//! `cargo bench -p sc_worldgen --bench worldgen_cps`
//! `cargo bench -p sc_worldgen --bench worldgen_cps -- --stage live --chunks 317 --threads 1,8`
//! `cargo bench -p sc_worldgen --bench worldgen_cps -- --stage base --chunks 317 --threads 1,8`

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sc_packloader::version_control::loader::VersionPackLoader;
use sc_world::chunk::ChunkPosition;
use sc_world::chunk_executor::{ChunkSubmitError, WorldChunkExecutor};
use sc_world::chunk_view::ChunkViewData;
use sc_world::generation::pipeline::RegionGenerationCoordinator;
use sc_world::manager::MinecraftWorldId;
use sc_world::storage::{
    ChunkGenerationRequest, ChunkKey, EmptyWorldStorage, WorldChunkProvider, WorldGenerator,
};
use sc_worldgen::{
    BuiltinWorldGenerator, CompiledPackAssets, CompiledWorldgen, WorldgenPackSources,
    WorldgenSources,
};

fn version_packs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../version_packs")
}

/// 按真实玩家登录 `order_chunks` 的圆形视距与距离平方由近到远生成区块坐标序列。
fn circular_login_coords(target_chunks: usize) -> Vec<(i32, i32)> {
    let mut radius = 1i32;
    loop {
        let mut ring = Vec::new();
        for x in -radius..=radius {
            for z in -radius..=radius {
                if ChunkViewData::is_in_chunk_view_radius(x, z, radius) {
                    ring.push(((x * x + z * z) as u64, x, z));
                }
            }
        }
        if ring.len() >= target_chunks {
            ring.sort_by_key(|&(d, x, z)| (d, x, z));
            return ring
                .into_iter()
                .take(target_chunks)
                .map(|(_, x, z)| (x, z))
                .collect();
        }
        radius += 1;
    }
}

fn load_live_compiled_worldgen() -> Arc<CompiledWorldgen> {
    let versions = VersionPackLoader::new(version_packs_dir()).get_versions();
    let mut selected = versions
        .into_iter()
        .max_by_key(|v| v.manifest.protocol_version)
        .expect("version pack must exist under version_packs/");
    let bundle = selected.take_worldgen();
    let to_btree = |m: std::collections::HashMap<String, Vec<u8>>| -> BTreeMap<String, Vec<u8>> {
        m.into_iter().collect()
    };
    let sources = WorldgenSources {
        density_functions: to_btree(bundle.density_functions),
        noises: to_btree(bundle.noises),
        noise_settings: to_btree(bundle.noise_settings),
        material_rules: to_btree(bundle.material_rules),
        surface_rules: to_btree(bundle.surface_rules),
        biome_parameters: to_btree(bundle.biome_parameters),
    };
    let pack_sources = WorldgenPackSources {
        biome_ids_json: bundle.biome_ids_json,
        biomes: to_btree(bundle.biomes),
        feature_rules: to_btree(bundle.feature_rules),
        features: to_btree(bundle.features),
        worldgen_biomes: to_btree(bundle.worldgen_biomes),
        configured_features: to_btree(bundle.configured_features),
        placed_features: to_btree(bundle.placed_features),
        block_tags: to_btree(bundle.worldgen_block_tags),
        block_state_providers: to_btree(bundle.worldgen_block_state_providers),
        worldgen_structures: to_btree(bundle.worldgen_structures),
        worldgen_structure_sets: to_btree(bundle.worldgen_structure_sets),
        worldgen_template_pools: to_btree(bundle.worldgen_template_pools),
        worldgen_processors: to_btree(bundle.worldgen_processors),
        structure_templates: to_btree(bundle.structures),
    };
    let pack_assets = Arc::new(CompiledPackAssets::compile(&pack_sources));
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld")
        .expect("compile overworld worldgen")
        .with_pack_assets(pack_assets);
    Arc::new(compiled)
}

fn percentile_ms(sorted_ms: &[f64], p: f64) -> f64 {
    if sorted_ms.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_ms.len() - 1) as f64 * p).round() as usize;
    sorted_ms[idx.min(sorted_ms.len() - 1)]
}

fn main() {
    // 默认 317 块 = 默认视距 radius=10 的完整圆形登录视野；默认走实服同款 live 流水线。
    let mut chunks = 317usize;
    let default_workers = WorldChunkExecutor::default_max_workers();
    let mut threads_list = if default_workers > 1 {
        vec![1usize, default_workers]
    } else {
        vec![1usize]
    };
    let mut stage = "live".to_string();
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

    let compiled = load_live_compiled_worldgen();
    let coords = circular_login_coords(chunks);

    for &threads in &threads_list {
        let generator = Arc::new(BuiltinWorldGenerator::new(&compiled, seed));

        if stage == "live" {
            let descriptor = generator.descriptor().clone();
            let mut provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
            if coords.len() > 1024 {
                let cap = coords.len() + 64;
                provider = provider
                    .with_cache_limit(cap)
                    .with_cache_memory_limit(cap * 512 * 1024);
            }
            let provider = provider
                .with_generator_and_descriptor(generator.clone(), descriptor, 0)
                .expect("attach three-layer generator");
            let executor = WorldChunkExecutor::with_limits(threads, threads)
                .expect("create WorldChunkExecutor");
            let world_id = MinecraftWorldId::random();

            let start = Instant::now();
            let mut receivers = Vec::with_capacity(coords.len());
            for &(cx, cz) in &coords {
                let key = ChunkKey::new(0, ChunkPosition::new(cx, cz));
                let submitted_at = Instant::now();
                loop {
                    match executor.try_submit(world_id.clone(), provider.clone(), key, -64, 319) {
                        Ok(rx) => {
                            receivers.push((submitted_at, rx));
                            break;
                        }
                        Err(ChunkSubmitError::Busy { .. }) => {
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(err) => panic!("live bench submit failed: {err}"),
                    }
                }
            }

            let mut latencies_ms = Vec::with_capacity(receivers.len());
            let mut produced = 0usize;
            for (submitted_at, rx) in receivers {
                let outcome = rx.blocking_recv().expect("chunk executor receipt");
                let column = outcome
                    .as_ref()
                    .as_ref()
                    .expect("live chunk generation succeeded")
                    .as_ref()
                    .expect("chunk column produced");
                let _ = column.generation();
                latencies_ms.push(submitted_at.elapsed().as_secs_f64() * 1000.0);
                produced += 1;
            }
            let elapsed = start.elapsed().as_secs_f64().max(1e-9);
            executor.shutdown();

            latencies_ms.sort_by(|a, b| a.total_cmp(b));
            let p50 = percentile_ms(&latencies_ms, 0.50);
            let p95 = percentile_ms(&latencies_ms, 0.95);
            let max = latencies_ms.last().copied().unwrap_or(0.0);
            println!(
                "[worldgen_cps] stage=live threads={threads} chunks={produced} elapsed={elapsed:.3}s cps={:.1} p50={p50:.2}ms p95={p95:.2}ms max={max:.2}ms",
                produced as f64 / elapsed
            );
            continue;
        }

        let coordinator = if stage == "region" {
            let driver = generator.three_layer_driver().expect("three layer driver");
            Some(Arc::new(RegionGenerationCoordinator::new(driver, None)))
        } else {
            None
        };
        let coords_arc = Arc::new(coords.clone());
        let start = Instant::now();
        let per_thread = (coords.len() + threads - 1) / threads;
        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let gen_ref = Arc::clone(&generator);
            let coord_ref = coordinator.clone();
            let coords_ref = Arc::clone(&coords_arc);
            let mode = stage.clone();
            handles.push(thread::spawn(move || {
                let start_idx = t * per_thread;
                let end_idx = ((t + 1) * per_thread).min(coords_ref.len());
                let mut produced = 0usize;
                for &(cx, cz) in &coords_ref[start_idx..end_idx] {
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
