//! Lightweight item-drop storage.
//!
//! Ordinary drops are high-cardinality, short-lived objects. They therefore
//! live in a generation-checked slot store with a cell index instead of
//! becoming full ECS entities with Transform/Physics components.
//!
//! Item merge, pickup, and drop-delay behavior:
//!
//! - merge: every 60 ticks, two on-ground survivors with room in the
//!   stack merge wholesale (no splits) when they hold the same item;
//!   the absorbed side closes, the survivor keeps runtime id, position,
//!   and age, and an event syncs the new count.
//! - pickup: every tick, drops inside the grown player box with expired
//!   pickup delay move into the bag (creative requires full fit); the
//!   take packet broadcasts first, then bag insert, then close.
//! - drop delay: 10 ticks (0.5s) before pickup is allowed.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use sc_ecs::resource::Resource;
use sc_entity::motion::{Aabb, Position, Velocity};
use sc_item::{ItemRegistry, ItemStack, PlayerInventory};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

use crate::block::capabilities::BlockCapabilities;
use crate::net::{
    DespawnItemEntity, IntentPublisher, MoveItemEntity, NetworkOutbox,
    PendingConnectionFaults, PendingInventoryResync, PlaySound, SoundCue, SpawnItemEntity,
    TakeItemEntity, UpdateInventorySlot, UpdateItemStackSize,
};
use crate::region::{entities_in_region, RegionId};
use crate::world::GameWorldMap;

// 掉落物调参集中在 `crate::config::item`；本地别名保持既有表达式不变。
// Drop tuning lives in `crate::config::item`; local aliases keep the existing
// expressions unchanged.
use crate::config::item::{
    DROP_CELL_SIZE as CELL_SIZE, DROP_DRAG as DRAG, DROP_EJECT_SCAN_HEIGHT as EJECT_SCAN_HEIGHT,
    DROP_GRAVITY as GRAVITY, DROP_INITIAL_PICKUP_DELAY as INITIAL_PICKUP_DELAY,
    DROP_LIFETIME_TICKS as LIFETIME_TICKS, DROP_MERGE_AXIS_RANGE as MERGE_AXIS_RANGE,
    DROP_MERGE_INTERVAL_TICKS as MERGE_INTERVAL_TICKS, DROP_REST_OFFSET as ITEM_REST_OFFSET,
    DROP_TERMINAL_VELOCITY as TERMINAL_VELOCITY,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DropHandle {
    pub slot: u32,
    pub generation: u32,
}

#[derive(Clone, Debug)]
pub struct ItemDrop {
    pub handle: DropHandle,
    pub runtime_id: u64,
    pub stack: ItemStack,
    pub position: Position,
    pub velocity: Velocity,
    pub age_ticks: u32,
    pub pickup_delay: u16,
    pub sleeping: bool,
    pub on_ground: bool,
    pub portal_kind: Option<std::sync::Arc<str>>,
    pub portal_charge_ticks: u16,
    pub portal_cooldown_ticks: u16,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CellKey {
    x: i32,
    y: i32,
    z: i32,
}

impl CellKey {
    fn from_position(position: Position) -> Self {
        Self {
            x: (position.x / CELL_SIZE).floor() as i32,
            y: (position.y / CELL_SIZE).floor() as i32,
            z: (position.z / CELL_SIZE).floor() as i32,
        }
    }
}

struct DropSlot {
    generation: u32,
    value: Option<ItemDrop>,
}

/// 单个（世界或 region 桶内）普通物品掉落权威存储。
///
/// Authoritative storage for ordinary item drops in one world or region bucket.
#[derive(Default)]
pub struct RegionItemDropStore {
    slots: Vec<DropSlot>,
    free_slots: Vec<u32>,
    by_cell: HashMap<CellKey, Vec<DropHandle>>,
    /// runtime_id to handle (existence check against game authority).
    by_runtime_id: HashMap<u64, DropHandle>,
    generation_base: u32,
}

impl RegionItemDropStore {
    fn with_generation_base(generation_base: u32) -> Self {
        Self {
            generation_base,
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.by_runtime_id.is_empty()
    }

    fn active_handles(&self) -> Vec<DropHandle> {
        self.slots
            .iter()
            .filter_map(|slot| slot.value.as_ref().map(|drop| drop.handle))
            .collect()
    }

    fn get(&self, handle: DropHandle) -> Option<&ItemDrop> {
        let slot = self.slots.get(handle.slot as usize)?;
        (slot.generation == handle.generation)
            .then_some(slot.value.as_ref())
            .flatten()
    }

    fn get_mut(&mut self, handle: DropHandle) -> Option<&mut ItemDrop> {
        let slot = self.slots.get_mut(handle.slot as usize)?;
        if slot.generation != handle.generation {
            return None;
        }
        slot.value.as_mut()
    }

    fn allocate(
        &mut self,
        runtime_id: u64,
        stack: ItemStack,
        position: Position,
        velocity: Velocity,
    ) -> ItemDrop {
        let slot_index = if let Some(slot) = self.free_slots.pop() {
            slot
        } else {
            let slot = self.slots.len() as u32;
            self.slots.push(DropSlot {
                generation: self.generation_base,
                value: None,
            });
            slot
        };
        let generation = self.slots[slot_index as usize].generation;
        let handle = DropHandle {
            slot: slot_index,
            generation,
        };
        let drop = ItemDrop {
            handle,
            runtime_id,
            stack,
            position,
            velocity,
            age_ticks: 0,
            pickup_delay: INITIAL_PICKUP_DELAY,
            sleeping: false,
            on_ground: false,
            portal_kind: None,
            portal_charge_ticks: 0,
            portal_cooldown_ticks: 0,
        };
        self.slots[slot_index as usize].value = Some(drop.clone());
        self.by_cell
            .entry(CellKey::from_position(position))
            .or_default()
            .push(handle);
        self.by_runtime_id.insert(runtime_id, handle);
        drop
    }

    fn allocate_preserved(&mut self, mut drop: ItemDrop) -> DropHandle {
        let slot_index = if let Some(slot) = self.free_slots.pop() {
            slot
        } else {
            let slot = self.slots.len() as u32;
            self.slots.push(DropSlot {
                generation: self.generation_base,
                value: None,
            });
            slot
        };
        let generation = self.slots[slot_index as usize].generation;
        let handle = DropHandle {
            slot: slot_index,
            generation,
        };
        drop.handle = handle;
        let cell = CellKey::from_position(drop.position);
        let runtime_id = drop.runtime_id;
        self.slots[slot_index as usize].value = Some(drop);
        self.by_cell.entry(cell).or_default().push(handle);
        self.by_runtime_id.insert(runtime_id, handle);
        handle
    }

    fn remove(&mut self, handle: DropHandle) -> Option<ItemDrop> {
        let slot = self.slots.get_mut(handle.slot as usize)?;
        if slot.generation != handle.generation {
            return None;
        }
        let value = slot.value.take()?;
        let cell = CellKey::from_position(value.position);
        if let Some(handles) = self.by_cell.get_mut(&cell) {
            handles.retain(|candidate| *candidate != handle);
            if handles.is_empty() {
                self.by_cell.remove(&cell);
            }
        }
        self.by_runtime_id.remove(&value.runtime_id);
        slot.generation = slot.generation.wrapping_add(1);
        self.free_slots.push(handle.slot);
        Some(value)
    }

    fn move_to(&mut self, handle: DropHandle, position: Position) {
        let Some(old_position) = self.get(handle).map(|drop| drop.position) else {
            return;
        };
        let old_cell = CellKey::from_position(old_position);
        let new_cell = CellKey::from_position(position);
        if let Some(drop) = self.get_mut(handle) {
            drop.position = position;
        }
        if old_cell == new_cell {
            return;
        }
        if let Some(handles) = self.by_cell.get_mut(&old_cell) {
            handles.retain(|candidate| *candidate != handle);
            if handles.is_empty() {
                self.by_cell.remove(&old_cell);
            }
        }
        self.by_cell.entry(new_cell).or_default().push(handle);
    }

    /// Merge on `age % 60 == 0` for on-ground survivors with stack room,
    /// absorbing in-range same-item on-ground neighbors wholesale.
    /// Returns absorbed `(DropHandle, runtime_id)` pairs removed from this bucket.
    fn absorb_neighbors(
        &mut self,
        handle: DropHandle,
        world_id: &MinecraftWorldId,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) -> Vec<(DropHandle, u64)> {
        let mut removed = Vec::new();
        loop {
            let Some(drop) = self.get(handle) else {
                return removed;
            };
            let (runtime_id, stack, position, on_ground, age, cooldown, has_portal) = (
                drop.runtime_id,
                drop.stack.clone(),
                drop.position,
                drop.on_ground,
                drop.age_ticks,
                drop.portal_cooldown_ticks,
                drop.portal_kind.is_some(),
            );
            // Merge gate: on-ground, on a 60-tick boundary, with stack room,
            // and never merging drops currently in or cooling down from portals.
            let max_stack = registry.max_stack_size(stack.runtime_id).max(1);
            if !on_ground
                || cooldown > 0
                || has_portal
                || age % MERGE_INTERVAL_TICKS != 0
                || stack.count >= max_stack
            {
                return removed;
            }
            let Some(partner) = self.find_merge_partner(handle, position, &stack, max_stack) else {
                return removed;
            };
            let Some(absorbed) = self.remove(partner) else {
                continue;
            };
            removed.push((partner, absorbed.runtime_id));
            let new_count = stack.count + absorbed.stack.count;
            if let Some(survivor) = self.get_mut(handle) {
                survivor.stack.count = new_count;
                if survivor.stack.block_runtime_id == 0 && absorbed.stack.block_runtime_id != 0 {
                    survivor.stack.block_runtime_id = absorbed.stack.block_runtime_id;
                }
            }
            // Close first (RemoveEntity), then broadcast the new count.
            publisher.publish(DespawnItemEntity {
                world_id: world_id.clone(),
                runtime_id: absorbed.runtime_id,
            });
            publisher.publish(UpdateItemStackSize {
                world_id: world_id.clone(),
                runtime_id,
                count: new_count,
            });
        }
    }

    /// Neighbors within range, on ground, same item, fitting stacks.
    fn find_merge_partner(
        &self,
        survivor: DropHandle,
        position: Position,
        survivor_stack: &ItemStack,
        max_stack: u16,
    ) -> Option<DropHandle> {
        let center = CellKey::from_position(position);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let cell = CellKey {
                        x: center.x + dx,
                        y: center.y + dy,
                        z: center.z + dz,
                    };
                    let Some(handles) = self.by_cell.get(&cell) else {
                        continue;
                    };
                    for handle in handles {
                        if *handle == survivor {
                            continue;
                        }
                        let Some(drop) = self.get(*handle) else {
                            continue;
                        };
                        let same_item = drop.stack.runtime_id == survivor_stack.runtime_id
                            && drop.stack.damage == survivor_stack.damage
                            && (drop.stack.block_runtime_id == survivor_stack.block_runtime_id
                                || drop.stack.block_runtime_id == 0
                                || survivor_stack.block_runtime_id == 0);
                        let other = drop.position;
                        if !same_item
                            || !drop.on_ground
                            || drop.portal_cooldown_ticks > 0
                            || drop.portal_kind.is_some()
                            || drop.stack.count.saturating_add(survivor_stack.count) > max_stack
                            || (other.x - position.x).abs() > MERGE_AXIS_RANGE
                            || (other.y - position.y).abs() > MERGE_AXIS_RANGE
                            || (other.z - position.z).abs() > MERGE_AXIS_RANGE
                        {
                            continue;
                        }
                        return Some(*handle);
                    }
                }
            }
        }
        None
    }
}

