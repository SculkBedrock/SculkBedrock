#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sc_binary::ByteWriter;
use sc_nbt::local::BedrockLocalNbt;
use sc_nbt::writer::NbtWriter;
use sc_nbt::{CompoundNbt, NbtValue};
use sc_worldgen::{CompiledPackAssets, WorldgenPackSources, WorldgenSources};

/// Dynamically resolves an external version pack directory when running `#[ignore]` parity probes.
///
/// Priority:
/// 1. `SCULK_VERSION_PACK_DIR` (explicit path to a single pack directory)
/// 2. `SCULK_VERSION_PACKS_DIR` (directory containing one or more version packs)
/// 3. `<workspace_root>/version_packs` derived from `CARGO_MANIFEST_DIR`
///
/// Inside a packs root, picks the first subdirectory (sorted deterministically) containing
/// `definitions/worldgen`. Returns `None` if no external pack is available.
pub fn resolve_external_pack_root() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("SCULK_VERSION_PACK_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.join("definitions/worldgen").is_dir() {
                return Some(p);
            }
        }
    }

    let packs_root = if let Ok(raw) = std::env::var("SCULK_VERSION_PACKS_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            PathBuf::from(trimmed)
        } else {
            default_workspace_version_packs_dir()?
        }
    } else {
        default_workspace_version_packs_dir()?
    };

    if packs_root.join("definitions/worldgen").is_dir() {
        return Some(packs_root);
    }

    let mut candidates: Vec<PathBuf> = std::fs::read_dir(&packs_root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("definitions/worldgen").is_dir())
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn default_workspace_version_packs_dir() -> Option<PathBuf> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    Some(manifest_dir.parent()?.parent()?.join("version_packs"))
}

pub fn load_json_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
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

pub fn load_external_worldgen_sources() -> (WorldgenSources, Arc<CompiledPackAssets>) {
    let root = resolve_external_pack_root().expect(
        "external version pack not found; set SCULK_VERSION_PACK_DIR or place a pack under version_packs/",
    );
    let defs = root.join("definitions");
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
        configured_features: load_json_tree(&wg.join("configured_feature")),
        placed_features: load_json_tree(&wg.join("placed_feature")),
        worldgen_biomes: load_json_tree(&wg.join("biome")),
        block_tags: load_json_tree(&wg.join("block_tags")),
        block_state_providers: load_json_tree(&wg.join("block_state_provider")),
        worldgen_structure_sets: load_json_tree(&wg.join("structure_set")),
        ..Default::default()
    };
    (sources, Arc::new(CompiledPackAssets::compile(&pack)))
}

pub fn synthetic_biome_ids_json() -> Vec<u8> {
    br#"{
        "minecraft:ocean": 0,
        "minecraft:plains": 1,
        "minecraft:desert": 2,
        "minecraft:extreme_hills": 3,
        "minecraft:forest": 4,
        "minecraft:taiga": 5,
        "minecraft:river": 7,
        "minecraft:hell": 8,
        "minecraft:the_end": 9,
        "minecraft:ice_plains": 12,
        "minecraft:mushroom_island": 14,
        "minecraft:beach": 16,
        "minecraft:birch_forest": 27,
        "minecraft:savanna": 35,
        "minecraft:mesa": 37,
        "minecraft:deep_frozen_ocean": 47,
        "minecraft:lush_caves": 187,
        "minecraft:deep_dark": 190,
        "minecraft:cherry_grove": 192,
        "minecraft:pale_garden": 193
    }"#
    .to_vec()
}

