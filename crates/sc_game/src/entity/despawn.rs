//! 实体移除：死亡停留计数与唯一移除挂点。
//!
//! Entity removal: the death-linger counter and the single removal entry point.
//!
//! 之前只有生成、没有移除，导致两个后果：`MinecraftEntitiesManager` 只增不减，
//! 以及生物死亡后原地不动。本模块把“消失”收成一个挂点 [`remove_entity`]：
//! Removal used to not exist at all, which left two holes: `MinecraftEntitiesManager`
//! only ever grew, and a dead creature just stood in place. This module makes
//! "disappearing" one entry point: [`remove_entity`].
//!
//! - 世界级事实 `RemoveEntity` 先发布，再拆状态（顺序反过来会让网络层查不到可见者）；
//!   the world-level `RemoveEntity` fact goes out before state is torn down;
//! - 出站预算不足时**整次移除推迟**（`DespawnAfter` 至少保留 1 tick，下一 tick 重试），
//!   绝不出现“集合已空而事实未发”；
//!   a full outbox defers the whole removal rather than committing an empty set with
//!   no fact;
//! - 幂等：实体已消失时返回 [`RemovalError::Gone`]，调用方可以安全重试。
//!   it is idempotent: an already-gone entity reports [`RemovalError::Gone`].

use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_entity::MinecraftEntityId;
use sc_packloader::entity::MinecraftEntity;
use sc_utils::game::client::MinecraftClient;
use sc_world::manager::MinecraftWorldId;
use std::collections::HashSet;

use crate::net::{IntentPublisher, IntentReliability, NetworkOutbox};

// 死亡滞留调参集中在 `crate::config::entity`；原路径通过 `pub use` 保留。
// Death-linger tuning lives in `crate::config::entity`; the old path is
// preserved through `pub use`.
pub use crate::config::entity::DEATH_LINGER_TICKS;

/// 死亡停留计数：到 0 时由 [`removal_tick`] 走唯一移除挂点。
///
/// Death-linger counter; at zero [`removal_tick`] runs the single removal entry point.
///
/// 用组件而不是队列承载：实体数本身有上限，组件随实体一起消失，不存在需要单独
/// 清理的无界缓冲（规则 11）。
/// Carried as a component instead of a queue: entities are already capped, and the
/// counter disappears with the entity, so there is no unbounded buffer to drain.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DespawnAfter(pub u8);

/// 移除原因（只用于日志与将来的策略分支，不进入网络载荷）。
///
/// Removal reason (logging and future policy hooks only; never on the wire).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalReason {
    /// 致命伤害后停留到期。
    ///
    /// The death linger elapsed after fatal damage.
    Died,
    /// 服务端主动移除（管理命令、未来的清理策略）。
    ///
    /// Server-initiated removal (admin command, future cleanup policy).
    Removed,
}

/// 移除失败原因。
///
/// Removal failure reasons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalError {
    /// 实体已经不在了（重复移除）——不是错误，调用方可忽略。
    ///
    /// The entity is already gone (duplicate removal) — not a real failure.
    Gone,
    /// 出站预算已满：整次移除未发生，调用方下一 tick 重试即可。
    ///
    /// The outbound budget is full: nothing changed, retry on the next tick.
    Deferred,
    /// 实体缺少数网寻址所需组件（不是版本包实体或缺 id）。
    ///
    /// The entity lacks the components needed to address it (not a pack entity, or no
    /// id was allocated).
    Unaddressable,
}

