//! 实体可见集组件。
//!
//! Entity visibility-set components.
//!
//! 谁看见谁由游戏域（`sc_game::entity::visibility`）独占维护：`viewer_sync` 每 tick 依据
//! “玩家已送达区块 ∩ 实体所在区块”做差分，`spawn_entity` 在生成瞬间用同一个判据写出初始集合。
//! 网络层只读这些集合做投递，不再自己按“同世界”广播。
//!
//! Who sees whom is owned by the game domain (`sc_game::entity::visibility`):
//! `viewer_sync` diffs "player's delivered chunks ∩ entity's chunk" every tick, and
//! `spawn_entity` writes the initial sets with the same predicate. The network layer
//! only reads these sets; it no longer decides recipients on its own.
//!
//! 语义约定（**没有**“空集 = 所有人”这种回退）：
//! - [`SpawnedFor`] 存在 ⇒ 集合就是完整答案，空集表示“当前没人看得见”；
//! - [`SpawnedFor`] 不存在 ⇒ 该实体未纳入可见集管理（掉落物、方块实体、玩家），
//!   投递沿用旧行为（同世界广播）。判定由调用方按“实体是否有该组件”一次完成。
//!
//! Semantics (there is **no** "empty means everyone" fallback):
//! - [`SpawnedFor`] present ⇒ the set is the whole answer; empty means nobody sees it;
//! - [`SpawnedFor`] absent ⇒ the entity is not viewer-managed (item drops, block
//!   entities, players) and delivery keeps the legacy same-world behaviour.

use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use std::collections::HashSet;

/// 哪些玩家看到该实体（实体侧）。
///
/// Which players see the entity (entity side).
///
/// 由 `viewer_sync` 在玩家进入/离开视野时增删；`MoveEntityAbsolute` / `SetEntityMotion` /
/// `SyncHealth` / `RemoveEntity` 等状态事实只发给集合内的玩家。
/// Maintained by `viewer_sync` as players enter/leave view; state facts such as
/// `MoveEntityAbsolute`, `SetEntityMotion`, `SyncHealth` and `RemoveEntity` go only to
/// the players in the set.
#[derive(Component, Clone, Debug, Default)]
pub struct SpawnedFor {
    /// 当前看得见该实体的玩家实体 id。
    ///
    /// Entity ids of the players that currently see this entity.
    pub players: HashSet<EntityId>,
}

/// 玩家视野中包含哪些实体（玩家侧镜像）。
///
/// Which entities are in a player's view (player-side mirror).
///
/// 与 [`SpawnedFor`] 互为转置，用于玩家断线/换维度时一次性摘除引用（避免遍历全部实体）。
/// The transpose of [`SpawnedFor`]; used to drop references in one pass when a player
/// disconnects or changes dimension.
#[derive(Component, Clone, Debug, Default)]
pub struct ViewersOf {
    /// 该玩家当前看得见的实体 id。
    ///
    /// Entity ids the player currently sees.
    pub entities: HashSet<EntityId>,
}
