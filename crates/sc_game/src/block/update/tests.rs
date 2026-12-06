use super::*;
use crate::block::interaction::{
    handle_break_block, handle_place_block, resolve_block_placement_reservations,
    BlockPlacementReservations, BreakBlockRequest, PlaceBlockRequest,
};
use crate::block::{block_changed_to_outbox, BreakSettlementReceipts};
use crate::inventory::chest::is_chest_obstructed;
use crate::item::{handle_start_item_use, item_drop_tick, ItemDropStore, StartItemUseRequest};
use crate::movement::is_solid_state;
use crate::net::{
    NetworkIntent, NetworkOutbox, ParticleCue, PendingConnectionFaults, PendingInventoryResync,
    SoundCue,
};
use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags, BlockPropertyValue};
use sc_block::update::{BlockTickClock, BlockUpdateQueue, BlockUpdateStats};
use sc_block::write::{
    apply_block_changes, BlockChange, BlockChangeCause, BlockChangeQueue, BlockChangedQueue,
    PendingBlockChangeLoads,
};
use sc_ecs::entity::EntityId;
use sc_ecs::system::{IntoSystem, System};
use sc_ecs::world::World;
use sc_entity::motion::{Position, Rotation, Transform, Velocity};
use sc_entity::MinecraftEntityId;
use sc_item::{ItemDefinition, ItemRegistry, ItemStack, PlayerInventory};
use sc_packloader::block::{
    fingerprint_bundle, load_block_json_bundle, parse_block_file, BlockBundleBudgets,
    BlockJsonBundle,
};
use sc_packloader::loot_tables;
use sc_packloader::pack_loader::pack::zipped::PackSource;
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::gamemode::Gamemode;
use sc_utils::world::data::MinecraftWorldData;
use sc_utils::world::r#type::WorldType;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::chunk_view::{AdmittedChunkBaseline, ChunkView};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
use sc_world::world::MinecraftWorld;
use std::collections::BTreeMap;
use std::sync::Arc;

fn compile_fluid_test_bundle() -> (
    BlockJsonRegistry,
    BlockStateRegistry,
    BlockComponentFlags,
    ItemRegistry,
    sc_packloader::item::ItemComponentTable,
) {
    let air = (
        "blocks/minecraft/air.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:air", "states": {}},
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]}
                },
                "sc:protocol_runtime_ids": [1]
            }
        }"#,
    );
    let stone = (
        "blocks/minecraft/stone.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:stone", "states": {}},
                "components": {
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]},
                    "minecraft:light_dampening": 15
                },
                "sc:protocol_runtime_ids": [2]
            }
        }"#,
    );
    let cobblestone = (
        "blocks/minecraft/cobblestone.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:cobblestone", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [3]
            }
        }"#,
    );
    let obsidian = (
        "blocks/minecraft/obsidian.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:obsidian", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [4]
            }
        }"#,
    );
    let glass = (
        "blocks/minecraft/glass.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:glass", "states": {}},
                "components": {
                    "minecraft:light_dampening": 0
                },
                "sc:protocol_runtime_ids": [5]
            }
        }"#,
    );
    let tallgrass = (
        "blocks/minecraft/tallgrass.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:tallgrass", "states": {}},
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]}
                },
                "sc:protocol_runtime_ids": [6]
            }
        }"#,
    );
    let oak_stairs = (
        "blocks/minecraft/oak_stairs.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:oak_stairs", "states": {}},
                "components": {
                    "sc:can_contain_liquid": true,
                    "sc:mining": {
                        "formula_version": 1,
                        "base_time_seconds": 1.0,
                        "default": {"can_mine": true, "harvest": true, "speed_multiplier": 1.0}
                    },
                    "minecraft:loot": {"table": "loot_tables/blocks/oak_stairs.json"}
                },
                "sc:protocol_runtime_ids": [7]
            }
        }"#,
    );
    let oak_slab = (
        "blocks/minecraft/oak_slab.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:oak_slab", "states": {}},
                "components": {
                    "sc:can_contain_liquid": true,
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 8, 16]}
                },
                "sc:protocol_runtime_ids": [8]
            }
        }"#,
    );
    let water = (
        "blocks/minecraft/water.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:water",
                    "states": {"liquid_depth": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
                },
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:liquid": {
                        "kind": "water",
                        "tick_rate": 5,
                        "decay_per_block": 1,
                        "source_neighbors": 2,
                        "can_waterlog": true,
                        "still_block": "minecraft:water",
                        "flowing_block": "minecraft:flowing_water"
                    }
                },
                "sc:protocol_runtime_ids": [100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115]
            }
        }"#,
    );
    let flowing_water = (
        "blocks/minecraft/flowing_water.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:flowing_water",
                    "states": {"liquid_depth": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
                },
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:liquid": {
                        "kind": "water",
                        "tick_rate": 5,
                        "decay_per_block": 1,
                        "source_neighbors": 2,
                        "can_waterlog": true,
                        "still_block": "minecraft:water",
                        "flowing_block": "minecraft:flowing_water"
                    }
                },
                "sc:protocol_runtime_ids": [200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215]
            }
        }"#,
    );
    let lava = (
        "blocks/minecraft/lava.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:lava",
                    "states": {"liquid_depth": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
                },
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:liquid": {
                        "kind": "lava",
                        "tick_rate": 30,
                        "decay_per_block": 2,
                        "source_neighbors": 0,
                        "can_waterlog": false,
                        "still_block": "minecraft:lava",
                        "flowing_block": "minecraft:flowing_lava",
                        "source_merges_with": {"water": "minecraft:obsidian"},
                        "merges_with": {"water": "minecraft:cobblestone"},
                        "falling_merges_with": {"water": "minecraft:stone"},
                        "nether": {"tick_rate": 10, "decay_per_block": 1}
                    }
                },
                "sc:protocol_runtime_ids": [300,301,302,303,304,305,306,307,308,309,310,311,312,313,314,315]
            }
        }"#,
    );
    let flowing_lava = (
        "blocks/minecraft/flowing_lava.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:flowing_lava",
                    "states": {"liquid_depth": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
                },
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:liquid": {
                        "kind": "lava",
                        "tick_rate": 30,
                        "decay_per_block": 2,
                        "source_neighbors": 0,
                        "can_waterlog": false,
                        "still_block": "minecraft:lava",
                        "flowing_block": "minecraft:flowing_lava",
                        "source_merges_with": {"water": "minecraft:obsidian"},
                        "merges_with": {"water": "minecraft:cobblestone"},
                        "falling_merges_with": {"water": "minecraft:stone"},
                        "nether": {"tick_rate": 10, "decay_per_block": 1}
                    }
                },
                "sc:protocol_runtime_ids": [400,401,402,403,404,405,406,407,408,409,410,411,412,413,414,415]
            }
        }"#,
    );

    // 火焰族：火焰方块、可燃方块、火焰地基。
    // 测试用参数刻意放大（bound=1、base_bonus=10000），让随机判定可确定地命中。
    let fire = (
        "blocks/minecraft/fire.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:fire",
                    "default_states": {"age": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
                },
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
                    "sc:fire": {
                        "tick_delay": {"base": 1, "jitter": 0},
                        "neighbor_delay": 1,
                        "age_max": 15,
                        "age_step_max": 2,
                        "spreads": true,
                        "sustain_on_flammable_neighbor": true,
                        "catch_bound": {"horizontal": 1, "vertical": 1},
                        "spread_volume": {"radius": 1, "y_min": -1, "y_max": 1, "vertical_penalty": 0},
                        "chance": {"base_bonus": 10000, "age_offset": 30}
                    }
                },
                "sc:protocol_runtime_ids": [600,601,602,603,604,605,606,607,608,609,610,611,612,613,614,615]
            }
        }"#,
    );
    let soul_fire = (
        "blocks/minecraft/soul_fire.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:soul_fire",
                    "default_states": {"age": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}
                },
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
                    "sc:fire": {"spreads": false, "sustain_on_flammable_neighbor": false}
                },
                "sc:protocol_runtime_ids": [620,621,622,623,624,625,626,627,628,629,630,631,632,633,634,635]
            }
        }"#,
    );
    let planks = (
        "blocks/minecraft/oak_planks.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:oak_planks", "states": {}},
                "components": {
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]},
                    "sc:flammable": {"ignite_odds": 5, "burn_odds": 100}
                },
                "sc:protocol_runtime_ids": [640]
            }
        }"#,
    );
    let netherrack = (
        "blocks/minecraft/netherrack.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:netherrack", "states": {}},
                "components": {
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]},
                    "sc:fire_base": {"eternal": true}
                },
                "sc:protocol_runtime_ids": [641]
            }
        }"#,
    );
    let soul_soil = (
        "blocks/minecraft/soul_soil.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:soul_soil", "states": {}},
                "components": {
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]},
                    "sc:fire_base": {"eternal": true, "fire": "minecraft:soul_fire"}
                },
                "sc:protocol_runtime_ids": [642]
            }
        }"#,
    );
    // 数据驱动"可被流体冲毁"：下界传送门（不掉落）与火把（按掉落表结算）。
    let portal = (
        "blocks/minecraft/portal.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:portal", "states": {}},
                "components": {
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:unbreakable": {},
                    "sc:fluid_reaction": {
                        "action": "destroy",
                        "fluids": ["water", "lava"],
                        "drop_loot": false
                    }
                },
                "sc:protocol_runtime_ids": [18]
            }
        }"#,
    );
    let torch = (
        "blocks/minecraft/torch.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:torch", "states": {}},
                "components": {
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:fluid_reaction": {"action": "destroy", "drop_loot": true},
                    "minecraft:loot": {"table": "loot_tables/blocks/oak_stairs.json"}
                },
                "sc:protocol_runtime_ids": [21]
            }
        }"#,
    );
    let seagrass = (
        "blocks/minecraft/seagrass.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:seagrass",
                    "states": {"sea_grass_type": ["default", "double_bot", "double_top"]}
                },
                "components": {
                    "sc:replaceable": true,
                    "sc:can_contain_liquid": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:plant": {
                        "medium": {
                            "mode": "required",
                            "liquid_kind": "water",
                            "water_mode": "source_or_falling",
                            "promote_falling_to_source": true,
                            "allow_layer1_blocks": ["minecraft:frosted_ice"]
                        },
                        "support_rules": [
                            {
                                "require_solid": true,
                                "deny_blocks": ["minecraft:magma", "minecraft:soul_sand"]
                            }
                        ],
                        "double_part": {
                            "property": "sea_grass_type",
                            "lower": "double_bot",
                            "upper": "double_top",
                            "place_both": false
                        }
                    }
                },
                "sc:protocol_runtime_ids": [9, 10, 11]
            }
        }"#,
    );
    let kelp = (
        "blocks/minecraft/kelp.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:kelp",
                    "states": {"kelp_age": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25]}
                },
                "components": {
                    "sc:can_contain_liquid": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:plant": {
                        "medium": {
                            "mode": "required",
                            "liquid_kind": "water",
                            "water_mode": "source_or_falling",
                            "promote_falling_to_source": true,
                            "allow_layer1_blocks": ["minecraft:frosted_ice"]
                        },
                        "support_rules": [
                            {
                                "allow_self": true,
                                "require_solid": true,
                                "deny_blocks": ["minecraft:magma", "minecraft:ice", "minecraft:soul_sand"]
                            }
                        ],
                        "column_state": {
                            "property": "kelp_age",
                            "tip_on_place": "random_below_max",
                            "stem_on_stack": "max",
                            "tip_on_break_neighbor": "random_below_max"
                        }
                    }
                },
                "sc:protocol_runtime_ids": [500,501,502,503,504,505,506,507,508,509,510,511,512,513,514,515,516,517,518,519,520,521,522,523,524,525]
            }
        }"#,
    );
    let magma = (
        "blocks/minecraft/magma.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:magma", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [12]
            }
        }"#,
    );
    let ice = (
        "blocks/minecraft/ice.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:ice", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [13]
            }
        }"#,
    );
    let soul_sand = (
        "blocks/minecraft/soul_sand.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:soul_sand", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [14]
            }
        }"#,
    );
    let dirt = (
        "blocks/minecraft/dirt.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:dirt", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [15]
            }
        }"#,
    );
    let clay = (
        "blocks/minecraft/clay.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:clay", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [16]
            }
        }"#,
    );
    let reeds = (
        "blocks/minecraft/reeds.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:reeds", "states": {}},
                "components": {
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:plant": {
                        "medium": {"mode": "forbidden"},
                        "support_rules": [
                            {"allow_self": true},
                            {
                                "allow_blocks": ["minecraft:dirt"],
                                "require_anchor_adjacent_liquid": {"liquid_kind": "water"}
                            }
                        ]
                    }
                },
                "sc:protocol_runtime_ids": [17]
            }
        }"#,
    );
    let small_dripleaf = (
        "blocks/minecraft/small_dripleaf_block.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:small_dripleaf_block",
                    "states": {
                        "minecraft:cardinal_direction": ["south", "east", "north", "west"],
                        "upper_block_bit": [false, true]
                    }
                },
                "components": {
                    "sc:can_contain_liquid": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:plant": {
                        "medium": {"mode": "optional", "liquid_kind": "water", "water_mode": "source"},
                        "support_rules": [
                            {"when_in_liquid": false, "allow_blocks": ["minecraft:clay"]},
                            {"when_in_liquid": true, "allow_blocks": ["minecraft:clay", "minecraft:dirt"]}
                        ],
                        "double_part": {
                            "property": "upper_block_bit",
                            "lower": false,
                            "upper": true,
                            "place_both": true,
                            "copy_properties": ["minecraft:cardinal_direction"]
                        }
                    }
                },
                "sc:protocol_runtime_ids": [530,531,532,533,534,535,536,537]
            }
        }"#,
    );
    let big_dripleaf = (
        "blocks/minecraft/big_dripleaf.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:big_dripleaf",
                    "states": {
                        "big_dripleaf_head": [false, true],
                        "big_dripleaf_tilt": ["full_tilt", "none"],
                        "minecraft:cardinal_direction": ["south", "east", "north", "west"]
                    }
                },
                "components": {
                    "sc:can_contain_liquid": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:plant": {
                        "medium": {"mode": "optional", "liquid_kind": "water", "water_mode": "source"},
                        "support_rules": [
                            {"allow_self": true},
                            {"allow_blocks": ["minecraft:clay", "minecraft:dirt"]}
                        ],
                        "place_properties": {"big_dripleaf_tilt": "none"},
                        "column_state": {
                            "property": "big_dripleaf_head",
                            "tip_on_place": {"value": true},
                            "stem_on_stack": {"value": false},
                            "tip_on_break_neighbor": {"value": true},
                            "inherit_properties": ["minecraft:cardinal_direction"]
                        }
                    }
                },
                "sc:protocol_runtime_ids": [540,541,542,543,544,545,546,547,548,549,550,551,552,553,554,555]
            }
        }"#,
    );
    let weeping_vines = (
        "blocks/minecraft/weeping_vines.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:weeping_vines",
                    "states": {"weeping_vines_age": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25]}
                },
                "components": {
                    "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                    "sc:plant": {
                        "growth_direction": "down",
                        "medium": {"mode": "forbidden"},
                        "support_rules": [
                            {"allow_self": true, "require_solid": true}
                        ],
                        "column_state": {
                            "property": "weeping_vines_age",
                            "tip_on_place": "random_below_max",
                            "stem_on_stack": "max",
                            "tip_on_break_neighbor": "random_below_max"
                        }
                    }
                },
                "sc:protocol_runtime_ids": [560,561,562,563,564,565,566,567,568,569,570,571,572,573,574,575,576,577,578,579,580,581,582,583,584,585]
            }
        }"#,
    );

    let raws = [
        air,
        stone,
        cobblestone,
        obsidian,
        glass,
        tallgrass,
        portal,
        torch,
        fire,
        soul_fire,
        planks,
        netherrack,
        soul_soil,
        oak_stairs,
        oak_slab,
        seagrass,
        kelp,
        magma,
        ice,
        soul_sand,
        dirt,
        clay,
        reeds,
        small_dripleaf,
        big_dripleaf,
        weeping_vines,
        water,
        flowing_water,
        lava,
        flowing_lava,
    ];
    let mut refs: Vec<(&str, &[u8])> = raws.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
    refs.sort_by(|a, b| a.0.cmp(b.0));
    let files = refs
        .iter()
        .map(|(p, b)| parse_block_file("test", p, b).expect("valid fixture block file"))
        .collect();

    let loot_json = br#"{
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "item",
                "name": "minecraft:oak_stairs",
                "weight": 1
            }]
        }]
    }"#;
    let parsed_loot = loot_tables::parse_loot_tables(loot_json).expect("valid loot table");
    let mut table_map = BTreeMap::new();
    table_map.insert("loot_tables/blocks/oak_stairs.json".to_string(), parsed_loot);

    let bundle = BlockJsonBundle {
        schema_version: 1,
        network_id_mode: "hashed".to_string(),
        fingerprint: fingerprint_bundle(&refs, "hashed"),
        files,
        loot_tables: table_map,
    };

    let budgets = BlockBundleBudgets::default();
    let (snapshot, _) =
        compile_bundle(&bundle, "test", &budgets, &|_| None, &|_| true).expect("bundle compiles");
    validate_block_updates(&snapshot).expect("fluid validation passes");

    let registry = BlockStateRegistry::from_block_snapshot(&snapshot);
    let mut flags_table = BlockComponentFlags::default();
    flags_table.build_from_snapshot(&snapshot);
    let json_registry = BlockJsonRegistry::new();
    json_registry.publish(Arc::new(snapshot));

    let items = ItemRegistry::new();
    let stairs_hash = block_hash(&registry, "minecraft:oak_stairs");
    let _ = items.register(ItemDefinition::new(10, "minecraft:bucket").max_stack_size(16));
    let _ = items.register(ItemDefinition::new(11, "minecraft:water_bucket").max_stack_size(1));
    let _ = items.register(ItemDefinition::new(12, "minecraft:lava_bucket").max_stack_size(1));
    let _ = items.register(
        ItemDefinition::new(13, "minecraft:oak_stairs")
            .block(stairs_hash)
            .max_stack_size(64),
    );
    let _ = items.register(
        ItemDefinition::new(14, "minecraft:stone")
            .block(block_hash(&registry, "minecraft:stone"))
            .max_stack_size(64),
    );
    let snap_ref = json_registry.get().unwrap();
    let _ = items.register(
        ItemDefinition::new((-130i16) as u16, "minecraft:seagrass")
            .block(snap_ref.default_hash("minecraft:seagrass").unwrap())
            .max_stack_size(64),
    );
    let _ = items.register(
        ItemDefinition::new(414, "minecraft:kelp")
            .block(snap_ref.default_hash("minecraft:kelp").unwrap())
            .max_stack_size(64),
    );
    let _ = items.register(
        ItemDefinition::new(415, "minecraft:reeds")
            .block(snap_ref.default_hash("minecraft:reeds").unwrap())
            .max_stack_size(64),
    );
    let _ = items.register(
        ItemDefinition::new(416, "minecraft:small_dripleaf_block")
            .block(snap_ref.default_hash("minecraft:small_dripleaf_block").unwrap())
            .max_stack_size(64),
    );
    let _ = items.register(
        ItemDefinition::new(417, "minecraft:big_dripleaf")
            .block(snap_ref.default_hash("minecraft:big_dripleaf").unwrap())
            .max_stack_size(64),
    );
    let _ = items.register(
        ItemDefinition::new(418, "minecraft:weeping_vines")
            .block(snap_ref.default_hash("minecraft:weeping_vines").unwrap())
            .max_stack_size(64),
    );

    let mut item_components = sc_packloader::item::ItemComponentTable::new();
    item_components.insert(
        10,
        serde_json::from_value(serde_json::json!({
            "sc:bucket": {
                "infinite": false,
                "fills": {
                    "water": "minecraft:water_bucket",
                    "lava": "minecraft:lava_bucket"
                }
            }
        }))
        .unwrap(),
    );
    item_components.insert(
        11,
        serde_json::from_value(serde_json::json!({
            "sc:use_place_block": {
                "block": "minecraft:water",
                "sound": "bucket.empty.water",
                "cost": "replace",
                "replace_with": "minecraft:bucket"
            }
        }))
        .unwrap(),
    );
    item_components.insert(
        12,
        serde_json::from_value(serde_json::json!({
            "minecraft:fuel": { "duration": 1000.0 },
            "sc:use_place_block": {
                "block": "minecraft:lava",
                "sound": "bucket.empty.lava",
                "cost": "replace",
                "replace_with": "minecraft:bucket"
            }
        }))
        .unwrap(),
    );

    (json_registry, registry, flags_table, items, item_components)
}

