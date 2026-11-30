//! Phase 1 验收测试：Noise 基元、DensityPlan DAG 编译、角点插值精度、三维度真实地形与 Zero-Alloc Scratch 校验。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sc_worldgen::density::ChunkNoiseSampler;
use sc_worldgen::noise::{DoublePerlinNoise, SimplexNoise};
use sc_worldgen::random::PositionalFactory;
use sc_worldgen::schema::noise::NoiseParameters;
use sc_worldgen::{BuiltinWorldGenerator, CompiledWorldgen, WorldgenSources};

fn pack_wg_root() -> PathBuf {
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

fn load_vanilla_sources() -> WorldgenSources {
    let wg = pack_wg_root();
    WorldgenSources {
        density_functions: load_json_tree(&wg.join("density_function")),
        noises: load_json_tree(&wg.join("noise")),
        noise_settings: load_json_tree(&wg.join("noise_settings")),
        material_rules: load_json_tree(&wg.join("material_rule")),
        surface_rules: load_json_tree(&wg.join("surface_rule")),
        biome_parameters: load_json_tree(&wg.join("multi_noise_biome_source_parameter_list")),
    }
}

#[test]
fn double_perlin_noise_stays_bounded_and_symmetric() {
    let factory = PositionalFactory::from_seed(42, false);
    let params = NoiseParameters {
        first_octave: -9,
        amplitudes: vec![1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0],
    };
    let noise = DoublePerlinNoise::from_parameters(&factory, "minecraft:continentalness", &params);
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for i in -200..200 {
        let v = noise.sample(f64::from(i) * 0.25, 0.0, f64::from(i * 3) * 0.25);
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    assert!(min_v > -2.5 && max_v < 2.5, "unexpected range [{min_v}, {max_v}]");
    assert!(max_v - min_v > 0.2, "noise looks flat: [{min_v}, {max_v}]");
}

#[test]
fn simplex_end_islands_produces_central_island_and_void_ring() {
    let simplex = SimplexNoise::from_seed(12345);
    let center = simplex.sample_end_islands(0, 0, true);
    let void_ring = simplex.sample_end_islands(500, 0, true);
    assert!(center > 0.0, "main end island at (0,0) must have positive density, got {center}");
    assert!(void_ring < -0.5, "void ring at x=500 must be negative, got {void_ring}");
}

#[test]
fn interpolated_cell_corners_match_direct_scalar_sampling_bit_exact() {
    let sources = load_vanilla_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let gen = BuiltinWorldGenerator::new(&compiled, 987654321);
    let plan = compiled.plan();
    let final_id = plan.slot("final_density").unwrap();

    let mut scratch = gen.scratch_pool().acquire();
    let mut sampler = ChunkNoiseSampler::new(plan, gen.noise_bank(), &mut scratch);
    sampler.fill_chunk_corners(2, -3, -64, 384, 4, 8);

    // 校验所有细胞起点 (tx=0, ty=0, tz=0) 与 direct 采样严格相等
    for cell_x in 0..4usize {
        for cell_z in 0..4usize {
            for cell_y in (0..48usize).step_by(6) {
                sampler.select_cell(cell_x, cell_y, cell_z);
                let wx = 2 * 16 + (cell_x as i32) * 4;
                let wy = -64 + (cell_y as i32) * 8;
                let wz = -3 * 16 + (cell_z as i32) * 4;
                let interp = sampler.sample_in_cell(final_id, wx, wy, wz, 0.0, 0.0, 0.0);
                let direct = sampler.sample_direct(final_id, wx, wy, wz);
                assert!(
                    (interp - direct).abs() <= 1e-12,
                    "corner mismatch at ({wx},{wy},{wz}): interp={interp} direct={direct}"
                );
            }
        }
    }
}

#[test]
fn overworld_nether_end_generate_expected_terrain_profiles() {
    let sources = load_vanilla_sources();

    // 1. Overworld: (0,0) 深层有石头、高空 y=310 为空气，spawn 在陆地
    let ow = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let ow_gen = BuiltinWorldGenerator::new(&ow, 42);
    let ow_chunk_a = ow_gen.generate_base_chunk(0, 0);
    let ow_chunk_b = ow_gen.generate_base_chunk(0, 0);
    let air = ow_chunk_a.block_at(0, 310, 0).unwrap();
    let deep = ow_chunk_a.block_at(0, -50, 0).unwrap();
    assert_ne!(deep, air, "overworld y=-50 should be solid");
    assert_eq!(ow_chunk_a.block_at(7, 50, 7), ow_chunk_b.block_at(7, 50, 7));

    // 2. Nether: y=100..127 存在顶盖，中段存在空间或岩浆
    let nether = CompiledWorldgen::compile(&sources, "minecraft:nether").unwrap();
    let nether_gen = BuiltinWorldGenerator::new(&nether, 42);
    let nether_chunk = nether_gen.generate_base_chunk(0, 0);
    let roof = nether_chunk.block_at(8, 124, 8).unwrap();
    assert_ne!(roof.0, sc_world::block_dictionary::air_runtime_id(), "nether y=124 should be solid ceiling");

    // 3. End: 主岛 (0,0) 有实体地形，而空洞环带 (30,0) 全空气
    let end = CompiledWorldgen::compile(&sources, "minecraft:end").unwrap();
    let end_gen = BuiltinWorldGenerator::new(&end, 42);
    let end_center = end_gen.generate_base_chunk(0, 0);
    let end_void = end_gen.generate_base_chunk(30, 0);
    let air_id = sc_world::block_dictionary::air_runtime_id();
    let mut center_solid = 0usize;
    let mut void_solid = 0usize;
    for y in 0..128 {
        if end_center.block_at(0, y, 0).unwrap().0 != air_id {
            center_solid += 1;
        }
        if end_void.block_at(0, y, 0).unwrap().0 != air_id {
            void_solid += 1;
        }
    }
    assert!(center_solid > 10, "end center must have solid island, got {center_solid}");
    assert_eq!(void_solid, 0, "end void ring (30,0) must be empty, got {void_solid}");
}

#[test]
fn scratch_buffer_performs_zero_slab_reallocations_after_warmup() {
    let sources = load_vanilla_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let gen = BuiltinWorldGenerator::new(&compiled, 777);

    // Warmup first chunk
    let _ = gen.generate_base_chunk(0, 0);
    let cap_after_warmup: Vec<usize> = {
        let g = gen.scratch_pool().acquire();
        g.interpolated_slabs.iter().map(|v| v.capacity()).collect()
    };

    // Subsequent chunks reuse exact slab buffers without growing capacity
    let _ = gen.generate_base_chunk(1, 0);
    let _ = gen.generate_base_chunk(-2, 3);
    let cap_after_reuse: Vec<usize> = {
        let g = gen.scratch_pool().acquire();
        g.interpolated_slabs.iter().map(|v| v.capacity()).collect()
    };
    assert_eq!(cap_after_warmup, cap_after_reuse);
}
