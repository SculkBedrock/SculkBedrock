//! 原生三层 + `RegionOwner` 并发编排与发布管线。
//!
//! 本模块实现无全局单线程提交器的分片 `RegionOwner` 协同流水线：
//! - 各 `(dimension, region_x, region_z)` 独立分片持有自己的 `RegionOwner` 状态机；
//! - Worker 仅在无锁并发状态下制备不可变 `Arc<BaseSnapshot>`、求解 Layer 2 结构与
//!   Layer 3 装饰碎片、并在私有 `TargetChunkTracker` 上确定性拼装最终候选列；
//! - 只有目标区块所属的 `RegionOwner` 会在极短的邮箱排空窗口内校验
//!   `(RegionOwnerKey, OwnerEpoch, AttemptId)` 与 `ReadyCertificate` 并发布就绪列；
//! - 所有基础快照缓存、追踪器缓冲、邮箱容量与活跃区域数均有显式上界与关机围栏。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};

use crate::chunk::{BlockRuntimeId, ChunkPosition};
use crate::generation::error::GenerationContractError;
use crate::generation::identity::{GenerationStage, OriginCell};
use crate::generation::owner::{
    ChunkFragmentPayload, OwnerEpoch, RegionOwner, RegionOwnerKey, RegionPublishEvent,
    SubmissionTicket, WorkerSubmission, DEFAULT_REGION_SIZE_CHUNKS,
};
use crate::generation::record::{GenerationControlState, ReadyCertificate};
use crate::generation::tracker::TargetChunkTracker;
use crate::generation::view::{BaseSnapshot, GenerationView};
use crate::storage::{ChunkColumn, ChunkKey, WorldStorageError};

const REGION_SHARD_COUNT: usize = 16;
const MAX_REGIONS_PER_SHARD: usize = 32;
const BASE_SNAPSHOT_SHARDS: usize = 32;
const MAX_SNAPSHOTS_PER_SHARD: usize = 64;
const STRUCT_ORIGIN_SHARDS: usize = 16;
const MAX_STRUCT_ORIGINS_PER_SHARD: usize = 32;
const DECO_ORIGIN_SHARDS: usize = 32;
const MAX_DECO_ORIGINS_PER_SHARD: usize = 64;
const REGION_MAILBOX_MAX_MESSAGES: usize = 1024;
const REGION_MAILBOX_MAX_BYTES: usize = 16 * 1024 * 1024;
const TARGET_TRACKER_MAX_FRAGMENTS: usize = 4096;
const TARGET_TRACKER_MAX_BYTES: usize = 16 * 1024 * 1024;

static NEXT_WORLD_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// 供 `sc_worldgen` 与测试传入的轻量级三维结构占用包围盒。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OccupancyAabb {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl OccupancyAabb {
    #[inline]
    pub const fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        x >= self.min_x
            && x <= self.max_x
            && y >= self.min_y
            && y <= self.max_y
            && z >= self.min_z
            && z <= self.max_z
    }
}

/// 单个 `OriginCell` 在 Layer 2 或 Layer 3 求解完成后产出的跨区块按目标拆分结果。
#[derive(Clone, Debug)]
pub struct StageOriginOutput {
    pub origin: OriginCell,
    pub manifest_digest: u64,
    pub fragments_by_target: BTreeMap<(i32, i32), Vec<ChunkFragmentPayload>>,
    pub occupancy_by_target: BTreeMap<(i32, i32), Vec<OccupancyAabb>>,
}

/// 三层区域化世界生成驱动契约（由 `sc_worldgen::BuiltinWorldGenerator` 实现）。
pub trait ThreeLayerRegionDriver: Send + Sync {
    /// 生成器语义指纹（写入 `ChunkGenerationRecord` 与 `ReadyCertificate` 关联验证）。
    fn generator_fingerprint(&self) -> u64;

    /// 维度内空气方块运行时 ID。
    fn air_block(&self) -> BlockRuntimeId;

    /// 在 worker 线程制备只读、不可变 Layer 1 基础地形快照（包含 Layer 2a Beardifier 地形适应）。
    fn prepare_base_snapshot(
        &self,
        world_instance_id: u64,
        key: ChunkKey,
        min_y: i32,
        max_y: i32,
    ) -> Result<Arc<BaseSnapshot>, WorldStorageError>;

    /// 返回覆盖目标区块 `(cx, cz)` 周围 `±2` 单元格内实际激活的结构起点与各自脚印半径。
    fn structure_origins_in_halo(&self, cx: i32, cz: i32) -> Vec<(OriginCell, u8)>;

    /// 在只读 `GenerationView` 上求解单个 Layer 2 结构起源单元。
    fn solve_structure_origin(
        &self,
        origin: OriginCell,
        view: &GenerationView,
    ) -> Result<StageOriginOutput, WorldStorageError>;

    /// 在只读 `GenerationView` 与 Layer 2 占用掩码约束下求解单个 Layer 3 装饰起源单元。
    fn solve_decoration_origin(
        &self,
        origin: OriginCell,
        view: &GenerationView,
        occupancy_boxes: &[OccupancyAabb],
    ) -> Result<StageOriginOutput, WorldStorageError>;

    /// `solve_decoration_origin` 的输出是否受 `occupancy_boxes` 影响。
    /// 原版数据驱动装饰管线按 step 顺序独立求值、不消费 `occupancy_boxes`，
    /// 返回 `false` 时协调器可始终命中单飞分片缓存而无需对相邻区块重复求解。
    fn decoration_depends_on_occupancy(&self) -> bool {
        true
    }
}

/// `RegionOwner` 最终确认发布的目标区块列及其可持久化凭证。
#[derive(Clone)]
pub struct RegionColumnOutput {
    pub column: Arc<ChunkColumn>,
    pub certificate: ReadyCertificate,
    pub assembly_digest: u64,
}

#[derive(Default)]
struct RegionShard {
    owners: HashMap<RegionOwnerKey, Arc<Mutex<RegionOwner>>>,
    fifo: VecDeque<RegionOwnerKey>,
}

struct InFlightSlot<V> {
    state: Mutex<Option<Result<Arc<V>, String>>>,
    cv: Condvar,
}