/// 唯一移除挂点：发布世界级事实 → 清可见性与索引 → 归还 id → despawn。
///
/// The single removal entry point: publish the world-level fact, clear visibility and
/// index entries, release the id, then despawn.
///
/// - `world`: 根 World
/// - `publisher`: intent 发布器（移除是可靠事实）
/// - `entity`: 目标实体
/// - `reason`: 移除原因（日志）
pub fn remove_entity(
    world: &World,
    publisher: &mut IntentPublisher<'_>,
    entity: &EntityId,
    reason: RemovalReason,
) -> Result<(), RemovalError> {
    let Some(runtime_id) = world.get_component::<MinecraftEntityId>(entity).map(|id| id.0) else {
        // 从未拿到网络 id 的实体（例如手工 spawn 的测试实体）：直接 despawn，不发事实。
        // An entity that never got a network id (hand-built test entities): despawn
        // without a fact, since there is nothing for clients to drop.
        if world.get_component::<MinecraftEntity>(entity).is_none() {
            return Err(RemovalError::Unaddressable);
        }
        world.despawn(entity);
        return Ok(());
    };
    if !publisher.admits(IntentReliability::ReliableFact) {
        return Err(RemovalError::Deferred);
    }
    let Some(world_id) = world.get_component::<MinecraftWorldId>(entity) else {
        return Err(RemovalError::Unaddressable);
    };

    // 世界级移除**必须定向**发：outbox 在 `Last` 才翻译 intent，那时本实体已经 despawn，
    // 主体既查不到世界也查不到可见集，按“同世界广播”解析会直接 `continue` 把事实丢掉
    // （客户端留下永久幽灵 actor）。收件人就是它当前的全部可见者——也正是唯一真正持有
    // 这个 actor 的客户端集合，所以“从所有人眼前消失”与“撤销可见性”在此刻是同一件事。
    // A world-level removal must still be addressed: the outbox translates in `Last`,
    // after this entity has been despawned, so resolving the subject by world would
    // silently drop the fact and leave a permanent ghost actor on clients. The
    // recipients are its current viewers - the exact set of clients holding the actor.
    let viewers: HashSet<EntityId> = world
        .get_component::<sc_entity::viewer::SpawnedFor>(entity)
        .map(|set| set.players.clone())
        .unwrap_or_default();
    let viewer_ids: Vec<u64> = viewers
        .iter()
        .filter_map(|viewer| {
            world
                .get_component::<MinecraftEntityId>(viewer)
                .map(|id| id.0)
        })
        .collect();
    if !viewer_ids.is_empty() {
        publisher.publish(crate::net::HideEntityFromViewers {
            world_id: world_id.as_ref().clone(),
            runtime_id,
            viewers: viewer_ids.into(),
        });
    }

    // 事实已受理，接下来拆状态：可见性、镜像、索引、id 注册表、实体本身。
    // The fact is accepted, so now tear state down: visibility, mirror, index, the
    // id registry, then the entity.
    for viewer in &viewers {
        crate::entity::visibility::remove_viewer_link(world, *viewer, *entity);
    }
    if let Some(mut index) = world.get_resource_mut::<crate::entity::visibility::ChunkEntityIndex>() {
        crate::entity::visibility::forget_entity_visibility(world, &mut index, entity);
    }
    if let Some(mut manager) = world.get_resource_mut::<sc_entity::manager::MinecraftEntitiesManager>() {
        manager.remove_entity_by_ecs_id(entity);
    }
    world.despawn(entity);
    log::debug!("[entity-remove] runtime_id={runtime_id} removed ({reason:?})");
    Ok(())
}

