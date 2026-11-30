//! 对齐 PumpkinMC 的黄金测试（对照 Pumpkin `density_function/test.rs` 与 `parity_fingerprint_test.rs`）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use md5::{Digest as _, Md5};
use sc_worldgen::biome::ChunkBiomeCache;
use sc_worldgen::density::ChunkNoiseSampler;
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

fn assert_close(label: &str, actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() <= expected.abs().max(1.0) * 1e-5,
        "{label}: actual={actual} != expected={expected}"
    );
}

#[test]
fn overworld_seed_0_matches_pumpkin_density_router_values() {
    let sources = load_vanilla_sources();
    let compiled = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let gen = BuiltinWorldGenerator::new(&compiled, 0);
    let plan = compiled.plan();
    let mut scratch = gen.scratch_pool().acquire();
    let mut sampler = ChunkNoiseSampler::new(plan, gen.noise_bank(), &mut scratch);

    let checks = [
        ("barrier", -0.54002273f32),
        ("fluid_level_floodedness", -0.4709572f32),
        ("fluid_level_spread", -0.05726914f32),
        ("lava", -0.16423604f32),
        ("temperature", 0.11823799f32),
        ("vegetation", -0.0013601681f32),
        ("continents", -0.008171953f32),
        ("erosion", -0.10391074f32),
        ("depth", 0.4118821f32),
        ("ridges", 0.011110324f32),
        ("aquifer_surface_level", 40.0f32),
        ("final_density", 0.15719144f32),
    ];

    for (slot, expected) in checks {
        let id = plan
            .slot(slot)
            .unwrap_or_else(|| panic!("missing router slot `{slot}`"));
        let actual = sampler.sample_direct_f32(id, 0, 0, 0);
        assert_close(slot, actual, expected);
    }
}

fn compute_biome_md5(
    gen: &BuiltinWorldGenerator,
    compiled: &CompiledWorldgen,
    cx: i32,
    cz: i32,
    min_section_y: i32,
    max_section_y: i32,
) -> String {
    let source = compiled.build_biome_source();
    let dim = &compiled.settings().dimension;
    let mut scratch = gen.scratch_pool().acquire();
    let cache = ChunkBiomeCache::generate(
        &source,
        13579,
        compiled.plan(),
        gen.noise_bank(),
        &mut scratch,
        cx,
        cz,
        dim.min_y,
        dim.height,
    );
    let names = source.biome_name_list();
    let mut ctx = Md5::new();
    for section_y in min_section_y..=max_section_y {
        ctx.update([section_y as u8]);
        for y in 0..4i32 {
            for z in 0..4i32 {
                for x in 0..4i32 {
                    let rb = cache.quart_at((cx << 2) + x, section_y * 4 + y, (cz << 2) + z);
                    let raw = &names[rb.dense_idx as usize];
                    let stripped = raw.strip_prefix("minecraft:").unwrap_or(raw);
                    ctx.update(stripped.as_bytes());
                }
            }
        }
    }
    format!("{:x}", ctx.finalize())
}

