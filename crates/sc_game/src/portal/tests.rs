use super::*;
use crate::block::block_changed_to_outbox;
use crate::block::interaction::{
    block_at, handle_place_block, resolve_block_placement_reservations,
    BlockPlacementReservations, BreakBlockRequest, PlaceBlockRequest,
};
use crate::block::BreakSettlementReceipts;
use crate::entity::visibility::{ChunkEntityIndex, EntityChunkKey};
use crate::item::drop::ItemDropStore;
use crate::net::{NetworkIntent, NetworkOutbox, PendingConnectionFaults, PendingInventoryResync, SoundCue};
use crate::profile::PlayerProfileStore;
use crate::respawn::RespawnAnchor;
use crate::transfer::{
    transfer_tick, DimensionChangeAckEvent, TransferCoordinator, TransferOutcome, TransferReceipt,
    TransferRequest,
};
use crate::world::{EntityLocation, GameWorldEntry, GameWorldId, GameWorldMap, WorldGroupId};
use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{BlockComponentFlags, BlockPropertyValue};
use sc_block::update::{BlockTickClock, BlockUpdateQueue, BlockUpdateStats};
use sc_block::write::{
    apply_block_changes, update_flags, BlockChange, BlockChangeCause, BlockChangeQueue,
    BlockChangeResult, BlockChanged, BlockChangedQueue, PendingBlockChangeLoads,
};
use sc_ecs::entity::EntityId;
use sc_ecs::event::reader::ManualEventReader;
use sc_ecs::event::Events;
use sc_ecs::system::{IntoSystem, System};
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Position, Rotation, Transform, Velocity};
use sc_entity::MinecraftEntityId;
use sc_item::{ItemDefinition, ItemRegistry, ItemStack, PlayerInventory};
use sc_packloader::block::{
    fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
};
use sc_packloader::entity::{MinecraftEntity, MinecraftEntityDescription, MinecraftMob};
use sc_packloader::item::{ItemComponentTable, WearProfile, WearTable};
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::gamemode::Gamemode;
use sc_utils::world::client_data::MinecraftClientData;
use sc_utils::world::data::MinecraftWorldData;
use sc_utils::world::r#type::WorldType;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::dimension::{DimensionType, DimensionTypeId, WorldInstanceId};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager, WorldGroupPolicy};
use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
use sc_world::world::MinecraftWorld;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use uuid::Uuid;

fn build_portal_test_world() -> (
    World,
    Arc<PortalPalette>,
    u16, // flint_and_steel runtime id
    u16, // ender_eye runtime id
) {
    let air_json = (
        "blocks/minecraft/air.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:air", "states": {}},
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
                },
                "sc:protocol_runtime_ids": [1]
            }
        }"#,
    );
    let stone_json = (
        "blocks/minecraft/stone.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:stone", "states": {}},
                "components": {
                    "minecraft:destructible_by_mining": {"value": 1.5},
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]}
                },
                "sc:protocol_runtime_ids": [2]
            }
        }"#,
    );
    let obsidian_json = (
        "blocks/minecraft/obsidian.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:obsidian", "states": {}},
                "components": {
                    "minecraft:destructible_by_mining": {"value": 35.0},
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]}
                },
                "sc:protocol_runtime_ids": [3]
            }
        }"#,
    );
    let fire_json = (
        "blocks/minecraft/fire.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:fire", "default_states": {"age": [0, 1]}},
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
                },
                "sc:protocol_runtime_ids": [10, 11]
            }
        }"#,
    );
    let portal_json = (
        "blocks/minecraft/portal.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:portal",
                    "default_states": {"portal_axis": ["unknown", "x", "z"]}
                },
                "components": {
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
                    "sc:fluid_reaction": {
                        "action": "destroy",
                        "fluids": ["water", "lava"],
                        "drop_loot": false
                    },
                    "sc:portal": {
                        "kind": "nether",
                        "destination": {"mode": "dimension_link", "channel": "nether"},
                        "arrival": "link_or_build_portal",
                        "charge_ticks_survival": 80,
                        "charge_ticks_creative": 1,
                        "exit_clearance_ticks": 5,
                        "cooldown_ticks": 10,
                        "priority": 0,
                        "trigger_sound": "portal.trigger",
                        "trigger_sound_interval": 20,
                        "travel_sound": "portal.travel",
                        "link_spec": {
                            "frame_block": "minecraft:obsidian",
                            "compressed_search_radius": 16,
                            "expanded_search_radius": 128,
                            "axis_property": "portal_axis"
                        },
                        "entities": {
                            "players": true,
                            "mobs": true,
                            "inanimate": true,
                            "items": true,
                            "deny_entities": ["minecraft:ender_dragon", "minecraft:wither"],
                            "non_player_can_create_structure": true,
                            "charge_ticks_non_player": 1,
                            "non_player_cooldown_ticks": 300
                        }
                    }
                },
                "sc:protocol_runtime_ids": [20, 21, 22]
            }
        }"#,
    );
    let end_portal_json = (
        "blocks/minecraft/end_portal.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:end_portal", "states": {}},
                "components": {
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
                    "sc:portal": {
                        "kind": "end",
                        "destination": {"mode": "dimension_link", "channel": "end"},
                        "arrival": "platform_or_respawn",
                        "charge_ticks_survival": 1,
                        "charge_ticks_creative": 1,
                        "exit_clearance_ticks": 5,
                        "cooldown_ticks": 10,
                        "priority": 10,
                        "travel_sound": "mob.endermen.portal",
                        "entities": {
                            "players": true,
                            "mobs": true,
                            "inanimate": true,
                            "items": true,
                            "deny_entities": ["minecraft:ender_dragon", "minecraft:wither"],
                            "non_player_can_create_structure": true,
                            "charge_ticks_non_player": 1,
                            "non_player_cooldown_ticks": 300
                        }
                    }
                },
                "sc:protocol_runtime_ids": [30]
            }
        }"#,
    );
    let end_frame_json = (
        "blocks/minecraft/end_portal_frame.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {
                    "identifier": "minecraft:end_portal_frame",
                    "default_states": {
                        "end_portal_eye_bit": [false, true],
                        "minecraft:cardinal_direction": ["south", "east", "north", "west"]
                    }
                },
                "components": {
                    "minecraft:destructible_by_mining": {"value": -1.0},
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 13, 16]}
                },
                "sc:protocol_runtime_ids": [40, 41, 42, 43, 44, 45, 46, 47]
            }
        }"#,
    );
    let lava_json = (
        "blocks/minecraft/lava.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:lava", "default_states": {"liquid_depth": [0]}},
                "components": {
                    "sc:liquid": {"kind": "lava"},
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
                },
                "sc:protocol_runtime_ids": [50]
            }
        }"#,
    );

    let raw_files = [
        air_json,
        stone_json,
        obsidian_json,
        fire_json,
        portal_json,
        end_portal_json,
        end_frame_json,
        lava_json,
    ];
    let mut refs = Vec::new();
    let mut files = Vec::new();
    for (rel, body) in raw_files {
        refs.push((rel, body.as_bytes()));
        files.push(parse_block_file("test", rel, body.as_bytes()).expect("block json parses"));
    }
    let bundle = BlockJsonBundle {
        schema_version: 1,
        network_id_mode: "hashed".to_string(),
        fingerprint: fingerprint_bundle(&refs, "hashed"),
        files,
        loot_tables: BTreeMap::new(),
    };
    let (snapshot, _) =
        compile_bundle(&bundle, "test", &BlockBundleBudgets::default(), &|_| None, &|_| true)
            .expect("bundle compiles");

    let block_registry = BlockStateRegistry::from_block_snapshot(&snapshot);
    let mut flags_table = BlockComponentFlags::default();
    flags_table.build_from_snapshot(&snapshot);
    let json_registry = BlockJsonRegistry::new();
    json_registry.publish(Arc::new(snapshot));

    let items = ItemRegistry::new();
    let flint_id = 330_u16;
    let ender_eye_id = 466_u16;
    let obsidian_hash = block_registry
        .runtime_id(block_registry.state_of("minecraft:obsidian", &[]).unwrap())
        .unwrap()
        .0;
    let _ = items.register(ItemDefinition::new(flint_id, "minecraft:flint_and_steel").max_stack_size(1));
    let _ = items.register(ItemDefinition::new(ender_eye_id, "minecraft:ender_eye").max_stack_size(64));
    let _ = items.register(
        ItemDefinition::new(49, "minecraft:obsidian")
            .block(obsidian_hash)
            .max_stack_size(64),
    );

    let mut item_components = ItemComponentTable::new();
    item_components.insert(
        flint_id,
        serde_json::from_value(serde_json::json!({
            "sc:use_place_block": {
                "block": "minecraft:fire",
                "sound": "fire.ignite",
                "cost": "durability",
                "require_solid_below": true
            },
            "minecraft:durability": { "max_durability": 65 }
        }))
        .unwrap(),
    );
    item_components.insert(
        ender_eye_id,
        serde_json::from_value(serde_json::json!({
            "sc:end_portal_eye": {}
        }))
        .unwrap(),
    );

    let wear_table = WearTable::new();
    wear_table.insert(
        flint_id,
        WearProfile {
            max_durability: 65,
            damage_chance: (100, 100),
            costs: sc_packloader::item::DurabilityCosts::default(),
        },
    );

    let world = World::new();
    world.insert_resource(block_registry);
    world.insert_resource(flags_table);
    world.insert_resource(json_registry);
    world.insert_resource(items);
    world.insert_resource(item_components);
    world.insert_resource(wear_table);
    world.insert_resource(BlockChangeQueue::default());
    world.insert_resource(BlockChangedQueue::default());
    world.insert_resource(PendingBlockChangeLoads::default());
    world.insert_resource(BlockTickClock::default());
    world.insert_resource(BlockUpdateQueue::default());
    world.insert_resource(BlockUpdateStats::default());
    world.insert_resource(BlockPlacementReservations::default());
    world.insert_resource(BreakSettlementReceipts::default());
    world.insert_resource(crate::item::ItemDropStore::default());
    world.insert_resource(NetworkOutbox::default());
    world.insert_resource(PendingInventoryResync::default());
    world.insert_resource(PendingConnectionFaults::default());
    world.insert_resource(PlayerProfileStore::default());
    world.insert_resource(TransferCoordinator::default());
    world.insert_resource(PortalNeighborQueue::default());
    world.insert_resource(PortalTransitCoordinator::default());
    world.insert_resource(GameWorldMap::default());
    world.insert_resource(Events::<PlaceBlockRequest>::new());
    world.insert_resource(Events::<BreakBlockRequest>::new());
    world.insert_resource(Events::<BlockChangeResult>::new());
    world.insert_resource(Events::<BlockChanged>::new());
    world.insert_resource(Events::<TransferRequest>::new());
    world.insert_resource(Events::<TransferReceipt>::new());
    world.insert_resource(Events::<DimensionChangeAckEvent>::new());

    let palette = PortalPalette::from_world(&world);
    (world, palette, flint_id, ender_eye_id)
}

