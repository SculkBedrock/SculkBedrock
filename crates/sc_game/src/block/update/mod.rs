//! 方块更新调度执行器、合法性校验与非阻塞副作用分流。
//!
//! Block update tick scheduler, pack startup validator, and non-recursive step executor.

pub mod fire;
pub mod fluid;
pub mod plant;

use crate::net::{IntentPublisher, NetworkOutbox, PlayParticle, PlaySound};
use fire::{BlockBurned, FireEnv};
use fluid::{
    effective_fluid_at, fluid_step_decision, liquid_props_of, CachedCell, FluidWorldView,
    PlannedEffect,
};
use plant::{plant_of, PlantEnv};
use sc_block::block_json::{BlockJsonRegistry, BlockJsonSnapshot};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::BlockComponentFlags;
use sc_block::update::{
    BlockTickClock, BlockUpdateKind, BlockUpdateQueue, BlockUpdateStats, NEIGHBOR_OFFSETS,
};
use sc_block::write::{update_flags, BlockChangeQueue, BlockChanged};
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::{ChunkColumn, ChunkKey};
use sc_world::world::MinecraftWorld;

/// Read-only view backed by one [`MinecraftWorld`]. Only inspects already-cached chunks.
pub struct CachedMinecraftWorldView<'a> {
    world: &'a MinecraftWorld,
    air: BlockRuntimeId,
}

impl<'a> CachedMinecraftWorldView<'a> {
    pub fn new(world: &'a MinecraftWorld) -> Self {
        Self {
            world,
            air: BlockRuntimeId(sc_world::block_dictionary::air_runtime_id()),
        }
    }
}

impl FluidWorldView for CachedMinecraftWorldView<'_> {
    #[inline]
    fn vertical_bounds(&self) -> (i32, i32) {
        self.world.vertical_bounds()
    }

    #[inline]
    fn dimension(&self) -> i32 {
        self.world.leveldb_dimension_id()
    }

    fn capabilities(&self) -> sc_world::dimension::DimensionCapabilities {
        self.world.capabilities()
    }

    #[inline]
    fn air_runtime_id(&self) -> BlockRuntimeId {
        self.air
    }

    fn cached_cell(&self, pos: BlockPosition) -> Option<CachedCell> {
        let (min_y, max_y) = self.world.vertical_bounds();
        if pos.y < min_y || pos.y > max_y {
            return None;
        }
        let key = ChunkKey::new(self.world.leveldb_dimension_id(), pos.chunk_position());
        let column = self.world.chunk_provider.cached_chunk(key)?;
        let chunk = column.read();
        let layer0 = chunk.block_at_layer(0, pos.local_x(), pos.y, pos.local_z())?;
        let layer1 = chunk
            .block_at_layer(1, pos.local_x(), pos.y, pos.local_z())
            .unwrap_or(self.air);
        Some(CachedCell {
            layer0,
            layer1,
            incarnation: column.incarnation(),
            generation: column.generation(),
        })
    }

    fn read_window(
        &self,
        min: BlockPosition,
        size: [usize; 3],
    ) -> Vec<Option<CachedCell>> {
        let total = size[0] * size[1] * size[2];
        let mut out = vec![None; total];
        let (min_y, max_y) = self.world.vertical_bounds();
        let dim = self.world.leveldb_dimension_id();
        // 窗口至多覆盖 2×2 个区块列：每列只取一次读锁，再填该列覆盖的所有格子。
        let mut columns: Vec<(ChunkPosition, std::sync::Arc<ChunkColumn>)> = Vec::new();
        for ix in 0..size[0] {
            for iz in 0..size[2] {
                let cp = BlockPosition::new(min.x + ix as i32, 0, min.z + iz as i32).chunk_position();
                if columns.iter().any(|(key, _)| *key == cp) {
                    continue;
                }
                if let Some(column) = self
                    .world
                    .chunk_provider
                    .cached_chunk(ChunkKey::new(dim, cp))
                {
                    columns.push((cp, column));
                }
            }
        }
        for (cp, column) in &columns {
            let chunk = column.read();
            let incarnation = column.incarnation();
            let generation = column.generation();
            for ix in 0..size[0] {
                for iy in 0..size[1] {
                    for iz in 0..size[2] {
                        let pos = BlockPosition::new(
                            min.x + ix as i32,
                            min.y + iy as i32,
                            min.z + iz as i32,
                        );
                        if pos.chunk_position() != *cp || pos.y < min_y || pos.y > max_y {
                            continue;
                        }
                        let Some(layer0) =
                            chunk.block_at_layer(0, pos.local_x(), pos.y, pos.local_z())
                        else {
                            continue;
                        };
                        let layer1 = chunk
                            .block_at_layer(1, pos.local_x(), pos.y, pos.local_z())
                            .unwrap_or(self.air);
                        out[(ix * size[1] + iy) * size[2] + iz] = Some(CachedCell {
                            layer0,
                            layer1,
                            incarnation,
                            generation,
                        });
                    }
                }
            }
        }
        out
    }
}

