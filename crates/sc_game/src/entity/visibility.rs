//! 实体可见集（viewer sync）：谁看见哪个实体，由游戏域独占维护。
//!
//! Entity visibility (viewer sync): who sees which entity, owned by the game domain.
//!
//! 判据只有一条：**实体所在区块 ∈ 玩家已送达区块 ∧ 同世界**。用“已送达”
//! （`ChunkView.delivery_ledger`）而不是“想要”（`desired_chunks`），否则会把实体发进
//! 客户端还没拿到的区块，造出无从渲染的孤儿 actor。
//!
//! One predicate: **the entity's chunk is in the player's delivered set, same world**.
//! Delivered (`delivery_ledger`), not desired (`desired_chunks`) — otherwise an entity
//! would be introduced into a chunk the client does not hold yet.
//!
//! 设计要点（`docs/entity_visibility_and_health_design_2026-10-25.md`）：
//!
//! - 可见集是**可重算的状态**，不是事件队列：预算耗尽只会推迟收敛，下一 tick 从同样的
//!   权威输入重算出同样的增量（§4.5）。因此本模块没有任何待办队列，也不存在
//!   “集合说看得见、客户端却没收到”的中间态——提交与发布成对发生，遇预算拒绝就地停止。
//! - 纳管对象是**全部非玩家版本包实体**（评审 Q11）：生物、矿车、盔甲架一视同仁。
//!   玩家由 `AddPlayer`/`PlayerList` 路径管理；掉落物与方块实体没有 `MinecraftEntity`，
//!   天然不纳管，投递行为与今天完全一致。
//! - 网络层只读 [`SpawnedFor`] 决定收件人（§5.2）；本模块从不构造协议字段（规则 6）。
//!
//! The viewer set is **recomputable state**, not an event queue: a spent budget only
//! defers convergence, and commit/publish happen in pairs so a committed set never
//! lacks its fact. The network layer reads the sets; wire fields are never built here.

use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::params::resource::ResMut;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_entity::motion::Transform;
use sc_entity::viewer::{SpawnedFor, ViewersOf};
use sc_packloader::entity::MinecraftEntity;
use sc_utils::game::client::MinecraftClient;
use sc_world::chunk::ChunkPosition;
use sc_world::chunk_view::ChunkView;
use sc_world::manager::MinecraftWorldId;
use sc_world::storage::ChunkKey;
use std::collections::{HashMap, HashSet};

use crate::net::{IntentPublisher, IntentReliability, NetworkOutbox};

/// 每 tick 最多重算多少个“跨区块”的实体。
///
/// Upper bound on chunk-crossing entities recomputed per tick.
const MAX_RESYNCED_ENTITIES_PER_TICK: usize = 256;

/// 每 tick 最多处理多少个视野变化的玩家。
///
/// Upper bound on players with a changed delivered view, processed per tick.
const MAX_RESYNCED_PLAYERS_PER_TICK: usize = 64;

/// 索引里每个世界最多跟踪多少个实体（规则 11）。
///
/// Upper bound on entities the spatial index tracks per world (rule 11).
const MAX_INDEXED_ENTITIES_PER_WORLD: usize = 2048;

/// 实体所在区块键：可见集索引的游标组件。
///
/// The entity's chunk key: the cursor component of the visibility index.
///
/// 定义在游戏域而不是 `sc_entity`：区块键属于世界域，`sc_entity` 有意不依赖 `sc_world`。
/// `None` 表示尚未入索引（未生成、已被摘除或索引已满）。
/// Lives in the game domain because chunk keys belong to `sc_world`, which
/// `sc_entity` deliberately does not depend on. `None` means "not indexed".
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityChunkKey(pub Option<ChunkKey>);

/// 记录“某个玩家相对某一个区块已经对齐过”。
///
/// Records that a player has been reconciled with respect to one chunk.
///
/// 播种/补介绍只处理了**一个**区块，因此只能把这一个区块并入 `ViewedChunks`；
/// 写整份 delivered 集合会让该玩家之后“失去”这个区块时被视为“无变化”，
/// 从而留下过期的 `SpawnedFor`（撤销事实永远发不出去）。只并一个区块会让她在下一趟
/// 因为 `known != delivered` 再走一次全量对齐，代价是每人一次，且必然收敛。
/// A seed or intro reconciles exactly one chunk, so only that chunk may be merged in:
/// writing the whole delivered set would later make a lost chunk look like "no change"
/// and strand a stale `SpawnedFor` (the outro could never be produced). Merging one
/// chunk costs one extra full pass per player and always converges.
///
/// - `world`: 根 World
/// - `viewer`: 玩家实体
/// - `chunk`: 已对齐的区块
fn note_reconciled_chunk(world: &World, viewer: &EntityId, chunk: ChunkKey) {
    let mut chunks = world
        .get_component::<ViewedChunks>(viewer)
        .map(|viewed| viewed.chunks.clone())
        .unwrap_or_default();
    if chunks.insert(chunk) {
        world.add_component(
            viewer,
            ViewedChunks { chunks },
        );
    }
}

