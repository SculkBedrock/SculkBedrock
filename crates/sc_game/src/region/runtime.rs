//! 生产 Region 并行运行时：
//! - [`RegionRuntimeConfig`]：调度参数（tick 间隔、worker 数、空闲回收阈值、迁移超时）；
//! - [`RegionBlockQueues`]：跨 region 方块编辑有界邮箱（按目标 `RegionId` 分桶，避免写锁全局化）；
//! - [`RegionBlockUpdates`]：按 `RegionId` 分片的计划刻调度器（邻接传播投递到目标分片）；
//! - [`RegionActivity`]：空闲 region 跟踪，供有界回收；
//! - [`region_game_tick`]：单个 region worker 每 50ms 执行的游戏逻辑闭环；
//! - [`region_reconcile_tick`]：根调度非阻塞巡检（超时迁移恢复、活跃区激活、空闲区安全回收）。

use parking_lot::{Mutex, RwLock};
use sc_block::position::BlockPosition;
use sc_block::update::{BlockTickClock, BlockUpdateKind, BlockUpdateQueue, BlockUpdateStats, EnqueueOutcome};
use sc_block::write::{
    apply_loaded_changes_local, BlockChangeQueue, BlockChangeResult, PendingBlockChange,
};
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_entity::motion::Transform;
use sc_utils::game::client::MinecraftClient;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use crate::config::world::REGION_SIZE_CHUNKS;
use crate::ecs_ext::set_component_if_changed;
use crate::movement::PlayerMovement;
use crate::net::{IntentPublisher, NetworkOutbox, PendingConnectionFaults, PendingInventoryResync};
use crate::region::{
    BoundedRegionScheduler, EntityRegion, Migrating, RegionGrid, RegionHub, RegionId, RegionStatus,
};
use crate::world::GameWorldMap;

/// 默认固定游戏刻间隔：50ms（20 TPS）。
pub const GAME_TICK_INTERVAL: Duration = Duration::from_millis(50);

/// 单个目标 region 跨区方块编辑邮箱容量上限。
pub const MAX_REGION_BLOCK_MAILBOX: usize = 4096;

/// 空闲 region 在没有任何归属实体、掉落物或待处理工作后等待回收的根 tick 数（20TPS 下约 60s）。
pub const DEFAULT_IDLE_REGION_REAP_TICKS: u64 = 1200;

/// Region 并行调度运行时配置。
#[derive(Resource, Clone, Debug)]
pub struct RegionRuntimeConfig {
    pub tick_interval: Duration,
    pub worker_count: usize,
    pub idle_reap_ticks: u64,
    pub migration_recovery_timeout: Duration,
}

impl Default for RegionRuntimeConfig {
    fn default() -> Self {
        Self {
            tick_interval: GAME_TICK_INTERVAL,
            worker_count: BoundedRegionScheduler::<RegionId>::default_worker_count(),
            idle_reap_ticks: DEFAULT_IDLE_REGION_REAP_TICKS,
            migration_recovery_timeout: Duration::from_secs(5),
        }
    }
}

/// 按目标 [`RegionId`] 分桶的跨 region 待落盘方块变更邮箱。
///
/// 当区域 A 产生的方块变更（例如水流动或活塞/植物跨边界生长）落在区域 B 内时，
/// 变更投递到此邮箱，由区域 B 在下一个 tick 直接在自身 chunk 列锁下并发落盘。
#[derive(Resource, Default)]
pub struct RegionBlockQueues {
    mailboxes: RwLock<HashMap<RegionId, Arc<Mutex<VecDeque<PendingBlockChange>>>>>,
}

impl RegionBlockQueues {
    fn mailbox(&self, region: RegionId) -> Arc<Mutex<VecDeque<PendingBlockChange>>> {
        if let Some(existing) = self.mailboxes.read().get(&region).cloned() {
            return existing;
        }
        let mut guard = self.mailboxes.write();
        guard
            .entry(region)
            .or_insert_with(|| Arc::new(Mutex::new(VecDeque::new())))
            .clone()
    }

    /// 尝试向目标 region 的有界邮箱投递一条待应用变更；容量满时退回原条目。
    pub fn try_push(
        &self,
        target: RegionId,
        entry: PendingBlockChange,
    ) -> Result<(), PendingBlockChange> {
        let mailbox = self.mailbox(target);
        let mut q = mailbox.lock();
        if q.len() >= MAX_REGION_BLOCK_MAILBOX {
            return Err(entry);
        }
        q.push_back(entry);
        Ok(())
    }

    /// 取走目标 region 的全部跨区入站方块变更。
    pub fn take(&self, region: RegionId) -> Vec<PendingBlockChange> {
        let Some(mailbox) = self.mailboxes.read().get(&region).cloned() else {
            return Vec::new();
        };
        let mut q = mailbox.lock();
        q.drain(..).collect()
    }

    /// 目标 region 是否仍有待消费的跨区方块变更。
    pub fn has_pending(&self, region: &RegionId) -> bool {
        let Some(mailbox) = self.mailboxes.read().get(region).cloned() else {
            return false;
        };
        let pending = !mailbox.lock().is_empty();
        pending
    }

    /// 若目标邮箱为空则回收桶条目（不丢失并发新入队消息）。
    pub fn remove_if_empty(&self, region: &RegionId) {
        let mut guard = self.mailboxes.write();
        let should_remove = guard
            .get(region)
            .is_some_and(|mailbox| mailbox.lock().is_empty());
        if should_remove {
            guard.remove(region);
        }
    }
}

/// 单个 [`RegionId`] 独占的计划刻队列与统计分片。
#[derive(Default)]
pub struct RegionUpdateShard {
    pub current_tick: u64,
    pub queue: BlockUpdateQueue,
    pub stats: BlockUpdateStats,
}

/// 按 [`RegionId`] 分片的计划刻资源：每个活跃区域只锁自己的分片，消除全局队列争用。
#[derive(Resource, Default)]
pub struct RegionBlockUpdates {
    shards: RwLock<HashMap<RegionId, Arc<Mutex<RegionUpdateShard>>>>,
}