/// Merge pass (each survivor attempts merges; returns removed partner `(handle, runtime_id)` pairs).
fn merge_pass(
    store: &mut RegionItemDropStore,
    world_id: &MinecraftWorldId,
    registry: &ItemRegistry,
    publisher: &mut IntentPublisher<'_>,
) -> Vec<(DropHandle, u64)> {
    let mut removed = Vec::new();
    for handle in store.active_handles() {
        removed.extend(store.absorb_neighbors(handle, world_id, registry, publisher));
    }
    removed
}

/// 掉落物 region 桶键（世界 + 8x8 区块网格坐标）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DropRegionKey {
    pub world_id: MinecraftWorldId,
    pub region_x: i32,
    pub region_z: i32,
}

impl DropRegionKey {
    #[inline]
    pub fn from_pos(world_id: MinecraftWorldId, pos: Position) -> Self {
        let (region_x, region_z) = region_coords_of_pos(pos.x, pos.z);
        Self {
            world_id,
            region_x,
            region_z,
        }
    }

    #[inline]
    pub fn from_region_id(world_id: MinecraftWorldId, region: RegionId) -> Self {
        Self {
            world_id,
            region_x: region.x,
            region_z: region.z,
        }
    }
}

#[inline]
fn region_coords_of_pos(x: f32, z: f32) -> (i32, i32) {
    let n = crate::config::world::REGION_SIZE_CHUNKS.max(1) as i32;
    let chunk_x = (x.floor() as i32).div_euclid(16);
    let chunk_z = (z.floor() as i32).div_euclid(16);
    (chunk_x.div_euclid(n), chunk_z.div_euclid(n))
}

/// 按 `(world_id, region_x, region_z)` 分片存储的普通物品掉落集合：
/// 各 region worker 并发 tick 自家分片，不共享全局大互斥锁。
#[derive(Resource)]
pub struct ItemDropStore {
    buckets: RwLock<HashMap<DropRegionKey, Arc<Mutex<RegionItemDropStore>>>>,
    handle_buckets: RwLock<HashMap<(MinecraftWorldId, DropHandle), DropRegionKey>>,
    runtime_buckets: RwLock<HashMap<(MinecraftWorldId, u64), DropRegionKey>>,
    world_counts: Mutex<HashMap<MinecraftWorldId, usize>>,
    next_runtime_id: AtomicU64,
    next_bucket_epoch: AtomicU64,
}

impl Default for ItemDropStore {
    fn default() -> Self {
        Self {
            buckets: RwLock::new(HashMap::new()),
            handle_buckets: RwLock::new(HashMap::new()),
            runtime_buckets: RwLock::new(HashMap::new()),
            world_counts: Mutex::new(HashMap::new()),
            next_runtime_id: AtomicU64::new(1_000_000),
            next_bucket_epoch: AtomicU64::new(1),
        }
    }
}

impl ItemDropStore {
    fn alloc_runtime_id(&self) -> u64 {
        self.next_runtime_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    fn get_bucket(&self, key: &DropRegionKey) -> Option<Arc<Mutex<RegionItemDropStore>>> {
        self.buckets.read().get(key).cloned()
    }

    fn get_or_create_bucket(&self, key: DropRegionKey) -> Arc<Mutex<RegionItemDropStore>> {
        if let Some(existing) = self.buckets.read().get(&key).cloned() {
            return existing;
        }
        let mut guard = self.buckets.write();
        guard
            .entry(key)
            .or_insert_with(|| {
                let epoch = self.next_bucket_epoch.fetch_add(1, Ordering::Relaxed) as u32;
                let base = epoch.wrapping_shl(16);
                Arc::new(Mutex::new(RegionItemDropStore::with_generation_base(base)))
            })
            .clone()
    }

    fn try_reserve_world_drops(&self, world_id: &MinecraftWorldId, count: usize) -> bool {
        let mut counts = self.world_counts.lock();
        let cur = counts.get(world_id).copied().unwrap_or(0);
        if cur.saturating_add(count) > Self::MAX_ACTIVE_DROPS_PER_WORLD {
            return false;
        }
        counts.insert(world_id.clone(), cur + count);
        true
    }

    fn release_world_drops(&self, world_id: &MinecraftWorldId, count: usize) {
        if count == 0 {
            return;
        }
        let mut counts = self.world_counts.lock();
        if let Some(cur) = counts.get_mut(world_id) {
            *cur = cur.saturating_sub(count);
            if *cur == 0 {
                counts.remove(world_id);
            }
        }
    }

    fn record_removed_batch(&self, world_id: &MinecraftWorldId, removed: &[(DropHandle, u64)]) {
        if removed.is_empty() {
            return;
        }
        {
            let mut hb = self.handle_buckets.write();
            for (handle, _) in removed {
                hb.remove(&(world_id.clone(), *handle));
            }
        }
        {
            let mut rb = self.runtime_buckets.write();
            for (_, runtime_id) in removed {
                rb.remove(&(world_id.clone(), *runtime_id));
            }
        }
        self.release_world_drops(world_id, removed.len());
    }

    fn maybe_reap_empty_bucket(&self, key: &DropRegionKey) {
        let mut guard = self.buckets.write();
        let should_remove = guard
            .get(key)
            .is_some_and(|bucket| bucket.try_lock().is_some_and(|s| s.is_empty()));
        if should_remove {
            guard.remove(key);
        }
    }

    /// 只读返回指定世界当前存活的全部掉落位置与物品快照（便于交互与测试诊断）。
    pub fn active_drops_in(&self, world_id: &MinecraftWorldId) -> Vec<(Position, ItemStack)> {
        let keys: Vec<DropRegionKey> = self
            .buckets
            .read()
            .keys()
            .filter(|k| k.world_id == *world_id)
            .cloned()
            .collect();
        let mut out = Vec::new();
        for key in keys {
            if let Some(bucket) = self.get_bucket(&key) {
                let store = bucket.lock();
                for handle in store.active_handles() {
                    if let Some(drop) = store.get(handle) {
                        out.push((drop.position, drop.stack.clone()));
                    }
                }
            }
        }
        out
    }

    /// 目标 region 桶是否仍有活跃掉落物。
    pub fn has_drops_in_region(&self, key: &DropRegionKey) -> bool {
        let Some(bucket) = self.get_bucket(key) else {
            return false;
        };
        let non_empty = !bucket.lock().is_empty();
        non_empty
    }

    /// 列出当前存在非空掉落物的 region 桶键（供闲置区域存活判定）。
    pub fn active_region_keys(&self) -> Vec<DropRegionKey> {
        let entries: Vec<(DropRegionKey, Arc<Mutex<RegionItemDropStore>>)> = self
            .buckets
            .read()
            .iter()
            .map(|(k, b)| (k.clone(), b.clone()))
            .collect();
        entries
            .into_iter()
            .filter_map(|(key, bucket)| (!bucket.lock().is_empty()).then_some(key))
            .collect()
    }
}

impl ItemDropStore {
    /// Max live drops per world (bounded backpressure).
    pub const MAX_ACTIVE_DROPS_PER_WORLD: usize = crate::config::item::MAX_ACTIVE_DROPS_PER_WORLD;

    pub fn spawn(
        &mut self,
        world_id: MinecraftWorldId,
        stack: ItemStack,
        position: Position,
        velocity: Velocity,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        self.spawn_concurrent(world_id, stack, position, velocity, registry, publisher);
    }

    /// 并发安全投放掉落物（只持目标 region 桶的短锁）。
    pub fn spawn_concurrent(
        &self,
        world_id: MinecraftWorldId,
        stack: ItemStack,
        position: Position,
        velocity: Velocity,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        let _ = self.spawn_checked_concurrent(
            world_id,
            stack,
            position,
            velocity,
            registry,
            publisher,
        );
    }

    /// Bounded spawn: `true` on success, `false` on busy (committed
    /// facts are kept, never silently dropped).
    pub fn spawn_checked(
        &mut self,
        world_id: MinecraftWorldId,
        stack: ItemStack,
        position: Position,
        velocity: Velocity,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) -> bool {
        self.spawn_checked_concurrent(world_id, stack, position, velocity, registry, publisher)
    }