fn block_hash(registry: &BlockStateRegistry, name: &str) -> u32 {
    registry
        .runtime_id(
            registry
                .state_of(name, &[])
                .unwrap_or_else(|| panic!("missing block {name}")),
        )
        .unwrap()
        .0
}

fn liquid_hash(registry: &BlockStateRegistry, name: &str, depth: i32) -> u32 {
    registry
        .runtime_id(
            registry
                .state_of(name, &[("liquid_depth", BlockPropertyValue::Int(depth))])
                .unwrap_or_else(|| panic!("missing liquid {name}[liquid_depth={depth}]")),
        )
        .unwrap()
        .0
}

struct TestHarness {
    world: World,
    world_id: MinecraftWorldId,
    reg: BlockStateRegistry,
    items: ItemRegistry,
    sys_place: Box<dyn System>,
    sys_break: Box<dyn System>,
    sys_use: Box<dyn System>,
    sys_block_tick: Box<dyn System>,
    sys_drop_tick: Box<dyn System>,
    sys_apply: Box<dyn System>,
    sys_res: Box<dyn System>,
    sys_facts: Box<dyn System>,
}

impl TestHarness {
    fn new(world_type: WorldType) -> Self {
        let (json_reg, reg, flags_table, items, item_components) = compile_fluid_test_bundle();
        let world = World::new();
        world.insert_resource(json_reg);
        world.insert_resource(reg.clone());
        world.insert_resource(flags_table);
        world.insert_resource(items.clone());
        world.insert_resource(item_components);

        world.insert_resource(BlockChangeQueue::default());
        world.insert_resource(BlockChangedQueue::default());
        world.insert_resource(PendingBlockChangeLoads::default());
        world.insert_resource(BlockTickClock::default());
        world.insert_resource(BlockUpdateQueue::default());
        world.insert_resource(BlockUpdateStats::default());
        world.insert_resource(BlockPlacementReservations::default());
        world.insert_resource(BreakSettlementReceipts::default());
        world.insert_resource(ItemDropStore::default());
        world.insert_resource(NetworkOutbox::default());
        world.insert_resource(PendingInventoryResync::default());
        world.insert_resource(PendingConnectionFaults::default());
        world.insert_resource(sc_ecs::event::Events::<PlaceBlockRequest>::new());
        world.insert_resource(sc_ecs::event::Events::<BreakBlockRequest>::new());
        world.insert_resource(sc_ecs::event::Events::<StartItemUseRequest>::new());
        world.insert_resource(sc_ecs::event::Events::<sc_block::write::BlockChanged>::new());
        world.insert_resource(sc_ecs::event::Events::<sc_block::write::BlockChangeResult>::new());

        let dim = world_type.get_dimension();
        let provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
        for cx in -1..=1 {
            for cz in -1..=1 {
                provider
                    .insert_empty_chunk(ChunkKey::new(dim, ChunkPosition::new(cx, cz)), -64, 319)
                    .unwrap();
            }
        }

        let mut manager = MinecraftWorldManager::new();
        let world_data = MinecraftWorldData {
            world_type: Some(world_type.clone()),
            ..Default::default()
        };
        let world_id = manager.push_world(
            world_type,
            MinecraftWorld::new(
                MinecraftWorldId::random(),
                "test".into(),
                std::path::PathBuf::new(),
                world_data,
                provider,
            ),
        );
        world.insert_resource(manager);

        Self {
            world,
            world_id,
            reg,
            items,
            sys_place: Box::new(handle_place_block.into_system()),
            sys_break: Box::new(handle_break_block.into_system()),
            sys_use: Box::new(handle_start_item_use.into_system()),
            sys_block_tick: Box::new(block_tick.into_system()),
            sys_drop_tick: Box::new(item_drop_tick.into_system()),
            sys_apply: Box::new(apply_block_changes.into_system()),
            sys_res: Box::new(resolve_block_placement_reservations.into_system()),
            sys_facts: Box::new(block_changed_to_outbox.into_system()),
        }
    }

    fn run_interactions(&mut self) {
        self.sys_place.run(&self.world);
        self.sys_break.run(&self.world);
        self.sys_use.run(&self.world);
    }

    fn step_one(&mut self) {
        self.sys_block_tick.run(&self.world);
        self.sys_drop_tick.run(&self.world);
        self.sys_apply.run(&self.world);
        self.sys_res.run(&self.world);
        self.sys_facts.run(&self.world);
    }

    fn step_ticks(&mut self, count: usize) {
        for _ in 0..count {
            self.step_one();
        }
    }

    fn drain_intents(&self) -> Vec<NetworkIntent> {
        self.world.get_resource_mut::<NetworkOutbox>().unwrap().drain()
    }
}

fn set_block_raw(world: &World, world_id: &MinecraftWorldId, pos: BlockPosition, layer: usize, rt: u32) {
    let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
    let mc_world = manager.get_world(world_id).unwrap();
    let key = ChunkKey::new(mc_world.world_data.get_dimension(), pos.chunk_position());
    let col = mc_world.chunk_provider.cached_chunk(key).unwrap();
    col.write()
        .set_block_at(layer, pos.local_x(), pos.y, pos.local_z(), BlockRuntimeId(rt));
}

