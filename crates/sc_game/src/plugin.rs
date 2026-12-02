//! `SCGamePlugin`: game-domain schedule plugin.
//!
//! Registers `WorldHub`/bus/outbox resources plus the default world instance,
//! and game commands (Update: multi-world hub_tick; PostUpdate: cross-world
//! dispatch, outbound intent skeleton).

use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::event::EnumEvents;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::local::Local;
use sc_ecs::params::resource::{Res, ResMut};
use sc_ecs::world::World;
use sc_log::t_log;
use sc_utils::event::SCExit;
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::structs::position::MinecraftPosition;
use sc_utils::world::r#type::WorldType;
use sc_world::chunk_view::ChunkView;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use std::sync::Arc;
use std::time::Duration;

use crate::block::BlockPlacementReservations;
use crate::block::{block_changed_to_outbox, BreakSettlementReceipts};
use crate::block::{
    AbortBreakRequest, BreakBlockRequest, CloseInventoryRequest, HeldSlotChanged,
    OpenInventoryRequest, PlaceBlockRequest, StartBreakRequest,
};
use crate::inventory::crafting::CraftRequestEvent;
use crate::item::{
    item_drop_tick, item_pickup_tick, ItemBiteEvent, ItemDropStore, ReleaseItemUseRequest,
    StartItemUseRequest,
};
use crate::movement::{movement_broadcast, movement_input_drain, movement_physics, PlayerMovement};
use crate::net::{
    flush_pending_inventory_resync, IntentPublisher, IntentReliability, IntentSendHooks,
    MovePlayer, NetworkOutbox, PendingConnectionFaults, PendingInventoryResync, PlayerMoveMode,
};
use crate::region::{
    region_tick, EntityRegion, RegionCommands, RegionDriver, RegionGrid, RegionHub, RegionId,
    RegionPhysicsCommand,
};
use crate::respawn::RespawnRequest;
use crate::transfer::{DimensionChangeAckEvent, TransferReceipt, TransferRequest};
use crate::world::{
    AnnouncementBus, CrossWorldPing, PingBus, PingMailbox, RegionPingBus, TeleportBus,
    TeleportRequest, WorldAnnouncement,
};
use crate::world::{
    GameWorldEntry, GameWorldId, GameWorldMap, PlayerGameWorld, TickCounter, WorldHub,
};
use sc_entity::motion::{PhysicsBody, Position, Rotation, Transform};
use sc_entity::MinecraftEntityId;
use sc_item::ItemRegistry;

/// Default game tick interval (20 TPS). Region drivers take any interval.
const GAME_TICK_INTERVAL: Duration = Duration::from_millis(50);
const TELEPORT_COMPLETE_TIMEOUT_TICKS: u32 = 100;

/// 游戏域的全部事件定义。
///
/// 新增游戏事件时在此添加变体；变体名需与包装的事件类型名一致。
///
/// All game-domain event definitions.
///
/// Add new game events as variants here; each variant name must match its wrapped event type name.
#[derive(Clone, Debug, sc_ecs::event::EnumEvents)]
pub enum GameEvents {
    BreakBlockRequest(BreakBlockRequest),
    PlaceBlockRequest(PlaceBlockRequest),
    HeldSlotChanged(HeldSlotChanged),
    StartBreakRequest(StartBreakRequest),
    AbortBreakRequest(AbortBreakRequest),
    OpenInventoryRequest(OpenInventoryRequest),
    CloseInventoryRequest(CloseInventoryRequest),
    RespawnRequest(RespawnRequest),
    CraftRequestEvent(CraftRequestEvent),
    /// 开始持续使用手持物品（进食等）。
    ///
    /// Started a sustained held-item use (eating and friends).
    StartItemUseRequest(StartItemUseRequest),
    /// 停止使用手持物品。
    ///
    /// Stopped using the held item.
    ReleaseItemUseRequest(ReleaseItemUseRequest),
    /// 客户端宣告咽下一口（`minecraft:food` 的结算信号）。
    ///
    /// The client declared one swallowed bite (the `minecraft:food` settlement signal).
    ItemBiteEvent(ItemBiteEvent),
    /// 客户端在收到 `ChangeDimension` 后返回 `PlayerAction(DIMENSION_CHANGE_ACK)`。
    DimensionChangeAckEvent(DimensionChangeAckEvent),
    /// 请求在五阶段 `TransferCoordinator` 中跨世界/跨维度传送实体。
    TransferRequest(TransferRequest),
    /// 跨维度事务终态回执（成功或有因中止）。
    TransferReceipt(TransferReceipt),
}

