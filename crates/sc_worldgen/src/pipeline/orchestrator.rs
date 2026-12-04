//! Phase 4 本地三层并行与确定性拼装协调器：
//! 在单一入口按 `Layer 1 (Base + Beardifier) -> Layer 2 (Structure) -> Layer 3 (Decoration)`
//! 严格依赖顺序求解目标区块 `(cx, cz)`，并通过有界基础快照缓存摊薄邻域 `±2/±1` 计算开销。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};

use sc_world::chunk::{Chunk, ChunkPosition};
use sc_world::generation::identity::OriginCell;
use sc_world::generation::owner::{
    ChunkFragmentPayload, RegionOwnerKey, SubmissionTicket, DEFAULT_REGION_SIZE_CHUNKS,
};
use sc_world::generation::tracker::TargetChunkTracker;
use sc_world::generation::view::{BaseSnapshot, GenerationView};
use sc_world::storage::{BlockSpilloverWrite, ChunkKey, GeneratedChunk, WorldStorageError};

use crate::block_map::BuiltinBlockIds;
use crate::config::DimensionKind;
use crate::layer1_base::BaseLayerGenerator;
use crate::layer2_structure::{ChunkBeardifier, StructureLayerSolver, StructureOccupancyMask};
use crate::layer3_decoration::{DecorationLayerSolver, DecorationOriginResult, DecorationScope};
use crate::pipeline::timing::{StageScope, StageTimings};

const CACHE_SHARDS: usize = 16;
const MAX_CACHED_BASE_PER_SHARD: usize = 64;
const MAX_CACHED_ORIGIN_PER_SHARD: usize = 64;

#[inline]
fn chunk_shard(cx: i32, cz: i32) -> usize {
    ((cx.wrapping_mul(73856093) ^ cz.wrapping_mul(19349663)) as usize) & (CACHE_SHARDS - 1)
}

#[derive(Debug)]
struct InFlightSlot<V> {
    state: Mutex<Option<Option<V>>>,
    cvar: Condvar,
}

impl<V> InFlightSlot<V> {
    fn new() -> Self {
        Self {
            state: Mutex::new(None),
            cvar: Condvar::new(),
        }
    }

    fn complete(&self, val: Option<V>) {
        let mut guard = self.state.lock();
        *guard = Some(val);
        self.cvar.notify_all();
    }

    fn wait(&self) -> Option<V>
    where
        V: Clone,
    {
        let mut guard = self.state.lock();
        while guard.is_none() {
            self.cvar.wait(&mut guard);
        }
        guard.as_ref().and_then(|o| o.clone())
    }
}

#[derive(Debug)]
struct BoundedShardCache<V> {
    map: HashMap<(i32, i32), V>,
    fifo: VecDeque<(i32, i32)>,
    in_flight: HashMap<(i32, i32), Arc<InFlightSlot<V>>>,
    capacity: usize,
}

impl<V: Clone> BoundedShardCache<V> {
    fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::with_capacity(capacity),
            fifo: VecDeque::with_capacity(capacity),
            in_flight: HashMap::new(),
            capacity,
        }
    }

    fn insert(&mut self, key: (i32, i32), val: V) -> V {
        if let Some(existing) = self.map.get(&key) {
            return existing.clone();
        }
        if self.fifo.len() >= self.capacity {
            if let Some(old) = self.fifo.pop_front() {
                self.map.remove(&old);
            }
        }
        self.fifo.push_back(key);
        self.map.insert(key, val.clone());
        val
    }

    fn clear(&mut self) {
        self.map.clear();
        self.fifo.clear();
    }
}