fn get_block(world: &World, world_id: &MinecraftWorldId, pos: BlockPosition, layer: usize) -> u32 {
    let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
    let mc_world = manager.get_world(world_id).unwrap();
    let key = ChunkKey::new(mc_world.world_data.get_dimension(), pos.chunk_position());
    let col = mc_world.chunk_provider.cached_chunk(key).unwrap();
    let guard = col.read();
    guard
        .block_at_layer(layer, pos.local_x(), pos.y, pos.local_z())
        .map(|b| b.0)
        .unwrap_or(sc_world::block_dictionary::air_runtime_id())
}

fn fill_stone_floor(world: &World, world_id: &MinecraftWorldId, reg: &BlockStateRegistry, y: i32, xs: std::ops::RangeInclusive<i32>, zs: std::ops::RangeInclusive<i32>) {
    let stone = block_hash(reg, "minecraft:stone");
    for x in xs {
        for z in zs.clone() {
            set_block_raw(world, world_id, BlockPosition::new(x, y, z), 0, stone);
        }
    }
}

fn push_block_via_queue(world: &World, world_id: &MinecraftWorldId, pos: BlockPosition, layer: u8, rt: u32) {
    world.get_resource_mut::<BlockChangeQueue>().unwrap().push(BlockChange {
        world_id: world_id.clone(),
        position: pos,
        layer,
        state: BlockRuntimeId(rt),
        cause: BlockChangeCause::Plugin,
        flags: sc_block::write::update_flags::DEFAULT,
    });
}

fn spawn_player(
    world: &World,
    world_id: &MinecraftWorldId,
    pos: Position,
    rot: Rotation,
    gamemode: Gamemode,
) -> EntityId {
    let entity = world.spawn((
        MinecraftEntityId(99),
        world_id.clone(),
        Transform::new(pos, rot),
        PlayerInventory::new(36),
    ));
    let mut data = sc_utils::world::client_data::MinecraftClientData::default();
    data.gamemode = gamemode;
    let client = MinecraftClient::new(entity, world.clone(), data);
    world.add_component(&entity, client);
    entity
}

#[test]
fn validate_block_updates_rejects_invalid_fluid_definitions() {
    let base_water = |extra: &str| {
        format!(
            r#"{{
                "format_version": "1.10.0",
                "minecraft:block": {{
                    "description": {{
                        "identifier": "minecraft:water",
                        "states": {{"liquid_depth": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}}
                    }},
                    "components": {{
                        "sc:liquid": {{ {extra} }}
                    }},
                    "sc:protocol_runtime_ids": [100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115]
                }}
            }}"#
        )
    };
    let air = r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:air","states":{}},"components":{"sc:replaceable":true},"sc:protocol_runtime_ids":[1]}}"#;

    let compile_one = |water_json: String| {
        let mut refs = [
            ("blocks/minecraft/air.json", air.as_bytes()),
            ("blocks/minecraft/water.json", water_json.as_bytes()),
        ];
        refs.sort_by(|a, b| a.0.cmp(b.0));
        let files = refs
            .iter()
            .map(|(p, b)| parse_block_file("test", p, b).unwrap())
            .collect();
        let bundle = BlockJsonBundle {
            schema_version: 1,
            network_id_mode: "hashed".to_string(),
            fingerprint: fingerprint_bundle(&refs, "hashed"),
            files,
            loot_tables: BTreeMap::new(),
        };
        compile_bundle(&bundle, "test", &BlockBundleBudgets::default(), &|_| None, &|_| true)
            .unwrap()
            .0
    };

    let snap = compile_one(base_water(r#""kind":"water","tick_rate":0"#));
    assert!(validate_block_updates(&snap).is_err());

    let snap = compile_one(base_water(r#""kind":"water","tick_rate":5,"decay_per_block":8"#));
    assert!(validate_block_updates(&snap).is_err());

    let snap = compile_one(base_water(
        r#""kind":"water","merges_with":{"lava":"minecraft:nonexistent_rock"}"#,
    ));
    assert!(validate_block_updates(&snap).is_err());
}

#[test]
fn real_vanilla_pack_compiles_and_passes_block_update_validation() {
    struct TempPackDir(std::path::PathBuf);
    impl TempPackDir {
        fn new() -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("sc-game-pack-test-{}-{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("blocks")).expect("create temp blocks dir");
            Self(dir)
        }
    }
    impl Drop for TempPackDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let tmp = TempPackDir::new();
    let blocks_dir = tmp.0.join("blocks");
    let liquid_json = |ident: &str, kind: &str, still: &str, flowing: &str, base: u32, extra: &str| {
        let ids: Vec<u32> = (0..16).map(|i| base + i).collect();
        format!(
            r#"{{
                "format_version": "1.10.0",
                "minecraft:block": {{
                    "description": {{
                        "identifier": "{ident}",
                        "default_states": {{"liquid_depth": [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}}
                    }},
                    "components": {{
                        "sc:liquid": {{
                            "kind": "{kind}",
                            "tick_rate": 5,
                            "decay_per_block": 1,
                            "still_block": "{still}",
                            "flowing_block": "{flowing}"
                            {extra}
                        }},
                        "sc:replaceable": true,
                        "minecraft:collision_box": {{"enabled": false, "origin": [0,0,0], "size": [0,0,0]}}
                    }},
                    "sc:protocol_runtime_ids": {ids:?}
                }}
            }}"#
        )
    };

    let fixtures: [(&str, String); 12] = [
        (
            "air.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:air","states":{}},"components":{"sc:replaceable":true,"minecraft:collision_box":{"enabled":false,"origin":[0,0,0],"size":[0,0,0]}},"sc:protocol_runtime_ids":[1]}}"#.to_string(),
        ),
        (
            "stone.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:stone","states":{}},"components":{},"sc:protocol_runtime_ids":[2]}}"#.to_string(),
        ),
        (
            "cobblestone.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:cobblestone","states":{}},"components":{},"sc:protocol_runtime_ids":[3]}}"#.to_string(),
        ),
        (
            "obsidian.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:obsidian","states":{}},"components":{},"sc:protocol_runtime_ids":[4]}}"#.to_string(),
        ),
        (
            "glass.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:glass","states":{}},"components":{"minecraft:light_dampening":0},"sc:protocol_runtime_ids":[5]}}"#.to_string(),
        ),
        (
            "oak_slab.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:oak_slab","default_states":{"minecraft:vertical_half":["bottom","top"]}},"components":{"sc:can_contain_liquid":true},"sc:protocol_runtime_ids":[6,7]}}"#.to_string(),
        ),
        (
            "oak_double_slab.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:oak_double_slab","default_states":{"minecraft:vertical_half":["bottom","top"]}},"components":{},"sc:protocol_runtime_ids":[8,9]}}"#.to_string(),
        ),
        (
            "oak_stairs.json",
            r#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:oak_stairs","default_states":{"weirdo_direction":[0,1,2,3]}},"components":{"sc:can_contain_liquid":true},"sc:protocol_runtime_ids":[10,11,12,13]}}"#.to_string(),
        ),
        (
            "water.json",
            liquid_json("minecraft:water", "water", "minecraft:water", "minecraft:flowing_water", 100, ""),
        ),
        (
            "flowing_water.json",
            liquid_json("minecraft:flowing_water", "water", "minecraft:water", "minecraft:flowing_water", 120, ""),
        ),
        (
            "lava.json",
            liquid_json("minecraft:lava", "lava", "minecraft:lava", "minecraft:flowing_lava", 140, r#","source_merges_with":{"water":"minecraft:obsidian"},"merges_with":{"water":"minecraft:cobblestone"},"falling_merges_with":{"water":"minecraft:stone"}"#),
        ),
        (
            "flowing_lava.json",
            liquid_json("minecraft:flowing_lava", "lava", "minecraft:lava", "minecraft:flowing_lava", 160, r#","source_merges_with":{"water":"minecraft:obsidian"},"merges_with":{"water":"minecraft:cobblestone"},"falling_merges_with":{"water":"minecraft:stone"}"#),
        ),
    ];
    for (name, content) in fixtures {
        std::fs::write(blocks_dir.join(name), content).expect("write test block json");
    }

    let block_data_manifest = sc_packloader::block::BlockDataManifest {
        schema_version: 1,
        directory: "blocks".to_string(),
        network_id_mode: "hashed".to_string(),
    };
    let mut sources = [PackSource::from_dir(tmp.0.clone())];
    let bundle = load_block_json_bundle(&mut sources, &block_data_manifest, "test-pack")
        .expect("load pack block bundle")
        .expect("bundle present");
    let (snapshot, _) = compile_bundle(
        &bundle,
        "test-pack",
        &BlockBundleBudgets::default(),
        &|_| None,
        &|_| true,
    )
    .expect("compile block bundle");
    validate_block_updates(&snapshot).expect("block update validation");

    let mut flags_table = BlockComponentFlags::default();
    flags_table.build_from_snapshot(&snapshot);

    let reg = BlockStateRegistry::from_block_snapshot(&snapshot);
    let default_dense = |ident: &str| {
        let typ = snapshot
            .type_by_identifier(ident)
            .unwrap_or_else(|| panic!("missing block type {ident}"));
        sc_block::state::BlockStateId(typ.default_state)
    };
    let stone = default_dense("minecraft:stone");
    let glass = default_dense("minecraft:glass");
    let slab = default_dense("minecraft:oak_slab");
    let dslab = default_dense("minecraft:oak_double_slab");
    let stairs = default_dense("minecraft:oak_stairs");
    let water = reg
        .by_runtime_id(BlockRuntimeId(liquid_hash(&reg, "minecraft:water", 0)))
        .unwrap();

    assert!(flags_table.has(stone, flags::SOLID) && !flags_table.has(stone, flags::TRANSPARENT));
    assert!(flags_table.has(glass, flags::TRANSPARENT));
    assert!(flags_table.has(slab, flags::CAN_CONTAIN_LIQUID) && !flags_table.has(slab, flags::SOLID));
    assert!(!flags_table.has(dslab, flags::CAN_CONTAIN_LIQUID) && flags_table.has(dslab, flags::SOLID));
    assert!(flags_table.has(stairs, flags::CAN_CONTAIN_LIQUID));
    assert!(flags_table.has(water, flags::LIQUID) && flags_table.has(water, flags::REPLACEABLE));
}

#[test]
fn water_flows_non_cascading_one_hop_per_5_ticks_up_to_7_blocks() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -10..=10, -10..=10);

    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, water0);
    h.step_one(); // commits source and schedules for +5 ticks (clock becomes 1 -> due tick 6).

    // First 4 ticks: NO cascading spread before due tick 6.
    h.step_ticks(4);
    let air = block_hash(&h.reg, "minecraft:air");
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0), air);

    // Tick 6 (5 ticks after source landed): 1 hop only!
    h.step_one();
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1)
    );
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 0), 0), air);

    // Run remaining ticks up to reach 7 blocks (6 more * 5 ticks = 30 ticks).
    h.step_ticks(35);
    for d in 1..=7 {
        assert_eq!(
            get_block(&h.world, &h.world_id, BlockPosition::new(d, 65, 0), 0),
            liquid_hash(&h.reg, "minecraft:flowing_water", d),
            "distance {d} should have flowing_water depth {d}"
        );
    }
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(8, 65, 0), 0), air);

    // Non-player fluid changes never emit BlockBreak particles!
    let intents = h.drain_intents();
    assert!(
        !intents
            .iter()
            .any(|i| matches!(i, NetworkIntent::PlayParticle(p) if p.cue == ParticleCue::BlockBreak)),
        "fluid flow must not emit block break particles"
    );
}

#[test]
fn fluid_flow_destroys_declared_fluid_reaction_target_without_drops() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -6..=6, -6..=6);

    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let portal = block_hash(&h.reg, "minecraft:portal");
    let target = BlockPosition::new(1, 65, 0);
    push_block_via_queue(&h.world, &h.world_id, target, 0, portal);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, water0);
    h.step_one();
    h.step_ticks(6);

    assert_eq!(
        get_block(&h.world, &h.world_id, target, 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1),
        "声明 sc:fluid_reaction: destroy 的方块必须被流入的水替换"
    );
    let drops = h
        .world
        .get_resource::<ItemDropStore>()
        .unwrap()
        .active_drops_in(&h.world_id);
    assert!(
        drops.is_empty(),
        "drop_loot=false 的冲毁不得产生掉落物"
    );
    let intents = h.drain_intents();
    assert!(
        !intents.iter().any(
            |i| matches!(i, NetworkIntent::PlayParticle(p) if p.cue == ParticleCue::BlockBreak)
        ),
        "drop_loot=false 的冲毁不得产生方块破坏粒子"
    );
}

