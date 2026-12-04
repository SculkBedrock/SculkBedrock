//! 区域化并行 tick 域。
//!
//! 一个 `World` 的实体被划分到各区域并行 tick：
//! - [`Region`]`<R>` / [`RegionSlot`]`<R>`：区域状态容器（R = 区域 id 类型）；
//! - [`RegionHub`]`<R>`：区域注册表（Resource，拆为 per-region mailbox 避免全图写锁争用）；
//! - [`EntityRegion`]`<R>`：成员组件（哪个区域线程 tick 该实体）；
//! - [`BoundedRegionScheduler`]`<R>`：有界工作线程池调度器（单区域不重入）；
//! - [`RegionDriver`]`<R>`：固定步长驱动（保留用于 demo/测试）。
//!
//! 跨区域移动交接 [`EntityRegion`]（tick 所有权），实体本身不移动。
//!
//! Regionized parallel tick domains: entities of one `World` are partitioned
//! into regions and ticked in parallel.

use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::component::Component;
use crate::entity::EntityId;
use crate::resource::{cached_resource_id_for, Resource, ResourceId};
use crate::world::World;
use sc_log::t_log;

/// 单个区域 inbound 迁移队列上限。
///
/// Maximum queued inbound migrations per region mailbox.
pub const MAX_REGION_INBOUND_MAILBOX: usize = 4096;

/// 区域运行状态。
///
/// Region running state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RegionStatus {
    /// 参与 tick。
    ///
    /// Takes part in ticking.
    Running = 0,
    /// 暂停（传送/存档中）；跳过 tick。
    ///
    /// Paused (teleporting/saving); skips ticking.
    Paused = 1,
    /// 卸载中（实体迁移/刷盘后从 hub 移除）。
    ///
    /// Unloading (removed from the hub after entity migration/flush).
    Unloading = 2,
}

impl RegionStatus {
    #[inline]
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Running,
            1 => Self::Paused,
            _ => Self::Unloading,
        }
    }
}

/// 区域状态快照容器（向后兼容旧查询接口）。
///
/// Region state container snapshot.
#[derive(Clone, Debug)]
pub struct Region<R: Copy + Send + Sync + 'static> {
    /// 区域 id。
    pub id: R,
    /// 运行状态。
    pub status: RegionStatus,
    /// 本区域已执行的 tick 数。
    pub tick: u64,
    /// 当前排队长度。
    pub inbound: Vec<MigrationRequest<R>>,
}

impl<R: Copy + Send + Sync + 'static> Region<R> {
    /// 以指定 id 创建运行中的区域。
    pub fn new(id: R) -> Self {
        Self {
            id,
            status: RegionStatus::Running,
            tick: 0,
            inbound: Vec::new(),
        }
    }
}

/// 每个区域的独立状态槽与有界邮箱：仅持有该区域的局部锁，避免全区竞争。
///
/// Per-region state slot & bounded inbound mailbox; locking one slot never contends
/// with independent regions.
#[derive(Debug)]
pub struct RegionSlot<R: Copy + Send + Sync + 'static> {
    pub id: R,
    status: AtomicU8,
    epoch: AtomicU64,
    tick: AtomicU64,
    inbound: Mutex<VecDeque<MigrationRequest<R>>>,
}

impl<R: Copy + Send + Sync + 'static> RegionSlot<R> {
    pub fn new(id: R) -> Self {
        Self {
            id,
            status: AtomicU8::new(RegionStatus::Running as u8),
            epoch: AtomicU64::new(1),
            tick: AtomicU64::new(0),
            inbound: Mutex::new(VecDeque::new()),
        }
    }

    #[inline]
    pub fn status(&self) -> RegionStatus {
        RegionStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    #[inline]
    pub fn set_status(&self, status: RegionStatus) {
        self.status.store(status as u8, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    #[inline]
    pub fn tick(&self) -> u64 {
        self.tick.load(Ordering::Acquire)
    }

    #[inline]
    pub fn advance_tick(&self) -> u64 {
        self.tick.fetch_add(1, Ordering::AcqRel) + 1
    }

    #[inline]
    pub fn inbound_len(&self) -> usize {
        self.inbound.lock().len()
    }

    pub fn try_push_inbound(&self, req: MigrationRequest<R>) -> bool {
        if self.status() != RegionStatus::Running {
            return false;
        }
        let mut q = self.inbound.lock();
        if self.status() != RegionStatus::Running || q.len() >= MAX_REGION_INBOUND_MAILBOX {
            return false;
        }
        q.push_back(req);
        true
    }

    pub fn drain_inbound(&self) -> Vec<MigrationRequest<R>> {
        let mut q = self.inbound.lock();
        q.drain(..).collect()
    }

    pub fn retain_inbound<F: FnMut(&MigrationRequest<R>) -> bool>(&self, mut f: F) {
        self.inbound.lock().retain(|req| f(req));
    }
}

/// 区域迁移请求（按值传递，经目标区域 inbound 队列投递）。
///
/// Region migration request (by value, delivered through the target region inbound queue).
#[derive(Clone, Debug)]
pub struct MigrationRequest<R: Copy + Send + Sync + 'static> {
    /// 被迁移的实体。
    pub entity: EntityId,
    /// 来源区域。
    pub from: R,
    /// 目标区域。
    pub to: R,
}

/// 迁入中标记（显式过渡态）：实体已从来源区域摘除，但尚未挂到目标区域。
///
/// In-migration marker (explicit transitional state): the entity has been
/// detached from its source region but not yet attached to the target.
///
/// 此期间实体没有 `EntityRegion`，因此没有区域会 tick 它。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Migrating<R: Copy + Send + Sync + 'static>(pub R);

impl<R: Copy + Send + Sync + 'static> Component for Migrating<R> {
    fn name() -> String {
        format!("Migrating<{}>", std::any::type_name::<R>())
    }
}