pub struct SCGamePlugin;

impl Plugin for SCGamePlugin {
    fn build(&self, app: &App) {
        GameEvents::add_events(app);
        app.insert_resource(WorldHub::default())
            .insert_resource(GameWorldMap::default())
            .insert_resource(PingBus::default())
            .insert_resource(TeleportBus::default())
            .insert_resource(AnnouncementBus::default())
            .insert_resource(NetworkOutbox::default())
            // Bounded fallback when outbound budget rejects reliable facts.
            .insert_resource(PendingInventoryResync::default())
            // Terminal states without resync paths register here for isolation.
            .insert_resource(PendingConnectionFaults::default())
            .insert_resource(BlockPlacementReservations::default())
            .insert_resource(ItemDropStore::default())
            // Block-entity identities ((world, pos) -> process entity).
            .insert_resource(crate::block_entity::BlockEntityIndex::default())
            // (world, chunk) -> 纳管实体：可见集索引，有界且可重算（丢了只导致一次重算）。
            // (world, chunk) -> managed entities: the bounded, recomputable visibility
            // index (losing it only costs a recompute).
            .insert_resource(crate::entity::visibility::ChunkEntityIndex::default())
            // Break drop idempotency receipts.
            .insert_resource(BreakSettlementReceipts::default())
            .insert_resource(IntentSendHooks::default())
            .insert_resource(RegionDriver::<RegionId>::default())
            .insert_resource(crate::profile::PlayerProfileStore::default())
            .insert_resource(crate::transfer::TransferCoordinator::default())
            .insert_resource(crate::portal::PortalNeighborQueue::default())
            .insert_resource(crate::portal::PortalTransitCoordinator::default())
            // Item registry (item to block mapping; filled after version packs load).
            .insert_resource(ItemRegistry::default())
            // Recipe snapshot (compiled from behavior packs; empty when missing).
            .insert_resource(crate::inventory::crafting::SharedRecipeRegistry::default())
            .insert_resource(crate::inventory::crafting::SharedItemTags::default())
            // Demo systems default off, overridden from server properties.
            .insert_resource(DemoSystems(false))
            .add_systems(
                sc_utils::schedule::SCLoad,
                (
                    init_demo_flag,
                    spawn_default_world,
                    spawn_demo_regions,
                    spawn_dimensions,
                ),
            )
            // Game-side systems.
            .add_systems(sc_utils::schedule::SCMovementInput, movement_input_drain)
            // Rejected inventory facts requeue here, ahead of this tick's producers.
            .add_systems(
                sc_utils::schedule::SCMovementInput,
                flush_pending_inventory_resync,
            )
            // 可见集同步：消费上一 tick 末的已送达区块与实体位置，因此本 tick 的
            // intro/outro 一定早于同 tick 的状态广播（顺序是设计的一部分）。
            // Visibility sync: it consumes last tick's delivered chunks and entity
            // positions, so this tick's intro/outro precede its state broadcasts.
            .add_systems(sc_utils::schedule::SCMovementInput, crate::entity::viewer_sync)
            .add_systems(sc_ecs::schedule::Update, movement_physics)
            .add_systems(sc_ecs::schedule::Update, item_drop_tick)
            // Pick up settled drops by player AABB.
            .add_systems(sc_ecs::schedule::Update, item_pickup_tick)
            // Furnace burn/cook tick (slot facts + coalesced progress).
            .add_systems(sc_ecs::schedule::Update, crate::furnace::process_tick)
            // Survival hunger tick (metabolic drain, starvation, regen).
            .add_systems(sc_ecs::schedule::Update, crate::hunger::hunger_tick)
            // Oxygen & drowning tick (air drain underwater, regen on surface, drowning damage).
            .add_systems(sc_ecs::schedule::Update, crate::oxygen::oxygen_tick)
            // Death-screen button flow (teleport + vitals + dismiss).
            .add_systems(sc_ecs::schedule::Update, crate::respawn::respawn_tick)
            .add_systems(sc_ecs::schedule::Update, crate::portal::portal_cleanup_tick)
            .add_systems(sc_ecs::schedule::Update, crate::portal::portal_transit_tick)
            .add_systems(sc_ecs::schedule::Update, crate::transfer::transfer_tick)
            .add_systems(sc_ecs::schedule::Update, demo_cross_world_transfer)
            .add_systems(sc_ecs::schedule::Update, update_player_region)
            // Authoritative block timing & scheduled/fluid updates; runs in Update before break checks.
            .add_systems(sc_ecs::schedule::Update, crate::block::block_tick)
            .add_systems(sc_ecs::schedule::Update, crate::block::advance_block_break)
            .add_systems(sc_utils::schedule::SCMovementBroadcast, movement_broadcast)
            .add_systems(sc_ecs::schedule::PostUpdate, crate::entity::removal_tick)
            .add_systems(sc_ecs::schedule::PostUpdate, block_changed_to_outbox)
            // (Game events register via `GameEvents::add_events` above.)
            .add_systems(
                sc_utils::schedule::SCEventUpdate,
                (
                    crate::block::drain_mining_actions,
                    crate::block::handle_start_break,
                    crate::block::handle_abort_break,
                    crate::block::handle_break_block,
                    crate::block::handle_place_block,
                    crate::block::handle_held_slot_changed,
                    // 持续使用（首版=食物）：先开始，再结束；同一 tick 内有序。
                    crate::item::handle_start_item_use,
                    crate::item::handle_release_item_use,
                    // 每咽下一口由 ActorEvent(FEED) 上报：真正的结算信号。
                    crate::item::handle_item_bite,
                    crate::block::resolve_block_placement_reservations,
                    crate::block::handle_open_inventory,
                    crate::block::handle_close_inventory,
                    crate::inventory::crafting::handle_craft_requests,
                ),
            )
            // Shutdown: stop region threads on SCExit (e.g. stop command).
            .add_systems(sc_ecs::schedule::Last, on_exit_shutdown_regions)
            .add_systems(sc_ecs::schedule::Update, hub_tick)
            .add_systems(
                sc_ecs::schedule::PostUpdate,
                (
                    dispatch_ping_events,
                    process_teleports,
                    complete_teleports,
                    process_announcements,
                ),
            );
    }
}