fn dim_overworld() -> DimensionType {
    DimensionType::vanilla_overworld()
}

fn dim_nether(scale: f64) -> DimensionType {
    let mut dim = DimensionType::vanilla_the_nether();
    dim.coordinate_scale = scale;
    dim
}

fn dim_end() -> DimensionType {
    DimensionType::vanilla_the_end()
}

fn test_group_id() -> WorldGroupId {
    WorldGroupId(Uuid::from_u128(1))
}

fn test_world_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join("sc-portal-tests").join(name)
}

fn mount_trio_worlds(
    world: &World,
    nether_policy_override: Option<f64>,
) -> (MinecraftWorldId, MinecraftWorldId, MinecraftWorldId) {
    let group_id = test_group_id();
    let mut manager = MinecraftWorldManager::new();
    manager.ensure_group(
        group_id,
        "world",
        test_world_path("world"),
        WorldGroupPolicy {
            nether_scale_override: nether_policy_override,
            ..Default::default()
        },
        true,
    );

    let ow_id = MinecraftWorldId::random();
    let nether_id = MinecraftWorldId::random();
    let end_id = MinecraftWorldId::random();

    let mut ow_data = MinecraftWorldData::default();
    ow_data.world_type = Some(WorldType::Overworld);
    ow_data.spawn_x = 12;
    ow_data.spawn_y = 65;
    ow_data.spawn_z = -8;
    let ow = MinecraftWorld::new(
        ow_id,
        "world".to_string(),
        test_world_path("world"),
        ow_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, dim_overworld());

    let mut n_data = MinecraftWorldData::default();
    n_data.world_type = Some(WorldType::TheNether);
    let n_dim = dim_nether(nether_policy_override.unwrap_or(8.0));
    let nether = MinecraftWorld::new(
        nether_id,
        "world_nether".to_string(),
        test_world_path("world_nether"),
        n_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, n_dim);

    let mut e_data = MinecraftWorldData::default();
    e_data.world_type = Some(WorldType::TheEnd);
    let end = MinecraftWorld::new(
        end_id,
        "world_the_end".to_string(),
        test_world_path("world_the_end"),
        e_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, dim_end());

    let ow_id = manager.push_world_in_group(group_id, WorldType::Overworld, ow);
    let nether_id = manager.push_world_in_group(group_id, WorldType::TheNether, nether);
    let end_id = manager.push_world_in_group(group_id, WorldType::TheEnd, end);

    {
        let mut gw = world.get_resource_mut::<GameWorldMap>().unwrap();
        gw.insert(
            GameWorldId(0),
            GameWorldEntry::from_world(manager.get_world(&ow_id).unwrap()),
        );
        gw.insert(
            GameWorldId(1),
            GameWorldEntry::from_world(manager.get_world(&nether_id).unwrap()),
        );
        gw.insert(
            GameWorldId(2),
            GameWorldEntry::from_world(manager.get_world(&end_id).unwrap()),
        );
    }

    world.insert_resource(manager);
    (ow_id, nether_id, end_id)
}

fn cache_chunk(
    world: &World,
    world_id: &MinecraftWorldId,
    cpos: ChunkPosition,
    fill_stone_below_y: Option<i32>,
    stone: BlockRuntimeId,
) {
    let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
    let mc = mgr.get_world(world_id).unwrap();
    let (min_y, max_y) = mc.vertical_bounds();
    let dim = mc.storage_dimension_id();
    let key = ChunkKey::new(dim, cpos);
    let col = mc.chunk_provider.insert_empty_chunk(key, min_y, max_y).unwrap();
    if let Some(top_y) = fill_stone_below_y {
        let mut guard = col.write();
        for lx in 0..16_u8 {
            for lz in 0..16_u8 {
                for y in min_y..=top_y.min(max_y) {
                    guard.set_block_at(0, lx, y, lz, stone);
                }
            }
        }
    }
}

fn write_cached_block(
    world: &World,
    world_id: &MinecraftWorldId,
    pos: BlockPosition,
    state: BlockRuntimeId,
) {
    let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
    let mc = mgr.get_world(world_id).unwrap();
    let dim = mc.storage_dimension_id();
    let cpos = ChunkPosition::from_world(pos.x, pos.z);
    let key = ChunkKey::new(dim, cpos);
    let col = mc.chunk_provider.cached_chunk(key).expect("chunk must be cached");
    let mut guard = col.write();
    let lx = pos.x.rem_euclid(16) as u8;
    let lz = pos.z.rem_euclid(16) as u8;
    assert!(guard.set_block_at(0, lx, pos.y, lz, state).is_some());
}

fn read_cached_block(
    world: &World,
    world_id: &MinecraftWorldId,
    pos: BlockPosition,
) -> Option<BlockRuntimeId> {
    let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
    block_at(&mgr, world_id, &pos)
}

fn spawn_test_player(
    world: &World,
    world_id: &MinecraftWorldId,
    pos: Position,
    gamemode: Gamemode,
) -> EntityId {
    let inv = PlayerInventory::new(36);
    let mut cdata = MinecraftClientData::default();
    cdata.display_name = "PortalTester".to_string();
    cdata.uuid = Uuid::new_v4();
    cdata.gamemode = gamemode;

    let entity = world.spawn((
        MinecraftEntityId(42),
        world_id.clone(),
        Transform::new(
            pos,
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
                head_yaw: 0.0,
            },
        ),
        PhysicsBody::player(),
        inv,
    ));
    world.add_component(&entity, MinecraftClient::new(entity, world.clone(), cdata));
    entity
}

struct PortalTestSystems {
    place: Box<dyn System>,
    reserve: Box<dyn System>,
    cleanup: Box<dyn System>,
    apply: Box<dyn System>,
    facts: Box<dyn System>,
    transit: Box<dyn System>,
    transfer: Box<dyn System>,
    transfer_req_reader: ManualEventReader<TransferRequest>,
}

impl PortalTestSystems {
    fn new() -> Self {
        Self {
            place: Box::new(handle_place_block.into_system()),
            reserve: Box::new(resolve_block_placement_reservations.into_system()),
            cleanup: Box::new(portal_cleanup_tick.into_system()),
            apply: Box::new(apply_block_changes.into_system()),
            facts: Box::new(block_changed_to_outbox.into_system()),
            transit: Box::new(portal_transit_tick.into_system()),
            transfer: Box::new(transfer_tick.into_system()),
            transfer_req_reader: ManualEventReader::default(),
        }
    }

    fn step_block_pipeline(&mut self, world: &World) {
        self.place.run(world);
        self.cleanup.run(world);
        self.apply.run(world);
        self.facts.run(world);
        self.reserve.run(world);
    }

    fn read_transfer_requests(&mut self, world: &World) -> Vec<TransferRequest> {
        let events = world.get_resource::<Events<TransferRequest>>().unwrap();
        self.transfer_req_reader.read(&events).cloned().collect()
    }
}

fn build_obsidian_frame(
    world: &World,
    world_id: &MinecraftWorldId,
    palette: &PortalPalette,
    origin: BlockPosition,
    axis: NetherPortalAxis,
    width: i32,
    height: i32,
) {
    let (hx, hz) = axis.unit_h();
    for w in 0..width {
        write_cached_block(
            world,
            world_id,
            BlockPosition::new(origin.x + hx * w, origin.y - 1, origin.z + hz * w),
            palette.obsidian,
        );
        write_cached_block(
            world,
            world_id,
            BlockPosition::new(origin.x + hx * w, origin.y + height, origin.z + hz * w),
            palette.obsidian,
        );
    }
    for dy in 0..height {
        write_cached_block(
            world,
            world_id,
            BlockPosition::new(origin.x - hx, origin.y + dy, origin.z - hz),
            palette.obsidian,
        );
        write_cached_block(
            world,
            world_id,
            BlockPosition::new(origin.x + hx * width, origin.y + dy, origin.z + hz * width),
            palette.obsidian,
        );
    }
}

#[test]
fn nether_frame_detection_accepts_2x3_and_21x21_with_optional_corners_and_fire() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    let reg = world.get_resource::<BlockStateRegistry>().unwrap();
    let stone = reg.runtime_id(reg.state_of("minecraft:stone", &[]).unwrap()).unwrap();
    drop(reg);

    for cx in -1..=2 {
        for cz in -1..=2 {
            cache_chunk(&world, &ow_id, ChunkPosition::new(cx, cz), Some(0), stone);
        }
    }

    // 2x3 along X without corners.
    let origin = BlockPosition::new(4, 10, 4);
    build_obsidian_frame(&world, &ow_id, &palette, origin, NetherPortalAxis::X, 2, 3);
    write_cached_block(&world, &ow_id, BlockPosition::new(5, 11, 4), palette.fire.unwrap());
    let read_fn = |p: BlockPosition| read_cached_block(&world, &ow_id, p);
    let frame = detect_nether_portal_frame(&read_fn, -64, 319, BlockPosition::new(5, 12, 4), &palette)
        .expect("2x3 frame without corners + fire interior is valid");
    assert_eq!(frame.axis, NetherPortalAxis::X);
    assert_eq!(frame.bottom_origin, origin);
    assert_eq!((frame.width, frame.height), (2, 3));

    // Max size 21x21 along Z.
    let big_origin = BlockPosition::new(-10, 5, -10);
    build_obsidian_frame(&world, &ow_id, &palette, big_origin, NetherPortalAxis::Z, 21, 21);
    let big = detect_nether_portal_frame(&read_fn, -64, 319, BlockPosition::new(-10, 20, 0), &palette)
        .expect("21x21 max Nether portal must succeed");
    assert_eq!(big.axis, NetherPortalAxis::Z);
    assert_eq!((big.width, big.height), (21, 21));

    // Too small (1x3) & too large (22x3) fail.
    let small_origin = BlockPosition::new(12, 10, 12);
    build_obsidian_frame(&world, &ow_id, &palette, small_origin, NetherPortalAxis::X, 1, 3);
    assert!(detect_nether_portal_frame(&read_fn, -64, 319, small_origin, &palette).is_none());

    let wide_origin = BlockPosition::new(-10, 30, -10);
    build_obsidian_frame(&world, &ow_id, &palette, wide_origin, NetherPortalAxis::X, 22, 3);
    assert!(detect_nether_portal_frame(&read_fn, -64, 319, wide_origin, &palette).is_none());
}