    /// 并发安全有界投放掉落物：`true` 表示入桶成功，`false` 表示命中单世界容量上限。
    pub fn spawn_checked_concurrent(
        &self,
        world_id: MinecraftWorldId,
        mut stack: ItemStack,
        position: Position,
        velocity: Velocity,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) -> bool {
        if stack.is_empty() {
            return true;
        }
        let max_stack = registry.max_stack_size(stack.runtime_id).max(1);
        let needed = stack.count.div_ceil(max_stack) as usize;
        if !self.try_reserve_world_drops(&world_id, needed) {
            return false;
        }

        let key = DropRegionKey::from_pos(world_id.clone(), position);
        let bucket = self.get_or_create_bucket(key.clone());
        let mut allocated = Vec::with_capacity(needed);

        {
            let mut store = bucket.lock();
            // No spawn-time merge: drops fall independently and merge on
            // tick by stack-max grouping only.
            while stack.count > 0 {
                let count = max_stack.min(stack.count);
                stack.count -= count;
                let runtime_id = self.alloc_runtime_id();
                let drop = store.allocate(
                    runtime_id,
                    ItemStack {
                        count,
                        ..stack.clone()
                    },
                    position,
                    velocity,
                );
                allocated.push(drop);
            }
        }

        {
            let mut hb = self.handle_buckets.write();
            for drop in &allocated {
                hb.insert((world_id.clone(), drop.handle), key.clone());
            }
        }
        {
            let mut rb = self.runtime_buckets.write();
            for drop in &allocated {
                rb.insert((world_id.clone(), drop.runtime_id), key.clone());
            }
        }

        for drop in allocated {
            publisher.publish(SpawnItemEntity {
                world_id: world_id.clone(),
                runtime_id: drop.runtime_id,
                x: drop.position.x,
                y: drop.position.y,
                z: drop.position.z,
                motion_x: drop.velocity.x,
                motion_y: drop.velocity.y,
                motion_z: drop.velocity.z,
                stack: drop.stack,
            });
        }
        true
    }

    pub fn tick(
        &mut self,
        manager: Option<&MinecraftWorldManager>,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        self.tick_with_blocks(
            manager,
            BlockSolidFluidLookup::default(),
            registry,
            publisher,
        );
    }

    pub fn tick_with_blocks(
        &mut self,
        manager: Option<&MinecraftWorldManager>,
        lookup: BlockSolidFluidLookup<'_>,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        self.tick_with_blocks_concurrent(manager, lookup, registry, publisher);
    }

    /// 并发安全的全桶掉落物步进（供单线程兼容系统与单元测试使用）。
    pub fn tick_with_blocks_concurrent(
        &self,
        manager: Option<&MinecraftWorldManager>,
        lookup: BlockSolidFluidLookup<'_>,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        let mut keys: Vec<DropRegionKey> = self.buckets.read().keys().cloned().collect();
        keys.sort_by_key(|k| (k.world_id.world_id, k.region_x, k.region_z));
        let mut just_migrated = HashSet::new();
        for key in keys {
            let migrated = self.tick_region_internal(
                &key,
                manager,
                lookup,
                registry,
                publisher,
                Some(&just_migrated),
            );
            just_migrated.extend(migrated);
        }
    }

    /// 仅步进单个 region 桶的掉落物：不持其他 region 锁，跨边界移动后自动迁入邻居桶。
    pub fn tick_region(
        &self,
        key: DropRegionKey,
        manager: Option<&MinecraftWorldManager>,
        lookup: BlockSolidFluidLookup<'_>,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        let _ = self.tick_region_internal(&key, manager, lookup, registry, publisher, None);
    }

    fn tick_region_internal(
        &self,
        key: &DropRegionKey,
        manager: Option<&MinecraftWorldManager>,
        lookup: BlockSolidFluidLookup<'_>,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
        skip_runtime_ids: Option<&HashSet<u64>>,
    ) -> Vec<u64> {
        let Some(bucket) = self.get_bucket(key) else {
            return Vec::new();
        };
        let world_id = &key.world_id;
        let mut removed = Vec::new();
        let mut crossed: Vec<(DropRegionKey, DropHandle, ItemDrop)> = Vec::new();
        let became_empty;

        {
            let mut store = bucket.lock();
            // Merge checks run before physics.
            removed.extend(merge_pass(&mut store, world_id, registry, publisher));
            let handles = store.active_handles();
            for handle in handles {
                let Some(snapshot) = store.get(handle).map(|drop| {
                    (
                        drop.runtime_id,
                        drop.stack.runtime_id,
                        drop.position,
                        drop.velocity,
                        drop.age_ticks,
                        drop.pickup_delay,
                        drop.sleeping,
                    )
                }) else {
                    continue;
                };
                let (runtime_id, item_runtime_id, position, velocity, age, pickup_delay, sleeping) =
                    snapshot;
                if skip_runtime_ids.is_some_and(|set| set.contains(&runtime_id)) {
                    continue;
                }
                if age >= LIFETIME_TICKS {
                    if store.remove(handle).is_some() {
                        removed.push((handle, runtime_id));
                    }
                    publisher.publish(DespawnItemEntity {
                        world_id: world_id.clone(),
                        runtime_id,
                    });
                    continue;
                }

                let next_age = age.saturating_add(1);
                let next_pickup_delay = pickup_delay.saturating_sub(1);
                let mut next_position = position;
                let mut next_velocity = velocity;
                let mut next_sleeping = sleeping;
                let mut on_ground = sleeping;

                let current_flow = fluid_current_at(manager, &lookup, world_id, position);
                let has_horizontal_flow =
                    current_flow.is_some_and(|[fx, _, fz]| fx.abs() > 1e-6 || fz.abs() > 1e-6);

                if sleeping {
                    if has_horizontal_flow || current_flow.is_some() {
                        next_sleeping = false;
                        on_ground = false;
                    } else if cell_is_solid_with(
                        manager,
                        &lookup,
                        world_id,
                        position.x.floor() as i32,
                        position.y.floor() as i32,
                        position.z.floor() as i32,
                    ) {
                        if let Some(freed) =
                            eject_up_to_air_with(manager, &lookup, world_id, position)
                        {
                            next_position = freed;
                            next_velocity = Velocity::default();
                            next_sleeping = false;
                            on_ground = false;
                        }
                    } else if support_top_below_with(
                        manager,
                        &lookup,
                        world_id,
                        next_position.x,
                        next_position.y,
                        next_position.z,
                    )
                    .is_none()
                    {
                        next_sleeping = false;
                        next_velocity = Velocity::default();
                        on_ground = false;
                    }
                }

                if !next_sleeping {
                    if let Some([fx, fy, fz]) = current_flow {
                        next_velocity.x = (next_velocity.x * 0.85) + fx;
                        next_velocity.y = ((next_velocity.y - GRAVITY * 0.35) + fy) * 0.85;
                        next_velocity.z = (next_velocity.z * 0.85) + fz;
                    } else {
                        next_velocity.y = (next_velocity.y - GRAVITY).max(-TERMINAL_VELOCITY);
                        next_velocity.x *= DRAG;
                        next_velocity.y *= DRAG;
                        next_velocity.z *= DRAG;
                    }

                    if cell_is_solid_with(
                        manager,
                        &lookup,
                        world_id,
                        next_position.x.floor() as i32,
                        next_position.y.floor() as i32,
                        next_position.z.floor() as i32,
                    ) {
                        if let Some(freed) =
                            eject_up_to_air_with(manager, &lookup, world_id, next_position)
                        {
                            next_position = freed;
                            next_velocity = Velocity::default();
                        }
                    }

                    let probe_x = next_position.x + next_velocity.x;
                    if cell_is_solid_with(
                        manager,
                        &lookup,
                        world_id,
                        probe_x.floor() as i32,
                        next_position.y.floor() as i32,
                        next_position.z.floor() as i32,
                    ) {
                        next_velocity.x = 0.0;
                    } else {
                        next_position.x = probe_x;
                    }
                    let probe_z = next_position.z + next_velocity.z;
                    if cell_is_solid_with(
                        manager,
                        &lookup,
                        world_id,
                        next_position.x.floor() as i32,
                        next_position.y.floor() as i32,
                        probe_z.floor() as i32,
                    ) {
                        next_velocity.z = 0.0;
                    } else {
                        next_position.z = probe_z;
                    }

                    let probe_y = next_position.y + next_velocity.y;
                    if next_velocity.y <= 0.0
                        && cell_is_solid_with(
                            manager,
                            &lookup,
                            world_id,
                            next_position.x.floor() as i32,
                            probe_y.floor() as i32,
                            next_position.z.floor() as i32,
                        )
                    {
                        next_position.y = probe_y.floor() + 1.0 + ITEM_REST_OFFSET;
                        next_velocity.y = 0.0;
                        if has_horizontal_flow || current_flow.is_some() {
                            next_sleeping = false;
                            on_ground = true;
                        } else {
                            next_velocity = Velocity::default();
                            next_sleeping = true;
                            on_ground = true;
                        }
                    } else {
                        next_position.y = probe_y;
                        if cell_is_solid_with(
                            manager,
                            &lookup,
                            world_id,
                            next_position.x.floor() as i32,
                            next_position.y.floor() as i32,
                            next_position.z.floor() as i32,
                        ) {
                            next_position.y = position.y;
                            next_velocity.y = 0.0;
                        } else {
                            on_ground = false;
                        }
                    }
                }

                if drop_destroyed_by_hazard(
                    manager,
                    &lookup,
                    world_id,
                    item_runtime_id,
                    next_position,
                ) {
                    if store.remove(handle).is_some() {
                        removed.push((handle, runtime_id));
                    }
                    publisher.publish(DespawnItemEntity {
                        world_id: world_id.clone(),
                        runtime_id,
                    });
                    publisher.publish(PlaySound {
                        world_id: world_id.clone(),
                        cue: SoundCue::Fizz,
                        data: 0,
                        x: next_position.x,
                        y: next_position.y,
                        z: next_position.z,
                    });
                    continue;
                }

                let dst_key = DropRegionKey::from_pos(world_id.clone(), next_position);
                let moved_visual = position.distance_squared(&next_position) > 0.0001
                    && !(sleeping && next_sleeping);

                if dst_key != *key {
                    if let Some(mut moved_drop) = store.remove(handle) {
                        moved_drop.position = next_position;
                        moved_drop.velocity = next_velocity;
                        moved_drop.age_ticks = next_age;
                        moved_drop.pickup_delay = next_pickup_delay;
                        moved_drop.portal_cooldown_ticks =
                            moved_drop.portal_cooldown_ticks.saturating_sub(1);
                        moved_drop.sleeping = next_sleeping;
                        moved_drop.on_ground = on_ground;
                        crossed.push((dst_key, handle, moved_drop));
                    }
                } else {
                    store.move_to(handle, next_position);
                    if let Some(drop) = store.get_mut(handle) {
                        drop.velocity = next_velocity;
                        drop.age_ticks = next_age;
                        drop.pickup_delay = next_pickup_delay;
                        drop.portal_cooldown_ticks = drop.portal_cooldown_ticks.saturating_sub(1);
                        drop.sleeping = next_sleeping;
                        drop.on_ground = on_ground;
                    }
                }

                if moved_visual {
                    // 诊断：掉落物每 tick 都在"移动"时给出一次可定位的日志
                    // （睡眠/流体/位置），便于判断是物理抖动还是真实位移。
                    if next_age % 20 == 0 {
                        log::debug!(
                            "[item-drop] moving drop runtime={runtime_id} sleeping={sleeping}->{next_sleeping} flow={has_horizontal_flow} from=({:.3},{:.3},{:.3}) to=({:.3},{:.3},{:.3})",
                            position.x,
                            position.y,
                            position.z,
                            next_position.x,
                            next_position.y,
                            next_position.z
                        );
                    }
                    publisher.publish(MoveItemEntity {
                        world_id: world_id.clone(),
                        runtime_id,
                        x: next_position.x,
                        y: next_position.y,
                        z: next_position.z,
                        on_ground,
                    });
                }
            }
            became_empty = store.is_empty();
        }

        self.record_removed_batch(world_id, &removed);

        let mut migrated_runtime_ids = Vec::with_capacity(crossed.len());
        for (dst_key, old_handle, moved_drop) in crossed {
            let runtime_id = moved_drop.runtime_id;
            let dst_bucket = self.get_or_create_bucket(dst_key.clone());
            let new_handle = {
                let mut dst_store = dst_bucket.lock();
                dst_store.allocate_preserved(moved_drop)
            };
            {
                let mut hb = self.handle_buckets.write();
                hb.remove(&(world_id.clone(), old_handle));
                hb.insert((world_id.clone(), new_handle), dst_key.clone());
            }
            {
                let mut rb = self.runtime_buckets.write();
                rb.insert((world_id.clone(), runtime_id), dst_key);
            }
            migrated_runtime_ids.push(runtime_id);
        }

        if became_empty {
            self.maybe_reap_empty_bucket(key);
        }

        migrated_runtime_ids
    }