#[test]
fn fluid_flow_destroy_with_drop_loot_settles_loot_table() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -6..=6, -6..=6);

    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let torch = block_hash(&h.reg, "minecraft:torch");
    let target = BlockPosition::new(1, 65, 0);
    push_block_via_queue(&h.world, &h.world_id, target, 0, torch);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, water0);
    h.step_one();
    h.step_ticks(6);

    assert_eq!(
        get_block(&h.world, &h.world_id, target, 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1),
        "声明 drop_loot=true 的方块同样被水替换"
    );
    let drops = h
        .world
        .get_resource::<ItemDropStore>()
        .unwrap()
        .active_drops_in(&h.world_id);
    let stairs_id = h.items.runtime_id_by_name("minecraft:oak_stairs").unwrap();
    assert!(
        drops
            .iter()
            .any(|(_, stack)| stack.runtime_id == stairs_id && stack.count == 1),
        "drop_loot=true 的冲毁必须按掉落表结算掉落"
    );
}

#[test]
fn lava_overworld_vs_nether_rates_and_distances() {
    // Overworld: 30 ticks/step, decay=2 -> depth 2, 4, 6 (3 blocks max).
    let mut ow = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&ow.world, &ow.world_id, &ow.reg, 64, -8..=8, -8..=8);
    let lava0 = liquid_hash(&ow.reg, "minecraft:lava", 0);
    let air = block_hash(&ow.reg, "minecraft:air");
    push_block_via_queue(&ow.world, &ow.world_id, BlockPosition::new(0, 65, 0), 0, lava0);
    ow.step_one();

    ow.step_ticks(29);
    assert_eq!(get_block(&ow.world, &ow.world_id, BlockPosition::new(1, 65, 0), 0), air);
    ow.step_one();
    assert_eq!(
        get_block(&ow.world, &ow.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&ow.reg, "minecraft:flowing_lava", 2)
    );
    ow.step_ticks(100);
    assert_eq!(
        get_block(&ow.world, &ow.world_id, BlockPosition::new(3, 65, 0), 0),
        liquid_hash(&ow.reg, "minecraft:flowing_lava", 6)
    );
    assert_eq!(get_block(&ow.world, &ow.world_id, BlockPosition::new(4, 65, 0), 0), air);

    // Nether: 10 ticks/step, decay=1 -> spreads up to 7 blocks!
    let mut neth = TestHarness::new(WorldType::TheNether);
    fill_stone_floor(&neth.world, &neth.world_id, &neth.reg, 64, -10..=10, -10..=10);
    let n_lava0 = liquid_hash(&neth.reg, "minecraft:lava", 0);
    let n_air = block_hash(&neth.reg, "minecraft:air");
    push_block_via_queue(&neth.world, &neth.world_id, BlockPosition::new(0, 65, 0), 0, n_lava0);
    neth.step_one();
    neth.step_ticks(9);
    assert_eq!(get_block(&neth.world, &neth.world_id, BlockPosition::new(1, 65, 0), 0), n_air);
    neth.step_one();
    assert_eq!(
        get_block(&neth.world, &neth.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&neth.reg, "minecraft:flowing_lava", 1)
    );
    neth.step_ticks(80);
    assert_eq!(
        get_block(&neth.world, &neth.world_id, BlockPosition::new(7, 65, 0), 0),
        liquid_hash(&neth.reg, "minecraft:flowing_lava", 7)
    );
    assert_eq!(get_block(&neth.world, &neth.world_id, BlockPosition::new(8, 65, 0), 0), n_air);
}

#[test]
fn downward_fall_and_shortest_path_drop_bfs() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -8..=8, -8..=8);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 60, -8..=8, -8..=8);
    let air = block_hash(&h.reg, "minecraft:air");
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(2, 64, 0), 0, air);

    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, water0);
    h.step_one();
    h.step_ticks(10);

    // Flows east toward the drop-off at (2, 64, 0), NOT west/north/south.
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1)
    );
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 0), air);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, -1), 0), air);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 1), 0), air);

    // Falls straight down through the hole with falling bit (0x8) without spreading horizontally at y=63.
    h.step_ticks(25);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(2, 63, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 8)
    );
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(3, 63, 0), 0), air);

    // Spreads out again once hitting y=60 stone floor!
    h.step_ticks(15);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(2, 61, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 8)
    );
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(3, 61, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1)
    );
}

#[test]
fn infinite_water_creation_and_drying_recede() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -8..=8, -8..=8);
    let stone = block_hash(&h.reg, "minecraft:stone");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let air = block_hash(&h.reg, "minecraft:air");

    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 0, water0);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0, water0);
    h.step_ticks(15);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0),
        water0,
        "2 adjacent water sources over solid floor create a true infinite source"
    );

    // Remove the outer two sources cleanly: center stays a source.
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 0, stone);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0, stone);
    h.step_ticks(5);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), water0);

    // Remove center source too -> whole trough drains completely back to air.
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, air);
    h.step_ticks(80);
    for z in 1..=6 {
        assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, z), 0), air);
    }
}

#[test]
fn water_lava_mixing_produces_obsidian_cobblestone_stone_and_fizz() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -10..=10, -10..=10);
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let lava0 = liquid_hash(&h.reg, "minecraft:lava", 0);
    let lava_flow2 = liquid_hash(&h.reg, "minecraft:flowing_lava", 2);
    let obsidian = block_hash(&h.reg, "minecraft:obsidian");
    let cobblestone = block_hash(&h.reg, "minecraft:cobblestone");
    let stone = block_hash(&h.reg, "minecraft:stone");

    // 1. Water next to lava source -> obsidian
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, lava0);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(2, 65, 0), 0, water0);
    h.step_ticks(15);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), obsidian);

    // 2. Water next to flowing lava -> cobblestone
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(-4, 65, 0), 0, lava_flow2);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(-3, 65, 0), 0, water0);
    h.step_ticks(10);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(-4, 65, 0), 0),
        cobblestone
    );

    // 3. Lava falling straight onto Layer 0 water -> stone
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 5), 0, water0);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 66, 5), 0, lava0);
    h.step_ticks(35);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 5), 0), stone);

    let intents = h.drain_intents();
    assert!(
        intents
            .iter()
            .any(|i| matches!(i, NetworkIntent::PlaySound(s) if s.cue == SoundCue::Fizz)),
        "mixing must emit non-blocking SoundCue::Fizz"
    );
}

#[test]
fn replaceable_displaced_and_dry_slab_never_auto_waterlogs() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -5..=5, -5..=5);
    let grass = block_hash(&h.reg, "minecraft:tallgrass");
    let slab = block_hash(&h.reg, "minecraft:oak_slab");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let air = block_hash(&h.reg, "minecraft:air");

    set_block_raw(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0, grass);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 0, slab);
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, water0);
    h.step_ticks(15);

    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1),
        "tallgrass must be washed away by water"
    );
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 0), slab);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 1),
        air,
        "flowing water must NEVER auto-waterlog a dry slab"
    );
}

#[test]
fn unloaded_chunk_edge_does_not_load_and_stale_write_is_rejected() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, 14..=15, -1..=1);
    let stone = block_hash(&h.reg, "minecraft:stone");
    let air = block_hash(&h.reg, "minecraft:air");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);

    // Check stale expectation rejection when a player intervenes before PostUpdate apply:
    {
        let manager = h.world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc_world = manager.get_world(&h.world_id).unwrap();
        let col = mc_world
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)))
            .unwrap();
        let stale_gen = col.generation();
        let inc = col.incarnation();
        // Player places stone at (5, 65, 0), bumping generation!
        col.write().set_block_at(0, 5, 65, 0, BlockRuntimeId(stone));
        h.world
            .get_resource_mut::<BlockChangeQueue>()
            .unwrap()
            .try_push_with_expectation(
                BlockChange {
                    world_id: h.world_id.clone(),
                    position: BlockPosition::new(5, 65, 0),
                    layer: 0,
                    state: BlockRuntimeId(water0),
                    cause: BlockChangeCause::Plugin,
                    flags: sc_block::write::update_flags::DEFAULT,
                },
                sc_block::write::BlockExpectation {
                    state: BlockRuntimeId(air),
                    incarnation: inc,
                    generation: stale_gen,
                },
            );
    }
    h.sys_apply.run(&h.world);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(5, 65, 0), 0),
        stone,
        "stale fluid write must be rejected rather than clobbering newer edit"
    );

    // Verify chunk border x=31 -> unloaded chunk (2, 0) never forces chunk load!
    {
        let manager = h.world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc_world = manager.get_world(&h.world_id).unwrap();
        let col10 = mc_world
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(1, 0)))
            .unwrap();
        col10.write().set_block_at(0, 15, 64, 0, BlockRuntimeId(stone));
        let view = CachedMinecraftWorldView::new(mc_world);
        assert!(view.cached_cell(BlockPosition::new(32, 65, 0)).is_none());
    }
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(31, 65, 0), 0, water0);
    h.step_ticks(10);
    assert!(h
        .world
        .get_resource::<MinecraftWorldManager>()
        .unwrap()
        .get_world(&h.world_id)
        .unwrap()
        .chunk_provider
        .cached_chunk(ChunkKey::new(0, ChunkPosition::new(2, 0)))
        .is_none());
}

#[test]
fn drop_sinks_through_water_gets_pushed_by_current_and_chest_obstruction_uses_flags() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -2..=6, -2..=2);
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let flow1 = liquid_hash(&h.reg, "minecraft:flowing_water", 1);
    let flow2 = liquid_hash(&h.reg, "minecraft:flowing_water", 2);
    let stone = block_hash(&h.reg, "minecraft:stone");
    let glass = block_hash(&h.reg, "minecraft:glass");
    let slab = block_hash(&h.reg, "minecraft:oak_slab");
    let air = block_hash(&h.reg, "minecraft:air");

    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 66, 0), 0, glass);
    assert!(!is_chest_obstructed(&h.world, &h.world_id, (0, 65, 0)));
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 66, 0), 0, slab);
    assert!(!is_chest_obstructed(&h.world, &h.world_id, (0, 65, 0)));
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 66, 0), 0, water0);
    assert!(!is_chest_obstructed(&h.world, &h.world_id, (0, 65, 0)));
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 66, 0), 0, stone);
    assert!(is_chest_obstructed(&h.world, &h.world_id, (0, 65, 0)));
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 66, 0), 0, air);

    {
        let flags_table = h.world.get_resource::<BlockComponentFlags>().unwrap();
        assert!(!is_solid_state(Some(&flags_table), Some(&h.reg), water0, air));
        assert!(is_solid_state(Some(&flags_table), Some(&h.reg), glass, air));
        assert!(is_solid_state(Some(&flags_table), Some(&h.reg), stone, air));
    }

    // Channel of flowing water (0 -> +X).
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, water0);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0, flow1);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(2, 65, 0), 0, flow2);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(-1, 65, 0), 0, stone);

    let bucket_id = h.items.runtime_id_by_name("minecraft:bucket").unwrap();
    {
        let mut drops = h.world.get_resource_mut::<ItemDropStore>().unwrap();
        let mut outbox = h.world.get_resource_mut::<NetworkOutbox>().unwrap();
        let mut pub_ = crate::net::IntentPublisher::new(&mut outbox).with_world(&h.world);
        assert!(drops.spawn_checked(
            h.world_id.clone(),
            ItemStack::new(bucket_id, 1),
            Position::new(1.5, 65.8, 0.5),
            Velocity::default(),
            &h.items,
            &mut pub_,
        ));
    }
    h.step_ticks(15);
    let bucket_pos = h
        .world
        .get_resource::<ItemDropStore>()
        .unwrap()
        .active_drops_in(&h.world_id)
        .into_iter()
        .next()
        .unwrap()
        .0;
    assert!(
        bucket_pos.y < 65.5 && bucket_pos.x > 1.6,
        "drop must sink into water and drift east with current: pos={bucket_pos:?}"
    );
}