fn get_or_compute_single_flight<V, E, F>(
    shard_mutex: &Mutex<BoundedShardCache<V>>,
    key: (i32, i32),
    compute: F,
) -> Result<V, E>
where
    V: Clone,
    F: FnOnce() -> Result<V, E>,
{
    loop {
        let wait_slot = {
            let mut shard = shard_mutex.lock();
            if let Some(hit) = shard.map.get(&key) {
                return Ok(hit.clone());
            }
            if let Some(slot) = shard.in_flight.get(&key) {
                Some(Arc::clone(slot))
            } else {
                let slot = Arc::new(InFlightSlot::new());
                shard.in_flight.insert(key, Arc::clone(&slot));
                drop(shard);

                struct InFlightGuard<'a, V: Clone> {
                    shard_mutex: &'a Mutex<BoundedShardCache<V>>,
                    key: (i32, i32),
                    slot: Arc<InFlightSlot<V>>,
                    completed: bool,
                }
                impl<V: Clone> Drop for InFlightGuard<'_, V> {
                    fn drop(&mut self) {
                        if !self.completed {
                            self.shard_mutex.lock().in_flight.remove(&self.key);
                            self.slot.complete(None);
                        }
                    }
                }

                let mut guard = InFlightGuard {
                    shard_mutex,
                    key,
                    slot: Arc::clone(&slot),
                    completed: false,
                };
                match compute() {
                    Ok(val) => {
                        let stored = {
                            let mut shard = shard_mutex.lock();
                            shard.in_flight.remove(&key);
                            shard.insert(key, val)
                        };
                        guard.completed = true;
                        slot.complete(Some(stored.clone()));
                        return Ok(stored);
                    }
                    Err(err) => {
                        shard_mutex.lock().in_flight.remove(&key);
                        guard.completed = true;
                        slot.complete(None);
                        return Err(err);
                    }
                }
            }
        };

        if let Some(slot) = wait_slot {
            if let Some(val) = slot.wait() {
                return Ok(val);
            }
        }
    }
}

/// 目标区块的三层生成完整输出清单，供 `RegionOwner` 集成与测试断言跨区块碎片投影。
#[derive(Clone, Debug)]
pub struct ThreeLayerTargetBundle {
    pub chunk: Chunk,
    pub base_snapshot: Arc<BaseSnapshot>,
    pub applied_fragments: Vec<ChunkFragmentPayload>,
    pub outgoing_fragments: Vec<ChunkFragmentPayload>,
    pub target_occupancy: StructureOccupancyMask,
}

/// 三层生成协调器（无跨层长锁，仅分片有界缓存不可变 `Arc<BaseSnapshot>` 与无掩码 `DecorationOriginResult`）。
#[derive(Debug)]
pub struct ThreeLayerLocalOrchestrator {
    dim_id: i32,
    dimension: DimensionKind,
    min_y: i32,
    max_y: i32,
    generator_fingerprint: u64,
    world_instance_id: u64,
    blocks: BuiltinBlockIds,
    layer1: Arc<BaseLayerGenerator>,
    layer2: Arc<StructureLayerSolver>,
    layer3: Arc<DecorationLayerSolver>,
    decoration_scope: DecorationScope,
    base_cache: [Mutex<BoundedShardCache<Arc<BaseSnapshot>>>; CACHE_SHARDS],
    origin_cache: [Mutex<BoundedShardCache<Arc<DecorationOriginResult>>>; CACHE_SHARDS],
    timings: Arc<StageTimings>,
}

impl ThreeLayerLocalOrchestrator {
    pub fn new(
        dimension: DimensionKind,
        min_y: i32,
        max_y: i32,
        generator_fingerprint: u64,
        world_instance_id: u64,
        layer1: Arc<BaseLayerGenerator>,
        layer2: Arc<StructureLayerSolver>,
        layer3: Arc<DecorationLayerSolver>,
    ) -> Self {
        Self {
            dim_id: dimension.numeric_id(),
            dimension,
            min_y,
            max_y,
            generator_fingerprint,
            world_instance_id,
            blocks: BuiltinBlockIds::resolve_default(),
            layer1,
            layer2,
            layer3,
            decoration_scope: DecorationScope::Neighborhood,
            base_cache: std::array::from_fn(|_| {
                Mutex::new(BoundedShardCache::new(MAX_CACHED_BASE_PER_SHARD))
            }),
            origin_cache: std::array::from_fn(|_| {
                Mutex::new(BoundedShardCache::new(MAX_CACHED_ORIGIN_PER_SHARD))
            }),
            timings: Arc::new(StageTimings::new()),
        }
    }