/// 玩家侧：上次同步时“已送达”的区块集合。
///
/// Player side: the delivered chunk set as of the last sync.
///
/// 与 `ChunkView.delivery_ledger` 比较得到视野增量；两者一致时本玩家直接跳过，
/// 所以稳态成本是一次集合比较。
/// Compared against `delivery_ledger`; an equal set skips the player, so the
/// steady-state cost is one set comparison.
#[derive(Component, Clone, Debug, Default)]
pub struct ViewedChunks {
    /// 上次同步时的已送达区块。
    ///
    /// Delivered chunks at the last sync.
    pub chunks: HashSet<ChunkKey>,
}

/// `(世界, 区块) → 该区块内的纳管实体` 空间索引。
///
/// Spatial index of `(world, chunk) → managed entities` in that chunk.
///
/// 与 `BlockEntityIndex` 同族：有界、满了就拒绝并记日志（失败关闭）。它只服务可见集计算，
/// 不是世界状态的权威来源——丢了只会导致一次重算，不会破坏玩法。
/// Same family as `BlockEntityIndex`: bounded and fail-closed. It only serves
/// visibility; losing it costs a recompute, never gameplay correctness.
#[derive(Resource, Default)]
pub struct ChunkEntityIndex {
    /// `(世界 id, 区块键)` → 实体集合。
    ///
    /// `(world id, chunk key)` → entity set.
    cells: HashMap<(MinecraftWorldId, ChunkKey), HashSet<EntityId>>,
    /// 每世界已索引实体数（上限判定用）。
    ///
    /// Indexed entities per world (for the cap).
    per_world: HashMap<MinecraftWorldId, usize>,
}

impl ChunkEntityIndex {
    /// 该区块内的实体（返回副本，调用方不持锁）。
    ///
    /// Entities in one chunk (copied; callers hold no lock).
    ///
    /// - `world_id`: 世界 id
    /// - `chunk`: 区块键
    pub fn entities_in(&self, world_id: &MinecraftWorldId, chunk: ChunkKey) -> Vec<EntityId> {
        self.cells
            .get(&(world_id.clone(), chunk))
            .map(|entities| entities.iter().copied().collect())
            .unwrap_or_default()
    }

    /// 把实体登记到指定区块；重复登记无害。
    ///
    /// Indexes an entity under a chunk; re-inserting is a no-op.
    ///
    /// - `world_id`: 世界 id
    /// - `chunk`: 区块键
    /// - `entity`: 目标实体
    ///
    /// # Returns
    /// `false` 表示世界上限已满而未登记（调用方按“暂不可见”处理，不是错误）。
    /// `false` means the per-world cap refused the entry ("not visible yet", not an
    /// error).
    pub fn insert(&mut self, world_id: &MinecraftWorldId, chunk: ChunkKey, entity: EntityId) -> bool {
        let cell = self.cells.entry((world_id.clone(), chunk)).or_default();
        if cell.contains(&entity) {
            return true;
        }
        let counter = self.per_world.entry(world_id.clone()).or_insert(0);
        if *counter >= MAX_INDEXED_ENTITIES_PER_WORLD {
            log::warn!(
                "[visibility] world chunk index full (limit {MAX_INDEXED_ENTITIES_PER_WORLD}); {entity:?} not indexed"
            );
            if cell.is_empty() {
                self.cells.remove(&(world_id.clone(), chunk));
            }
            return false;
        }
        cell.insert(entity);
        *counter += 1;
        true
    }

    /// 从指定区块摘除实体；空区块连键一起删（避免键无限累积）。
    ///
    /// Removes an entity from a chunk and drops the cell once empty (keys must not
    /// accumulate).
    ///
    /// - `world_id`: 世界 id
    /// - `chunk`: 区块键
    /// - `entity`: 目标实体
    pub fn remove(&mut self, world_id: &MinecraftWorldId, chunk: ChunkKey, entity: &EntityId) {
        let key = (world_id.clone(), chunk);
        let Some(entities) = self.cells.get_mut(&key) else {
            return;
        };
        if entities.remove(entity) {
            if let Some(counter) = self.per_world.get_mut(world_id) {
                *counter = counter.saturating_sub(1);
            }
        }
        if entities.is_empty() {
            self.cells.remove(&key);
        }
    }

    /// 已索引条目数（诊断与测试用）。
    ///
    /// Number of indexed entries (diagnostics and tests).
    pub fn len(&self) -> usize {
        self.per_world.values().sum()
    }

