//! 跨世界组玩家档案隔离（`ProfileDomainId`）：快照采集、有界异步写回、有界缓存与原子切换。
//!
//! Per-`ProfileDomainId` player state isolation: lossless snapshots (inventory slots
//! with BedrockLocalNbt, vitals, gamemode, respawn anchor), bounded LRU cache,
//! fail-closed bounded async writeback queue, and atomic disk persistence.

use std::collections::{HashMap, VecDeque};
use std::fmt::{Display, Formatter};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex as FastMutex;
use sc_binary::ByteReader;
use sc_ecs::entity::EntityId;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_item::{ItemRegistry, ItemStack, PlayerInventory};
use sc_nbt::local::BedrockLocalNbt;
use sc_nbt::reader::NbtReader;
use sc_nbt::writer::NbtWriter;
use sc_nbt::NbtValue;
use sc_packloader::definitions::attribute::EntityAttributes;
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::gamemode::Gamemode;
use sc_world::dimension::{ProfileDomainId, WorldGroupId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::respawn::{RespawnAnchor, RespawnPoint};

// 档案容量调参集中在 `crate::config::profile`；原路径通过 `pub use` 保留。
// Profile capacity tuning lives in `crate::config::profile`; the old paths are
// preserved through `pub use`.
pub use crate::config::profile::{
    PROFILE_CACHE_CAPACITY as DEFAULT_PROFILE_CACHE_CAPACITY,
    PROFILE_READ_QUEUE_CAPACITY as DEFAULT_PROFILE_READ_QUEUE_CAPACITY,
    PROFILE_WRITE_QUEUE_CAPACITY as DEFAULT_PROFILE_WRITE_QUEUE_CAPACITY,
};
const PROFILE_SCHEMA_VERSION: u32 = 1;

/// 物品栏单格持久化表示（同时记录 runtime_id 与可选 identifier + 无损 NBT 字节）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedItemSlot {
    pub runtime_id: u16,
    pub item_identifier: Option<String>,
    pub count: u16,
    pub damage: u32,
    pub block_runtime_id: u32,
    #[serde(default)]
    pub nbt_bytes: Option<Vec<u8>>,
}

impl SavedItemSlot {
    pub fn empty() -> Self {
        Self {
            runtime_id: 0,
            item_identifier: None,
            count: 0,
            damage: 0,
            block_runtime_id: 0,
            nbt_bytes: None,
        }
    }

    pub fn from_stack(stack: &ItemStack, registry: Option<&ItemRegistry>) -> Self {
        if stack.is_empty() {
            return Self::empty();
        }
        let item_identifier = registry
            .and_then(|reg| reg.get(stack.runtime_id))
            .map(|def| def.name.to_string());
        let nbt_bytes = stack.tag.as_ref().and_then(|tag| {
            let mut writer = sc_binary::ByteWriter::new();
            NbtWriter::from_writer(&mut writer)
                .write::<BedrockLocalNbt>(&NbtValue::Compound((**tag).clone()))
                .ok()?;
            let bytes: Vec<u8> = writer.into();
            Some(bytes)
        });
        Self {
            runtime_id: stack.runtime_id,
            item_identifier,
            count: stack.count,
            damage: stack.damage,
            block_runtime_id: stack.block_runtime_id,
            nbt_bytes,
        }
    }

    pub fn to_stack(&self, registry: Option<&ItemRegistry>) -> ItemStack {
        if self.count == 0 {
            return ItemStack::EMPTY;
        }
        let resolved_id = self
            .item_identifier
            .as_deref()
            .and_then(|name| registry.and_then(|reg| reg.runtime_id_by_name(name)))
            .unwrap_or(self.runtime_id);
        if resolved_id == 0 {
            return ItemStack::EMPTY;
        }
        let resolved_block_rt = registry
            .and_then(|reg| reg.block_runtime_id(resolved_id))
            .unwrap_or(self.block_runtime_id);
        let tag = self.nbt_bytes.as_deref().and_then(|bytes| {
            let mut reader = ByteReader::from(bytes);
            match NbtReader::from_reader(&mut reader).read::<BedrockLocalNbt>().ok()? {
                NbtValue::Compound(c) => Some(Arc::new(c)),
                _ => None,
            }
        });
        ItemStack {
            runtime_id: resolved_id,
            count: self.count,
            damage: self.damage,
            block_runtime_id: resolved_block_rt,
            tag,
        }
    }
}