pub fn synthetic_block_tags() -> BTreeMap<String, Vec<u8>> {
    let mut tags = BTreeMap::new();
    tags.insert(
        "air".to_string(),
        br#"{"values":["minecraft:air","minecraft:cave_air","minecraft:void_air"]}"#.to_vec(),
    );
    tags.insert(
        "base_stone_overworld".to_string(),
        br#"{"values":["minecraft:stone","minecraft:granite","minecraft:diorite","minecraft:andesite","minecraft:tuff","minecraft:deepslate"]}"#.to_vec(),
    );
    tags.insert(
        "base_stone_nether".to_string(),
        br#"{"values":["minecraft:netherrack"]}"#.to_vec(),
    );
    tags.insert(
        "dirt".to_string(),
        br#"{"values":["minecraft:dirt","minecraft:grass_block","minecraft:podzol","minecraft:coarse_dirt","minecraft:mycelium","minecraft:mud","minecraft:moss_block","minecraft:dirt_with_roots"]}"#.to_vec(),
    );
    tags.insert(
        "supports_vegetation".to_string(),
        br#"{"values":["minecraft:grass_block","minecraft:dirt","minecraft:coarse_dirt","minecraft:podzol","minecraft:mycelium","minecraft:moss_block","minecraft:mud","minecraft:farmland","minecraft:dirt_with_roots"]}"#.to_vec(),
    );
    tags.insert(
        "saplings".to_string(),
        br#"{"values":["minecraft:oak_sapling","minecraft:birch_sapling","minecraft:spruce_sapling","minecraft:jungle_sapling","minecraft:acacia_sapling","minecraft:dark_oak_sapling","minecraft:cherry_sapling"]}"#.to_vec(),
    );
    tags.insert(
        "sand".to_string(),
        br#"{"values":["minecraft:sand","minecraft:red_sand"]}"#.to_vec(),
    );
    tags.insert(
        "logs".to_string(),
        br#"{"values":["minecraft:oak_log","minecraft:birch_log","minecraft:spruce_log","minecraft:jungle_log","minecraft:acacia_log","minecraft:dark_oak_log","minecraft:cherry_log","minecraft:mangrove_log","minecraft:poplar_log"]}"#.to_vec(),
    );
    tags.insert(
        "leaves".to_string(),
        br#"{"values":["minecraft:oak_leaves","minecraft:birch_leaves","minecraft:spruce_leaves","minecraft:jungle_leaves","minecraft:acacia_leaves","minecraft:dark_oak_leaves","minecraft:cherry_leaves","minecraft:mangrove_leaves","minecraft:azalea_leaves","minecraft:azalea_leaves_flowered","minecraft:orange_poplar_leaves"]}"#.to_vec(),
    );
    tags.insert(
        "overworld_carver_replaceables".to_string(),
        br#"{"values":["minecraft:stone","minecraft:deepslate","minecraft:dirt","minecraft:grass_block","minecraft:sand","minecraft:gravel"]}"#.to_vec(),
    );
    tags.insert(
        "nether_carver_replaceables".to_string(),
        br#"{"values":["minecraft:netherrack","minecraft:soul_sand","minecraft:soul_soil","minecraft:basalt","minecraft:blackstone"]}"#.to_vec(),
    );
    tags.insert(
        "azalea_root_replaceable".to_string(),
        br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:grass_block"]}"#.to_vec(),
    );
    tags.insert(
        "mangrove_logs_can_grow_through".to_string(),
        br#"{"values":["minecraft:mud","minecraft:muddy_mangrove_roots","minecraft:mangrove_roots","minecraft:mangrove_leaves","minecraft:vine"]}"#.to_vec(),
    );
    tags.insert(
        "mangrove_roots_can_grow_through".to_string(),
        br#"{"values":["minecraft:mud","minecraft:muddy_mangrove_roots","minecraft:mangrove_roots"]}"#.to_vec(),
    );
    tags
}