/// Validates fluid (`sc:liquid`) and scheduled-tick (`sc:block_tick`) declarations
/// on a compiled [`BlockJsonSnapshot`] before publishing it at server boot.
pub fn validate_block_updates(snapshot: &BlockJsonSnapshot) -> Result<(), String> {
    for (idx, fluid) in snapshot.fluids.iter().enumerate() {
        let Some(fluid) = fluid.as_ref() else {
            continue;
        };
        let state_desc = snapshot
            .state(idx as u32)
            .and_then(|st| snapshot.block_type(st.type_id))
            .map(|t| t.identifier.as_ref())
            .unwrap_or("<unknown>");
        if fluid.tick_rate == 0 {
            return Err(format!("{state_desc}: sc:liquid.tick_rate 必须 >= 1"));
        }
        if fluid.decay_per_block == 0 || fluid.decay_per_block > 7 {
            return Err(format!(
                "{state_desc}: sc:liquid.decay_per_block ({}) 必须在 1..=7 之间",
                fluid.decay_per_block
            ));
        }
        if let Some(nether) = fluid.nether {
            if nether.tick_rate == Some(0) {
                return Err(format!("{state_desc}: sc:liquid.nether.tick_rate 必须 >= 1"));
            }
            if nether.decay_per_block.is_some_and(|d| d == 0 || d > 7) {
                return Err(format!(
                    "{state_desc}: sc:liquid.nether.decay_per_block 必须在 1..=7 之间"
                ));
            }
        }
        let type_id = snapshot
            .state(idx as u32)
            .map(|s| s.type_id)
            .ok_or_else(|| format!("{state_desc}: 缺少 state 视图"))?;
        let has_depth = snapshot
            .block_type(type_id)
            .is_some_and(|bt| bt.properties.iter().any(|p| p.name == "liquid_depth"));
        if !has_depth {
            return Err(format!(
                "{state_desc}: 声明了 sc:liquid 但缺少整型方块属性 liquid_depth"
            ));
        }

        let mut refs: Vec<(&str, &str)> = Vec::new();
        if let Some(still) = fluid.still_block.as_deref() {
            refs.push(("still_block", still));
        }
        if let Some(flowing) = fluid.flowing_block.as_deref() {
            refs.push(("flowing_block", flowing));
        }
        for (_, tgt) in &fluid.source_merges_with {
            refs.push(("source_merges_with", tgt.as_ref()));
        }
        for (_, tgt) in &fluid.merges_with {
            refs.push(("merges_with", tgt.as_ref()));
        }
        for (_, tgt) in &fluid.falling_merges_with {
            refs.push(("falling_merges_with", tgt.as_ref()));
        }
        for (field, target) in refs {
            if snapshot.type_by_identifier(target).is_none() {
                return Err(format!(
                    "{state_desc}: sc:liquid.{field} 引用了不存在的方块 {target:?}"
                ));
            }
        }
    }

    for (idx, bt) in snapshot.block_ticks.iter().enumerate() {
        let Some(bt) = bt.as_ref() else {
            continue;
        };
        if bt.delay == 0 {
            let ident = snapshot
                .state(idx as u32)
                .and_then(|st| snapshot.block_type(st.type_id))
                .map(|t| t.identifier.as_ref())
                .unwrap_or("<unknown>");
            return Err(format!("{ident}: sc:block_tick.delay 必须 >= 1"));
        }
    }

    // ---- 火焰族（sc:flammable / sc:fire / sc:fire_base）----
    // 赔率是 0..=100 的百分比权重；火焰的延迟必须 >= 1，age 上限 <= 15 且被
    // 方块自带的整型 `age` 属性覆盖（否则执行器无处存 age）。
    for (idx, flam) in snapshot.flammables.iter().enumerate() {
        let Some(flam) = flam.as_ref() else {
            continue;
        };
        let ident = state_ident(snapshot, idx);
        if flam.ignite_odds > 100 {
            return Err(format!(
                "{ident}: sc:flammable.ignite_odds ({}) 必须在 0..=100 之间",
                flam.ignite_odds
            ));
        }
        if flam.burn_odds > 100 {
            return Err(format!(
                "{ident}: sc:flammable.burn_odds ({}) 必须在 0..=100 之间",
                flam.burn_odds
            ));
        }
    }

    for (idx, fire) in snapshot.fires.iter().enumerate() {
        let Some(fire) = fire.as_ref() else {
            continue;
        };
        let ident = state_ident(snapshot, idx);
        if fire.tick_base == 0 {
            return Err(format!("{ident}: sc:fire.tick_delay.base 必须 >= 1"));
        }
        if fire.neighbor_delay == 0 {
            return Err(format!("{ident}: sc:fire.neighbor_delay 必须 >= 1"));
        }
        if fire.age_max > 15 {
            return Err(format!(
                "{ident}: sc:fire.age_max ({}) 必须 <= 15（受方块属性 age 值域限制）",
                fire.age_max
            ));
        }
        if fire.spreads && (fire.catch_horizontal == 0 || fire.catch_vertical == 0) {
            return Err(format!(
                "{ident}: sc:fire.catch_bound 的分母必须 >= 1（horizontal={}, vertical={}）",
                fire.catch_horizontal, fire.catch_vertical
            ));
        }
        // `age` 属性必须存在且值域覆盖 `0..=age_max`，否则 age 推进无处落地。
        let age_domain = snapshot
            .state(idx as u32)
            .and_then(|st| snapshot.block_type(st.type_id))
            .and_then(|bt| bt.properties.iter().find(|p| p.name == "age"))
            .and_then(|p| {
                let mut min = i32::MAX;
                let mut max = i32::MIN;
                for value in &p.values {
                    let v = match value {
                        sc_packloader::block::PropValue::Int(v) => *v,
                        sc_packloader::block::PropValue::Byte(v) => i32::from(*v),
                        sc_packloader::block::PropValue::String(_) => return None,
                    };
                    min = min.min(v);
                    max = max.max(v);
                }
                (min != i32::MAX).then_some((min, max))
            });
        let Some((min, max)) = age_domain else {
            return Err(format!(
                "{ident}: 声明了 sc:fire 但缺少整型属性 age（0..={}）",
                fire.age_max
            ));
        };
        if min > 0 || max < i32::from(fire.age_max) {
            return Err(format!(
                "{ident}: 属性 age 的值域 {min}..={max} 未覆盖 sc:fire.age_max 要求的 0..={}",
                fire.age_max
            ));
        }
    }

    Ok(())
}