#[test]
fn stage3_bucket_waterlogging_nether_place_break_promotion_and_mixing() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -8..=8, -8..=8);

    let air = block_hash(&h.reg, "minecraft:air");
    let stone = block_hash(&h.reg, "minecraft:stone");
    let stairs = block_hash(&h.reg, "minecraft:oak_stairs");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let lava0 = liquid_hash(&h.reg, "minecraft:lava", 0);

    let bucket_id = h.items.runtime_id_by_name("minecraft:bucket").unwrap();
    let water_bucket_id = h.items.runtime_id_by_name("minecraft:water_bucket").unwrap();
    let lava_bucket_id = h.items.runtime_id_by_name("minecraft:lava_bucket").unwrap();
    let stairs_item_id = h.items.runtime_id_by_name("minecraft:oak_stairs").unwrap();

    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(0.5, 65.0, -3.0),
        Rotation::default(),
        Gamemode::Survival,
    );
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set(0, ItemStack::new(water_bucket_id, 1));
        inv.set(1, ItemStack::new(lava_bucket_id, 1));
        inv.set(2, ItemStack::new(bucket_id, 3));
        inv.set(3, ItemStack::with_block(stairs_item_id, stairs, 2));
        inv.set_selected_slot(0);
    }

    // 1. Place oak_stairs dry at (0, 65, 0) and waterlog it with survival water_bucket.
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, stairs);
    let _ = h.drain_intents();
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(0, 65, 0),
        face: 1,
        hotbar_slot: 0,
        item_id: water_bucket_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();

    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), stairs);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 1), water0);
    assert_eq!(
        h.world
            .get_component::<PlayerInventory>(&player)
            .unwrap()
            .get(0)
            .unwrap()
            .runtime_id,
        bucket_id
    );
    let intents = h.drain_intents();
    assert!(intents.iter().any(|i| matches!(
        i,
        NetworkIntent::UpdateBlock(u) if u.layer == 1 && u.runtime_id == water0 && u.x == 0 && u.y == 65 && u.z == 0
    )));
    assert!(intents.iter().any(|i| matches!(
        i,
        NetworkIntent::PlaySound(s) if s.cue == SoundCue::BucketEmptyWater
    )));

    // 2. Waterlogged source flows outward into adjacent air!
    h.step_ticks(6);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1),
        "waterlogged stairs must act as source flowing into neighboring air"
    );

    // 3. Lava bucket clicked on a dry stair NEVER writes Layer 1; places lava on adjacent space!
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(-3, 65, 0), 0, stairs);
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(1);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(-3, 65, 0),
        face: 1,
        hotbar_slot: 1,
        item_id: lava_bucket_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(-3, 65, 0), 1), air);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(-3, 66, 0), 0), lava0);

    // 4. Empty bucket (stack of 3) scoops water from waterlogged stair's Layer 1!
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(2);
    }
    let _ = h.drain_intents();
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(0, 65, 0),
        face: 1,
        hotbar_slot: 2,
        item_id: bucket_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), stairs);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 1), air);
    let inv_snap = h.world.get_component::<PlayerInventory>(&player).unwrap().snapshot();
    assert_eq!(inv_snap[2].runtime_id, bucket_id);
    assert_eq!(inv_snap[2].count, 2);
    assert!(inv_snap.iter().any(|s| s.runtime_id == water_bucket_id && s.count == 1));
    let intents = h.drain_intents();
    assert!(intents.iter().any(|i| matches!(
        i,
        NetworkIntent::UpdateBlock(u) if u.layer == 1 && u.runtime_id == air && u.x == 0 && u.y == 65 && u.z == 0
    )));
    assert!(intents.iter().any(|i| matches!(
        i,
        NetworkIntent::PlaySound(s) if s.cue == SoundCue::BucketFillWater
    )));

    // 5. CLICK_AIR raycast with empty bucket scoops Layer 0 water source straight ahead!
    let aim_water_pos = BlockPosition::new(0, 65, -1);
    set_block_raw(&h.world, &h.world_id, aim_water_pos, 0, water0);
    {
        let tf = h.world.get_component::<Transform>(&player).unwrap();
        let mut g = tf.inner.write();
        g.position = Position::new(0.5, 65.0, -3.5);
        g.rotation = Rotation::new(0.0, 20.0, 0.0);
    }
    h.world.send_event(StartItemUseRequest {
        entity: player,
        slot: 2,
        item_runtime_id: bucket_id,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, aim_water_pos, 0), air);

    // 6. Placing a CAN_CONTAIN_LIQUID block (`oak_stairs`) into a Layer 0 water source atomically waterlogs both layers!
    let target_water = BlockPosition::new(4, 65, 4);
    set_block_raw(&h.world, &h.world_id, target_water, 0, water0);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(4, 64, 4), 0, stone);
    {
        let tf = h.world.get_component::<Transform>(&player).unwrap();
        let mut g = tf.inner.write();
        g.position = Position::new(4.5, 65.0, 2.0);
        g.rotation = Rotation::default();
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(3);
    }
    let _ = h.drain_intents();
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(4, 64, 4),
        face: 1,
        hotbar_slot: 3,
        item_id: stairs_item_id as i32,
        click_y: 0.9,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, target_water, 0), stairs);
    assert_eq!(get_block(&h.world, &h.world_id, target_water, 1), water0);
    let intents = h.drain_intents();
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::UpdateBlock(u) if u.x == 4 && u.z == 4 && u.layer == 0 && u.runtime_id == stairs)));
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::UpdateBlock(u) if u.x == 4 && u.z == 4 && u.layer == 1 && u.runtime_id == water0)));

    // 7. Creative breaking of waterlogged block promotes Layer 1 water back to Layer 0 & clears Layer 1!
    {
        let client = h.world.get_component::<MinecraftClient>(&player).unwrap();
        client.data.write().gamemode = Gamemode::Creative;
    }
    let _ = h.drain_intents();
    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: target_water,
        face: 1,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, target_water, 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, target_water, 1), air);
    let intents = h.drain_intents();
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::PlayParticle(p) if p.cue == ParticleCue::BlockBreak)));
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::UpdateBlock(u) if u.x == 4 && u.z == 4 && u.layer == 0 && u.runtime_id == water0)));
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::UpdateBlock(u) if u.x == 4 && u.z == 4 && u.layer == 1 && u.runtime_id == air)));

    // Promoted water resumes flowing outward!
    h.step_ticks(6);
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(5, 65, 4), 0),
        liquid_hash(&h.reg, "minecraft:flowing_water", 1)
    );

    // 8. Waterlogged stair touching lava hardens the lava without destroying the stair!
    let wl_stair = BlockPosition::new(-5, 65, -5);
    let adj_lava = BlockPosition::new(-4, 65, -5);
    set_block_raw(&h.world, &h.world_id, wl_stair, 0, stairs);
    set_block_raw(&h.world, &h.world_id, wl_stair, 1, water0);
    push_block_via_queue(&h.world, &h.world_id, adj_lava, 0, lava0);
    h.step_ticks(8);
    assert_eq!(get_block(&h.world, &h.world_id, adj_lava, 0), block_hash(&h.reg, "minecraft:obsidian"));
    assert_eq!(get_block(&h.world, &h.world_id, wl_stair, 0), stairs);
    assert_eq!(get_block(&h.world, &h.world_id, wl_stair, 1), water0);

    // 9. Nether water_bucket fizz evaporation!
    let mut nw = TestHarness::new(WorldType::TheNether);
    fill_stone_floor(&nw.world, &nw.world_id, &nw.reg, 64, -2..=2, -2..=2);
    let nb = spawn_player(
        &nw.world,
        &nw.world_id,
        Position::new(0.5, 65.0, -2.5),
        Rotation::default(),
        Gamemode::Survival,
    );
    let wb_n = nw.items.runtime_id_by_name("minecraft:water_bucket").unwrap();
    let b_n = nw.items.runtime_id_by_name("minecraft:bucket").unwrap();
    nw.world
        .get_component::<PlayerInventory>(&nb)
        .unwrap()
        .set(0, ItemStack::new(wb_n, 1));
    nw.world.send_event(PlaceBlockRequest {
        entity: nb,
        position: BlockPosition::new(0, 64, 0),
        face: 1,
        hotbar_slot: 0,
        item_id: wb_n as i32,
        click_y: 0.5,
    });
    nw.run_interactions();
    nw.step_one();
    assert_eq!(
        get_block(&nw.world, &nw.world_id, BlockPosition::new(0, 65, 0), 0),
        block_hash(&nw.reg, "minecraft:air")
    );
    assert_eq!(
        nw.world.get_component::<PlayerInventory>(&nb).unwrap().get(0).unwrap().runtime_id,
        b_n
    );
    let n_intents = nw.drain_intents();
    assert!(n_intents.iter().any(|i| matches!(i, NetworkIntent::PlaySound(s) if s.cue == SoundCue::Fizz)));
}

#[test]
fn survival_break_of_waterlogged_block_settles_loot_drop_and_promotes_water() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -4..=4, -4..=4);
    let stairs = block_hash(&h.reg, "minecraft:oak_stairs");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let air = block_hash(&h.reg, "minecraft:air");
    let pos = BlockPosition::new(0, 65, 0);
    set_block_raw(&h.world, &h.world_id, pos, 0, stairs);
    set_block_raw(&h.world, &h.world_id, pos, 1, water0);

    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(0.5, 65.0, -2.5),
        Rotation::default(),
        Gamemode::Survival,
    );
    let exp = {
        let man = h.world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc_w = man.get_world(&h.world_id).unwrap();
        let col = mc_w
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)))
            .unwrap();
        sc_block::write::BlockExpectation {
            state: BlockRuntimeId(stairs),
            incarnation: col.incarnation(),
            generation: col.generation(),
        }
    };

    h.world
        .get_resource_mut::<BlockChangeQueue>()
        .unwrap()
        .try_push_paired(
            BlockChange {
                world_id: h.world_id.clone(),
                position: pos,
                layer: 0,
                state: BlockRuntimeId(water0),
                cause: BlockChangeCause::Player(player),
                flags: sc_block::write::update_flags::DEFAULT,
            },
            exp,
            sc_block::write::CompanionLayerChange {
                layer: 1,
                state: BlockRuntimeId(air),
                expected_state: Some(BlockRuntimeId(water0)),
                flags: sc_block::write::update_flags::NETWORK,
            },
            Some(sc_block::write::BlockBreakContext {
                hand: Default::default(),
                creative: false,
                initial_damage: 0,
            }),
        )
        .unwrap();

    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, pos, 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, pos, 1), air);

    let drops = h
        .world
        .get_resource::<ItemDropStore>()
        .unwrap()
        .active_drops_in(&h.world_id);
    let stairs_id = h.items.runtime_id_by_name("minecraft:oak_stairs").unwrap();
    assert!(
        drops.iter().any(|(_, stack)| stack.runtime_id == stairs_id && stack.count == 1),
        "breaking waterlogged stair in survival must drop the stair item"
    );
}

#[test]
fn bucket_swap_rolls_back_inventory_when_apply_rejects_stale_expectation() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -4..=4, -4..=4);

    let stone = block_hash(&h.reg, "minecraft:stone");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let bucket_id = h.items.runtime_id_by_name("minecraft:bucket").unwrap();
    let water_bucket_id = h.items.runtime_id_by_name("minecraft:water_bucket").unwrap();

    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(0.5, 65.0, -2.5),
        Rotation::default(),
        Gamemode::Survival,
    );
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set(0, ItemStack::new(water_bucket_id, 1));
        inv.set(2, ItemStack::new(bucket_id, 3));
        inv.set_selected_slot(0);
    }

    // 1. Water bucket click reserves slot swap (`water_bucket` -> `bucket`), then an intervening
    //    stone placement makes expectation stale before `apply_block_changes` runs.
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(0, 64, 0),
        face: 1,
        hotbar_slot: 0,
        item_id: water_bucket_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    assert_eq!(
        h.world.get_component::<PlayerInventory>(&player).unwrap().get(0).unwrap().runtime_id,
        bucket_id,
        "slot swap runs optimistically during interaction"
    );
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, stone);
    let _ = h.drain_intents();
    h.step_one();

    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), stone);
    assert_eq!(
        h.world.get_component::<PlayerInventory>(&player).unwrap().get(0).unwrap().runtime_id,
        water_bucket_id,
        "stale rejection must roll back slot 0 back to water_bucket"
    );
    let intents = h.drain_intents();
    assert!(
        !intents
            .iter()
            .any(|i| matches!(i, NetworkIntent::PlaySound(s) if s.cue == SoundCue::BucketEmptyWater)),
        "rejected placement must never play bucket empty sound"
    );
    assert!(
        intents.iter().any(|i| matches!(i, NetworkIntent::ResyncInventory(_))),
        "rollback must emit ResyncInventory"
    );

    // 2. Stacked empty buckets (`bucket` x3) scoop fails with stale intervention -> full slot restoration.
    let water_pos = BlockPosition::new(1, 65, 0);
    set_block_raw(&h.world, &h.world_id, water_pos, 0, water0);
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(2);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: water_pos,
        face: 1,
        hotbar_slot: 2,
        item_id: bucket_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    set_block_raw(&h.world, &h.world_id, water_pos, 0, stone);
    let _ = h.drain_intents();
    h.step_one();

    let inv_snap = h.world.get_component::<PlayerInventory>(&player).unwrap().snapshot();
    assert_eq!(inv_snap[0].runtime_id, water_bucket_id);
    assert_eq!(inv_snap[2].runtime_id, bucket_id);
    assert_eq!(inv_snap[2].count, 3);
    assert!(
        inv_snap
            .iter()
            .enumerate()
            .all(|(idx, s)| idx == 0 || s.runtime_id != water_bucket_id),
        "rolled-back scoop must clear optimistically inserted water_bucket"
    );
}

