//! 按内容版本有界并行的 LevelChunk 编码工作器。
//!
//! 编码按 world/chunk 代次与 wire profile 合并。消费者 ticket 是按需租约：
//! 无消费者的排队作业会被跳过，已完成结果仅在调用方仍持有时才被发现。
//!
//! Bounded, per-content-version LevelChunk encoding workers.
//!
//! Encodes are coalesced by world/chunk generation and wire profile. Consumer
//! tickets are demand leases: a queued job with no consumers is skipped, and a
//! completed result remains discoverable only while a caller still owns it.

use std::any::Any;
use std::collections::HashMap;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;

use parking_lot::Mutex;
use sc_ecs::resource::Resource;
use sc_error::{capture_site, ScError, ScSite};
use sc_world::chunk_view::{CachedChunk, ChunkCacheKey};
use sc_world::storage::ChunkColumn;
use tokio::sync::watch;

use crate::protocol::server::chunk::LevelChunk;
use crate::protocol_profile::ProtocolProfileRegistry;

const JOB_QUEUE_CAPACITY: usize = 1024;
const MAX_WAITERS_PER_KEY: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq, ScError)]
pub enum ChunkEncodeError {
    /// 编码期间区块发生变化。
    ///
    /// Chunk changed during encoding.
    #[sc_error(code = "network.chunk.stale_generation")]
    StaleGeneration {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 方块映射非法。
    ///
    /// Block mapping is invalid.
    #[sc_error(code = "network.chunk.invalid_block_mapping")]
    InvalidBlockMapping {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 编码工作器发生 panic。
    ///
    /// Encoding worker panicked.
    #[sc_error(code = "network.chunk.worker_panicked")]
    WorkerPanicked {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
}

impl ChunkEncodeError {
    /// 构造一个 stale-generation 错误，并捕获调用位置。
    ///
    /// Builds a stale-generation error, capturing the call site.
    #[track_caller]
    pub fn stale_generation(detail: String) -> Self {
        Self::StaleGeneration {
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个 invalid-block-mapping 错误，并捕获调用位置。
    ///
    /// Builds an invalid-block-mapping error, capturing the call site.
    #[track_caller]
    pub fn invalid_block_mapping(detail: String) -> Self {
        Self::InvalidBlockMapping {
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个 worker-panicked 错误，并捕获调用位置。
    ///
    /// Builds a worker-panicked error, capturing the call site.
    #[track_caller]
    pub fn worker_panicked(detail: String) -> Self {
        Self::WorkerPanicked {
            detail,
            site: capture_site(),
        }
    }
}

impl std::fmt::Display for ChunkEncodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleGeneration { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.stale_generation] {detail} (at {site})"
                )
            }
            Self::InvalidBlockMapping { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.invalid_block_mapping] {detail} (at {site})"
                )
            }
            Self::WorkerPanicked { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.worker_panicked] {detail} (at {site})"
                )
            }
        }
    }
}

impl std::error::Error for ChunkEncodeError {}


#[derive(Clone, Debug, Eq, PartialEq, ScError)]
pub enum ChunkEncodeSubmitError {
    /// 编码队列繁忙。
    ///
    /// Encode queue is busy.
    #[sc_error(code = "network.chunk.submit_busy")]
    Busy {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 编码器已关闭。
    ///
    /// Encoder is closed.
    #[sc_error(code = "network.chunk.submit_closed")]
    Closed {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 编码等待者过多。
    ///
    /// Too many encode waiters.
    #[sc_error(code = "network.chunk.submit_too_many_waiters")]
    TooManyWaiters {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
}

impl ChunkEncodeSubmitError {
    /// 构造一个 busy 错误，并捕获调用位置。
    ///
    /// Builds a busy error, capturing the call site.
    #[track_caller]
    pub fn busy(detail: String) -> Self {
        Self::Busy {
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个 closed 错误，并捕获调用位置。
    ///
    /// Builds a closed error, capturing the call site.
    #[track_caller]
    pub fn closed(detail: String) -> Self {
        Self::Closed {
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个 too-many-waiters 错误，并捕获调用位置。
    ///
    /// Builds a too-many-waiters error, capturing the call site.
    #[track_caller]
    pub fn too_many_waiters(detail: String) -> Self {
        Self::TooManyWaiters {
            detail,
            site: capture_site(),
        }
    }
}

impl std::fmt::Display for ChunkEncodeSubmitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.submit_busy] {detail} (at {site})"
                )
            }
            Self::Closed { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.submit_closed] {detail} (at {site})"
                )
            }
            Self::TooManyWaiters { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.submit_too_many_waiters] {detail} (at {site})"
                )
            }
        }
    }
}