/// 区域注册表（Resource，挂载在被分区的 World 上）。
///
/// 内部使用 `RwLock<HashMap<R, Arc<RegionSlot<R>>>>` 与独立 `pending_migrations` 互斥锁：
/// 正常 tick 仅持读锁取目标槽位并操作其独立队列，消除跨区域单锁串行瓶颈。
#[derive(Debug)]
pub struct RegionHub<R: Copy + Send + Sync + 'static> {
    /// id 到独立区域槽位的映射（读多写少）。
    regions: RwLock<HashMap<R, Arc<RegionSlot<R>>>>,
    /// 进行中的迁移（实体 -> 迁移信息，用于超时恢复）。
    pending_migrations: Mutex<HashMap<EntityId, PendingMigration<R>>>,
}

/// 进行中的迁移记录（用于超时恢复）。
#[derive(Clone, Debug)]
struct PendingMigration<R: Copy + Send + Sync + 'static> {
    from: R,
    to: R,
    started_at: Instant,
}

impl<R: Copy + Send + Sync + Eq + Hash + 'static> Default for RegionHub<R> {
    fn default() -> Self {
        Self {
            regions: RwLock::new(HashMap::new()),
            pending_migrations: Mutex::new(HashMap::new()),
        }
    }
}

// Generic resource: hand-written Resource impl (the derive macro has no generic support).
impl<R: Copy + Send + Sync + Eq + Hash + 'static> Resource for RegionHub<R> {
    fn resource_id() -> ResourceId {
        cached_resource_id_for::<Self>(|| {
            format!(
                "RegionHub{{pending_migrations:Mutex<HashMap<EntityId,PendingMigration<R>>>,regions:RwLock<HashMap<R,Arc<RegionSlot<R>>>>}}<{}>",
                std::any::type_name::<R>()
            )
        })
    }

    fn name() -> String {
        format!("RegionHub<{}>", std::any::type_name::<R>())
    }
}

