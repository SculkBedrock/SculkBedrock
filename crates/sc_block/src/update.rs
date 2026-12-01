//! 方块更新调度队列与时钟（非递归、按 tick 分片、有界去重）。
//!
//! Block update scheduling queue and clock (non-recursive, tick-sliced,
//! bounded with deduplication).
//!
//! 邻接衍生变更与延迟调度不直接在单个 tick 内递归级联，而是通过
//! [`BlockUpdateQueue`] 显式推进 `due_tick >= current_tick + 1`，由每帧上限
//! `MAX_PER_TICK` 与全局/单世界容量上限保护吞吐与内存。

use crate::position::BlockPosition;
use sc_ecs::resource::Resource;
use sc_world::manager::MinecraftWorldId;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

/// 6 邻接标准三维偏移（下、上、北、南、西、东）。
///
/// Canonical 6-neighbor 3D offsets (`-Y`, `+Y`, `-Z`, `+Z`, `-X`, `+X`).
pub const NEIGHBOR_OFFSETS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];

/// 方块更新触发类型。
///
/// Trigger classification for one queued block update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlockUpdateKind {
    /// 方块自身的定时或节拍调度（来自 `sc:block_tick` 或流体步进）。
    ///
    /// Self-scheduled timed update (`sc:block_tick` or fluid step).
    Scheduled,
    /// 由相邻格变更派生的邻接通知（至少滞后 1 tick）。
    ///
    /// Neighbor notification derived from a nearby change (at least 1 tick later).
    Neighbor,
}

/// 一条待执行的方块更新计划。
///
/// One scheduled block update item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockUpdate {
    /// 所属世界。
    pub world_id: MinecraftWorldId,
    /// 目标方块坐标。
    pub position: BlockPosition,
    /// 目标层（`0` 主方块层，或 `1` 含水层）。
    pub layer: u8,
    /// 计划执行 tick（相对 [`BlockTickClock`]）。
    pub due_tick: u64,
    /// 触发种类。
    pub kind: BlockUpdateKind,
    /// 同 tick 优先级（数值越小越先执行）。
    pub priority: i8,
}

/// 更新队列的入队结论（明确区分被合并、超界拒绝或饱和丢弃）。
///
/// Outcome of attempting to enqueue a [`BlockUpdate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// 新增一条待执行计划。
    Scheduled,
    /// 同键已有更晚计划，已提前其到期 tick/优先级。
    CoalescedEarlier,
    /// 同键已有更早或同刻计划，忽略本次重复。
    IgnoredLater,
    /// 超出全局条目上限 `MAX_ENTRIES` 被拒绝。
    RejectedGlobalCap,
    /// 超出单世界条目上限 `MAX_PER_WORLD` 被拒绝。
    RejectedWorldCap,
    /// 延迟超出 `MAX_HORIZON` 被拒绝。
    RejectedHorizon,
}

impl EnqueueOutcome {
    /// 是否接受了调度（包含新入队与提前合并）。
    #[inline]
    pub fn accepted(self) -> bool {
        matches!(self, Self::Scheduled | Self::CoalescedEarlier)
    }
}

/// 方块更新全局逻辑时钟（每调用一次 `block_tick` 系统前进 1 tick）。
///
/// Global logical clock advancing 1 tick per `block_tick` step.
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct BlockTickClock {
    /// 当前逻辑 tick 计数。
    pub tick: u64,
}

impl BlockTickClock {
    /// 推进一个逻辑 tick 并返回推进后的 tick。
    #[inline]
    pub fn advance(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }
}

