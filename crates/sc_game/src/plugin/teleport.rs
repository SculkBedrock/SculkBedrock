//! 跨世界传送：请求落地与区块订阅完成后的位置校正。
//!
//! Cross-world teleports: applying requests and correcting position once the
//! target chunks subscribe.

use sc_ecs::params::resource::{Res, ResMut};
use sc_ecs::world::World;
use sc_entity::motion::{FallState, PhysicsBody, Position, Transform, Velocity};
use sc_entity::MinecraftEntityId;
use sc_log::t_log;
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::structs::position::MinecraftPosition;
use sc_world::chunk_view::ChunkView;
use sc_world::manager::MinecraftWorldId;

use crate::config::time::DEFAULT_EYE_HEIGHT;
use crate::config::world::TELEPORT_COMPLETE_TIMEOUT_TICKS;
use crate::movement::PlayerMovement;
use crate::net::{
    IntentPublisher, IntentReliability, MovePlayer, NetworkOutbox, PendingConnectionFaults,
    PlayerMoveMode,
};
use crate::world::{EntityLocation, GameWorldMap, PlayerGameWorld, TeleportBus};

/// Consume cross-world teleport requests (TeleportBus) and apply them:
/// update world ownership, position, and chunk subscription reset.
pub(super) fn process_teleports(
    world: World,
    map: Res<GameWorldMap>,
    mut bus: ResMut<TeleportBus>,
) {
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
        // 1) World ownership (fence region + clear any pending cross-region migration first).
        crate::region::fence_entity_region(&world, &request.entity);
        world.remove_component::<crate::region::Migrating<crate::region::RegionId>>(
            &request.entity,
        );
        world.remove_component::<MinecraftWorldId>(&request.entity);
        world.add_component(&request.entity, entry.minecraft_world_id.clone());
        // 1.5) Game-domain & EntityLocation ownership.
        world.remove_component::<PlayerGameWorld>(&request.entity);
        world.add_component(&request.entity, PlayerGameWorld(request.to));
        world.remove_component::<EntityLocation>(&request.entity);
        world.add_component(
            &request.entity,
            EntityLocation {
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
            tf.velocity = Velocity::default();
        }
        // 2.5) Fall chain reset (teleport must not settle damage on arrival).
        if let Some(fall) = world.get_component::<FallState>(&request.entity) {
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

/// Teleport completion: while `teleport_position` pends, land once the
/// target chunks subscribe, then clear state and send the correction.
///
/// TELEPORT is lossless: on budget exhaustion keep `teleport_position`
/// and retry next tick instead of dropping the correction.
pub(super) fn complete_teleports(world: World, mut outbox: ResMut<NetworkOutbox>) {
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
            // 传送后推演状态从新位置重新起步（否则下一 tick 会用旧位置推演）。
            // Reseed the simulation from the teleport target.
            state.authoritative = None;
        }
        if let Some(client) = world.get_component::<MinecraftClient>(&entity) {
            client.data.write().position = MinecraftPosition::new(target.x, target.y, target.z);
        }
        if let Some(transform) = world.get_component::<Transform>(&entity) {
            let mut tf = transform.inner.write();
            tf.position = target;
            tf.rotation = rotation;
            tf.velocity = Velocity::default();
        }
        if let Some(fall) = world.get_component::<FallState>(&entity) {
            fall.reset(target.y, false);
        }
        world.remove_component::<crate::block::BreakingState>(&entity);
        if let (Some(world_id), Some(map)) = (
            world.get_component::<MinecraftWorldId>(&entity),
            world.get_resource::<GameWorldMap>(),
        ) {
            if let Some(gw_id) = map.find_by_world(world_id.as_ref()) {
                let dst_region = crate::region::region_of_world_pos(gw_id, target.x, target.z);
                crate::region::ensure_entity_region(&world, &entity, dst_region);
            }
        }
        let base_offset = world
            .get_component::<PhysicsBody>(&entity)
            .map(|physics| physics.base_offset)
            .unwrap_or(DEFAULT_EYE_HEIGHT);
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