#[test]
fn flint_and_steel_ignites_nether_portal_consumes_durability_and_breaks_at_max() {
    let (world, palette, flint_id, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), None, palette.obsidian);

    let origin = BlockPosition::new(4, 10, 4);
    build_obsidian_frame(&world, &ow_id, &palette, origin, NetherPortalAxis::X, 2, 3);

    let player = spawn_test_player(&world, &ow_id, Position::new(4.5, 10.0, 2.0), Gamemode::Survival);
    let inv = world.get_component::<PlayerInventory>(&player).unwrap();
    inv.set(0, ItemStack::new(flint_id, 1));
    assert!(inv.set_selected_slot(0));

    let mut sys = PortalTestSystems::new();
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(4, 9, 4), // obsidian floor
        face: 1,                               // UP -> (4, 10, 4)
        hotbar_slot: 0,
        item_id: flint_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);

    let portal_x = palette.nether_portal_x.unwrap();
    for dy in 0..3 {
        for dx in 0..2 {
            assert_eq!(
                read_cached_block(&world, &ow_id, BlockPosition::new(4 + dx, 10 + dy, 4)),
                Some(portal_x),
                "cell ({}, {}) should ignite",
                4 + dx,
                10 + dy
            );
        }
    }
    assert_eq!(inv.get(0).unwrap().damage, 1);

    let sounds: Vec<SoundCue> = world
        .get_resource_mut::<NetworkOutbox>()
        .unwrap()
        .drain()
        .into_iter()
        .filter_map(|i| match i {
            NetworkIntent::PlaySound(p) => Some(p.cue),
            _ => None,
        })
        .collect();
    assert!(sounds.contains(&SoundCue::FlintAndSteelUse));

    // Break at max_durability (damage = 64 -> breaks on use).
    inv.set(
        0,
        ItemStack {
            damage: 64,
            ..ItemStack::new(flint_id, 1)
        },
    );
    write_cached_block(&world, &ow_id, BlockPosition::new(2, 9, 2), palette.obsidian);
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(2, 9, 2),
        face: 1,
        hotbar_slot: 0,
        item_id: flint_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);
    assert_eq!(read_cached_block(&world, &ow_id, BlockPosition::new(2, 10, 2)), palette.fire);
    assert!(inv.get(0).unwrap().is_empty(), "flint_and_steel must break at max durability 65");
}

#[test]
fn flint_and_steel_stale_expectation_rolls_back_durability() {
    let (world, palette, flint_id, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), None, palette.obsidian);
    write_cached_block(&world, &ow_id, BlockPosition::new(3, 9, 3), palette.obsidian);

    let player = spawn_test_player(&world, &ow_id, Position::new(3.5, 10.0, 2.0), Gamemode::Survival);
    let inv = world.get_component::<PlayerInventory>(&player).unwrap();
    inv.set(0, ItemStack::new(flint_id, 1));
    assert!(inv.set_selected_slot(0));

    let mut sys = PortalTestSystems::new();
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(3, 9, 3),
        face: 1,
        hotbar_slot: 0,
        item_id: flint_id as i32,
        click_y: 1.0,
    });
    sys.place.run(&world);
    assert_eq!(inv.get(0).unwrap().damage, 1, "optimistic wear reserved");
    write_cached_block(&world, &ow_id, BlockPosition::new(3, 10, 3), palette.obsidian);

    sys.apply.run(&world);
    sys.reserve.run(&world);
    assert_eq!(inv.get(0).unwrap().damage, 0, "stale expectation rolled back durability");
    let intents = world.get_resource_mut::<NetworkOutbox>().unwrap().drain();
    assert!(
        !intents
            .iter()
            .any(|i| matches!(i, NetworkIntent::PlaySound(p) if p.cue == SoundCue::FlintAndSteelUse)),
        "rejected ignition must not emit FlintAndSteelUse sound"
    );
}

#[test]
fn breaking_one_obsidian_cascades_and_clears_entire_nether_portal() {
    let (world, palette, flint_id, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), None, palette.obsidian);

    let origin = BlockPosition::new(4, 10, 4);
    build_obsidian_frame(&world, &ow_id, &palette, origin, NetherPortalAxis::X, 3, 4);
    // Second separate Z-axis portal nearby that must remain intact.
    let z_origin = BlockPosition::new(12, 10, 4);
    build_obsidian_frame(&world, &ow_id, &palette, z_origin, NetherPortalAxis::Z, 2, 3);
    for dy in 0..3 {
        for dz in 0..2 {
            write_cached_block(
                &world,
                &ow_id,
                BlockPosition::new(12, 10 + dy, 4 + dz),
                palette.nether_portal_z.unwrap(),
            );
        }
    }

    let player = spawn_test_player(&world, &ow_id, Position::new(5.0, 10.0, 2.0), Gamemode::Creative);
    let mut sys = PortalTestSystems::new();
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(4, 9, 4),
        face: 1,
        hotbar_slot: 0,
        item_id: flint_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);
    assert_eq!(
        read_cached_block(&world, &ow_id, BlockPosition::new(6, 13, 4)),
        palette.nether_portal_x
    );

    // Break ONE side obsidian block at (3, 12, 4).
    world.get_resource_mut::<BlockChangeQueue>().unwrap().push(BlockChange {
        world_id: ow_id.clone(),
        position: BlockPosition::new(3, 12, 4),
        layer: 0,
        state: palette.air,
        cause: BlockChangeCause::Player(player),
        flags: update_flags::DEFAULT,
    });
    sys.step_block_pipeline(&world);
    sys.step_block_pipeline(&world);

    for dy in 0..4 {
        for dx in 0..3 {
            assert_eq!(
                read_cached_block(&world, &ow_id, BlockPosition::new(4 + dx, 10 + dy, 4)),
                Some(palette.air),
                "all 12 X-portal panes must cascade to air"
            );
        }
    }
    assert_eq!(
        read_cached_block(&world, &ow_id, BlockPosition::new(12, 10, 4)),
        palette.nether_portal_z,
        "unrelated Z portal must remain untouched"
    );
}

#[test]
fn fluid_replacing_one_pane_cascades_but_preserves_the_fluid_cell() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), None, palette.obsidian);

    let origin = BlockPosition::new(4, 10, 4);
    build_obsidian_frame(&world, &ow_id, &palette, origin, NetherPortalAxis::X, 3, 4);
    for dy in 0..4 {
        for dx in 0..3 {
            write_cached_block(
                &world,
                &ow_id,
                BlockPosition::new(4 + dx, 10 + dy, 4),
                palette.nether_portal_x.unwrap(),
            );
        }
    }

    let mut sys = PortalTestSystems::new();
    // 流体（此处用已注册的 lava 状态代表）冲毁其中一格门片。
    let wet = BlockPosition::new(5, 11, 4);
    let lava = {
        let registry = world.get_resource::<BlockStateRegistry>().unwrap();
        registry
            .state_of(
                "minecraft:lava",
                &[("liquid_depth", BlockPropertyValue::Int(0))],
            )
            .and_then(|id| registry.runtime_id(id))
            .expect("lava fixture state")
            .0
    };
    world
        .get_resource_mut::<BlockChangeQueue>()
        .unwrap()
        .push(BlockChange {
            world_id: ow_id.clone(),
            position: wet,
            layer: 0,
            state: BlockRuntimeId(lava),
            cause: BlockChangeCause::Plugin,
            flags: update_flags::DEFAULT,
        });
    // 第一次：落盘 + 记录 PortalNeighborQueue；第二次：cleanup 级联清理其余门片。
    sys.step_block_pipeline(&world);
    sys.step_block_pipeline(&world);

    assert_eq!(
        read_cached_block(&world, &ow_id, wet),
        Some(BlockRuntimeId(lava)),
        "已被流体占据的格子不得被清理写入覆写成空气"
    );
    let mut cleared = 0;
    for dy in 0..4 {
        for dx in 0..3 {
            let pos = BlockPosition::new(4 + dx, 10 + dy, 4);
            if pos == wet {
                continue;
            }
            assert_eq!(
                read_cached_block(&world, &ow_id, pos),
                Some(palette.air),
                "其余门片必须整面级联熄灭"
            );
            cleared += 1;
        }
    }
    assert_eq!(cleared, 11);
}

#[test]
fn nether_portal_8_to_1_scaling_policy_override_and_worker_portal_creation() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, nether_id, _) = mount_trio_worlds(&world, None);

    let nether_center = ChunkPosition::from_world(100, -20);
    let stone = palette
        .solid_blocks
        .iter()
        .copied()
        .map(BlockRuntimeId)
        .find(|&id| id != palette.obsidian)
        .unwrap_or(palette.obsidian);
    for dcx in -1..=1 {
        for dcz in -1..=1 {
            cache_chunk(
                &world,
                &nether_id,
                ChunkPosition::new(nether_center.x + dcx, nether_center.z + dcz),
                Some(63),
                stone,
            );
        }
    }

    let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
    let nether = mgr.get_world(&nether_id).unwrap();
    let mut chunks = HashMap::new();
    for dcx in -1..=1 {
        for dcz in -1..=1 {
            let cpos = ChunkPosition::new(nether_center.x + dcx, nether_center.z + dcz);
            let col = nether.chunk_provider.cached_chunk(nether.chunk_key(cpos)).unwrap();
            chunks.insert(cpos, col);
        }
    }

    let plan = plan_nether_portal_link(
        &chunks,
        100,
        64,
        -20,
        NETHER_ENTRY_SEARCH_RADIUS,
        0,
        127,
        NetherPortalAxis::Z,
        90.0,
        &palette,
    );
    assert!(!plan.reused_existing);
    let portal_z = palette.nether_portal_z.unwrap();
    assert_eq!(
        plan.blocks_to_build.iter().filter(|(_, s)| *s == portal_z).count(),
        6,
        "new portal must build 6 portal panes"
    );
    assert!(
        plan.blocks_to_build
            .iter()
            .filter(|(_, s)| *s == palette.obsidian)
            .count()
            >= 14,
        "new portal must build obsidian frame"
    );

    drop(mgr);
    for (pos, state) in plan.blocks_to_build {
        write_cached_block(&world, &nether_id, pos, state);
    }
    let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
    let nether = mgr.get_world(&nether_id).unwrap();
    let mut refreshed_chunks = HashMap::new();
    for &cpos in chunks.keys() {
        refreshed_chunks.insert(
            cpos,
            nether.chunk_provider.cached_chunk(nether.chunk_key(cpos)).unwrap(),
        );
    }
    let reused = plan_nether_portal_link(
        &refreshed_chunks,
        104,
        70,
        -15,
        NETHER_ENTRY_SEARCH_RADIUS,
        0,
        127,
        NetherPortalAxis::Z,
        0.0,
        &palette,
    );
    assert!(reused.reused_existing);
    assert!(reused.blocks_to_build.is_empty());
    assert!((reused.landing_position.y - 64.0).abs() < 0.01);
    drop(mgr);

    let (world_4, _, _, _) = build_portal_test_world();
    let (ow4, n4, _) = mount_trio_worlds(&world_4, Some(4.0));
    let mgr4 = world_4.get_resource::<MinecraftWorldManager>().unwrap();
    let ow4_w = mgr4.get_world(&ow4).unwrap();
    let n4_w = mgr4.get_world(&n4).unwrap();
    let ratio = super::effective_coordinate_scale(ow4_w, &mgr4)
        / super::effective_coordinate_scale(n4_w, &mgr4);
    assert!((ratio - 0.25).abs() < 1e-6);
    let _ = ow_id;
}