impl<V> InFlightSlot<V> {
    fn new() -> Self {
        Self {
            state: Mutex::new(None),
            cv: Condvar::new(),
        }
    }

    fn complete(&self, res: Result<Arc<V>, String>) {
        let mut g = self.state.lock();
        *g = Some(res);
        self.cv.notify_all();
    }

    fn wait(&self) -> Result<Arc<V>, WorldStorageError> {
        let mut g = self.state.lock();
        while g.is_none() {
            self.cv.wait(&mut g);
        }
        match g.as_ref().expect("slot completed") {
            Ok(v) => Ok(Arc::clone(v)),
            Err(msg) => Err(WorldStorageError::backend(msg.clone())),
        }
    }
}

struct SingleFlightShard<K, V> {
    map: HashMap<K, Arc<V>>,
    fifo: VecDeque<K>,
    in_flight: HashMap<K, Arc<InFlightSlot<V>>>,
    capacity: usize,
}

impl<K: Copy + Eq + std::hash::Hash, V> SingleFlightShard<K, V> {
    fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::with_capacity(capacity),
            fifo: VecDeque::with_capacity(capacity),
            in_flight: HashMap::new(),
            capacity,
        }
    }

    fn insert_bounded(&mut self, key: K, val: Arc<V>) -> Arc<V> {
        if let Some(existing) = self.map.get(&key) {
            return Arc::clone(existing);
        }
        if self.fifo.len() >= self.capacity {
            if let Some(old) = self.fifo.pop_front() {
                self.map.remove(&old);
            }
        }
        self.fifo.push_back(key);
        self.map.insert(key, Arc::clone(&val));
        val
    }

    fn clear(&mut self) {
        self.map.clear();
        self.fifo.clear();
    }
}

enum SingleFlightAttempt<V> {
    Ready(Arc<V>),
    InFlight(Arc<InFlightSlot<V>>),
}

/// 在单分片上执行非阻塞「有界缓存 + 单飞领跑」：
/// - 命中缓存直接返回 `Ready`；
/// - 已被其他 worker 领跑中则立刻返回 `InFlight(slot)`，让调用方先去计算其他未认领邻居（两遍工作窃取，消除多核队列阻塞）；
/// - 未开始则由本线程认领并无锁计算发布。
fn try_get_or_compute_single_flight<K, V, F>(
    shard_lock: &Mutex<SingleFlightShard<K, V>>,
    key: K,
    compute: F,
) -> Result<SingleFlightAttempt<V>, WorldStorageError>
where
    K: Copy + Eq + std::hash::Hash,
    F: FnOnce() -> Result<Arc<V>, WorldStorageError>,
{
    let leader_slot = {
        let mut shard = shard_lock.lock();
        if let Some(hit) = shard.map.get(&key) {
            return Ok(SingleFlightAttempt::Ready(Arc::clone(hit)));
        }
        if let Some(existing_slot) = shard.in_flight.get(&key) {
            return Ok(SingleFlightAttempt::InFlight(Arc::clone(existing_slot)));
        }
        let slot = Arc::new(InFlightSlot::new());
        shard.in_flight.insert(key, Arc::clone(&slot));
        slot
    };

    struct InFlightCleanup<'a, K: Copy + Eq + std::hash::Hash, V> {
        shard_lock: &'a Mutex<SingleFlightShard<K, V>>,
        key: K,
        slot: Arc<InFlightSlot<V>>,
        completed: bool,
    }
    impl<K: Copy + Eq + std::hash::Hash, V> Drop for InFlightCleanup<'_, K, V> {
        fn drop(&mut self) {
            if !self.completed {
                {
                    let mut shard = self.shard_lock.lock();
                    shard.in_flight.remove(&self.key);
                }
                self.slot
                    .complete(Err("single-flight worker aborted".to_string()));
            }
        }
    }

    let mut cleanup = InFlightCleanup {
        shard_lock,
        key,
        slot: Arc::clone(&leader_slot),
        completed: false,
    };

    let res = compute();
    match res {
        Ok(val) => {
            let published = {
                let mut shard = shard_lock.lock();
                shard.in_flight.remove(&key);
                shard.insert_bounded(key, val)
            };
            leader_slot.complete(Ok(Arc::clone(&published)));
            cleanup.completed = true;
            Ok(SingleFlightAttempt::Ready(published))
        }
        Err(err) => {
            {
                let mut shard = shard_lock.lock();
                shard.in_flight.remove(&key);
            }
            leader_slot.complete(Err(err.to_string()));
            cleanup.completed = true;
            Err(err)
        }
    }
}

/// 在单分片上执行「有界缓存 + 单飞合并」：绝不在持锁状态下计算或等待。
fn get_or_compute_single_flight<K, V, F>(
    shard_lock: &Mutex<SingleFlightShard<K, V>>,
    key: K,
    compute: F,
) -> Result<Arc<V>, WorldStorageError>
where
    K: Copy + Eq + std::hash::Hash,
    F: FnOnce() -> Result<Arc<V>, WorldStorageError>,
{
    match try_get_or_compute_single_flight(shard_lock, key, compute)? {
        SingleFlightAttempt::Ready(val) => Ok(val),
        SingleFlightAttempt::InFlight(slot) => slot.wait(),
    }
}

/// 面向多个独立 Region 的并发三层协调器（零全局单线程提交锁）。
pub struct RegionGenerationCoordinator {
    driver: Arc<dyn ThreeLayerRegionDriver>,
    world_instance_id: u64,
    cache_memory_counter: Option<Arc<AtomicUsize>>,
    region_shards: [Mutex<RegionShard>; REGION_SHARD_COUNT],
    snapshot_shards: [Mutex<SingleFlightShard<(i32, i32, i32), BaseSnapshot>>; BASE_SNAPSHOT_SHARDS],
    struct_shards: [Mutex<SingleFlightShard<(i32, i32, i32), StageOriginOutput>>; STRUCT_ORIGIN_SHARDS],
    deco_shards: [Mutex<SingleFlightShard<(i32, i32, i32), StageOriginOutput>>; DECO_ORIGIN_SHARDS],
    shutdown: AtomicBool,
}