    /// 是否没有任何索引条目。
    ///
    /// Whether the index is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 该实体是否纳入可见集管理：版本包实体且不是玩家。
///
/// Whether an entity is viewer-managed: a pack entity that is not a player.
///
/// 玩家判据沿用仓库既有做法（根世界上 `MinecraftClient` 标记玩家，见
/// `damage/apply.rs` 的 `is_player`）。掉落物与方块实体没有 `MinecraftEntity`，天然排除。
/// Players are recognised the way the game domain already does it (root-world
/// `MinecraftClient`); drops and block entities never carry `MinecraftEntity`.
///
/// - `world`: 根 World
/// - `entity`: 目标实体
pub fn is_visibility_managed(world: &World, entity: &EntityId) -> bool {
    world.get_component::<MinecraftEntity>(entity).is_some()
        && world.get_component::<MinecraftClient>(entity).is_none()
}

/// 世界坐标 → 区块键（脚部坐标向下取整）。
///
/// World coordinates → chunk key (floored).
///
/// - `dimension`: 维度 id
/// - `x`: 世界 X
/// - `z`: 世界 Z
pub fn chunk_of_world_position(dimension: i32, x: f32, z: f32) -> ChunkKey {
    ChunkKey::new(
        dimension,
        ChunkPosition::from_world(x.floor() as i32, z.floor() as i32),
    )
}

/// 玩家可见性输入的轻量快照。
///
/// A light snapshot of one player's visibility inputs.
pub(crate) struct PlayerView {
    /// 玩家实体。
    ///
    /// Player entity.
    entity: EntityId,
    /// 玩家 runtime id（介绍/撤销事实的收件人标识）。
    ///
    /// Player runtime id: how intro/outro facts address them.
    runtime_id: u64,
    /// 所在世界。
    ///
    /// Owning world.
    world_id: MinecraftWorldId,
    /// 已送达区块。
    ///
    /// Delivered chunks.
    delivered: HashSet<ChunkKey>,
}

/// 采集全部可参与可见集的玩家。
///
/// Collects every player that can take part in visibility.
///
/// 要求 `ChunkView` + `MinecraftWorldId` + `MinecraftEntityId` 齐备：缺 runtime id 就无从
/// 寻址，缺 ChunkView 就不知道它真正持有哪些区块。
/// Requires `ChunkView`, `MinecraftWorldId` and `MinecraftEntityId`: without a runtime
/// id there is nothing to address, without a chunk view nothing is known delivered.
///
/// - `world`: 根 World
pub(crate) fn player_views(world: &World) -> Vec<PlayerView> {
    let mut out = Vec::new();
    for player in world.entities_with_component::<ChunkView>() {
        let Some(runtime_id) = world
            .get_component::<sc_entity::MinecraftEntityId>(&player)
            .map(|id| id.0)
        else {
            continue;
        };
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&player) else {
            continue;
        };
        let Some(view) = world.get_component::<ChunkView>(&player) else {
            continue;
        };
        let delivered = view.read().delivery_ledger.keys().copied().collect();
        out.push(PlayerView {
            entity: player,
            runtime_id,
            world_id: world_id.as_ref().clone(),
            delivered,
        });
    }
    out
}

/// 实体当前所在区块。
///
/// The chunk an entity currently occupies.
///
/// - `world`: 根 World
/// - `entity`: 目标实体
/// - `dimension_of`: 世界 id → 维度 id（批量场景先查好，避免每实体一次资源查找）
fn entity_chunk(
    world: &World,
    entity: &EntityId,
    dimension_of: &dyn Fn(&MinecraftWorldId) -> Option<i32>,
) -> Option<ChunkKey> {
    let world_id = world.get_component::<MinecraftWorldId>(entity)?;
    let transform = world.get_component::<Transform>(entity)?;
    let dimension = dimension_of(world_id.as_ref())?;
    let position = transform.read().position;
    Some(chunk_of_world_position(dimension, position.x, position.z))
}

/// 该实体此刻应当被哪些玩家看见（`(玩家实体, runtime id)` 列表）。
///
/// Which players should see this entity now, as `(player, runtime id)` pairs.
///
/// `spawn_entity` 与 `viewer_sync` **必须**共用它：两处判断不一致就是幽灵实体的来源。
/// `spawn_entity` and `viewer_sync` must share it; two predicates is exactly where
/// ghost entities come from.
///
/// - `world`: 根 World
/// - `entity`: 目标实体
/// - `chunk`: 实体所在区块
/// - `players`: 玩家快照
pub(crate) fn viewers_of(
    world: &World,
    entity: &EntityId,
    chunk: ChunkKey,
    players: &[PlayerView],
) -> Vec<(EntityId, u64)> {
    let Some(world_id) = world.get_component::<MinecraftWorldId>(entity) else {
        return Vec::new();
    };
    viewers_in_view(world_id.as_ref(), chunk, players)
        .into_iter()
        .filter(|(viewer, _)| viewer != entity)
        .collect()
}

/// 纯谓词：给定世界与区块，哪些玩家应当看得见。
///
/// Pure predicate: which players should see a chunk of this world.
///
/// 生成路径需要在**创建实体之前**就知道答案（先确认出站预算，再决定是否生成），
/// 所以判据本身不依赖实体已经存在。
/// The spawn path must know the answer *before* the entity exists (admission is
/// checked first), so the predicate never requires the entity itself.
///
/// - `world_id`: 实体所在世界
/// - `chunk`: 实体所在区块
/// - `players`: 玩家快照
pub(crate) fn viewers_in_view(
    world_id: &MinecraftWorldId,
    chunk: ChunkKey,
    players: &[PlayerView],
) -> Vec<(EntityId, u64)> {
    players
        .iter()
        .filter(|player| &player.world_id == world_id)
        .filter(|player| player.delivered.contains(&chunk))
        .map(|player| (player.entity, player.runtime_id))
        .collect()
}