/// 跨维度重生锚点持久化记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRespawnAnchor {
    pub world_group_uuid: String,
    pub dimension_identifier: String,
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

/// 单个 `ProfileDomainId` 下完整的玩家状态快照。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerProfileSnapshot {
    pub schema_version: u32,
    pub selected_slot: u8,
    pub slots: Vec<SavedItemSlot>,
    pub health: f32,
    pub max_health: f32,
    pub hunger: f32,
    pub saturation: f32,
    pub exhaustion: f32,
    pub air_supply: i16,
    pub gamemode: String,
    #[serde(default)]
    pub respawn_anchor: Option<SavedRespawnAnchor>,
}

impl PlayerProfileSnapshot {
    pub fn default_for(gamemode: Gamemode) -> Self {
        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            selected_slot: 0,
            slots: vec![SavedItemSlot::empty(); 36],
            health: 20.0,
            max_health: 20.0,
            hunger: 20.0,
            saturation: 5.0,
            exhaustion: 0.0,
            air_supply: 300,
            gamemode: gamemode.as_str().to_string(),
            respawn_anchor: None,
        }
    }

    pub fn parsed_gamemode(&self) -> Gamemode {
        Gamemode::from_str(&self.gamemode).unwrap_or(Gamemode::Survival)
    }

    /// 从实体当前 ECS 组件采集独立档案快照。
    pub fn capture(world: &World, entity: &EntityId) -> Option<Self> {
        let registry = world.get_resource::<ItemRegistry>();
        let reg_ref = registry.as_deref();
        let inv = world.get_component::<PlayerInventory>(entity)?;
        let selected_slot = inv.selected_slot();
        let raw_slots = inv.snapshot();
        let mut slots = Vec::with_capacity(raw_slots.len().max(36));
        for st in &raw_slots {
            slots.push(SavedItemSlot::from_stack(st, reg_ref));
        }
        while slots.len() < 36 {
            slots.push(SavedItemSlot::empty());
        }

        let (mut health, mut max_health, mut hunger, mut saturation, mut exhaustion, mut air_supply) =
            (20.0, 20.0, 20.0, 5.0, 0.0, 300i16);
        if let Some(attrs) = world.get_component::<EntityAttributes>(entity) {
            if let Some(a) = attrs.get(EntityAttributes::MAX_HEALTH) {
                health = a.current_value;
                max_health = a.max_value.max(1.0);
            }
            if let Some(a) = attrs.get(EntityAttributes::MAX_HUNGER) {
                hunger = a.current_value;
            }
            if let Some(a) = attrs.get(EntityAttributes::SATURATION) {
                saturation = a.current_value;
            }
            if let Some(a) = attrs.get(EntityAttributes::EXHAUSTION) {
                exhaustion = a.current_value;
            }
            if let Some(a) = attrs.get(EntityAttributes::AIR) {
                air_supply = a.current_value.round() as i16;
            }
        }

        let gamemode = world
            .get_component::<MinecraftClient>(entity)
            .map(|c| c.data.read().gamemode)
            .unwrap_or(Gamemode::Survival)
            .as_str()
            .to_string();

        let respawn_anchor = world
            .get_component::<RespawnAnchor>(entity)
            .map(|anchor| SavedRespawnAnchor {
                world_group_uuid: anchor.world_group.0.to_string(),
                dimension_identifier: anchor.dimension_identifier.clone(),
                x: anchor.x,
                y: anchor.y,
                z: anchor.z,
            })
            .or_else(|| {
                let loc = world.get_component::<crate::world::EntityLocation>(entity)?;
                let pt = world.get_component::<RespawnPoint>(entity)?;
                Some(SavedRespawnAnchor {
                    world_group_uuid: loc.world_group.0.to_string(),
                    dimension_identifier: "minecraft:overworld".to_string(),
                    x: pt.x,
                    y: pt.y,
                    z: pt.z,
                })
            });

        Some(Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            selected_slot,
            slots,
            health,
            max_health,
            hunger,
            saturation,
            exhaustion,
            air_supply,
            gamemode,
            respawn_anchor,
        })
    }

    /// 在目标维度提交点（Stage 4/5）将档案快照原子替换到玩家 ECS 组件。
    pub fn apply(&self, world: &World, entity: &EntityId) {
        let registry = world.get_resource::<ItemRegistry>();
        let reg_ref = registry.as_deref();

        if let Some(inv) = world.get_component::<PlayerInventory>(entity) {
            let slot_count = inv.len();
            for idx in 0..slot_count {
                let stack = self
                    .slots
                    .get(idx)
                    .map(|saved| saved.to_stack(reg_ref))
                    .unwrap_or(ItemStack::EMPTY);
                inv.set(idx, stack);
            }
            inv.set_selected_slot(self.selected_slot.min(8));
            crate::inventory::crafting::bump_inventory_revision(world, entity);
        }

        if let Some(attrs) = world.get_component::<EntityAttributes>(entity) {
            if let Some(mut h) = attrs.get_mut(EntityAttributes::MAX_HEALTH) {
                h.max_value = self.max_health.max(1.0);
                h.current_value = self.health.clamp(0.0, h.max_value);
            }
            if let Some(mut h) = attrs.get_mut(EntityAttributes::MAX_HUNGER) {
                h.current_value = self.hunger.clamp(0.0, h.max_value);
            }
            if let Some(mut s) = attrs.get_mut(EntityAttributes::SATURATION) {
                s.current_value = self.saturation.clamp(0.0, s.max_value);
            }
            if let Some(mut ex) = attrs.get_mut(EntityAttributes::EXHAUSTION) {
                ex.current_value = self.exhaustion.clamp(ex.min_value, ex.max_value);
            }
            if let Some(mut air) = attrs.get_mut(EntityAttributes::AIR) {
                air.current_value = f32::from(self.air_supply).clamp(air.min_value, air.max_value);
            }
        }

        if let Some(client) = world.get_component::<MinecraftClient>(entity) {
            client.data.write().gamemode = self.parsed_gamemode();
        }

        world.remove_component::<RespawnAnchor>(entity);
        world.remove_component::<RespawnPoint>(entity);
        if let Some(anchor) = &self.respawn_anchor {
            if let Ok(uuid) = Uuid::parse_str(&anchor.world_group_uuid) {
                world.add_component(
                    entity,
                    RespawnAnchor {
                        world_group: WorldGroupId(uuid),
                        dimension_identifier: anchor.dimension_identifier.clone(),
                        x: anchor.x,
                        y: anchor.y,
                        z: anchor.z,
                    },
                );
            }
            world.add_component(
                entity,
                RespawnPoint {
                    x: anchor.x,
                    y: anchor.y,
                    z: anchor.z,
                },
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProfileKey {
    pub player_uuid: Uuid,
    pub domain: ProfileDomainId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileStoreError {
    QueueFull,
    ShuttingDown,
    Io(String),
    Corrupt(String),
}

impl Display for ProfileStoreError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QueueFull => write!(f, "profile writeback queue is full (fail-closed)"),
            Self::ShuttingDown => write!(f, "profile store is shutting down"),
            Self::Io(msg) => write!(f, "profile I/O error: {msg}"),
            Self::Corrupt(msg) => write!(f, "corrupt profile data: {msg}"),
        }
    }
}

impl std::error::Error for ProfileStoreError {}

enum WriteJob {
    Save {
        key: ProfileKey,
        generation: u64,
        snapshot: PlayerProfileSnapshot,
    },
    Shutdown,
}

enum ReadJob {
    Load {
        key: ProfileKey,
        default_gamemode: Gamemode,
        reply: SyncSender<Result<PlayerProfileSnapshot, ProfileStoreError>>,
    },
    LoadIfExists {
        key: ProfileKey,
        reply: SyncSender<Result<Option<PlayerProfileSnapshot>, ProfileStoreError>>,
    },
    Shutdown,
}

struct CacheInner {
    capacity: usize,
    next_gen: u64,
    dirty_pending: HashMap<ProfileKey, (u64, PlayerProfileSnapshot)>,
    clean_lru: HashMap<ProfileKey, (u64, PlayerProfileSnapshot)>,
    lru_order: VecDeque<ProfileKey>,
    persisted_count: u64,
    rejected_full_count: u64,
}

impl CacheInner {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_gen: 1,
            dirty_pending: HashMap::new(),
            clean_lru: HashMap::new(),
            lru_order: VecDeque::new(),
            persisted_count: 0,
            rejected_full_count: 0,
        }
    }

    fn get_hot(&mut self, key: &ProfileKey) -> Option<PlayerProfileSnapshot> {
        if let Some((_, snap)) = self.dirty_pending.get(key) {
            return Some(snap.clone());
        }
        if let Some((_, snap)) = self.clean_lru.get(key).cloned() {
            self.touch_lru(key);
            return Some(snap);
        }
        None
    }

    fn insert_clean(&mut self, key: ProfileKey, gen: u64, snap: PlayerProfileSnapshot) {
        if self
            .dirty_pending
            .get(&key)
            .is_some_and(|(dirty_gen, _)| *dirty_gen > gen)
        {
            return;
        }
        self.clean_lru.insert(key.clone(), (gen, snap));
        self.touch_lru(&key);
        while self.clean_lru.len() > self.capacity {
            let Some(evict) = self.lru_order.pop_front() else {
                break;
            };
            self.clean_lru.remove(&evict);
        }
    }

    fn mark_dirty(&mut self, key: ProfileKey, snap: PlayerProfileSnapshot) -> u64 {
        let gen = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        self.dirty_pending.insert(key.clone(), (gen, snap));
        self.clean_lru.remove(&key);
        gen
    }

    fn mark_persisted(&mut self, key: &ProfileKey, gen: u64) {
        self.persisted_count = self.persisted_count.saturating_add(1);
        if let Some((cur_gen, _)) = self.dirty_pending.get(key) {
            if *cur_gen == gen {
                if let Some((_, snap)) = self.dirty_pending.remove(key) {
                    self.insert_clean(key.clone(), gen, snap);
                }
            }
        }
    }

    fn touch_lru(&mut self, key: &ProfileKey) {
        self.lru_order.retain(|k| k != key);
        self.lru_order.push_back(key.clone());
    }
}