#[test]
fn player_portal_charge_80_ticks_creative_1_tick_and_exit_clearance_prevents_loop() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, nether_id, _) = mount_trio_worlds(&world, None);
    let stone = palette.obsidian;
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(9), stone);
    cache_chunk(&world, &nether_id, ChunkPosition::new(0, 0), Some(9), stone);

    build_obsidian_frame(&world, &ow_id, &palette, BlockPosition::new(8, 10, 8), NetherPortalAxis::X, 2, 3);
    for dy in 0..3 {
        for dx in 0..2 {
            write_cached_block(
                &world,
                &ow_id,
                BlockPosition::new(8 + dx, 10 + dy, 8),
                palette.nether_portal_x.unwrap(),
            );
        }
    }

    let mut sys = PortalTestSystems::new();
    let surv = spawn_test_player(&world, &ow_id, Position::new(8.5, 10.0, 8.5), Gamemode::Survival);

    for _ in 0..79 {
        sys.transit.run(&world);
    }
    assert_eq!(world.get_resource::<PortalTransitCoordinator>().unwrap().in_flight_count(), 0);
    assert_eq!(
        world
            .get_component::<PortalPlayerState>(&surv)
            .unwrap()
            .inner
            .read()
            .charge_ticks,
        79
    );

    // Step out -> resets charge to 0 cleanly.
    world.get_component::<Transform>(&surv).unwrap().write().position = Position::new(4.0, 10.0, 4.0);
    sys.transit.run(&world);
    assert_eq!(
        world
            .get_component::<PortalPlayerState>(&surv)
            .unwrap()
            .inner
            .read()
            .charge_ticks,
        0
    );

    // Step back in and run full 80 ticks -> triggers async portal planner & TransferRequest!
    world.get_component::<Transform>(&surv).unwrap().write().position = Position::new(8.5, 10.0, 8.5);
    for _ in 0..PORTAL_CHARGE_TICKS_SURVIVAL {
        sys.transit.run(&world);
    }
    let mut emitted = Vec::new();
    for _ in 0..50 {
        sys.transit.run(&world);
        sys.apply.run(&world);
        emitted = sys.read_transfer_requests(&world);
        if !emitted.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(!emitted.is_empty(), "80-tick survival portal charge must emit TransferRequest");
    let req = emitted.into_iter().next().unwrap();
    assert_eq!(req.target_space_id, nether_id);
    let land = req.target_position;
    let landing_pane = read_cached_block(
        &world,
        &nether_id,
        BlockPosition::new(land.x.floor() as i32, land.y.floor() as i32, land.z.floor() as i32),
    );
    assert!(
        landing_pane.is_some_and(|id| palette.is_nether_portal(id)),
        "landing cell inside Nether must hold constructed portal pane"
    );

    // Simulate successful transfer arrival INSIDE the Nether portal block -> must_exit_portal fence!
    world.remove_component::<MinecraftWorldId>(&surv);
    world.add_component(&surv, nether_id.clone());
    world.get_component::<Transform>(&surv).unwrap().write().position = land;
    world.send_event(TransferReceipt {
        operation_id: 99,
        entity: surv,
        target_space_id: nether_id,
        outcome: TransferOutcome::Succeeded,
    });
    for _ in 0..100 {
        sys.transit.run(&world);
    }
    let ps = world
        .get_component::<PortalPlayerState>(&surv)
        .unwrap()
        .inner
        .read()
        .clone();
    assert!(ps.must_exit_portal);
    assert_eq!(ps.charge_ticks, 0);
    assert_eq!(world.get_resource::<PortalTransitCoordinator>().unwrap().in_flight_count(), 0);

    // Step clear of portal for EXIT_CLEARANCE_TICKS -> fence clears; Creative player triggers in 1 tick!
    world.get_component::<Transform>(&surv).unwrap().write().position =
        Position::new(land.x + 2.0, land.y, land.z);
    for _ in 0..EXIT_CLEARANCE_TICKS {
        sys.transit.run(&world);
    }
    assert!(
        !world
            .get_component::<PortalPlayerState>(&surv)
            .unwrap()
            .inner
            .read()
            .must_exit_portal
    );

    let creative = spawn_test_player(&world, &ow_id, Position::new(8.5, 10.0, 8.5), Gamemode::Creative);
    sys.transit.run(&world);
    assert_eq!(world.get_resource::<PortalTransitCoordinator>().unwrap().in_flight_count(), 1);
    let _ = creative;
}

#[test]
fn stale_world_instance_rejects_in_flight_portal_prep_fail_closed() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(9), palette.obsidian);
    write_cached_block(&world, &ow_id, BlockPosition::new(2, 10, 2), palette.end_portal.unwrap());

    let mut sys = PortalTestSystems::new();
    let player = spawn_test_player(&world, &ow_id, Position::new(2.5, 10.0, 2.5), Gamemode::Survival);
    sys.transit.run(&world);
    assert_eq!(world.get_resource::<PortalTransitCoordinator>().unwrap().in_flight_count(), 1);

    // Bump target WorldInstanceId before prep publishes -> stale-instance rejection!
    {
        let mut mgr = world.get_resource_mut::<MinecraftWorldManager>().unwrap();
        let end_id = mgr.resolve_sibling(&ow_id, "minecraft:the_end").unwrap().world_id.clone();
        let end_mut = mgr.get_world_mut(&end_id).unwrap();
        let new_inst = WorldInstanceId::allocate();
        assert_ne!(end_mut.instance_id, new_inst);
        end_mut.instance_id = new_inst;
    }

    sys.transit.run(&world);
    assert_eq!(world.get_resource::<PortalTransitCoordinator>().unwrap().in_flight_count(), 0);
    assert!(sys.read_transfer_requests(&world).is_empty());
    let _ = (player, WorldInstanceId::new(0));
}

#[test]
fn end_portal_eye_insertion_rotation_validation_activation_and_break() {
    let (world, palette, _, ender_eye_id) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(9), palette.obsidian);

    let center = BlockPosition::new(8, 12, 8);
    for (idx, (ox, oz, facing)) in super::end::END_RING_SLOTS.iter().enumerate() {
        let p = BlockPosition::new(center.x + ox, center.y, center.z + oz);
        if idx == 0 {
            let wrong_empty = palette.end_portal_frame_id(false, FrameFacing::North).unwrap();
            write_cached_block(&world, &ow_id, p, wrong_empty);
        } else {
            let filled = palette.end_portal_frame_id(true, *facing).unwrap();
            write_cached_block(&world, &ow_id, p, filled);
        }
    }

    let player = spawn_test_player(&world, &ow_id, Position::new(8.5, 13.0, 8.5), Gamemode::Survival);
    let inv = world.get_component::<PlayerInventory>(&player).unwrap();
    inv.set(0, ItemStack::new(ender_eye_id, 2));
    assert!(inv.set_selected_slot(0));

    let mut sys = PortalTestSystems::new();
    let target_slot = BlockPosition::new(7, 12, 6);
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: target_slot,
        face: 1,
        hotbar_slot: 0,
        item_id: ender_eye_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);
    sys.step_block_pipeline(&world);

    assert_eq!(inv.get(0).unwrap().count, 1, "1 ender eye consumed");
    assert_eq!(
        palette.end_portal_frame_state(read_cached_block(&world, &ow_id, target_slot).unwrap()),
        Some(EndPortalFrameState {
            eye_bit: true,
            facing: FrameFacing::North
        })
    );
    assert_ne!(
        read_cached_block(&world, &ow_id, center),
        palette.end_portal,
        "misoriented frame must NEVER activate 3x3 End portal"
    );

    let right_empty = palette.end_portal_frame_id(false, FrameFacing::South).unwrap();
    write_cached_block(&world, &ow_id, target_slot, right_empty);
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: target_slot,
        face: 1,
        hotbar_slot: 0,
        item_id: ender_eye_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);
    sys.step_block_pipeline(&world);

    assert!(inv.get(0).unwrap().is_empty(), "2nd ender eye consumed");
    for dx in -1..=1 {
        for dz in -1..=1 {
            assert_eq!(
                read_cached_block(&world, &ow_id, BlockPosition::new(center.x + dx, center.y, center.z + dz)),
                palette.end_portal,
                "all 9 End portal pit cells must ignite"
            );
        }
    }
    let sounds: Vec<SoundCue> = world
        .get_resource_mut::<NetworkOutbox>()
        .unwrap()
        .drain()
        .into_iter()
        .filter_map(|i| match i {
            NetworkIntent::PlaySound(p) => Some(p.cue),
            _ => None,
        })
        .collect();
    assert!(sounds.contains(&SoundCue::EndPortalEyePlace));
    assert!(sounds.contains(&SoundCue::EndPortalSpawn));

    world.get_resource_mut::<BlockChangeQueue>().unwrap().push(BlockChange {
        world_id: ow_id.clone(),
        position: BlockPosition::new(center.x, center.y, center.z + 2),
        layer: 0,
        state: palette.air,
        cause: BlockChangeCause::Player(player),
        flags: update_flags::DEFAULT,
    });
    sys.step_block_pipeline(&world);
    sys.step_block_pipeline(&world);
    for dx in -1..=1 {
        for dz in -1..=1 {
            assert_eq!(
                read_cached_block(&world, &ow_id, BlockPosition::new(center.x + dx, center.y, center.z + dz)),
                Some(palette.air),
                "broken End frame must shatter all 9 end_portal tiles"
            );
        }
    }
}

/// 回归：末地之眼写入必须向客户端下发一次**可见**的方块更新。
///
/// 早期实现为了抑制默认 `BlockPlace` 音，把 `NO_GRAPHIC` 当成"已有专属音效"的
/// 内部标记一起写进 `BlockChange.flags`。该位同时会被发到客户端，客户端据此
/// 跳过方块重绘：服务端框架已变成 `end_portal_eye_bit=true`、音效也正常播放，
/// 但画面里的框架仍是没有眼睛的空框架（直到该区段因别的原因重建网格）。
#[test]
fn end_portal_eye_placement_broadcasts_visible_block_update() {
    let (world, palette, _, ender_eye_id) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(9), palette.obsidian);

    let frame_pos = BlockPosition::new(8, 12, 8);
    let empty = palette
        .end_portal_frame_id(false, FrameFacing::North)
        .expect("empty frame state");
    let filled = palette
        .end_portal_frame_id(true, FrameFacing::North)
        .expect("eye-filled frame state");
    write_cached_block(&world, &ow_id, frame_pos, empty);

    let player = spawn_test_player(&world, &ow_id, Position::new(8.5, 13.0, 8.5), Gamemode::Survival);
    let inv = world.get_component::<PlayerInventory>(&player).unwrap();
    inv.set(0, ItemStack::new(ender_eye_id, 1));
    assert!(inv.set_selected_slot(0));

    let mut sys = PortalTestSystems::new();
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: frame_pos,
        face: 1,
        hotbar_slot: 0,
        item_id: ender_eye_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);
    sys.step_block_pipeline(&world);

    assert_eq!(
        read_cached_block(&world, &ow_id, frame_pos),
        Some(filled),
        "服务端必须写入带眼睛的框架状态"
    );

    let intents = world.get_resource_mut::<NetworkOutbox>().unwrap().drain();
    let update = intents
        .iter()
        .find_map(|intent| match intent {
            NetworkIntent::UpdateBlock(u)
                if u.x == frame_pos.x && u.y == frame_pos.y && u.z == frame_pos.z =>
            {
                Some(u)
            }
            _ => None,
        })
        .expect("放入末地之眼后必须广播该框架的 UpdateBlock");

    assert_eq!(
        update.runtime_id, filled.0,
        "客户端必须收到 end_portal_eye_bit=true 的运行时状态"
    );
    assert_ne!(
        update.flags & update_flags::NETWORK,
        0,
        "缺少 NETWORK 位则不会真正下发"
    );
    assert_eq!(
        update.flags & update_flags::NO_GRAPHIC,
        0,
        "玩法写入不得携带 NO_GRAPHIC：客户端会跳过重绘，框架看起来仍是空框架"
    );
    assert_eq!(
        update.flags & update_flags::SILENT_PLACE,
        0,
        "内部标记不得泄漏到线上 flags"
    );
}