/// 生成瞬间写下可见性：入索引、写 `EntityChunkKey` 与双向集合。
///
/// Records visibility at spawn time: index entry, `EntityChunkKey` and both sets.
///
/// 收件人列表由调用方在创建实体前用 [`viewers_in_view`] 算好，因此“要不要给出站预算留位置”
/// 与“生成后发给谁”用的是同一个答案。
/// The recipient list is computed by the caller **before** the entity exists via
/// [`viewers_in_view`], so admission and delivery share one answer.
///
/// - `world`: 根 World
/// - `index`: 空间索引（缺失时只写集合，`viewer_sync` 会在下一 tick 补索引）
/// - `entity`: 刚生成的实体
/// - `chunk`: 实体所在区块
/// - `viewers`: 应当看见它的玩家
pub fn record_spawned_viewers(
    world: &World,
    mut index: Option<&mut ChunkEntityIndex>,
    entity: &EntityId,
    chunk: ChunkKey,
    viewers: &[(EntityId, u64)],
) {
    let Some(world_id) = world.get_component::<MinecraftWorldId>(entity) else {
        return;
    };
    if let Some(index) = index.as_mut() {
        // 索引满时只丢“可被快速找到”这个优化，不丢实体本身；`insert` 自己会 warn。
        // A full index only costs the fast lookup (it warns); never retry it per tick.
        index.insert(world_id.as_ref(), chunk, *entity);
    }
    // 游标始终记录**观察到的**区块：写 `None` 会让下一 tick 把它当成“刚跨区块”而反复重试
    // 并反复 warn（日志放大）。索引里有没有它，由 `insert`/`remove` 自己保证幂等。
    // The cursor always records the observed chunk: storing `None` would make every
    // later pass look like a chunk crossing and re-warn forever.
    world.add_component(entity, EntityChunkKey(Some(chunk)));
    let mut set = SpawnedFor::default();
    for (viewer, _) in viewers {
        set.players.insert(*viewer);
        add_viewer_link(world, *viewer, *entity);
        note_reconciled_chunk(world, viewer, chunk);
    }
    world.add_component(entity, set);
}

/// 每 tick 维护全部纳管实体的可见集。
///
/// Maintains the viewer sets of every managed entity once per tick.
///
/// 三个增量来源（不做实体×玩家全量比对）：
/// 1. 实体跨区块 → 只重算该实体；
/// 2. 玩家已送达集合变化 → 通过索引只重算涉及区块里的实体；
/// 3. 新实体由 `spawn_entity` 当场播种。
///
/// Steady state does no work per entity beyond a chunk compare, and none per player
/// beyond a set compare.
///
/// - `world`: 根 World
/// - `outbox`: 出站 intent 队列
/// - `index`: 空间索引
pub fn viewer_sync(
    world: World,
    mut outbox: ResMut<NetworkOutbox>,
    mut index: ResMut<ChunkEntityIndex>,
) {
    sync_viewers(&world, &mut outbox, &mut index);
}

/// [`viewer_sync`] 的可测内核：系统参数只是取资源，真正的逻辑在这里。
///
/// The testable core of [`viewer_sync`]; the system only unwires system params.
///
/// - `world`: 根 World
/// - `outbox`: 出站 intent 队列
/// - `index`: 空间索引
pub(crate) fn sync_viewers(
    world: &World,
    outbox: &mut NetworkOutbox,
    index: &mut ChunkEntityIndex,
) {
    let players = player_views(world);
    if players.is_empty() {
        return;
    }
    let manager = world.get_resource::<sc_world::manager::MinecraftWorldManager>();
    let dimension_of = |world_id: &MinecraftWorldId| -> Option<i32> {
        manager
            .as_ref()
            .and_then(|manager| manager.get_world(world_id))
            .map(|minecraft_world| minecraft_world.storage_dimension_id())
    };
    let mut plan = VisibilityPlan::default();
    resync_moved_entities(
        world,
        index,
        &players,
        &dimension_of,
        MAX_RESYNCED_ENTITIES_PER_TICK,
        &mut plan,
    );
    resync_changed_players(
        world,
        index,
        &players,
        MAX_RESYNCED_PLAYERS_PER_TICK,
        &dimension_of,
        &mut plan,
    );
    if plan.is_empty() {
        return;
    }
    let mut publisher = IntentPublisher::new(outbox).with_world(world);
    commit(world, &mut publisher, plan);
}