    /// 共享的阶段计时探针（默认关闭；基准/诊断显式 `enable()`）。
    pub fn stage_timings(&self) -> &Arc<StageTimings> {
        &self.timings
    }

    /// 注入外部共享的阶段计时探针（供 `BuiltinWorldGenerator` 统一暴露）。
    pub fn with_stage_timings(mut self, timings: Arc<StageTimings>) -> Self {
        self.timings = timings;
        self
    }

    /// 指定装饰聚合范围（生产默认邻域聚合；单区块对拍用 `CenterOnly`）。
    pub fn with_decoration_scope(mut self, scope: DecorationScope) -> Self {
        self.decoration_scope = scope;
        self
    }

    pub fn cached_base_count(&self) -> usize {
        self.base_cache
            .iter()
            .map(|shard| shard.lock().map.len())
            .sum()
    }

    pub fn clear_base_cache(&self) {
        for shard in &self.base_cache {
            shard.lock().clear();
        }
        for shard in &self.origin_cache {
            shard.lock().clear();
        }
    }

    /// 懒加载并分片缓存不可变 Layer 1 `BaseSnapshot`（同键 single-flight 去重，锁绝不跨越计算边界）。
    pub fn get_or_build_base(&self, cx: i32, cz: i32) -> Arc<BaseSnapshot> {
        let shard = &self.base_cache[chunk_shard(cx, cz)];
        get_or_compute_single_flight(shard, (cx, cz), || -> Result<_, std::convert::Infallible> {
            let beard =
                ChunkBeardifier::for_chunk_filtered(&self.layer2.planner, cx, cz, |kind, ax, gy, az| {
                    self.layer1
                        .biome_dense_at(ax, gy, az)
                        .and_then(|dense| self.layer1.biome_name_of(dense))
                        .is_none_or(|name| self.layer2.is_biome_name_eligible(kind, name))
                });
            let (chunk, height_map) = self.layer1.generate_base_chunk_with_beardifier(cx, cz, &beard);
            Ok(Arc::new(BaseSnapshot::new(
                self.dim_id,
                ChunkPosition::new(cx, cz),
                self.world_instance_id,
                self.generator_fingerprint,
                self.min_y,
                self.max_y,
                Arc::new(chunk),
                height_map,
            )))
        })
        .unwrap_or_else(|e| match e {})
    }

    fn get_or_solve_origin(
        &self,
        ox: i32,
        oz: i32,
        view: &GenerationView,
    ) -> Result<Arc<DecorationOriginResult>, WorldStorageError> {
        let shard = &self.origin_cache[chunk_shard(ox, oz)];
        get_or_compute_single_flight(shard, (ox, oz), || {
            Ok(Arc::new(
                self.layer3
                    .solve_origin(OriginCell::new(ox, oz), view, &[])
                    .map_err(|e| WorldStorageError::backend(format!("layer3: {e}")))?,
            ))
        })
    }