pub fn synthetic_worldgen_sources() -> WorldgenSources {
    let mut s = WorldgenSources::default();
    for (name, first_oct, amps) in [
        ("minecraft/terrain", -6, "[1.0, 0.5, 0.25]"),
        ("minecraft/temperature", -7, "[1.5, 0.0, 1.0, 0.0, 0.0, 0.0]"),
        ("minecraft/vegetation", -7, "[1.0, 1.0, 0.0, 0.0, 0.0, 0.0]"),
        ("minecraft/continentalness", -7, "[1.0, 1.0, 1.0]"),
        ("minecraft/erosion", -7, "[1.0, 0.5, 0.5]"),
        ("minecraft/ridge", -6, "[1.0, 1.0, 0.5]"),
        ("minecraft/surface", -6, "[1.0, 1.0, 1.0]"),
        ("minecraft/aquifer_barrier", -3, "[1.0, 0.5]"),
        ("minecraft/aquifer_fluid_level_floodedness", -7, "[1.0, 0.5]"),
        ("minecraft/aquifer_fluid_level_spread", -5, "[1.0, 0.5]"),
        ("minecraft/aquifer_lava", -1, "[1.0]"),
    ] {
        s.noises.insert(
            name.to_string(),
            format!(r#"{{"firstOctave":{first_oct},"amplitudes":{amps}}}"#).into_bytes(),
        );
    }

    let ow_noise_settings = br#"{
        "sea_level": 63,
        "spawn_target": [
            {
                "temperature": [-1.0, 1.0],
                "humidity": [-1.0, 1.0],
                "continentalness": [-0.11, 1.0],
                "erosion": [-1.0, 1.0],
                "weirdness": [-1.0, 1.0],
                "depth": 0.0,
                "offset": 0.0
            }
        ],
        "disable_mob_generation": false,
        "aquifers_enabled": true,
        "ore_veins_enabled": false,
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
            "barrier": {"type": "minecraft:noise", "noise": "minecraft:aquifer_barrier", "xz_scale": 1.0, "y_scale": 0.5},
            "fluid_level_floodedness": {"type": "minecraft:noise", "noise": "minecraft:aquifer_fluid_level_floodedness", "xz_scale": 1.0, "y_scale": 0.67},
            "fluid_level_spread": {"type": "minecraft:noise", "noise": "minecraft:aquifer_fluid_level_spread", "xz_scale": 1.0, "y_scale": 0.7142857},
            "lava": {"type": "minecraft:noise", "noise": "minecraft:aquifer_lava", "xz_scale": 1.0, "y_scale": 1.0},
            "temperature": {"type": "minecraft:noise", "noise": "minecraft:temperature", "xz_scale": 0.5, "y_scale": 0.0},
            "vegetation": {"type": "minecraft:noise", "noise": "minecraft:vegetation", "xz_scale": 0.5, "y_scale": 0.0},
            "continents": {"type": "minecraft:noise", "noise": "minecraft:continentalness", "xz_scale": 0.5, "y_scale": 0.0},
            "erosion": {"type": "minecraft:noise", "noise": "minecraft:erosion", "xz_scale": 0.5, "y_scale": 0.0},
            "depth": {
                "type": "minecraft:y_clamped_gradient",
                "from_y": -64,
                "to_y": 320,
                "from_value": 1.5,
                "to_value": -1.5
            },
            "ridges": {"type": "minecraft:noise", "noise": "minecraft:ridge", "xz_scale": 0.5, "y_scale": 0.0},
            "initial_density_without_jaggedness": {
                "type": "minecraft:y_clamped_gradient",
                "from_y": -64,
                "to_y": 192,
                "from_value": 1.5,
                "to_value": -1.5
            },
            "final_density": {
                "type": "minecraft:interpolated",
                "argument": {
                    "type": "minecraft:add",
                    "argument1": {
                        "type": "minecraft:y_clamped_gradient",
                        "from_y": 0,
                        "to_y": 160,
                        "from_value": 1.5,
                        "to_value": -1.5
                    },
                    "argument2": {
                        "type": "minecraft:mul",
                        "argument1": 0.5,
                        "argument2": {
                            "type": "minecraft:noise",
                            "noise": "minecraft:terrain",
                            "xz_scale": 2.0,
                            "y_scale": 0.5
                        }
                    }
                }
            },
            "vein_toggle": 0.0,
            "vein_ridged": 0.0,
            "vein_gap": 0.0
        },
        "surface_rule": {
            "type": "minecraft:sequence",
            "sequence": [
                {
                    "type": "minecraft:condition",
                    "if_true": {
                        "type": "minecraft:vertical_gradient",
                        "random_name": "minecraft:bedrock_floor",
                        "true_at_and_below": {"above_bottom": 0},
                        "false_at_and_above": {"above_bottom": 5}
                    },
                    "then_run": {
                        "type": "minecraft:block",
                        "result_state": {"Name": "minecraft:bedrock"}
                    }
                },
                {
                    "type": "minecraft:condition",
                    "if_true": {
                        "type": "minecraft:stone_depth",
                        "offset": 0,
                        "surface_type": "floor",
                        "add_surface_depth": false,
                        "secondary_depth_range": 0
                    },
                    "then_run": {
                        "type": "minecraft:sequence",
                        "sequence": [
                            {
                                "type": "minecraft:condition",
                                "if_true": {
                                    "type": "minecraft:water",
                                    "offset": -1,
                                    "surface_depth_multiplier": 0,
                                    "add_stone_depth": false
                                },
                                "then_run": {
                                    "type": "minecraft:block",
                                    "result_state": {"Name": "minecraft:grass_block"}
                                }
                            },
                            {
                                "type": "minecraft:block",
                                "result_state": {"Name": "minecraft:sand"}
                            }
                        ]
                    }
                },
                {
                    "type": "minecraft:condition",
                    "if_true": {
                        "type": "minecraft:stone_depth",
                        "offset": 0,
                        "surface_type": "floor",
                        "add_surface_depth": true,
                        "secondary_depth_range": 0
                    },
                    "then_run": {
                        "type": "minecraft:block",
                        "result_state": {"Name": "minecraft:dirt"}
                    }
                }
            ]
        }
    }"#;
    s.noise_settings.insert("minecraft/overworld".to_string(), ow_noise_settings.to_vec());

    let nether_noise_settings = br#"{
        "sea_level": 32,
        "disable_mob_generation": false,
        "aquifers_enabled": false,
        "ore_veins_enabled": false,
        "legacy_random_source": false,
        "default_block": {"Name": "minecraft:netherrack"},
        "default_fluid": {"Name": "minecraft:lava"},
        "noise": {
            "min_y": 0,
            "height": 128,
            "size_horizontal": 1,
            "size_vertical": 2
        },
        "noise_router": {
            "barrier": 0.0,
            "fluid_level_floodedness": 0.0,
            "fluid_level_spread": 0.0,
            "lava": 0.0,
            "temperature": {"type": "minecraft:noise", "noise": "minecraft:temperature", "xz_scale": 0.5, "y_scale": 0.0},
            "vegetation": {"type": "minecraft:noise", "noise": "minecraft:vegetation", "xz_scale": 0.5, "y_scale": 0.0},
            "continents": 0.0,
            "erosion": 0.0,
            "depth": 0.0,
            "ridges": 0.0,
            "initial_density_without_jaggedness": 0.0,
            "final_density": {
                "type": "minecraft:interpolated",
                "argument": {
                    "type": "minecraft:add",
                    "argument1": {
                        "type": "minecraft:y_clamped_gradient",
                        "from_y": 0,
                        "to_y": 40,
                        "from_value": 1.0,
                        "to_value": -0.5
                    },
                    "argument2": {
                        "type": "minecraft:y_clamped_gradient",
                        "from_y": 96,
                        "to_y": 127,
                        "from_value": -0.5,
                        "to_value": 1.5
                    }
                }
            },
            "vein_toggle": 0.0,
            "vein_ridged": 0.0,
            "vein_gap": 0.0
        },
        "surface_rule": {
            "type": "minecraft:sequence",
            "sequence": [
                {
                    "type": "minecraft:condition",
                    "if_true": {
                        "type": "minecraft:vertical_gradient",
                        "random_name": "minecraft:bedrock_floor",
                        "true_at_and_below": {"above_bottom": 0},
                        "false_at_and_above": {"above_bottom": 4}
                    },
                    "then_run": {
                        "type": "minecraft:block",
                        "result_state": {"Name": "minecraft:bedrock"}
                    }
                },
                {
                    "type": "minecraft:condition",
                    "if_true": {
                        "type": "minecraft:not",
                        "invert": {
                            "type": "minecraft:vertical_gradient",
                            "random_name": "minecraft:bedrock_roof",
                            "true_at_and_below": {"below_top": 5},
                            "false_at_and_above": {"below_top": 0}
                        }
                    },
                    "then_run": {
                        "type": "minecraft:block",
                        "result_state": {"Name": "minecraft:bedrock"}
                    }
                }
            ]
        }
    }"#;
    s.noise_settings.insert("minecraft/nether".to_string(), nether_noise_settings.to_vec());

    let end_noise_settings = br#"{
        "sea_level": 0,
        "disable_mob_generation": true,
        "aquifers_enabled": false,
        "ore_veins_enabled": false,
        "legacy_random_source": true,
        "default_block": {"Name": "minecraft:end_stone"},
        "default_fluid": {"Name": "minecraft:air"},
        "noise": {
            "min_y": 0,
            "height": 128,
            "size_horizontal": 2,
            "size_vertical": 1
        },
        "noise_router": {
            "barrier": 0.0,
            "fluid_level_floodedness": 0.0,
            "fluid_level_spread": 0.0,
            "lava": 0.0,
            "temperature": 0.0,
            "vegetation": 0.0,
            "continents": 0.0,
            "erosion": {"type": "minecraft:end_islands"},
            "depth": 0.0,
            "ridges": 0.0,
            "initial_density_without_jaggedness": 0.0,
            "final_density": {
                "type": "minecraft:interpolated",
                "argument": {
                    "type": "minecraft:add",
                    "argument1": {
                        "type": "minecraft:y_clamped_gradient",
                        "from_y": 24,
                        "to_y": 80,
                        "from_value": 0.35,
                        "to_value": -0.8
                    },
                    "argument2": {"type": "minecraft:end_islands"}
                }
            },
            "vein_toggle": 0.0,
            "vein_ridged": 0.0,
            "vein_gap": 0.0
        },
        "surface_rule": {
            "type": "minecraft:block",
            "result_state": {"Name": "minecraft:end_stone"}
        }
    }"#;
    s.noise_settings.insert("minecraft/end".to_string(), end_noise_settings.to_vec());

    s.biome_parameters.insert(
        "minecraft/overworld".to_string(),
        br#"{
            "biomes": [
                {"biome":"minecraft:plains","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:forest","parameters":{"temperature":0.2,"humidity":0.2,"continentalness":0.2,"erosion":0.0,"depth":0.0,"weirdness":0.2,"offset":0.0}},
                {"biome":"minecraft:taiga","parameters":{"temperature":-0.3,"humidity":0.3,"continentalness":0.25,"erosion":0.1,"depth":0.0,"weirdness":-0.2,"offset":0.0}},
                {"biome":"minecraft:ocean","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":-0.55,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:river","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":0.0,"erosion":0.5,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:mushroom_fields","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":-1.12,"erosion":0.0,"depth":0.0,"weirdness":0.2,"offset":0.0}},
                {"biome":"minecraft:deep_frozen_ocean","parameters":{"temperature":-0.8,"humidity":0.0,"continentalness":-0.7,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:desert","parameters":{"temperature":0.8,"humidity":-0.5,"continentalness":0.15,"erosion":0.25,"depth":0.0,"weirdness":0.1,"offset":0.0}},
                {"biome":"minecraft:snowy_plains","parameters":{"temperature":-0.7,"humidity":-0.2,"continentalness":0.2,"erosion":0.25,"depth":0.0,"weirdness":-0.15,"offset":0.0}},
                {"biome":"minecraft:deep_dark","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":0.2,"erosion":-0.6,"depth":1.1,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:lush_caves","parameters":{"temperature":0.0,"humidity":0.85,"continentalness":0.2,"erosion":0.2,"depth":0.5,"weirdness":0.0,"offset":0.0}}
            ]
        }"#.to_vec(),
    );
    s.biome_parameters.insert(
        "minecraft/nether".to_string(),
        br#"{
            "biomes": [
                {"biome":"minecraft:nether_wastes","parameters":{"temperature":0.0,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:soul_sand_valley","parameters":{"temperature":0.0,"humidity":-0.5,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:crimson_forest","parameters":{"temperature":0.4,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.0}},
                {"biome":"minecraft:warped_forest","parameters":{"temperature":0.0,"humidity":0.5,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.375}},
                {"biome":"minecraft:basalt_deltas","parameters":{"temperature":-0.5,"humidity":0.0,"continentalness":0.0,"erosion":0.0,"depth":0.0,"weirdness":0.0,"offset":0.175}}
            ]
        }"#.to_vec(),
    );
    s
}