impl RegionBlockUpdates {
    /// 读取或按需创建区域分片句柄。
    pub fn shard(&self, region: RegionId, seed_tick: u64) -> Arc<Mutex<RegionUpdateShard>> {
        if let Some(existing) = self.shards.read().get(&region).cloned() {
            return existing;
        }
        let mut guard = self.shards.write();
        guard
            .entry(region)
            .or_insert_with(|| {
                Arc::new(Mutex::new(RegionUpdateShard {
                    current_tick: seed_tick,
                    queue: BlockUpdateQueue::default(),
                    stats: BlockUpdateStats::default(),
                }))
            })
            .clone()
    }

    /// 在目标区域分片的本地时钟基础上排入一条延迟更新。
    pub fn schedule_delay(
        &self,
        region: RegionId,
        seed_tick: u64,
        world_id: MinecraftWorldId,
        position: BlockPosition,
        layer: u8,
        delay_ticks: u64,
        kind: BlockUpdateKind,
        priority: i8,
    ) -> EnqueueOutcome {
        let shard = self.shard(region, seed_tick);
        let mut guard = shard.lock();
        let current_tick = guard.current_tick;
        let mut stats = std::mem::take(&mut guard.stats);
        let outcome = guard.queue.enqueue_delay(
            world_id,
            position,
            layer,
            delay_ticks,
            kind,
            priority,
            current_tick,
            &mut stats,
        );
        guard.stats = stats;
        outcome
    }

    /// 目标区域是否还有未到期/未消费的计划刻。
    pub fn has_pending(&self, region: &RegionId) -> bool {
        let Some(shard) = self.shards.read().get(region).cloned() else {
            return false;
        };
        let pending = !shard.lock().queue.is_empty();
        pending
    }

    /// 统计所有区域分片中尚未处理的计划刻总数（调试与测试辅助）。
    pub fn total_pending(&self) -> usize {
        let shards: Vec<_> = self.shards.read().values().cloned().collect();
        shards.into_iter().map(|s| s.lock().queue.len()).sum()
    }

    /// 获取仍含待处理更新的区域集合。
    pub fn pending_regions(&self) -> HashSet<RegionId> {
        let entries: Vec<_> = self
            .shards
            .read()
            .iter()
            .map(|(r, s)| (*r, s.clone()))
            .collect();
        entries
            .into_iter()
            .filter_map(|(region, shard)| {
                if !shard.lock().queue.is_empty() {
                    Some(region)
                } else {
                    None
                }
            })
            .collect()
    }

    /// 仅当分片队列为空时移除空分片。
    pub fn remove_if_empty(&self, region: &RegionId) {
        let mut guard = self.shards.write();
        let should_remove = guard
            .get(region)
            .is_some_and(|shard| shard.lock().queue.is_empty());
        if should_remove {
            guard.remove(region);
        }
    }
}

/// 跟踪各 region 连续空闲 tick 数，避免刚激活跨边界任务的区域被过早回收。
#[derive(Resource, Default)]
pub struct RegionActivity {
    idle_ticks: Mutex<HashMap<RegionId, u64>>,
}

impl RegionActivity {
    /// 标记 region 有新工作/新实体，清零空闲计数。
    pub fn touch(&self, region: RegionId) {
        self.idle_ticks.lock().insert(region, 0);
    }

    fn record_idle(&self, region: RegionId) -> u64 {
        let mut guard = self.idle_ticks.lock();
        let count = guard.entry(region).or_insert(0);
        *count = count.saturating_add(1);
        *count
    }

    fn remove(&self, region: &RegionId) {
        self.idle_ticks.lock().remove(region);
    }
}

/// 将区块坐标映射到所属 [`RegionId`]。
#[inline]
pub fn region_of_chunk(
    game_world_id: crate::world::GameWorldId,
    chunk_x: i32,
    chunk_z: i32,
) -> RegionId {
    RegionGrid::new(game_world_id, REGION_SIZE_CHUNKS).region_of(chunk_x, chunk_z)
}

/// 将世界坐标 `(pos_x, pos_z)`（方块/实体坐标系）映射到所属 [`RegionId`]。
#[inline]
pub fn region_of_world_pos(
    game_world_id: crate::world::GameWorldId,
    pos_x: f32,
    pos_z: f32,
) -> RegionId {
    let chunk_x = (pos_x.floor() as i32).div_euclid(16);
    let chunk_z = (pos_z.floor() as i32).div_euclid(16);
    RegionGrid::new(game_world_id, REGION_SIZE_CHUNKS).region_of(chunk_x, chunk_z)
}

/// 由 `(MinecraftWorldId, BlockPosition)` 解析所属 [`RegionId`]；世界未注册时返回 `None`。
#[inline]
pub fn region_of_mc_world_block(
    map: &GameWorldMap,
    mc_world_id: &MinecraftWorldId,
    pos: BlockPosition,
) -> Option<RegionId> {
    let gw = map.find_by_world(mc_world_id)?;
    let chunk = pos.chunk_position();
    Some(RegionGrid::new(gw, REGION_SIZE_CHUNKS).region_of(chunk.x, chunk.z))
}

/// 查询当前持有组件 `C` 的实体；若指定了 `Some(region)`，则只返回归属该 `region` 的实体。
pub fn entities_in_region<C: Component>(world: &World, region: Option<RegionId>) -> Vec<EntityId> {
    let entities = world.entities_with_component::<C>();
    let Some(target) = region else {
        return entities;
    };
    entities
        .into_iter()
        .filter(|entity| {
            world
                .get_component::<EntityRegion<RegionId>>(entity)
                .is_some_and(|er| er.0 == target)
        })
        .collect()
}

/// 判断单个实体是否属于指定 region（`None` 表示不按 region 过滤）。
#[inline]
pub fn entity_in_region(world: &World, entity: &EntityId, region: Option<RegionId>) -> bool {
    let Some(target) = region else {
        return true;
    };
    world
        .get_component::<EntityRegion<RegionId>>(entity)
        .is_some_and(|er| er.0 == target)
}