    /// Pickup drops inside the grown collector box with expired pickup
    /// delay. Non-creative mode requires full fit; the take packet
    /// broadcasts first, then bag insert, then close.
    pub fn try_pickup(
        &mut self,
        world_id: &MinecraftWorldId,
        collector_runtime_id: u64,
        collector_box: &Aabb,
        inventory: &PlayerInventory,
        creative: bool,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        self.try_pickup_concurrent(
            world_id,
            collector_runtime_id,
            collector_box,
            inventory,
            creative,
            registry,
            publisher,
        );
    }

    /// 并发安全的拾取检测：按 collector AABB 覆盖的 1..=4 个 region 桶逐一检查，不持跨区双锁。
    pub fn try_pickup_concurrent(
        &self,
        world_id: &MinecraftWorldId,
        collector_runtime_id: u64,
        collector_box: &Aabb,
        inventory: &PlayerInventory,
        creative: bool,
        registry: &ItemRegistry,
        publisher: &mut IntentPublisher<'_>,
    ) {
        let (min_rx, min_rz) = region_coords_of_pos(collector_box.min_x, collector_box.min_z);
        let (max_rx, max_rz) = region_coords_of_pos(collector_box.max_x, collector_box.max_z);

        for rx in min_rx..=max_rx {
            for rz in min_rz..=max_rz {
                let key = DropRegionKey {
                    world_id: world_id.clone(),
                    region_x: rx,
                    region_z: rz,
                };
                let Some(bucket) = self.get_bucket(&key) else {
                    continue;
                };
                let mut picked = Vec::new();
                let emptied;
                {
                    let mut store = bucket.lock();
                    for handle in store.handles_in_box(collector_box) {
                        let Some((runtime_id, stack, pickup_delay, position)) =
                            store.get(handle).map(|drop| {
                                (
                                    drop.runtime_id,
                                    drop.stack.clone(),
                                    drop.pickup_delay,
                                    drop.position,
                                )
                            })
                        else {
                            continue;
                        };
                        // Pickup needs pickupDelay <= 0 within the player box.
                        if pickup_delay > 0
                            || position.x < collector_box.min_x
                            || position.x > collector_box.max_x
                            || position.y < collector_box.min_y
                            || position.y > collector_box.max_y
                            || position.z < collector_box.min_z
                            || position.z > collector_box.max_z
                        {
                            continue;
                        }
                        if !creative && !inventory.can_add(stack.clone(), registry) {
                            continue;
                        }
                        if store.remove(handle).is_none() {
                            continue;
                        }
                        // Creative mode also fills the server bag (no exemption).
                        let (_leftover, changed_slots) = inventory.insert_tracked(stack, registry);
                        picked.push((handle, runtime_id));
                        // Order: take packet, bag insert, close. The client plays
                        // the absorb animation on TakeItemEntity; close needs no delay.
                        publisher.publish(TakeItemEntity {
                            world_id: world_id.clone(),
                            runtime_id,
                            target_entity_id: collector_runtime_id,
                        });
                        for slot in changed_slots {
                            if let Some(current) = inventory.get(slot) {
                                publisher.publish(UpdateInventorySlot {
                                    entity_id: collector_runtime_id,
                                    slot: slot as u8,
                                    stack: current,
                                });
                            }
                        }
                        publisher.publish(DespawnItemEntity {
                            world_id: world_id.clone(),
                            runtime_id,
                        });
                    }
                    emptied = store.is_empty();
                }
                self.record_removed_batch(world_id, &picked);
                if emptied {
                    self.maybe_reap_empty_bucket(&key);
                }
            }
        }
    }

    /// Whether the drop still lives in this world.
    ///
    /// Existence check before translating movement: skipped
    /// broadcasts for removed drops keep stale move packets away.
    pub fn contains(&self, world_id: &MinecraftWorldId, runtime_id: u64) -> bool {
        self.runtime_buckets
            .read()
            .contains_key(&(world_id.clone(), runtime_id))
    }

    pub fn active_count(&self) -> usize {
        self.world_counts.lock().values().sum()
    }

    /// Number of active drops currently living in `world_id`.
    pub fn count_in_world(&self, world_id: &MinecraftWorldId) -> usize {
        self.world_counts.lock().get(world_id).copied().unwrap_or(0)
    }

    /// Whether `handle` is still alive (valid generation) in `world_id`.
    pub(crate) fn is_handle_live(&self, world_id: &MinecraftWorldId, handle: DropHandle) -> bool {
        let Some(key) = self
            .handle_buckets
            .read()
            .get(&(world_id.clone(), handle))
            .cloned()
        else {
            return false;
        };
        let Some(bucket) = self.get_bucket(&key) else {
            return false;
        };
        let live = bucket.lock().get(handle).is_some();
        live
    }

    /// Collects up to `max_count` drop snapshots deterministically using a rotating cursor
    /// so heavy item-farm worlds never starve later drops.
    pub(crate) fn collect_portal_drop_candidates(
        &self,
        cursor: &mut usize,
        max_count: usize,
    ) -> Vec<PortalDropCandidate> {
        if max_count == 0 {
            return Vec::new();
        }
        let mut keys: Vec<DropRegionKey> = self.buckets.read().keys().cloned().collect();
        if keys.is_empty() {
            *cursor = 0;
            return Vec::new();
        }
        keys.sort_by_key(|k| (k.world_id.world_id, k.region_x, k.region_z));
        let mut all_handles: Vec<(DropRegionKey, DropHandle)> = Vec::new();
        for key in keys {
            if let Some(bucket) = self.get_bucket(&key) {
                let store = bucket.lock();
                for handle in store.active_handles() {
                    all_handles.push((key.clone(), handle));
                }
            }
        }
        let total = all_handles.len();
        if total == 0 {
            *cursor = 0;
            return Vec::new();
        }
        let start = *cursor % total;
        let take = total.min(max_count);
        let mut out = Vec::with_capacity(take);
        for step in 0..take {
            let (ref key, handle) = all_handles[(start + step) % total];
            if let Some(bucket) = self.get_bucket(key) {
                if let Some(drop) = bucket.lock().get(handle) {
                    out.push(PortalDropCandidate {
                        world_id: key.world_id.clone(),
                        handle,
                        position: drop.position,
                        portal_kind: drop.portal_kind.clone(),
                        portal_charge_ticks: drop.portal_charge_ticks,
                        portal_cooldown_ticks: drop.portal_cooldown_ticks,
                    });
                }
            }
        }
        *cursor = (start + take) % total;
        out
    }