impl<R: Copy + Send + Sync + Eq + Hash + 'static> RegionHub<R> {
    /// 创建（或获取已存在的）区域并返回其 id。
    pub fn spawn_region(&mut self, id: R) -> R {
        self.spawn_region_if_absent(id);
        id
    }

    /// 并发安全的按需创建区域；若是新创建返回 `true`。
    pub fn spawn_region_if_absent(&self, id: R) -> bool {
        if self.regions.read().contains_key(&id) {
            return false;
        }
        let mut guard = self.regions.write();
        if guard.contains_key(&id) {
            return false;
        }
        guard.insert(id, Arc::new(RegionSlot::new(id)));
        true
    }

    /// 获取目标区域的并发句柄（只拿短读锁后立刻释放）。
    pub fn slot(&self, id: &R) -> Option<Arc<RegionSlot<R>>> {
        self.regions.read().get(id).cloned()
    }

    /// 推进目标区域 tick 计数并返回推进后的 tick；区域不存在返回 `None`。
    pub fn advance_tick(&self, id: &R) -> Option<u64> {
        self.slot(id).map(|slot| slot.advance_tick())
    }

    /// 读取目标区域 tick。
    pub fn get_tick(&self, id: &R) -> Option<u64> {
        self.slot(id).map(|slot| slot.tick())
    }

    /// 读取目标区域 fencing epoch。
    pub fn epoch_of(&self, id: &R) -> Option<u64> {
        self.slot(id).map(|slot| slot.epoch())
    }

    /// 目标区域是否存在且处于 `Running`。
    pub fn is_running(&self, id: &R) -> bool {
        self.slot(id)
            .is_some_and(|slot| slot.status() == RegionStatus::Running)
    }

    /// 获取区域状态快照（与旧接口兼容）。
    pub fn get_snapshot(&self, id: &R) -> Option<Region<R>> {
        let slot = self.slot(id)?;
        let inbound = slot.inbound.lock().iter().cloned().collect();
        Some(Region {
            id: slot.id,
            status: slot.status(),
            tick: slot.tick(),
            inbound,
        })
    }

    /// 移除并返回区域槽位。
    pub fn remove_slot(&self, id: &R) -> Option<Arc<RegionSlot<R>>> {
        let removed = self.regions.write().remove(id)?;
        removed.set_status(RegionStatus::Unloading);
        Some(removed)
    }

    /// 移除并返回区域快照；不存在时返回 `None`。
    pub fn remove(&mut self, id: &R) -> Option<Region<R>> {
        let removed = self.remove_slot(id)?;
        let inbound = removed.inbound.lock().iter().cloned().collect();
        Some(Region {
            id: removed.id,
            status: removed.status(),
            tick: removed.tick(),
            inbound,
        })
    }

    /// 区域数量。
    pub fn count(&self) -> usize {
        self.regions.read().len()
    }

    /// 当前所有活跃区域 id 列表。
    pub fn active_region_ids(&self) -> Vec<R> {
        self.regions
            .read()
            .values()
            .filter(|slot| slot.status() == RegionStatus::Running)
            .map(|slot| slot.id)
            .collect()
    }

    // ===================== Cross-region migration =====================

    /// 并发安全的区域迁移启动（可在来源区域 worker 内仅持读锁调用）：
    /// 先校验目标存在且为 `Running`、`from != to`、实体仍属于 `from`；
    /// 再原子摘除 `EntityRegion(from)`、挂上 `Migrating(from)` 并投递到目标邮箱；
    /// 若投递失败，立即回滚恢复 `EntityRegion(from)`，绝不让实体滞留在 `Migrating`。
    pub fn begin_migration_concurrent(
        &self,
        world: &World,
        entity: EntityId,
        from: R,
        to: R,
    ) -> bool {
        if from == to {
            return false;
        }
        let Some(target) = self.slot(&to) else {
            return false;
        };
        if target.status() != RegionStatus::Running {
            return false;
        }
        if world
            .get_component::<EntityRegion<R>>(&entity)
            .map(|region| region.0 != from)
            .unwrap_or(true)
        {
            return false;
        }
        if world.remove_component::<EntityRegion<R>>(&entity).is_none() {
            return false;
        }
        world.add_component(&entity, Migrating(from));
        {
            let mut pending = self.pending_migrations.lock();
            pending.insert(
                entity,
                PendingMigration {
                    from,
                    to,
                    started_at: Instant::now(),
                },
            );
        }
        if target.try_push_inbound(MigrationRequest { entity, from, to }) {
            return true;
        }
        // Fail-closed rollback: target stopped running or mailbox saturated.
        self.pending_migrations.lock().remove(&entity);
        world.remove_component::<Migrating<R>>(&entity);
        world.add_component(&entity, EntityRegion(from));
        false
    }

    /// 旧可变引用签名（向后兼容）。
    pub fn begin_migration(&mut self, world: &World, entity: EntityId, from: R, to: R) -> bool {
        self.begin_migration_concurrent(world, entity, from, to)
    }

    /// 把迁移请求推入目标区域的 inbound 队列；目标不存在、非 Running 或邮箱已满时返回 false。
    pub fn push_inbound(&mut self, to: R, request: MigrationRequest<R>) -> bool {
        self.slot(&to)
            .is_some_and(|slot| slot.try_push_inbound(request))
    }

    /// 排空目标区域的 inbound 队列（并发安全，仅锁目标区域自身的邮箱与 pending_migrations）：
    /// 返回本次完成接管的实体数。
    pub fn process_inbound_slot(&self, world: &World, region: &R) -> usize {
        let Some(target) = self.slot(region) else {
            return 0;
        };
        if target.status() != RegionStatus::Running {
            return 0;
        }
        let requests = target.drain_inbound();
        if requests.is_empty() {
            return 0;
        }
        let mut admitted = 0usize;
        let mut resolved = Vec::with_capacity(requests.len());
        for request in requests {
            if request.to != *region {
                resolved.push(request.entity);
                continue;
            }
            if world
                .get_component::<Migrating<R>>(&request.entity)
                .map(|migrating| migrating.0 != request.from)
                .unwrap_or(true)
            {
                resolved.push(request.entity);
                continue;
            }
            world.remove_component::<Migrating<R>>(&request.entity);
            world.add_component(&request.entity, EntityRegion(request.to));
            resolved.push(request.entity);
            admitted += 1;
        }
        if !resolved.is_empty() {
            let mut pending = self.pending_migrations.lock();
            for entity in resolved {
                pending.remove(&entity);
            }
        }
        admitted
    }

    /// 旧可变引用签名（向后兼容）。
    pub fn process_inbound(&mut self, world: &World, region: &R) {
        let _ = self.process_inbound_slot(world, region);
    }

    /// 并发安全的过期迁移恢复：只恢复超时的 `Migrating(from)`，避免实体永久孤儿。
    pub fn recover_expired_migrations_concurrent(
        &self,
        world: &World,
        timeout: Duration,
    ) -> usize {
        let now = Instant::now();
        let expired: Vec<(EntityId, R, R)> = {
            let mut pending = self.pending_migrations.lock();
            let due: Vec<(EntityId, R, R)> = pending
                .iter()
                .filter(|(_, migration)| now.duration_since(migration.started_at) >= timeout)
                .map(|(entity, migration)| (*entity, migration.from, migration.to))
                .collect();
            for (entity, _, _) in &due {
                pending.remove(entity);
            }
            due
        };
        if expired.is_empty() {
            return 0;
        }

        let mut recovered = 0;
        for (entity, from, to) in expired {
            if let Some(target_slot) = self.slot(&to) {
                target_slot.retain_inbound(|req| req.entity != entity);
            }
            if world.get_component::<Migrating<R>>(&entity).is_some() {
                world.remove_component::<Migrating<R>>(&entity);
                world.add_component(&entity, EntityRegion(from));
                recovered += 1;
            }
            log::warn!(
                "{}",
                t_log!(
                    "console.region.migration_timeout",
                    region = std::any::type_name::<R>(),
                    entity = format!("{entity:?}")
                )
            );
        }
        recovered
    }

    /// 旧可变引用签名（向后兼容）。
    pub fn recover_expired_migrations(&mut self, world: &World, timeout: Duration) -> usize {
        self.recover_expired_migrations_concurrent(world, timeout)
    }
}