/// 由服务器属性控制的演示系统开关资源。
///
/// Resource holding demo-system switches controlled by server properties.
#[derive(sc_ecs::resource::Resource, Clone, Copy, Debug, Default)]
pub struct DemoSystems(pub bool);

/// Load the demo switch from server properties (default off).
fn init_demo_flag(world: World, mut demo: ResMut<DemoSystems>) {
    if let Some(properties) =
        world.get_resource::<sc_utils::game::structs::server_properties::ServerProperties>()
    {
        demo.0 = properties.demo_systems;
    }
    if demo.0 {
        log::info!("{}", t_log!("console.game.demo_on"));
    } else {
        log::info!("{}", t_log!("console.game.demo_off"));
    }
}

/// Stop all region threads and flush player profile writebacks on SCExit (e.g. stop command).
fn on_exit_shutdown_regions(
    world: World,
    mut driver: ResMut<RegionDriver<RegionId>>,
    mut reader: EventReader<SCExit>,
) {
    if reader.read().next().is_some() {
        driver.shutdown();
        if let Some(profiles) = world.get_resource::<crate::profile::PlayerProfileStore>() {
            let remaining = profiles.flush_and_shutdown(Duration::from_secs(3));
            if remaining > 0 {
                log::warn!("player profile shutdown flush ended with {remaining} dirty entry(ies)");
            }
        }
        log::info!("{}", t_log!("console.game.regions_stopped"));
        log::info!("{}", t_log!("console.game.exit_done"));
        // Flush order: the last log line enters the sink before the log thread closes.
        sc_log::file::shutdown();
        if sc_utils::host_mode::is_hosted() {
            // Hosted mode (GUI/mobile embedding): only set the stopped flag;
            // the host runner polls it and returns normally.
            sc_utils::host_mode::notify_server_stopped();
        } else {
            // Graceful exit: stop command, Ctrl+C, and terminal close converge here.
            std::process::exit(0);
        }
    }
}