    /// 为目标区块 `(cx, cz)` 构建完整三层结果（Layer 1 -> Layer 2 Structure -> Layer 3 Decoration -> TargetChunkTracker 确定性组装）。
    pub fn generate_target_bundle(&self, cx: i32, cz: i32) -> Result<ThreeLayerTargetBundle, WorldStorageError> {
        let mut needed_snapshots: BTreeMap<(i32, i32), Arc<BaseSnapshot>> = BTreeMap::new();
        // 1. 基础 5x5 Halo 供 Layer 3 3x3 origin cell 的各 3x3 读取视图复用
        let base_scope = StageScope::new(&self.timings, |t| &t.orch_base);
        for dx in -2..=2 {
            for dz in -2..=2 {
                let x = cx + dx;
                let z = cz + dz;
                needed_snapshots.insert((x, z), self.get_or_build_base(x, z));
            }
        }

        // 2. 扫描结构规划网格 `±2` 区块范围，如有跨 2 块半径的大结构则补充其脚印所依赖的 `BaseSnapshot`
        let mut structure_origins = Vec::new();
        for ox in (cx - 2)..=(cx + 2) {
            for oz in (cz - 2)..=(cz + 2) {
                let starts = self.layer2.planner.starts_at_chunk(ox, oz);
                if starts.is_empty() {
                    continue;
                }
                let max_r = starts
                    .iter()
                    .map(|s| s.kind.footprint_radius_chunks())
                    .max()
                    .unwrap_or(0);
                if max_r > 0 {
                    for sdx in -max_r..=max_r {
                        for sdz in -max_r..=max_r {
                            let bx = ox + sdx;
                            let bz = oz + sdz;
                            needed_snapshots
                                .entry((bx, bz))
                                .or_insert_with(|| self.get_or_build_base(bx, bz));
                        }
                    }
                }
                structure_origins.push((ox, oz));
            }
        }

        let snapshots: Vec<Arc<BaseSnapshot>> = needed_snapshots.values().cloned().collect();
        let target_base = needed_snapshots
            .get(&(cx, cz))
            .cloned()
            .unwrap_or_else(|| self.get_or_build_base(cx, cz));
        drop(base_scope);

        let view = GenerationView::with_snapshots(
            self.dim_id,
            self.world_instance_id,
            self.generator_fingerprint,
            self.min_y,
            self.max_y,
            self.blocks.air,
            snapshots,
        )
        .map_err(|e| WorldStorageError::backend(format!("view build: {e}")))?;

        let mut target_fragments: Vec<ChunkFragmentPayload> = Vec::new();
        let mut outgoing_fragments: Vec<ChunkFragmentPayload> = Vec::new();
        let mut occupancy_by_chunk: BTreeMap<(i32, i32), StructureOccupancyMask> = BTreeMap::new();

        // 3. Layer 2: 执行相关 Structure Origin，收集目标碎片及建筑保护掩码
        let layer2_scope = StageScope::new(&self.timings, |t| &t.orch_layer2);
        for (ox, oz) in structure_origins {
            let res = self
                .layer2
                .solve_origin(OriginCell::new(ox, oz), &view)
                .map_err(|e| WorldStorageError::backend(format!("layer2: {e}")))?;

            for ((tx, tz), frags) in res.fragments_by_target {
                if tx == cx && tz == cz {
                    target_fragments.extend(frags);
                } else if ox == cx && oz == cz {
                    outgoing_fragments.extend(frags);
                }
            }
            for ((tx, tz), mask) in res.occupancy_by_target {
                if (tx - cx).abs() <= 2 && (tz - cz).abs() <= 2 {
                    occupancy_by_chunk.entry((tx, tz)).or_default().merge_from(&mask);
                }
            }
        }
        drop(layer2_scope);

        // 4. Layer 3: 按确定性 Origin 顺序在 `±1` 范围求解装饰（尊重 StructureOccupancyMask；无掩码 Origin 或原版数据驱动路径复用分片缓存）
        let layer3_scope = StageScope::new(&self.timings, |t| &t.orch_layer3);
        let mut local_masks: Vec<&StructureOccupancyMask> = Vec::new();
        let has_occupancy = self.layer3.catalog.vanilla.is_none() && !occupancy_by_chunk.is_empty();
        // 装饰聚合范围：邻域聚合保证「乱序幂等 + 跨块完整」，单区块对拍时只解中心起源。
        let (ox_lo, ox_hi, oz_lo, oz_hi) = match self.decoration_scope {
            DecorationScope::CenterOnly => (cx, cx, cz, cz),
            DecorationScope::Neighborhood => (cx - 1, cx + 1, cz - 1, cz + 1),
        };
        for ox in ox_lo..=ox_hi {
            for oz in oz_lo..=oz_hi {
                local_masks.clear();
                if has_occupancy {
                    for mx in (ox - 1)..=(ox + 1) {
                        for mz in (oz - 1)..=(oz + 1) {
                            if let Some(m) = occupancy_by_chunk.get(&(mx, mz)) {
                                local_masks.push(m);
                            }
                        }
                    }
                }
                let res = if local_masks.is_empty() {
                    self.get_or_solve_origin(ox, oz, &view)?
                } else {
                    Arc::new(
                        self.layer3
                            .solve_origin(OriginCell::new(ox, oz), &view, &local_masks)
                            .map_err(|e| WorldStorageError::backend(format!("layer3: {e}")))?,
                    )
                };

                if let Some(frags) = res.fragments_by_target.get(&(cx, cz)) {
                    target_fragments.extend(frags.iter().cloned());
                }
                if ox == cx && oz == cz {
                    for (&(tx, tz), frags) in &res.fragments_by_target {
                        if tx != cx || tz != cz {
                            outgoing_fragments.extend(frags.iter().cloned());
                        }
                    }
                }
            }
        }
        drop(layer3_scope);

        // 5. TargetChunkTracker 确定性汇合拼装（与碎片顺序无关）
        let assemble_scope = StageScope::new(&self.timings, |t| &t.orch_assemble);
        let mut tracker = TargetChunkTracker::new(
            self.dim_id,
            cx,
            cz,
            4096,
            16 * 1024 * 1024,
        );
        tracker.set_base(Arc::clone(&target_base));
        for frag in &target_fragments {
            tracker
                .push_fragment(frag.clone())
                .map_err(|e| WorldStorageError::backend(format!("tracker push: {e}")))?;
        }
        let owner_key = RegionOwnerKey::region_of(self.dim_id, cx, cz, DEFAULT_REGION_SIZE_CHUNKS);
        let ticket = SubmissionTicket::new(owner_key, 1, cx, cz, 1);
        let (payload, _cert) = tracker
            .assemble(ticket)
            .map_err(|e| WorldStorageError::backend(format!("assemble: {e}")))?;

        let chunk = payload.column.read().clone();
        let target_occupancy = occupancy_by_chunk.remove(&(cx, cz)).unwrap_or_default();
        drop(assemble_scope);

        Ok(ThreeLayerTargetBundle {
            chunk,
            base_snapshot: target_base,
            applied_fragments: target_fragments,
            outgoing_fragments,
            target_occupancy,
        })
    }