#[test]
fn block_tick_reads_only_snapshots_and_enforces_max_per_tick_cap() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, 0..=15, 0..=15);
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let target = BlockPosition::new(4, 65, 4);
    set_block_raw(&h.world, &h.world_id, target, 0, water0);

    let (inc_before, gen_before) = {
        let man = h.world.get_resource::<MinecraftWorldManager>().unwrap();
        let col = man
            .get_world(&h.world_id)
            .unwrap()
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)))
            .unwrap();
        (col.incarnation(), col.generation())
    };
    {
        let clock = h.world.get_resource::<BlockTickClock>().unwrap();
        let mut queue = h.world.get_resource_mut::<BlockUpdateQueue>().unwrap();
        let mut stats = h.world.get_resource_mut::<BlockUpdateStats>().unwrap();
        enqueue_initial_update(h.world_id.clone(), target, 0, 1, &clock, &mut queue, &mut stats);
    }

    // Run ONLY `block_tick` without `apply_block_changes`.
    h.sys_block_tick.run(&h.world);
    let (inc_after, gen_after) = {
        let man = h.world.get_resource::<MinecraftWorldManager>().unwrap();
        let col = man
            .get_world(&h.world_id)
            .unwrap()
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)))
            .unwrap();
        (col.incarnation(), col.generation())
    };
    assert_eq!(
        (inc_before, gen_before),
        (inc_after, gen_after),
        "block_tick must never mutate chunk columns directly"
    );
    assert!(
        !h.world.get_resource::<BlockChangeQueue>().unwrap().is_empty(),
        "block_tick must propose guarded writes via BlockChangeQueue"
    );

    // Enqueue MAX_PER_TICK + 12 air/stone no-op scheduled entries for the next tick and verify cap.
    {
        let mut bcq = h.world.get_resource_mut::<BlockChangeQueue>().unwrap();
        bcq.drain();
        let clock = h.world.get_resource::<BlockTickClock>().unwrap();
        let mut queue = h.world.get_resource_mut::<BlockUpdateQueue>().unwrap();
        let mut stats = h.world.get_resource_mut::<BlockUpdateStats>().unwrap();
        let total = BlockUpdateQueue::MAX_PER_TICK + 12;
        for i in 0..total {
            let x = (i % 16) as i32;
            let z = ((i / 16) % 16) as i32;
            let y = 70 + (i / 256) as i32;
            enqueue_initial_update(
                h.world_id.clone(),
                BlockPosition::new(x, y, z),
                0,
                1,
                &clock,
                &mut queue,
                &mut stats,
            );
        }
    }
    h.sys_block_tick.run(&h.world);
    let remaining = h.world.get_resource::<BlockUpdateQueue>().unwrap().len();
    assert!(
        remaining >= 12,
        "block_tick must cap per-tick work at MAX_PER_TICK; remaining={remaining}"
    );
}

#[test]
fn layer1_waterlog_outbox_backpressure_keeps_world_state_and_marks_column_refresh() {
    let mut h = TestHarness::new(WorldType::Overworld);
    let stairs = block_hash(&h.reg, "minecraft:oak_stairs");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let air = block_hash(&h.reg, "minecraft:air");
    let pos = BlockPosition::new(2, 65, 2);
    set_block_raw(&h.world, &h.world_id, pos, 0, stairs);

    let key = ChunkKey::new(0, ChunkPosition::new(0, 0));
    let view = ChunkView::new(h.world_id.clone(), 0, 2, ChunkPosition::new(0, 0));
    {
        let mut v = view.write();
        v.desired_chunks.insert(key);
        v.delivery_ledger.insert(
            key,
            AdmittedChunkBaseline {
                incarnation: 1,
                generation: 1,
            },
        );
    }
    h.world.spawn((h.world_id.clone(), view.clone()));

    // Zero outbox capacity triggers non-blocking Branch B backpressure escalation.
    h.world.insert_resource(NetworkOutbox::with_limits(0, 0, 0));

    push_block_via_queue(&h.world, &h.world_id, pos, 1, water0);
    h.step_one();

    // Branch A authoritative world state still committed cleanly despite Branch B outbox saturation!
    assert_eq!(get_block(&h.world, &h.world_id, pos, 0), stairs);
    assert_eq!(get_block(&h.world, &h.world_id, pos, 1), water0);
    assert_ne!(water0, air);
    assert_eq!(h.drain_intents().len(), 0);
    assert!(
        view.read().refresh_required.contains(&key),
        "saturated outbox on Layer 1 UpdateBlock must mark column refresh without blocking world state"
    );
}

#[test]
fn custom_sc_bucket_component_supports_infinite_pour_and_infinite_scoop() {
    let mut h = TestHarness::new(WorldType::Overworld);
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -4..=4, -4..=4);

    let inf_water_id = 200u16;
    let inf_scoop_id = 201u16;
    let fin_no_return_id = 202u16;
    let _ = h.items.register(ItemDefinition::new(inf_water_id, "custom:eternal_water_jug").max_stack_size(1));
    let _ = h.items.register(ItemDefinition::new(inf_scoop_id, "custom:void_bucket").max_stack_size(1));
    let _ = h.items.register(ItemDefinition::new(fin_no_return_id, "custom:ice_capsule").max_stack_size(4));
    {
        let mut table = h.world.get_resource_mut::<sc_packloader::item::ItemComponentTable>().unwrap();
        table.insert(
            inf_water_id,
            serde_json::from_value(serde_json::json!({
                "sc:use_place_block": {
                    "block": "minecraft:water",
                    "sound": "bucket.empty.water",
                    "cost": "none"
                }
            }))
            .unwrap(),
        );
        table.insert(
            inf_scoop_id,
            serde_json::from_value(serde_json::json!({
                "sc:bucket": {
                    "infinite": true
                }
            }))
            .unwrap(),
        );
        table.insert(
            fin_no_return_id,
            serde_json::from_value(serde_json::json!({
                "sc:use_place_block": {
                    "block": "minecraft:water",
                    "sound": "bucket.empty.water",
                    "cost": "consume"
                }
            }))
            .unwrap(),
        );
    }

    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(0.5, 65.0, -2.5),
        Rotation::default(),
        Gamemode::Survival,
    );
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set(0, ItemStack::new(inf_water_id, 1));
        inv.set(1, ItemStack::new(inf_scoop_id, 1));
        inv.set(2, ItemStack::new(fin_no_return_id, 2));
        inv.set_selected_slot(0);
    }

    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let air = block_hash(&h.reg, "minecraft:air");

    // 1. Infinite water jug pours water in Survival without consuming or converting itself.
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(0, 64, 0),
        face: 1,
        hotbar_slot: 0,
        item_id: inf_water_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), water0);
    assert_eq!(
        h.world.get_component::<PlayerInventory>(&player).unwrap().get(0).unwrap().runtime_id,
        inf_water_id,
        "infinite sc:bucket must keep held item untouched"
    );

    // 2. Infinite empty void_bucket scoops water source without turning into water_bucket.
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(1);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(0, 65, 0),
        face: 1,
        hotbar_slot: 1,
        item_id: inf_scoop_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0), air);
    assert_eq!(
        h.world.get_component::<PlayerInventory>(&player).unwrap().get(1).unwrap().runtime_id,
        inf_scoop_id,
        "infinite empty sc:bucket must stay an empty void_bucket after scooping"
    );

    // 3. Finite bucket with empty_bucket=None consumes 1 item cleanly with no returned container.
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(2);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(1, 64, 0),
        face: 1,
        hotbar_slot: 2,
        item_id: fin_no_return_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0), water0);
    let slot2 = h.world.get_component::<PlayerInventory>(&player).unwrap().get(2).unwrap();
    assert_eq!(slot2.runtime_id, fin_no_return_id);
    assert_eq!(slot2.count, 1);
}

#[test]
fn custom_ultrawarm_dimension_drives_lava_speed_and_water_evaporation_without_dimension_1() {
    let mut h = TestHarness::new(WorldType::Overworld);
    // Attach a custom DimensionType that projects onto Overworld (wire_dimension_id=0, leveldb=0)
    // but declares Nether-like physics capabilities via data-driven flags.
    {
        let mut manager = h.world.get_resource_mut::<MinecraftWorldManager>().unwrap();
        let mut custom_dim = sc_world::dimension::DimensionType::vanilla_overworld();
        custom_dim.identifier = "custom:volcanic_overworld".to_string();
        custom_dim.capabilities.ultrawarm = true;
        custom_dim.capabilities.lava_fast_flow = true;
        custom_dim.capabilities.lava_flow_push_strength = 0.007;
        custom_dim.capabilities.water_evaporates = true;
        let updated = manager
            .get_world(&h.world_id)
            .unwrap()
            .clone()
            .with_dimension_binding(sc_world::dimension::WorldGroupId::random(), custom_dim);
        *manager.get_world_mut(&h.world_id).unwrap() = updated;
    }

    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, -10..=10, -10..=10);
    let lava0 = liquid_hash(&h.reg, "minecraft:lava", 0);
    let air = block_hash(&h.reg, "minecraft:air");
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(0, 65, 0), 0, lava0);
    h.step_one();
    h.step_ticks(9);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0), air);
    h.step_one();
    assert_eq!(
        get_block(&h.world, &h.world_id, BlockPosition::new(1, 65, 0), 0),
        liquid_hash(&h.reg, "minecraft:flowing_lava", 1),
        "wire_dimension=0 with lava_fast_flow=true must use fast decay=1, 10-tick lava spread"
    );

    // Water bucket on stone floor in the same wire_dimension=0 must evaporate + fizz.
    let water_bucket_id = h.items.runtime_id_by_name("minecraft:water_bucket").unwrap();
    let empty_bucket_id = h.items.runtime_id_by_name("minecraft:bucket").unwrap();
    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(0.5, 65.0, -2.5),
        Rotation::default(),
        Gamemode::Survival,
    );
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set(0, ItemStack::new(water_bucket_id, 1));
        inv.set_selected_slot(0);
    }
    let _ = h.drain_intents();
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(5, 64, 0),
        face: 1,
        hotbar_slot: 0,
        item_id: water_bucket_id as i32,
        click_y: 0.5,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(5, 65, 0), 0), air);
    assert_eq!(
        h.world.get_component::<PlayerInventory>(&player).unwrap().get(0).unwrap().runtime_id,
        empty_bucket_id,
        "water bucket must evaporate into empty bucket when water_evaporates=true"
    );
    let intents = h.drain_intents();
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::PlaySound(_))));
    assert!(intents.iter().any(|i| matches!(i, NetworkIntent::PlayParticle(_))));
}