impl std::fmt::Debug for RegionGenerationCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegionGenerationCoordinator")
            .field("world_instance_id", &self.world_instance_id)
            .field("fingerprint", &format_args!("{:#018x}", self.driver.generator_fingerprint()))
            .field("shutdown", &self.shutdown.load(Ordering::Relaxed))
            .finish()
    }
}

impl RegionGenerationCoordinator {
    pub fn new(
        driver: Arc<dyn ThreeLayerRegionDriver>,
        cache_memory_counter: Option<Arc<AtomicUsize>>,
    ) -> Self {
        Self {
            driver,
            world_instance_id: NEXT_WORLD_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            cache_memory_counter,
            region_shards: std::array::from_fn(|_| Mutex::new(RegionShard::default())),
            snapshot_shards: std::array::from_fn(|_| {
                Mutex::new(SingleFlightShard::new(MAX_SNAPSHOTS_PER_SHARD))
            }),
            struct_shards: std::array::from_fn(|_| {
                Mutex::new(SingleFlightShard::new(MAX_STRUCT_ORIGINS_PER_SHARD))
            }),
            deco_shards: std::array::from_fn(|_| {
                Mutex::new(SingleFlightShard::new(MAX_DECO_ORIGINS_PER_SHARD))
            }),
            shutdown: AtomicBool::new(false),
        }
    }

    pub fn world_instance_id(&self) -> u64 {
        self.world_instance_id
    }

    pub fn driver(&self) -> &Arc<dyn ThreeLayerRegionDriver> {
        &self.driver
    }

    /// 关机或迁移围栏：递增全部活跃 `RegionOwner` 纪元并清空瞬态基础快照缓存，
    /// 使仍在飞行中的延迟 worker 结果无法越过所属 Region 边界发布。
    pub fn shutdown_and_fence(&self) {
        self.shutdown.store(true, Ordering::Release);
        for shard in &self.region_shards {
            let owners: Vec<Arc<Mutex<RegionOwner>>> = {
                let guard = shard.lock();
                guard.owners.values().cloned().collect()
            };
            for owner_arc in owners {
                let mut owner = owner_arc.lock();
                owner.advance_epoch();
                let _ = owner.mailbox.drain();
                owner.published_columns.clear();
            }
        }
        for shard in &self.snapshot_shards {
            let mut guard = shard.lock();
            guard.clear();
        }
        for shard in &self.struct_shards {
            let mut guard = shard.lock();
            guard.clear();
        }
        for shard in &self.deco_shards {
            let mut guard = shard.lock();
            guard.clear();
        }
    }

    /// 主动推进某一个 Region 的纪元（不阻塞其他 Region），用于隔离/取消测试与区域重构。
    pub fn advance_region_epoch(&self, key: RegionOwnerKey) -> Option<OwnerEpoch> {
        let owner = self.lookup_region_owner(key)?;
        let mut guard = owner.lock();
        Some(guard.advance_epoch())
    }

    /// 统计当前被追踪的 Region 数量。
    pub fn active_region_count(&self) -> usize {
        self.region_shards.iter().map(|s| s.lock().owners.len()).sum()
    }

    /// 读取特定区块在 `RegionOwner` 中的控制状态与纪元快照。
    pub fn region_chunk_state(
        &self,
        key: ChunkKey,
    ) -> Option<(OwnerEpoch, GenerationControlState, Option<ReadyCertificate>)> {
        let owner_key = RegionOwnerKey::region_of(
            key.dimension,
            key.position.x,
            key.position.z,
            DEFAULT_REGION_SIZE_CHUNKS,
        );
        let owner = self.lookup_region_owner(owner_key)?;
        let guard = owner.lock();
        let rec = guard.get_record(key.position.x, key.position.z)?;
        Some((guard.epoch, rec.state, rec.ready_certificate))
    }