/// 一次同步攒出的可见性增量。
///
/// One sync pass' worth of visibility deltas.
#[derive(Default)]
struct VisibilityPlan {
    /// 需要介绍事实的实体（收件人未去重，提交时统一去重）。
    ///
    /// Entities needing an intro fact (dedup happens at commit).
    intro: HashMap<EntityId, Vec<(EntityId, u64)>>,
    /// 需要撤销事实的实体。
    ///
    /// Entities needing an outro fact.
    outro: HashMap<EntityId, Vec<(EntityId, u64)>>,
    /// 本次已对齐视野的玩家 → 其新 delivered 集合。
    ///
    /// Players whose view was reconciled, with their new delivered set.
    viewed_chunks: HashMap<EntityId, HashSet<ChunkKey>>,
}

impl VisibilityPlan {
    /// 是否没有任何增量（用于跳过发布器构造）。
    ///
    /// Whether nothing changed (lets the sync skip building a publisher).
    fn is_empty(&self) -> bool {
        self.intro.is_empty() && self.outro.is_empty() && self.viewed_chunks.is_empty()
    }
}

/// 实体跨区块：只重算这些实体的可见者。
///
/// Recomputes only the entities that crossed a chunk border.
#[allow(clippy::type_complexity)]
fn resync_moved_entities(
    world: &World,
    index: &mut ChunkEntityIndex,
    players: &[PlayerView],
    dimension_of: &dyn Fn(&MinecraftWorldId) -> Option<i32>,
    budget: usize,
    plan: &mut VisibilityPlan,
) {
    let mut handled = 0usize;
    for entity in world.entities_with_component::<MinecraftEntity>() {
        if !is_visibility_managed(world, &entity) {
            continue;
        }
        if handled >= budget {
            // 预算用完：集合原样保留，下一 tick 从权威输入重算（幂等）。
            // Budget spent: sets stay and the next pass recomputes the same deltas.
            break;
        }
        handled += 1;
        let Some(chunk) = entity_chunk(world, &entity, dimension_of) else {
            continue;
        };
        let previous = world
            .get_component::<EntityChunkKey>(&entity)
            .and_then(|state| state.0);
        if previous == Some(chunk) {
            continue;
        }
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&entity) else {
            continue;
        };
        if let Some(old) = previous {
            index.remove(world_id.as_ref(), old, &entity);
        }
        // 无论是否成功入索引都推进游标（见 `record_spawned_viewers` 里的说明）。
        // Advance the cursor whether or not the insert succeeded, for the same reason.
        index.insert(world_id.as_ref(), chunk, entity);
        world.add_component(&entity, EntityChunkKey(Some(chunk)));
        queue_delta(
            world,
            &entity,
            viewers_of(world, &entity, chunk, players),
            plan,
        );
    }
}

/// 把某实体的“应当可见者”与现有 `SpawnedFor` 比较，写入 intro/outro 增量。
///
/// Compares an entity's intended viewers with its current `SpawnedFor` and records the
/// intro/outro deltas.
///
/// - `world`: 根 World
/// - `entity`: 目标实体
/// - `wanted`: 应当看见它的玩家
/// - `plan`: 增量收集器
fn queue_delta(
    world: &World,
    entity: &EntityId,
    wanted: Vec<(EntityId, u64)>,
    plan: &mut VisibilityPlan,
) {
    let current: HashSet<EntityId> = world
        .get_component::<SpawnedFor>(entity)
        .map(|set| set.players.clone())
        .unwrap_or_default();
    let wanted_ids: HashSet<EntityId> = wanted.iter().map(|(viewer, _)| *viewer).collect();
    for (viewer, runtime_id) in wanted {
        if current.contains(&viewer) {
            continue;
        }
        plan.intro.entry(*entity).or_default().push((viewer, runtime_id));
    }
    for viewer in current.difference(&wanted_ids) {
        if let Some(runtime_id) = player_runtime_id(world, viewer) {
            plan.outro.entry(*entity).or_default().push((*viewer, runtime_id));
        }
    }
}

/// 玩家视野变化：通过索引只重算涉及区块里的候选实体。
///
/// Recomputes only candidate entities in the chunks a player's view gained or lost.
fn resync_changed_players(
    world: &World,
    index: &ChunkEntityIndex,
    players: &[PlayerView],
    budget: usize,
    dimension_of: &dyn Fn(&MinecraftWorldId) -> Option<i32>,
    plan: &mut VisibilityPlan,
) {
    let mut handled = 0usize;
    for player in players {
        let known = world
            .get_component::<ViewedChunks>(&player.entity)
            .map(|viewed| viewed.chunks.clone())
            .unwrap_or_default();
        if known == player.delivered {
            continue;
        }
        if handled >= budget {
            break;
        }
        handled += 1;
        let mut candidates: HashSet<EntityId> = HashSet::new();
        for chunk in player.delivered.union(&known) {
            candidates.extend(index.entities_in(&player.world_id, *chunk));
        }
        candidates.extend(
            world
                .get_component::<ViewersOf>(&player.entity)
                .map(|mirror| mirror.entities.clone())
                .unwrap_or_default(),
        );
        for entity in candidates {
            if !is_visibility_managed(world, &entity) {
                continue;
            }
            let Some(chunk) = entity_chunk(world, &entity, &dimension_of) else {
                continue;
            };
            let should_see = player.delivered.contains(&chunk);
            let sees = world
                .get_component::<SpawnedFor>(&entity)
                .is_some_and(|set| set.players.contains(&player.entity));
            if should_see && !sees {
                plan.intro
                    .entry(entity)
                    .or_default()
                    .push((player.entity, player.runtime_id));
            } else if sees && !should_see {
                plan.outro
                    .entry(entity)
                    .or_default()
                    .push((player.entity, player.runtime_id));
            }
        }
        plan.viewed_chunks.insert(player.entity, player.delivered.clone());
    }
}