/// 立即移除（不留死亡动画）：给“不需要停留”的调用点用的薄封装。
///
/// Removes an entity without a death linger; a thin wrapper for callers that never
/// want one.
///
/// 预算满时返回 `Err(RemovalError::Deferred)`，调用方自行决定重试还是放弃——本函数
/// **不会**偷偷排队（可重算状态，见可见性设计 §4.5）。
/// A deferred result is returned to the caller; nothing is silently queued.
///
/// - `world`: 根 World
/// - `entity`: 目标实体
/// - `reason`: 移除原因
pub fn despawn_now(world: &World, entity: &EntityId) {
    let Some(mut outbox) = world.get_resource_mut::<NetworkOutbox>() else {
        world.despawn(entity);
        return;
    };
    let mut publisher = IntentPublisher::new(&mut outbox).with_world(world);
    match remove_entity(world, &mut publisher, entity, RemovalReason::Removed) {
        Ok(()) | Err(RemovalError::Gone) => {}
        Err(RemovalError::Deferred) => {
            // 生成回滚路径遇到预算满：实体已经不需要在世界上留下痕迹，直接 despawn 并
            // 记一条 error——它从未被任何客户端看见过，所以不发事实是安全的。
            // A spawn rollback with a full budget: the entity was never introduced to
            // anyone, so despawning without a fact is safe.
            log::error!("[entity-remove] rollback path had no fact budget; despawning silently");
            if let Some(mut index) =
                world.get_resource_mut::<crate::entity::visibility::ChunkEntityIndex>()
            {
                crate::entity::visibility::forget_entity_visibility(world, &mut index, entity);
            }
            if let Some(mut manager) =
                world.get_resource_mut::<sc_entity::manager::MinecraftEntitiesManager>()
            {
                manager.remove_entity_by_ecs_id(entity);
            }
            world.despawn(entity);
        }
        Err(RemovalError::Unaddressable) => {
            world.despawn(entity);
        }
    }
}

/// 每 tick 推进死亡停留计数，到期即移除。
///
/// Advances the death-linger counters each tick and removes what expires.
///
/// 放在 `PostUpdate`：所有伤害与移动结算都已完成，本 tick 不会再有新的致命伤害插进来。
/// Runs in `PostUpdate`, after damage and movement settled for the tick.
///
/// 同时兜住“已死但没有计数器”的漏网实体（例如死亡发生在标记组件尚未挂载的旧路径上）：
/// 给它们补上 1 tick 的计数，保证尸体不会永久占住生成上限。
/// It also adopts `Dead` entities that never got a counter, so corpses can never hold
/// the spawn budget hostage.
///
/// - `world`: 根 World
/// - `outbox`: 出站 intent 队列
pub fn removal_tick(world: World, mut outbox: ResMut<NetworkOutbox>) {
    tick_despawns(&world, &mut outbox);
}

/// [`removal_tick`] 的可测内核。
///
/// The testable core of [`removal_tick`].
///
/// - `world`: 根 World
/// - `outbox`: 出站 intent 队列
pub(crate) fn tick_despawns(world: &World, outbox: &mut NetworkOutbox) {
    let mut expired: Vec<EntityId> = Vec::new();
    let mut adopted: Vec<EntityId> = Vec::new();
    for entity in world.entities_with_component::<DespawnAfter>() {
        // 玩家永远不走移除：死亡后由重生流程接管。
        // Players never take the removal path; respawn owns them.
        if world.get_component::<MinecraftClient>(&entity).is_some() {
            continue;
        }
        let Some(counter) = world.get_component::<DespawnAfter>(&entity) else {
            continue;
        };
        let DespawnAfter(ticks) = *counter;
        drop(counter);
        if ticks == 0 {
            expired.push(entity);
        } else {
            world.add_component(&entity, DespawnAfter(ticks - 1));
        }
    }
    for entity in world.entities_with_component::<crate::damage::Dead>() {
        if world.get_component::<MinecraftClient>(&entity).is_some() {
            continue;
        }
        if world.get_component::<DespawnAfter>(&entity).is_some() {
            continue;
        }
        adopted.push(entity);
    }
    if expired.is_empty() && adopted.is_empty() {
        return;
    }
    let mut publisher = IntentPublisher::new(outbox).with_world(world);
    for entity in adopted {
        world.add_component(&entity, DespawnAfter(DEATH_LINGER_TICKS));
    }
    for entity in expired {
        if let Err(error) = remove_entity(world, &mut publisher, &entity, RemovalReason::Died) {
            if matches!(error, RemovalError::Deferred) {
                // 预算满：计数器归零状态保留，下一 tick 再试（幂等）。
                // Full budget: the zero counter stays and the next tick retries.
                log::debug!("[entity-remove] no fact budget left; retrying next tick");
                break;
            }
        }
    }
}