/// 取状态对应的方块标识符（错误信息用）。
fn state_ident(snapshot: &BlockJsonSnapshot, idx: usize) -> &str {
    snapshot
        .state(idx as u32)
        .and_then(|st| snapshot.block_type(st.type_id))
        .map(|t| t.identifier.as_ref())
        .unwrap_or("<unknown>")
}

/// Computes the scheduling `(delay, priority)` for a runtime block state in a given dimension.
fn update_delay_for_runtime(
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    runtime_id: BlockRuntimeId,
    fast_lava: bool,
    kind: BlockUpdateKind,
) -> Option<(u64, i8)> {
    let dense = registry.by_runtime_id(runtime_id)?;
    if let Some(fluid) = snapshot.fluid_of(dense.0) {
        let (rate, _) = fluid.effective_flow_params(fast_lava);
        return Some((u64::from(rate.max(1)), 0));
    }
    // 火焰：自身计划刻用 `tick_delay`，邻格通知用更短的 `neighbor_delay`。
    // 两种 kind 的键不同（不会互相去重），所以必须让 Neighbor 走便宜路径。
    if let Some(fire) = snapshot.fires.get(dense.0 as usize).and_then(Option::as_ref) {
        return Some(match kind {
            BlockUpdateKind::Scheduled => (u64::from(fire.tick_base.max(1)), 0),
            BlockUpdateKind::Neighbor => (u64::from(fire.neighbor_delay.max(1)), 0),
        });
    }
    if let Some(bt) = snapshot.block_tick_of(dense.0) {
        return Some((u64::from(bt.delay.max(1)), bt.priority));
    }
    None
}