    /// Updates portal charge/kind and optional cooldown on a generation-checked `DropHandle`.
    pub(crate) fn update_drop_portal_state(
        &mut self,
        world_id: &MinecraftWorldId,
        handle: DropHandle,
        portal_kind: Option<std::sync::Arc<str>>,
        charge_ticks: u16,
        cooldown_ticks: Option<u16>,
    ) -> bool {
        let Some(key) = self
            .handle_buckets
            .read()
            .get(&(world_id.clone(), handle))
            .cloned()
        else {
            return false;
        };
        let Some(bucket) = self.get_bucket(&key) else {
            return false;
        };
        let mut store = bucket.lock();
        let Some(drop) = store.get_mut(handle) else {
            return false;
        };
        drop.portal_kind = portal_kind;
        drop.portal_charge_ticks = charge_ticks;
        if let Some(cd) = cooldown_ticks {
            drop.portal_cooldown_ticks = drop.portal_cooldown_ticks.max(cd);
        }
        true
    }

    /// Atomically migrates one `ItemDrop` from `src_world` to `dst_world`, validating
    /// `DropHandle` generation and destination `MAX_ACTIVE_DROPS_PER_WORLD` before removing
    /// the source entry.
    pub(crate) fn transfer_drop_between_worlds(
        &mut self,
        src_world: &MinecraftWorldId,
        handle: DropHandle,
        dst_world: &MinecraftWorldId,
        target_pos: Position,
        cooldown_ticks: u16,
        publisher: &mut IntentPublisher<'_>,
    ) -> Option<(DropHandle, u64, u64)> {
        let src_key = self
            .handle_buckets
            .read()
            .get(&(src_world.clone(), handle))
            .cloned()?;
        let dst_key = DropRegionKey::from_pos(dst_world.clone(), target_pos);

        if src_world == dst_world {
            if src_key == dst_key {
                let bucket = self.get_bucket(&src_key)?;
                let mut store = bucket.lock();
                let old_rid = store.get(handle)?.runtime_id;
                store.move_to(handle, target_pos);
                if let Some(drop) = store.get_mut(handle) {
                    drop.velocity = Velocity::default();
                    drop.sleeping = false;
                    drop.on_ground = false;
                    drop.portal_kind = None;
                    drop.portal_charge_ticks = 0;
                    drop.portal_cooldown_ticks = cooldown_ticks;
                    publisher.publish(MoveItemEntity {
                        world_id: src_world.clone(),
                        runtime_id: old_rid,
                        x: target_pos.x,
                        y: target_pos.y,
                        z: target_pos.z,
                        on_ground: false,
                    });
                }
                return Some((handle, old_rid, old_rid));
            }

            let src_bucket = self.get_bucket(&src_key)?;
            let mut moved = {
                let mut src_store = src_bucket.lock();
                src_store.remove(handle)?
            };
            let old_rid = moved.runtime_id;
            moved.position = target_pos;
            moved.velocity = Velocity::default();
            moved.sleeping = false;
            moved.on_ground = false;
            moved.portal_kind = None;
            moved.portal_charge_ticks = 0;
            moved.portal_cooldown_ticks = cooldown_ticks;

            let dst_bucket = self.get_or_create_bucket(dst_key.clone());
            let new_handle = {
                let mut dst_store = dst_bucket.lock();
                dst_store.allocate_preserved(moved)
            };
            {
                let mut hb = self.handle_buckets.write();
                hb.remove(&(src_world.clone(), handle));
                hb.insert((src_world.clone(), new_handle), dst_key.clone());
            }
            {
                let mut rb = self.runtime_buckets.write();
                rb.insert((src_world.clone(), old_rid), dst_key);
            }
            self.maybe_reap_empty_bucket(&src_key);
            publisher.publish(MoveItemEntity {
                world_id: src_world.clone(),
                runtime_id: old_rid,
                x: target_pos.x,
                y: target_pos.y,
                z: target_pos.z,
                on_ground: false,
            });
            return Some((new_handle, old_rid, old_rid));
        }

        if !self.try_reserve_world_drops(dst_world, 1) {
            return None;
        }
        let Some(src_bucket) = self.get_bucket(&src_key) else {
            self.release_world_drops(dst_world, 1);
            return None;
        };
        let old = {
            let mut src_store = src_bucket.lock();
            src_store.remove(handle)
        };
        let Some(old) = old else {
            self.release_world_drops(dst_world, 1);
            return None;
        };
        self.record_removed_batch(src_world, &[(handle, old.runtime_id)]);
        self.maybe_reap_empty_bucket(&src_key);

        let next_runtime_id = self.alloc_runtime_id();
        let dst_bucket = self.get_or_create_bucket(dst_key.clone());
        let inserted = {
            let mut dst_store = dst_bucket.lock();
            let inserted = dst_store.allocate(
                next_runtime_id,
                old.stack.clone(),
                target_pos,
                Velocity::default(),
            );
            if let Some(dst_drop) = dst_store.get_mut(inserted.handle) {
                dst_drop.age_ticks = old.age_ticks;
                dst_drop.pickup_delay = old.pickup_delay;
                dst_drop.portal_cooldown_ticks = cooldown_ticks;
                dst_drop.portal_kind = None;
                dst_drop.portal_charge_ticks = 0;
            }
            inserted
        };
        {
            let mut hb = self.handle_buckets.write();
            hb.insert((dst_world.clone(), inserted.handle), dst_key.clone());
        }
        {
            let mut rb = self.runtime_buckets.write();
            rb.insert((dst_world.clone(), next_runtime_id), dst_key);
        }

        publisher.publish(DespawnItemEntity {
            world_id: src_world.clone(),
            runtime_id: old.runtime_id,
        });
        publisher.publish(SpawnItemEntity {
            world_id: dst_world.clone(),
            runtime_id: next_runtime_id,
            x: target_pos.x,
            y: target_pos.y,
            z: target_pos.z,
            motion_x: 0.0,
            motion_y: 0.0,
            motion_z: 0.0,
            stack: old.stack,
        });

        Some((inserted.handle, old.runtime_id, next_runtime_id))
    }

    #[cfg(test)]
    pub(crate) fn set_first_pickup_delay_for_test(
        &self,
        world_id: &MinecraftWorldId,
        delay: u16,
    ) {
        let keys: Vec<DropRegionKey> = self
            .buckets
            .read()
            .keys()
            .filter(|k| k.world_id == *world_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(bucket) = self.get_bucket(&key) {
                let mut store = bucket.lock();
                if let Some(handle) = store.active_handles().first().copied() {
                    if let Some(drop) = store.get_mut(handle) {
                        drop.pickup_delay = delay;
                        return;
                    }
                }
            }
        }
        panic!("expected at least one active drop in world");
    }

    #[cfg(test)]
    pub(crate) fn first_drop_state_for_test(
        &self,
        world_id: &MinecraftWorldId,
    ) -> (Position, Velocity, bool) {
        let keys: Vec<DropRegionKey> = self
            .buckets
            .read()
            .keys()
            .filter(|k| k.world_id == *world_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(bucket) = self.get_bucket(&key) {
                let store = bucket.lock();
                if let Some(handle) = store.active_handles().first().copied() {
                    let drop = store.get(handle).unwrap();
                    return (drop.position, drop.velocity, drop.sleeping);
                }
            }
        }
        panic!("expected at least one active drop in world");
    }

    #[cfg(test)]
    pub(crate) fn find_runtime_id_for_item_for_test(
        &self,
        world_id: &MinecraftWorldId,
        item_runtime_id: u16,
    ) -> u64 {
        let keys: Vec<DropRegionKey> = self
            .buckets
            .read()
            .keys()
            .filter(|k| k.world_id == *world_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(bucket) = self.get_bucket(&key) {
                let store = bucket.lock();
                for handle in store.active_handles() {
                    if let Some(drop) = store.get(handle) {
                        if drop.stack.runtime_id == item_runtime_id {
                            return drop.runtime_id;
                        }
                    }
                }
            }
        }
        panic!("expected drop with item runtime_id {item_runtime_id}");
    }
}

/// Bounded read-only drop snapshot passed from `ItemDropStore` into `portal_transit_tick`.
#[derive(Clone, Debug)]
pub(crate) struct PortalDropCandidate {
    pub world_id: MinecraftWorldId,
    pub handle: DropHandle,
    pub position: Position,
    pub portal_kind: Option<std::sync::Arc<str>>,
    pub portal_charge_ticks: u16,
    pub portal_cooldown_ticks: u16,
}

impl RegionItemDropStore {
    /// Handles of drops in cells overlapped by an AABB (pickup candidates).
    fn handles_in_box(&self, box_: &Aabb) -> Vec<DropHandle> {
        let min_cell = CellKey {
            x: (box_.min_x / CELL_SIZE).floor() as i32,
            y: (box_.min_y / CELL_SIZE).floor() as i32,
            z: (box_.min_z / CELL_SIZE).floor() as i32,
        };
        let max_cell = CellKey {
            x: (box_.max_x / CELL_SIZE).floor() as i32,
            y: (box_.max_y / CELL_SIZE).floor() as i32,
            z: (box_.max_z / CELL_SIZE).floor() as i32,
        };
        let mut handles = Vec::new();
        for x in min_cell.x..=max_cell.x {
            for y in min_cell.y..=max_cell.y {
                for z in min_cell.z..=max_cell.z {
                    if let Some(cell_handles) = self.by_cell.get(&CellKey { x, y, z }) {
                        handles.extend(cell_handles.iter().copied());
                    }
                }
            }
        }
        handles
    }
}

/// Read-only capability & fluid snapshot lookup passed into drop physics.
#[derive(Clone, Copy, Default)]
pub struct BlockSolidFluidLookup<'a> {
    pub block_registry: Option<&'a sc_block::registry::BlockStateRegistry>,
    pub snapshot: Option<&'a sc_block::block_json::BlockJsonSnapshot>,
    pub flags: Option<&'a sc_block::state::BlockComponentFlags>,
    pub item_components: Option<&'a sc_packloader::item::ItemComponentTable>,
}