#[test]
fn overworld_nether_end_biomes_match_pumpkin_hashes() {
    let sources = load_vanilla_sources();

    let ow = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let ow_gen = BuiltinWorldGenerator::new(&ow, 13579);
    let ow_src = ow.build_biome_source();
    {
        let mut scratch = ow_gen.scratch_pool().acquire();
        let mut sampler = ChunkNoiseSampler::new(ow.plan(), ow_gen.noise_bank(), &mut scratch);
        let mut hint = None;
        let rb = ow_src.sample_quart(&mut sampler, -24, 1, 8, &mut hint);
        assert_eq!(ow_src.biome_name_list()[rb.dense_idx as usize], "minecraft:desert");
    }

    let mut ow_pass = 0usize;
    for (cx, cz, expected) in [
        (-118477, -264553, "c4ce9b09e01bf3eda6176cb2cee2144a"),
        (398667, -152315, "6b957a7c40501b83c6e881ef1c66b3b3"),
        (214438, -250017, "36aee14efc65ce76c4ba8c261cdae470"),
        (-98903, -427904, "fd7c57fa0215edc63119a2a05bbae39e"),
        (207804, 55807, "82bdf9432e5408e5b7b3c0d2ff9e80d6"),
        (-310213, 93662, "7b7ecd6186c810e102558c2ccab11f5e"),
        (383199, -50576, "053b6cdcef241ef6dc1c875552c6cb63"),
        (-38124, -27731, "53ad18f2935c8281e4abdefc6bd759d1"),
        (308376, -174168, "640ba836c22d72f4ccd2244d9a2bd2d1"),
        (218385, -28193, "ec49279b7b032516bf78e9190aca6598"),
    ] {
        let actual = compute_biome_md5(&ow_gen, &ow, cx, cz, -4, 19);
        if actual == expected {
            ow_pass += 1;
        } else {
            eprintln!("OW mismatch at ({cx}, {cz}): actual={actual} expected={expected}");
        }
    }
    eprintln!("OW pass: {ow_pass}/10");
    // Compare multi_noise_sample_no_blend_no_beard_0_0_0 (seed 0) and inspect RTree leaf ties
    {
        let ow0 = BuiltinWorldGenerator::new(&ow, 0);
        let mut s0 = ow0.scratch_pool().acquire();
        let mut smp0 = ChunkNoiseSampler::new(ow.plan(), ow0.noise_bank(), &mut s0);
        let nodes0 = sc_worldgen::biome::source::ClimateRouterNodes::from_plan(ow.plan());
        let expected_pts = [
            (0, -64, 0, [1182i64, -13, -81, -1039, 9118, 111]),
            (0, -64, 1, [1203, -59, -189, -1048, 9374, 326]),
            (0, -64, 2, [1216, -86, -257, -1053, 9476, 431]),
            (0, -64, 3, [1231, -118, -351, -1060, 9553, 520]),
            (0, -64, 4, [1242, -152, -460, -1067, 9726, 772]),
            (0, -64, 5, [1252, -191, -538, -1072, 9881, 1145]),
            (0, -64, 6, [1260, -220, -533, -1077, 9924, 1335]),
        ];
        for (qx, qy, qz, exp) in expected_pts {
            let (bx, by, bz) = (qx << 2, qy << 2, qz << 2);
            let mut q = |n: Option<_>| (n.map(|id| smp0.sample_direct_f32(id, bx, by, bz)).unwrap_or(0.0) * 10000.0) as i64;
            let got = [
                q(nodes0.temperature),
                q(nodes0.humidity),
                q(nodes0.continents),
                q(nodes0.erosion),
                q(nodes0.depth),
                q(nodes0.ridges),
            ];
            assert_eq!(got, exp, "multi_noise_sample mismatch at ({qx},{qy},{qz})");
        }
    }

    let nether = CompiledWorldgen::compile(&sources, "minecraft:nether").unwrap();
    let nether_gen = BuiltinWorldGenerator::new(&nether, 13579);
    for (cx, cz, expected) in [
        (-118477, -264553, "e9c2875437af848d9ede0d2c58f0c18f"),
        (398667, -152315, "baea92cc56b4a37775ee2956315b00c0"),
    ] {
        let actual = compute_biome_md5(&nether_gen, &nether, cx, cz, 0, 15);
        assert_eq!(actual, expected, "Nether biome MD5 mismatch at ({cx}, {cz})");
    }

    let end = CompiledWorldgen::compile(&sources, "minecraft:end").unwrap();
    let end_gen = BuiltinWorldGenerator::new(&end, 13579);
    for (cx, cz, expected) in [
        (-118477, -264553, "1f677a3e65d0ba99c779ab4baab844cb"),
        (398667, -152315, "6a34404721cf29bad27b7b63b3415668"),
    ] {
        let actual = compute_biome_md5(&end_gen, &end, cx, cz, 0, 15);
        assert_eq!(actual, expected, "End biome MD5 mismatch at ({cx}, {cz})");
    }
    assert_eq!(ow_pass, 10);
}