/// Mount the main world instance at startup (GameWorldId(0)).
fn spawn_default_world(mut hub: ResMut<WorldHub>) {
    if !hub.contains(&GameWorldId(0)) {
        hub.spawn_world(GameWorldId(0));
        log::info!("{}", t_log!("console.game.world_mounted"));
    }
}

/// Region demo: split the main world into 2x2 regions with demo entities.
///
/// Tick interval (50ms = 20 TPS) and the `region_tick` function come from
/// this plugin; `RegionDriver` itself takes any game parameters.
fn spawn_demo_regions(
    world: World,
    mut driver: ResMut<RegionDriver<RegionId>>,
    demo: Res<DemoSystems>,
) {
    // Take the main world's ECS World handle (shared with region threads).
    let child = {
        let Some(hub) = world.get_resource::<WorldHub>() else {
            return;
        };
        let Some(game) = hub.get(&GameWorldId(0)) else {
            return;
        };
        game.world.clone()
    };

    // Region registry and event bus live on the main world.
    child.insert_resource(RegionHub::<RegionId>::default());
    child.insert_resource(crate::world::RegionPingBus::default());
    // Shared world manager: region threads read chunk data through it.
    if let Some(manager) = world.get_resource::<sc_world::manager::MinecraftWorldManager>() {
        child.insert_resource((*manager).clone());
    }
    // Sync the demo switch into child worlds.
    child.insert_resource(*demo);

    // Production mode (demo_systems=false) starts no demo region threads
    // or entities; player region ownership and dimensions are unaffected.
    if !demo.0 {
        log::info!("{}", t_log!("console.game.demo_skipped"));
        return;
    }

    let mut regions = Vec::new();
    for x in 0..2 {
        for z in 0..2 {
            let region = RegionId::new(GameWorldId(0), x, z);
            if let Some(mut hub) = child.get_resource_mut::<RegionHub<RegionId>>() {
                hub.spawn_region(region);
            }
            // Demo entities: 2 per region with Transform + PhysicsBody at
            // different heights so gravity is observable.
            for i in 0..2 {
                child.spawn((
                    EntityRegion(region),
                    Transform::new(
                        Position::new(x as f32 * 4.0, 80.0 + i as f32, z as f32 * 4.0),
                        Rotation::default(),
                    ),
                    PhysicsBody::default(),
                ));
            }
            regions.push(region);
        }
    }

    // Start one region thread per region sharing the child World.
    for region in regions {
        driver.start(&child, region, GAME_TICK_INTERVAL, region_tick);
    }
    log::info!(
        "{}",
        t_log!(
            "console.game.regions_started",
            count = driver.region_count(),
            ms = GAME_TICK_INTERVAL.as_millis()
        )
    );
}

/// Demo: every 300 ticks migrate the main world's first demo entity to
/// the nether world instance. Runs only with demo_systems=true.
fn demo_cross_world_transfer(hub: ResMut<WorldHub>, mut tick: Local<u32>, demo: Res<DemoSystems>) {
    if !demo.0 {
        return;
    }
    *tick += 1;
    if *tick % 300 != 0 {
        return;
    }
    let source = hub.get(&GameWorldId(0)).map(|game| game.world.clone());
    let target = hub.get(&GameWorldId(1)).map(|game| game.world.clone());
    let (Some(source), Some(target)) = (source, target) else {
        return;
    };
    let Some(entity) = source
        .entities_with_component::<EntityRegion<RegionId>>()
        .first()
        .copied()
    else {
        return;
    };
    if let Some(new_entity) = source.transfer_entity(&target, &entity) {
        log::info!(
            "{}",
            t_log!(
                "console.game.demo_transfer",
                entity = format!("{new_entity:?}")
            )
        );
    }
}