fn drop_destroyed_by_hazard(
    manager: Option<&MinecraftWorldManager>,
    lookup: &BlockSolidFluidLookup<'_>,
    world_id: &MinecraftWorldId,
    item_runtime_id: u16,
    pos: Position,
) -> bool {
    if lookup
        .item_components
        .is_some_and(|table| table.is_fire_resistant(item_runtime_id))
    {
        return false;
    }
    let (Some(manager), Some(registry), Some(snapshot), Some(flags_table)) = (
        manager,
        lookup.block_registry,
        lookup.snapshot,
        lookup.flags,
    ) else {
        return false;
    };
    if flags_table.is_empty() {
        return false;
    }
    let Some(mc_world) = manager.get_world(world_id) else {
        return false;
    };
    let drop_aabb = Aabb {
        min_x: pos.x - 0.125,
        min_y: pos.y - 0.125,
        min_z: pos.z - 0.125,
        max_x: pos.x + 0.125,
        max_y: pos.y + 0.125,
        max_z: pos.z + 0.125,
    };
    crate::damage::hazard::scan_hazard_contacts(&mc_world, registry, flags_table, snapshot, &drop_aabb)
        .into_iter()
        .any(|contact| contact.hazard.destroy_items)
}

fn fluid_current_at(
    manager: Option<&MinecraftWorldManager>,
    lookup: &BlockSolidFluidLookup<'_>,
    world_id: &MinecraftWorldId,
    position: Position,
) -> Option<[f32; 3]> {
    let (Some(manager), Some(registry), Some(snapshot), Some(flags_table)) = (
        manager,
        lookup.block_registry,
        lookup.snapshot,
        lookup.flags,
    ) else {
        return None;
    };
    if flags_table.is_empty() {
        return None;
    }
    let world = manager.get_world(world_id)?;
    let view = crate::block::update::CachedMinecraftWorldView::new(world);
    let pos = sc_block::position::BlockPosition::from_float(position.x, position.y, position.z);
    let _ = crate::block::update::fluid::effective_fluid_at(
        &view,
        registry,
        snapshot,
        flags_table,
        pos,
    )?;
    Some(crate::block::update::fluid::flow_velocity_at(
        &view,
        registry,
        snapshot,
        flags_table,
        pos,
    ))
}

#[allow(dead_code)]
fn cell_is_solid(
    manager: Option<&MinecraftWorldManager>,
    world_id: &MinecraftWorldId,
    bx: i32,
    by: i32,
    bz: i32,
) -> bool {
    cell_is_solid_with(
        manager,
        &BlockSolidFluidLookup::default(),
        world_id,
        bx,
        by,
        bz,
    )
}

fn cell_is_solid_with(
    manager: Option<&MinecraftWorldManager>,
    lookup: &BlockSolidFluidLookup<'_>,
    world_id: &MinecraftWorldId,
    bx: i32,
    by: i32,
    bz: i32,
) -> bool {
    let Some(manager) = manager else {
        return false;
    };
    let Some(world) = manager.get_world(world_id) else {
        return false;
    };
    let key = sc_world::storage::ChunkKey::new(
        world.storage_dimension_id(),
        sc_world::chunk::ChunkPosition::from_world(bx, bz),
    );
    let Some(column) = world.chunk_provider.cached_chunk(key) else {
        return false;
    };
    let chunk = column.read();
    let lx = bx.rem_euclid(16) as u8;
    let lz = bz.rem_euclid(16) as u8;
    let Some(runtime_id) = chunk.block_at(lx, by, lz) else {
        return false;
    };
    if runtime_id.0 == sc_world::block_dictionary::air_runtime_id() {
        return false;
    }
    if let (Some(registry), Some(flags_table)) = (lookup.block_registry, lookup.flags) {
        return BlockCapabilities::new(registry, flags_table)
            .is_solid_collision(runtime_id)
            .unwrap_or(true);
    }
    true
}

/// Highest supporting block top at or below the position (up to 2 cells
/// down). `None` means free fall (or unloaded columns, which count as air).
fn support_top_below_with(
    manager: Option<&MinecraftWorldManager>,
    lookup: &BlockSolidFluidLookup<'_>,
    world_id: &MinecraftWorldId,
    x: f32,
    y: f32,
    z: f32,
) -> Option<f32> {
    let base_y = (y - 0.2).floor() as i32;
    for offset in 0..3 {
        let by = base_y - offset;
        if cell_is_solid_with(
            manager,
            lookup,
            world_id,
            x.floor() as i32,
            by,
            z.floor() as i32,
        ) {
            return Some(by as f32 + 1.0);
        }
    }
    None
}

/// Pop a drop out of a solid cell to the first air cell above (up to
/// [`EJECT_SCAN_HEIGHT`]), keeping x/z and centering on the freed cell.
fn eject_up_to_air_with(
    manager: Option<&MinecraftWorldManager>,
    lookup: &BlockSolidFluidLookup<'_>,
    world_id: &MinecraftWorldId,
    position: Position,
) -> Option<Position> {
    let bx = position.x.floor() as i32;
    let by = position.y.floor() as i32;
    let bz = position.z.floor() as i32;
    for dy in 1..=EJECT_SCAN_HEIGHT {
        if !cell_is_solid_with(manager, lookup, world_id, bx, by + dy, bz) {
            return Some(Position::new(
                position.x,
                (by + dy) as f32 + 0.5,
                position.z,
            ));
        }
    }
    None
}

/// Update all ordinary drops. The store, not an async task per item, owns the
/// tick and can later be invoked by a region owner for its local cells.
pub fn item_drop_tick(
    world: sc_ecs::world::World,
    _store: sc_ecs::params::resource::ResMut<ItemDropStore>,
    _registry: sc_ecs::params::resource::Res<ItemRegistry>,
    mut outbox: sc_ecs::params::resource::ResMut<NetworkOutbox>,
) {
    drop(_store);
    drop(_registry);
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_faults(faults.as_deref_mut());
    item_drop_tick_in_region(&world, None, &mut publisher);
}

/// 供 `BoundedRegionScheduler` 与兼容模式复用的区域过滤版掉落物物理 tick：
/// - `region = Some(r)` 时仅持 `ItemDropStore` 读锁并发步进该区域的掉落分片；
/// - `region = None` 时按全桶兼容顺序步进。
pub fn item_drop_tick_in_region(
    world: &sc_ecs::world::World,
    region: Option<RegionId>,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(store) = world.get_resource::<ItemDropStore>() else {
        return;
    };
    let Some(registry) = world.get_resource::<ItemRegistry>() else {
        return;
    };
    let manager = world.get_resource::<MinecraftWorldManager>();
    let block_registry = world.get_resource::<sc_block::registry::BlockStateRegistry>();
    let json_registry = world.get_resource::<sc_block::block_json::BlockJsonRegistry>();
    let flags_table = world.get_resource::<sc_block::state::BlockComponentFlags>();
    let item_components = world.get_resource::<sc_packloader::item::ItemComponentTable>();
    let snapshot_arc = json_registry.as_ref().and_then(|r| r.get());
    let lookup = BlockSolidFluidLookup {
        block_registry: block_registry.as_deref(),
        snapshot: snapshot_arc.as_deref(),
        flags: flags_table.as_deref(),
        item_components: item_components.as_deref(),
    };
    if let Some(region) = region {
        let Some(map) = world.get_resource::<GameWorldMap>() else {
            return;
        };
        let Some(entry) = map.get(&region.world) else {
            return;
        };
        let key = DropRegionKey::from_region_id(entry.minecraft_world_id.clone(), region);
        store.tick_region(key, manager.as_deref(), lookup, &registry, publisher);
    } else {
        store.tick_with_blocks_concurrent(manager.as_deref(), lookup, &registry, publisher);
    }
}

/// Pickup check for non-spectator players every tick.
pub fn item_pickup_tick(
    world: sc_ecs::world::World,
    _store: sc_ecs::params::resource::ResMut<ItemDropStore>,
    _registry: sc_ecs::params::resource::Res<ItemRegistry>,
    mut outbox: sc_ecs::params::resource::ResMut<NetworkOutbox>,
    mut pending_resync: sc_ecs::params::resource::ResMut<PendingInventoryResync>,
) {
    drop(_store);
    drop(_registry);
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .with_pending_resync(&mut pending_resync)
        .maybe_with_faults(faults.as_deref_mut());
    item_pickup_tick_in_region(&world, None, &mut publisher);
}