/// 成员组件（泛型）：哪个区域 tick 该实体。
///
/// Membership component (generic): which region owns and ticks this entity.
/// 迁移时本组件被原子交接。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntityRegion<R: Copy + Send + Sync + 'static>(pub R);

impl<R: Copy + Send + Sync + 'static> Component for EntityRegion<R> {
    fn name() -> String {
        format!("EntityRegion<{}>", std::any::type_name::<R>())
    }
}

/// 区域线程驱动（Resource，泛型 R = 区域 id 类型）。
///
/// 每个区域一个专用线程（`std::thread`），保留用于 demo 与测试，带重复启动防护与 `Drop` 自动回收。
#[derive(Debug)]
pub struct RegionDriver<R: Copy + Send + Sync + 'static> {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    started: std::collections::HashSet<usize>,
    _marker: PhantomData<R>,
}

impl<R: Copy + Send + Sync + 'static> Default for RegionDriver<R> {
    fn default() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            started: std::collections::HashSet::new(),
            _marker: PhantomData,
        }
    }
}

impl<R: Copy + Send + Sync + 'static> Drop for RegionDriver<R> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl<R: Copy + Send + Sync + 'static> Resource for RegionDriver<R> {
    fn resource_id() -> ResourceId {
        cached_resource_id_for::<Self>(|| {
            format!(
                "RegionDriver{{_marker:PhantomData<R>,started:HashSet<usize>,stop:Arc<AtomicBool>,threads:Vec<std::thread::JoinHandle<()>>}}<{}>",
                std::any::type_name::<R>()
            )
        })
    }

    fn name() -> String {
        format!("RegionDriver<{}>", std::any::type_name::<R>())
    }
}

impl<R: Copy + Send + Sync + 'static> RegionDriver<R> {
    /// 停止并 join 所有区域线程（并支持重复/Drop 安全调用）。
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        self.started.clear();
    }

    /// 已启动的区域线程数量。
    pub fn region_count(&self) -> usize {
        self.threads.len()
    }
}

impl<R: Copy + Send + Sync + Eq + Hash + 'static> RegionDriver<R> {
    /// 为指定区域启动一个专用线程；同一区域重复调用自动忽略，防止线程泄漏。
    pub fn start<F>(&mut self, world: &World, region: R, tick_interval: Duration, tick_fn: F)
    where
        F: Fn(&World, R) + Send + Sync + 'static,
    {
        use std::hash::Hasher;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        region.hash(&mut hasher);
        let key = hasher.finish() as usize;
        if !self.started.insert(key) {
            return;
        }
        self.stop.store(false, Ordering::Release);
        let world = world.clone();
        let stop = self.stop.clone();
        self.threads.push(std::thread::spawn(move || {
            region_loop(world, region, tick_interval, stop, tick_fn);
        }));
    }
}