/// 方块更新运行期可观测计数器。
///
/// Runtime counters for monitoring block update pressure and rejections.
#[derive(Resource, Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockUpdateStats {
    /// 实际派发执行的有效更新次数。
    pub executed: u64,
    /// 同 `(world, pos, layer, kind)` 提前合并次数。
    pub coalesced: u64,
    /// 因已有更早计划而忽略的次数。
    pub ignored_later: u64,
    /// 因全局队列满而拒绝的次数。
    pub dropped_global_cap: u64,
    /// 因单世界队列满而拒绝的次数。
    pub dropped_world_cap: u64,
    /// 因延迟超出最大 horizon 而拒绝的次数。
    pub rejected_horizon: u64,
    /// 因单 tick 预算打满而留到下一 tick 继续执行的次数字段。
    pub deferred_budget: u64,
    /// 因方块变更前期望失配或区块未缓存而丢弃/跳过的执行次数。
    pub skipped_stale_or_unloaded: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct UpdateKey {
    world_id: MinecraftWorldId,
    position: BlockPosition,
    layer: u8,
    kind: BlockUpdateKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScheduledSlot {
    due_tick: u64,
    priority: i8,
    seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeapEntry {
    due_tick: u64,
    priority: i8,
    seq: u64,
    key: UpdateKey,
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse order in std::BinaryHeap (min-heap on due_tick, priority, seq).
        other
            .due_tick
            .cmp(&self.due_tick)
            .then_with(|| other.priority.cmp(&self.priority))
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 有界去重方块更新优先队列（资源）。
///
/// Bounded, deduplicated priority queue for scheduled and neighbor block updates.
#[derive(Resource, Default)]
pub struct BlockUpdateQueue {
    heap: BinaryHeap<HeapEntry>,
    active: HashMap<UpdateKey, ScheduledSlot>,
    per_world: HashMap<MinecraftWorldId, usize>,
    next_seq: u64,
}

impl BlockUpdateQueue {
    /// 全局最大排队更新数。
    pub const MAX_ENTRIES: usize = 16_384;
    /// 单世界最大排队更新数（避免单一维度水塔饥饿其他世界）。
    pub const MAX_PER_WORLD: usize = 8_192;
    /// 单 tick 最多出队执行数量。
    pub const MAX_PER_TICK: usize = 2_048;
    /// 最大允许提前调度跨度（ticks，约 1 小时）。
    pub const MAX_HORIZON: u64 = 72_000;

    /// 当前活跃（未过期、未合并）计划数。
    #[inline]
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// 队列是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// 指定世界的当前排队数。
    #[inline]
    pub fn world_len(&self, world_id: &MinecraftWorldId) -> usize {
        self.per_world.get(world_id).copied().unwrap_or(0)
    }

    /// 按延迟（`>= 1` tick）入队更新计划，并带去重及容量防护。
    pub fn enqueue_delay(
        &mut self,
        world_id: MinecraftWorldId,
        position: BlockPosition,
        layer: u8,
        delay_ticks: u64,
        kind: BlockUpdateKind,
        priority: i8,
        current_tick: u64,
        stats: &mut BlockUpdateStats,
    ) -> EnqueueOutcome {
        let clamped_delay = delay_ticks.max(1);
        let due_tick = current_tick.saturating_add(clamped_delay);
        self.enqueue(
            BlockUpdate {
                world_id,
                position,
                layer,
                due_tick,
                kind,
                priority,
            },
            current_tick,
            stats,
        )
    }

    /// 入队更新计划。同 `(world_id, position, layer, kind)` 仅保留最早到期者。
    pub fn enqueue(
        &mut self,
        update: BlockUpdate,
        current_tick: u64,
        stats: &mut BlockUpdateStats,
    ) -> EnqueueOutcome {
        if update.due_tick > current_tick.saturating_add(Self::MAX_HORIZON) {
            stats.rejected_horizon = stats.rejected_horizon.saturating_add(1);
            return EnqueueOutcome::RejectedHorizon;
        }

        let key = UpdateKey {
            world_id: update.world_id,
            position: update.position,
            layer: update.layer,
            kind: update.kind,
        };

        if let Some(existing) = self.active.get_mut(&key) {
            if (update.due_tick, update.priority) < (existing.due_tick, existing.priority) {
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1);
                existing.due_tick = update.due_tick;
                existing.priority = update.priority;
                existing.seq = seq;
                self.heap.push(HeapEntry {
                    due_tick: update.due_tick,
                    priority: update.priority,
                    seq,
                    key,
                });
                self.maybe_compact_heap();
                stats.coalesced = stats.coalesced.saturating_add(1);
                return EnqueueOutcome::CoalescedEarlier;
            }
            stats.ignored_later = stats.ignored_later.saturating_add(1);
            return EnqueueOutcome::IgnoredLater;
        }

        if self.active.len() >= Self::MAX_ENTRIES {
            stats.dropped_global_cap = stats.dropped_global_cap.saturating_add(1);
            return EnqueueOutcome::RejectedGlobalCap;
        }
        let world_count = self.per_world.get(&key.world_id).copied().unwrap_or(0);
        if world_count >= Self::MAX_PER_WORLD {
            stats.dropped_world_cap = stats.dropped_world_cap.saturating_add(1);
            return EnqueueOutcome::RejectedWorldCap;
        }

        let seq = self.alloc_seq();
        self.per_world.insert(key.world_id.clone(), world_count + 1);
        self.active.insert(
            key.clone(),
            ScheduledSlot {
                due_tick: update.due_tick,
                priority: update.priority,
                seq,
            },
        );
        self.heap.push(HeapEntry {
            due_tick: update.due_tick,
            priority: update.priority,
            seq,
            key,
        });
        self.maybe_compact_heap();
        EnqueueOutcome::Scheduled
    }

    /// 弹出所有 `due_tick <= current_tick` 的到期计划，最多返回 `max_items` 条。
    ///
    /// Pops due updates (`due_tick <= current_tick`), capped at `max_items`.
    pub fn pop_due(
        &mut self,
        current_tick: u64,
        max_items: usize,
        stats: &mut BlockUpdateStats,
    ) -> Vec<BlockUpdate> {
        let cap = max_items.min(Self::MAX_PER_TICK);
        let mut out = Vec::with_capacity(cap.min(256));

        while out.len() < cap {
            let Some(top) = self.heap.peek() else {
                break;
            };
            if top.due_tick > current_tick {
                break;
            }
            let entry = self.heap.pop().expect("peeked above");
            let Some(slot) = self.active.get(&entry.key) else {
                // World cleared or stale removed.
                continue;
            };
            if slot.seq != entry.seq {
                // Superseded by an earlier coalesced schedule.
                continue;
            }
            let key = entry.key;
            self.active.remove(&key);
            if let Some(count) = self.per_world.get_mut(&key.world_id) {
                if *count <= 1 {
                    self.per_world.remove(&key.world_id);
                } else {
                    *count -= 1;
                }
            }
            out.push(BlockUpdate {
                world_id: key.world_id,
                position: key.position,
                layer: key.layer,
                due_tick: entry.due_tick,
                kind: key.kind,
                priority: entry.priority,
            });
        }

        // Discard leading stale entries so `deferred_budget` accurately counts live due items.
        while let Some(top) = self.heap.peek() {
            if top.due_tick > current_tick {
                break;
            }
            let is_live = self
                .active
                .get(&top.key)
                .is_some_and(|slot| slot.seq == top.seq);
            if is_live {
                stats.deferred_budget = stats.deferred_budget.saturating_add(1);
                break;
            }
            self.heap.pop();
        }

        stats.executed = stats.executed.saturating_add(out.len() as u64);
        out
    }

    /// 清理某个卸载世界的全部挂起计划。
    pub fn clear_world(&mut self, world_id: &MinecraftWorldId) {
        self.active.retain(|key, _| &key.world_id != world_id);
        self.per_world.remove(world_id);
        self.rebuild_heap();
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    fn maybe_compact_heap(&mut self) {
        if self.heap.len() > self.active.len().saturating_mul(2).max(256) {
            self.rebuild_heap();
        }
    }

    fn rebuild_heap(&mut self) {
        self.heap.clear();
        for (key, slot) in &self.active {
            self.heap.push(HeapEntry {
                due_tick: slot.due_tick,
                priority: slot.priority,
                seq: slot.seq,
                key: key.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_keeps_earlier_due_tick_and_pops_in_order() {
        let world = MinecraftWorldId::random();
        let pos = BlockPosition::new(10, 64, -5);
        let mut queue = BlockUpdateQueue::default();
        let mut stats = BlockUpdateStats::default();

        assert_eq!(
            queue.enqueue_delay(
                world.clone(),
                pos,
                0,
                10,
                BlockUpdateKind::Scheduled,
                0,
                100,
                &mut stats,
            ),
            EnqueueOutcome::Scheduled
        );
        // Later schedule ignored.
        assert_eq!(
            queue.enqueue_delay(
                world.clone(),
                pos,
                0,
                15,
                BlockUpdateKind::Scheduled,
                0,
                100,
                &mut stats,
            ),
            EnqueueOutcome::IgnoredLater
        );
        // Earlier schedule coalesced.
        assert_eq!(
            queue.enqueue_delay(
                world.clone(),
                pos,
                0,
                5,
                BlockUpdateKind::Scheduled,
                0,
                100,
                &mut stats,
            ),
            EnqueueOutcome::CoalescedEarlier
        );
        assert_eq!(queue.len(), 1);
        assert!(queue.pop_due(104, 100, &mut stats).is_empty());
        let due = queue.pop_due(105, 100, &mut stats);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].due_tick, 105);
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.world_len(&world), 0);
    }

    #[test]
    fn enforces_per_world_global_and_tick_caps() {
        let world_a = MinecraftWorldId::random();
        let world_b = MinecraftWorldId::random();
        let mut queue = BlockUpdateQueue::default();
        let mut stats = BlockUpdateStats::default();

        for i in 0..BlockUpdateQueue::MAX_PER_WORLD as i32 {
            let outcome = queue.enqueue_delay(
                world_a.clone(),
                BlockPosition::new(i, 64, 0),
                0,
                1,
                BlockUpdateKind::Scheduled,
                0,
                0,
                &mut stats,
            );
            assert_eq!(outcome, EnqueueOutcome::Scheduled);
        }
        assert_eq!(
            queue.enqueue_delay(
                world_a.clone(),
                BlockPosition::new(99_999, 64, 0),
                0,
                1,
                BlockUpdateKind::Scheduled,
                0,
                0,
                &mut stats,
            ),
            EnqueueOutcome::RejectedWorldCap
        );

        // World B still admits independently up to global cap.
        for i in 0..BlockUpdateQueue::MAX_PER_WORLD as i32 {
            let outcome = queue.enqueue_delay(
                world_b.clone(),
                BlockPosition::new(i, 64, 0),
                0,
                1,
                BlockUpdateKind::Scheduled,
                0,
                0,
                &mut stats,
            );
            assert_eq!(outcome, EnqueueOutcome::Scheduled);
        }
        let world_c = MinecraftWorldId::random();
        assert_eq!(
            queue.enqueue_delay(
                world_c,
                BlockPosition::new(0, 64, 0),
                0,
                1,
                BlockUpdateKind::Scheduled,
                0,
                0,
                &mut stats,
            ),
            EnqueueOutcome::RejectedGlobalCap
        );

        // Pop capped at MAX_PER_TICK.
        let batch = queue.pop_due(1, BlockUpdateQueue::MAX_PER_TICK, &mut stats);
        assert_eq!(batch.len(), BlockUpdateQueue::MAX_PER_TICK);
        assert_eq!(stats.deferred_budget, 1);

        queue.clear_world(&world_a);
        assert_eq!(queue.world_len(&world_a), 0);
        assert_eq!(queue.world_len(&world_b), BlockUpdateQueue::MAX_PER_WORLD);
    }

    #[test]
    fn rejects_excessive_horizon() {
        let world = MinecraftWorldId::random();
        let mut queue = BlockUpdateQueue::default();
        let mut stats = BlockUpdateStats::default();
        let outcome = queue.enqueue_delay(
            world,
            BlockPosition::new(0, 64, 0),
            0,
            BlockUpdateQueue::MAX_HORIZON + 1,
            BlockUpdateKind::Scheduled,
            0,
            10,
            &mut stats,
        );
        assert_eq!(outcome, EnqueueOutcome::RejectedHorizon);
        assert_eq!(stats.rejected_horizon, 1);
    }
}