pub fn synthetic_pack_sources() -> WorldgenPackSources {
    let mut configured = BTreeMap::new();
    configured.insert(
        "oak".to_string(),
        br#"{
            "type": "minecraft:tree",
            "below_trunk_provider": "minecraft:soil_beneath_tree",
            "decorators": [],
            "foliage_placer": {"type": "minecraft:blob_foliage_placer", "height": 3, "offset": 0, "radius": 2},
            "foliage_provider": {"id": "minecraft:oak_leaves", "properties": {"distance": "7", "persistent": "false", "waterlogged": "false"}},
            "ignore_vines": true,
            "minimum_size": {"type": "minecraft:two_layers_feature_size"},
            "trunk_placer": {"type": "minecraft:straight_trunk_placer", "base_height": 4, "height_rand_a": 2, "height_rand_b": 0},
            "trunk_provider": {"id": "minecraft:oak_log", "properties": {"axis": "y"}}
        }"#.to_vec(),
    );
    configured.insert(
        "birch".to_string(),
        br#"{
            "type": "minecraft:tree",
            "below_trunk_provider": "minecraft:soil_beneath_tree",
            "decorators": [],
            "foliage_placer": {"type": "minecraft:blob_foliage_placer", "height": 3, "offset": 0, "radius": 2},
            "foliage_provider": {"id": "minecraft:birch_leaves", "properties": {"distance": "7", "persistent": "false", "waterlogged": "false"}},
            "ignore_vines": true,
            "minimum_size": {"type": "minecraft:two_layers_feature_size"},
            "trunk_placer": {"type": "minecraft:straight_trunk_placer", "base_height": 5, "height_rand_a": 2, "height_rand_b": 0},
            "trunk_provider": {"id": "minecraft:birch_log", "properties": {"axis": "y"}}
        }"#.to_vec(),
    );
    configured.insert(
        "trees_plains".to_string(),
        br#"{
            "type": "minecraft:random_selector",
            "default": "minecraft:oak",
            "features": [{"chance": 0.25, "feature": "minecraft:birch"}]
        }"#.to_vec(),
    );
    configured.insert(
        "ore_dirt".to_string(),
        br#"{
            "type": "minecraft:ore",
            "discard_chance_on_air_exposure": 0.0,
            "size": 4,
            "targets": [{"state": "minecraft:dirt", "target": {"predicate_type": "minecraft:tag_match", "tag": "minecraft:base_stone_overworld"}}]
        }"#.to_vec(),
    );
    configured.insert(
        "ore_granite_upper".to_string(),
        br#"{
            "type": "minecraft:ore",
            "discard_chance_on_air_exposure": 0.0,
            "size": 4,
            "targets": [{"state": "minecraft:granite", "target": {"predicate_type": "minecraft:tag_match", "tag": "minecraft:base_stone_overworld"}}]
        }"#.to_vec(),
    );
    configured.insert(
        "patch_grass_plain".to_string(),
        br#"{
            "type": "minecraft:simple_block",
            "to_place": "minecraft:short_grass"
        }"#.to_vec(),
    );
    configured.insert(
        "flower_plain".to_string(),
        br#"{
            "type": "minecraft:simple_block",
            "to_place": {
                "type": "minecraft:weighted",
                "entries": [
                    {"data": "minecraft:dandelion", "weight": 2},
                    {"data": "minecraft:poppy", "weight": 1}
                ]
            }
        }"#.to_vec(),
    );
    configured.insert(
        "seagrass_short".to_string(),
        br#"{
            "type": "minecraft:weighted_random_selector",
            "features": [
                {
                    "data": {
                        "feature": {
                            "type": "minecraft:simple_block",
                            "to_place": {"id": "minecraft:seagrass"}
                        },
                        "placement": []
                    },
                    "weight": 70
                },
                {
                    "data": {
                        "feature": {
                            "type": "minecraft:simple_block",
                            "to_place": {"id": "minecraft:tall_seagrass", "properties": {"half": "lower"}}
                        },
                        "placement": [
                            {
                                "type": "minecraft:block_predicate_filter",
                                "predicate": {"type": "minecraft:matching_blocks", "blocks": "minecraft:water", "offset": [0, 1, 0]}
                            }
                        ]
                    },
                    "weight": 30
                }
            ]
        }"#.to_vec(),
    );

    let mut placed = BTreeMap::new();
    placed.insert(
        "ore_dirt".to_string(),
        br#"{
            "feature": "minecraft:ore_dirt",
            "placement": [
                {"type": "minecraft:count", "count": 6},
                {"type": "minecraft:offset", "x": 8, "y": 0, "z": 8},
                {"type": "minecraft:height_range", "height": {"type": "uniform", "min_inclusive": {"absolute": 0}, "max_inclusive": {"absolute": 50}}},
                {"type": "minecraft:biome"}
            ]
        }"#.to_vec(),
    );
    placed.insert(
        "ore_granite_upper".to_string(),
        br#"{
            "feature": "minecraft:ore_granite_upper",
            "placement": [
                {"type": "minecraft:count", "count": 4},
                {"type": "minecraft:offset", "x": 8, "y": 0, "z": 8},
                {"type": "minecraft:height_range", "height": {"type": "uniform", "min_inclusive": {"absolute": 0}, "max_inclusive": {"absolute": 50}}},
                {"type": "minecraft:biome"}
            ]
        }"#.to_vec(),
    );
    placed.insert(
        "trees_plains".to_string(),
        br#"{
            "feature": "minecraft:trees_plains",
            "placement": [
                {"type": "minecraft:count", "count": 2},
                {"type": "minecraft:in_square"},
                {"type": "minecraft:surface_water_depth_filter", "max_water_depth": 0},
                {"type": "minecraft:heightmap", "heightmap": "OCEAN_FLOOR"},
                {"type": "minecraft:block_predicate_filter", "predicate": {"type": "minecraft:would_survive", "state": "minecraft:oak_sapling"}},
                {"type": "minecraft:biome"}
            ]
        }"#.to_vec(),
    );
    placed.insert(
        "flower_plains".to_string(),
        br#"{
            "feature": "minecraft:flower_plain",
            "placement": [
                {"type": "minecraft:in_square"},
                {"type": "minecraft:heightmap", "heightmap": "MOTION_BLOCKING"},
                {"type": "minecraft:biome"},
                {"type": "minecraft:count", "count": 16},
                {"type": "minecraft:offset", "x": {"type": "minecraft:uniform", "min_inclusive": -3, "max_inclusive": 3}, "y": 0, "z": {"type": "minecraft:uniform", "min_inclusive": -3, "max_inclusive": 3}},
                {"type": "minecraft:block_predicate_filter", "predicate": {"type": "minecraft:would_survive", "state": "minecraft:dandelion"}}
            ]
        }"#.to_vec(),
    );
    placed.insert(
        "patch_grass_plain".to_string(),
        br#"{
            "feature": "minecraft:patch_grass_plain",
            "placement": [
                {"type": "minecraft:count", "count": 16},
                {"type": "minecraft:in_square"},
                {"type": "minecraft:heightmap", "heightmap": "WORLD_SURFACE_WG"},
                {"type": "minecraft:block_predicate_filter", "predicate": {"type": "minecraft:would_survive", "state": "minecraft:short_grass"}},
                {"type": "minecraft:biome"}
            ]
        }"#.to_vec(),
    );
    placed.insert(
        "seagrass_warm".to_string(),
        br#"{
            "feature": "minecraft:seagrass_short",
            "placement": [
                {"type": "minecraft:count", "count": 48},
                {"type": "minecraft:in_square"},
                {"type": "minecraft:heightmap", "heightmap": "OCEAN_FLOOR"},
                {"type": "minecraft:block_predicate_filter", "predicate": {"type": "minecraft:matching_blocks", "blocks": "minecraft:water"}},
                {"type": "minecraft:biome"}
            ]
        }"#.to_vec(),
    );

    let mut biomes = BTreeMap::new();
    let plain_features = br#"{
        "features": [
            [], [], [], [], [], [],
            ["minecraft:ore_dirt", "minecraft:ore_granite_upper"],
            [], [],
            ["minecraft:trees_plains", "minecraft:flower_plains", "minecraft:patch_grass_plain"],
            []
        ]
    }"#;
    let ocean_features = br#"{
        "features": [
            [], [], [], [], [], [],
            ["minecraft:ore_dirt", "minecraft:ore_granite_upper"],
            [], [],
            ["minecraft:seagrass_warm", "minecraft:patch_grass_plain"],
            []
        ]
    }"#;
    for b in [
        "plains",
        "forest",
        "taiga",
        "desert",
        "snowy_plains",
        "mushroom_fields",
        "deep_dark",
        "lush_caves",
        "river",
    ] {
        biomes.insert(b.to_string(), plain_features.to_vec());
    }
    for b in ["ocean", "deep_frozen_ocean"] {
        biomes.insert(b.to_string(), ocean_features.to_vec());
    }

    let mut structure_sets = BTreeMap::new();
    structure_sets.insert(
        "trail_ruins".to_string(),
        br#"{
            "format_version": "1.21.20",
            "minecraft:structure_set": {
                "description": {"identifier": "minecraft:trail_ruins"},
                "placement": {
                    "type": "minecraft:random_spread",
                    "salt": 83469867,
                    "separation": 8,
                    "spacing": 34,
                    "spread_type": "linear"
                },
                "structures": [{"structure": "minecraft:trail_ruins", "weight": 1}]
            }
        }"#
        .to_vec(),
    );

    let mut structures = BTreeMap::new();
    structures.insert(
        "trail_ruins".to_string(),
        br#"{
            "format_version": "1.21.20",
            "minecraft:jigsaw": {
                "description": {"identifier": "minecraft:trail_ruins"},
                "biome_filters": [{"test": "has_biome_tag", "operator": "==", "value": "has_structure_trail_ruins"}],
                "step": "underground_structures",
                "terrain_adaptation": "bury",
                "start_pool": "minecraft:trail_ruins/tower",
                "max_depth": 4,
                "max_distance_from_center": {"horizontal": 32, "vertical": 32},
                "start_height": {"type": "constant", "value": {"absolute": -15}},
                "heightmap_projection": "world_surface"
            }
        }"#
        .to_vec(),
    );

    WorldgenPackSources {
        biome_ids_json: Some(synthetic_biome_ids_json()),
        configured_features: configured,
        placed_features: placed,
        worldgen_biomes: biomes,
        block_tags: synthetic_block_tags(),
        worldgen_structure_sets: structure_sets,
        worldgen_structures: structures,
        ..Default::default()
    }
}

