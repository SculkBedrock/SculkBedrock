use super::*;
use crate::block::block_changed_to_outbox;
use crate::block::interaction::{
    block_at, handle_place_block, resolve_block_placement_reservations,
    BlockPlacementReservations, BreakBlockRequest, PlaceBlockRequest,
};
use crate::block::BreakSettlementReceipts;
use crate::net::{NetworkIntent, NetworkOutbox, PendingConnectionFaults, PendingInventoryResync, SoundCue};
use crate::profile::PlayerProfileStore;
use crate::respawn::RespawnAnchor;
use crate::transfer::{
    transfer_tick, DimensionChangeAckEvent, TransferCoordinator, TransferOutcome, TransferReceipt,
    TransferRequest,
};
use crate::world::{GameWorldEntry, GameWorldId, GameWorldMap, WorldGroupId};
use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::BlockComponentFlags;
use sc_block::update::{BlockTickClock, BlockUpdateQueue, BlockUpdateStats};
use sc_block::write::{
    apply_block_changes, BlockChange, BlockChangeCause, BlockChangeQueue, BlockChangeResult,
    BlockChanged, BlockChangedQueue, PendingBlockChangeLoads,
};
use sc_ecs::entity::EntityId;
use sc_ecs::event::reader::ManualEventReader;
use sc_ecs::event::Events;
use sc_ecs::system::{IntoSystem, System};
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Position, Rotation, Transform};
use sc_entity::MinecraftEntityId;
use sc_item::{ItemDefinition, ItemRegistry, ItemStack, PlayerInventory};
use sc_packloader::block::{
    fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
};
use sc_packloader::item::{ItemComponentTable, WearProfile, WearTable};
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::gamemode::Gamemode;
use sc_utils::world::client_data::MinecraftClientData;
use sc_utils::world::data::MinecraftWorldData;
use sc_utils::world::r#type::WorldType;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::dimension::{DimensionType, WorldInstanceId};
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
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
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
                    "minecraft:collision_box": {"enabled": false, "origin": [0,0,0], "size": [0,0,0]}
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

fn mount_trio_worlds(
    world: &World,
    nether_policy_override: Option<f64>,
) -> (MinecraftWorldId, MinecraftWorldId, MinecraftWorldId) {
    let group_id = test_group_id();
    let mut manager = MinecraftWorldManager::new();
    manager.ensure_group(
        group_id,
        "world",
        std::path::PathBuf::from("world"),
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
        ow_id.clone(),
        "world".to_string(),
        std::path::PathBuf::from("world"),
        ow_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, dim_overworld());

    let mut n_data = MinecraftWorldData::default();
    n_data.world_type = Some(WorldType::TheNether);
    let n_dim = dim_nether(nether_policy_override.unwrap_or(8.0));
    let nether = MinecraftWorld::new(
        nether_id.clone(),
        "world_nether".to_string(),
        std::path::PathBuf::from("world"),
        n_data,
        WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
    )
    .with_dimension_binding(group_id, n_dim);

    let mut e_data = MinecraftWorldData::default();
    e_data.world_type = Some(WorldType::TheEnd);
    let end = MinecraftWorld::new(
        end_id.clone(),
        "world_the_end".to_string(),
        std::path::PathBuf::from("world"),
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
    for (&cpos, _) in &chunks {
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
        target_space_id: nether_id.clone(),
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
    world.add_component(&player, end_id.clone());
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