#[test]
fn end_portal_entry_builds_5x5_obsidian_platform_and_exit_resolves_respawn() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, _, end_id) = mount_trio_worlds(&world, None);

    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(11), palette.obsidian);
    write_cached_block(&world, &ow_id, BlockPosition::new(8, 12, 8), palette.end_portal.unwrap());
    cache_chunk(&world, &end_id, ChunkPosition::new(6, -1), Some(60), palette.obsidian);
    cache_chunk(&world, &end_id, ChunkPosition::new(6, 0), Some(60), palette.obsidian);
    cache_chunk(&world, &end_id, ChunkPosition::new(0, 0), Some(60), palette.obsidian);
    write_cached_block(&world, &end_id, BlockPosition::new(0, 65, 0), palette.end_portal.unwrap());

    let mut sys = PortalTestSystems::new();
    let player = spawn_test_player(&world, &ow_id, Position::new(8.5, 12.0, 8.5), Gamemode::Survival);
    world.add_component(
        &player,
        RespawnAnchor {
            world_group: test_group_id(),
            dimension_identifier: "minecraft:overworld".to_string(),
            x: 200,
            y: 72,
            z: -40,
        },
    );

    sys.transit.run(&world);
    sys.transit.run(&world);
    sys.apply.run(&world);

    let req = sys
        .read_transfer_requests(&world)
        .into_iter()
        .next()
        .expect("End portal emits TransferRequest");
    assert_eq!(req.target_space_id, end_id);
    assert!((req.target_position.x - 100.5).abs() < 0.01);
    assert!((req.target_position.y - 49.0).abs() < 0.01);
    assert!((req.target_position.z - 0.5).abs() < 0.01);

    for dx in -2..=2 {
        for dz in -2..=2 {
            assert_eq!(
                read_cached_block(
                    &world,
                    &end_id,
                    BlockPosition::new(
                        END_PLATFORM_CENTER_X + dx,
                        END_PLATFORM_FLOOR_Y,
                        END_PLATFORM_CENTER_Z + dz
                    )
                ),
                Some(palette.obsidian)
            );
            for dy in 1..=3 {
                assert_eq!(
                    read_cached_block(
                        &world,
                        &end_id,
                        BlockPosition::new(
                            END_PLATFORM_CENTER_X + dx,
                            END_PLATFORM_FLOOR_Y + dy,
                            END_PLATFORM_CENTER_Z + dz
                        )
                    ),
                    Some(palette.air)
                );
            }
        }
    }

    // End -> Overworld return resolves player's RespawnAnchor!
    world.remove_component::<MinecraftWorldId>(&player);
    world.add_component(&player, end_id);
    {
        let state = world.get_component::<PortalPlayerState>(&player).unwrap();
        let mut g = state.inner.write();
        g.must_exit_portal = false;
        g.cooldown_ticks = 0;
        g.charge_ticks = 0;
    }
    world.get_component::<Transform>(&player).unwrap().write().position = Position::new(0.5, 65.0, 0.5);
    sys.transit.run(&world);
    sys.transit.run(&world);

    let return_req = sys
        .read_transfer_requests(&world)
        .into_iter()
        .next()
        .expect("End exit portal returns to Overworld");
    assert_eq!(return_req.target_space_id, ow_id);
    assert!(return_req.respawn);
    assert!((return_req.target_position.x - 200.5).abs() < 0.01);
    assert!((return_req.target_position.y - 72.0).abs() < 0.01);
    assert!((return_req.target_position.z - (-39.5)).abs() < 0.01);
    let _ = (sys.transfer, TransferCoordinator::default());
}

#[test]
fn use_place_block_component_places_block_with_custom_sound_and_enforces_preconditions() {
    let (world, palette, flint_id, _) = build_portal_test_world();
    let (ow_id, _, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(8), palette.obsidian);

    // Register a custom consumable placer item that places fire with a custom sound.
    let custom_spark_id = 900_u16;
    {
        let items = world.get_resource::<ItemRegistry>().unwrap();
        let _ = items.register(ItemDefinition::new(custom_spark_id, "custom:spark_wand").max_stack_size(16));
    }
    {
        let mut table = world.get_resource_mut::<ItemComponentTable>().unwrap();
        table.insert(
            custom_spark_id,
            serde_json::from_value(serde_json::json!({
                "sc:use_place_block": {
                    "block": "minecraft:fire",
                    "sound": "custom.spark.zap",
                    "cost": "consume",
                    "require_solid_below": true
                }
            }))
            .unwrap(),
        );
    }

    let player = spawn_test_player(&world, &ow_id, Position::new(4.5, 9.0, 2.0), Gamemode::Survival);
    let inv = world.get_component::<PlayerInventory>(&player).unwrap();
    inv.set(0, ItemStack::new(custom_spark_id, 2));
    inv.set(1, ItemStack::new(flint_id, 1));
    assert!(inv.set_selected_slot(0));

    let mut sys = PortalTestSystems::new();

    // 1. Clicking underside of a suspended obsidian block leaves air beneath -> require_solid_below rejects!
    write_cached_block(&world, &ow_id, BlockPosition::new(5, 13, 5), palette.obsidian);
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(5, 13, 5),
        face: 0, // DOWN -> (5, 12, 5), whose below (5, 11, 5) is air
        hotbar_slot: 0,
        item_id: custom_spark_id as i32,
        click_y: 0.0,
    });
    sys.step_block_pipeline(&world);
    assert_eq!(read_cached_block(&world, &ow_id, BlockPosition::new(5, 12, 5)), Some(palette.air));
    assert_eq!(inv.get(0).unwrap().count, 2, "rejected use must not spend stack");

    // 2. Clicking top of solid obsidian at (5, 8, 5) -> places fire, consumes 1, emits SoundCue::Custom("custom.spark.zap").
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(5, 8, 5),
        face: 1, // UP -> (5, 9, 5), below is obsidian at y=8
        hotbar_slot: 0,
        item_id: custom_spark_id as i32,
        click_y: 1.0,
    });
    sys.step_block_pipeline(&world);
    assert_eq!(read_cached_block(&world, &ow_id, BlockPosition::new(5, 9, 5)), palette.fire);
    assert_eq!(inv.get(0).unwrap().count, 1);

    let sounds: Vec<SoundCue> = world
        .get_resource_mut::<NetworkOutbox>()
        .unwrap()
        .drain()
        .into_iter()
        .filter_map(|i| match i {
            NetworkIntent::PlaySound(p) => Some(p.cue),
            _ => None,
        })
        .collect();
    assert!(
        sounds.contains(&SoundCue::Custom(Arc::from("custom.spark.zap"))),
        "custom sound must flow through SoundCue::Custom"
    );

    // 3. Stale expectation rolls back custom consumable stack & emits no ghost sound.
    world.send_event(PlaceBlockRequest {
        entity: player,
        position: BlockPosition::new(6, 8, 6),
        face: 1,
        hotbar_slot: 0,
        item_id: custom_spark_id as i32,
        click_y: 1.0,
    });
    sys.place.run(&world);
    assert!(inv.get(0).unwrap().is_empty());
    write_cached_block(&world, &ow_id, BlockPosition::new(6, 9, 6), palette.obsidian);
    sys.apply.run(&world);
    sys.reserve.run(&world);
    assert_eq!(inv.get(0).unwrap().count, 1, "rolled back consumed stack cleanly");
    let intents = world.get_resource_mut::<NetworkOutbox>().unwrap().drain();
    assert!(
        !intents.iter().any(|i| matches!(i, NetworkIntent::PlaySound(p) if matches!(p.cue, SoundCue::Custom(_)))),
        "rejected custom placement must not emit ghost custom sound"
    );
}

fn spawn_test_ecs_entity(
    world: &World,
    world_id: &MinecraftWorldId,
    game_world_id: GameWorldId,
    runtime_id: u64,
    identifier: &str,
    is_mob: bool,
    pos: Position,
) -> EntityId {
    let chunk_key = {
        let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc = mgr.get_world(world_id).unwrap();
        mc.chunk_key(ChunkPosition::from_world(
            pos.x.floor() as i32,
            pos.z.floor() as i32,
        ))
    };
    let loc = {
        let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc = mgr.get_world(world_id).unwrap();
        EntityLocation::from_world(mc, game_world_id)
    };
    let entity = world.spawn((
        MinecraftEntityId(runtime_id),
        world_id.clone(),
        loc,
        Transform::new(
            pos,
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
                head_yaw: 0.0,
            },
        ),
        PhysicsBody::default(),
        MinecraftEntity {
            format_version: "1.20.0".to_string(),
            description: Some(MinecraftEntityDescription {
                identifier: identifier.to_string(),
                runtime_identifier: None,
                spawn_category: None,
                is_spawnable: true,
                is_summonable: true,
                is_experimental: false,
            }),
        },
        EntityChunkKey(Some(chunk_key)),
    ));
    if is_mob {
        world.add_component(&entity, MinecraftMob);
    }
    if let Some(mut index) = world.get_resource_mut::<ChunkEntityIndex>() {
        index.insert(world_id, chunk_key, entity);
    }
    entity
}