    pub fn generate_chunk(&self, cx: i32, cz: i32) -> Result<Chunk, WorldStorageError> {
        Ok(self.generate_target_bundle(cx, cz)?.chunk)
    }

    /// 供需要查看或投递显式 `BlockSpilloverWrite` 的测试或兼容层使用；
    /// 在默认拉取型 `WorldGenerator` 适配中由于相邻区块已确定性自洽，可按需选择空或受限 spillover。
    pub fn generate_chunk_with_bounded_spillover(
        &self,
        cx: i32,
        cz: i32,
        max_spillover_writes: usize,
    ) -> Result<GeneratedChunk, WorldStorageError> {
        let bundle = self.generate_target_bundle(cx, cz)?;
        let mut spillover = Vec::new();
        for frag in &bundle.outgoing_fragments {
            let target_key = ChunkKey::new(
                self.dim_id,
                ChunkPosition::new(frag.fragment_id.target_x, frag.fragment_id.target_z),
            );
            for w in &frag.writes {
                if spillover.len() >= max_spillover_writes {
                    return Err(WorldStorageError::capacity(format!(
                        "generator spillover result exceeds the {max_spillover_writes}-write bound (dim={:?})",
                        self.dimension
                    )));
                }
                spillover.push(BlockSpilloverWrite {
                    key: target_key,
                    x: frag.fragment_id.target_x * 16 + i32::from(w.local_x),
                    y: w.y,
                    z: frag.fragment_id.target_z * 16 + i32::from(w.local_z),
                    layer: usize::from(w.layer),
                    block: sc_world::chunk::BlockRuntimeId(w.runtime_id),
                });
            }
        }
        Ok(GeneratedChunk {
            chunk: bundle.chunk,
            spillover,
        })
    }
}