/// 区域线程主循环：固定步长 `tick_interval`，每步运行注入的 `tick_fn`。
fn region_loop<R, F>(
    world: World,
    region: R,
    tick_interval: Duration,
    stop: Arc<AtomicBool>,
    tick_fn: F,
) where
    R: Copy + Send + 'static,
    F: Fn(&World, R) + Send + 'static,
{
    let mut next = Instant::now();
    while !stop.load(Ordering::Acquire) {
        next += tick_interval;
        if catch_unwind(AssertUnwindSafe(|| tick_fn(&world, region))).is_err() {
            log::error!("{}", t_log!("console.region.thread_panic"));
            std::thread::sleep(Duration::from_millis(100));
            next = Instant::now();
        }
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

/// 区域事件（按值，from -> to）。
#[derive(Clone, Debug)]
pub struct RegionEvent<R, T> {
    pub from: R,
    pub to: R,
    pub payload: T,
}

/// 区域事件总线（Resource，R = 区域 id，T = 负载）。
/// 内部按目标区域拆为独立 `Arc<Mutex<VecDeque<_>>>` 邮箱，支持 `&self` 并发发送/拉取，
/// 不同目标区域的投递与消费互不阻塞。
#[derive(Debug)]
pub struct RegionBus<R, T> {
    mailboxes: RwLock<HashMap<R, Arc<Mutex<VecDeque<RegionEvent<R, T>>>>>>,
    max_events: usize,
    pending_events: AtomicUsize,
}

impl<R: Hash + Eq + Clone + Send + Sync + 'static, T: Send + Sync + 'static> Default
    for RegionBus<R, T>
{
    fn default() -> Self {
        Self {
            mailboxes: RwLock::new(HashMap::new()),
            max_events: 8192,
            pending_events: AtomicUsize::new(0),
        }
    }
}

impl<R: Hash + Eq + Clone + Send + Sync + 'static, T: Send + Sync + 'static> Resource
    for RegionBus<R, T>
{
    fn resource_id() -> ResourceId {
        cached_resource_id_for::<Self>(|| {
            format!(
                "RegionBus{{mailboxes:RwLock<HashMap<R,Arc<Mutex<VecDeque<RegionEvent<R,T>>>>>>,max_events:usize,pending_events:AtomicUsize}}<{},{}>",
                std::any::type_name::<R>(),
                std::any::type_name::<T>()
            )
        })
    }

    fn name() -> String {
        format!(
            "RegionBus<{}, {}>",
            std::any::type_name::<R>(),
            std::any::type_name::<T>()
        )
    }
}

impl<R: Hash + Eq + Clone + Send + Sync + 'static, T: Send + Sync + 'static> RegionBus<R, T> {
    /// 以指定容量上限创建事件总线（最小为 1）。
    pub fn with_capacity(max_events: usize) -> Self {
        Self {
            mailboxes: RwLock::new(HashMap::new()),
            max_events: max_events.max(1),
            pending_events: AtomicUsize::new(0),
        }
    }

    fn mailbox_for(&self, to: &R) -> Arc<Mutex<VecDeque<RegionEvent<R, T>>>> {
        if let Some(mb) = self.mailboxes.read().get(to).cloned() {
            return mb;
        }
        let mut map = self.mailboxes.write();
        map.entry(to.clone())
            .or_insert_with(|| Arc::new(Mutex::new(VecDeque::new())))
            .clone()
    }

    /// 并发发送事件到目标区域邮箱（仅锁目标区域自身的队列）。
    pub fn send_concurrent(&self, from: R, to: R, payload: T) {
        if self.pending_events.load(Ordering::Acquire) >= self.max_events {
            let candidates: Vec<Arc<Mutex<VecDeque<RegionEvent<R, T>>>>> =
                self.mailboxes.read().values().cloned().collect();
            for mb in candidates {
                let mut q = mb.lock();
                if q.pop_front().is_some() {
                    self.pending_events.fetch_sub(1, Ordering::AcqRel);
                    break;
                }
            }
        }
        let mb = self.mailbox_for(&to);
        mb.lock().push_back(RegionEvent { from, to, payload });
        self.pending_events.fetch_add(1, Ordering::AcqRel);
    }

    /// 并发拉取指定区域的事件邮箱。
    pub fn take_for_concurrent(&self, region: &R) -> Vec<RegionEvent<R, T>> {
        let Some(mb) = self.mailboxes.read().get(region).cloned() else {
            return Vec::new();
        };
        let events: Vec<_> = mb.lock().drain(..).collect();
        if !events.is_empty() {
            self.pending_events
                .fetch_sub(events.len(), Ordering::AcqRel);
        }
        events
    }

    /// 发送到目标区域队列（FIFO）；向后兼容 `&mut self`。
    pub fn send(&mut self, from: R, to: R, payload: T) {
        self.send_concurrent(from, to, payload);
    }

    /// 取走本区域的事件；向后兼容 `&mut self`。
    pub fn take_for(&mut self, region: &R) -> Vec<RegionEvent<R, T>> {
        self.take_for_concurrent(region)
    }

    /// 待处理事件总数。
    pub fn pending(&self) -> usize {
        self.pending_events.load(Ordering::Acquire)
    }
}

// ---------------------------------------------------------------------------
// BoundedRegionScheduler: the bounded region scheduler.
// ---------------------------------------------------------------------------

/// 单区域不可重入的执行状态常量。
pub const REGION_STATE_IDLE: u8 = 0;
pub const REGION_STATE_SCHEDULED: u8 = 1;
pub const REGION_STATE_RUNNING: u8 = 2;

/// 有界调度器跟踪的已注册区域任务。
pub struct BoundedRegionTask<R: Copy + Send + Sync + 'static> {
    pub region: R,
    pub state: AtomicU8,
    pub removed: AtomicBool,
    pub completed_ticks: AtomicU64,
    pub tick_interval: Mutex<Duration>,
    pub next_tick: Mutex<Instant>,
}

struct RunningStateGuard<'a, R: Copy + Send + Sync + 'static> {
    task: &'a BoundedRegionTask<R>,
}

impl<R: Copy + Send + Sync + 'static> Drop for RunningStateGuard<'_, R> {
    fn drop(&mut self) {
        let interval = *self.task.tick_interval.lock();
        let now = Instant::now();
        {
            let mut next = self.task.next_tick.lock();
            let candidate = *next + interval;
            *next = if candidate > now {
                candidate
            } else {
                now + interval
            };
        }
        self.task.completed_ticks.fetch_add(1, Ordering::AcqRel);
        self.task.state.store(REGION_STATE_IDLE, Ordering::Release);
    }
}

/// 有界工作线程池调度器：用固定数量的工作线程调度活跃区域；
/// 同一区域不会并发重入执行（经原子状态转换 IDLE -> SCHEDULED -> RUNNING），
/// 任一区域过载耗时不会阻塞其余区域及根 `App::update()`。
pub struct BoundedRegionScheduler<R: Copy + Eq + Hash + Send + Sync + 'static> {
    worker_count: usize,
    stop: Arc<AtomicBool>,
    workers: Vec<std::thread::JoinHandle<()>>,
    tasks: Arc<RwLock<HashMap<R, Arc<BoundedRegionTask<R>>>>>,
    queue: Arc<(Mutex<VecDeque<R>>, Condvar)>,
}