/// Branch A non-cascading neighbor & self derivation triggered when a committed
/// [`BlockChanged`] carries `update_flags::NEIGHBORS`.
pub fn schedule_updates_from_fact(world: &World, change: &BlockChanged) {
    if change.previous == change.current || (change.flags & update_flags::NEIGHBORS) == 0 {
        return;
    }
    let (Some(manager), Some(registry), Some(json_reg), Some(flags_table)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
    ) else {
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        return;
    };
    let Some(mc_world) = manager.get_world(&change.world_id) else {
        return;
    };
    let fast_lava = mc_world.capabilities().lava_fast_flow;
    let view = CachedMinecraftWorldView::new(mc_world);

    let mut pending_items: Vec<(BlockPosition, u8, u64, BlockUpdateKind, i8)> = Vec::new();

    // 1. Self reschedule when new block reacts, and also keep active Layer 1 waterlogging scheduled.
    if change.layer == 0 {
        if let Some((delay, prio)) =
            update_delay_for_runtime(
                &registry,
                &snapshot,
                change.current,
                fast_lava,
                BlockUpdateKind::Scheduled,
            )
        {
            pending_items.push((
                change.position,
                0,
                delay,
                BlockUpdateKind::Scheduled,
                prio,
            ));
        }
        if let Some(dense) = registry.by_runtime_id(change.current) {
            // Newly placed waterloggable block or altered Layer 0 on an existing waterlogged cell.
            if flags_table.has(dense, sc_block::state::flags::CAN_CONTAIN_LIQUID) {
                if let Some(cell) = view.cached_cell(change.position) {
                    if let Some((_, fluid, _)) =
                        liquid_props_of(&registry, &snapshot, cell.layer1)
                    {
                        if fluid.can_waterlog {
                            let (rate, _) = fluid.effective_flow_params(fast_lava);
                            pending_items.push((
                                change.position,
                                1,
                                u64::from(rate),
                                BlockUpdateKind::Scheduled,
                                0,
                            ));
                        }
                    }
                }
            }
        }
    } else if change.layer == 1 {
        if let Some(cell) = view.cached_cell(change.position) {
            if let Some((delay, prio)) = update_delay_for_runtime(
                &registry,
                &snapshot,
                cell.layer0,
                fast_lava,
                BlockUpdateKind::Neighbor,
            ) {
                pending_items.push((
                    change.position,
                    0,
                    delay,
                    BlockUpdateKind::Neighbor,
                    prio,
                ));
            }
        }
        if let Some(ef) =
            effective_fluid_at(&view, &registry, &snapshot, &flags_table, change.position)
        {
            if ef.layer == 1 {
                let (rate, _) = ef.fluid.effective_flow_params(fast_lava);
                pending_items.push((
                    change.position,
                    1,
                    u64::from(rate),
                    BlockUpdateKind::Scheduled,
                    0,
                ));
            }
        }
    }

    // 2. Schedule 6 cached neighbors (both Layer 0 and waterlogged Layer 1).
    let (min_y, max_y) = mc_world.vertical_bounds();
    for (dx, dy, dz) in NEIGHBOR_OFFSETS {
        let ny = change.position.y + dy;
        if ny < min_y || ny > max_y {
            continue;
        }
        let npos = BlockPosition::new(change.position.x + dx, ny, change.position.z + dz);
        let Some(ncell) = view.cached_cell(npos) else {
            continue;
        };
        if let Some((delay, prio)) = update_delay_for_runtime(
            &registry,
            &snapshot,
            ncell.layer0,
            fast_lava,
            BlockUpdateKind::Neighbor,
        ) {
            pending_items.push((npos, 0, delay, BlockUpdateKind::Neighbor, prio));
        }
        if let Some(ef) =
            effective_fluid_at(&view, &registry, &snapshot, &flags_table, npos)
        {
            if ef.layer == 1 {
                let (rate, _) = ef.fluid.effective_flow_params(fast_lava);
                pending_items.push((npos, 1, u64::from(rate), BlockUpdateKind::Neighbor, 0));
            }
        }
        // 锚点邻接液体变更唤醒：当水平邻格变化时，通知站在该邻格上方/下方且声明了
        // `require_anchor_adjacent_liquid` 的植物（如甘蔗底座旁的格点水被抽干）。
        if dy == 0 {
            for py_off in [1, -1] {
                let py = npos.y + py_off;
                if py < min_y || py > max_y {
                    continue;
                }
                let ppos = BlockPosition::new(npos.x, py, npos.z);
                let Some(pcell) = view.cached_cell(ppos) else {
                    continue;
                };
                if let Some(p) = plant_of(&registry, &snapshot, pcell.layer0) {
                    if p.support_rules
                        .iter()
                        .any(|r| r.require_anchor_adjacent_liquid.is_some())
                    {
                        if let Some((delay, prio)) = update_delay_for_runtime(
                            &registry,
                            &snapshot,
                            pcell.layer0,
                            fast_lava,
                            BlockUpdateKind::Neighbor,
                        ) {
                            pending_items.push((
                                ppos,
                                0,
                                delay,
                                BlockUpdateKind::Neighbor,
                                prio,
                            ));
                        }
                    }
                }
            }
        }
    }

    if pending_items.is_empty() {
        return;
    }

    let seed_tick = crate::region::runtime::seed_tick_from_world(world);
    if let (Some(region_updates), Some(map)) = (
        world.get_resource::<crate::region::RegionBlockUpdates>(),
        world.get_resource::<crate::world::GameWorldMap>(),
    ) {
        let mut activated = Vec::new();
        for (pos, layer, delay, kind, prio) in pending_items {
            if let Some(target_region) =
                crate::region::region_of_mc_world_block(&map, &change.world_id, pos)
            {
                let outcome = region_updates.schedule_delay(
                    target_region,
                    seed_tick,
                    change.world_id.clone(),
                    pos,
                    layer,
                    delay,
                    kind,
                    prio,
                );
                if outcome.accepted() && !activated.contains(&target_region) {
                    activated.push(target_region);
                }
            }
        }
        drop(region_updates);
        drop(map);
        for target_region in activated {
            crate::region::ensure_region_active(world, target_region);
        }
        return;
    }

    let (Some(mut queue), Some(mut stats)) = (
        world.get_resource_mut::<BlockUpdateQueue>(),
        world.get_resource_mut::<BlockUpdateStats>(),
    ) else {
        return;
    };
    for (pos, layer, delay, kind, prio) in pending_items {
        queue.enqueue_delay(
            change.world_id.clone(),
            pos,
            layer,
            delay,
            kind,
            prio,
            seed_tick,
            &mut stats,
        );
    }
}