/// 提交增量：逐实体“先确认预算与发布、再改集合”，遇预算拒绝立即停止。
///
/// Commits deltas per entity—publish first, mutate sets second—and stops at the first
/// admission refusal.
///
/// 停止是安全的：未处理的实体集合未变、事实未发，下一 tick 会重算出同样的增量；
/// 绝不允许出现“集合已改而事实没发”。
/// Stopping is safe because unprocessed entities keep both their sets and their
/// pending facts; a committed set without its fact is never allowed.
fn commit(
    world: &World,
    publisher: &mut IntentPublisher<'_>,
    plan: VisibilityPlan,
) {
    // 显式定序：按 runtime id 排序（`EntityId` 没有 `Ord`），让同批事实的顺序可复现。
    // Explicit order: sort by runtime id (`EntityId` is not `Ord`) so a batch of facts
    // is reproducible.
    let order = |entities: &mut Vec<(u64, EntityId)>| {
        entities.sort_by_key(|(runtime_id, _)| *runtime_id);
    };
    let mut intros: Vec<(u64, EntityId)> = plan
        .intro
        .keys()
        .filter_map(|entity| entity_runtime_id(world, entity).map(|id| (id, *entity)))
        .collect();
    order(&mut intros);
    let mut outros: Vec<(u64, EntityId)> = plan
        .outro
        .keys()
        .filter_map(|entity| entity_runtime_id(world, entity).map(|id| (id, *entity)))
        .collect();
    order(&mut outros);

    for (_, entity) in intros {
        let Some(viewers) = dedupe(plan.intro.get(&entity)) else {
            continue;
        };
        let Some(mut payload) = crate::entity::describe_living_entity(world, &entity) else {
            continue;
        };
        payload.viewers = runtime_ids(&viewers);
        if !publisher.admits(IntentReliability::ReliableFact) {
            log::debug!("[visibility] intro budget full; deferring the rest of this pass");
            return;
        }
        let reconciled = world
            .get_component::<EntityChunkKey>(&entity)
            .and_then(|state| state.0);
        for (viewer, _) in &viewers {
            add_viewer_link(world, *viewer, entity);
            if let Some(chunk) = reconciled {
                note_reconciled_chunk(world, viewer, chunk);
            }
        }
        add_spawned_for(world, &entity, viewers.iter().map(|(viewer, _)| *viewer));
        publisher.publish(payload);
    }

    for (_, entity) in outros {
        let Some(viewers) = dedupe(plan.outro.get(&entity)) else {
            continue;
        };
        let Some(world_id) = world
            .get_component::<MinecraftWorldId>(&entity)
            .map(|id| id.as_ref().clone())
        else {
            continue;
        };
        let Some(runtime_id) = entity_runtime_id(world, &entity) else {
            continue;
        };
        if !publisher.admits(IntentReliability::ReliableFact) {
            log::debug!("[visibility] outro budget full; deferring the rest of this pass");
            return;
        }
        for (viewer, _) in &viewers {
            remove_viewer_link(world, *viewer, entity);
        }
        remove_spawned_for(world, &entity, viewers.iter().map(|(viewer, _)| *viewer));
        publisher.publish(crate::net::HideEntityFromViewers {
            world_id,
            runtime_id,
            viewers: runtime_ids(&viewers),
        });
    }

    for (player, chunks) in plan.viewed_chunks {
        world.add_component(&player, ViewedChunks { chunks });
    }
}

/// 收件人去重（同一实体可能同时被实体侧与玩家侧排进本趟）。
///
/// Deduplicates recipients (an entity can be queued by both passes in one sync).
fn dedupe(entries: Option<&Vec<(EntityId, u64)>>) -> Option<Vec<(EntityId, u64)>> {
    let raw = entries?;
    let mut seen: HashSet<EntityId> = HashSet::new();
    let out: Vec<(EntityId, u64)> = raw
        .iter()
        .filter(|(viewer, _)| seen.insert(*viewer))
        .copied()
        .collect();
    (!out.is_empty()).then_some(out)
}

/// 收件人 runtime id 列表（intent 载荷形状）。
///
/// The recipient runtime-id list in the payload's shape.
fn runtime_ids(viewers: &[(EntityId, u64)]) -> std::sync::Arc<[u64]> {
    viewers
        .iter()
        .map(|(_, runtime_id)| *runtime_id)
        .collect::<Vec<_>>()
        .into()
}