fn republish_portal_blocks(
    world: &World,
    portal_components: serde_json::Value,
    extra_blocks: &[(&str, &str)],
) -> Arc<PortalPalette> {
    let air_json = (
        "blocks/minecraft/air.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:air", "states": {}},
                "components": {
                    "sc:replaceable": true,
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
                },
                "sc:protocol_runtime_ids": [1]
            }
        }"#,
    );
    let stone_json = (
        "blocks/minecraft/stone.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:stone", "states": {}},
                "components": {
                    "minecraft:destructible_by_mining": {"value": 1.5},
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]}
                },
                "sc:protocol_runtime_ids": [2]
            }
        }"#,
    );
    let obsidian_json = (
        "blocks/minecraft/obsidian.json",
        r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:obsidian", "states": {}},
                "components": {
                    "minecraft:destructible_by_mining": {"value": 35.0},
                    "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]}
                },
                "sc:protocol_runtime_ids": [3]
            }
        }"#,
    );
    let portal_body = serde_json::json!({
        "format_version": "1.10.0",
        "minecraft:block": {
            "description": {
                "identifier": "minecraft:portal",
                "default_states": {"portal_axis": ["unknown", "x", "z"]}
            },
            "components": portal_components,
            "sc:protocol_runtime_ids": [20, 21, 22]
        }
    })
    .to_string();

    let mut owned_specs: Vec<(String, String)> = vec![
        (air_json.0.to_string(), air_json.1.to_string()),
        (stone_json.0.to_string(), stone_json.1.to_string()),
        (obsidian_json.0.to_string(), obsidian_json.1.to_string()),
        ("blocks/minecraft/portal.json".to_string(), portal_body),
    ];
    for (path, body) in extra_blocks {
        owned_specs.push(((*path).to_string(), (*body).to_string()));
    }

    let refs: Vec<(&str, &[u8])> = owned_specs
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_bytes()))
        .collect();
    let files: Vec<_> = owned_specs
        .iter()
        .map(|(p, b)| parse_block_file("test", p, b.as_bytes()).expect("block json parses"))
        .collect();
    let bundle = BlockJsonBundle {
        schema_version: 1,
        network_id_mode: "hashed".to_string(),
        fingerprint: fingerprint_bundle(&refs, "hashed"),
        files,
        loot_tables: BTreeMap::new(),
    };
    let (snapshot, _) =
        compile_bundle(&bundle, "test", &BlockBundleBudgets::default(), &|_| None, &|_| true)
            .expect("bundle compiles");
    let block_registry = BlockStateRegistry::from_block_snapshot(&snapshot);
    let mut flags_table = BlockComponentFlags::default();
    flags_table.build_from_snapshot(&snapshot);

    world.insert_resource(block_registry);
    world.insert_resource(flags_table);
    world
        .get_resource::<BlockJsonRegistry>()
        .unwrap()
        .publish(Arc::new(snapshot));
    PortalPalette::from_world(world)
}

