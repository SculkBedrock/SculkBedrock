//! Player respawn (death-screen button flow).
//!
//! No respawn-point component existed on the player entity, so this module
//! owns one: [`RespawnPoint`] (block coords, defaults to world spawn; beds
//! update it later). Flow:
//!
//! 1. network translates `PlayerAction(RESPAWN)` into [`RespawnRequest`]
//!    (protocol-independent, per the game/network boundary);
//! 2. [`respawn_tick`] validates `Dead`, restores health/hunger/saturation,
//!    teleports to the respawn point (authoritative `Transform` write plus
//!    `force_position` arming so movement does not rubber-band), and
//!    publishes `MovePlayer{Teleport}` + `SyncHealth` (full attribute table,
//!    covers the hunger bar) + `RespawnPlayer` (dismisses the death screen).
//!
//! Requests for live players are ignored (fail-closed); missing attributes
//! or worlds reject without state changes.

use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::event::Event;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_entity::motion::{Position, Transform, Velocity};
use sc_packloader::definitions::attribute::EntityAttributes;

use crate::damage::apply::Dead;
use crate::net::{
    IntentPublisher, MovePlayer, NetworkOutbox, PlayerMoveMode, RespawnPlayer, SyncAirSupply,
    SyncHealth,
};

/// 权威重生点，使用方块坐标保存。
///
/// Authoritative respawn point stored in block coordinates.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RespawnPoint {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