impl std::error::Error for ChunkEncodeSubmitError {}


#[derive(Clone, Debug, Eq, PartialEq, ScError)]
pub enum ChunkEncodeWaitError {
    /// 编码通道已关闭。
    ///
    /// Encode channel is closed.
    #[sc_error(code = "network.chunk.wait_closed")]
    Closed {
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
}

impl ChunkEncodeWaitError {
    /// 构造一个 closed 错误，并捕获调用位置。
    ///
    /// Builds a closed error, capturing the call site.
    #[track_caller]
    pub fn closed(detail: String) -> Self {
        Self::Closed {
            detail,
            site: capture_site(),
        }
    }
}

impl std::fmt::Display for ChunkEncodeWaitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed { detail, site } => {
                write!(
                    formatter,
                    "[network.chunk.wait_closed] {detail} (at {site})"
                )
            }
        }
    }
}

impl std::error::Error for ChunkEncodeWaitError {}


pub type ChunkEncodeResult = Result<Arc<CachedChunk>, ChunkEncodeError>;
type SharedChunkEncodeResult = Arc<ChunkEncodeResult>;

#[derive(Clone, Hash, Eq, PartialEq)]
struct EncodeKey {
    cache_key: ChunkCacheKey,
    generation: u64,
    incarnation: u128,
    wire_profile: u32,
    generator_fingerprint: u64,
}

struct EncodeEntry {
    waiters: AtomicUsize,
    result: watch::Sender<Option<SharedChunkEncodeResult>>,
}

struct EncodeJob {
    key: EncodeKey,
    column: Arc<ChunkColumn>,
    entry: Arc<EncodeEntry>,
}

type InflightMap = HashMap<EncodeKey, std::sync::Weak<EncodeEntry>>;

struct ExecutorInner {
    jobs: Mutex<Option<mpsc::SyncSender<EncodeJob>>>,
    inflight: Arc<Mutex<InflightMap>>,
    workers: Mutex<Option<Vec<thread::JoinHandle<()>>>>,
}

/// 单个共享编码结果的租约。持有 ticket 直到调用方发布或拒绝该结果，
/// 使并发消费者可以加入已完成的编码而非重复提交。
///
/// A lease on one shared encode result. Keep the ticket alive until the caller
/// publishes or rejects the result so a concurrent consumer can join the
/// completed operation instead of starting a duplicate encode.
pub struct ChunkEncodeTicket {
    entry: Arc<EncodeEntry>,
    receiver: watch::Receiver<Option<SharedChunkEncodeResult>>,
}

impl ChunkEncodeTicket {
    pub async fn wait(&mut self) -> Result<SharedChunkEncodeResult, ChunkEncodeWaitError> {
        loop {
            let result = { self.receiver.borrow_and_update().clone() };
            if let Some(result) = result {
                return Ok(result);
            }
            self.receiver
                .changed()
                .await
                .map_err(|_| ChunkEncodeWaitError::closed("chunk encode channel closed".into()))?;
        }
    }
}