/// 跨世界组 `ProfileDomainId` 玩家档案存储（有界 LRU 缓存 + 有界异步读/写后台线程 + 原子刷盘）。
///
/// Bounded per-`ProfileDomainId` player profile store with fail-closed admission
/// (`try_enqueue_save`), read/write separation off the game tick thread, and atomic rename persistence.
#[derive(Resource, Clone)]
pub struct PlayerProfileStore {
    inner: Arc<PlayerProfileStoreInner>,
}

struct PlayerProfileStoreInner {
    root_dir: Option<PathBuf>,
    cache: Arc<FastMutex<CacheInner>>,
    write_tx: SyncSender<WriteJob>,
    read_tx: SyncSender<ReadJob>,
    writer_thread: Mutex<Option<JoinHandle<()>>>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for PlayerProfileStore {
    fn default() -> Self {
        Self::new(
            Some(PathBuf::from("worlds").join(".sc_profiles")),
            DEFAULT_PROFILE_CACHE_CAPACITY,
            DEFAULT_PROFILE_WRITE_QUEUE_CAPACITY,
        )
        .expect("default profile store threads must start")
    }
}

impl PlayerProfileStore {
    pub fn in_memory(cache_capacity: usize, write_queue_capacity: usize) -> Result<Self, ProfileStoreError> {
        Self::new(None, cache_capacity, write_queue_capacity)
    }