    fn region_shard_index(key: RegionOwnerKey) -> usize {
        let mut h = (key.dimension as u64).wrapping_mul(0x9E37_79B9);
        h ^= (key.region_x as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= (key.region_z as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
        (h as usize) & (REGION_SHARD_COUNT - 1)
    }

    fn snapshot_shard_index(dim: i32, cx: i32, cz: i32) -> usize {
        let mut h = (dim as u64).wrapping_mul(0x9E37_79B9);
        h ^= (cx as u64).rotate_left(13);
        h ^= (cz as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
        (h as usize) & (BASE_SNAPSHOT_SHARDS - 1)
    }

    fn struct_shard_index(dim: i32, ox: i32, oz: i32) -> usize {
        let mut h = (dim as u64).wrapping_mul(0x9E37_79B9);
        h ^= (ox as u64).rotate_left(11);
        h ^= (oz as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
        (h as usize) & (STRUCT_ORIGIN_SHARDS - 1)
    }

    fn deco_shard_index(dim: i32, ox: i32, oz: i32) -> usize {
        let mut h = (dim as u64).wrapping_mul(0x9E37_79B9);
        h ^= (ox as u64).rotate_left(17);
        h ^= (oz as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
        (h as usize) & (DECO_ORIGIN_SHARDS - 1)
    }

    fn lookup_region_owner(&self, key: RegionOwnerKey) -> Option<Arc<Mutex<RegionOwner>>> {
        let shard = self.region_shards[Self::region_shard_index(key)].lock();
        shard.owners.get(&key).cloned()
    }

    fn get_or_create_region_owner(
        &self,
        key: RegionOwnerKey,
    ) -> Result<Arc<Mutex<RegionOwner>>, WorldStorageError> {
        let mut shard = self.region_shards[Self::region_shard_index(key)].lock();
        if let Some(existing) = shard.owners.get(&key) {
            return Ok(Arc::clone(existing));
        }

        // 有界 RegionOwner 淘汰：仅允许回收所有记录均已完成 Ready 的最旧 Region；
        // 绝不静默丢弃仍在进行中的未就绪 Region。
        if shard.owners.len() >= MAX_REGIONS_PER_SHARD {
            let mut evicted = false;
            let tries = shard.fifo.len();
            for _ in 0..tries {
                let Some(cand_key) = shard.fifo.pop_front() else {
                    break;
                };
                let can_evict = shard.owners.get(&cand_key).is_some_and(|arc| {
                    let owner = arc.lock();
                    owner.mailbox.is_empty()
                        && owner
                            .records
                            .values()
                            .all(|r| matches!(r.state, GenerationControlState::Ready | GenerationControlState::FailedTerminal))
                });
                if can_evict {
                    shard.owners.remove(&cand_key);
                    evicted = true;
                    break;
                } else {
                    shard.fifo.push_back(cand_key);
                }
            }
            if !evicted {
                return Err(WorldStorageError::capacity(format!(
                    "active region shard limit ({MAX_REGIONS_PER_SHARD}) reached for {key:?}"
                )));
            }
        }

        let created = Arc::new(Mutex::new(RegionOwner::new(
            key,
            DEFAULT_REGION_SIZE_CHUNKS,
            REGION_MAILBOX_MAX_MESSAGES,
            REGION_MAILBOX_MAX_BYTES,
        )));
        shard.fifo.push_back(key);
        shard.owners.insert(key, Arc::clone(&created));
        Ok(created)
    }

    fn try_get_or_prepare_base(
        &self,
        dim: i32,
        cx: i32,
        cz: i32,
        min_y: i32,
        max_y: i32,
    ) -> Result<SingleFlightAttempt<BaseSnapshot>, WorldStorageError> {
        let sidx = Self::snapshot_shard_index(dim, cx, cz);
        try_get_or_compute_single_flight(&self.snapshot_shards[sidx], (dim, cx, cz), || {
            let key = ChunkKey::new(dim, ChunkPosition::new(cx, cz));
            self.driver
                .prepare_base_snapshot(self.world_instance_id, key, min_y, max_y)
        })
    }

    fn get_or_solve_structure(
        &self,
        dim: i32,
        origin: OriginCell,
        view: &GenerationView,
    ) -> Result<Arc<StageOriginOutput>, WorldStorageError> {
        let sidx = Self::struct_shard_index(dim, origin.x, origin.z);
        get_or_compute_single_flight(&self.struct_shards[sidx], (dim, origin.x, origin.z), || {
            self.driver
                .solve_structure_origin(origin, view)
                .map(Arc::new)
        })
    }

    fn try_get_or_solve_decoration(
        &self,
        dim: i32,
        origin: OriginCell,
        view: &GenerationView,
    ) -> Result<SingleFlightAttempt<StageOriginOutput>, WorldStorageError> {
        let sidx = Self::deco_shard_index(dim, origin.x, origin.z);
        try_get_or_compute_single_flight(&self.deco_shards[sidx], (dim, origin.x, origin.z), || {
            self.driver
                .solve_decoration_origin(origin, view, &[])
                .map(Arc::new)
        })
    }

    /// 运行完整原生三层 + `RegionOwner` 协同流水线生成单个就绪区块列：
    /// 1. 向目标区块所属 `RegionOwner` 申请 `(owner_key, owner_epoch, attempt)` 票据并登记期望封包；
    /// 2. 无锁制备 `BaseSnapshot` 邻域快照，并提交 `BasePrepared`；
    /// 3. 无锁求解 Layer 2 结构与 Layer 3 装饰，投递 `SourceSealed` + `FragmentsBatch`；
    /// 4. 在 worker 私有 `TargetChunkTracker` 确定性组装出 `FinalCandidatePayload` + `ReadyCertificate`；
    /// 5. 投递 `FinalCandidatePrepared` 经所属 `RegionOwner` 校验发布。
    pub fn generate_column(
        &self,
        key: ChunkKey,
        min_y: i32,
        max_y: i32,
    ) -> Result<RegionColumnOutput, WorldStorageError> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(WorldStorageError::backend(
                "region generation coordinator is shutting down".to_string(),
            ));
        }

        let cx = key.position.x;
        let cz = key.position.z;
        let dim = key.dimension;
        let fp = self.driver.generator_fingerprint();

        // 在任意 Region 锁之外提前计算结构起源清单
        let struct_origins = self.driver.structure_origins_in_halo(cx, cz);
        let expected_struct: Vec<OriginCell> = struct_origins.iter().map(|(o, _)| *o).collect();
        let mut expected_deco = Vec::with_capacity(9);
        for ox in (cx - 1)..=(cx + 1) {
            for oz in (cz - 1)..=(cz + 1) {
                expected_deco.push(OriginCell::new(ox, oz));
            }
        }

        let owner_key = RegionOwnerKey::region_of(dim, cx, cz, DEFAULT_REGION_SIZE_CHUNKS);
        let owner_arc = self.get_or_create_region_owner(owner_key)?;

        // Phase 0: 向所属 RegionOwner 登记区块与期望闭包（瞬时持有本 Region 锁）
        let ticket = {
            let mut owner = owner_arc.lock();
            owner.register_chunk(cx, cz, fp).map_err(map_contract_err)?;
            let attempt = {
                let rec = owner
                    .get_record_mut(cx, cz)
                    .expect("chunk record was just registered");
                if !rec.structure_seals.expected.is_empty()
                    || !rec.decoration_seals.expected.is_empty()
                    || rec.state != GenerationControlState::Queued
                {
                    rec.begin_retry();
                }
                rec.register_expected_seals(GenerationStage::Structure, expected_struct)
                    .map_err(map_contract_err)?;
                rec.register_expected_seals(GenerationStage::Decoration, expected_deco.iter().copied())
                    .map_err(map_contract_err)?;
                rec.attempt
            };
            SubmissionTicket::new(owner_key, owner.epoch, cx, cz, attempt)
        };

        // Phase 1: 两遍非阻塞工作窃取制备 BaseSnapshot 邻域闭包（无 Region 锁）：
        // Pass 1 优先命中缓存并立刻认领未被其他 worker 占用的邻居计算，遇到正在飞行中的邻居先跳过；
        // Pass 2 再等待剩余飞行中邻居，显著消除多核邻域重叠时的队列阻塞。
        //
        // 闭包边界 = 目标 ±2：装饰按 3×3 origin 聚合，每个 origin 的 `FeatureAccess` 需要自身 ±1
        // （即目标 ±2）；结构足迹半径 > 2 的起源再按 `origin ± r` 追加。
        let mut needed_coords: Vec<(i32, i32)> = Vec::with_capacity(25 + struct_origins.len() * 9);
        for dx in -2..=2 {
            for dz in -2..=2 {
                needed_coords.push((cx + dx, cz + dz));
            }
        }
        for &(origin, radius) in &struct_origins {
            let r = i32::from(radius);
            if r > 0 {
                for sdx in -r..=r {
                    for sdz in -r..=r {
                        let bx = origin.x + sdx;
                        let bz = origin.z + sdz;
                        if (bx - cx).abs() > 2 || (bz - cz).abs() > 2 {
                            needed_coords.push((bx, bz));
                        }
                    }
                }
            }
        }
        let mut needed: Vec<Arc<BaseSnapshot>> = Vec::with_capacity(needed_coords.len());
        let mut target_base: Option<Arc<BaseSnapshot>> = None;
        let mut deferred_bases: Vec<(i32, i32, Arc<InFlightSlot<BaseSnapshot>>)> = Vec::new();
        let mut seen_extra = if needed_coords.len() > 25 {
            Some(std::collections::HashSet::with_capacity(needed_coords.len() - 25))
        } else {
            None
        };
        for (idx, &(bx, bz)) in needed_coords.iter().enumerate() {
            if idx >= 25 {
                if let Some(seen) = seen_extra.as_mut() {
                    if !seen.insert((bx, bz)) {
                        continue;
                    }
                }
            }
            match self.try_get_or_prepare_base(dim, bx, bz, min_y, max_y)? {
                SingleFlightAttempt::Ready(snap) => {
                    if bx == cx && bz == cz {
                        target_base = Some(Arc::clone(&snap));
                    }
                    needed.push(snap);
                }
                SingleFlightAttempt::InFlight(slot) => {
                    deferred_bases.push((bx, bz, slot));
                }
            }
        }
        for (bx, bz, slot) in deferred_bases {
            let snap = slot.wait()?;
            if bx == cx && bz == cz {
                target_base = Some(Arc::clone(&snap));
            }
            needed.push(snap);
        }
        let target_base = target_base.expect("center snapshot prepared");

        self.submit_and_process(
            &owner_arc,
            vec![WorkerSubmission::BasePrepared {
                ticket,
                snapshot: Arc::clone(&target_base),
            }],
        )?;

        let view = GenerationView::with_snapshots(
            dim,
            self.world_instance_id,
            fp,
            min_y,
            max_y,
            self.driver.air_block(),
            needed,
        )
        .map_err(map_contract_err)?;

        // Phase 2: 无锁求解 Layer 2 Structure Origins（单飞缓存）并提交 Seal + Fragment 批次
        let mut target_fragments: Vec<ChunkFragmentPayload> = Vec::new();
        let deco_uses_occupancy = self.driver.decoration_depends_on_occupancy();
        let mut occupancy_by_chunk: BTreeMap<(i32, i32), Vec<OccupancyAabb>> = BTreeMap::new();
        let mut stage_submissions = Vec::new();

        for (origin, _) in struct_origins {
            let out = self.get_or_solve_structure(dim, origin, &view)?;
            if deco_uses_occupancy {
                for (&(tx, tz), boxes) in &out.occupancy_by_target {
                    if (tx - cx).abs() <= 2 && (tz - cz).abs() <= 2 {
                        occupancy_by_chunk
                            .entry((tx, tz))
                            .or_default()
                            .extend_from_slice(boxes);
                    }
                }
            }
            let local_frags = out.fragments_by_target.get(&(cx, cz)).cloned().unwrap_or_default();
            let declared = local_frags.len() as u32;
            stage_submissions.push(WorkerSubmission::SourceSealed {
                ticket,
                stage: GenerationStage::Structure,
                origin,
                manifest_digest: out.manifest_digest,
                declared_fragments: declared,
            });
            if !local_frags.is_empty() {
                target_fragments.extend(local_frags.iter().cloned());
                stage_submissions.push(WorkerSubmission::FragmentsBatch {
                    ticket,
                    fragments: local_frags,
                    manifest_digest: out.manifest_digest,
                });
            }
        }
        if !stage_submissions.is_empty() {
            self.submit_and_process(&owner_arc, stage_submissions)?;
        }

        // Phase 3: 两遍非阻塞工作窃取求解 Layer 3 Decoration Origins 并提交 Seal + Fragment 批次
        let mut deco_results: [Option<Arc<StageOriginOutput>>; 9] = std::array::from_fn(|_| None);
        let mut deferred_decos: Vec<(usize, Arc<InFlightSlot<StageOriginOutput>>)> = Vec::new();
        for (idx, &origin) in expected_deco.iter().enumerate() {
            let mut local_boxes = Vec::new();
            if deco_uses_occupancy && !occupancy_by_chunk.is_empty() {
                for mx in (origin.x - 1)..=(origin.x + 1) {
                    for mz in (origin.z - 1)..=(origin.z + 1) {
                        if let Some(boxes) = occupancy_by_chunk.get(&(mx, mz)) {
                            local_boxes.extend_from_slice(boxes);
                        }
                    }
                }
            }
            if local_boxes.is_empty() {
                match self.try_get_or_solve_decoration(dim, origin, &view)? {
                    SingleFlightAttempt::Ready(out) => {
                        deco_results[idx] = Some(out);
                    }
                    SingleFlightAttempt::InFlight(slot) => {
                        deferred_decos.push((idx, slot));
                    }
                }
            } else {
                deco_results[idx] = Some(Arc::new(
                    self.driver.solve_decoration_origin(origin, &view, &local_boxes)?,
                ));
            }
        }
        for (idx, slot) in deferred_decos {
            deco_results[idx] = Some(slot.wait()?);
        }

        let mut deco_submissions = Vec::with_capacity(18);
        for (origin, out_opt) in expected_deco.into_iter().zip(deco_results) {
            let out = out_opt.expect("decoration origin solved");
            let local_frags = out.fragments_by_target.get(&(cx, cz)).cloned().unwrap_or_default();
            let declared = local_frags.len() as u32;
            deco_submissions.push(WorkerSubmission::SourceSealed {
                ticket,
                stage: GenerationStage::Decoration,
                origin,
                manifest_digest: out.manifest_digest,
                declared_fragments: declared,
            });
            if !local_frags.is_empty() {
                target_fragments.extend(local_frags.iter().cloned());
                deco_submissions.push(WorkerSubmission::FragmentsBatch {
                    ticket,
                    fragments: local_frags,
                    manifest_digest: out.manifest_digest,
                });
            }
        }
        self.submit_and_process(&owner_arc, deco_submissions)?;

        // Phase 4: 在私有 TargetChunkTracker 上确定性拼装并递交所属 RegionOwner 验签发布
        let mut tracker = TargetChunkTracker::new(
            dim,
            cx,
            cz,
            TARGET_TRACKER_MAX_FRAGMENTS,
            TARGET_TRACKER_MAX_BYTES,
        );
        tracker.set_base(target_base);
        for frag in target_fragments {
            tracker.push_fragment(frag).map_err(map_contract_err)?;
        }
        let (candidate, certificate) = tracker
            .assemble_with_counter(ticket, self.cache_memory_counter.clone())
            .map_err(map_contract_err)?;
        let assembly_digest = candidate.assembly_digest;

        let events = self.submit_and_process(
            &owner_arc,
            vec![WorkerSubmission::FinalCandidatePrepared {
                ticket,
                candidate,
                certificate,
            }],
        )?;

        for ev in events {
            if let RegionPublishEvent::ColumnPublished {
                chunk_x,
                chunk_z,
                column,
                certificate,
            } = ev
            {
                if chunk_x == cx && chunk_z == cz {
                    // 移交所有权给 WorldChunkProvider 缓存后立即从 RegionOwner 瞬态交接表移除，
                    // 避免 RegionOwner 永久持有第二份 Arc<ChunkColumn> 导致缓存 LRU 无法回收。
                    owner_arc.lock().published_columns.remove(&(cx, cz));
                    return Ok(RegionColumnOutput {
                        column,
                        certificate,
                        assembly_digest,
                    });
                }
            }
        }

        // 若同一时间被其他线程协同 drain 走了 published 事件，直接取走已发布的 authoritative column
        let mut owner = owner_arc.lock();
        if owner.epoch != ticket.epoch {
            return Err(map_contract_err(GenerationContractError::StaleOwnerEpoch {
                region_x: owner_key.region_x,
                region_z: owner_key.region_z,
                expected: owner.epoch,
                received: ticket.epoch,
            }));
        }
        if let Some(col) = owner.published_columns.remove(&(cx, cz)) {
            let rec = owner.get_record(cx, cz);
            if let Some(cert) = rec.and_then(|r| r.ready_certificate) {
                return Ok(RegionColumnOutput {
                    column: col,
                    certificate: cert,
                    assembly_digest,
                });
            }
        }
        Err(WorldStorageError::backend(format!(
            "region owner {owner_key:?} did not publish chunk ({cx},{cz}) after FinalCandidatePrepared"
        )))
    }

    fn submit_and_process(
        &self,
        owner_arc: &Arc<Mutex<RegionOwner>>,
        submissions: Vec<WorkerSubmission>,
    ) -> Result<Vec<RegionPublishEvent>, WorldStorageError> {
        if submissions.is_empty() {
            return Ok(Vec::new());
        }
        let mut owner = owner_arc.lock();
        for sub in submissions {
            owner.mailbox.send(sub).map_err(map_contract_err)?;
        }
        owner.process_mailbox().map_err(map_contract_err)
    }
}

fn map_contract_err(err: GenerationContractError) -> WorldStorageError {
    match err {
        GenerationContractError::MailboxSaturated { .. }
        | GenerationContractError::DependencyBudgetExceeded { .. } => {
            WorldStorageError::capacity(err.to_string())
        }
        _ => WorldStorageError::backend(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{BlockRuntimeId, Chunk};
    use crate::generation::identity::{checked_ordinal, FeatureId, FeatureType, FragmentId};
    use crate::generation::owner::FragmentBlockWrite;
    use crate::storage::{
        InMemoryWorldStorage, WorldChunkProvider, WorldGenerator, WorldStorage,
    };
    use std::collections::BTreeSet;
    use std::thread;

    struct MockThreeLayerDriver {
        fp: u64,
    }

    impl ThreeLayerRegionDriver for MockThreeLayerDriver {
        fn generator_fingerprint(&self) -> u64 {
            self.fp
        }

        fn air_block(&self) -> BlockRuntimeId {
            BlockRuntimeId(0)
        }

        fn prepare_base_snapshot(
            &self,
            world_instance_id: u64,
            key: ChunkKey,
            min_y: i32,
            max_y: i32,
        ) -> Result<Arc<BaseSnapshot>, WorldStorageError> {
            let mut chunk = Chunk::empty(key.position, key.dimension, min_y, max_y);
            for lx in 0..16 {
                for lz in 0..16 {
                    chunk.set_block_at(0, lx, 64, lz, BlockRuntimeId(1));
                }
            }
            Ok(Arc::new(BaseSnapshot::new(
                key.dimension,
                key.position,
                world_instance_id,
                self.fp,
                min_y,
                max_y,
                Arc::new(chunk),
                [64; 256],
            )))
        }

        fn structure_origins_in_halo(&self, cx: i32, cz: i32) -> Vec<(OriginCell, u8)> {
            if (-1..=1).contains(&cx) && (-1..=1).contains(&cz) {
                vec![(OriginCell::new(0, 0), 1)]
            } else {
                Vec::new()
            }
        }

        fn solve_structure_origin(
            &self,
            origin: OriginCell,
            view: &GenerationView,
        ) -> Result<StageOriginOutput, WorldStorageError> {
            // 读取中心高度确认 GenerationView 就绪
            let h = view.surface_height_at(origin.x * 16, origin.z * 16).map_err(map_contract_err)?;
            let mut frags = BTreeMap::new();
            let mut occ = BTreeMap::new();
            let feature = FeatureId {
                generator_fingerprint: self.fp,
                dimension: view.dimension(),
                stage: GenerationStage::Structure,
                feature_type: FeatureType::DesertWell,
                origin,
                candidate_ordinal: checked_ordinal(0).unwrap(),
            };
            frags.insert(
                (1, 0),
                vec![ChunkFragmentPayload {
                    fragment_id: FragmentId {
                        feature,
                        target_x: 1,
                        target_z: 0,
                        part_index: 0,
                    },
                    writes: vec![FragmentBlockWrite {
                        local_x: 2,
                        y: h + 1,
                        local_z: 2,
                        runtime_id: 24,
                        layer: 0,
                    }],
                }],
            );
            occ.insert(
                (1, 0),
                vec![OccupancyAabb {
                    min_x: 16,
                    min_y: h,
                    min_z: 0,
                    max_x: 20,
                    max_y: h + 10,
                    max_z: 10,
                }],
            );
            Ok(StageOriginOutput {
                origin,
                manifest_digest: 0x55AA,
                fragments_by_target: frags,
                occupancy_by_target: occ,
            })
        }

        fn solve_decoration_origin(
            &self,
            origin: OriginCell,
            view: &GenerationView,
            occupancy_boxes: &[OccupancyAabb],
        ) -> Result<StageOriginOutput, WorldStorageError> {
            let h = view.surface_height_at(origin.x * 16, origin.z * 16).map_err(map_contract_err)?;
            let mut frags = BTreeMap::new();
            let wx = origin.x * 16 + 2;
            let wz = origin.z * 16 + 2;
            if !occupancy_boxes.iter().any(|b| b.contains(wx, h + 1, wz)) {
                let feature = FeatureId {
                    generator_fingerprint: self.fp,
                    dimension: view.dimension(),
                    stage: GenerationStage::Decoration,
                    feature_type: FeatureType::Tree,
                    origin,
                    candidate_ordinal: 0,
                };
                frags.insert(
                    (origin.x, origin.z),
                    vec![ChunkFragmentPayload {
                        fragment_id: FragmentId {
                            feature,
                            target_x: origin.x,
                            target_z: origin.z,
                            part_index: 0,
                        },
                        writes: vec![FragmentBlockWrite {
                            local_x: 2,
                            y: h + 1,
                            local_z: 2,
                            runtime_id: 17,
                            layer: 0,
                        }],
                    }],
                );
            }
            Ok(StageOriginOutput {
                origin,
                manifest_digest: 0x1234,
                fragments_by_target: frags,
                occupancy_by_target: BTreeMap::new(),
            })
        }
    }

    struct MockDriverGenerator {
        driver: Arc<MockThreeLayerDriver>,
    }

    impl WorldGenerator for MockDriverGenerator {
        fn generate_chunk(
            &self,
            _request: crate::storage::ChunkGenerationRequest,
        ) -> Result<Option<Chunk>, WorldStorageError> {
            unreachable!("native RegionOwner path handles generation cleanly")
        }

        fn three_layer_driver(&self) -> Option<Arc<dyn ThreeLayerRegionDriver>> {
            Some(self.driver.clone())
        }
    }

    #[test]
    fn region_coordinator_publishes_concurrent_regions_and_persists_records() {
        let storage = Arc::new(InMemoryWorldStorage::default());
        let driver = Arc::new(MockThreeLayerDriver { fp: 0xDEAD_BEEF });
        let gen = Arc::new(MockDriverGenerator { driver });
        let provider = WorldChunkProvider::new(storage)
            .with_generator(gen)
            .with_generator_fingerprint(0xDEAD_BEEF);

        // 跨越 4 个不同 2x2 Region 的区块并发生成
        let coords = [(0, 0), (1, 0), (4, 0), (-3, -3), (6, 6)];
        let handles: Vec<_> = coords
            .into_iter()
            .map(|(x, z)| {
                let p = provider.clone();
                thread::spawn(move || {
                    let key = ChunkKey::new(0, ChunkPosition::new(x, z));
                    let col = p.load_chunk(key, -64, 319).unwrap().unwrap();
                    (key, col)
                })
            })
            .collect();

        let mut loaded = Vec::new();
        for h in handles {
            loaded.push(h.join().unwrap());
        }

        let coordinator = provider.generation_coordinator().expect("coordinator installed");
        let regions: BTreeSet<_> = loaded
            .iter()
            .map(|(k, _)| {
                RegionOwnerKey::region_of(k.dimension, k.position.x, k.position.z, DEFAULT_REGION_SIZE_CHUNKS)
            })
            .collect();
        assert_eq!(regions.len(), 4, "chunks span 4 independent regions");
        assert_eq!(coordinator.active_region_count(), 4);

        for (key, col) in loaded {
            let cert = col.ready_certificate().expect("ready certificate set");
            cert.validate().unwrap();
            let (epoch, state, _) = coordinator.region_chunk_state(key).unwrap();
            assert!(epoch >= 1);
            assert_eq!(state, GenerationControlState::Ready);
            // (1,0) 内结构保护了 (18,65,2)，结构写入 24 而树木未覆盖
            if key.position == ChunkPosition::new(1, 0) {
                assert_eq!(col.read().block_at(2, 65, 2), Some(BlockRuntimeId(24)));
            } else {
                assert_eq!(col.read().block_at(2, 65, 2), Some(BlockRuntimeId(17)));
            }
        }
    }

    #[test]
    fn coordinator_shutdown_fences_subsequent_submissions_and_releases_snapshots() {
        let driver = Arc::new(MockThreeLayerDriver { fp: 0xCAFE });
        let coord = RegionGenerationCoordinator::new(driver, None);
        let key = ChunkKey::new(0, ChunkPosition::new(0, 0));
        let out = coord.generate_column(key, -64, 319).unwrap();
        assert!(out.certificate.validate().is_ok());

        // 验证与 WorldStorage::commit_final_chunk + load_generation_record 的持久化往返闭环
        let storage = InMemoryWorldStorage::default();
        let rec = crate::generation::PersistedGenerationRecord {
            dimension: 0,
            chunk_x: 0,
            chunk_z: 0,
            generator_fingerprint: 0xCAFE,
            assembly_digest: out.assembly_digest,
            attempt: 1,
            certificate: out.certificate,
        };
        storage
            .commit_final_chunk(key, out.column.read().clone(), rec.clone())
            .unwrap();
        assert_eq!(storage.load_generation_record(key).unwrap(), Some(rec));

        coord.shutdown_and_fence();
        let owner_key = RegionOwnerKey::region_of(0, 0, 0, DEFAULT_REGION_SIZE_CHUNKS);
        let (epoch, state, _) = coord.region_chunk_state(key).unwrap();
        assert_eq!(epoch, 2, "shutdown advances region owner epoch");
        assert_eq!(state, GenerationControlState::Ready);
        assert!(coord.generate_column(ChunkKey::new(0, ChunkPosition::new(2, 2)), -64, 319).is_err());
        let _ = owner_key;
    }

    #[test]
    fn coordinator_deduplicates_base_and_decoration_origins_across_adjacent_and_concurrent_chunks() {
        struct CountingDriver {
            fp: u64,
            base_calls: AtomicUsize,
            deco_calls: AtomicUsize,
        }

        impl ThreeLayerRegionDriver for CountingDriver {
            fn generator_fingerprint(&self) -> u64 {
                self.fp
            }

            fn air_block(&self) -> BlockRuntimeId {
                BlockRuntimeId(0)
            }

            fn prepare_base_snapshot(
                &self,
                world_instance_id: u64,
                key: ChunkKey,
                min_y: i32,
                max_y: i32,
            ) -> Result<Arc<BaseSnapshot>, WorldStorageError> {
                self.base_calls.fetch_add(1, Ordering::Relaxed);
                // 模拟轻微耗时以验证多线程并发时的 single-flight 合并
                thread::sleep(std::time::Duration::from_millis(2));
                let mut chunk = Chunk::empty(key.position, key.dimension, min_y, max_y);
                chunk.set_block_at(0, 0, 64, 0, BlockRuntimeId(1));
                Ok(Arc::new(BaseSnapshot::new(
                    key.dimension,
                    key.position,
                    world_instance_id,
                    self.fp,
                    min_y,
                    max_y,
                    Arc::new(chunk),
                    [64; 256],
                )))
            }

            fn structure_origins_in_halo(&self, _cx: i32, _cz: i32) -> Vec<(OriginCell, u8)> {
                Vec::new()
            }

            fn solve_structure_origin(
                &self,
                origin: OriginCell,
                _view: &GenerationView,
            ) -> Result<StageOriginOutput, WorldStorageError> {
                Ok(StageOriginOutput {
                    origin,
                    fragments_by_target: BTreeMap::new(),
                    occupancy_by_target: BTreeMap::new(),
                    manifest_digest: 0,
                })
            }

            fn solve_decoration_origin(
                &self,
                origin: OriginCell,
                _view: &GenerationView,
                _occupancy_boxes: &[OccupancyAabb],
            ) -> Result<StageOriginOutput, WorldStorageError> {
                self.deco_calls.fetch_add(1, Ordering::Relaxed);
                thread::sleep(std::time::Duration::from_millis(2));
                Ok(StageOriginOutput {
                    origin,
                    fragments_by_target: BTreeMap::new(),
                    occupancy_by_target: BTreeMap::new(),
                    manifest_digest: 1,
                })
            }
        }

        let driver = Arc::new(CountingDriver {
            fp: 0x1234_5678,
            base_calls: AtomicUsize::new(0),
            deco_calls: AtomicUsize::new(0),
        });
        let coord = Arc::new(RegionGenerationCoordinator::new(driver.clone(), None));

        // 2x2 相邻区块：无缓存时需要 4*25=100 次 base 与 4*9=36 次 deco；
        // 有 single-flight + 分片缓存后，理论精确值应为 (2+4)^2=36 次 base 与 (2+2)^2=16 次 deco。
        let coords = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let handles: Vec<_> = coords
            .into_iter()
            .map(|(x, z)| {
                let c = Arc::clone(&coord);
                thread::spawn(move || {
                    c.generate_column(ChunkKey::new(0, ChunkPosition::new(x, z)), -64, 319)
                        .unwrap()
                })
            })
            .collect();
        for h in handles {
            let out = h.join().unwrap();
            assert!(out.certificate.validate().is_ok());
        }

        assert_eq!(
            driver.base_calls.load(Ordering::Relaxed),
            36,
            "single-flight base cache must compute each 6x6 halo snapshot exactly once"
        );
        assert_eq!(
            driver.deco_calls.load(Ordering::Relaxed),
            16,
            "single-flight deco cache must compute each 4x4 decoration origin exactly once"
        );

        coord.shutdown_and_fence();
        let remaining_snaps: usize = coord.snapshot_shards.iter().map(|s| s.lock().map.len()).sum();
        let remaining_decos: usize = coord.deco_shards.iter().map(|s| s.lock().map.len()).sum();
        assert_eq!(remaining_snaps, 0);
        assert_eq!(remaining_decos, 0);
    }

    #[test]
    fn provider_evicts_three_layer_columns_past_cache_limit_without_capacity_rejection() {
        let storage = Arc::new(InMemoryWorldStorage::default());
        let driver = Arc::new(MockThreeLayerDriver { fp: 0xBEEF_CAFE });
        let gen = Arc::new(MockDriverGenerator { driver });
        let provider = WorldChunkProvider::new(storage)
            .with_generator(gen)
            .with_generator_fingerprint(0xBEEF_CAFE)
            .with_cache_limit(4);

        // 连续生成 24 个不同区块（远超 4 槽上限），验证 RegionOwner 移交后不再滞留多余 Arc，
        // 缓存 LRU 可以正常淘汰旧列而不触发 [world.storage.capacity] 拒绝。
        for x in 0..24 {
            let key = ChunkKey::new(0, ChunkPosition::new(x, 0));
            let col = provider
                .load_chunk(key, -64, 319)
                .expect("column should load without capacity rejection")
                .expect("column present");
            assert!(col.ready_certificate().is_some());
            // 释放调用方句柄，使 cache 成为唯一所有者（strong_count == 1）
            drop(col);
        }
    }
}