#[test]
fn sample_volume_matches_direct_sampling_on_corners_and_cells() {
    let sources = load_vanilla_sources();
    for dim_id in ["minecraft:overworld", "minecraft:nether", "minecraft:end"] {
        let compiled = CompiledWorldgen::compile(&sources, dim_id).unwrap();
        let gen = BuiltinWorldGenerator::new(&compiled, 0);
        let plan = compiled.plan();
        let dim = &compiled.settings().dimension;
        let final_id = plan.slot("final_density").unwrap();
        let vol = sc_worldgen::density::DensityVolume::with_block_step(
            16,
            dim.height as usize,
            16,
            8 * 16,
            dim.min_y,
            8 * 16,
        );
        let mut s1 = gen.scratch_pool().acquire();
        let mut buf = vec![0.0f32; vol.size()];
        let mut smp1 = ChunkNoiseSampler::new(plan, gen.noise_bank(), &mut s1);
        smp1.sample_volume(final_id, &mut buf, &vol, dim.cell_size_xz, dim.cell_size_y);

        let mut s2 = gen.scratch_pool().acquire();
        let mut smp2 = ChunkNoiseSampler::new(plan, gen.noise_bank(), &mut s2);
        smp2.fill_chunk_corners(8, 8, dim.min_y, dim.height, dim.cell_size_xz, dim.cell_size_y);

        let cw = dim.cell_size_xz.max(1);
        let ch = dim.cell_size_y.max(1);
        for cz in 0..(16 / cw as usize) {
            for cx in 0..(16 / cw as usize) {
                for cy in 0..(dim.height as usize / ch as usize) {
                    smp2.select_cell(cx, cy, cz);
                    for dy in 0..ch {
                        let wy = dim.min_y + cy as i32 * ch + dy;
                        let ty = f64::from(dy) / f64::from(ch);
                        for dx in 0..cw {
                            let lx = cx as i32 * cw + dx;
                            let tx = f64::from(dx) / f64::from(cw);
                            for dz in 0..cw {
                                let lz = cz as i32 * cw + dz;
                                let tz = f64::from(dz) / f64::from(cw);
                                let direct = smp2.sample_in_cell(
                                    final_id,
                                    8 * 16 + lx,
                                    wy,
                                    8 * 16 + lz,
                                    tx,
                                    ty,
                                    tz,
                                ) as f32;
                                let batched = buf[vol.index_unchecked(
                                    lx as usize,
                                    (wy - dim.min_y) as usize,
                                    lz as usize,
                                )];
                                assert!(
                                    (direct - batched).abs() <= 1e-6,
                                    "{dim_id} ({lx},{wy},{lz}): direct={direct} != batched={batched}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn compute_noise_stage_hashes(
    gen: &BuiltinWorldGenerator,
    chunk: &sc_world::chunk::Chunk,
    min_y: i32,
    height: i32,
) -> (String, Vec<u64>) {
    use sha2::Digest as _;
    let b = gen.layer1().blocks;
    let map_state = |blk| -> u16 {
        if blk == b.air {
            0
        } else if blk == b.stone {
            1
        } else if blk == b.water {
            89
        } else if blk == b.lava {
            105
        } else if blk == b.netherrack {
            8667
        } else if blk == b.end_stone {
            11211
        } else {
            panic!("unexpected noise stage block runtime id {blk:?}")
        }
    };
    let mut hasher = sha2::Sha256::new();
    let section_count = (height / 16) as usize;
    let mut sections = Vec::with_capacity(section_count);
    let fnv_prime: u64 = 0x0000_0100_0000_01B3;
    for sec in 0..section_count {
        let mut sec_hash: u64 = 0xcbf2_9ce4_8422_2325;
        let base_y = min_y + (sec as i32) * 16;
        for y in 0..16 {
            for z in 0..16u8 {
                for x in 0..16u8 {
                    let blk = chunk.block_at(x, base_y + y, z).unwrap_or(b.air);
                    let sid = map_state(blk);
                    sec_hash = (sec_hash ^ u64::from(sid)).wrapping_mul(fnv_prime);
                    hasher.update((sid as u32).to_be_bytes());
                }
            }
        }
        sections.push(sec_hash);
    }
    let bytes = hasher.finalize();
    let mut s = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{byte:02x}");
    }
    (s, sections)
}

#[test]
fn noise_stage_matches_pumpkin_stage_hashes() {
    let sources = load_vanilla_sources();

    let ow = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let ow_gen0 = BuiltinWorldGenerator::new(&ow, 0);
    let ow_gen13579 = BuiltinWorldGenerator::new(&ow, 13579);
    let ow_dim = &ow.settings().dimension;

    // Seed 0 & 13579 Pumpkin `noise_*_no_blend_no_beard_*.chunk` (pure Layer 1 without beardifiers)
    for (seed13579, cx, cz, expected) in [
        (false, 0, 0, "99fab21f8ace0f75fd3f52c3b77c24907c464873edf1f4779bc37aca28da782d"),
        (false, 7, 4, "25199cba746df9cea079bb0c6612bd307433358e88329185c16e8e8414e35670"),
        (false, -595, 544, "71b961ee5fceaa5436744fb409b60dba9c98d2fe242f7c47f09e2bc2ee9d7e54"),
        (false, -119, 183, "1c0d15ae994377c9a97fb580534bdf9012f35e9d33b07bd80c17931db3d567b8"),
        (false, 8, 8, "34031cadef04d0909265398f3243ed077e2f491329ee82608143b5c345e7a4be"),
        (false, -13, -7, "dd30278f3822fc338928b00aba88fb3d8f7625cb0a1fc6d530e03a7b78fa84d9"),
        (false, -9, 12, "094de5bbbb31ab24fc71ee863edcc28e5fd61735901351e4dd119ff031e5aa15"),
        (false, 99, 70, "d616024a623620122c2c577813b6d57b420e0699d338b0f9aaa2091a21ac4bda"),
        (true, -6, 11, "c27bdca482bbdbbb6b19e7f0426b0b7bb9656437ad4508823bc873b864128ff2"),
        (true, -2, 15, "3ae67a7f0665bef1661610c4ca1cfa5644cdc03a0cbcf68fa3ac0ed36961a784"),
        (true, -7, 9, "6827655debdd36475852bec679c2d6d126b44e693f0d59e5f5c918ee52b3ed04"),
    ] {
        let gen = if seed13579 { &ow_gen13579 } else { &ow_gen0 };
        let chunk = gen.layer1().generate_noise_stage_chunk(cx, cz);
        let (actual, _) = compute_noise_stage_hashes(gen, &chunk, ow_dim.min_y, ow_dim.height);
        assert_eq!(
            actual, expected,
            "Overworld noise stage SHA-256 mismatch at ({cx}, {cz}) seed13579={seed13579}"
        );
    }

    let nether = CompiledWorldgen::compile(&sources, "minecraft:nether").unwrap();
    let nether_gen = BuiltinWorldGenerator::new(&nether, 0);
    let nether_dim = &nether.settings().dimension;
    for (cx, cz, expected) in [
        (0, 0, "2ff67619f232050d5899269ede89fef901f267a7b6cd30c53fb8a87a4cb98676"),
        (7, 4, "250f5a21361c628e915e8dc198dd25f32e0c43af74aaeee44382aaed750e04af"),
    ] {
        let chunk = nether_gen.layer1().generate_noise_stage_chunk(cx, cz);
        let (actual, _) =
            compute_noise_stage_hashes(&nether_gen, &chunk, nether_dim.min_y, nether_dim.height);
        assert_eq!(actual, expected, "Nether noise stage SHA-256 mismatch at ({cx}, {cz})");
    }
    for (cx, cz, exp_secs) in [
        (
            8,
            8,
            [
                11712778517381509925u64,
                15641680817742577115,
                1949960365595374692,
                11712778517381509925,
                11712778517381509925,
                11712778517381509925,
                11712778517381509925,
                11712778517381509925,
            ],
        ),
        (
            -13,
            -7,
            [
                11712778517381509925u64,
                11712778517381509925,
                14447465982870262921,
                9098114652909190389,
                3362745027140051447,
                9160943510374084114,
                1656593095334154380,
                11712778517381509925,
            ],
        ),
        (
            14,
            5,
            [
                11712778517381509925u64,
                10479594797867765215,
                13764657462719439097,
                12925658092491744616,
                17065478160915359486,
                18024199362554625401,
                9708282130748328522,
                11712778517381509925,
            ],
        ),
        (
            -9,
            12,
            [
                11712778517381509925u64,
                644444501310822355,
                8150834946565010834,
                17390805329697849942,
                7035827166335187329,
                1667961385447751949,
                11135728525465693397,
                11712778517381509925,
            ],
        ),
    ] {
        let chunk = nether_gen.layer1().generate_noise_stage_chunk(cx, cz);
        let (_, secs) =
            compute_noise_stage_hashes(&nether_gen, &chunk, nether_dim.min_y, nether_dim.height);
        assert_eq!(secs.as_slice(), &exp_secs, "Nether 0..128 section hashes mismatch at ({cx}, {cz})");
    }

    let end = CompiledWorldgen::compile(&sources, "minecraft:end").unwrap();
    let end_gen = BuiltinWorldGenerator::new(&end, 0);
    let end_dim = &end.settings().dimension;
    for (cx, cz, expected) in [
        (0, 0, "29e3ffbdbb7a76fac9d880333a2f58878c20f49bcf268839b3c709c1428eda93"),
        (7, 4, "fa43239bcee7b97ca62f007cc68487560a39e19f74f3dde7486db3f98df8e471"),
    ] {
        let chunk = end_gen.layer1().generate_noise_stage_chunk(cx, cz);
        let (actual, _) =
            compute_noise_stage_hashes(&end_gen, &chunk, end_dim.min_y, end_dim.height);
        assert_eq!(actual, expected, "End noise stage SHA-256 mismatch at ({cx}, {cz})");
    }
}

fn build_pumpkin_state_lookup() -> std::collections::HashMap<sc_world::chunk::BlockRuntimeId, u16> {
    use sc_worldgen::block_map::BlockRegistryMap;
    let bmap = BlockRegistryMap::new();
    let entries: &[(&str, u16)] = &[
        ("minecraft:air", 0),
        ("minecraft:stone", 1),
        ("minecraft:granite", 2),
        ("minecraft:grass_block", 9),
        ("minecraft:dirt", 10),
        ("minecraft:coarse_dirt", 11),
        ("minecraft:podzol", 13),
        ("minecraft:bedrock", 88),
        ("minecraft:water", 89),
        ("minecraft:lava", 105),
        ("minecraft:sand", 121),
        ("minecraft:red_sand", 126),
        ("minecraft:gravel", 127),
        ("minecraft:deepslate_iron_ore", 135),
        ("minecraft:sandstone", 677),
        ("minecraft:snow_layer", 8589),
        ("minecraft:ice", 8597),
        ("minecraft:snow_block", 8598),
        ("minecraft:snow", 8598),
        ("minecraft:clay", 8616),
        ("minecraft:netherrack", 8667),
        ("minecraft:soul_sand", 8668),
        ("minecraft:soul_soil", 8669),
        ("minecraft:basalt", 8671),
        ("minecraft:mycelium", 10653),
        ("minecraft:end_stone", 11211),
        ("minecraft:white_terracotta", 13211),
        ("minecraft:orange_terracotta", 13212),
        ("minecraft:yellow_terracotta", 13215),
        ("minecraft:light_gray_terracotta", 13219),
        ("minecraft:brown_terracotta", 13223),
        ("minecraft:red_terracotta", 13225),
        ("minecraft:terracotta", 14759),
        ("minecraft:packed_ice", 14761),
        ("minecraft:red_sandstone", 15094),
        ("minecraft:nether_wart_block", 16827),
        ("minecraft:warped_nylium", 24314),
        ("minecraft:crimson_nylium", 24331),
        ("minecraft:blackstone", 25188),
        ("minecraft:tuff", 26809),
        ("minecraft:calcite", 30517),
        ("minecraft:powder_snow", 30519),
        ("minecraft:copper_ore", 31147),
        ("minecraft:dripstone_block", 33565),
        ("minecraft:moss_block", 33712),
        ("minecraft:rooted_dirt", 33771),
        ("minecraft:mud", 33772),
        ("minecraft:deepslate", 33774),
        ("minecraft:raw_iron_block", 35427),
        ("minecraft:raw_copper_block", 35428),
        ("minecraft:pale_moss_block", 35553),
    ];
    let mut map = std::collections::HashMap::new();
    for &(name, pid) in entries {
        let rid = bmap.resolve_name(name);
        map.insert(rid, pid);
    }
    map
}

fn compute_chunk_block_stage_hashes(
    chunk: &sc_world::chunk::Chunk,
    state_map: &std::collections::HashMap<sc_world::chunk::BlockRuntimeId, u16>,
    air: sc_world::chunk::BlockRuntimeId,
    min_y: i32,
    height: i32,
) -> (String, Vec<u64>) {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    let section_count = (height / 16) as usize;
    let mut sections = Vec::with_capacity(section_count);
    let fnv_prime: u64 = 0x0000_0100_0000_01B3;
    for sec in 0..section_count {
        let mut sec_hash: u64 = 0xcbf2_9ce4_8422_2325;
        let base_y = min_y + (sec as i32) * 16;
        for y in 0..16 {
            for z in 0..16u8 {
                for x in 0..16u8 {
                    let blk = chunk.block_at(x, base_y + y, z).unwrap_or(air);
                    let sid = *state_map
                        .get(&blk)
                        .unwrap_or_else(|| panic!("unmapped block runtime id {blk:?} at ({x}, {}, {z})", base_y + y));
                    sec_hash = (sec_hash ^ u64::from(sid)).wrapping_mul(fnv_prime);
                    hasher.update((sid as u32).to_be_bytes());
                }
            }
        }
        sections.push(sec_hash);
    }
    let bytes = hasher.finalize();
    let mut s = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{byte:02x}");
    }
    (s, sections)
}

#[test]
fn surface_stage_matches_pumpkin_stage_hashes() {
    let sources = load_vanilla_sources();
    let state_map = build_pumpkin_state_lookup();

    let ow = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let ow_gen0 = BuiltinWorldGenerator::new(&ow, 0);
    let ow_gen13579 = BuiltinWorldGenerator::new(&ow, 13579);
    let ow_dim = &ow.settings().dimension;
    let air = ow_gen0.layer1().blocks.air;

    for (seed13579, cx, cz, expected) in [
        (false, 0, 0, "9a1a8254482b619ef07a26dccafb1382e6e3d15e8e55a5d883d4cf8e69dbc54d"),
        (false, -595, 544, "d2f2ab145d2c5bdd321450b82547fc7ec545ba9b3fef83f16874a62bf17aff50"),
        (false, -119, 183, "4ed9459cb9d89a85d2f3d6f1a607753769982b57534c0f9c7c97a3ba6cbe0075"),
        (false, 8, 8, "be3af466bfbb204972bd8ac941f0a2fe8b8e6f2417606650f356cb472ee1729e"),
        (false, -13, -7, "cc8b4d6ae7f7b48f8e01392061ceda56144309b09857d2bf22f84522ca940cca"),
        (false, -9, 12, "27355409d14a4a9b91f5bb14fb39f2f603a24cd307321f5bda28f4de76e78499"),
        (false, 99, 70, "d22992bfcb9fc15c034886a755ce220daa8805ae3986911eeeee7b76b1bfd37f"),
        (true, -2, 15, "ba7f72efc860bd87b37c90a757c84f2892d5cd9dbfd9495a16af0de4f4e5c4ff"),
    ] {
        let gen = if seed13579 { &ow_gen13579 } else { &ow_gen0 };
        let chunk = gen.layer1().generate_surface_stage_chunk(cx, cz);
        let (actual, _) =
            compute_chunk_block_stage_hashes(&chunk, &state_map, air, ow_dim.min_y, ow_dim.height);
        assert_eq!(
            actual, expected,
            "Overworld surface stage SHA-256 mismatch at ({cx}, {cz}) seed13579={seed13579}"
        );
    }

    let nether = CompiledWorldgen::compile(&sources, "minecraft:nether").unwrap();
    let nether_gen = BuiltinWorldGenerator::new(&nether, 0);
    let nether_dim = &nether.settings().dimension;
    for (cx, cz, expected) in [
        (0, 0, "9c74d206fa32acf9ef2ef7d8f0293e13e55c17f78c68fdb8608b0e4cf1c94d05"),
        (7, 4, "a723d8c3a92da5f6ede8d479dd64c98e9ed9877b599ec8ad607a9c40ef07de7b"),
    ] {
        let chunk = nether_gen.layer1().generate_surface_stage_chunk(cx, cz);
        let (actual, _) = compute_chunk_block_stage_hashes(
            &chunk,
            &state_map,
            air,
            nether_dim.min_y,
            nether_dim.height,
        );
        assert_eq!(actual, expected, "Nether surface stage SHA-256 mismatch at ({cx}, {cz})");
    }

    for (cx, cz, exp_secs) in [
        (
            8,
            8,
            [
                12459293119354284614u64,
                15641680817742577115,
                16651166846504113716,
                11712778517381509925,
                11712778517381509925,
                11712778517381509925,
                11712778517381509925,
                4517383748844604364,
            ],
        ),
        (
            -13,
            -7,
            [
                1251584712388872384u64,
                11712778517381509925,
                7905464035495332007,
                5425364479902111577,
                17501555477360545815,
                566848002900448852,
                5492175059003176484,
                5990385261594456980,
            ],
        ),
        (
            14,
            5,
            [
                18316290707625023829u64,
                10479594797867765215,
                13764657462719439097,
                12925658092491744616,
                17065478160915359486,
                18024199362554625401,
                9708282130748328522,
                17616770303928269594,
            ],
        ),
        (
            -9,
            12,
            [
                8253023386336586224u64,
                17511802498160783395,
                9701771150625788386,
                4959960953579710118,
                4675725724286471681,
                1667961385447751949,
                11135728525465693397,
                18007640353835203278,
            ],
        ),
    ] {
        let chunk = nether_gen.layer1().generate_surface_stage_chunk(cx, cz);
        let (_, secs) = compute_chunk_block_stage_hashes(
            &chunk,
            &state_map,
            air,
            nether_dim.min_y,
            nether_dim.height,
        );
        assert_eq!(
            secs.as_slice(),
            &exp_secs,
            "Nether 0..128 surface section hashes mismatch at ({cx}, {cz})"
        );
    }

    let end = CompiledWorldgen::compile(&sources, "minecraft:end").unwrap();
    let end_gen = BuiltinWorldGenerator::new(&end, 0);
    let end_dim = &end.settings().dimension;
    for (cx, cz, expected) in [
        (0, 0, "29e3ffbdbb7a76fac9d880333a2f58878c20f49bcf268839b3c709c1428eda93"),
        (7, 4, "fa43239bcee7b97ca62f007cc68487560a39e19f74f3dde7486db3f98df8e471"),
    ] {
        let chunk = end_gen.layer1().generate_surface_stage_chunk(cx, cz);
        let (actual, _) =
            compute_chunk_block_stage_hashes(&chunk, &state_map, air, end_dim.min_y, end_dim.height);
        assert_eq!(actual, expected, "End surface stage SHA-256 mismatch at ({cx}, {cz})");
    }
}

#[test]
fn carvers_stage_matches_pumpkin_stage_hashes() {
    let sources = load_vanilla_sources();
    let state_map = build_pumpkin_state_lookup();

    let ow = CompiledWorldgen::compile(&sources, "minecraft:overworld").unwrap();
    let ow_gen = BuiltinWorldGenerator::new(&ow, 0);
    let ow_dim = &ow.settings().dimension;
    let air = ow_gen.layer1().blocks.air;

    for (cx, cz, expected) in [
        (0, 0, "f333c9387c0aa214f21ebd946869d5c4704342608bb71b44e0c2c33637bf3c51"),
        (8, 8, "dc4b951b3d2ea35892bf1e1aeee3652348719d141befbd20f53a939a99a38566"),
        (-13, -7, "36b768d9b05fc5510be860214fdccd64d1287b6fef753382ac0833724e4b2314"),
        (-9, 12, "030ed9f2feddaeeecdfc5d37bca22d21e987459691eb0883550eafebb53fb5f6"),
        (99, 70, "cee9589915e9342502031eede8dd7828d53eb4b49d5bf62d7c034cb1a315a1e6"),
    ] {
        let chunk = ow_gen.layer1().generate_carvers_stage_chunk(cx, cz);
        let (actual, _) =
            compute_chunk_block_stage_hashes(&chunk, &state_map, air, ow_dim.min_y, ow_dim.height);
        assert_eq!(
            actual, expected,
            "Overworld carvers stage SHA-256 mismatch at ({cx}, {cz})"
        );
    }

    let nether = CompiledWorldgen::compile(&sources, "minecraft:nether").unwrap();
    let nether_gen = BuiltinWorldGenerator::new(&nether, 0);
    let nether_dim = &nether.settings().dimension;
    for (cx, cz, expected) in [
        (0, 0, "6d6c5b59bad1d6e2d7743990bc43d967f77ee93d1dc73e555b765206096838d6"),
        (7, 4, "9bc49450ef03e19622e21a98c900e7318210acbf07df52461b5a04ba58deb57a"),
    ] {
        let chunk = nether_gen.layer1().generate_carvers_stage_chunk(cx, cz);
        let (actual, _) = compute_chunk_block_stage_hashes(
            &chunk,
            &state_map,
            air,
            nether_dim.min_y,
            nether_dim.height,
        );
        assert_eq!(
            actual, expected,
            "Nether carvers stage SHA-256 mismatch at ({cx}, {cz})"
        );
    }

    for (cx, cz, exp_secs) in [
        (
            8,
            8,
            [
                12459293119354284614u64,
                15641680817742577115,
                16651166846504113716,
                11712778517381509925,
                11712778517381509925,
                12492501905459315366,
                10986073359148676672,
                4517383748844604364,
            ],
        ),
        (
            -13,
            -7,
            [
                9982211987180623912u64,
                1811446453206935297,
                11796389792356867113,
                5425364479902111577,
                17501555477360545815,
                566848002900448852,
                5492175059003176484,
                5990385261594456980,
            ],
        ),
        (
            14,
            5,
            [
                18316290707625023829u64,
                10479594797867765215,
                13764657462719439097,
                12925658092491744616,
                17065478160915359486,
                18024199362554625401,
                6440975622342639669,
                13446413078643817225,
            ],
        ),
        (
            -9,
            12,
            [
                8253023386336586224u64,
                9229281721444563603,
                7296873921080504603,
                1073093864034197179,
                10852114390980222971,
                5423212779380256299,
                11253352119671488663,
                16243721210847627076,
            ],
        ),
    ] {
        let chunk = nether_gen.layer1().generate_carvers_stage_chunk(cx, cz);
        let (_, secs) = compute_chunk_block_stage_hashes(
            &chunk,
            &state_map,
            air,
            nether_dim.min_y,
            nether_dim.height,
        );
        assert_eq!(
            secs.as_slice(),
            &exp_secs,
            "Nether 0..128 carvers section hashes mismatch at ({cx}, {cz})"
        );
    }
}