/// Player region ownership: maintain the `EntityRegion` component by
/// position. Region size matches the region grid.
fn update_player_region(world: World, map: Res<GameWorldMap>) {
    const REGION_SIZE_CHUNKS: u32 = 8;
    for entity in world.entities_with_component::<MinecraftClient>() {
        let Some(movement) = world.get_component::<PlayerMovement>(&entity) else {
            continue;
        };
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&entity) else {
            continue;
        };
        let Some(game_world_id) = map.find_by_world(world_id.as_ref()) else {
            continue;
        };
        let pos = {
            let state = movement.state.read();
            state.last_position
        };
        let Some(pos) = pos else {
            continue;
        };
        let region = RegionGrid::new(game_world_id, REGION_SIZE_CHUNKS)
            .region_of(pos.x.floor() as i32, pos.z.floor() as i32);
        // Region ownership (EntityRegion).
        match world.get_component::<EntityRegion<RegionId>>(&entity) {
            Some(er) => {
                if er.0 != region {
                    world.remove_component::<EntityRegion<RegionId>>(&entity);
                    world.add_component(&entity, EntityRegion(region));
                }
            }
            None => {
                world.add_component(&entity, EntityRegion(region));
            }
        }
        // Game-domain ownership (PlayerGameWorld + EntityLocation).
        match world.get_component::<PlayerGameWorld>(&entity) {
            Some(pgw) => {
                if pgw.0 != game_world_id {
                    world.remove_component::<PlayerGameWorld>(&entity);
                    world.add_component(&entity, PlayerGameWorld(game_world_id));
                }
            }
            None => {
                world.add_component(&entity, PlayerGameWorld(game_world_id));
            }
        }
        if let Some(manager) = world.get_resource::<sc_world::manager::MinecraftWorldManager>() {
            if let Some(mc_world) = manager.get_world(world_id.as_ref()) {
                let desired_loc = crate::world::EntityLocation::from_world(mc_world, game_world_id);
                let needs_update = world
                    .get_component::<crate::world::EntityLocation>(&entity)
                    .is_none_or(|loc| *loc != desired_loc);
                if needs_update {
                    world.remove_component::<crate::world::EntityLocation>(&entity);
                    world.add_component(&entity, desired_loc);
                }
            }
        }
    }
}

/// Multi-world tick: advance per-instance `TickCounter`s, emit one
/// network intent per 40 ticks, ping main from other worlds per 100,
/// and demo a cross-world teleport per 500.
fn hub_tick(
    world: World,
    mut hub: ResMut<WorldHub>,
    mut ping_bus: ResMut<PingBus>,
    mut teleport_bus: ResMut<TeleportBus>,
    mut announcement_bus: ResMut<AnnouncementBus>,
    demo: Res<DemoSystems>,
) {
    for child in hub.running_mut() {
        let mut ticks = 0u64;
        if let Some(mut counter) = child.world.get_resource_mut::<TickCounter>() {
            counter.ticks += 1;
            ticks = counter.ticks;
        }
        // Branch B: outbound intents (fire-and-forget bypass).
        if !demo.0 {
            continue;
        }
        // Cross-world example: ping main from this world.
        if ticks % 100 == 0 && child.id != GameWorldId(0) {
            ping_bus.send(
                child.id,
                GameWorldId(0),
                CrossWorldPing {
                    origin: child.id,
                    from_tick: ticks,
                },
            );
        }
        // Every 400 ticks the nether announces to main.
        if ticks % 400 == 0 && child.id == GameWorldId(1) {
            announcement_bus.send(
                child.id,
                GameWorldId(0),
                WorldAnnouncement {
                    from: child.id,
                    message: format!("下界 tick {} 公告", ticks),
                },
            );
        }
        // Demo: every 500 ticks teleport the first online player to the nether.
        if ticks % 500 == 0 && child.id == GameWorldId(0) {
            if let Some(player) = world
                .entities_with_component::<MinecraftClient>()
                .first()
                .copied()
            {
                teleport_bus.send(
                    child.id,
                    GameWorldId(1),
                    TeleportRequest {
                        from: child.id,
                        to: GameWorldId(1),
                        entity: player,
                        x: 8.0,
                        y: 64.0,
                        z: 8.0,
                    },
                );
            }
        }
    }
}