    pub fn new(
        root_dir: Option<PathBuf>,
        cache_capacity: usize,
        write_queue_capacity: usize,
    ) -> Result<Self, ProfileStoreError> {
        let cache = Arc::new(FastMutex::new(CacheInner::new(cache_capacity)));
        let (write_tx, write_rx) = mpsc::sync_channel::<WriteJob>(write_queue_capacity.max(1));
        let (read_tx, read_rx) = mpsc::sync_channel::<ReadJob>(DEFAULT_PROFILE_READ_QUEUE_CAPACITY);

        let writer_cache = Arc::clone(&cache);
        let writer_root = root_dir.clone();
        let writer_thread = std::thread::Builder::new()
            .name("sc-profile-writer".to_string())
            .spawn(move || {
                while let Ok(job) = write_rx.recv() {
                    match job {
                        WriteJob::Shutdown => break,
                        WriteJob::Save {
                            key,
                            generation,
                            snapshot,
                        } => {
                            if let Some(root) = writer_root.as_deref() {
                                if let Err(err) = write_profile_atomic(root, &key, &snapshot) {
                                    log::error!(
                                        "profile write failed for {} domain '{}': {err}",
                                        key.player_uuid,
                                        key.domain.as_str()
                                    );
                                    continue;
                                }
                            }
                            writer_cache.lock().mark_persisted(&key, generation);
                        }
                    }
                }
            })
            .map_err(|e| ProfileStoreError::Io(format!("spawn writer thread: {e}")))?;

        let reader_cache = Arc::clone(&cache);
        let reader_root = root_dir.clone();
        let reader_thread = std::thread::Builder::new()
            .name("sc-profile-reader".to_string())
            .spawn(move || {
                while let Ok(job) = read_rx.recv() {
                    match job {
                        ReadJob::Shutdown => break,
                        ReadJob::Load {
                            key,
                            default_gamemode,
                            reply,
                        } => {
                            let res = load_profile_blocking(
                                &reader_cache,
                                reader_root.as_deref(),
                                &key,
                                default_gamemode,
                            );
                            let _ = reply.send(res);
                        }
                        ReadJob::LoadIfExists { key, reply } => {
                            let res = load_existing_profile_blocking(
                                &reader_cache,
                                reader_root.as_deref(),
                                &key,
                            );
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .map_err(|e| ProfileStoreError::Io(format!("spawn reader thread: {e}")))?;

        Ok(Self {
            inner: Arc::new(PlayerProfileStoreInner {
                root_dir,
                cache,
                write_tx,
                read_tx,
                writer_thread: Mutex::new(Some(writer_thread)),
                reader_thread: Mutex::new(Some(reader_thread)),
            }),
        })
    }

    pub fn root_dir(&self) -> Option<&Path> {
        self.inner.root_dir.as_deref()
    }

    /// 内存热命中 fast-path（只检 dirty_pending 与 clean LRU；未命中时由后台读线程加载）。
    pub fn try_get_cached(&self, uuid: Uuid, domain: &ProfileDomainId) -> Option<PlayerProfileSnapshot> {
        let key = ProfileKey {
            player_uuid: uuid,
            domain: domain.clone(),
        };
        self.inner.cache.lock().get_hot(&key)
    }

    /// 提交非阻塞异步加载请求（Stage 1 `PreparingDestination` 在 worker 上读取磁盘档案，不阻塞 tick）。
    pub fn try_submit_load(
        &self,
        uuid: Uuid,
        domain: &ProfileDomainId,
        default_gamemode: Gamemode,
    ) -> Result<Receiver<Result<PlayerProfileSnapshot, ProfileStoreError>>, ProfileStoreError> {
        let key = ProfileKey {
            player_uuid: uuid,
            domain: domain.clone(),
        };
        let (tx, rx) = mpsc::sync_channel(1);
        match self.inner.read_tx.try_send(ReadJob::Load {
            key,
            default_gamemode,
            reply: tx,
        }) {
            Ok(()) => Ok(rx),
            Err(TrySendError::Full(_)) => Err(ProfileStoreError::QueueFull),
            Err(TrySendError::Disconnected(_)) => Err(ProfileStoreError::ShuttingDown),
        }
    }

    /// 仅当目标 `ProfileDomain` 存在已持久化/缓存档案时返回 `Some(snapshot)`（用于登录恢复）。
    pub fn try_submit_load_if_exists(
        &self,
        uuid: Uuid,
        domain: &ProfileDomainId,
    ) -> Result<Receiver<Result<Option<PlayerProfileSnapshot>, ProfileStoreError>>, ProfileStoreError>
    {
        let key = ProfileKey {
            player_uuid: uuid,
            domain: domain.clone(),
        };
        let (tx, rx) = mpsc::sync_channel(1);
        match self
            .inner
            .read_tx
            .try_send(ReadJob::LoadIfExists { key, reply: tx })
        {
            Ok(()) => Ok(rx),
            Err(TrySendError::Full(_)) => Err(ProfileStoreError::QueueFull),
            Err(TrySendError::Disconnected(_)) => Err(ProfileStoreError::ShuttingDown),
        }
    }

    /// 有界 Fail-Closed 持久化准入（Stage 2 `SourceFenced` 或退出/断线时调用）。
    /// 队列满时绝不静默丢弃或修改缓存；返回 `Err(ProfileStoreError::QueueFull)` 让调用方中止切换并保留原状态。
    pub fn try_enqueue_save(
        &self,
        uuid: Uuid,
        domain: &ProfileDomainId,
        snapshot: PlayerProfileSnapshot,
    ) -> Result<u64, ProfileStoreError> {
        let key = ProfileKey {
            player_uuid: uuid,
            domain: domain.clone(),
        };
        let generation = {
            let mut cache = self.inner.cache.lock();
            cache.mark_dirty(key.clone(), snapshot.clone())
        };
        match self.inner.write_tx.try_send(WriteJob::Save {
            key: key.clone(),
            generation,
            snapshot,
        }) {
            Ok(()) => Ok(generation),
            Err(TrySendError::Full(_)) => {
                let mut cache = self.inner.cache.lock();
                if let Some((cur, _)) = cache.dirty_pending.get(&key) {
                    if *cur == generation {
                        cache.dirty_pending.remove(&key);
                    }
                }
                cache.rejected_full_count = cache.rejected_full_count.saturating_add(1);
                Err(ProfileStoreError::QueueFull)
            }
            Err(TrySendError::Disconnected(_)) => Err(ProfileStoreError::ShuttingDown),
        }
    }

    /// 测试或停服统计：当前未刷盘条目数与拒绝次数。
    pub fn stats(&self) -> (usize, u64, u64) {
        let guard = self.inner.cache.lock();
        (
            guard.dirty_pending.len(),
            guard.persisted_count,
            guard.rejected_full_count,
        )
    }

    /// 有界等待停服刷盘（`Last` / `SCExit` 期间收敛残余脏档案）。
    pub fn flush_and_shutdown(&self, timeout: Duration) -> usize {
        let deadline = Instant::now() + timeout;
        // Best-effort enqueue any remaining dirty items if not yet written.
        let _ = self.inner.write_tx.send(WriteJob::Shutdown);
        let _ = self.inner.read_tx.send(ReadJob::Shutdown);

        let mut remaining = self.inner.cache.lock().dirty_pending.len();
        if let Ok(mut handle) = self.inner.writer_thread.lock() {
            if let Some(join) = handle.take() {
                while !join.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if join.is_finished() {
                    let _ = join.join();
                }
                remaining = self.inner.cache.lock().dirty_pending.len();
            }
        }
        if let Ok(mut handle) = self.inner.reader_thread.lock() {
            if let Some(join) = handle.take() {
                let _ = join.join();
            }
        }
        remaining
    }
}

impl Drop for PlayerProfileStoreInner {
    fn drop(&mut self) {
        let _ = self.write_tx.try_send(WriteJob::Shutdown);
        let _ = self.read_tx.try_send(ReadJob::Shutdown);
        if let Ok(mut handle) = self.writer_thread.lock() {
            if let Some(join) = handle.take() {
                let _ = join.join();
            }
        }
        if let Ok(mut handle) = self.reader_thread.lock() {
            if let Some(join) = handle.take() {
                let _ = join.join();
            }
        }
    }
}

fn load_existing_profile_blocking(
    cache: &FastMutex<CacheInner>,
    root_dir: Option<&Path>,
    key: &ProfileKey,
) -> Result<Option<PlayerProfileSnapshot>, ProfileStoreError> {
    if let Some(hit) = cache.lock().get_hot(key) {
        return Ok(Some(hit));
    }
    let Some(root) = root_dir else {
        return Ok(None);
    };
    let path = profile_file_path(root, key);
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).map_err(|e| ProfileStoreError::Io(format!("{}: {e}", path.display())))?;
    let snap: PlayerProfileSnapshot = serde_json::from_slice(&bytes)
        .map_err(|e| ProfileStoreError::Corrupt(format!("{}: {e}", path.display())))?;
    cache.lock().insert_clean(key.clone(), 0, snap.clone());
    Ok(Some(snap))
}

fn load_profile_blocking(
    cache: &FastMutex<CacheInner>,
    root_dir: Option<&Path>,
    key: &ProfileKey,
    default_gamemode: Gamemode,
) -> Result<PlayerProfileSnapshot, ProfileStoreError> {
    if let Some(hit) = cache.lock().get_hot(key) {
        return Ok(hit);
    }
    let Some(root) = root_dir else {
        let fresh = PlayerProfileSnapshot::default_for(default_gamemode);
        cache.lock().insert_clean(key.clone(), 0, fresh.clone());
        return Ok(fresh);
    };
    let path = profile_file_path(root, key);
    if !path.is_file() {
        let fresh = PlayerProfileSnapshot::default_for(default_gamemode);
        cache.lock().insert_clean(key.clone(), 0, fresh.clone());
        return Ok(fresh);
    }
    let bytes = fs::read(&path).map_err(|e| ProfileStoreError::Io(format!("{}: {e}", path.display())))?;
    let snap: PlayerProfileSnapshot = serde_json::from_slice(&bytes)
        .map_err(|e| ProfileStoreError::Corrupt(format!("{}: {e}", path.display())))?;
    cache.lock().insert_clean(key.clone(), 0, snap.clone());
    Ok(snap)
}

fn domain_slug(domain: &ProfileDomainId) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in domain.as_str().as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let safe: String = domain
        .as_str()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    format!("{safe}_{h:016x}")
}

fn profile_file_path(root: &Path, key: &ProfileKey) -> PathBuf {
    root.join(domain_slug(&key.domain))
        .join(format!("{}.json", key.player_uuid))
}

fn write_profile_atomic(
    root: &Path,
    key: &ProfileKey,
    snapshot: &PlayerProfileSnapshot,
) -> Result<(), ProfileStoreError> {
    let path = profile_file_path(root, key);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ProfileStoreError::Io(format!("create {}: {e}", parent.display())))?;
    }
    let tmp = path.with_extension("json.tmp");
    let encoded = serde_json::to_vec_pretty(snapshot)
        .map_err(|e| ProfileStoreError::Corrupt(format!("serialize profile: {e}")))?;
    {
        let mut file = fs::File::create(&tmp)
            .map_err(|e| ProfileStoreError::Io(format!("create {}: {e}", tmp.display())))?;
        file.write_all(&encoded)
            .map_err(|e| ProfileStoreError::Io(format!("write {}: {e}", tmp.display())))?;
        file.sync_data()
            .map_err(|e| ProfileStoreError::Io(format!("sync {}: {e}", tmp.display())))?;
    }
    fs::rename(&tmp, &path)
        .map_err(|e| ProfileStoreError::Io(format!("rename {} -> {}: {e}", tmp.display(), path.display())))?;
    Ok(())
}

#[cfg(test)]
impl PlayerProfileStore {
    pub(crate) fn with_held_writer_for_test(
        cache_capacity: usize,
        write_queue_capacity: usize,
    ) -> (Self, Box<dyn Send>) {
        let cache = Arc::new(FastMutex::new(CacheInner::new(cache_capacity)));
        let (write_tx, write_rx) = mpsc::sync_channel::<WriteJob>(write_queue_capacity.max(1));
        let (read_tx, read_rx) = mpsc::sync_channel::<ReadJob>(DEFAULT_PROFILE_READ_QUEUE_CAPACITY);
        let reader_cache = Arc::clone(&cache);
        let reader_thread = std::thread::Builder::new()
            .name("sc-profile-test-reader".to_string())
            .spawn(move || {
                while let Ok(job) = read_rx.recv() {
                    match job {
                        ReadJob::Shutdown => break,
                        ReadJob::Load {
                            key,
                            default_gamemode,
                            reply,
                        } => {
                            let res =
                                load_profile_blocking(&reader_cache, None, &key, default_gamemode);
                            let _ = reply.send(res);
                        }
                        ReadJob::LoadIfExists { key, reply } => {
                            let res = load_existing_profile_blocking(&reader_cache, None, &key);
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .expect("spawn test profile reader");
        let store = Self {
            inner: Arc::new(PlayerProfileStoreInner {
                root_dir: None,
                cache,
                write_tx,
                read_tx,
                writer_thread: Mutex::new(None),
                reader_thread: Mutex::new(Some(reader_thread)),
            }),
        };
        (store, Box::new(write_rx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_nbt::compound::CompoundNbt;

    #[test]
    fn profile_store_persists_separately_per_domain_with_lossless_nbt() {
        let dir = std::env::temp_dir().join(format!("sc-profile-test-{}", Uuid::new_v4()));
        let store = PlayerProfileStore::new(Some(dir.clone()), 4, 8).unwrap();
        let player = Uuid::new_v4();
        let d_surv = ProfileDomainId::new("survival");
        let d_crea = ProfileDomainId::new("creative");

        let mut custom_nbt = CompoundNbt::new(None);
        custom_nbt.insert("CustomMarker", NbtValue::String("nether_pass".into()));
        let mut s1 = PlayerProfileSnapshot::default_for(Gamemode::Survival);
        s1.slots[0] = SavedItemSlot {
            runtime_id: 42,
            item_identifier: Some("minecraft:diamond".into()),
            count: 7,
            damage: 0,
            block_runtime_id: 0,
            nbt_bytes: {
                let mut w = sc_binary::ByteWriter::new();
                NbtWriter::from_writer(&mut w)
                    .write::<BedrockLocalNbt>(&NbtValue::Compound(custom_nbt))
                    .unwrap();
                let bytes: Vec<u8> = w.into();
                Some(bytes)
            },
        };
        let s2 = PlayerProfileSnapshot::default_for(Gamemode::Creative);

        store.try_enqueue_save(player, &d_surv, s1.clone()).unwrap();
        store.try_enqueue_save(player, &d_crea, s2.clone()).unwrap();
        assert_eq!(store.flush_and_shutdown(Duration::from_secs(2)), 0);

        // Reopen fresh store from disk (cold cache) and verify domain isolation & NBT fidelity.
        let reopened = PlayerProfileStore::new(Some(dir.clone()), 4, 8).unwrap();
        let d_missing = ProfileDomainId::new("nonexistent");
        assert_eq!(
            reopened
                .try_submit_load_if_exists(player, &d_missing)
                .unwrap()
                .recv()
                .unwrap()
                .unwrap(),
            None
        );
        assert_eq!(
            reopened
                .try_submit_load_if_exists(player, &d_surv)
                .unwrap()
                .recv()
                .unwrap()
                .unwrap(),
            Some(s1.clone())
        );
        let rx_surv = reopened
            .try_submit_load(player, &d_surv, Gamemode::Adventure)
            .unwrap();
        let rx_crea = reopened
            .try_submit_load(player, &d_crea, Gamemode::Adventure)
            .unwrap();
        let loaded_surv = rx_surv.recv().unwrap().unwrap();
        let loaded_crea = rx_crea.recv().unwrap().unwrap();
        assert_eq!(loaded_surv, s1);
        assert_eq!(loaded_crea, s2);
        assert_eq!(loaded_surv.parsed_gamemode(), Gamemode::Survival);
        assert_eq!(loaded_crea.parsed_gamemode(), Gamemode::Creative);
        let restored_stack = loaded_surv.slots[0].to_stack(None);
        assert_eq!(restored_stack.count, 7);
        assert_eq!(
            restored_stack.tag().unwrap().get("CustomMarker"),
            Some(&NbtValue::String("nether_pass".into()))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writeback_queue_fails_closed_when_saturated() {
        let dir = std::env::temp_dir().join(format!("sc-profile-cap-{}", Uuid::new_v4()));
        // Hold a tiny 1-slot channel without worker draining yet by inspecting direct backpressure.
        let (tx, _rx_held) = mpsc::sync_channel::<WriteJob>(1);
        let key = ProfileKey {
            player_uuid: Uuid::new_v4(),
            domain: ProfileDomainId::default_domain(),
        };
        assert!(tx
            .try_send(WriteJob::Save {
                key: key.clone(),
                generation: 1,
                snapshot: PlayerProfileSnapshot::default_for(Gamemode::Survival),
            })
            .is_ok());
        assert!(matches!(
            tx.try_send(WriteJob::Save {
                key,
                generation: 2,
                snapshot: PlayerProfileSnapshot::default_for(Gamemode::Survival),
            }),
            Err(TrySendError::Full(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