/// 确保目标 region 已注册到 `RegionHub` 并被 `BoundedRegionScheduler` 调度（幂等、并发安全）。
pub fn ensure_region_active(world: &World, region: RegionId) {
    if let Some(activity) = world.get_resource::<RegionActivity>() {
        activity.touch(region);
    }
    if let Some(hub) = world.get_resource::<RegionHub<RegionId>>() {
        hub.spawn_region_if_absent(region);
    }
    if let Some(scheduler) = world.get_resource::<BoundedRegionScheduler<RegionId>>() {
        let interval = world
            .get_resource::<RegionRuntimeConfig>()
            .map(|c| c.tick_interval)
            .unwrap_or(GAME_TICK_INTERVAL);
        scheduler.schedule_region(region, interval);
    }
}

/// 确保实体的 [`EntityRegion`] 已附着且目标 region 已激活；
/// 若实体正在迁移（持有 `Migrating`）或已有归属，仅当显式覆盖时使用本函数不会破坏迁移围栏。
pub fn ensure_entity_region(world: &World, entity: &EntityId, region: RegionId) {
    if world
        .get_component::<Migrating<RegionId>>(entity)
        .is_some()
    {
        return;
    }
    ensure_region_active(world, region);
    set_component_if_changed(world, entity, EntityRegion::<RegionId>(region));
}

/// 从实体上移除 [`EntityRegion`]（离开当前区域、切维、传送前围栏），防止原 region 继续并发 tick。
pub fn fence_entity_region(world: &World, entity: &EntityId) -> Option<RegionId> {
    let prev = world
        .get_component::<EntityRegion<RegionId>>(entity)
        .map(|er| er.0);
    if prev.is_some() {
        world.remove_component::<EntityRegion<RegionId>>(entity);
    }
    prev
}

/// 读取实体的当前世界与 `(x, z)` 位置，用于跨边界迁移判定。
fn entity_world_position(world: &World, entity: &EntityId) -> Option<(MinecraftWorldId, f32, f32)> {
    let mc_world_id = world.get_component::<MinecraftWorldId>(entity)?;
    let (x, z) = if let Some(movement) = world.get_component::<PlayerMovement>(entity) {
        let last = movement.state.read().last_position;
        if let Some(pos) = last {
            (pos.x, pos.z)
        } else if let Some(tf) = world.get_component::<Transform>(entity) {
            let inner = tf.inner.read();
            (inner.position.x, inner.position.z)
        } else if let Some(client) = world.get_component::<MinecraftClient>(entity) {
            let pos = client.data.read().position;
            (pos.x, pos.z)
        } else {
            return None;
        }
    } else if let Some(tf) = world.get_component::<Transform>(entity) {
        let inner = tf.inner.read();
        (inner.position.x, inner.position.z)
    } else {
        return None;
    };
    Some((mc_world_id.as_ref().clone(), x, z))
}

/// 检查本 region 拥有的实体是否已经跨越 8x8 区块边界；若跨界，通过围栏邮箱移交给目标 region。
fn migrate_entities_leaving_region(world: &World, region: RegionId) {
    let Some(hub) = world.get_resource::<RegionHub<RegionId>>() else {
        return;
    };
    let Some(map) = world.get_resource::<GameWorldMap>() else {
        return;
    };
    let owned = entities_in_region::<EntityRegion<RegionId>>(world, Some(region));
    for entity in owned {
        // BlockEntityRef 是固定方块坐标实体，不随物理移动，跳过位置查询。
        if world
            .get_component::<crate::block_entity::BlockEntityRef>(&entity)
            .is_some()
        {
            continue;
        }
        let Some((mc_world_id, x, z)) = entity_world_position(world, &entity) else {
            continue;
        };
        let Some(game_world_id) = map.find_by_world(&mc_world_id) else {
            continue;
        };
        let target = region_of_world_pos(game_world_id, x, z);
        if target == region {
            continue;
        }
        ensure_region_active(world, target);
        if !hub.begin_migration_concurrent(world, entity, region, target) {
            log::debug!(
                "cross-region migration deferred/rolled back: entity={entity:?} from={region:?} to={target:?}"
            );
        }
    }
}

/// 将本 region 累积在局部 `NetworkOutbox` 中的 intents 短暂批量汇入根 `NetworkOutbox`。
/// 遵循全局唯一资源加锁顺序：`NetworkOutbox -> PendingInventoryResync -> PendingConnectionFaults`。
fn flush_local_outbox(world: &World, local_outbox: &mut NetworkOutbox) {
    if local_outbox.is_empty() {
        return;
    }
    let intents = local_outbox.drain();
    let Some(mut outbox) = world.get_resource_mut::<NetworkOutbox>() else {
        return;
    };
    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());
    for intent in intents {
        publisher.publish_intent(intent);
    }
}

/// 提交本 region 产生的与入站跨区的方块变更：
/// - 目标仍在本 region 的已加载列，通过 `apply_loaded_changes_local` 直接并发落列；
/// - 未命中缓存列的回交全局 `BlockChangeQueue` 走异步加载与重试；
/// - 目标在邻近 region 的推入邻区 [`RegionBlockQueues`] 邮箱并激活邻区。
fn commit_region_block_changes(
    world: &World,
    region: RegionId,
    mut local_changes: BlockChangeQueue,
    local_outbox: &mut NetworkOutbox,
) {
    let mut entries = world
        .get_resource::<RegionBlockQueues>()
        .map(|queues| queues.take(region))
        .unwrap_or_default();
    entries.extend(local_changes.drain());
    if entries.is_empty() {
        return;
    }

    let map = world.get_resource::<GameWorldMap>();
    let queues = world.get_resource::<RegionBlockQueues>();
    let mut local_entries = Vec::new();
    let mut fallback_global = Vec::new();

    for entry in entries {
        let target_region = map
            .as_deref()
            .and_then(|m| region_of_mc_world_block(m, &entry.change.world_id, entry.change.position));
        match target_region {
            Some(target) if target == region => local_entries.push(entry),
            Some(target) => {
                if let Some(queues) = queues.as_deref() {
                    ensure_region_active(world, target);
                    match queues.try_push(target, entry) {
                        Ok(()) => {}
                        Err(returned) => fallback_global.push(returned),
                    }
                } else {
                    fallback_global.push(entry);
                }
            }
            None => fallback_global.push(entry),
        }
    }

    if !local_entries.is_empty() {
        if let Some(manager) = world.get_resource::<MinecraftWorldManager>() {
            let outcome = apply_loaded_changes_local(&manager, local_entries);
            for (request_id, applied) in outcome.results {
                world.send_event(BlockChangeResult {
                    request_id,
                    applied,
                });
            }
            for fact in &outcome.changed {
                if fact.previous != fact.current {
                    world.send_event(fact.clone());
                }
            }
            let changed = outcome.changed;
            if !changed.is_empty() {
                let mut publisher = IntentPublisher::new(local_outbox).with_world(world);
                crate::block::process_block_changed_facts(world, changed, &mut publisher);
            }
            fallback_global.extend(outcome.unloaded);
        } else {
            for PendingBlockChange { request_id, .. } in local_entries {
                world.send_event(BlockChangeResult {
                    request_id,
                    applied: false,
                });
            }
        }
    }

    if !fallback_global.is_empty() {
        if let Some(mut global_queue) = world.get_resource_mut::<BlockChangeQueue>() {
            for entry in fallback_global {
                global_queue.push_pending(entry);
            }
        } else {
            for PendingBlockChange { request_id, .. } in fallback_global {
                world.send_event(BlockChangeResult {
                    request_id,
                    applied: false,
                });
            }
        }
    }
}