/// Mount per-dimension GameWorld instances (Overworld=0 / Nether=1 /
/// End=2) and fill the `GameWorldMap`.
/// Startup: spawn a `GameWorld` + `RegionHub` for every mounted dimension space across all `WorldGroup`s.
/// Primary Overworld/Nether/End keep `GameWorldId(0/1/2)` for compatibility; custom dimensions and
/// secondary world groups receive deterministic sequential ids starting from `3`.
fn spawn_dimensions(world: World, mut hub: ResMut<WorldHub>, mut map: ResMut<GameWorldMap>) {
    let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
        return;
    };

    let mut ordered_spaces: Vec<(GameWorldId, &sc_world::world::MinecraftWorld)> = Vec::new();
    let mut next_custom_id = 3u32;

    for group in manager.groups() {
        let mut group_spaces: Vec<&sc_world::world::MinecraftWorld> = group
            .spaces
            .values()
            .filter_map(|id| manager.get_world(id))
            .collect();
        group_spaces.sort_by_key(|w| w.dimension_type.type_id);

        for mc_world in group_spaces {
            let assigned = if group.is_primary {
                match mc_world.dimension_type.identifier.as_str() {
                    "minecraft:overworld" => GameWorldId(0),
                    "minecraft:the_nether" => GameWorldId(1),
                    "minecraft:the_end" => GameWorldId(2),
                    _ => {
                        let id = GameWorldId(next_custom_id);
                        next_custom_id += 1;
                        id
                    }
                }
            } else {
                let id = GameWorldId(next_custom_id);
                next_custom_id += 1;
                id
            };
            ordered_spaces.push((assigned, mc_world));
        }
    }

    // Fallback for test harnesses constructing MinecraftWorldManager without explicit groups.
    if ordered_spaces.is_empty() {
        for (world_type, id) in [
            (WorldType::Overworld, 0u32),
            (WorldType::TheNether, 1),
            (WorldType::TheEnd, 2),
        ] {
            if let Some(mc_world) = manager.get_worlds_by_type(&world_type).first().copied() {
                ordered_spaces.push((GameWorldId(id), mc_world));
            }
        }
    }

    for (game_world_id, minecraft_world) in ordered_spaces {
        if !hub.contains(&game_world_id) {
            hub.spawn_world(game_world_id);
        }
        if let Some(game_world) = hub.get(&game_world_id) {
            let child = game_world.world.clone();
            if child.get_resource::<MinecraftWorldManager>().is_none() {
                child.insert_resource((*manager).clone());
            }
            if child.get_resource::<RegionHub<RegionId>>().is_none() {
                child.insert_resource(RegionHub::<RegionId>::default());
            }
            if child.get_resource::<RegionPingBus>().is_none() {
                child.insert_resource(RegionPingBus::default());
            }
            if child.get_resource::<RegionCommands>().is_none() {
                let commands = RegionCommands::default();
                commands.register(Arc::new(RegionPhysicsCommand));
                child.insert_resource(commands);
            }
        }
        map.insert(game_world_id, GameWorldEntry::from_world(minecraft_world));
    }
    log::info!("{}", t_log!("console.game.dimensions", count = hub.count()));
}