/// 跨世界/跨维度权威重生锚点（保存目标 WorldGroup + Dimension identifier + 坐标）。
///
/// Cross-world / cross-dimension authoritative respawn anchor (`RespawnAnchor`).
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub struct RespawnAnchor {
    pub world_group: sc_world::dimension::WorldGroupId,
    pub dimension_identifier: String,
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

/// 网络域提交的重生按钮请求。
///
/// Respawn button request submitted by the network domain.
#[derive(Event, Clone, Debug)]
pub struct RespawnRequest {
    pub entity: EntityId,
}

// 重生调参集中在 `crate::config::vitals`；原路径通过 `pub use` 保留。
// Respawn tuning lives in `crate::config::vitals`; the old path is preserved
// through `pub use`.
pub use crate::config::vitals::RESPAWN_SATURATION;

/// Whether this player's world opts into instant respawn
/// (`doImmediateRespawn`; vanilla default false: missing worlds fail
/// closed to the death-screen button flow).
pub fn immediate_respawn_enabled(world: &World, entity: &EntityId) -> bool {
    let Some(world_id) = world.get_component::<sc_world::manager::MinecraftWorldId>(entity) else {
        return false;
    };
    let Some(manager) = world.get_resource::<sc_world::manager::MinecraftWorldManager>() else {
        return false;
    };
    manager
        .get_world(&world_id)
        .map(|minecraft_world| {
            minecraft_world
                .world_data
                .gamerules
                .get_bool(&sc_utils::game::gamerules::GameRule::DoImmediateRespawn)
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Run [`execute_respawn`] immediately when the world opts in; returns
/// whether a respawn happened. Death sites call this right after marking
/// `Dead` so button and instant flows share one execution path.
pub fn maybe_immediate_respawn(
    world: &World,
    entity: &EntityId,
    runtime_id: u64,
    publisher: &mut IntentPublisher<'_>,
) -> bool {
    if !immediate_respawn_enabled(world, entity) {
        return false;
    }
    execute_respawn(world, entity, runtime_id, publisher)
}

/// Ensure a respawn point, returning it. Existing components are reused
/// verbatim; otherwise world spawn is stored and returned.
pub fn ensure_respawn_point(
    world: &World,
    entity: &EntityId,
    world_id: &sc_world::manager::MinecraftWorldId,
) -> Option<(i32, i32, i32)> {
    if let Some(point) = world.get_component::<RespawnPoint>(entity) {
        return Some((point.x, point.y, point.z));
    }
    let manager = world.get_resource::<sc_world::manager::MinecraftWorldManager>()?;
    let minecraft_world = manager.get_world(world_id)?;
    let data = &minecraft_world.world_data;
    let point = RespawnPoint {
        x: data.spawn_x,
        y: data.spawn_y,
        z: data.spawn_z,
    };
    world.add_component(entity, point);
    Some((point.x, point.y, point.z))
}

/// 解析本次重生的目标 `(MinecraftWorldId, (x, y, z))`：
/// 1. 显式 `RespawnAnchor`（解析至目标组+维度；失效时回退主世界重生点）；
/// 2. 在主世界死亡或单世界测试环境时沿用 `RespawnPoint`；
/// 3. 在下界/末地等副维度死亡且无锚点时回退所属世界组的主世界出生点。
pub fn resolve_respawn_target(
    world: &World,
    entity: &EntityId,
    current_world_id: &sc_world::manager::MinecraftWorldId,
) -> Option<(sc_world::manager::MinecraftWorldId, (i32, i32, i32))> {
    let manager = world.get_resource::<sc_world::manager::MinecraftWorldManager>()?;
    if let Some(anchor) = world.get_component::<RespawnAnchor>(entity) {
        if let Some(target) = manager.resolve_in_group(&anchor.world_group, &anchor.dimension_identifier) {
            return Some((target.world_id.clone(), (anchor.x, anchor.y, anchor.z)));
        }
    }
    let current_world = manager.get_world(current_world_id)?;
    let is_overworld = current_world.dimension_identifier() == "minecraft:overworld";
    if is_overworld {
        let coords = ensure_respawn_point(world, entity, current_world_id)?;
        return Some((current_world_id.clone(), coords));
    }
    if let Some(ow) = manager.resolve_sibling(current_world_id, "minecraft:overworld") {
        return Some((
            ow.world_id.clone(),
            (ow.world_data.spawn_x, ow.world_data.spawn_y, ow.world_data.spawn_z),
        ));
    }
    let coords = ensure_respawn_point(world, entity, current_world_id)?;
    Some((current_world_id.clone(), coords))
}

/// Execute one respawn. Returns false (no state touched, no intents) unless
/// the player is `Dead` with health attributes, a transform, and a
/// resolvable spawn. Supports cross-dimension respawn via `TransferRequest`.
pub fn execute_respawn(
    world: &World,
    entity: &EntityId,
    runtime_id: u64,
    publisher: &mut IntentPublisher<'_>,
) -> bool {
    if !world.get_component::<Dead>(entity).is_some_and(|d| d.0) {
        return false;
    }
    let Some(world_id) = world.get_component::<sc_world::manager::MinecraftWorldId>(entity) else {
        return false;
    };
    let Some((target_world_id, (x, y, z))) = resolve_respawn_target(world, entity, &world_id) else {
        return false;
    };
    let (Some(attributes), Some(transform)) = (
        world.get_component::<EntityAttributes>(entity),
        world.get_component::<Transform>(entity),
    ) else {
        return false;
    };
    let (Some(mut health), Some(mut hunger), Some(mut saturation), Some(mut exhaustion)) = (
        attributes.get_mut(EntityAttributes::MAX_HEALTH),
        attributes.get_mut(EntityAttributes::MAX_HUNGER),
        attributes.get_mut(EntityAttributes::SATURATION),
        attributes.get_mut(EntityAttributes::EXHAUSTION),
    ) else {
        return false;
    };
    // Restore vitals first (fail-closed ordering: no teleport on half state).
    health.current_value = health.max_value;
    hunger.current_value = hunger.max_value;
    saturation.current_value = RESPAWN_SATURATION.min(saturation.max_value);
    exhaustion.current_value = exhaustion.min_value;
    drop((health, hunger, saturation, exhaustion));
    if let Some(mut air) = attributes.get_mut(EntityAttributes::AIR) {
        air.current_value = air.max_value;
        publisher.publish(SyncAirSupply {
            entity_id: runtime_id,
            air_supply: air.max_value as i16,
            max_air: air.max_value as i16,
            is_breathing: true,
        });
    }
    if let Some(clock) = world.get_component::<crate::oxygen::OxygenClock>(entity) {
        let mut data = clock.inner.write();
        data.drowning_ticks = 0;
        data.is_breathing = true;
        if let Some(air) = attributes.get(EntityAttributes::AIR) {
            data.last_synced_air = air.max_value as i16;
        }
    }
    if let Some(cooldown) = world.get_component::<crate::damage::HurtCooldown>(entity) {
        cooldown.reset();
    }
    crate::damage::clear_fire_and_freeze(world, entity, runtime_id, publisher);
    world.remove_component::<Dead>(entity);

    let feet = Position::new(x as f32, y as f32, z as f32);
    if target_world_id != *world_id.as_ref() {
        // Cross-dimension respawn routes through the 5-stage TransferCoordinator
        // (`ChangeDimension(respawn = true)` -> ACK -> target chunk stream -> Teleport).
        publisher.publish(SyncHealth {
            entity_id: runtime_id,
        });
        publisher.publish(RespawnPlayer {
            entity_id: runtime_id,
            x: feet.x,
            y: feet.y,
            z: feet.z,
        });
        world.send_event(crate::transfer::TransferRequest {
            entity: *entity,
            target_space_id: target_world_id,
            target_position: feet,
            yaw: Some(0.0),
            pitch: Some(0.0),
            respawn: true,
        });
        return true;
    }

    // Same-world authoritative teleport: Transform write plus movement reset arming.
    {
        let mut tf = transform.inner.write();
        tf.position = feet;
        tf.velocity = Velocity::new(0.0, 0.0, 0.0);
        tf.on_ground = true;
        tf.broadcasted_position = feet;
        tf.broadcasted_velocity = Velocity::new(0.0, 0.0, 0.0);
    }
    if let Some(movement) = world.get_component::<crate::movement::PlayerMovement>(entity) {
        let mut state = movement.state.write();
        state.force_position = Some(feet);
        // 重生后推演状态从新位置重新起步（否则下一 tick 会用旧位置推演）。
        // Reseed the authoritative simulation from the respawn point.
        state.authoritative = None;
        state.last_position = Some(feet);
    }

    publisher.publish(MovePlayer {
        entity_id: runtime_id,
        x: feet.x,
        y: feet.y,
        z: feet.z,
        yaw: 0.0,
        pitch: 0.0,
        head_yaw: 0.0,
        on_ground: true,
        mode: PlayerMoveMode::Teleport,
    });
    publisher.publish(SyncHealth {
        entity_id: runtime_id,
    });
    publisher.publish(RespawnPlayer {
        entity_id: runtime_id,
        x: feet.x,
        y: feet.y,
        z: feet.z,
    });
    // Keep the runtime-id index usable for the network mapping layer.
    let _ = world.get_component::<sc_entity::MinecraftEntityId>(entity);
    true
}

/// Death-screen button driver (owner `Update`): drains [`RespawnRequest`].
/// Bounded by request count; each request validates independently.
pub fn respawn_tick(
    world: World,
    mut reader: EventReader<RespawnRequest>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    let mut publisher = IntentPublisher::new(&mut outbox);
    for request in reader.read() {
        let entity = request.entity;
        let Some(actor) = world.get_component::<sc_entity::MinecraftEntityId>(&entity) else {
            continue;
        };
        execute_respawn(&world, &entity, actor.0, &mut publisher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_entity::MinecraftEntityId;
    use sc_item::PlayerInventory;
    use sc_packloader::definitions::attribute::{EntityAttribute, EntityAttributes};
    use sc_utils::game::difficulty::Difficulty;

    fn attribute(value: f32, max: f32) -> EntityAttribute {
        EntityAttribute {
            min_value: 0.0,
            max_value: max,
            default_min_value: 0.0,
            default_max_value: max,
            default_value: value,
            current_value: value,
            should_send: true,
        }
    }

    fn dead_player() -> (World, EntityId) {
        let world = World::new();
        let entity = world.spawn(sc_utils::components::DisplayName(
            "respawn-test".to_string(),
        ));
        let mut map = std::collections::HashMap::new();
        map.insert(
            EntityAttributes::MAX_HEALTH.to_string(),
            attribute(0.0, 20.0),
        );
        map.insert(
            EntityAttributes::MAX_HUNGER.to_string(),
            attribute(3.0, 20.0),
        );
        map.insert(
            EntityAttributes::SATURATION.to_string(),
            attribute(0.0, 20.0),
        );
        map.insert(
            EntityAttributes::EXHAUSTION.to_string(),
            attribute(2.0, 40.0),
        );
        world.add_component(&entity, EntityAttributes::from_map(map));
        world.add_component(&entity, PlayerInventory::new(36));
        world.add_component(&entity, MinecraftEntityId(9));
        world.add_component(
            &entity,
            Transform::new(
                Position::new(100.0, 50.0, 100.0),
                sc_entity::motion::Rotation::default(),
            ),
        );
        world.add_component(&entity, Dead(true));
        let mut manager = sc_world::manager::MinecraftWorldManager::new();
        let mut data = sc_utils::world::data::MinecraftWorldData::default();
        data.difficulty = Difficulty::Normal;
        data.spawn_x = 0;
        data.spawn_y = 64;
        data.spawn_z = 0;
        let provider = sc_world::storage::WorldChunkProvider::new(std::sync::Arc::new(
            sc_world::storage::EmptyWorldStorage,
        ));
        // NOTE: `push_world` assigns its own id (ignores the constructed
        // one); the entity must bind the RETURNED id or lookups miss.
        let world_id = manager.push_world(
            sc_utils::world::r#type::WorldType::Overworld,
            sc_world::world::MinecraftWorld::new(
                sc_world::manager::MinecraftWorldId::random(),
                "test".into(),
                std::path::PathBuf::new(),
                data,
                provider,
            ),
        );
        world.add_component(&entity, world_id);
        world.insert_resource(manager);
        (world, entity)
    }

    #[test]
    fn respawn_restores_teleports_and_syncs() {
        let (world, entity) = dead_player();
        let mut outbox = crate::net::NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        assert!(execute_respawn(&world, &entity, 9, &mut publisher));
        assert!(world.get_component::<Dead>(&entity).is_none());
        let attributes = world
            .get_component::<EntityAttributes>(&entity)
            .expect("attributes");
        assert_eq!(
            attributes
                .get(EntityAttributes::MAX_HEALTH)
                .expect("health")
                .current_value,
            20.0
        );
        assert_eq!(
            attributes
                .get(EntityAttributes::MAX_HUNGER)
                .expect("hunger")
                .current_value,
            20.0
        );
        assert_eq!(
            attributes
                .get(EntityAttributes::SATURATION)
                .expect("saturation")
                .current_value,
            20.0,
            "respawn refills food and saturation"
        );
        // Teleported to world spawn (respawn point ensured).
        let transform = world
            .get_component::<Transform>(&entity)
            .expect("transform");
        let position = transform.inner.read().position;
        assert_eq!((position.x, position.y, position.z), (0.0, 64.0, 0.0));
        let point = world
            .get_component::<RespawnPoint>(&entity)
            .expect("respawn point ensured");
        assert_eq!((point.x, point.y, point.z), (0, 64, 0));
        // Three facts published (teleport + health + death-screen dismiss).
        assert_eq!(outbox.pending(), 3);
    }

    #[test]
    fn immediate_respawn_follows_gamerule() {
        use sc_utils::game::gamerules::{GameRule, GameRuleType, GameRuleValue};
        // Default (false): stays dead for the button flow.
        let (world, entity) = dead_player();
        let mut outbox = crate::net::NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        assert!(!maybe_immediate_respawn(&world, &entity, 9, &mut publisher));
        assert!(world.get_component::<Dead>(&entity).is_some_and(|d| d.0));
        // Opt-in: same tick, fully respawned (teleport + vitals + 3 facts).
        let (world, entity) = dead_player();
        let world_id = world
            .get_component::<sc_world::manager::MinecraftWorldId>(&entity)
            .expect("world binding");
        world
            .get_resource_mut::<sc_world::manager::MinecraftWorldManager>()
            .expect("manager")
            .get_world_mut(&world_id)
            .expect("world")
            .world_data
            .gamerules
            .change(
                GameRule::DoImmediateRespawn,
                GameRuleValue::new(GameRuleType::Bool(true)),
            );
        let mut outbox = crate::net::NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        assert!(maybe_immediate_respawn(&world, &entity, 9, &mut publisher));
        assert!(world.get_component::<Dead>(&entity).is_none());
        let transform = world
            .get_component::<Transform>(&entity)
            .expect("transform");
        let position = transform.inner.read().position;
        assert_eq!((position.x, position.y, position.z), (0.0, 64.0, 0.0));
        assert_eq!(outbox.pending(), 3);
    }

    #[test]
    fn respawn_reuses_existing_point_and_ignores_living() {
        let (world, entity) = dead_player();
        world.add_component(
            &entity,
            RespawnPoint {
                x: 10,
                y: 65,
                z: -5,
            },
        );
        let mut outbox = crate::net::NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);
        assert!(execute_respawn(&world, &entity, 9, &mut publisher));
        let transform = world
            .get_component::<Transform>(&entity)
            .expect("transform");
        let position = transform.inner.read().position;
        assert_eq!((position.x, position.y, position.z), (10.0, 65.0, -5.0));
        // Living players ignore the button.
        world.remove_component::<Dead>(&entity);
        assert!(!execute_respawn(&world, &entity, 9, &mut publisher));
    }

    #[test]
    fn cross_dimension_respawn_routes_via_transfer_request_and_respects_anchor() {
        use sc_ecs::event::reader::ManualEventReader;
        use sc_ecs::event::{EnumEvents, Events};
        use sc_utils::world::r#type::WorldType;
        use sc_world::dimension::{DimensionRegistrySnapshot, ProfileDomainId, WorldGroupId};
        use sc_world::manager::WorldGroupPolicy;
        use std::sync::Arc;

        let app = sc_ecs::app::App::new();
        crate::plugin::GameEvents::add_events(&app);
        let world = app.world();

        let reg = DimensionRegistrySnapshot::vanilla_builtin();
        let mut manager = sc_world::manager::MinecraftWorldManager::new();
        let group_id = WorldGroupId::from_group_name("default");
        manager.ensure_group(
            group_id,
            "default",
            std::path::PathBuf::new(),
            WorldGroupPolicy {
                profile_domain: ProfileDomainId::default_domain(),
                ..Default::default()
            },
            true,
        );

        let mk_world = |wtype: WorldType, name: &str, spawn: (i32, i32, i32)| {
            let mut d = sc_utils::world::data::MinecraftWorldData::default();
            d.world_type = Some(wtype);
            d.difficulty = Difficulty::Normal;
            d.spawn_x = spawn.0;
            d.spawn_y = spawn.1;
            d.spawn_z = spawn.2;
            let p = sc_world::storage::WorldChunkProvider::new(Arc::new(
                sc_world::storage::EmptyWorldStorage,
            ));
            sc_world::world::MinecraftWorld::new(
                sc_world::manager::MinecraftWorldId::random(),
                name.into(),
                std::path::PathBuf::new(),
                d,
                p,
            )
        };

        let ow_dim = reg.by_identifier("minecraft:overworld").unwrap().clone();
        let nether_dim = reg.by_identifier("minecraft:the_nether").unwrap().clone();
        let end_dim = reg.by_identifier("minecraft:the_end").unwrap().clone();

        let ow_id = manager.push_world_in_group(
            group_id,
            WorldType::Overworld,
            mk_world(WorldType::Overworld, "overworld", (10, 72, -20)),
        );
        assert!(manager.rebind_world_dimension(&ow_id, group_id, ow_dim));
        let nether_id = manager.push_world_in_group(
            group_id,
            WorldType::TheNether,
            mk_world(WorldType::TheNether, "nether", (0, 64, 0)),
        );
        assert!(manager.rebind_world_dimension(&nether_id, group_id, nether_dim));
        let end_id = manager.push_world_in_group(
            group_id,
            WorldType::TheEnd,
            mk_world(WorldType::TheEnd, "the_end", (100, 50, 0)),
        );
        assert!(manager.rebind_world_dimension(&end_id, group_id, end_dim));
        world.insert_resource(manager);

        let entity = world.spawn(sc_utils::components::DisplayName("cross-respawn-test".into()));
        world.add_component(&entity, nether_id.clone());
        world.add_component(&entity, Dead(true));
        let mut map = std::collections::HashMap::new();
        map.insert(EntityAttributes::MAX_HEALTH.to_string(), attribute(0.0, 20.0));
        map.insert(EntityAttributes::MAX_HUNGER.to_string(), attribute(3.0, 20.0));
        map.insert(EntityAttributes::SATURATION.to_string(), attribute(0.0, 20.0));
        map.insert(EntityAttributes::EXHAUSTION.to_string(), attribute(2.0, 40.0));
        world.add_component(&entity, EntityAttributes::from_map(map));
        world.add_component(
            &entity,
            Transform::new(Position::new(5.0, 40.0, 5.0), Default::default()),
        );

        let mut reader = ManualEventReader::<crate::transfer::TransferRequest>::default();
        let mut outbox = crate::net::NetworkOutbox::default();
        let mut publisher = IntentPublisher::new(&mut outbox);

        // 1) Death in Nether with NO anchor resolves to sibling Overworld spawn and queues TransferRequest.
        assert!(execute_respawn(world, &entity, 9, &mut publisher));
        assert!(world.get_component::<Dead>(&entity).is_none());
        let events = world
            .get_resource::<Events<crate::transfer::TransferRequest>>()
            .unwrap();
        let reqs: Vec<_> = reader.read(&events).cloned().collect();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].target_space_id, ow_id);
        assert_eq!(
            (
                reqs[0].target_position.x,
                reqs[0].target_position.y,
                reqs[0].target_position.z
            ),
            (10.0, 72.0, -20.0)
        );
        assert!(reqs[0].respawn);

        // 2) With explicit RespawnAnchor set to End in this group, resolve_respawn_target selects the anchor.
        world.add_component(
            &entity,
            RespawnAnchor {
                world_group: group_id,
                dimension_identifier: "minecraft:the_end".to_string(),
                x: 120,
                y: 66,
                z: -12,
            },
        );
        let resolved = resolve_respawn_target(world, &entity, &nether_id).unwrap();
        assert_eq!(resolved, (end_id, (120, 66, -12)));
    }
}