/// 生产级单 region 并行 tick（由 [`BoundedRegionScheduler`] 工作线程池以 50ms 节拍驱动）。
///
/// 同一时刻一个 `RegionId` 最多只在一个 worker 上运行，且各 region 写入独立的
/// `local_outbox` / `local_changes` 与 per-region 分片，不会互相串行阻塞。
pub fn region_game_tick(world: &World, region: RegionId) {
    let region_tick = {
        let Some(hub) = world.get_resource::<RegionHub<RegionId>>() else {
            return;
        };
        let Some(slot) = hub.slot(&region) else {
            return;
        };
        if slot.status() != RegionStatus::Running {
            return;
        }
        hub.process_inbound_slot(world, &region);
        slot.advance_tick()
    };
    let _ = region_tick;

    let mut local_outbox = NetworkOutbox::default();
    let mut local_changes = BlockChangeQueue::default();

    crate::block::advance_block_break_in_region(
        world,
        Some(region),
        &mut local_changes,
        &mut local_outbox,
    );

    {
        let mut publisher = IntentPublisher::new(&mut local_outbox).with_world(world);
        crate::movement::movement_input_drain_in_region(world, Some(region), &mut publisher);
        crate::movement::movement_physics_in_region(world, Some(region), &mut publisher);
        crate::item::item_drop_tick_in_region(world, Some(region), &mut publisher);
        crate::item::item_pickup_tick_in_region(world, Some(region), &mut publisher);
        crate::furnace::process_tick_in_region(
            world,
            Some(region),
            &mut local_changes,
            &mut publisher,
        );
        crate::hunger::hunger_tick_in_region(world, Some(region), &mut publisher);
        crate::oxygen::oxygen_tick_in_region(world, Some(region), &mut publisher);
        crate::damage::hazard_and_fire_tick_in_region(
            world,
            Some(region),
            &mut local_changes,
            &mut publisher,
        );
        crate::block::block_tick_in_region(world, region, &mut local_changes, &mut publisher);
    }

    commit_region_block_changes(world, region, local_changes, &mut local_outbox);
    migrate_entities_leaving_region(world, region);
    flush_local_outbox(world, &mut local_outbox);
}

/// 根调度 `Update` 阶段的非阻塞协同系统：
/// 1. 恢复超时未完成的 `Migrating` 实体，避免目标卸载/饱和导致的永久孤儿；
/// 2. 对已有待处理跨区工作（如 `/setblock` 邻接计划刻或跨区投递邮箱）确保目标 region 激活；
/// 3. 对持续空闲超过阈值的空 region 安全摘除调度并回收资源槽位。
pub fn region_reconcile_tick(world: World) {
    let config = world
        .get_resource::<RegionRuntimeConfig>()
        .map(|c| c.clone())
        .unwrap_or_default();

    if let Some(hub) = world.get_resource::<RegionHub<RegionId>>() {
        hub.recover_expired_migrations_concurrent(&world, config.migration_recovery_timeout);
    }

    // Collect every region that currently holds live ownership or queued work.
    let mut busy_regions: HashSet<RegionId> = HashSet::new();
    for entity in world.entities_with_component::<EntityRegion<RegionId>>() {
        if let Some(er) = world.get_component::<EntityRegion<RegionId>>(&entity) {
            busy_regions.insert(er.0);
        }
    }
    for entity in world.entities_with_component::<Migrating<RegionId>>() {
        if let Some(m) = world.get_component::<Migrating<RegionId>>(&entity) {
            busy_regions.insert(m.0);
        }
    }
    if let Some(updates) = world.get_resource::<RegionBlockUpdates>() {
        for r in updates.pending_regions() {
            busy_regions.insert(r);
        }
    }
    if let (Some(drops), Some(map)) = (
        world.get_resource::<crate::item::ItemDropStore>(),
        world.get_resource::<GameWorldMap>(),
    ) {
        for key in drops.active_region_keys() {
            if let Some(gw) = map.find_by_world(&key.world_id) {
                busy_regions.insert(RegionId::new(gw, key.region_x, key.region_z));
            }
        }
    }

    for &r in &busy_regions {
        ensure_region_active(&world, r);
    }

    let Some(hub) = world.get_resource::<RegionHub<RegionId>>() else {
        return;
    };
    let active_regions = hub.active_region_ids();
    let queues = world.get_resource::<RegionBlockQueues>();
    let activity = world.get_resource::<RegionActivity>();
    let scheduler = world.get_resource::<BoundedRegionScheduler<RegionId>>();

    for region in active_regions {
        let has_inbound = hub
            .slot(&region)
            .is_some_and(|slot| slot.inbound_len() > 0);
        let has_queued_blocks = queues
            .as_deref()
            .is_some_and(|q| q.has_pending(&region));
        let is_busy = busy_regions.contains(&region) || has_inbound || has_queued_blocks;

        if is_busy {
            if let Some(act) = activity.as_deref() {
                act.touch(region);
            }
            continue;
        }

        let idle_ticks = activity
            .as_deref()
            .map(|act| act.record_idle(region))
            .unwrap_or(config.idle_reap_ticks);
        if idle_ticks < config.idle_reap_ticks {
            continue;
        }

        if let Some(sched) = scheduler.as_deref() {
            sched.unschedule_region(&region);
        }
        if let Some(removed_slot) = hub.remove_slot(&region) {
            // Drain any last-nanosecond inbound arrivals and restore them back to their source region.
            for req in removed_slot.drain_inbound() {
                if world
                    .get_component::<Migrating<RegionId>>(&req.entity)
                    .is_some_and(|m| m.0 == req.from)
                {
                    world.remove_component::<Migrating<RegionId>>(&req.entity);
                    ensure_region_active(&world, req.from);
                    world.add_component(&req.entity, EntityRegion::<RegionId>(req.from));
                }
            }
        }
        if let Some(q) = queues.as_deref() {
            q.remove_if_empty(&region);
        }
        if let Some(u) = world.get_resource::<RegionBlockUpdates>() {
            u.remove_if_empty(&region);
        }
        if let Some(act) = activity.as_deref() {
            act.remove(&region);
        }
    }
}