impl Drop for ChunkEncodeTicket {
    fn drop(&mut self) {
        self.entry.waiters.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 网络侧持有的工作线程池；工作线程只接收不可变的区块列句柄，
/// 从不访问 ECS 资源、玩家连接或数据包钩子。
///
/// Network-owned worker pool; workers receive only immutable column handles and
/// never access ECS resources, player connections, or packet hooks.
#[derive(Resource, Clone)]
pub struct ChunkEncodeExecutor {
    inner: Arc<ExecutorInner>,
    #[allow(dead_code)]
    default_wire_profile: u32,
}

impl ChunkEncodeExecutor {
    pub fn new(worker_count: usize, wire_profile: u32) -> io::Result<Self> {
        Self::spawn_workers(worker_count, None, wire_profile)
    }

    pub fn new_with_registry(
        worker_count: usize,
        registry: Arc<ProtocolProfileRegistry>,
        default_wire_profile: u32,
    ) -> io::Result<Self> {
        Self::spawn_workers(worker_count, Some(registry), default_wire_profile)
    }

    fn spawn_workers(
        worker_count: usize,
        registry: Option<Arc<ProtocolProfileRegistry>>,
        default_wire_profile: u32,
    ) -> io::Result<Self> {
        let worker_count = worker_count.clamp(2, 8);
        let (tx, rx) = mpsc::sync_channel::<EncodeJob>(JOB_QUEUE_CAPACITY);
        let receiver = Arc::new(Mutex::new(rx));
        let inflight = Arc::new(Mutex::new(HashMap::new()));
        let mut workers: Vec<thread::JoinHandle<()>> = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let receiver = receiver.clone();
            let inflight = inflight.clone();
            let registry = registry.clone();
            let worker = match thread::Builder::new()
                .name(format!("sc-chunk-encoder-{index}"))
                .spawn(move || worker_loop(receiver, inflight, registry))
            {
                Ok(worker) => worker,
                Err(error) => {
                    drop(tx);
                    for worker in workers {
                        let _ = worker.join();
                    }
                    return Err(error);
                }
            };
            workers.push(worker);
        }
        Ok(Self {
            inner: Arc::new(ExecutorInner {
                jobs: Mutex::new(Some(tx)),
                inflight,
                workers: Mutex::new(Some(workers)),
            }),
            default_wire_profile,
        })
    }

    pub fn default_worker_count() -> usize {
        let parallelism = thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(4);
        (parallelism / 2).clamp(2, 8)
    }

    #[cfg(test)]
    pub fn try_submit(
        &self,
        cache_key: ChunkCacheKey,
        column: Arc<ChunkColumn>,
    ) -> Result<ChunkEncodeTicket, ChunkEncodeSubmitError> {
        self.try_submit_for_profile(cache_key, column, self.default_wire_profile)
    }

    pub fn try_submit_for_profile(
        &self,
        cache_key: ChunkCacheKey,
        column: Arc<ChunkColumn>,
        wire_profile: u32,
    ) -> Result<ChunkEncodeTicket, ChunkEncodeSubmitError> {
        let key = EncodeKey {
            cache_key,
            generation: column.generation(),
            incarnation: column.incarnation(),
            wire_profile,
            generator_fingerprint: column.generator_fingerprint(),
        };
        let mut inflight = self.inner.inflight.lock();
        inflight.retain(|_, entry| entry.strong_count() > 0);

        if let Some(entry) = inflight.get(&key).and_then(std::sync::Weak::upgrade) {
            let current = entry.waiters.fetch_add(1, Ordering::AcqRel);
            if current >= MAX_WAITERS_PER_KEY {
                entry.waiters.fetch_sub(1, Ordering::AcqRel);
                return Err(ChunkEncodeSubmitError::too_many_waiters(
                    "too many chunk encode waiters".into(),
                ));
            }
            let receiver = entry.result.subscribe();
            return Ok(ChunkEncodeTicket { entry, receiver });
        }

        let (result, receiver) = watch::channel(None);
        let entry = Arc::new(EncodeEntry {
            waiters: AtomicUsize::new(1),
            result,
        });
        inflight.insert(key.clone(), Arc::downgrade(&entry));
        let job = EncodeJob {
            key: key.clone(),
            column,
            entry: entry.clone(),
        };
        let admission = self
            .inner
            .jobs
            .lock()
            .as_ref()
            .map(|sender| sender.try_send(job));
        match admission {
            Some(Ok(())) => Ok(ChunkEncodeTicket { entry, receiver }),
            Some(Err(mpsc::TrySendError::Full(_))) => {
                inflight.remove(&key);
                entry.waiters.store(0, Ordering::Release);
                Err(ChunkEncodeSubmitError::busy(
                    "chunk encode queue busy".into(),
                ))
            }
            Some(Err(mpsc::TrySendError::Disconnected(_))) | None => {
                inflight.remove(&key);
                entry.waiters.store(0, Ordering::Release);
                Err(ChunkEncodeSubmitError::closed(
                    "chunk encode executor closed".into(),
                ))
            }
        }
    }

    /// 关闭准入通道，排空已接受的编码并加入工作线程。可重复调用。
    ///
    /// Close admission, drain accepted encodes, and join workers. Idempotent.
    pub fn shutdown(&self) {
        let _ = self.inner.jobs.lock().take();
        if let Some(workers) = self.inner.workers.lock().take() {
            for worker in workers {
                let _ = worker.join();
            }
        }
    }
}

fn worker_loop(
    receiver: Arc<Mutex<mpsc::Receiver<EncodeJob>>>,
    inflight: Arc<Mutex<InflightMap>>,
    registry: Option<Arc<ProtocolProfileRegistry>>,
) {
    loop {
        let job = {
            let guard = receiver.lock();
            guard.recv()
        };
        let Ok(job) = job else {
            return;
        };

        // Serialize this check with submission: if every ticket was dropped
        // while queued, skip the encode; a racing new consumer either joins this
        // job or observes it removed and safely creates a replacement.
        let has_waiters = {
            let mut inflight = inflight.lock();
            let live = inflight
                .get(&job.key)
                .and_then(std::sync::Weak::upgrade)
                .is_some_and(|entry| {
                    Arc::ptr_eq(&entry, &job.entry) && entry.waiters.load(Ordering::Acquire) > 0
                });
            if !live {
                inflight.remove(&job.key);
            }
            live
        };
        if !has_waiters {
            continue;
        }

        let result = match catch_unwind(AssertUnwindSafe(|| encode(&job, registry.as_deref()))) {
            Ok(result) => result,
            Err(payload) => Err(ChunkEncodeError::worker_panicked(panic_message(
                payload.as_ref(),
            ))),
        };
        job.entry.result.send_replace(Some(Arc::new(result)));
    }
}

fn encode(
    job: &EncodeJob,
    registry: Option<&ProtocolProfileRegistry>,
) -> Result<Arc<CachedChunk>, ChunkEncodeError> {
    if !job.column.is_ready() || job.column.generator_fingerprint() != job.key.generator_fingerprint {
        return Err(ChunkEncodeError::stale_generation(
            "column is not ready or generator fingerprint mismatch during encoding".into(),
        ));
    }
    let chunk = job.column.read();
    let generation = job.column.generation();
    if generation != job.key.generation || job.column.incarnation() != job.key.incarnation {
        return Err(ChunkEncodeError::stale_generation(
            "chunk changed during encoding".into(),
        ));
    }
    let packet = if let Some(profile) = registry.and_then(|reg| reg.resolve(job.key.wire_profile)) {
        crate::protocol::version::with_protocol_codec_context(
            if profile.codec_protocol_version != profile.protocol_version {
                profile.codec_protocol_version
            } else {
                job.key.wire_profile
            },
            (profile.shield_runtime_id != u16::MAX).then_some(profile.shield_runtime_id),
            || {
                LevelChunk::from_chunk_with_translators(
                    &chunk,
                    &|b| profile.block_translator.outbound(b),
                    &|bio| profile.biome_translator.outbound(bio),
                )
            },
        )
    } else {
        crate::protocol::version::with_protocol_version(job.key.wire_profile, || {
            LevelChunk::from_chunk(&chunk)
        })
    }
    .map_err(|error| ChunkEncodeError::invalid_block_mapping(error.to_string()))?;
    if job.column.generation() != generation || !job.column.is_ready() {
        return Err(ChunkEncodeError::stale_generation(
            "chunk changed during encoding".into(),
        ));
    }
    Ok(Arc::new(CachedChunk {
        payload: Arc::new(packet.payload),
        subchunk_count: packet.sub_chunk_count,
        generation,
        incarnation: job.key.incarnation,
        wire_profile: job.key.wire_profile,
    }))
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_world::chunk::{Chunk, ChunkPosition};
    use sc_world::generation::record::ReadyCertificate;
    use sc_world::manager::MinecraftWorldId;
    use sc_world::storage::ChunkKey;
    use std::future::Future;

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn test_ready_column(pos: ChunkPosition) -> Arc<ChunkColumn> {
        let col = Arc::new(ChunkColumn::new(Chunk::empty_overworld(pos)));
        col.set_ready(
            ReadyCertificate {
                base_valid: true,
                structure_seals_complete: true,
                decoration_seals_complete: true,
                all_fragments_verified: true,
                assembly_validated: true,
                metadata_included: true,
                owner_epoch: 0,
            },
            0xcafe,
        );
        col
    }

    #[test]
    fn shared_key_consumers_receive_the_same_completed_encode() {
        let executor = ChunkEncodeExecutor::new(1, 2168).expect("create encoder");
        let world_id = MinecraftWorldId::random();
        let cache_key = ChunkCacheKey::new(world_id, ChunkKey::new(0, ChunkPosition::new(2, -3)));
        let column = test_ready_column(cache_key.chunk.position);

        let mut first = executor
            .try_submit(cache_key.clone(), column.clone())
            .expect("submit first");
        let first_result = block_on(first.wait()).expect("first result channel");
        let first_payload = first_result
            .as_ref()
            .as_ref()
            .expect("encoding succeeded")
            .clone();
        let mut second = executor
            .try_submit(cache_key.clone(), column)
            .expect("join completed key");
        let second_result = block_on(second.wait()).expect("second result channel");
        let second_payload = second_result
            .as_ref()
            .as_ref()
            .expect("encoding succeeded")
            .clone();

        assert!(Arc::ptr_eq(&first_payload, &second_payload));
        let reloaded = test_ready_column(cache_key.chunk.position);
        let mut replacement = executor.try_submit(cache_key, reloaded.clone()).unwrap();
        let replacement_result = block_on(replacement.wait()).unwrap();
        let replacement_payload = replacement_result.as_ref().as_ref().unwrap();
        assert!(!Arc::ptr_eq(&first_payload, replacement_payload));
        assert!(replacement_payload.matches_column(&reloaded, 2168));
        executor.shutdown();
    }

    #[test]
    fn encoder_coalesced_waiters_have_a_hard_limit() {
        let executor = ChunkEncodeExecutor::new(1, 2168).expect("create encoder");
        let key = ChunkCacheKey::new(
            MinecraftWorldId::random(),
            ChunkKey::new(0, ChunkPosition::new(0, 0)),
        );
        let column = test_ready_column(key.chunk.position);
        let mut first = executor
            .try_submit(key.clone(), column.clone())
            .expect("submit first");
        block_on(first.wait()).expect("first result");
        let mut tickets = vec![first];
        for _ in 1..MAX_WAITERS_PER_KEY {
            tickets.push(
                executor
                    .try_submit(key.clone(), column.clone())
                    .expect("coalesce waiter"),
            );
        }
        assert!(matches!(
            executor.try_submit(key, column),
            Err(ChunkEncodeSubmitError::TooManyWaiters { .. }),
        ));
        drop(tickets);
        executor.shutdown();
    }

    #[test]
    fn unready_column_is_rejected_as_stale_generation() {
        let executor = ChunkEncodeExecutor::new(1, 2168).expect("create encoder");
        let world_id = MinecraftWorldId::random();
        let cache_key = ChunkCacheKey::new(world_id, ChunkKey::new(0, ChunkPosition::new(2, -3)));
        // Column is NOT marked ready
        let column = Arc::new(ChunkColumn::new(Chunk::empty_overworld(
            cache_key.chunk.position,
        )));
        let mut ticket = executor.try_submit(cache_key, column).expect("submit unready");
        let result = block_on(ticket.wait()).expect("wait outcome");
        assert!(matches!(
            result.as_ref(),
            Err(ChunkEncodeError::StaleGeneration { .. })
        ));
        executor.shutdown();
    }

    #[test]
    fn stale_generation_is_not_encoded_as_current_payload() {
        let executor = ChunkEncodeExecutor::new(1, 2168).expect("create encoder");
        let world_id = MinecraftWorldId::random();
        let cache_key = ChunkCacheKey::new(world_id, ChunkKey::new(0, ChunkPosition::new(2, -3)));
        let column = test_ready_column(cache_key.chunk.position);
        let key = EncodeKey {
            cache_key,
            generation: column.generation().wrapping_sub(1),
            incarnation: column.incarnation(),
            wire_profile: executor.default_wire_profile,
            generator_fingerprint: column.generator_fingerprint(),
        };
        let (result, _) = watch::channel(None);
        let job = EncodeJob {
            key,
            column: column,
            entry: Arc::new(EncodeEntry {
                waiters: AtomicUsize::new(1),
                result,
            }),
        };

        assert!(matches!(
            encode(&job, None),
            Err(ChunkEncodeError::StaleGeneration { .. })
        ));
        executor.shutdown();
    }
}