/// Consume cross-world teleport requests (TeleportBus) and apply them:
/// update world ownership, position, and chunk subscription reset.
fn process_teleports(world: World, map: Res<GameWorldMap>, mut bus: ResMut<TeleportBus>) {
    let requests = bus.drain_outbox();
    if requests.is_empty() {
        return;
    }
    for event in requests {
        let request = event.payload;
        let Some(entry) = map.get(&request.to) else {
            log::debug!(
                "teleport target world {} not mounted, dropping",
                request.to.0
            );
            continue;
        };
        // Target entity (currently a root-world player).
        if world
            .get_component::<MinecraftClient>(&request.entity)
            .is_none()
        {
            log::debug!("teleport target entity missing (root World), dropping");
            continue;
        }
        // 1) World ownership (detach first, avoiding stale rows).
        world.remove_component::<MinecraftWorldId>(&request.entity);
        world.add_component(&request.entity, entry.minecraft_world_id.clone());
        // 1.5) Game-domain & EntityLocation ownership.
        world.remove_component::<PlayerGameWorld>(&request.entity);
        world.add_component(&request.entity, PlayerGameWorld(request.to));
        world.remove_component::<crate::world::EntityLocation>(&request.entity);
        world.add_component(
            &request.entity,
            crate::world::EntityLocation {
                world_group: entry.world_group,
                dimension_type: entry.dimension_type,
                wire_dimension: entry.dimension,
                storage_dimension: entry.storage_dimension,
                space_id: entry.minecraft_world_id.clone(),
                instance_id: entry.instance_id,
                game_world_id: request.to,
            },
        );
        // 2) Teleport state machine: set teleport_position (inputs ignored
        //    during drain); land via complete_teleports once subscribed.
        let target = Position::new(request.x, request.y, request.z);
        let rotation = world
            .get_component::<Transform>(&request.entity)
            .map(|transform| transform.inner.read().rotation)
            .unwrap_or_default();
        if let Some(movement) = world.get_component::<PlayerMovement>(&request.entity) {
            let mut state = movement.state.write();
            state.teleport_position = Some(target);
            state.teleport_ticks = 0;
            state.force_position = None;
            state.input_buffer.clear();
            state.last_position = Some(target);
            state.last_rotation = rotation;
            state.first_move = false;
        }
        if let Some(client) = world.get_component::<MinecraftClient>(&request.entity) {
            client.data.write().position = MinecraftPosition::new(request.x, request.y, request.z);
        }
        if let Some(transform) = world.get_component::<Transform>(&request.entity) {
            let mut tf = transform.inner.write();
            tf.position = target;
            tf.velocity = sc_entity::motion::Velocity::default();
        }
        // 2.5) Fall chain reset (teleport must not settle damage on arrival).
        if let Some(fall) = world.get_component::<sc_entity::motion::FallState>(&request.entity) {
            fall.reset(request.y, true);
        }
        world.remove_component::<crate::damage::Dead>(&request.entity);
        // 3) Full chunk subscription reset for immediate reorder in the
        //    new world; stale old-world rows would otherwise block it.
        if let Some(view) = world.get_component::<ChunkView>(&request.entity) {
            let radius = { view.read().radius };
            // Ordering barrier: the network layer raises it on dimension
            // changes; here only subscription generations reset.
            view.reset_subscription_with_wire(
                entry.minecraft_world_id.clone(),
                entry.storage_dimension,
                entry.dimension,
                radius,
                sc_world::chunk::ChunkPosition::from_world(
                    request.x.floor() as i32,
                    request.z.floor() as i32,
                ),
            );
        }
        log::info!(
            "{}",
            t_log!(
                "console.game.teleport_request",
                world = request.to.0,
                x = request.x,
                y = request.y,
                z = request.z
            )
        );
    }
}

/// Cross-world announcement consumption (placeholder: logs for now).
fn process_announcements(_world: World, mut bus: ResMut<AnnouncementBus>) {
    let announcements = bus.drain_outbox();
    for event in announcements {
        log::info!(
            "{}",
            t_log!(
                "console.game.announce",
                from = event.from.0,
                to = event.payload.from.0,
                message = event.payload.message
            )
        );
    }
}

/// Teleport completion: while `teleport_position` pends, land once the
/// target chunks subscribe, then clear state and send the correction.
///
/// TELEPORT is lossless: on budget exhaustion keep `teleport_position`
/// and retry next tick instead of dropping the correction.
fn complete_teleports(world: World, mut outbox: ResMut<NetworkOutbox>) {
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_faults(faults.as_deref_mut());
    for entity in world.entities_with_component::<PlayerMovement>() {
        let Some(movement) = world.get_component::<PlayerMovement>(&entity) else {
            continue;
        };
        let Some(mc_id) = world.get_component::<MinecraftEntityId>(&entity) else {
            continue;
        };
        let (target, timed_out, rotation) = {
            let mut state = movement.state.write();
            let Some(target) = state.teleport_position else {
                continue;
            };
            state.teleport_ticks = state.teleport_ticks.saturating_add(1);
            (
                target,
                state.teleport_ticks >= TELEPORT_COMPLETE_TIMEOUT_TICKS,
                state.last_rotation,
            )
        };
        // Target chunks subscribed (no ChunkView transition counts as ready).
        let ready = world
            .get_component::<ChunkView>(&entity)
            .map(|view| {
                let data = view.read();
                let key = sc_world::storage::ChunkKey::new(
                    data.dimension,
                    sc_world::chunk::ChunkPosition::from_world(
                        target.x.floor() as i32,
                        target.z.floor() as i32,
                    ),
                );
                data.used_chunks.contains(&key)
            })
            .unwrap_or(true);
        if !ready && !timed_out {
            continue;
        }
        // Without correction budget, stay pending and retry next tick;
        // client correction wins over server landing.
        if !publisher.admits(IntentReliability::ReliableFact) {
            let mut state = movement.state.write();
            state.teleport_ticks = TELEPORT_COMPLETE_TIMEOUT_TICKS;
            log::warn!(
                "{}",
                t_log!(
                    "console.game.teleport_correction",
                    x = target.x,
                    y = target.y,
                    z = target.z
                )
            );
            continue;
        }
        // Land: clear state and write position.
        {
            let mut state = movement.state.write();
            state.teleport_position = None;
            state.teleport_ticks = 0;
            state.force_position = None;
            state.input_buffer.clear();
            state.first_move = true;
            state.last_position = Some(target);
        }
        if let Some(client) = world.get_component::<MinecraftClient>(&entity) {
            client.data.write().position = MinecraftPosition::new(target.x, target.y, target.z);
        }
        if let Some(transform) = world.get_component::<Transform>(&entity) {
            let mut tf = transform.inner.write();
            tf.position = target;
            tf.rotation = rotation;
            tf.velocity = sc_entity::motion::Velocity::default();
        }
        if let Some(fall) = world.get_component::<sc_entity::motion::FallState>(&entity) {
            fall.reset(target.y, false);
        }
        world.remove_component::<crate::block::BreakingState>(&entity);
        let base_offset = world
            .get_component::<PhysicsBody>(&entity)
            .map(|physics| physics.base_offset)
            .unwrap_or(1.62);
        // Notify the client (MovePlayer TELEPORT outbound intent).
        publisher.publish(MovePlayer {
            entity_id: mc_id.0,
            x: target.x,
            y: target.y + base_offset,
            z: target.z,
            yaw: rotation.yaw,
            pitch: rotation.pitch,
            head_yaw: rotation.head_yaw,
            on_ground: false,
            mode: PlayerMoveMode::Teleport,
        });
        log::info!(
            "{}",
            t_log!(
                "console.game.teleport_done",
                x = target.x,
                y = target.y,
                z = target.z
            )
        );
    }
}