/// 一次步进产出的自重排请求（由调用方在持锁/持队列句柄时投递）。
///
/// A self-reschedule request produced by one step; the caller pushes it while it
/// still holds the queue handle / shard lock.
#[derive(Clone, Debug)]
struct RescheduleRequest {
    world_id: MinecraftWorldId,
    position: BlockPosition,
    layer: u8,
    delay: u64,
    kind: BlockUpdateKind,
    priority: i8,
}

/// 单次步进最多投递的自重排条数（火焰软上限，防止森林大火把队列打满）。
///
/// Upper bound of reschedules pushed by one step (fire soft cap).
const MAX_RESCHEDULES_PER_STEP: usize = 1_024;

/// 供 `BoundedRegionScheduler` 使用的区域分片计划刻执行器：
/// 只锁定并步进 `region` 独占的 [`RegionUpdateShard`]，派生编辑全部写入调用方提供的局部 [`BlockChangeQueue`]。
pub fn block_tick_in_region(
    world: &World,
    region: crate::region::RegionId,
    change_queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(updates) = world.get_resource::<crate::region::RegionBlockUpdates>() else {
        return;
    };
    let shard = updates.shard(region, crate::region::runtime::seed_tick_from_world(world));
    let (current_tick, due) = {
        let mut guard = shard.lock();
        guard.current_tick = guard.current_tick.wrapping_add(1);
        let current_tick = guard.current_tick;
        let mut stats = std::mem::take(&mut guard.stats);
        let due = guard
            .queue
            .pop_due(current_tick, BlockUpdateQueue::MAX_PER_TICK, &mut stats);
        guard.stats = stats;
        (current_tick, due)
    };
    if due.is_empty() {
        return;
    }

    let (Some(manager), Some(registry), Some(json_reg), Some(flags_table)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
    ) else {
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        return;
    };

    let (skipped, reschedules) = execute_due_updates(
        world,
        due,
        current_tick,
        &manager,
        &registry,
        &snapshot,
        &flags_table,
        change_queue,
        publisher,
    );
    if skipped > 0 || !reschedules.is_empty() {
        let mut guard = shard.lock();
        if skipped > 0 {
            guard.stats.skipped_stale_or_unloaded = guard
                .stats
                .skipped_stale_or_unloaded
                .saturating_add(skipped);
        }
        if !reschedules.is_empty() {
            let now = guard.current_tick;
            let mut stats = std::mem::take(&mut guard.stats);
            for req in reschedules {
                let outcome = guard.queue.enqueue_delay(
                    req.world_id,
                    req.position,
                    req.layer,
                    req.delay,
                    req.kind,
                    req.priority,
                    now,
                    &mut stats,
                );
                if !outcome.accepted() {
                    log::warn!(
                        "[block-tick] fire reschedule rejected ({outcome:?}) at {:?}",
                        req.position
                    );
                }
            }
            guard.stats = stats;
        }
    }
}