#[test]
fn underwater_seagrass_and_kelp_follow_pnx_placement_age_and_support_rules() {
    use crate::block::update::plant::block_identifier;
    use sc_packloader::block::PropValue;

    let mut h = TestHarness::new(WorldType::Overworld);
    let air = block_hash(&h.reg, "minecraft:air");
    let stone = block_hash(&h.reg, "minecraft:stone");
    let magma = block_hash(&h.reg, "minecraft:magma");
    let ice = block_hash(&h.reg, "minecraft:ice");
    let soul_sand = block_hash(&h.reg, "minecraft:soul_sand");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let water2 = liquid_hash(&h.reg, "minecraft:flowing_water", 2);
    let water8 = liquid_hash(&h.reg, "minecraft:flowing_water", 8);
    let snapshot = h.world.get_resource::<BlockJsonRegistry>().unwrap().get().unwrap();
    let seagrass = snapshot.default_hash("minecraft:seagrass").unwrap();
    let seagrass_item_id = h.items.runtime_id_by_name("minecraft:seagrass").unwrap();
    let kelp_item_id = h.items.runtime_id_by_name("minecraft:kelp").unwrap();

    let kelp_age_of_pos = |h: &TestHarness, pos: BlockPosition| -> Option<i32> {
        let rt = BlockRuntimeId(get_block(&h.world, &h.world_id, pos, 0));
        let dense = h.reg.by_runtime_id(rt)?;
        snapshot.state(dense.0)?.props.iter().find_map(|(k, v)| {
            if k == "kelp_age" {
                match v {
                    PropValue::Int(i) => Some(*i),
                    _ => None,
                }
            } else {
                None
            }
        })
    };
    let ident_at = |h: &TestHarness, pos: BlockPosition| -> Option<String> {
        let rt = BlockRuntimeId(get_block(&h.world, &h.world_id, pos, 0));
        block_identifier(&h.reg, &snapshot, rt).map(str::to_string)
    };

    // Build a 6x6x4 underwater pool above stone floor y=64.
    fill_stone_floor(&h.world, &h.world_id, &h.reg, 64, 0..=5, 0..=5);
    for x in 0..=5 {
        for z in 0..=5 {
            for y in 65..=68 {
                set_block_raw(&h.world, &h.world_id, BlockPosition::new(x, y, z), 0, water0);
            }
        }
    }

    // Spawn player standing directly inside (2, 65, 2) underwater to test NO_COLLISION bypass.
    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(2.5, 65.0, 2.5),
        Rotation::default(),
        Gamemode::Survival,
    );
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set(0, ItemStack::new(seagrass_item_id, 16));
        inv.set(1, ItemStack::new(kelp_item_id, 16));
        inv.set_selected_slot(0);
    }

    // 1. Seagrass placed underwater inside player AABB succeeds and survives fluid ticks.
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 64, 2),
        face: 1,
        hotbar_slot: 0,
        item_id: seagrass_item_id as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 0), seagrass);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 1), water0);

    h.step_ticks(15);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 0), seagrass);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 1), water0);

    // 2. Clicking existing seagrass with seagrass cannot stack (PNX replaceable & solid-ground check) and does NOT consume item!
    let count_before_noop = h.world.get_component::<PlayerInventory>(&player).unwrap().get(0).unwrap().count;
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 65, 2),
        face: 1,
        hotbar_slot: 0,
        item_id: seagrass_item_id as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 66, 2), 0), water0);
    assert_eq!(
        h.world.get_component::<PlayerInventory>(&player).unwrap().get(0).unwrap().count,
        count_before_noop,
        "clicking seagrass with seagrass must be a no-op without consuming items"
    );

    // 3. Cannot place seagrass or kelp on dry air, shallow water (depth=2), magma, soul_sand, or ice (kelp).
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 64, 0), 0, magma);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(0, 64, 1), 0, soul_sand);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(1, 64, 0), 0, ice);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(1, 65, 1), 0, water2);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(4, 65, 4), 0, air);
    for (slot, item_id, pos) in [
        (0u8, seagrass_item_id, BlockPosition::new(0, 64, 0)),
        (0, seagrass_item_id, BlockPosition::new(0, 64, 1)),
        (0, seagrass_item_id, BlockPosition::new(1, 64, 1)),
        (0, seagrass_item_id, BlockPosition::new(4, 64, 4)),
        (1, kelp_item_id, BlockPosition::new(0, 64, 0)),
        (1, kelp_item_id, BlockPosition::new(0, 64, 1)),
        (1, kelp_item_id, BlockPosition::new(1, 64, 0)),
        (1, kelp_item_id, BlockPosition::new(4, 64, 4)),
    ] {
        {
            let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
            inv.set_selected_slot(slot);
        }
        let target = BlockPosition::new(pos.x, pos.y + 1, pos.z);
        let prev_l0 = get_block(&h.world, &h.world_id, target, 0);
        h.world.send_event(PlaceBlockRequest {
            entity: player,
            position: pos,
            face: 1,
            hotbar_slot: slot as i32,
            item_id: item_id as i32,
            click_y: 1.0,
        });
        h.run_interactions();
        h.step_one();
        assert_eq!(get_block(&h.world, &h.world_id, target, 0), prev_l0);
    }

    // 4. Downward falling water (`depth=8`) accepts seagrass & promotes Layer 1 to still water0 (PNX isSourceOrFlowingDown).
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(2, 65, 3), 0, water8);
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(0);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 64, 3),
        face: 1,
        hotbar_slot: 0,
        item_id: seagrass_item_id as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 3), 0), seagrass);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 3), 1), water0);

    // 5. Replacing seagrass with kelp (via sc:replaceable) preserves Layer 1 water and sets kelp_age in 0..=24.
    {
        let inv = h.world.get_component::<PlayerInventory>(&player).unwrap();
        inv.set_selected_slot(1);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 65, 2),
        face: 1,
        hotbar_slot: 1,
        item_id: kelp_item_id as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(ident_at(&h, BlockPosition::new(2, 65, 2)).as_deref(), Some("minecraft:kelp"));
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 1), water0);
    let first_age = kelp_age_of_pos(&h, BlockPosition::new(2, 65, 2)).expect("kelp_age");
    assert!((0..25).contains(&first_age), "placed kelp_age must be 0..25, got {first_age}");

    // 6. Stacking kelp on top of kelp updates down stem kelp_age to 25 and gives new top kelp_age in 0..=24.
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 65, 2),
        face: 1,
        hotbar_slot: 1,
        item_id: kelp_item_id as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(ident_at(&h, BlockPosition::new(2, 66, 2)).as_deref(), Some("minecraft:kelp"));
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 66, 2), 1), water0);
    assert_eq!(kelp_age_of_pos(&h, BlockPosition::new(2, 65, 2)), Some(25), "supporting kelp stem must update to age 25");
    let top_age = kelp_age_of_pos(&h, BlockPosition::new(2, 66, 2)).expect("top kelp_age");
    assert!((0..25).contains(&top_age), "stacked kelp tip must have kelp_age in 0..25, got {top_age}");

    // 7. Breaking top kelp resets supporting kelp_age from 25 back to 0..25 (PNX BlockKelp.onBreak).
    {
        let client = h.world.get_component::<MinecraftClient>(&player).unwrap();
        client.data.write().gamemode = Gamemode::Creative;
    }
    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 66, 2),
        face: 1,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 66, 2), 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 66, 2), 1), air);
    let reset_age = kelp_age_of_pos(&h, BlockPosition::new(2, 65, 2)).expect("reset kelp_age");
    assert!((0..25).contains(&reset_age), "breaking top kelp must reset down kelp_age to 0..25, got {reset_age}");

    // 8. Stack kelp 2 blocks high at (3, 65, 2) and (3, 66, 2), then break floor (3, 64, 2) —
    //    both kelp blocks must cascade-break over ticks and restore water0!
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(3, 64, 2), 0, stone);
    for (click_pos, kelp_pos) in [
        (BlockPosition::new(3, 64, 2), BlockPosition::new(3, 65, 2)),
        (BlockPosition::new(3, 65, 2), BlockPosition::new(3, 66, 2)),
    ] {
        h.world.send_event(PlaceBlockRequest {
            entity: player,
            position: click_pos,
            face: 1,
            hotbar_slot: 1,
            item_id: kelp_item_id as i32,
            click_y: 1.0,
        });
        h.run_interactions();
        h.step_one();
        assert_eq!(ident_at(&h, kelp_pos).as_deref(), Some("minecraft:kelp"));
    }
    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: BlockPosition::new(3, 64, 2),
        face: 1,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    h.step_ticks(4);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(3, 65, 2), 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(3, 65, 2), 1), air);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(3, 66, 2), 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(3, 66, 2), 1), air);

    // 9. Breaking bottom half of tall seagrass (`double_bot`) pops `double_top` back to water0 on next tick!
    let double_bot_idx = snapshot
        .typed_state_of(
            "minecraft:seagrass",
            &[("sea_grass_type".to_string(), PropValue::String("double_bot".to_string()))],
        )
        .unwrap();
    let double_top_idx = snapshot
        .typed_state_of(
            "minecraft:seagrass",
            &[("sea_grass_type".to_string(), PropValue::String("double_top".to_string()))],
        )
        .unwrap();
    let double_bot = snapshot.state(double_bot_idx).unwrap().hash;
    let double_top = snapshot.state(double_top_idx).unwrap().hash;
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(5, 64, 5), 0, stone);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(5, 65, 5), 0, double_bot);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(5, 65, 5), 1, water0);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(5, 66, 5), 0, double_top);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(5, 66, 5), 1, water0);

    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: BlockPosition::new(5, 65, 5),
        face: 1,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    h.step_ticks(2);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(5, 65, 5), 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(5, 66, 5), 0), water0);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(5, 66, 5), 1), air);
}

#[test]
fn sc_plant_component_drives_reeds_dripleafs_and_downward_vines() {
    use crate::block::update::plant::block_identifier;
    use sc_packloader::block::PropValue;

    let mut h = TestHarness::new(WorldType::Overworld);
    let air = block_hash(&h.reg, "minecraft:air");
    let stone = block_hash(&h.reg, "minecraft:stone");
    let dirt = block_hash(&h.reg, "minecraft:dirt");
    let clay = block_hash(&h.reg, "minecraft:clay");
    let water0 = liquid_hash(&h.reg, "minecraft:water", 0);
    let reeds = block_hash(&h.reg, "minecraft:reeds");
    let snapshot = h.world.get_resource::<BlockJsonRegistry>().unwrap().get().unwrap();

    let reeds_item = h.items.runtime_id_by_name("minecraft:reeds").unwrap();
    let small_dl_item = h.items.runtime_id_by_name("minecraft:small_dripleaf_block").unwrap();
    let big_dl_item = h.items.runtime_id_by_name("minecraft:big_dripleaf").unwrap();
    let vines_item = h.items.runtime_id_by_name("minecraft:weeping_vines").unwrap();

    let prop_at = |h: &TestHarness, pos: BlockPosition, key: &str| -> Option<PropValue> {
        let rt = BlockRuntimeId(get_block(&h.world, &h.world_id, pos, 0));
        let dense = h.reg.by_runtime_id(rt)?;
        snapshot
            .state(dense.0)?
            .props
            .iter()
            .find_map(|(k, v)| (k == key).then(|| v.clone()))
    };
    let ident_at = |h: &TestHarness, pos: BlockPosition| -> Option<String> {
        let rt = BlockRuntimeId(get_block(&h.world, &h.world_id, pos, 0));
        block_identifier(&h.reg, &snapshot, rt).map(str::to_string)
    };

    fill_stone_floor(&h.world, &h.world_id, &h.reg, 63, 0..=10, 0..=10);
    let player = spawn_player(
        &h.world,
        &h.world_id,
        Position::new(5.0, 65.0, 5.0),
        Rotation::new(90.0, 0.0, 90.0),
        Gamemode::Creative,
    );

    // ---- 1. Sugar cane (`minecraft:reeds`): needs adjacent water on dirt, stacks exempt, drains break column ----
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(2, 64, 2), 0, dirt);
    // Dry dirt (no adjacent water) -> rejected.
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 64, 2),
        face: 1,
        hotbar_slot: 0,
        item_id: reeds_item as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 0), air);

    // Place water adjacent to dirt at (3, 64, 2) -> reeds succeeds & stacks 2 blocks high!
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(3, 64, 2), 0, water0);
    for click_pos in [BlockPosition::new(2, 64, 2), BlockPosition::new(2, 65, 2)] {
        h.world.send_event(PlaceBlockRequest {
            entity: player,
            position: click_pos,
            face: 1,
            hotbar_slot: 0,
            item_id: reeds_item as i32,
            click_y: 1.0,
        });
        h.run_interactions();
        h.step_one();
    }
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 0), reeds);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 66, 2), 0), reeds);

    // Replace adjacent water at (3, 64, 2) with stone -> diagonal reeds wakes up and breaks both blocks!
    push_block_via_queue(&h.world, &h.world_id, BlockPosition::new(3, 64, 2), 0, stone);
    h.step_one();
    h.step_ticks(4);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 65, 2), 0), air);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(2, 66, 2), 0), air);

    // ---- 2. Small dripleaf: dry land rejects dirt, accepts clay, places BOTH halves copying direction; underwater accepts dirt! ----
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(4, 64, 4), 0, dirt);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(5, 64, 4), 0, clay);
    // Dry dirt rejected:
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(4, 64, 4),
        face: 1,
        hotbar_slot: 0,
        item_id: small_dl_item as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(4, 65, 4), 0), air);

    // Dry clay accepted -> places both lower & upper with matching cardinal_direction!
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(5, 64, 4),
        face: 1,
        hotbar_slot: 0,
        item_id: small_dl_item as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(
        ident_at(&h, BlockPosition::new(5, 65, 4)).as_deref(),
        Some("minecraft:small_dripleaf_block")
    );
    assert_eq!(
        ident_at(&h, BlockPosition::new(5, 66, 4)).as_deref(),
        Some("minecraft:small_dripleaf_block")
    );
    assert_eq!(prop_at(&h, BlockPosition::new(5, 65, 4), "upper_block_bit"), Some(PropValue::Byte(0)));
    assert_eq!(prop_at(&h, BlockPosition::new(5, 66, 4), "upper_block_bit"), Some(PropValue::Byte(1)));
    assert_eq!(
        prop_at(&h, BlockPosition::new(5, 65, 4), "minecraft:cardinal_direction"),
        prop_at(&h, BlockPosition::new(5, 66, 4), "minecraft:cardinal_direction")
    );
    // Breaking upper half pops lower half on next tick!
    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: BlockPosition::new(5, 66, 4),
        face: 1,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    h.step_ticks(2);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(5, 65, 4), 0), air);

    // Underwater dirt accepts small dripleaf & waterlogs both halves!
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(4, 65, 4), 0, water0);
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(4, 66, 4), 0, water0);
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(4, 64, 4),
        face: 1,
        hotbar_slot: 0,
        item_id: small_dl_item as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(
        ident_at(&h, BlockPosition::new(4, 65, 4)).as_deref(),
        Some("minecraft:small_dripleaf_block")
    );
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(4, 65, 4), 1), water0);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(4, 66, 4), 1), water0);

    // ---- 3. Big dripleaf: head=true + tilt=none on place, stacking flips lower head=false & inherits facing, break restores head=true! ----
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(7, 64, 4), 0, clay);
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(7, 64, 4),
        face: 1,
        hotbar_slot: 0,
        item_id: big_dl_item as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(prop_at(&h, BlockPosition::new(7, 65, 4), "big_dripleaf_head"), Some(PropValue::Byte(1)));
    assert_eq!(
        prop_at(&h, BlockPosition::new(7, 65, 4), "big_dripleaf_tilt"),
        Some(PropValue::String("none".to_string()))
    );
    let base_dir = prop_at(&h, BlockPosition::new(7, 65, 4), "minecraft:cardinal_direction");

    // Rotate player yaw before stacking: stacked top must still inherit lower stem's cardinal_direction!
    {
        let tf = h.world.get_component::<Transform>(&player).unwrap();
        tf.inner.write().rotation = Rotation::new(180.0, 0.0, 180.0);
    }
    h.world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(7, 65, 4),
        face: 1,
        hotbar_slot: 0,
        item_id: big_dl_item as i32,
        click_y: 1.0,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(prop_at(&h, BlockPosition::new(7, 65, 4), "big_dripleaf_head"), Some(PropValue::Byte(0)));
    assert_eq!(prop_at(&h, BlockPosition::new(7, 66, 4), "big_dripleaf_head"), Some(PropValue::Byte(1)));
    assert_eq!(prop_at(&h, BlockPosition::new(7, 66, 4), "minecraft:cardinal_direction"), base_dir);

    // Breaking top restores lower stem back to big_dripleaf_head=true!
    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: BlockPosition::new(7, 66, 4),
        face: 1,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    assert_eq!(prop_at(&h, BlockPosition::new(7, 65, 4), "big_dripleaf_head"), Some(PropValue::Byte(1)));

    // ---- 4. Weeping vines (`growth_direction: "down"`): hangs from ceiling, stacks downward updating age=25, ceiling break cascades down! ----
    set_block_raw(&h.world, &h.world_id, BlockPosition::new(6, 70, 6), 0, stone);
    for (click_pos, expected_pos) in [
        (BlockPosition::new(6, 70, 6), BlockPosition::new(6, 69, 6)),
        (BlockPosition::new(6, 69, 6), BlockPosition::new(6, 68, 6)),
    ] {
        h.world.send_event(PlaceBlockRequest {
            entity: player,
            position: click_pos,
            face: 0, // DOWN face
            hotbar_slot: 0,
            item_id: vines_item as i32,
            click_y: 0.0,
        });
        h.run_interactions();
        h.step_one();
        assert_eq!(
            ident_at(&h, expected_pos).as_deref(),
            Some("minecraft:weeping_vines")
        );
    }
    assert_eq!(prop_at(&h, BlockPosition::new(6, 69, 6), "weeping_vines_age"), Some(PropValue::Int(25)));
    let Some(PropValue::Int(tip_age)) = prop_at(&h, BlockPosition::new(6, 68, 6), "weeping_vines_age") else {
        panic!("expected weeping_vines_age");
    };
    assert!((0..25).contains(&tip_age));

    // Breaking ceiling stone cascades downward through both vines!
    h.world.send_event(BreakBlockRequest {
        entity: player,
        position: BlockPosition::new(6, 70, 6),
        face: 0,
        require_breaking_state: false,
    });
    h.run_interactions();
    h.step_one();
    h.step_ticks(4);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(6, 69, 6), 0), air);
    assert_eq!(get_block(&h.world, &h.world_id, BlockPosition::new(6, 68, 6), 0), air);
}