/// Cross-world dispatch: deliver the bus outbox to target mailboxes.
fn dispatch_ping_events(world: World, mut hub: ResMut<WorldHub>) {
    let Some(mut bus) = world.get_resource_mut::<PingBus>() else {
        return;
    };
    let events = bus.drain_outbox();
    if events.is_empty() {
        return;
    }
    for event in events {
        if let Some(child) = hub.get_mut(&event.to) {
            match child.world.get_resource_mut::<PingMailbox>() {
                Some(mut mailbox) => mailbox.push(event),
                None => {
                    let mut mailbox = PingMailbox::default();
                    mailbox.push(event);
                    child.world.insert_resource(mailbox);
                }
            }
        } else {
            log::debug!("cross-world event target {} missing, dropping", event.to.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_ecs::event::Events;

    /// The `GameEvents` macro must register every game-domain event; a new
    /// event added as a variant is covered here, a hand-rolled `add_event`
    /// chain cannot silently drop one.
    #[test]
    fn game_events_macro_registers_all_domain_events() {
        let app = App::new();
        GameEvents::add_events(&app);
        assert!(app
            .world()
            .get_resource::<Events<BreakBlockRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<PlaceBlockRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<HeldSlotChanged>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<StartBreakRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<AbortBreakRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<OpenInventoryRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<CloseInventoryRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<crate::respawn::RespawnRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<CraftRequestEvent>>()
            .is_some());
        // 物品使用三件套：漏注册时 `world.send_event` 会静默返回 `None`，
        // 于是"包解出来了、玩法层什么也没发生"。这里同时验证发送路径。
        //
        // The three item-use events: when one is unregistered, `world.send_event`
        // silently returns `None` — packets decode while gameplay stays inert. Assert
        // the buffers and the send path together.
        assert!(app
            .world()
            .get_resource::<Events<StartItemUseRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<ReleaseItemUseRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<ItemBiteEvent>>()
            .is_some());
        let entity = app.world().spawn(sc_utils::components::DisplayName("events".to_string()));
        assert!(app
            .world()
            .send_event(StartItemUseRequest {
                entity,
                slot: 0,
                item_runtime_id: 285,
            })
            .is_some());
        assert!(app
            .world()
            .send_event(ReleaseItemUseRequest {
                entity,
                slot: 0,
                item_runtime_id: 285,
            })
            .is_some());
        assert!(app
            .world()
            .send_event(ItemBiteEvent {
                entity,
                item_runtime_id: 285,
            })
            .is_some());
    }
}