/// Update-stage ECS system: advances [`BlockTickClock`] and executes up to
/// [`BlockUpdateQueue::MAX_PER_TICK`] due block updates using cached read snapshots.
/// All world edits enqueue through Branch A [`BlockChangeQueue`], never via direct writes.
pub fn block_tick(world: World, mut outbox: ResMut<NetworkOutbox>) {
    let current_tick = {
        let Some(mut clock) = world.get_resource_mut::<BlockTickClock>() else {
            return;
        };
        clock.advance()
    };

    let due = {
        let (Some(mut queue), Some(mut stats)) = (
            world.get_resource_mut::<BlockUpdateQueue>(),
            world.get_resource_mut::<BlockUpdateStats>(),
        ) else {
            return;
        };
        queue.pop_due(current_tick, BlockUpdateQueue::MAX_PER_TICK, &mut stats)
    };
    if due.is_empty() {
        return;
    }

    let (
        Some(manager),
        Some(registry),
        Some(json_reg),
        Some(flags_table),
        Some(mut change_queue),
        Some(mut stats),
    ) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
        world.get_resource_mut::<BlockChangeQueue>(),
        world.get_resource_mut::<BlockUpdateStats>(),
    )
    else {
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        return;
    };

    let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
    let (skipped, reschedules) = execute_due_updates(
        &world,
        due,
        current_tick,
        &manager,
        &registry,
        &snapshot,
        &flags_table,
        &mut change_queue,
        &mut publisher,
    );
    if skipped > 0 {
        stats.skipped_stale_or_unloaded =
            stats.skipped_stale_or_unloaded.saturating_add(skipped);
    }
    if !reschedules.is_empty() {
        if let Some(mut queue) = world.get_resource_mut::<BlockUpdateQueue>() {
            for req in reschedules {
                let outcome = queue.enqueue_delay(
                    req.world_id,
                    req.position,
                    req.layer,
                    req.delay,
                    req.kind,
                    req.priority,
                    current_tick,
                    &mut stats,
                );
                if !outcome.accepted() {
                    log::warn!(
                        "[block-tick] fire reschedule rejected ({outcome:?}) at {:?}",
                        req.position
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_due_updates(
    world: &World,
    due: Vec<sc_block::update::BlockUpdate>,
    current_tick: u64,
    manager: &MinecraftWorldManager,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    change_queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
) -> (u64, Vec<RescheduleRequest>) {
    let mut skipped = 0u64;
    let mut reschedules: Vec<RescheduleRequest> = Vec::new();
    for item in due {
        let Some(mc_world) = manager.get_world(&item.world_id) else {
            skipped = skipped.saturating_add(1);
            continue;
        };
        let view = CachedMinecraftWorldView::new(mc_world);
        let Some(cell) = view.cached_cell(item.position) else {
            skipped = skipped.saturating_add(1);
            continue;
        };
        // 火焰：自己的计划刻推进 age / 烧毁 / 蔓延；邻格通知只做站位检查。
        if item.layer == 0 {
            let env = FireEnv::new(
                &item.world_id,
                &view,
                registry,
                snapshot,
                flags_table,
                current_tick,
            );
            if env.is_fire(cell.layer0) {
                let plan = env.step(item.position, cell, item.kind);
                for write in plan.writes {
                    if change_queue
                        .try_push_with_expectation(write.change, write.expectation)
                        .is_none()
                    {
                        skipped = skipped.saturating_add(1);
                        break;
                    }
                }
                publish_effects(&plan.effects, &item.world_id, publisher);
                for (pos, previous) in plan.burned {
                    world.send_event(BlockBurned {
                        world_id: item.world_id.clone(),
                        position: pos,
                        previous,
                    });
                }
                if let Some(delay) = plan.reschedule {
                    if reschedules.len() < MAX_RESCHEDULES_PER_STEP {
                        reschedules.push(RescheduleRequest {
                            world_id: item.world_id.clone(),
                            position: item.position,
                            layer: 0,
                            delay,
                            kind: BlockUpdateKind::Scheduled,
                            priority: item.priority,
                        });
                    }
                }
                continue;
            }
        }

        if item.layer == 0
            && liquid_props_of(registry, snapshot, cell.layer0).is_none()
            && plant_of(registry, snapshot, cell.layer0).is_some()
        {
            let env = PlantEnv::new(
                &item.world_id,
                &view,
                registry,
                snapshot,
                flags_table,
                current_tick,
            );
            for write in env.step(item.position, cell) {
                let pushed = if let Some(companion) = write.companion {
                    change_queue.try_push_paired(
                        write.change,
                        write.expectation,
                        companion,
                        write.break_context,
                    )
                } else if let Some(break_ctx) = write.break_context {
                    change_queue.try_push_break(write.change, write.expectation, break_ctx)
                } else {
                    change_queue.try_push_with_expectation(write.change, write.expectation)
                };
                if pushed.is_none() {
                    skipped = skipped.saturating_add(1);
                    break;
                }
            }
            continue;
        }
        let plan = fluid_step_decision(
            &item.world_id,
            &view,
            registry,
            snapshot,
            flags_table,
            item.position,
            item.layer,
        );
        for write in plan.writes {
            // 冲毁 `sc:fluid_reaction` 目标的写入带破坏上下文（决定是否结算掉落）。
            let pushed = match write.break_context {
                Some(context) => {
                    change_queue.try_push_break(write.change, write.expectation, context)
                }
                None => change_queue.try_push_with_expectation(write.change, write.expectation),
            };
            if pushed.is_none() {
                skipped = skipped.saturating_add(1);
                break;
            }
        }
        publish_effects(&plan.effects, &item.world_id, publisher);
    }
    (skipped, reschedules)
}

/// 发布一次步进的表现层提示（音效/粒子）。
///
/// Publishes the cosmetic cues of one step.
fn publish_effects(
    effects: &[PlannedEffect],
    world_id: &MinecraftWorldId,
    publisher: &mut IntentPublisher<'_>,
) {
    for effect in effects {
        let x = effect.pos.x as f32 + 0.5;
        let y = effect.pos.y as f32 + 0.5;
        let z = effect.pos.z as f32 + 0.5;
        if let Some(cue) = &effect.sound {
            publisher.publish(PlaySound {
                world_id: world_id.clone(),
                cue: cue.clone(),
                data: 0,
                x,
                y,
                z,
            });
        }
        if let Some(cue) = effect.particle {
            publisher.publish(PlayParticle {
                world_id: world_id.clone(),
                cue,
                data: 0,
                x,
                y,
                z,
            });
        }
    }
}

/// Immediately schedules a fluid neighbor check when a static source (like `/setblock`) lands
/// or test code initializes cached worlds without passing through `facts.rs`.
pub fn enqueue_initial_update(
    world_id: MinecraftWorldId,
    position: BlockPosition,
    layer: u8,
    delay_ticks: u64,
    clock: &BlockTickClock,
    queue: &mut BlockUpdateQueue,
    stats: &mut BlockUpdateStats,
) {
    queue.enqueue_delay(
        world_id,
        position,
        layer,
        delay_ticks,
        BlockUpdateKind::Scheduled,
        0,
        clock.tick,
        stats,
    );
}

#[cfg(test)]
mod tests;