/// 实体的 runtime id。
///
/// An entity's runtime id.
fn entity_runtime_id(world: &World, entity: &EntityId) -> Option<u64> {
    world
        .get_component::<sc_entity::MinecraftEntityId>(entity)
        .map(|id| id.0)
}

/// 玩家的 runtime id。
///
/// A player's runtime id.
fn player_runtime_id(world: &World, player: &EntityId) -> Option<u64> {
    entity_runtime_id(world, player)
}

/// 跨维度/传送信道 Stage 2 (`SourceFenced`) 清理实体的旧空间可见性镜像与空间索引条目。
///
/// Detaches an entity's visibility state cleanly when fencing the source world:
/// drops its entry from `ChunkEntityIndex`, clears `ViewedChunks` and `EntityChunkKey`,
/// removes bilateral `SpawnedFor` / `ViewersOf` mirrors, and emits `HideEntityFromViewers`
/// where admitted.
pub fn fence_entity_visibility(
    world: &World,
    entity: &EntityId,
    publisher: &mut IntentPublisher<'_>,
) {
    let old_world_id = world
        .get_component::<MinecraftWorldId>(entity)
        .map(|w| w.as_ref().clone());
    let old_chunk = world
        .get_component::<EntityChunkKey>(entity)
        .and_then(|c| c.0);

    if let (Some(world_id), Some(chunk)) = (old_world_id.as_ref(), old_chunk) {
        if let Some(mut index) = world.get_resource_mut::<ChunkEntityIndex>() {
            index.remove(world_id, chunk, entity);
        }
    }
    world.add_component(entity, EntityChunkKey(None));
    world.remove_component::<ViewedChunks>(entity);

    // 1) If other players were seeing this entity, revoke their view cleanly.
    if let (Some(world_id), Some(self_rt)) = (old_world_id.clone(), entity_runtime_id(world, entity))
    {
        if let Some(spawned) = world.get_component::<SpawnedFor>(entity) {
            let viewers: Vec<(EntityId, u64)> = spawned
                .players
                .iter()
                .filter_map(|viewer| player_runtime_id(world, viewer).map(|rt| (*viewer, rt)))
                .collect();
            drop(spawned);
            if !viewers.is_empty() {
                for (viewer, _) in &viewers {
                    remove_viewer_link(world, *viewer, *entity);
                }
                remove_spawned_for(world, entity, viewers.iter().map(|(v, _)| *v));
                if publisher.admits(IntentReliability::ReliableFact) {
                    publisher.publish(crate::net::HideEntityFromViewers {
                        world_id,
                        runtime_id: self_rt,
                        viewers: runtime_ids(&viewers),
                    });
                }
            }
        }
    }

    // 2) If this player was seeing other entities, drop bilateral links & notify player to despawn them.
    if let (Some(self_rt), Some(world_id), Some(mirror)) = (
        player_runtime_id(world, entity),
        old_world_id,
        world.get_component::<ViewersOf>(entity),
    ) {
        let seen_entities: Vec<EntityId> = mirror.entities.iter().copied().collect();
        drop(mirror);
        for target in seen_entities {
            remove_spawned_for(world, &target, std::iter::once(*entity));
            remove_viewer_link(world, *entity, target);
            if let Some(target_rt) = entity_runtime_id(world, &target) {
                if publisher.admits(IntentReliability::ReliableFact) {
                    publisher.publish(crate::net::HideEntityFromViewers {
                        world_id: world_id.clone(),
                        runtime_id: target_rt,
                        viewers: std::sync::Arc::from([self_rt]),
                    });
                }
            }
        }
    }
}

/// 往实体可见集里加玩家。
///
/// Adds players to an entity's viewer set.
fn add_spawned_for(
    world: &World,
    entity: &EntityId,
    viewers: impl Iterator<Item = EntityId>,
) {
    let mut set = world
        .get_component::<SpawnedFor>(entity)
        .map(|current| current.players.clone())
        .unwrap_or_default();
    set.extend(viewers);
    world.add_component(entity, SpawnedFor { players: set });
}

/// 从实体可见集里摘玩家。
///
/// Removes players from an entity's viewer set.
fn remove_spawned_for(
    world: &World,
    entity: &EntityId,
    viewers: impl Iterator<Item = EntityId>,
) {
    let Some(current) = world.get_component::<SpawnedFor>(entity) else {
        return;
    };
    let mut set = current.players.clone();
    for viewer in viewers {
        set.remove(&viewer);
    }
    world.add_component(entity, SpawnedFor { players: set });
}

/// 维护玩家侧镜像（用于断线一次性清理）。
///
/// Maintains the player-side mirror (which enables one-pass disconnect cleanup).
pub(crate) fn add_viewer_link(world: &World, viewer: EntityId, entity: EntityId) {
    let mut mirror = world
        .get_component::<ViewersOf>(&viewer)
        .map(|current| current.entities.clone())
        .unwrap_or_default();
    if mirror.insert(entity) {
        world.add_component(&viewer, ViewersOf { entities: mirror });
    }
}