#[test]
fn non_player_mob_and_inanimate_policies_with_waiting_block_commit_and_visibility_fence() {
    let (world, palette, _, _) = build_portal_test_world();
    world.insert_resource(ChunkEntityIndex::default());
    let (ow_id, nether_id, end_id) = mount_trio_worlds(&world, None);

    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(63), palette.obsidian);
    cache_chunk(&world, &end_id, ChunkPosition::new(6, -1), None, palette.obsidian);
    cache_chunk(&world, &end_id, ChunkPosition::new(6, 0), None, palette.obsidian);
    write_cached_block(
        &world,
        &ow_id,
        BlockPosition::new(4, 65, 4),
        palette.end_portal.unwrap(),
    );

    let pig = spawn_test_ecs_entity(
        &world,
        &ow_id,
        GameWorldId(0),
        101,
        "minecraft:pig",
        true,
        Position::new(4.5, 65.0, 4.5),
    );
    let dragon = spawn_test_ecs_entity(
        &world,
        &ow_id,
        GameWorldId(0),
        102,
        "minecraft:ender_dragon",
        true,
        Position::new(4.5, 65.0, 4.5),
    );
    let ow_chunk_key = world.get_component::<EntityChunkKey>(&pig).unwrap().0.unwrap();

    let mut sys = PortalTestSystems::new();
    // Tick 1: Pig triggers End portal charge & enters LoadingChunks; Ender Dragon is denied by deny_entities.
    // Tick 2: Pig finishes LoadingChunks, schedules End obsidian platform blocks, and parks in
    // WaitingBlockCommit BEFORE apply_block_changes runs.
    sys.transit.run(&world);
    sys.transit.run(&world);
    assert_eq!(
        world.get_component::<MinecraftWorldId>(&pig).unwrap().as_ref(),
        &ow_id,
        "pig must wait in WaitingBlockCommit before destination blocks commit"
    );
    assert_eq!(
        world.get_component::<MinecraftWorldId>(&dragon).unwrap().as_ref(),
        &ow_id,
        "boss mob in deny_entities must never enter portal"
    );
    assert_eq!(
        world
            .get_resource::<PortalTransitCoordinator>()
            .unwrap()
            .non_player_in_flight_count(),
        1
    );

    // Apply platform blocks (PostUpdate) -> Tick 3 sees BlockChangeResult, fences visibility, and transfers pig!
    sys.apply.run(&world);
    assert_eq!(
        read_cached_block(
            &world,
            &end_id,
            BlockPosition::new(END_PLATFORM_CENTER_X, END_PLATFORM_FLOOR_Y, END_PLATFORM_CENTER_Z)
        ),
        Some(palette.obsidian)
    );
    sys.transit.run(&world);

    assert_eq!(
        world.get_component::<MinecraftWorldId>(&pig).unwrap().as_ref(),
        &end_id
    );
    assert_eq!(
        world.get_component::<EntityLocation>(&pig).unwrap().space_id,
        end_id
    );
    assert_eq!(
        world.get_component::<EntityLocation>(&dragon).unwrap().space_id,
        ow_id
    );
    let pig_tf = *world.get_component::<Transform>(&pig).unwrap().read();
    assert!((pig_tf.position.x - 100.5).abs() < 0.01);
    assert!((pig_tf.position.y - 49.0).abs() < 0.01);
    assert!((pig_tf.position.z - 0.5).abs() < 0.01);
    assert_eq!(pig_tf.velocity.x, 0.0);
    assert_eq!(pig_tf.velocity.y, 0.0);
    assert_eq!(pig_tf.velocity.z, 0.0);
    assert_eq!(
        world.get_component::<EntityChunkKey>(&pig).unwrap().0,
        None,
        "fence_entity_visibility must reset EntityChunkKey for viewer_sync re-indexing"
    );
    assert!(
        !world
            .get_resource::<ChunkEntityIndex>()
            .unwrap()
            .entities_in(&ow_id, ow_chunk_key)
            .contains(&pig),
        "old world ChunkEntityIndex must drop transferred mob"
    );
    let pig_portal = world
        .get_component::<PortalPlayerState>(&pig)
        .unwrap()
        .inner
        .read()
        .clone();
    assert!(pig_portal.must_exit_portal);
    assert_eq!(pig_portal.cooldown_ticks, 299);

    // Now test `mobs: false, inanimate: true` via sc:portal policy reload.
    let updated_palette = republish_portal_blocks(
        &world,
        serde_json::json!({
            "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
            "sc:portal": {
                "kind": "nether",
                "destination": {"mode": "dimension_link", "channel": "nether"},
                "arrival": "link_or_build_portal",
                "entities": {
                    "players": true,
                    "mobs": false,
                    "inanimate": true,
                    "items": false,
                    "non_player_can_create_structure": false,
                    "charge_ticks_non_player": 1,
                    "non_player_cooldown_ticks": 50
                }
            }
        }),
        &[],
    );
    cache_chunk(&world, &nether_id, ChunkPosition::new(0, 0), Some(63), updated_palette.obsidian);
    let portal_x = updated_palette.nether_portal_x.unwrap();
    // Build a small portal pane in Overworld at (8, 65, 8) AND matching existing pane in Nether at (1, 65, 1).
    write_cached_block(&world, &ow_id, BlockPosition::new(8, 65, 8), portal_x);
    write_cached_block(&world, &nether_id, BlockPosition::new(1, 65, 1), portal_x);

    let denied_sheep = spawn_test_ecs_entity(
        &world,
        &ow_id,
        GameWorldId(0),
        103,
        "minecraft:sheep",
        true,
        Position::new(8.5, 65.0, 8.5),
    );
    let boat = spawn_test_ecs_entity(
        &world,
        &ow_id,
        GameWorldId(0),
        104,
        "minecraft:boat",
        false,
        Position::new(8.5, 65.0, 8.5),
    );
    {
        let items = world.get_resource::<ItemRegistry>().unwrap();
        let _ = items.register(ItemDefinition::new(2, "minecraft:stone").max_stack_size(64));
        let mut drops = world.get_resource_mut::<ItemDropStore>().unwrap();
        let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
        let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
        assert!(drops.spawn_checked(
            ow_id.clone(),
            ItemStack::new(2, 1),
            Position::new(8.5, 65.15, 8.5),
            Velocity::default(),
            &items,
            &mut pub_,
        ));
    }

    for _ in 0..40 {
        sys.transit.run(&world);
        if world.get_component::<MinecraftWorldId>(&boat).unwrap().as_ref() == &nether_id {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    assert_eq!(
        world.get_component::<MinecraftWorldId>(&boat).unwrap().as_ref(),
        &nether_id,
        "inanimate entity must pass when entities.inanimate = true"
    );
    assert_eq!(
        world.get_component::<MinecraftWorldId>(&denied_sheep).unwrap().as_ref(),
        &ow_id,
        "mob must stay when entities.mobs = false"
    );
    assert_eq!(
        world.get_resource::<ItemDropStore>().unwrap().count_in_world(&ow_id),
        1,
        "item drop must stay when entities.items = false"
    );
    assert_eq!(
        world.get_resource::<ItemDropStore>().unwrap().count_in_world(&nether_id),
        0,
        "item drop must not reach destination when entities.items = false"
    );
}

#[test]
fn item_drop_portal_transit_respects_policy_waiting_commit_cooldown_and_capacity() {
    let (world, palette, _, _) = build_portal_test_world();
    let (ow_id, nether_id, end_id) = mount_trio_worlds(&world, None);

    {
        let items = world.get_resource::<ItemRegistry>().unwrap();
        let _ = items.register(ItemDefinition::new(1, "minecraft:apple").max_stack_size(64));
    }

    let stone = palette
        .solid_blocks
        .iter()
        .copied()
        .map(BlockRuntimeId)
        .find(|&id| id != palette.obsidian)
        .unwrap_or(palette.obsidian);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(63), stone);
    for dcx in -1..=1 {
        for dcz in -1..=1 {
            cache_chunk(&world, &nether_id, ChunkPosition::new(dcx, dcz), Some(63), stone);
        }
    }

    // Place a lit Overworld portal pane at (8, 65, 8) -> maps 8:1 to (1, 65, 1) in Nether (empty, worker creates portal).
    write_cached_block(
        &world,
        &ow_id,
        BlockPosition::new(8, 65, 8),
        palette.nether_portal_x.unwrap(),
    );

    {
        let items = world.get_resource::<ItemRegistry>().unwrap();
        let mut drops = world.get_resource_mut::<ItemDropStore>().unwrap();
        let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
        let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
        assert!(drops.spawn_checked(
            ow_id.clone(),
            ItemStack::new(1, 3),
            Position::new(8.5, 65.15, 8.5),
            Velocity::new(0.2, 0.1, 0.0),
            &items,
            &mut pub_,
        ));
        let _ = outbox.drain();
    }

    let mut sys = PortalTestSystems::new();
    // Advance until async worker finishes and pushes destination portal blocks into BlockChangeQueue.
    let mut queued = false;
    for _ in 0..80 {
        sys.transit.run(&world);
        if !world.get_resource::<BlockChangeQueue>().unwrap().is_empty() {
            queued = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(queued, "worker must enqueue Nether portal blocks for item drop");

    // Must NOT move drop before WaitingBlockCommit observes BlockChangeResult!
    {
        let drops = world.get_resource::<ItemDropStore>().unwrap();
        assert_eq!(drops.count_in_world(&ow_id), 1);
        assert_eq!(drops.count_in_world(&nether_id), 0);
    }

    sys.apply.run(&world);
    sys.transit.run(&world);

    {
        let drops = world.get_resource::<ItemDropStore>().unwrap();
        assert_eq!(drops.count_in_world(&ow_id), 0, "drop must despawn from source");
        assert_eq!(drops.count_in_world(&nether_id), 1, "drop must spawn in destination");
        let dst_items = drops.active_drops_in(&nether_id);
        assert_eq!(dst_items.len(), 1);
        assert_eq!(dst_items[0].1.count, 3);
    }

    let intents = world.get_resource_mut::<NetworkOutbox>().unwrap().drain();
    assert!(
        intents
            .iter()
            .any(|i| matches!(i, NetworkIntent::DespawnItemEntity(d) if d.world_id == ow_id)),
        "source world DespawnItemEntity must be emitted"
    );
    assert!(
        intents
            .iter()
            .any(|i| matches!(i, NetworkIntent::SpawnItemEntity(s) if s.world_id == nether_id && s.stack.count == 3)),
        "destination world SpawnItemEntity must be emitted"
    );

    // Subsequent ticks must NOT bounce item back while portal_cooldown_ticks == 300 > 0!
    for _ in 0..10 {
        sys.transit.run(&world);
    }
    assert_eq!(world.get_resource::<ItemDropStore>().unwrap().count_in_world(&ow_id), 0);
    assert_eq!(world.get_resource::<ItemDropStore>().unwrap().count_in_world(&nether_id), 1);

    // Destination capacity saturation guard: fill end_id to MAX_ACTIVE_DROPS_PER_WORLD,
    // verify transfer_drop_between_worlds fails closed without losing source drop!
    {
        let items = world.get_resource::<ItemRegistry>().unwrap();
        let mut drops = world.get_resource_mut::<ItemDropStore>().unwrap();
        let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
        let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
        for _ in 0..ItemDropStore::MAX_ACTIVE_DROPS_PER_WORLD {
            assert!(drops.spawn_checked(
                end_id.clone(),
                ItemStack::new(1, 1),
                Position::new(0.5, 65.0, 0.5),
                Velocity::default(),
                &items,
                &mut pub_,
            ));
        }
        let mut cursor = 0;
        let cand = drops
            .collect_portal_drop_candidates(&mut cursor, ItemDropStore::MAX_ACTIVE_DROPS_PER_WORLD + 8)
            .into_iter()
            .find(|c| c.world_id == nether_id)
            .expect("source drop in nether_id");
        assert!(
            drops
                .transfer_drop_between_worlds(
                    &nether_id,
                    cand.handle,
                    &end_id,
                    Position::new(100.5, 49.0, 0.5),
                    300,
                    &mut pub_,
                )
                .is_none(),
            "saturated destination store must reject drop transfer without data loss"
        );
        assert_eq!(drops.count_in_world(&nether_id), 1);
        assert_eq!(drops.count_in_world(&end_id), ItemDropStore::MAX_ACTIVE_DROPS_PER_WORLD);
    }
}

#[test]
fn custom_sc_portal_fixed_dimension_fixed_position_and_custom_dimension_links() {
    let (world, _, _, _) = build_portal_test_world();
    let palette = republish_portal_blocks(
        &world,
        serde_json::json!({
            "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
        }),
        &[
            (
                "blocks/custom/link_rift.json",
                r#"{
                    "format_version": "1.10.0",
                    "minecraft:block": {
                        "description": {"identifier": "custom:link_rift", "states": {}},
                        "components": {
                            "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
                            "sc:portal": {
                                "kind": "rift",
                                "destination": {"mode": "dimension_link", "channel": "rift"},
                                "arrival": "dimension_spawn",
                                "charge_ticks_survival": 2,
                                "trigger_sound": "custom.rift.charge",
                                "trigger_sound_interval": 1,
                                "travel_sound": "custom.rift.arrive",
                                "entities": {"players": true, "mobs": false, "inanimate": false, "items": false}
                            }
                        },
                        "sc:protocol_runtime_ids": [500]
                    }
                }"#,
            ),
            (
                "blocks/custom/direct_gate.json",
                r#"{
                    "format_version": "1.10.0",
                    "minecraft:block": {
                        "description": {"identifier": "custom:direct_gate", "states": {}},
                        "components": {
                            "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
                            "sc:portal": {
                                "kind": "direct_gate",
                                "destination": {"mode": "fixed_dimension", "dimension": "custom:sky_arena"},
                                "arrival": {"fixed_position": {"x": 42, "y": 80, "z": -16}},
                                "charge_ticks_survival": 1,
                                "travel_sound": "custom.direct.warp"
                            }
                        },
                        "sc:protocol_runtime_ids": [501]
                    }
                }"#,
            ),
        ],
    );

    let group_id = test_group_id();
    let mut manager = MinecraftWorldManager::new();
    manager.ensure_group(group_id, "world", test_world_path("world"), Default::default(), true);

    let mut ow_dim = dim_overworld();
    ow_dim.portal.links.insert("rift".to_string(), "custom:sky_arena".to_string());
    let mut ow_data = MinecraftWorldData::default();
    ow_data.world_type = Some(WorldType::Overworld);
    let ow_mc = MinecraftWorld::new(
        MinecraftWorldId::random(),
        "world".to_string(),
        test_world_path("world"),
        ow_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, ow_dim);

    let mut sky_dim = DimensionType::vanilla_overworld();
    sky_dim.type_id = DimensionTypeId(10);
    sky_dim.identifier = "custom:sky_arena".to_string();
    sky_dim.storage.leveldb_dimension_id = 10;
    let mut sky_data = MinecraftWorldData::default();
    sky_data.world_type = Some(WorldType::Overworld);
    sky_data.spawn_x = 12;
    sky_data.spawn_y = 120;
    sky_data.spawn_z = -4;
    let sky_mc = MinecraftWorld::new(
        MinecraftWorldId::random(),
        "world_sky".to_string(),
        test_world_path("world_sky"),
        sky_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, sky_dim);

    let ow_id = manager.push_world_in_group(group_id, WorldType::Overworld, ow_mc);
    let sky_id = manager.push_world_in_group(group_id, WorldType::Overworld, sky_mc);
    world.insert_resource(manager);

    let reg = world.get_resource::<BlockStateRegistry>().unwrap().clone();
    let link_rift_id = reg.runtime_id(reg.state_of("custom:link_rift", &[]).unwrap()).unwrap();
    let direct_gate_id = reg.runtime_id(reg.state_of("custom:direct_gate", &[]).unwrap()).unwrap();

    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(63), palette.obsidian);
    cache_chunk(&world, &sky_id, ChunkPosition::new(0, -1), Some(63), palette.obsidian);
    cache_chunk(&world, &sky_id, ChunkPosition::from_world(42, -16), Some(79), palette.obsidian);
    write_cached_block(&world, &ow_id, BlockPosition::new(3, 65, 3), link_rift_id);
    write_cached_block(&world, &ow_id, BlockPosition::new(10, 65, 10), direct_gate_id);

    let p_link = spawn_test_player(&world, &ow_id, Position::new(3.5, 65.0, 3.5), Gamemode::Survival);
    let p_direct = spawn_test_player(&world, &ow_id, Position::new(10.5, 65.0, 10.5), Gamemode::Survival);

    let mut sys = PortalTestSystems::new();
    // Tick 1: p_link charges 1/2 (emits custom trigger_sound); p_direct completes 1/1 -> LoadingChunks.
    sys.transit.run(&world);
    assert!(sys.read_transfer_requests(&world).is_empty());

    // Tick 2: p_direct publishes FixedDimension + FixedPosition TransferRequest; p_link completes 2/2 -> LoadingChunks.
    sys.transit.run(&world);
    let first_reqs = sys.read_transfer_requests(&world);
    assert_eq!(first_reqs.len(), 1);
    assert_eq!(first_reqs[0].entity, p_direct);
    assert_eq!(first_reqs[0].target_space_id, sky_id);
    assert!((first_reqs[0].target_position.x - 42.5).abs() < 0.01);
    assert!((first_reqs[0].target_position.y - 80.0).abs() < 0.01);
    assert!((first_reqs[0].target_position.z - (-15.5)).abs() < 0.01);

    // Tick 3: p_link resolves custom channel "rift" to custom:sky_arena safe spawn!
    sys.transit.run(&world);
    let second_reqs = sys.read_transfer_requests(&world);
    assert_eq!(second_reqs.len(), 1);
    assert_eq!(second_reqs[0].entity, p_link);
    assert_eq!(second_reqs[0].target_space_id, sky_id);
    assert!((second_reqs[0].target_position.x - 12.0).abs() < 0.05);
    assert!((second_reqs[0].target_position.y - 120.0).abs() < 0.05);
    assert!((second_reqs[0].target_position.z - (-4.0)).abs() < 0.05);

    let cues: Vec<SoundCue> = world
        .get_resource_mut::<NetworkOutbox>()
        .unwrap()
        .drain()
        .into_iter()
        .filter_map(|i| match i {
            NetworkIntent::PlaySound(p) => Some(p.cue),
            _ => None,
        })
        .collect();
    assert!(cues.contains(&SoundCue::Custom(Arc::from("custom.rift.charge"))));
    assert!(cues.contains(&SoundCue::Custom(Arc::from("custom.rift.arrive"))));
    assert!(cues.contains(&SoundCue::Custom(Arc::from("custom.direct.warp"))));
}