impl<R: Copy + Eq + Hash + Send + Sync + 'static> Drop for BoundedRegionScheduler<R> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl<R: Copy + Eq + Hash + Send + Sync + 'static> Resource for BoundedRegionScheduler<R> {
    fn resource_id() -> ResourceId {
        cached_resource_id_for::<Self>(|| {
            format!("BoundedRegionScheduler<{}>", std::any::type_name::<R>())
        })
    }

    fn name() -> String {
        format!("BoundedRegionScheduler<{}>", std::any::type_name::<R>())
    }
}

impl<R: Copy + Eq + Hash + Send + Sync + 'static> BoundedRegionScheduler<R> {
    /// 推荐默认 worker 数量（`available_parallelism` 钳制在 `2..=16`）。
    pub fn default_worker_count() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 16)
    }

    /// 创建调度器并启动工作线程池（线程数限制在 1..=64）。
    pub fn new<F>(world: &World, worker_count: usize, tick_fn: F) -> Self
    where
        F: Fn(&World, R) + Send + Sync + 'static,
    {
        let worker_count = worker_count.clamp(1, 64);
        let stop = Arc::new(AtomicBool::new(false));
        let tasks = Arc::new(RwLock::new(HashMap::new()));
        let queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let tick_fn = Arc::new(tick_fn);

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let world = world.clone();
            let stop = stop.clone();
            let tasks = tasks.clone();
            let queue = queue.clone();
            let tick_fn = tick_fn.clone();

            let builder = std::thread::Builder::new().name(format!("sc-region-{idx}"));
            let handle = builder
                .spawn(move || {
                    scheduler_worker_loop(world, stop, tasks, queue, tick_fn);
                })
                .expect("spawn region worker thread");
            workers.push(handle);
        }

        Self {
            worker_count,
            stop,
            workers,
            tasks,
            queue,
        }
    }

    /// 向调度器注册区域并排队其首次 tick（幂等：已注册时只更新间隔）。
    pub fn schedule_region(&self, region: R, tick_interval: Duration) {
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        let task = {
            if let Some(existing) = self.tasks.read().get(&region).cloned() {
                *existing.tick_interval.lock() = tick_interval;
                existing.removed.store(false, Ordering::Release);
                return;
            }
            let mut tasks = self.tasks.write();
            tasks
                .entry(region)
                .or_insert_with(|| {
                    Arc::new(BoundedRegionTask {
                        region,
                        state: AtomicU8::new(REGION_STATE_IDLE),
                        removed: AtomicBool::new(false),
                        completed_ticks: AtomicU64::new(0),
                        tick_interval: Mutex::new(tick_interval),
                        next_tick: Mutex::new(Instant::now()),
                    })
                })
                .clone()
        };
        task.removed.store(false, Ordering::Release);
        if task
            .state
            .compare_exchange(
                REGION_STATE_IDLE,
                REGION_STATE_SCHEDULED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            let (lock, cvar) = &*self.queue;
            lock.lock().push_back(region);
            cvar.notify_one();
        }
    }

    /// 区域是否已登记调度。
    pub fn is_scheduled(&self, region: &R) -> bool {
        self.tasks
            .read()
            .get(region)
            .is_some_and(|t| !t.removed.load(Ordering::Acquire))
    }

    /// 取消区域后续调度（若当前正在运行，该次 tick 结束后自然停止）。
    pub fn unschedule_region(&self, region: &R) -> bool {
        let removed = self.tasks.write().remove(region);
        if let Some(task) = removed {
            task.removed.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// 查询某区域已完成的 tick 数。
    pub fn completed_ticks(&self, region: &R) -> Option<u64> {
        self.tasks
            .read()
            .get(region)
            .map(|t| t.completed_ticks.load(Ordering::Acquire))
    }

    /// 已调度区域列表。
    pub fn scheduled_regions(&self) -> Vec<R> {
        self.tasks.read().keys().copied().collect()
    }

    /// 立即触发一个区域的 tick（如收到 inbound 邮箱消息或方块更新时）。
    pub fn trigger_tick(&self, region: R) {
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        let task = self.tasks.read().get(&region).cloned();
        if let Some(task) = task {
            if task.removed.load(Ordering::Acquire) {
                return;
            }
            if task
                .state
                .compare_exchange(
                    REGION_STATE_IDLE,
                    REGION_STATE_SCHEDULED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                let (lock, cvar) = &*self.queue;
                lock.lock().push_back(region);
                cvar.notify_one();
            }
        }
    }

    /// 停止所有工作线程并等待 join 完成（幂等）。
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let (_, cvar) = &*self.queue;
        cvar.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }

    pub fn region_count(&self) -> usize {
        self.tasks.read().len()
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }
}