/// 摘除玩家侧镜像条目。
///
/// Drops one player-side mirror entry.
pub(crate) fn remove_viewer_link(world: &World, viewer: EntityId, entity: EntityId) {
    let Some(current) = world.get_component::<ViewersOf>(&viewer) else {
        return;
    };
    let mut mirror = current.entities.clone();
    if mirror.remove(&entity) {
        world.add_component(&viewer, ViewersOf { entities: mirror });
    }
}

/// 实体即将消失时清掉它的全部可见性痕迹，并返回最后的可见者 runtime id。
///
/// Clears every visibility trace of a leaving entity and returns its last viewers'
/// runtime ids.
///
/// 返回值供移除挂点决定 `RemoveEntity` 的收件人（世界级事实必须发给全部当前可见者）。
/// The caller uses the returned ids to address the world-level `RemoveEntity` fact.
///
/// - `world`: 根 World
/// - `index`: 空间索引
/// - `entity`: 即将移除的实体
pub fn forget_entity_visibility(
    world: &World,
    index: &mut ChunkEntityIndex,
    entity: &EntityId,
) -> Vec<u64> {
    let viewers: Vec<(EntityId, u64)> = world
        .get_component::<SpawnedFor>(entity)
        .map(|set| {
            set.players
                .iter()
                .filter_map(|viewer| {
                    player_runtime_id(world, viewer).map(|runtime_id| (*viewer, runtime_id))
                })
                .collect()
        })
        .unwrap_or_default();
    for (viewer, _) in &viewers {
        remove_viewer_link(world, *viewer, *entity);
    }
    if let Some(chunk) = world.get_component::<EntityChunkKey>(entity).and_then(|state| state.0) {
        if let Some(world_id) = world.get_component::<MinecraftWorldId>(entity) {
            index.remove(world_id.as_ref(), chunk, entity);
        }
    }
    world.add_component(entity, EntityChunkKey(None));
    viewers.into_iter().map(|(_, runtime_id)| runtime_id).collect()
}

/// 玩家断线/离场时把它从所有实体的可见集里摘掉（只遍历它自己的镜像）。
///
/// Drops a departing player from every entity's viewer set by walking only its own
/// mirror.
///
/// 必须在 `world.despawn(player)` 之前调用：之后就没有 `ViewersOf` 可读了。
/// Must run before `world.despawn(player)`, since afterwards there is no mirror left to
/// read.
///
/// - `world`: 根 World
/// - `player`: 离场的玩家实体
pub fn forget_player_visibility(world: &World, player: &EntityId) {
    let entities = world
        .get_component::<ViewersOf>(player)
        .map(|mirror| mirror.entities.clone())
        .unwrap_or_default();
    for entity in &entities {
        remove_spawned_for(world, entity, std::iter::once(*player));
    }
    if !entities.is_empty() {
        world.add_component(player, ViewersOf::default());
    }
    if world.get_component::<ViewedChunks>(player).is_some() {
        world.add_component(player, ViewedChunks::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用真实 World 造两个实体句柄（EntityId 不能手工构造）。
    ///
    /// Builds two entity handles through a real World (`EntityId` is not constructible
    /// by hand).
    fn two_entities() -> (World, EntityId, EntityId) {
        let world = World::new();
        let first = world.spawn(EntityChunkKey(None));
        let second = world.spawn(sc_entity::MinecraftEntityId(2));
        (world, first, second)
    }

    #[test]
    fn index_inserts_removes_and_drops_empty_cells() {
        let (_world, first, second) = two_entities();
        let world_id = MinecraftWorldId::random();
        let a = chunk_of_world_position(0, 0.0, 0.0);
        let b = chunk_of_world_position(0, 32.0, 0.0);
        let mut index = ChunkEntityIndex::default();

        assert!(index.insert(&world_id, a, first));
        assert!(index.insert(&world_id, a, first), "re-insert is a no-op");
        assert_eq!(index.entities_in(&world_id, a), vec![first]);
        assert!(index.insert(&world_id, a, second));
        assert_eq!(index.len(), 2);

        index.remove(&world_id, a, &first);
        index.remove(&world_id, a, &second);
        assert!(index.is_empty(), "empty cells must not keep keys alive");

        assert!(index.insert(&world_id, b, first));
        assert_eq!(index.entities_in(&world_id, a), Vec::new());
        assert_eq!(index.entities_in(&world_id, b), vec![first]);
    }

    #[test]
    fn chunk_keys_floor_to_the_block_column() {
        assert_eq!(
            chunk_of_world_position(0, -0.5, 15.9).position,
            ChunkPosition::new(-1, 0)
        );
        assert_eq!(
            chunk_of_world_position(0, 0.0, 16.0).position,
            ChunkPosition::new(0, 1)
        );
    }

    #[test]
    fn plans_are_empty_until_something_changes() {
        assert!(VisibilityPlan::default().is_empty());
    }
}