pub fn synthetic_mcstructure_bytes(size: [i32; 3], palette_names: &[&str], indices: &[i32]) -> Vec<u8> {
    let mut palette_entries = Vec::with_capacity(palette_names.len());
    for name in palette_names {
        let mut entry = CompoundNbt::new(None);
        entry.insert("name", NbtValue::String((*name).to_string()));
        entry.insert("states", NbtValue::Compound(CompoundNbt::new(None)));
        palette_entries.push(NbtValue::Compound(entry));
    }
    let mut default_pal = CompoundNbt::new(None);
    default_pal.insert("block_palette", NbtValue::List(palette_entries));

    let mut palette_comp = CompoundNbt::new(None);
    palette_comp.insert("default", NbtValue::Compound(default_pal));

    let layer0: Vec<NbtValue> = indices.iter().copied().map(NbtValue::Int).collect();
    let mut structure = CompoundNbt::new(None);
    structure.insert("block_indices", NbtValue::List(vec![NbtValue::List(layer0)]));
    structure.insert("palette", NbtValue::Compound(palette_comp));

    let mut root = CompoundNbt::new(None);
    root.insert("format_version", NbtValue::Int(1));
    root.insert(
        "size",
        NbtValue::List(size.iter().copied().map(NbtValue::Int).collect()),
    );
    root.insert("structure", NbtValue::Compound(structure));

    let mut writer = ByteWriter::new();
    NbtWriter::from_writer(&mut writer)
        .write::<BedrockLocalNbt>(&NbtValue::Compound(root))
        .expect("serialize synthetic mcstructure");
    writer.as_slice().to_vec()
}
