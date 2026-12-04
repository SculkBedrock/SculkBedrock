//! 生产实体区域归属同步：为新进入或未归属的玩家、生物与方块实体注入初始 `EntityRegion` 并激活对应区域。
//! 已有同世界归属的实体由其来源 region 在边界处通过邮箱围栏迁移，不在此覆盖。

use sc_ecs::params::resource::Res;
use sc_ecs::world::World;
use sc_entity::motion::Transform;
use sc_entity::MinecraftEntityId;
use sc_utils::game::client::MinecraftClient;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

use crate::block_entity::BlockEntityRef;
use crate::ecs_ext::set_component_if_changed;
use crate::movement::PlayerMovement;
use crate::region::{
    ensure_entity_region, ensure_region_active, fence_entity_region, region_of_world_pos,
    EntityRegion, Migrating, RegionId,
};
use crate::world::{EntityLocation, GameWorldMap, PlayerGameWorld};

/// `SCMovementInput` 阶段的轻量归属同步：
/// 1. 维护玩家 `PlayerGameWorld` / `EntityLocation` 并为尚未归属或刚切维的玩家分配 `EntityRegion`；
/// 2. 为尚未挂接 `EntityRegion` 的非玩家生物与方块实体补充归属并激活其区域。
pub(crate) fn region_ownership_sync(world: World, map: Res<GameWorldMap>) {
    let manager = world.get_resource::<MinecraftWorldManager>();

    // 1. Players (`MinecraftClient`)
    for entity in world.entities_with_component::<MinecraftClient>() {
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&entity) else {
            continue;
        };
        let Some(game_world_id) = map.find_by_world(world_id.as_ref()) else {
            continue;
        };
        set_component_if_changed(&world, &entity, PlayerGameWorld(game_world_id));
        if let Some(mgr) = manager.as_deref() {
            if let Some(mc_world) = mgr.get_world(world_id.as_ref()) {
                set_component_if_changed(
                    &world,
                    &entity,
                    EntityLocation::from_world(mc_world, game_world_id),
                );
            }
        }

        // 正在迁入、切维或传送围栏中的实体等待目标完成接管，绝不强行重写。
        if world.get_component::<Migrating<RegionId>>(&entity).is_some() {
            continue;
        }
        if world
            .get_resource::<crate::transfer::TransferCoordinator>()
            .is_some_and(|tc| tc.is_transferring(&entity))
        {
            continue;
        }
        if world
            .get_component::<PlayerMovement>(&entity)
            .is_some_and(|m| m.state.read().teleport_position.is_some())
        {
            continue;
        }

        let pos = player_pos(&world, &entity);
        let Some((x, z)) = pos else {
            continue;
        };
        let region = region_of_world_pos(game_world_id, x, z);

        if let Some(current_er) = world.get_component::<EntityRegion<RegionId>>(&entity) {
            // 同世界内由 source region 在 worker 结束时经邮箱发起跨区迁移；
            // 仅当发现 `world` 维度意外失配（外部直接改写了 MinecraftWorldId）时围栏纠正。
            if current_er.0.world != game_world_id {
                drop(current_er);
                fence_entity_region(&world, &entity);
                ensure_entity_region(&world, &entity, region);
            } else {
                ensure_region_active(&world, current_er.0);
            }
        } else {
            ensure_entity_region(&world, &entity, region);
        }
    }

    // 2. Unassigned non-player living entities (`MinecraftEntityId` + `Transform` + `MinecraftWorldId`)
    for entity in world.entities_with_component::<MinecraftEntityId>() {
        if world.get_component::<MinecraftClient>(&entity).is_some()
            || world.get_component::<EntityRegion<RegionId>>(&entity).is_some()
            || world.get_component::<Migrating<RegionId>>(&entity).is_some()
        {
            continue;
        }
        let (Some(world_id), Some(transform)) = (
            world.get_component::<MinecraftWorldId>(&entity),
            world.get_component::<Transform>(&entity),
        ) else {
            continue;
        };
        let Some(game_world_id) = map.find_by_world(world_id.as_ref()) else {
            continue;
        };
        let pos = transform.inner.read().position;
        let region = region_of_world_pos(game_world_id, pos.x, pos.z);
        ensure_entity_region(&world, &entity, region);
    }

    // 3. Unassigned block entities (`BlockEntityRef`)
    for entity in world.entities_with_component::<BlockEntityRef>() {
        if world.get_component::<EntityRegion<RegionId>>(&entity).is_some()
            || world.get_component::<Migrating<RegionId>>(&entity).is_some()
        {
            continue;
        }
        let Some(reference) = world.get_component::<BlockEntityRef>(&entity) else {
            continue;
        };
        let Some(game_world_id) = map.find_by_world(&reference.world) else {
            continue;
        };
        let region = region_of_world_pos(
            game_world_id,
            reference.pos.0 as f32 + 0.5,
            reference.pos.2 as f32 + 0.5,
        );
        ensure_entity_region(&world, &entity, region);
    }
}

fn player_pos(world: &World, entity: &sc_ecs::entity::EntityId) -> Option<(f32, f32)> {
    if let Some(movement) = world.get_component::<PlayerMovement>(entity) {
        if let Some(pos) = movement.state.read().last_position {
            return Some((pos.x, pos.z));
        }
    }
    if let Some(transform) = world.get_component::<Transform>(entity) {
        let pos = transform.inner.read().position;
        return Some((pos.x, pos.z));
    }
    if let Some(client) = world.get_component::<MinecraftClient>(entity) {
        let pos = client.data.read().position;
        return Some((pos.x, pos.z));
    }
    None
}