#[test]
fn non_player_cannot_create_structure_when_policy_disallows_it() {
    let (world, _, _, _) = build_portal_test_world();
    let palette = republish_portal_blocks(
        &world,
        serde_json::json!({
            "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]},
            "sc:portal": {
                "kind": "nether",
                "destination": {"mode": "dimension_link", "channel": "nether"},
                "arrival": "link_or_build_portal",
                "entities": {
                    "players": true,
                    "mobs": true,
                    "inanimate": false,
                    "items": false,
                    "non_player_can_create_structure": false,
                    "charge_ticks_non_player": 1
                }
            }
        }),
        &[],
    );
    let (ow_id, nether_id, _) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(63), palette.obsidian);
    cache_chunk(&world, &nether_id, ChunkPosition::new(0, 0), Some(63), palette.obsidian);
    write_cached_block(
        &world,
        &ow_id,
        BlockPosition::new(8, 65, 8),
        palette.nether_portal_x.unwrap(),
    );

    let pig = spawn_test_ecs_entity(
        &world,
        &ow_id,
        GameWorldId(0),
        201,
        "minecraft:pig",
        true,
        Position::new(8.5, 65.0, 8.5),
    );
    let mut sys = PortalTestSystems::new();
    for _ in 0..40 {
        sys.transit.run(&world);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    assert_eq!(
        world.get_component::<MinecraftWorldId>(&pig).unwrap().as_ref(),
        &ow_id,
        "mob must stay in Overworld when no destination portal exists and structure creation is disabled"
    );
    assert_eq!(
        world.get_resource::<BlockChangeQueue>().unwrap().len(),
        0,
        "no portal/obsidian blocks may be queued when non_player_can_create_structure = false"
    );
}

#[test]
fn vanilla_pack_portals_allow_player_movement_walk_in_and_trigger_transfer() {
    use crate::movement::{movement_input_drain, PlayerMovement};
    use crate::net::PlayerInput;

    let (world, _, _, _) = build_portal_test_world();

    let raw_files: [(&str, &[u8]); 6] = [
        (
            "blocks/air.json",
            br#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:air","default_states":{}},"components":{"sc:replaceable":true,"minecraft:collision_box":{"enabled":false,"origin":[0,0,0],"size":[0,0,0]}},"sc:protocol_runtime_ids":[0]}}"#,
        ),
        (
            "blocks/obsidian.json",
            br#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:obsidian","default_states":{}},"components":{},"sc:protocol_runtime_ids":[49]}}"#,
        ),
        (
            "blocks/fire.json",
            br#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:fire","default_states":{"age":[0,1]}},"components":{"sc:replaceable":true,"minecraft:collision_box":{"enabled":false,"origin":[0,0,0],"size":[0,0,0]}},"sc:protocol_runtime_ids":[51,52]}}"#,
        ),
        (
            "blocks/portal.json",
            br#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {
                        "identifier": "minecraft:portal",
                        "default_states": {"portal_axis": ["unknown", "x", "z"]}
                    },
                    "components": {
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:unbreakable": {},
                        "sc:portal": {
                            "kind": "nether",
                            "destination": {"mode": "dimension_link", "channel": "nether"},
                            "arrival": "link_or_build_portal",
                            "charge_ticks_survival": 80,
                            "charge_ticks_creative": 1,
                            "exit_clearance_ticks": 5,
                            "cooldown_ticks": 10,
                            "priority": 0,
                            "trigger_sound": "portal.trigger",
                            "trigger_sound_interval": 20,
                            "travel_sound": "portal.travel",
                            "link_spec": {
                                "frame_block": "minecraft:obsidian",
                                "compressed_search_radius": 16,
                                "expanded_search_radius": 128,
                                "axis_property": "portal_axis"
                            },
                            "entities": {
                                "players": true,
                                "mobs": true,
                                "inanimate": true,
                                "items": true,
                                "deny_entities": ["minecraft:ender_dragon", "minecraft:wither"],
                                "non_player_can_create_structure": true,
                                "charge_ticks_non_player": 1,
                                "non_player_cooldown_ticks": 300
                            }
                        }
                    },
                    "sc:protocol_runtime_ids": [15998, 15999, 16000]
                }
            }"#,
        ),
        (
            "blocks/end_portal.json",
            br#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:end_portal", "default_states": {}},
                    "components": {
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:unbreakable": {},
                        "sc:portal": {
                            "kind": "end",
                            "destination": {"mode": "dimension_link", "channel": "end"},
                            "arrival": "platform_or_respawn",
                            "charge_ticks_survival": 1,
                            "charge_ticks_creative": 1,
                            "exit_clearance_ticks": 5,
                            "cooldown_ticks": 10,
                            "priority": 10,
                            "travel_sound": "mob.endermen.portal",
                            "entities": {
                                "players": true,
                                "mobs": true,
                                "inanimate": true,
                                "items": true,
                                "deny_entities": ["minecraft:ender_dragon", "minecraft:wither"],
                                "non_player_can_create_structure": true,
                                "charge_ticks_non_player": 1,
                                "non_player_cooldown_ticks": 300
                            }
                        }
                    },
                    "sc:protocol_runtime_ids": [15720]
                }
            }"#,
        ),
        (
            "blocks/end_portal_frame.json",
            br#"{"format_version":"1.10.0","minecraft:block":{"description":{"identifier":"minecraft:end_portal_frame","default_states":{"end_portal_eye_bit":[false,true],"minecraft:cardinal_direction":["south","east","north","west"]}},"components":{"sc:unbreakable":{}},"sc:protocol_runtime_ids":[12895,12898,12897,12896,12899,12902,12901,12900]}}"#,
        ),
    ];
    let refs: Vec<(&str, &[u8])> = raw_files.to_vec();
    let files = refs
        .iter()
        .map(|(p, b)| parse_block_file("test-pack", p, b).expect("parse portal block"))
        .collect();
    let bundle = BlockJsonBundle {
        schema_version: 1,
        network_id_mode: "hashed".to_string(),
        fingerprint: fingerprint_bundle(&refs, "hashed"),
        files,
        loot_tables: BTreeMap::new(),
    };
    let (snapshot, _) = compile_bundle(
        &bundle,
        "test-pack",
        &BlockBundleBudgets::default(),
        &|_| None,
        &|_| true,
    )
    .expect("compile portal blocks");
    let state_reg = BlockStateRegistry::from_block_snapshot(&snapshot);
    let mut flags_table = BlockComponentFlags::default();
    flags_table.build_from_snapshot(&snapshot);
    let json_reg = BlockJsonRegistry::new();
    json_reg.publish(Arc::new(snapshot));
    world.insert_resource(json_reg);
    world.insert_resource(state_reg);
    world.insert_resource(flags_table);
    world.insert_resource(PortalTransitCoordinator::default());

    let palette = PortalPalette::from_world(&world);
    let (ow_id, nether_id, end_id) = mount_trio_worlds(&world, None);
    cache_chunk(&world, &ow_id, ChunkPosition::new(0, 0), Some(63), palette.obsidian);
    cache_chunk(&world, &nether_id, ChunkPosition::new(0, 0), Some(63), palette.obsidian);
    cache_chunk(&world, &end_id, ChunkPosition::new(6, 0), None, palette.obsidian);
    cache_chunk(&world, &end_id, ChunkPosition::new(6, -1), None, palette.obsidian);

    // Build an existing obsidian Nether portal on the Nether side so planner resolves immediately.
    build_obsidian_frame(
        &world,
        &nether_id,
        &palette,
        BlockPosition::new(1, 64, 1),
        NetherPortalAxis::X,
        2,
        3,
    );
    write_cached_block(
        &world,
        &nether_id,
        BlockPosition::new(1, 64, 1),
        palette.nether_portal_x.unwrap(),
    );
    write_cached_block(
        &world,
        &ow_id,
        BlockPosition::new(8, 65, 8),
        palette.nether_portal_x.unwrap(),
    );
    write_cached_block(
        &world,
        &ow_id,
        BlockPosition::new(12, 65, 8),
        palette.end_portal.unwrap(),
    );

    // 1. Walk into Vanilla `minecraft:portal` via `movement_input_drain`.
    let player_nether =
        spawn_test_player(&world, &ow_id, Position::new(7.0, 64.0, 8.5), Gamemode::Creative);
    world.add_component(&player_nether, PlayerMovement::default());
    {
        let pm = world.get_component::<PlayerMovement>(&player_nether).unwrap();
        let mut s = pm.state.write();
        // 服务端权威推演下，一步跨 1.5 格不再合法（那是瞬移）：按每 tick 0.5 格
        // 的正常步行推进，最后一步踏进传送门。
        //
        // Under server-authoritative movement a 1.5-block step is no longer legal
        // (that is a teleport): walk in at 0.5 blocks per tick instead.
        for (i, x) in [7.0f32, 7.5, 8.0, 8.5].into_iter().enumerate() {
            s.push_input(
                PlayerInput {
                    feet_x: x,
                    feet_y: 64.0,
                    feet_z: 8.5,
                    yaw: 90.0,
                    move_z: 1.0,
                    tick: i as u64 + 1,
                    ..PlayerInput::default()
                },
                16,
            );
        }
    }
    let mut drain_sys = movement_input_drain.into_system();
    drain_sys.run(&world);

    let walked_pos = world
        .get_component::<Transform>(&player_nether)
        .unwrap()
        .read()
        .position;
    assert!(
        (walked_pos.x - 8.5).abs() < 1e-3,
        "movement_input_drain must allow stepping into Vanilla minecraft:portal, got {walked_pos:?}"
    );

    let mut sys = PortalTestSystems::new();
    let mut requests = Vec::new();
    for _ in 0..20 {
        sys.transit.run(&world);
        requests.extend(sys.read_transfer_requests(&world));
        if !requests.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        requests.len(),
        1,
        "walking into Vanilla Nether portal must trigger TransferRequest"
    );
    assert_eq!(requests[0].target_space_id, nether_id);

    // 2. Walk into Vanilla `minecraft:end_portal` via `movement_input_drain`.
    let player_end =
        spawn_test_player(&world, &ow_id, Position::new(11.0, 64.0, 8.5), Gamemode::Survival);
    world.add_component(&player_end, PlayerMovement::default());
    {
        let pm = world.get_component::<PlayerMovement>(&player_end).unwrap();
        let mut s = pm.state.write();
        // 同上：按每 tick 0.5 格的步行推进，避免被服务端权威推演判为瞬移。
        //
        // Same as above: walk at 0.5 blocks per tick so the authoritative
        // simulation does not classify the step as a teleport.
        for (i, x) in [11.0f32, 11.5, 12.0, 12.5].into_iter().enumerate() {
            s.push_input(
                PlayerInput {
                    feet_x: x,
                    feet_y: 64.0,
                    feet_z: 8.5,
                    yaw: 90.0,
                    move_z: 1.0,
                    tick: i as u64 + 1,
                    ..PlayerInput::default()
                },
                16,
            );
        }
    }
    drain_sys.run(&world);

    let walked_end = world
        .get_component::<Transform>(&player_end)
        .unwrap()
        .read()
        .position;
    assert!(
        (walked_end.x - 12.5).abs() < 1e-3,
        "movement_input_drain must allow stepping into Vanilla minecraft:end_portal, got {walked_end:?}"
    );

    requests.clear();
    for _ in 0..20 {
        sys.transit.run(&world);
        sys.apply.run(&world);
        requests.extend(sys.read_transfer_requests(&world));
        if !requests.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        requests.len(),
        1,
        "walking into Vanilla End portal must trigger TransferRequest"
    );
    assert_eq!(requests[0].target_space_id, end_id);
}