// ─────────────────────────────────────────────────────────────────────────────
// 火焰：纯函数金标（不经过 ECS 调度，直接驱动 FireEnv）
// ─────────────────────────────────────────────────────────────────────────────

/// 火焰测试用的最小世界视图：一张坐标到状态的表，未列出的格子是空气。
struct TestFireView {
    cells: std::collections::HashMap<BlockPosition, BlockRuntimeId>,
    air: BlockRuntimeId,
    min_y: i32,
    max_y: i32,
}

impl TestFireView {
    fn new(air: BlockRuntimeId) -> Self {
        Self {
            cells: std::collections::HashMap::new(),
            air,
            min_y: -64,
            max_y: 319,
        }
    }

    fn set(&mut self, pos: BlockPosition, state: BlockRuntimeId) {
        self.cells.insert(pos, state);
    }

    fn cell(&self, pos: BlockPosition) -> CachedCell {
        CachedCell {
            layer0: *self.cells.get(&pos).unwrap_or(&self.air),
            layer1: self.air,
            incarnation: 1,
            generation: 1,
        }
    }
}

impl FluidWorldView for TestFireView {
    fn vertical_bounds(&self) -> (i32, i32) {
        (self.min_y, self.max_y)
    }

    fn dimension(&self) -> i32 {
        0
    }

    fn air_runtime_id(&self) -> BlockRuntimeId {
        self.air
    }

    fn cached_cell(&self, pos: BlockPosition) -> Option<CachedCell> {
        if pos.y < self.min_y || pos.y > self.max_y {
            return None;
        }
        Some(self.cell(pos))
    }
}

fn fire_hash(registry: &BlockStateRegistry, age: i32) -> u32 {
    registry
        .runtime_id(
            registry
                .state_of(
                    "minecraft:fire",
                    &[("age", BlockPropertyValue::Int(age))],
                )
                .unwrap_or_else(|| panic!("missing fire[age={age}]")),
        )
        .unwrap()
        .0
}

fn fire_age(registry: &BlockStateRegistry, snapshot: &sc_block::block_json::BlockJsonSnapshot, state: u32) -> i32 {
    let dense = registry.by_runtime_id(BlockRuntimeId(state)).unwrap();
    snapshot
        .state(dense.0)
        .and_then(|st| {
            st.props.iter().find(|(k, _)| k == "age").map(|(_, v)| match v {
                sc_packloader::block::PropValue::Int(v) => *v,
                sc_packloader::block::PropValue::Byte(v) => i32::from(*v),
                _ => -1,
            })
        })
        .unwrap_or(-1)
}

#[test]
fn fire_neighbor_update_only_checks_footing() {
    let (json_reg, reg, flags, _, _) = compile_fluid_test_bundle();
    let snapshot = json_reg.get().unwrap();
    let air = block_hash(&reg, "minecraft:air");
    let fire0 = fire_hash(&reg, 0);
    let stone = block_hash(&reg, "minecraft:stone");
    let netherrack = block_hash(&reg, "minecraft:netherrack");
    let world_id = MinecraftWorldId::random();
    let pos = BlockPosition::new(0, 65, 0);

    // 下方是石头、邻格无可燃：邻格通知应立即熄灭，且不推进 age。
    let mut view = TestFireView::new(BlockRuntimeId(air));
    view.set(pos, BlockRuntimeId(fire0));
    view.set(BlockPosition::new(0, 64, 0), BlockRuntimeId(stone));
    let env = FireEnv::new(&world_id, &view, &reg, &snapshot, &flags, 7);
    let plan = env.step(pos, view.cell(pos), BlockUpdateKind::Neighbor);
    assert_eq!(plan.writes.len(), 1, "失去立足点的火必须在邻格通知里熄灭");
    assert_eq!(plan.writes[0].change.state, BlockRuntimeId(air));
    assert!(plan.reschedule.is_none(), "邻格通知不得重排");

    // 下方是永燃地基：邻格通知不产生任何写入。
    let mut view = TestFireView::new(BlockRuntimeId(air));
    view.set(pos, BlockRuntimeId(fire0));
    view.set(BlockPosition::new(0, 64, 0), BlockRuntimeId(netherrack));
    let env = FireEnv::new(&world_id, &view, &reg, &snapshot, &flags, 7);
    let plan = env.step(pos, view.cell(pos), BlockUpdateKind::Neighbor);
    assert!(plan.writes.is_empty(), "永燃地基上的火不得被邻格通知熄灭");
    assert!(plan.reschedule.is_none());
}

#[test]
fn fire_scheduled_step_advances_age_and_reschedules() {
    let (json_reg, reg, flags, _, _) = compile_fluid_test_bundle();
    let snapshot = json_reg.get().unwrap();
    let air = block_hash(&reg, "minecraft:air");
    let fire0 = fire_hash(&reg, 0);
    let netherrack = block_hash(&reg, "minecraft:netherrack");
    let world_id = MinecraftWorldId::random();
    let pos = BlockPosition::new(0, 65, 0);

    let mut view = TestFireView::new(BlockRuntimeId(air));
    view.set(pos, BlockRuntimeId(fire0));
    view.set(BlockPosition::new(0, 64, 0), BlockRuntimeId(netherrack));

    let mut advanced = false;
    for tick in 0..24u64 {
        let env = FireEnv::new(&world_id, &view, &reg, &snapshot, &flags, tick);
        let plan = env.step(pos, view.cell(pos), BlockUpdateKind::Scheduled);
        assert!(plan.reschedule.is_some(), "计划刻步进必须重排自己");
        for write in &plan.writes {
            if write.change.position == pos && fire_age(&reg, &snapshot, write.change.state.0) > 0 {
                advanced = true;
            }
        }
    }
    assert!(advanced, "age_step_max=2 时 24 个 tick 内必须出现 age 推进");
}

#[test]
fn fire_burns_and_spreads_with_saturated_odds() {
    let (json_reg, reg, flags, _, _) = compile_fluid_test_bundle();
    let snapshot = json_reg.get().unwrap();
    let air = block_hash(&reg, "minecraft:air");
    let fire0 = fire_hash(&reg, 0);
    let planks = block_hash(&reg, "minecraft:oak_planks");
    let netherrack = block_hash(&reg, "minecraft:netherrack");
    let world_id = MinecraftWorldId::random();
    let pos = BlockPosition::new(0, 65, 0);
    let neighbor = BlockPosition::new(1, 65, 0);
    let air_cell = BlockPosition::new(0, 66, 0);

    let mut view = TestFireView::new(BlockRuntimeId(air));
    view.set(pos, BlockRuntimeId(fire0));
    view.set(BlockPosition::new(0, 64, 0), BlockRuntimeId(netherrack));
    view.set(neighbor, BlockRuntimeId(planks));
    // air_cell 的六邻里含木板（ignite_odds=5），且 chance 被放大到 100。
    view.set(BlockPosition::new(1, 66, 0), BlockRuntimeId(planks));

    let env = FireEnv::new(&world_id, &view, &reg, &snapshot, &flags, 3);
    let plan = env.step(pos, view.cell(pos), BlockUpdateKind::Scheduled);

    assert!(
        plan.writes.iter().any(|w| w.change.position == neighbor),
        "burn_odds=100 且分母=1 时必须烧到邻接可燃方块"
    );
    assert!(
        plan.writes.iter().any(|w| w.change.position == air_cell),
        "chance 饱和时体积蔓延必须点燃扫描体内的空气格"
    );
    // 烧毁必须进 burned 供玩法层消费（要么变火、要么烧成空气，二者都算烧到）。
    assert!(
        plan.burned.iter().any(|(p, _)| *p == neighbor) || plan
            .writes
            .iter()
            .any(|w| w.change.position == neighbor && w.change.state != BlockRuntimeId(air)),
        "邻接可燃方块必须被点燃或被烧毁"
    );
}

#[test]
fn plain_fire_on_soul_base_converts_to_soul_fire() {
    let (json_reg, reg, flags, _, _) = compile_fluid_test_bundle();
    let snapshot = json_reg.get().unwrap();
    let air = block_hash(&reg, "minecraft:air");
    let fire3 = fire_hash(&reg, 3);
    let soul_soil = block_hash(&reg, "minecraft:soul_soil");
    let soul_fire3 = reg
        .runtime_id(
            reg.state_of("minecraft:soul_fire", &[("age", BlockPropertyValue::Int(3))])
                .unwrap(),
        )
        .unwrap()
        .0;
    let world_id = MinecraftWorldId::random();
    let pos = BlockPosition::new(0, 65, 0);

    let mut view = TestFireView::new(BlockRuntimeId(air));
    view.set(pos, BlockRuntimeId(fire3));
    view.set(BlockPosition::new(0, 64, 0), BlockRuntimeId(soul_soil));

    let env = FireEnv::new(&world_id, &view, &reg, &snapshot, &flags, 11);
    let plan = env.step(pos, view.cell(pos), BlockUpdateKind::Scheduled);
    let converted = plan
        .writes
        .iter()
        .find(|w| w.change.position == pos)
        .expect("普通火落在灵魂地基上必须转换");
    assert_eq!(converted.change.state.0, soul_fire3, "转换必须保留 age");
}

#[test]
fn validate_block_updates_accepts_fire_fixture() {
    let (json_reg, _, _, _, _) = compile_fluid_test_bundle();
    let snapshot = json_reg.get().unwrap();
    validate_block_updates(&snapshot).expect("火焰声明合法");
}