fn scheduler_worker_loop<R, F>(
    world: World,
    stop: Arc<AtomicBool>,
    tasks: Arc<RwLock<HashMap<R, Arc<BoundedRegionTask<R>>>>>,
    queue: Arc<(Mutex<VecDeque<R>>, Condvar)>,
    tick_fn: Arc<F>,
) where
    R: Copy + Eq + Hash + Send + Sync + 'static,
    F: Fn(&World, R) + Send + Sync + 'static,
{
    let (lock, cvar) = &*queue;
    while !stop.load(Ordering::Acquire) {
        let region = {
            let mut q = lock.lock();
            loop {
                if stop.load(Ordering::Acquire) {
                    break None;
                }
                if let Some(r) = q.pop_front() {
                    break Some(r);
                }
                let now = Instant::now();
                let mut earliest_wait = Duration::from_millis(10);
                let mut pushed_any = false;
                {
                    let registered = tasks.read();
                    for task in registered.values() {
                        if task.removed.load(Ordering::Acquire) {
                            continue;
                        }
                        if task.state.load(Ordering::Acquire) != REGION_STATE_IDLE {
                            continue;
                        }
                        let due = *task.next_tick.lock();
                        if due <= now {
                            if task
                                .state
                                .compare_exchange(
                                    REGION_STATE_IDLE,
                                    REGION_STATE_SCHEDULED,
                                    Ordering::AcqRel,
                                    Ordering::Acquire,
                                )
                                .is_ok()
                            {
                                q.push_back(task.region);
                                pushed_any = true;
                            }
                        } else {
                            let rem = due.saturating_duration_since(now);
                            if rem < earliest_wait {
                                earliest_wait = rem;
                            }
                        }
                    }
                }
                if pushed_any {
                    cvar.notify_all();
                    if let Some(r) = q.pop_front() {
                        break Some(r);
                    }
                }
                let _ = cvar.wait_for(&mut q, earliest_wait.max(Duration::from_millis(1)));
            }
        };

        let Some(region) = region else {
            break;
        };

        let task = tasks.read().get(&region).cloned();
        let Some(task) = task else {
            continue;
        };
        if task.removed.load(Ordering::Acquire) {
            continue;
        }

        // Transition SCHEDULED -> RUNNING
        if task
            .state
            .compare_exchange(
                REGION_STATE_SCHEDULED,
                REGION_STATE_RUNNING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            continue;
        }

        // Guard resets RUNNING -> IDLE and advances next_tick even if tick_fn panics.
        let _guard = RunningStateGuard { task: &task };
        if catch_unwind(AssertUnwindSafe(|| {
            tick_fn(&world, region);
        }))
        .is_err()
        {
            log::error!("{}", t_log!("console.region.thread_panic"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn bounded_scheduler_non_reentrancy_and_concurrency() {
        let world = World::new();
        static RUNNING: [AtomicUsize; 4] = [
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        ];
        static TOTAL_TICKS: AtomicUsize = AtomicUsize::new(0);

        let mut scheduler = BoundedRegionScheduler::new(&world, 2, |_w: &World, r: usize| {
            let prior = RUNNING[r].fetch_add(1, Ordering::SeqCst);
            assert_eq!(prior, 0, "region {r} reentered concurrently!");
            std::thread::sleep(Duration::from_millis(5));
            RUNNING[r].fetch_sub(1, Ordering::SeqCst);
            TOTAL_TICKS.fetch_add(1, Ordering::Relaxed);
        });

        for i in 0..4 {
            scheduler.schedule_region(i, Duration::from_millis(10));
        }

        for _ in 0..10 {
            for i in 0..4 {
                scheduler.trigger_tick(i);
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        std::thread::sleep(Duration::from_millis(50));
        assert!(TOTAL_TICKS.load(Ordering::Relaxed) > 0);
        scheduler.shutdown();
    }

    #[test]
    fn overloaded_region_does_not_serially_block_other_regions() {
        let world = World::new();
        let slow_ticks = Arc::new(AtomicUsize::new(0));
        let fast_ticks = Arc::new(AtomicUsize::new(0));
        let slow_clone = Arc::clone(&slow_ticks);
        let fast_clone = Arc::clone(&fast_ticks);

        let mut scheduler = BoundedRegionScheduler::new(&world, 2, move |_w: &World, r: usize| {
            if r == 0 {
                // Simulate heavy overloaded region
                std::thread::sleep(Duration::from_millis(120));
                slow_clone.fetch_add(1, Ordering::Relaxed);
            } else {
                fast_clone.fetch_add(1, Ordering::Relaxed);
            }
        });

        scheduler.schedule_region(0, Duration::from_millis(10));
        scheduler.schedule_region(1, Duration::from_millis(10));

        std::thread::sleep(Duration::from_millis(110));
        // Region 1 (fast) must complete multiple ticks BEFORE slow Region 0 finishes even 1 tick.
        let fast_done = fast_ticks.load(Ordering::Acquire);
        let slow_done = slow_ticks.load(Ordering::Acquire);
        assert!(
            fast_done >= 4,
            "fast region must keep progressing independently; fast={fast_done} slow={slow_done}"
        );
        scheduler.shutdown();
    }

    #[test]
    fn begin_migration_rolls_back_when_target_unavailable_or_saturated() {
        let world = World::new();
        let hub = RegionHub::<usize>::default();
        hub.spawn_region_if_absent(1);
        hub.spawn_region_if_absent(2);

        let e = world.spawn(EntityRegion(1usize));
        // Target missing: must return false and preserve EntityRegion(1).
        assert!(!hub.begin_migration_concurrent(&world, e, 1, 999));
        assert_eq!(world.get_component::<EntityRegion<usize>>(&e).unwrap().0, 1);
        assert!(world.get_component::<Migrating<usize>>(&e).is_none());

        // Saturate target mailbox, verify begin_migration restores EntityRegion(1) cleanly.
        let slot2 = hub.slot(&2).unwrap();
        for i in 0..MAX_REGION_INBOUND_MAILBOX {
            let (dummy, _) = world.pre_spawn();
            assert!(slot2.try_push_inbound(MigrationRequest {
                entity: dummy,
                from: 1,
                to: 2,
            }), "fill {i}");
        }
        assert!(!hub.begin_migration_concurrent(&world, e, 1, 2));
        assert_eq!(
            world.get_component::<EntityRegion<usize>>(&e).unwrap().0,
            1,
            "failed mailbox push must restore source EntityRegion"
        );
        assert!(
            world.get_component::<Migrating<usize>>(&e).is_none(),
            "failed mailbox push must clear Migrating marker"
        );
    }
}