/// 保持兼容：旧 [`BlockTickClock`] 存在时可用于初始化分片时钟种子。
#[inline]
#[allow(dead_code)]
pub(crate) fn seed_tick_from_world(world: &World) -> u64 {
    world
        .get_resource::<BlockTickClock>()
        .map(|c| c.tick)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_entity::{ensure_block_entity, BlockEntityKind};
    use crate::item::ItemDropStore;
    use crate::world::{GameWorldEntry, GameWorldId, GameWorldMap};
    use sc_block::block_json::BlockJsonRegistry;
    use sc_block::registry::BlockStateRegistry;
    use sc_block::state::BlockComponentFlags;
    use sc_block::write::{
        update_flags, BlockChange, BlockChangeCause, BlockChangeQueue, BlockChangeResult,
        BlockChanged,
    };
    use sc_ecs::app::App;
    use sc_entity::motion::{PhysicsBody, Position, Rotation, Transform, Velocity};
    use sc_entity::MinecraftEntityId;
    use sc_item::{ItemDefinition, ItemRegistry, ItemStack, PlayerInventory};
    use sc_packloader::definitions::attribute::{EntityAttribute, EntityAttributes};
    use sc_packloader::item::ItemComponentTable;
    use sc_utils::components::DisplayName;
    use sc_utils::game::structs::position::MinecraftPosition;
    use sc_utils::schedule::SCSchedulePlugin;
    use sc_utils::world::client_data::MinecraftClientData;
    use sc_utils::world::data::MinecraftWorldData;
    use sc_utils::world::r#type::WorldType;
    use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
    use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
    use sc_world::world::MinecraftWorld;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    fn test_world_with_overworld() -> (World, GameWorldId, MinecraftWorldId) {
        let app = App::new();
        app.add_plugins((SCSchedulePlugin, crate::SCGamePlugin));
        let world = app.world().clone();

        let mut manager = MinecraftWorldManager::new();
        let mut data = MinecraftWorldData::default();
        data.world_type = Some(WorldType::Overworld);
        let provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
        let mc_world = MinecraftWorld::new(
            MinecraftWorldId::random(),
            "region-test".to_string(),
            PathBuf::new(),
            data,
            provider,
        );
        let mc_id = manager.push_world(WorldType::Overworld, mc_world);
        let entry = GameWorldEntry::from_world(manager.get_world(&mc_id).unwrap());

        let gw = GameWorldId(0);
        world.insert_resource(manager);
        if let Some(mut map) = world.get_resource_mut::<GameWorldMap>() {
            map.insert(gw, entry);
        }

        // Minimal registries required by region ticks.
        world.insert_resource(BlockStateRegistry::new());
        world.insert_resource(BlockJsonRegistry::default());
        world.insert_resource(BlockComponentFlags::default());
        world.insert_resource(ItemComponentTable::default());
        world.insert_resource(BlockChangeQueue::default());
        world.insert_resource(BlockTickClock::default());
        world.insert_resource(sc_block::update::BlockUpdateQueue::default());
        world.insert_resource(sc_block::update::BlockUpdateStats::default());
        world.insert_resource(sc_ecs::event::Events::<BlockChanged>::new());
        world.insert_resource(sc_ecs::event::Events::<BlockChangeResult>::new());

        if let Some(mut reg) = world.get_resource_mut::<ItemRegistry>() {
            let items = ItemRegistry::new();
            let _ = items.register(ItemDefinition::new(1, "minecraft:stone"));
            *reg = items;
        }

        // Keep shutdown clean without leaking worker threads after test exits.
        if let Some(mut sched) = world.get_resource_mut::<BoundedRegionScheduler<RegionId>>() {
            sched.shutdown();
        }
        (world, gw, mc_id)
    }

    fn health_hunger_attrs() -> EntityAttributes {
        let mut map = HashMap::new();
        map.insert(
            EntityAttributes::MAX_HEALTH.to_string(),
            EntityAttribute {
                min_value: 0.0,
                max_value: 20.0,
                default_min_value: 0.0,
                default_max_value: 20.0,
                default_value: 20.0,
                current_value: 20.0,
                should_send: true,
            },
        );
        map.insert(
            EntityAttributes::MAX_HUNGER.to_string(),
            EntityAttribute {
                min_value: 0.0,
                max_value: 20.0,
                default_min_value: 0.0,
                default_max_value: 20.0,
                default_value: 20.0,
                current_value: 20.0,
                should_send: true,
            },
        );
        map.insert(
            EntityAttributes::SATURATION.to_string(),
            EntityAttribute {
                min_value: 0.0,
                max_value: 20.0,
                default_min_value: 0.0,
                default_max_value: 20.0,
                default_value: 5.0,
                current_value: 5.0,
                should_send: true,
            },
        );
        map.insert(
            EntityAttributes::EXHAUSTION.to_string(),
            EntityAttribute {
                min_value: 0.0,
                max_value: 40.0,
                default_min_value: 0.0,
                default_max_value: 40.0,
                default_value: 0.0,
                current_value: 3.5,
                should_send: true,
            },
        );
        EntityAttributes::from_map(map)
    }

    #[test]
    fn sc_game_plugin_does_not_serially_block_update_or_healthy_regions_on_slow_region() {
        let app = App::new();
        app.add_plugins((SCSchedulePlugin, crate::SCGamePlugin));
        let world = app.world().clone();

        // Replace default scheduler with one simulating Region A stalled behind a barrier while Region B runs real ticks.
        if let Some(mut sched) = world.get_resource_mut::<BoundedRegionScheduler<RegionId>>() {
            sched.shutdown();
        }
        let release_a = Arc::new(AtomicBool::new(false));
        let release_a_worker = release_a.clone();
        let region_a = RegionId::new(GameWorldId(0), 0, 0);
        let region_b = RegionId::new(GameWorldId(0), 5, 5);

        let sched = BoundedRegionScheduler::new(&world, 2, move |w, region| {
            if region == region_a {
                while !release_a_worker.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            region_game_tick(w, region);
        });
        world.insert_resource(sched);

        let hub = world.get_resource::<RegionHub<RegionId>>().unwrap();
        hub.spawn_region_if_absent(region_a);
        hub.spawn_region_if_absent(region_b);
        drop(hub);

        let scheduler = world
            .get_resource::<BoundedRegionScheduler<RegionId>>()
            .unwrap();
        scheduler.schedule_region(region_a, Duration::from_millis(10));
        scheduler.schedule_region(region_b, Duration::from_millis(10));
        drop(scheduler);

        // Even while Region A is blocked on a worker, App::update() returns rapidly AND Region B ticks forward.
        let t0 = Instant::now();
        for _ in 0..3 {
            app.update();
        }
        let update_elapsed = t0.elapsed();
        assert!(
            update_elapsed < Duration::from_millis(250),
            "App::update() must not block on stalled region (elapsed={update_elapsed:?})"
        );

        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            let b_ticks = world
                .get_resource::<RegionHub<RegionId>>()
                .unwrap()
                .get_tick(&region_b)
                .unwrap_or(0);
            if b_ticks >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let hub = world.get_resource::<RegionHub<RegionId>>().unwrap();
        assert!(
            hub.get_tick(&region_b).unwrap_or(0) >= 3,
            "healthy region B must make independent progress while region A stalls"
        );
        assert_eq!(hub.get_tick(&region_a), Some(0));
        drop(hub);

        release_a.store(true, Ordering::Release);
        if let Some(mut s) = world.get_resource_mut::<BoundedRegionScheduler<RegionId>>() {
            s.shutdown();
        }
    }

    #[test]
    fn production_entities_and_drops_sink_by_region_with_zero_double_tick() {
        let (world, gw, mc_id) = test_world_with_overworld();
        let r0 = RegionId::new(gw, 0, 0); // blocks x in [0, 128)
        let r1 = RegionId::new(gw, 1, 0); // blocks x in [128, 256)

        // Ensure chunks cached for both regions so block entities / physics can probe safely.
        {
            let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
            let mc = manager.get_world(&mc_id).unwrap();
            mc.chunk_provider
                .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
                .unwrap();
            mc.chunk_provider
                .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(8, 0)), -64, 319)
                .unwrap();
        }

        // Two falling mobs: one in r0 (x=8), one in r1 (x=136).
        let mob0 = world.spawn((
            DisplayName("mob0".to_string()),
            MinecraftEntityId(101),
            mc_id.clone(),
            Transform::new(Position::new(8.5, 80.0, 8.5), Rotation::default()),
            PhysicsBody::player(),
        ));
        let mob1 = world.spawn((
            DisplayName("mob1".to_string()),
            MinecraftEntityId(102),
            mc_id.clone(),
            Transform::new(Position::new(136.5, 80.0, 8.5), Rotation::default()),
            PhysicsBody::player(),
        ));

        // Player in r0 with Client + PlayerInventory so hunger/oxygen paths also sync cleanly.
        let p0 = world.spawn((DisplayName("p0".to_string()), mc_id.clone()));
        let mut client_data = MinecraftClientData::default();
        client_data.position = MinecraftPosition::new(10.0, 70.0, 10.0);
        world.add_component(&p0, MinecraftClient::new(p0, world.clone(), client_data));
        world.add_component(&p0, MinecraftEntityId(103));
        world.add_component(&p0, Transform::new(Position::new(10.0, 70.0, 10.0), Rotation::default()));
        world.add_component(&p0, PlayerInventory::new(36));
        world.add_component(&p0, health_hunger_attrs());

        // Sign block entity in r1 via production ensure_block_entity.
        let be1 = ensure_block_entity(&world, mc_id.clone(), (136, 70, 8), BlockEntityKind::Sign)
            .expect("block entity created");
        assert_eq!(
            world.get_component::<EntityRegion<RegionId>>(&be1).unwrap().0,
            r1
        );

        // Run region_ownership_sync directly (mirrors SCMovementInput).
        let mut sync_sys =
            sc_ecs::system::IntoSystem::into_system(crate::plugin::region_owner::region_ownership_sync);
        sc_ecs::system::System::run(&mut sync_sys, &world);

        assert_eq!(
            world.get_component::<EntityRegion<RegionId>>(&mob0).unwrap().0,
            r0
        );
        assert_eq!(
            world.get_component::<EntityRegion<RegionId>>(&mob1).unwrap().0,
            r1
        );
        assert_eq!(
            world.get_component::<EntityRegion<RegionId>>(&p0).unwrap().0,
            r0
        );

        // Spawn one item drop per region.
        let item_reg = world.get_resource::<ItemRegistry>().unwrap();
        let drops = world.get_resource::<ItemDropStore>().unwrap();
        let mut outbox = NetworkOutbox::default();
        let mut pub_ = IntentPublisher::new(&mut outbox);
        assert!(drops.spawn_checked_concurrent(
            mc_id.clone(),
            ItemStack::new(1, 1),
            Position::new(8.5, 80.0, 8.5),
            Velocity::default(),
            &item_reg,
            &mut pub_,
        ));
        assert!(drops.spawn_checked_concurrent(
            mc_id.clone(),
            ItemStack::new(1, 1),
            Position::new(136.5, 80.0, 8.5),
            Velocity::default(),
            &item_reg,
            &mut pub_,
        ));
        drop(drops);
        drop(item_reg);

        let mob0_y_before = world.get_component::<Transform>(&mob0).unwrap().read().position.y;
        let mob1_y_before = world.get_component::<Transform>(&mob1).unwrap().read().position.y;

        // Tick ONLY r0 once -> mob0 falls & drop0 moves, while mob1 & drop1 remain untouched.
        region_game_tick(&world, r0);

        let mob0_y_after = world.get_component::<Transform>(&mob0).unwrap().read().position.y;
        let mob1_y_after = world.get_component::<Transform>(&mob1).unwrap().read().position.y;
        assert!(mob0_y_after < mob0_y_before, "mob0 in r0 must tick gravity");
        assert_eq!(mob1_y_after, mob1_y_before, "mob1 in r1 must NOT tick during r0 tick");

        let drops = world.get_resource::<ItemDropStore>().unwrap();
        let r0_drop_y = drops
            .active_drops_in(&mc_id)
            .into_iter()
            .find(|(pos, _)| pos.x < 128.0)
            .unwrap()
            .0
            .y;
        let r1_drop_y = drops
            .active_drops_in(&mc_id)
            .into_iter()
            .find(|(pos, _)| pos.x >= 128.0)
            .unwrap()
            .0
            .y;
        assert!(r0_drop_y < 80.0, "r0 drop must fall on r0 tick");
        assert_eq!(r1_drop_y, 80.0, "r1 drop must stay untouched during r0 tick");
        drop(drops);

        // Tick ONLY r1 once -> mob1 falls once, mob0 does NOT move again.
        let mob0_y_mid = mob0_y_after;
        region_game_tick(&world, r1);
        assert_eq!(
            world.get_component::<Transform>(&mob0).unwrap().read().position.y,
            mob0_y_mid,
            "r0 entity must never double-tick during r1 tick"
        );
        assert!(
            world.get_component::<Transform>(&mob1).unwrap().read().position.y < mob1_y_before,
            "mob1 in r1 must fall on r1 tick"
        );
    }

    #[test]
    fn cross_region_migration_fences_hands_off_cleanly_and_rolls_back_on_saturated_target() {
        let (world, gw, mc_id) = test_world_with_overworld();
        let r0 = RegionId::new(gw, 0, 0);
        let r1 = RegionId::new(gw, 1, 0);

        ensure_region_active(&world, r0);
        ensure_region_active(&world, r1);
        if let Some(mut sched) = world.get_resource_mut::<BoundedRegionScheduler<RegionId>>() {
            sched.shutdown();
        }

        // Saturate r1's inbound mailbox first and assert fail-closed rollback keeps EntityRegion(r0).
        {
            let hub = world.get_resource::<RegionHub<RegionId>>().unwrap();
            let slot_r1 = hub.slot(&r1).unwrap();
            for i in 0..sc_ecs::region::MAX_REGION_INBOUND_MAILBOX {
                let dummy = world.spawn(DisplayName(format!("dummy-{i}")));
                assert!(slot_r1.try_push_inbound(sc_ecs::region::MigrationRequest {
                    entity: dummy,
                    from: r0,
                    to: r1,
                }));
            }
        }

        let traveler = world.spawn((
            DisplayName("traveler".to_string()),
            MinecraftEntityId(200),
            mc_id.clone(),
            // Moved across the x=128 border into r1 while still owned by r0.
            Transform::new(Position::new(129.0, 64.0, 8.0), Rotation::default()),
            EntityRegion(r0),
        ));

        region_game_tick(&world, r0);
        assert_eq!(
            world.get_component::<EntityRegion<RegionId>>(&traveler).map(|er| er.0),
            Some(r0),
            "saturated target mailbox must roll back to EntityRegion(r0)"
        );
        assert!(world.get_component::<Migrating<RegionId>>(&traveler).is_none());

        // Drain r1's inbound mailbox and retry r0 tick -> traveler enters Migrating(r0), then r1 accepts.
        {
            let hub = world.get_resource::<RegionHub<RegionId>>().unwrap();
            let _ = hub.slot(&r1).unwrap().drain_inbound();
        }

        region_game_tick(&world, r0);
        assert!(world.get_component::<EntityRegion<RegionId>>(&traveler).is_none());
        assert_eq!(
            world.get_component::<Migrating<RegionId>>(&traveler).map(|m| m.0),
            Some(r0)
        );

        region_game_tick(&world, r1);
        assert!(world.get_component::<Migrating<RegionId>>(&traveler).is_none());
        assert_eq!(
            world.get_component::<EntityRegion<RegionId>>(&traveler).map(|er| er.0),
            Some(r1)
        );
    }

    #[test]
    fn cross_region_block_edits_deliver_locally_without_global_submitter_lock() {
        let (world, gw, mc_id) = test_world_with_overworld();
        let r0 = RegionId::new(gw, 0, 0);
        let r1 = RegionId::new(gw, 1, 0);
        ensure_region_active(&world, r0);
        ensure_region_active(&world, r1);
        if let Some(mut sched) = world.get_resource_mut::<BoundedRegionScheduler<RegionId>>() {
            sched.shutdown();
        }

        {
            let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
            let mc = manager.get_world(&mc_id).unwrap();
            mc.chunk_provider
                .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
                .unwrap();
            mc.chunk_provider
                .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(8, 0)), -64, 319)
                .unwrap();
        }

        // Deliver one local edit into r0 and one cross-region edit targeting r1.
        let mut q = BlockChangeQueue::default();
        let _ = q.push(BlockChange {
            world_id: mc_id.clone(),
            position: sc_block::position::BlockPosition::new(2, 64, 2),
            layer: 0,
            state: BlockRuntimeId(42),
            cause: BlockChangeCause::Command,
            flags: update_flags::NETWORK,
        });
        let _ = q.push(BlockChange {
            world_id: mc_id.clone(),
            position: sc_block::position::BlockPosition::new(130, 64, 2),
            layer: 0,
            state: BlockRuntimeId(77),
            cause: BlockChangeCause::Command,
            flags: update_flags::NETWORK,
        });

        let mut outbox = NetworkOutbox::default();
        commit_region_block_changes(&world, r0, q, &mut outbox);

        let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc = manager.get_world(&mc_id).unwrap();
        let col0 = mc
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)))
            .unwrap();
        let col1 = mc
            .chunk_provider
            .cached_chunk(ChunkKey::new(0, ChunkPosition::new(8, 0)))
            .unwrap();

        assert_eq!(col0.read().block_at(2, 64, 2), Some(BlockRuntimeId(42)));
        assert_ne!(
            col1.read().block_at(2, 64, 2),
            Some(BlockRuntimeId(77)),
            "cross-region edit must route via r1 mailbox, not direct mutation by r0"
        );
        drop(manager);

        region_game_tick(&world, r1);
        assert_eq!(col1.read().block_at(2, 64, 2), Some(BlockRuntimeId(77)));
        assert!(world
            .get_resource::<BlockChangeQueue>()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn region_reconcile_tick_reaps_idle_empty_regions() {
        let (world, gw, _mc_id) = test_world_with_overworld();
        if let Some(mut cfg) = world.get_resource_mut::<RegionRuntimeConfig>() {
            cfg.idle_reap_ticks = 2;
        }
        let idle = RegionId::new(gw, 9, 9);
        ensure_region_active(&world, idle);
        assert!(world
            .get_resource::<RegionHub<RegionId>>()
            .unwrap()
            .is_running(&idle));

        region_reconcile_tick(world.clone());
        assert!(world
            .get_resource::<RegionHub<RegionId>>()
            .unwrap()
            .is_running(&idle));

        region_reconcile_tick(world.clone());
        assert!(!world
            .get_resource::<RegionHub<RegionId>>()
            .unwrap()
            .is_running(&idle));
    }

    #[test]
    fn two_regions_execute_in_parallel_and_route_block_updates_to_independent_shards() {
        let (world, gw, mc_id) = test_world_with_overworld();
        let r0 = RegionId::new(gw, 0, 0);
        let r1 = RegionId::new(gw, 1, 0);

        {
            let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
            let mc = manager.get_world(&mc_id).unwrap();
            mc.chunk_provider
                .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
                .unwrap();
            mc.chunk_provider
                .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(8, 0)), -64, 319)
                .unwrap();
        }

        // Route updates directly into RegionBlockUpdates for r0 and r1; global BlockUpdateQueue must remain untouched.
        let pos0 = sc_block::position::BlockPosition::new(1, 64, 1);
        let pos1 = sc_block::position::BlockPosition::new(129, 64, 1);
        let updates = world.get_resource::<RegionBlockUpdates>().unwrap();
        updates.schedule_delay(
            r0,
            0,
            mc_id.clone(),
            pos0,
            0,
            1,
            BlockUpdateKind::Scheduled,
            0,
        );
        updates.schedule_delay(
            r1,
            0,
            mc_id.clone(),
            pos1,
            0,
            1,
            BlockUpdateKind::Scheduled,
            0,
        );
        assert!(updates.has_pending(&r0));
        assert!(updates.has_pending(&r1));
        assert_eq!(updates.total_pending(), 2);
        drop(updates);
        assert!(world
            .get_resource::<BlockUpdateQueue>()
            .unwrap()
            .is_empty());

        // Spawn one falling entity per region and run BOTH regions concurrently through a 2-worker scheduler.
        let e0 = world.spawn((
            DisplayName("par0".to_string()),
            MinecraftEntityId(301),
            mc_id.clone(),
            Transform::new(Position::new(4.5, 90.0, 4.5), Rotation::default()),
            PhysicsBody::player(),
            EntityRegion(r0),
        ));
        let e1 = world.spawn((
            DisplayName("par1".to_string()),
            MinecraftEntityId(302),
            mc_id,
            Transform::new(Position::new(132.5, 90.0, 4.5), Rotation::default()),
            PhysicsBody::player(),
            EntityRegion(r1),
        ));

        // Prove true parallel overlap: both r0 and r1 must reach the shared barrier concurrently
        // on distinct worker threads inside a 2-worker BoundedRegionScheduler!
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let barrier_w = barrier.clone();
        let entered_w = entered.clone();
        let sched = BoundedRegionScheduler::new(&world, 2, move |w, region| {
            let hub = w.get_resource::<RegionHub<RegionId>>().unwrap();
            let first = hub.get_tick(&region).unwrap_or(0) == 0;
            drop(hub);
            if first {
                entered_w.fetch_add(1, Ordering::AcqRel);
                barrier_w.wait();
            }
            region_game_tick(w, region);
        });
        world.insert_resource(sched);

        ensure_region_active(&world, r0);
        ensure_region_active(&world, r1);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let hub = world.get_resource::<RegionHub<RegionId>>().unwrap();
            let t0 = hub.get_tick(&r0).unwrap_or(0);
            let t1 = hub.get_tick(&r1).unwrap_or(0);
            drop(hub);
            if t0 >= 1 && t1 >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(entered.load(Ordering::Acquire) >= 2);
        let hub = world.get_resource::<RegionHub<RegionId>>().unwrap();
        assert!(hub.get_tick(&r0).unwrap_or(0) >= 1);
        assert!(hub.get_tick(&r1).unwrap_or(0) >= 1);
        drop(hub);

        // Scheduled updates popped by each region's own tick.
        let updates = world.get_resource::<RegionBlockUpdates>().unwrap();
        assert!(!updates.has_pending(&r0));
        assert!(!updates.has_pending(&r1));
        drop(updates);

        assert!(world.get_component::<Transform>(&e0).unwrap().read().position.y < 90.0);
        assert!(world.get_component::<Transform>(&e1).unwrap().read().position.y < 90.0);

        if let Some(mut sched) = world.get_resource_mut::<BoundedRegionScheduler<RegionId>>() {
            sched.shutdown();
        }
    }
}