/// 供 `BoundedRegionScheduler` 与兼容模式复用的区域过滤版拾取检查：
/// 仅检查当前归属 `region` 的玩家实体；边界玩家通过 [`ItemDropStore::try_pickup_concurrent`]
/// 自动探测 1..=4 个相邻掉落分片，无需持跨区双锁。
pub fn item_pickup_tick_in_region(
    world: &sc_ecs::world::World,
    region: Option<RegionId>,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(store) = world.get_resource::<ItemDropStore>() else {
        return;
    };
    let Some(registry) = world.get_resource::<ItemRegistry>() else {
        return;
    };
    for entity in entities_in_region::<sc_utils::game::client::MinecraftClient>(world, region) {
        let Some(client) = world.get_component::<sc_utils::game::client::MinecraftClient>(&entity)
        else {
            continue;
        };
        let (creative, spectator) = {
            let data = client.data.read();
            (data.gamemode.is_creative(), data.gamemode.is_spectator())
        };
        // Spectators never pick up.
        if spectator {
            continue;
        }
        let Some(transform) = world.get_component::<sc_entity::motion::Transform>(&entity) else {
            continue;
        };
        let position = {
            let data = transform.read();
            data.position
        };
        let Some(entity_id) = world.get_component::<sc_entity::MinecraftEntityId>(&entity) else {
            continue;
        };
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&entity) else {
            continue;
        };
        let Some(inventory) = world.get_component::<PlayerInventory>(&entity) else {
            continue;
        };
        // Player box grown by (1, 0.5, 1).
        let physics = world
            .get_component::<sc_entity::motion::PhysicsBody>(&entity)
            .map(|body| body.as_ref().clone())
            .unwrap_or_else(sc_entity::motion::PhysicsBody::player);
        let player_box = physics.aabb.at(position.x, position.y, position.z);
        let grown = Aabb {
            min_x: player_box.min_x - 1.0,
            min_y: player_box.min_y - 0.5,
            min_z: player_box.min_z - 1.0,
            max_x: player_box.max_x + 1.0,
            max_y: player_box.max_y + 0.5,
            max_z: player_box.max_z + 1.0,
        };
        // Pickup changes advance the authoritative revision.
        let before = inventory.snapshot();
        store.try_pickup_concurrent(
            world_id.as_ref(),
            entity_id.0,
            &grown,
            inventory.as_ref(),
            creative,
            &registry,
            publisher,
        );
        if inventory.snapshot() != before {
            crate::inventory::crafting::bump_inventory_revision(world, &entity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetworkIntent;
    use sc_item::ItemDefinition;

    fn registry(max_stack: u16) -> ItemRegistry {
        let registry = ItemRegistry::new();
        registry.upsert(ItemDefinition::new(1, "minecraft:stone").max_stack_size(max_stack));
        registry
    }

    fn resting(store: &mut RegionItemDropStore, handle: DropHandle) {
        if let Some(drop) = store.get_mut(handle) {
            drop.on_ground = true;
            drop.sleeping = true;
            drop.age_ticks = MERGE_INTERVAL_TICKS;
            drop.pickup_delay = 0;
        }
    }

    #[test]
    fn handles_recycle_with_generation_change() {
        let mut store = RegionItemDropStore::default();
        let first = store.allocate(
            1,
            ItemStack::new(1, 1),
            Position::new(0.0, 0.0, 0.0),
            Velocity::default(),
        );
        let first_handle = first.handle;
        assert!(store.remove(first_handle).is_some());
        let second = store.allocate(
            2,
            ItemStack::new(1, 1),
            Position::new(0.0, 0.0, 0.0),
            Velocity::default(),
        );
        assert_eq!(first_handle.slot, second.handle.slot);
        assert_ne!(first_handle.generation, second.handle.generation);
        assert!(store.get(first_handle).is_none());
        assert!(store.get(second.handle).is_some());
    }

    #[test]
    fn merge_absorbs_neighbor_and_updates_stack_size() {
        let mut store = RegionItemDropStore::default();
        let a = store.allocate(
            10,
            ItemStack::new(1, 1),
            Position::new(0.0, 64.0, 0.0),
            Velocity::default(),
        );
        let b = store.allocate(
            11,
            ItemStack::new(1, 2),
            Position::new(1.0, 64.0, 0.0),
            Velocity::default(),
        );
        resting(&mut store, a.handle);
        resting(&mut store, b.handle);

        let registry = registry(64);
        let mut outbox = NetworkOutbox::default();
        merge_pass(
            &mut store,
            &MinecraftWorldId::random(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );

        // Survivors keep runtime id and position with a merged count of 3.
        let survivor = store.get(a.handle).expect("survivor kept");
        assert_eq!(survivor.runtime_id, 10);
        assert_eq!(survivor.stack.count, 3);
        assert_eq!(survivor.position, Position::new(0.0, 64.0, 0.0));
        assert!(store.get(b.handle).is_none());

        let intents = outbox.drain();
        assert!(matches!(
            intents[0],
            NetworkIntent::DespawnItemEntity(ref p) if p.runtime_id == 11
        ));
        assert!(matches!(
            intents[1],
            NetworkIntent::UpdateItemStackSize(ref p) if p.runtime_id == 10 && p.count == 3
        ));
    }

    #[test]
    fn merge_skips_when_total_exceeds_max_stack() {
        let mut store = RegionItemDropStore::default();
        let a = store.allocate(
            10,
            ItemStack::new(1, 2),
            Position::new(0.0, 64.0, 0.0),
            Velocity::default(),
        );
        let b = store.allocate(
            11,
            ItemStack::new(1, 2),
            Position::new(0.5, 64.0, 0.0),
            Velocity::default(),
        );
        resting(&mut store, a.handle);
        resting(&mut store, b.handle);

        // max stack = 3: 2 + 2 = 4 > 3 skips partial merge.
        let registry = registry(3);
        let mut outbox = NetworkOutbox::default();
        merge_pass(
            &mut store,
            &MinecraftWorldId::random(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );

        assert!(store.get(a.handle).is_some());
        assert!(store.get(b.handle).is_some());
        assert!(outbox.drain().is_empty());
    }

    #[test]
    fn merge_requires_on_ground_and_interval() {
        let mut store = RegionItemDropStore::default();
        let a = store.allocate(
            10,
            ItemStack::new(1, 1),
            Position::new(0.0, 64.0, 0.0),
            Velocity::default(),
        );
        let b = store.allocate(
            11,
            ItemStack::new(1, 1),
            Position::new(0.2, 64.0, 0.2),
            Velocity::default(),
        );
        // One landed drop at age 61 (off the 60 multiple); other airborne.
        resting(&mut store, a.handle);
        if let Some(drop) = store.get_mut(a.handle) {
            drop.age_ticks = MERGE_INTERVAL_TICKS + 1;
        }

        let registry = registry(64);
        let mut outbox = NetworkOutbox::default();
        merge_pass(
            &mut store,
            &MinecraftWorldId::random(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        assert!(store.get(a.handle).is_some());
        assert!(store.get(b.handle).is_some());

        // Both landed with b at a 60 multiple merges (b absorbs a;
        // each drop initiates independently, survivor varies).
        resting(&mut store, b.handle);
        merge_pass(
            &mut store,
            &MinecraftWorldId::random(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        let survivors: Vec<_> = [a.handle, b.handle]
            .into_iter()
            .filter(|handle| store.get(*handle).is_some())
            .collect();
        assert_eq!(survivors.len(), 1);
        assert_eq!(store.get(survivors[0]).unwrap().stack.count, 2);
    }

    #[test]
    fn spawn_does_not_merge_and_splits_by_max_stack() {
        let mut drops = ItemDropStore::default();
        let registry = registry(2);
        let mut outbox = NetworkOutbox::default();
        drops.spawn(
            MinecraftWorldId::random(),
            ItemStack::new(1, 5),
            Position::new(0.0, 64.0, 0.0),
            Velocity::default(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        // max stack 2: 5 splits into 3 groups; no spawn-time merge.
        assert_eq!(drops.active_count(), 3);
        let spawn_intents = outbox
            .drain()
            .into_iter()
            .filter(|intent| matches!(intent, NetworkIntent::SpawnItemEntity(_)))
            .count();
        assert_eq!(spawn_intents, 3);
    }

    #[test]
    fn try_pickup_collects_drop_into_inventory() {
        let world_id = MinecraftWorldId::random();
        let mut drops = ItemDropStore::default();
        let registry = registry(64);
        let mut outbox = NetworkOutbox::default();
        drops.spawn(
            world_id.clone(),
            ItemStack::new(1, 3),
            Position::new(0.5, 64.5, 0.5),
            Velocity::default(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        outbox.drain();
        // Skip the initial pickup delay.
        drops.set_first_pickup_delay_for_test(&world_id, 0);

        // Player box grown: x/z +-1.3, y -0.5..+2.3.
        let box_ = Aabb {
            min_x: -1.3,
            min_y: 63.5,
            min_z: -1.3,
            max_x: 1.3,
            max_y: 66.3,
            max_z: 1.3,
        };
        let inventory = PlayerInventory::new(36);
        drops.try_pickup(
            &world_id,
            7,
            &box_,
            &inventory,
            false,
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        assert_eq!(drops.active_count(), 0);
        assert_eq!(inventory.get(0).map(|stack| stack.count), Some(3));

        let intents = outbox.drain();
        assert!(matches!(
            intents[0],
            NetworkIntent::TakeItemEntity(ref p) if p.target_entity_id == 7
        ));
        // Slot sync after bag insert (slot 0 emits an intent).
        assert!(matches!(
            intents[1],
            NetworkIntent::UpdateInventorySlot(ref p) if p.entity_id == 7 && p.slot == 0
        ));
        // Close syncs after pickup: TakeItem, sendSlot, RemoveEntity.
        assert!(matches!(
            intents[2],
            NetworkIntent::DespawnItemEntity(ref p) if p.runtime_id == 1_000_001
        ));
        assert_eq!(intents.len(), 3);
        // Removed right after pickup: gone from queries, nothing to pick.
        assert!(!drops.contains(&world_id, 1_000_001));
        let second_inventory = PlayerInventory::new(36);
        drops.try_pickup(
            &world_id,
            7,
            &box_,
            &second_inventory,
            false,
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        assert!(second_inventory
            .get(0)
            .is_some_and(|stack| stack.count == 0));
        assert!(outbox.drain().is_empty());
    }

    #[test]
    fn try_pickup_respects_delay_and_full_inventory() {
        let world_id = MinecraftWorldId::random();
        let registry = registry(64);
        let mut drops = ItemDropStore::default();
        let mut outbox = NetworkOutbox::default();
        drops.spawn(
            world_id.clone(),
            ItemStack::new(1, 2),
            Position::new(0.5, 64.5, 0.5),
            Velocity::default(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        outbox.drain();
        let box_ = Aabb {
            min_x: -1.3,
            min_y: 63.5,
            min_z: -1.3,
            max_x: 1.3,
            max_y: 66.3,
            max_z: 1.3,
        };

        // pickupDelay (10 ticks) not yet reached: no pickup.
        let inventory = PlayerInventory::new(36);
        drops.try_pickup(
            &world_id,
            7,
            &box_,
            &inventory,
            false,
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        assert_eq!(drops.active_count(), 1);
        assert!(outbox.drain().is_empty());

        // Delay expired but the bag is full: no pickup.
        drops.set_first_pickup_delay_for_test(&world_id, 0);
        let small = PlayerInventory::new(1);
        small.set(0, ItemStack::new(2, 2));
        drops.try_pickup(
            &world_id,
            7,
            &box_,
            &small,
            false,
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        assert_eq!(drops.active_count(), 1);
        assert!(outbox.drain().is_empty());

        // Creative mode skips the capacity check: pickup succeeds.
        drops.try_pickup(
            &world_id,
            7,
            &box_,
            &small,
            true,
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        assert_eq!(drops.active_count(), 0);
    }

    /// One-column test world: floor at y=64 plus caller-supplied solids,
    /// returning the store world id, the manager-backed tick inputs and the
    /// shared chunk column for block edits between ticks.
    fn physics_world(
        solids: &[(i32, i32, i32)],
    ) -> (
        MinecraftWorldId,
        MinecraftWorldManager,
        std::sync::Arc<sc_world::storage::ChunkColumn>,
        ItemRegistry,
    ) {
        use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
        use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
        let provider = WorldChunkProvider::new(std::sync::Arc::new(EmptyWorldStorage));
        let column = provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
            .unwrap();
        {
            let mut chunk = column.write();
            for x in -1..3 {
                chunk.set_block_at(0, x as u8, 64, 0, BlockRuntimeId(32000));
            }
            for (x, y, z) in solids {
                chunk.set_block_at(0, *x as u8, *y, *z as u8, BlockRuntimeId(32000));
            }
        }
        let mut manager = MinecraftWorldManager::new();
        let world_id = manager.push_world(
            sc_utils::world::r#type::WorldType::Overworld,
            sc_world::world::MinecraftWorld::new(
                MinecraftWorldId::random(),
                "test".into(),
                std::path::PathBuf::new(),
                sc_utils::world::data::MinecraftWorldData {
                    world_type: Some(sc_utils::world::r#type::WorldType::Overworld),
                    ..Default::default()
                },
                provider,
            ),
        );
        (world_id, manager, column, registry(64))
    }

    fn tick_once(
        drops: &mut ItemDropStore,
        manager: &MinecraftWorldManager,
        registry: &ItemRegistry,
        outbox: &mut NetworkOutbox,
    ) {
        drops.tick(
            Some(manager),
            registry,
            &mut IntentPublisher::new(outbox),
        );
    }

    fn drop_state(
        drops: &ItemDropStore,
        world_id: &MinecraftWorldId,
    ) -> (Position, Velocity, bool) {
        drops.first_drop_state_for_test(world_id)
    }

    #[test]
    fn drop_stops_at_wall_instead_of_phasing() {
        let (world_id, manager, _column, registry) = physics_world(&[(1, 65, 0)]);
        let mut drops = ItemDropStore::default();
        let mut outbox = NetworkOutbox::default();
        drops.spawn(
            world_id.clone(),
            ItemStack::new(1, 1),
            Position::new(0.5, 65.15, 0.5),
            Velocity::new(0.5, 0.0, 0.0),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        for _ in 0..3 {
            tick_once(&mut drops, &manager, &registry, &mut outbox);
        }
        let (pos, vel, _) = drop_state(&drops, &world_id);
        // Never entered the wall cell (x=1); horizontal motion died there.
        // (Landing on the floor and sleeping is fine.)
        assert!(pos.x < 1.0, "phased into wall: {pos:?}");
        assert_eq!(vel.x, 0.0);
    }

    #[test]
    fn drop_ejects_when_starting_inside_solid() {
        let (world_id, manager, _column, registry) =
            physics_world(&[(0, 65, 0), (0, 66, 0)]);
        let mut drops = ItemDropStore::default();
        let mut outbox = NetworkOutbox::default();
        drops.spawn(
            world_id.clone(),
            ItemStack::new(1, 1),
            Position::new(0.5, 65.2, 0.5),
            Velocity::default(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        tick_once(&mut drops, &manager, &registry, &mut outbox);
        let (pos, _, sleeping) = drop_state(&drops, &world_id);
        // Popped above the 2-high solid column, awake and falling.
        assert!(pos.y > 67.0, "still entombed: {pos:?}");
        assert!(!sleeping);
    }

    #[test]
    fn sleeping_drop_wakes_when_support_is_broken() {
        use sc_world::chunk::BlockRuntimeId;
        let (world_id, manager, column, registry) = physics_world(&[]);
        let mut drops = ItemDropStore::default();
        let mut outbox = NetworkOutbox::default();
        drops.spawn(
            world_id.clone(),
            ItemStack::new(1, 1),
            Position::new(0.5, 66.0, 0.5),
            Velocity::default(),
            &registry,
            &mut IntentPublisher::new(&mut outbox),
        );
        for _ in 0..30 {
            tick_once(&mut drops, &manager, &registry, &mut outbox);
        }
        let (landed, _, sleeping) = drop_state(&drops, &world_id);
        assert!(sleeping, "never landed");
        assert!(
            (landed.y - 65.15).abs() < 1e-4,
            "rest height off support top: {landed:?}"
        );
        // Break the floor: the drop must wake instead of floating.
        column.write().set_block_at(
            0,
            0,
            64,
            0,
            BlockRuntimeId(sc_world::block_dictionary::air_runtime_id()),
        );
        tick_once(&mut drops, &manager, &registry, &mut outbox);
        let (_, _, sleeping) = drop_state(&drops, &world_id);
        assert!(!sleeping, "sleeps floating over broken support");
    }

    #[test]
    fn drop_is_destroyed_in_lava_unless_fire_resistant() {
        use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
        use sc_block::registry::BlockStateRegistry;
        use sc_block::state::BlockComponentFlags;
        use sc_packloader::block::{
            fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
        };
        use sc_packloader::item::{ItemComponentTable, ItemComponents};
        use sc_world::chunk::BlockRuntimeId;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let air = (
            "blocks/minecraft/air.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:air", "states": {}},
                    "components": {"sc:replaceable": true},
                    "sc:protocol_runtime_ids": [0]
                }
            }"#,
        );
        let lava = (
            "blocks/minecraft/lava.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:lava", "states": {}},
                    "components": {
                        "sc:replaceable": true,
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:hazard": {
                            "trigger": "inside",
                            "aabb_inset": 0.001,
                            "damage": {"amount": 4.0, "cause": "lava"},
                            "ignite": {"ticks": 300},
                            "destroy_items": true
                        }
                    },
                    "sc:protocol_runtime_ids": [10]
                }
            }"#,
        );
        let mut refs = [
            (air.0, air.1.as_bytes()),
            (lava.0, lava.1.as_bytes()),
        ];
        refs.sort_by(|a, b| a.0.cmp(b.0));
        let files = refs
            .iter()
            .map(|(p, b)| parse_block_file("test", p, b).unwrap())
            .collect();
        let bundle = BlockJsonBundle {
            schema_version: 1,
            network_id_mode: "hashed".to_string(),
            fingerprint: fingerprint_bundle(&refs, "hashed"),
            files,
            loot_tables: BTreeMap::new(),
        };
        let (snap, _) =
            compile_bundle(&bundle, "test", &BlockBundleBudgets::default(), &|_| None, &|_| true)
                .unwrap();
        let block_reg = BlockStateRegistry::from_block_snapshot(&snap);
        let mut flags_table = BlockComponentFlags::default();
        flags_table.build_from_snapshot(&snap);
        let json_reg = BlockJsonRegistry::new();
        json_reg.publish(Arc::new(snap));
        let snap_arc = json_reg.get().unwrap();

        let (world_id, manager, column, _) = physics_world(&[]);
        let item_reg = ItemRegistry::new();
        let _ = item_reg.register(ItemDefinition::new(1, "minecraft:oak_planks"));
        let _ = item_reg.register(ItemDefinition::new(2, "minecraft:netherite_ingot"));

        let mut item_components = ItemComponentTable::new();
        let netherite_comps: ItemComponents =
            serde_json::from_value(serde_json::json!({ "minecraft:fire_resistant": { "value": true } }))
                .unwrap();
        item_components.insert(2, netherite_comps);

        let lava_hash = BlockRuntimeId(
            snap_arc
                .state(snap_arc.type_by_identifier("minecraft:lava").unwrap().default_state)
                .unwrap()
                .hash,
        );
        column.write().set_block_at(0, 0, 65, 0, lava_hash);

        let mut drops = ItemDropStore::default();
        let mut outbox = NetworkOutbox::default();
        let flammable = drops.spawn(
            world_id.clone(),
            ItemStack::new(1, 1),
            Position::new(0.5, 65.5, 0.5),
            Velocity::default(),
            &item_reg,
            &mut IntentPublisher::new(&mut outbox),
        );
        let flammable_id = drops.find_runtime_id_for_item_for_test(&world_id, 1);
        let _fireproof = drops.spawn(
            world_id.clone(),
            ItemStack::new(2, 1),
            Position::new(0.5, 65.5, 0.5),
            Velocity::default(),
            &item_reg,
            &mut IntentPublisher::new(&mut outbox),
        );
        let fireproof_id = drops.find_runtime_id_for_item_for_test(&world_id, 2);
        let _ = flammable;
        let _ = outbox.drain();

        let lookup = BlockSolidFluidLookup {
            block_registry: Some(&block_reg),
            snapshot: Some(&snap_arc),
            flags: Some(&flags_table),
            item_components: Some(&item_components),
        };
        drops.tick_with_blocks(
            Some(&manager),
            lookup,
            &item_reg,
            &mut IntentPublisher::new(&mut outbox),
        );

        assert!(!drops.contains(&world_id, flammable_id));
        assert!(drops.contains(&world_id, fireproof_id));
        let intents = outbox.drain();
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::DespawnItemEntity(DespawnItemEntity { runtime_id, .. })
            if *runtime_id == flammable_id
        )));
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::PlaySound(PlaySound {
                cue: SoundCue::Fizz,
                ..
            })
        )));
    }
}
