//! `PlayerConnection`：玩家网络连接组件。
//!
//! 封装 RakNet `Connection` 以及加密/压缩与协议编解码；`send_packet`/`send_batch`
//! 是发送入口，状态机（Logging -> Initializing -> InGame）驱动登录流程。
//! 收到的数据包通过 `MinecraftPacketReceiver<T>` 分发给处理函数。
//!
//! `PlayerConnection`: player network connection component.
//!
//! Wraps the RakNet `Connection` plus encryption/compression and protocol
//! codec; `send_packet`/`send_batch` are the send entries and the state
//! machine (Logging -> Initializing -> InGame) drives the login flow.
//! Received packets dispatch to handlers via `MinecraftPacketReceiver<T>`.

use crate::events::connection::DropConnection;
use crate::packet::batch_packet::BatchPacket;
use crate::packet::decoder::PackerDecoder;
use crate::packet::encoder::PackerEncoder;
use crate::packet::raw_batch::RawBatchPacket;
use crate::packet::PacketEncryptionError;
use crate::packet_hooks::PacketSendHooks;
use crate::protocol::client::login::{Login, LoginDevice};
use crate::protocol::server::game::Disconnect;
use crate::protocol::{MinecraftPacket, MinecraftPackets};
use crate::utils::compression_algorithm::CompressionAlgorithm;
use crate::utils::encryption::{EncryptionError, RecvCipher, SendCipher};
use parking_lot::RwLock;
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use sc_error::{capture_site, ScError, ScSite};
use sc_eventbus::SCSendEvent;
use sc_raknet::connection::queue::SendQueueError;
use sc_raknet::connection::{Connection, RecvError};
use sc_utils::game::skin::Skin;
use sc_utils::world::client_data::MinecraftClientData;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt::Display;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Semaphore;
use uuid::Uuid;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PlayerConnectionStatus {
    None,
    Logging,
    Handshaking,
    ResourcePack,
    PreSpawn,
    Initializing,
    AwaitingClientInitialization,
    InGame,
    Spawned,
}

/// 数据包通过钩子并被提交到连接队列后的结果。
/// `Queued` 不保证 UDP 已发送或客户端已确认。
///
/// Result after a packet passes hooks and is offered to the connection queue.
/// `Queued` is not a UDP-send or client-acknowledgement guarantee.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketSendOutcome {
    Queued,
    CancelledByHook,
    SuppressedByDebugFilter,
    StaleContext,
    StaleContent,
    BudgetDeferred,
}

#[derive(Debug, ScError)]
pub enum TrySendPacketError {
    /// 出站命令槽位繁忙。
    ///
    /// The outbound command slot is busy.
    #[sc_error(code = "network.connection.send_busy")]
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
    /// 连接失败。
    ///
    /// Connection failure.
    #[sc_error(code = "network.connection.send")]
    Connection {
        /// 底层连接错误。
        ///
        /// Underlying connection error.
        source: PlayerConnectionError,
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

impl TrySendPacketError {
    /// 构造一个 busy 错误，并捕获调用位置。
    ///
    /// Build a busy error, capturing the call site.
    #[track_caller]
    pub fn busy(detail: String) -> Self {
        Self::Busy {
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个 connection 错误，并捕获调用位置。
    ///
    /// Build a connection error, capturing the call site.
    #[track_caller]
    pub fn connection(source: PlayerConnectionError) -> Self {
        let detail = source.to_string();
        Self::Connection {
            source,
            detail,
            site: capture_site(),
        }
    }
}

impl Display for TrySendPacketError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { detail, site } => {
                write!(
                    formatter,
                    "[network.connection.send_busy] {detail} (at {site})"
                )
            }
            Self::Connection { detail, site, .. } => {
                write!(formatter, "[network.connection.send] {detail} (at {site})")
            }
        }
    }
}

impl Error for TrySendPacketError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Connection { source, .. } => Some(source),
            _ => None,
        }
    }
}


impl PlayerConnectionStatus {
    /// 区块阶段：客户端已完成生成前的注册表交换，
    /// 可以请求区块半径 / 接收区块。
    ///
    /// Chunk phase: the client has finished the before-spawn registry exchange
    /// and may request chunk radius / receive chunks.
    pub fn accepts_chunk_radius(self) -> bool {
        matches!(
            self,
            PlayerConnectionStatus::Initializing
                | PlayerConnectionStatus::AwaitingClientInitialization
                | PlayerConnectionStatus::InGame
                | PlayerConnectionStatus::Spawned
        )
    }

    /// 区块阶段：一旦客户端请求了区块半径，服务器即可在等待初始
    /// PLAYER_SPAWN / 本地玩家初始化握手完成时持续发送区块。
    ///
    /// Chunk phase: once the client has requested a chunk radius, the server
    /// may stream chunks while waiting for the initial PLAYER_SPAWN /
    /// local-player initialization handshake to complete.
    pub fn can_send_chunks(self) -> bool {
        self.accepts_chunk_radius()
    }

    pub fn accepts_local_player_initialized(self) -> bool {
        matches!(
            self,
            PlayerConnectionStatus::AwaitingClientInitialization
                | PlayerConnectionStatus::InGame
                | PlayerConnectionStatus::Spawned
        )
    }
}

#[derive(Debug, ScError)]
pub enum PlayerConnectionError {
    /// 加密初始化失败。
    ///
    /// Encryption initialization failure.
    #[sc_error(code = "network.connection.encryption_init")]
    EncryptionInitError {
        /// 底层加密错误。
        ///
        /// Underlying encryption error.
        source: EncryptionError,
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 接收失败。
    ///
    /// Receive failure.
    #[sc_error(code = "network.connection.recv")]
    RecvError {
        /// 底层接收错误。
        ///
        /// Underlying receive error.
        source: RecvError,
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 数据包加解密失败。
    ///
    /// Packet encryption/decryption failure.
    #[sc_error(code = "network.connection.encryption")]
    EncryptionError {
        /// 底层数据包加密错误。
        ///
        /// Underlying packet encryption error.
        source: PacketEncryptionError,
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 发送队列失败。
    ///
    /// Send queue failure.
    #[sc_error(code = "network.connection.send_queue")]
    SendQueueError {
        /// 底层发送队列错误。
        ///
        /// Underlying send queue error.
        source: SendQueueError,
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 数据包未进入队列。
    ///
    /// The packet was not queued.
    #[sc_error(code = "network.connection.not_queued")]
    PacketNotQueued {
        /// 拒绝入队的发送结果。
        ///
        /// Send outcome that refused queueing.
        outcome: PacketSendOutcome,
        /// 说明错误原因的细节。
        ///
        /// Detail explaining the cause.
        detail: String,
        /// 构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 硬投递上下文在准备期间发生变化。
    ///
    /// The hard-delivery context changed while the packet was being prepared.
    #[sc_error(code = "network.connection.stale_context")]
    StaleContext {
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

impl PlayerConnectionError {
    /// 构造一个加密初始化错误，并捕获调用位置。
    ///
    /// Build an encryption-init error, capturing the call site.
    #[track_caller]
    pub fn encryption_init(source: EncryptionError) -> Self {
        let detail = source.to_string();
        Self::EncryptionInitError {
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个接收错误，并捕获调用位置。
    ///
    /// Build a receive error, capturing the call site.
    #[track_caller]
    pub fn recv(source: RecvError) -> Self {
        let detail = source.to_string();
        Self::RecvError {
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个加密错误，并捕获调用位置。
    ///
    /// Build an encryption error, capturing the call site.
    #[track_caller]
    pub fn encryption(source: PacketEncryptionError) -> Self {
        let detail = source.to_string();
        Self::EncryptionError {
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个发送队列错误，并捕获调用位置。
    ///
    /// Build a send-queue error, capturing the call site.
    #[track_caller]
    pub fn send_queue(source: SendQueueError) -> Self {
        let detail = source.to_string();
        Self::SendQueueError {
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个未入队错误，并捕获调用位置。
    ///
    /// Build a not-queued error, capturing the call site.
    #[track_caller]
    pub fn not_queued(outcome: PacketSendOutcome) -> Self {
        let detail = format!("packet not queued: {outcome:?}");
        Self::PacketNotQueued {
            outcome,
            detail,
            site: capture_site(),
        }
    }

    /// 构造一个 stale-context 错误，并捕获调用位置。
    ///
    /// Build a stale-context error, capturing the call site.
    #[track_caller]
    pub fn stale_context(detail: String) -> Self {
        Self::StaleContext {
            detail,
            site: capture_site(),
        }
    }
}

impl Display for PlayerConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EncryptionInitError { detail, site, .. } => {
                write!(
                    f,
                    "[network.connection.encryption_init] {detail} (at {site})"
                )
            }
            Self::RecvError { detail, site, .. } => {
                write!(f, "[network.connection.recv] {detail} (at {site})")
            }
            Self::EncryptionError { detail, site, .. } => {
                write!(f, "[network.connection.encryption] {detail} (at {site})")
            }
            Self::SendQueueError { detail, site, .. } => {
                write!(f, "[network.connection.send_queue] {detail} (at {site})")
            }
            Self::PacketNotQueued { detail, site, .. } => {
                write!(f, "[network.connection.not_queued] {detail} (at {site})")
            }
            Self::StaleContext { detail, site } => {
                write!(f, "[network.connection.stale_context] {detail} (at {site})")
            }
        }
    }
}

impl Error for PlayerConnectionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::EncryptionInitError { source, .. } => Some(source),
            Self::RecvError { source, .. } => Some(source),
            Self::EncryptionError { source, .. } => Some(source),
            Self::SendQueueError { source, .. } => Some(source),
            _ => None,
        }
    }
}


#[derive(Component, Clone)]
pub struct PlayerConnection {
    pub(crate) connection: Connection,
    world: World,
    entity: EntityId,
    /// 出站加密状态：仅由发送路径访问（与 recv_cipher 独立，
    /// 因此两条路径不共享同一把锁）。
    ///
    /// Outbound encryption state: only touched by the send path (independent
    /// from recv_cipher, so the two paths share no lock).
    send_cipher: Arc<RwLock<Option<SendCipher>>>,
    outbound_failed: Arc<AtomicBool>,
    outbound_cleanup_scheduled: Arc<AtomicBool>,
    /// 硬投递上下文代次。
    delivery_barrier: Arc<DeliveryBarrier>,
    /// 跨维度网络切换屏障状态（含同视觉维双跳板 状态）。
    dimension_transition: DimensionTransitionBarrier,
    /// 入站解密状态：仅由接收路径访问。
    ///
    /// Inbound decryption state: only touched by the receive path.
    recv_cipher: Arc<RwLock<Option<RecvCipher>>>,
    encoder: Arc<RwLock<PackerEncoder>>,
    decoder: Arc<RwLock<PackerDecoder>>,
    protocol_version: Arc<AtomicU32>,
    protocol_profile: Arc<RwLock<Option<Arc<crate::protocol_profile::ProtocolProfile>>>>,
    chunk_radius: Arc<AtomicU32>,
    status: Arc<RwLock<PlayerConnectionStatus>>,
    data: Arc<RwLock<PlayerConnectionData>>,
    resource_chunks_requested: Arc<RwLock<HashMap<Uuid, HashSet<u32>>>>,
    pub(crate) resource_pack_chunk_semaphore: Arc<Semaphore>,
    pub(crate) container_data: ContainerPropertyTracker,
}

/// 容器属性差量追踪器，过滤重复发送的 ContainerSetData。
///
/// Container property diff tracker to filter redundant ContainerSetData packets.
#[derive(Clone, Debug, Default)]
pub struct ContainerPropertyTracker {
    data: Arc<RwLock<HashMap<(u8, i32), i32>>>,
}

impl ContainerPropertyTracker {
    pub fn new() -> Self {
        Self {
            data: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 记录属性值。若该值与上次发送的不同（或首次发送），返回 true。
    ///
    /// Records a property value. Returns true if the value is different from the
    /// previous value or has not been sent yet.
    pub fn track(&self, window_id: u8, property: i32, value: i32) -> bool {
        let mut data = self.data.write();
        let prev = data.insert((window_id, property), value);
        prev != Some(value)
    }

    /// 清空指定窗口的属性追踪（如窗口关闭或重新打开）。
    ///
    /// Clears tracked container property values for a window.
    pub fn clear_window(&self, window_id: u8) {
        self.data.write().retain(|(win, _), _| *win != window_id);
    }
}

/// 单次连接的硬投递上下文代次。
///
/// 传送、切换维度或切换世界都会推进该代次。在旧代次下开始准备的任何数据包
/// 会在消耗加密计数器或可靠序列号之前被拒绝，而已进入队列的数据包在有序发送
/// 队列中保持其位置。
///
/// Hard delivery-context generation for one connection.
///
/// A teleport, dimension change or world change advances the generation. Any
/// packet that started preparing under an older generation is refused *before*
/// it consumes an encryption counter or a reliable sequence number, while
/// packets that were already admitted keep their place in the ordered send
/// queue.
#[derive(Debug)]
pub struct DeliveryBarrier {
    generation: AtomicU64,
}

impl DeliveryBarrier {
    pub fn new() -> Self {
        Self {
            generation: AtomicU64::new(1),
        }
    }

    pub fn current(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// 推进到下一个上下文并返回其代次。
    ///
    /// Advance to the next context and return its generation.
    pub fn begin(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn is_current(&self, barrier: u64) -> bool {
        self.generation.load(Ordering::Acquire) == barrier
    }
}

impl Default for DeliveryBarrier {
    fn default() -> Self {
        Self::new()
    }
}

/// 在途跨维度切换状态机（支持跨世界组同视觉维度双跳板）。
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveDimensionTransition {
    pub operation_id: u64,
    pub transit_wire_dimension: Option<i32>,
    pub final_wire_dimension: i32,
    pub target_position: (f32, f32, f32),
    pub respawn: bool,
    pub loading_screen_id: Option<u32>,
}

/// 客户端 `PlayerAction(DIMENSION_CHANGE_ACK)` 推进网络切换屏障的返回值。
#[derive(Clone, Debug, PartialEq)]
pub enum DimensionAckStep {
    Inactive,
    SendFinal(crate::protocol::server::world::ChangeDimension),
    Complete {
        operation_id: u64,
        confirmed_wire_dimension: i32,
    },
}

/// 跨维度网络层屏障：挂起 Chunk 流并序列化 `ChangeDimension` / `DIMENSION_CHANGE_ACK` 握手。
#[derive(Clone, Debug, Default)]
pub struct DimensionTransitionBarrier {
    active: Arc<RwLock<Option<ActiveDimensionTransition>>>,
}

impl DimensionTransitionBarrier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.active.read().is_some()
    }

    /// Whether the barrier is currently waiting for a same-wire-dimension transit bounce ACK
    /// (before the final destination dimension `ChangeDimension` has been sent).
    pub fn is_bouncing(&self) -> bool {
        self.active
            .read()
            .as_ref()
            .is_some_and(|s| s.transit_wire_dimension.is_some())
    }

    pub fn begin(
        &self,
        operation_id: u64,
        to_wire_dimension: i32,
        target_position: (f32, f32, f32),
        needs_transit_bounce: bool,
        respawn: bool,
    ) -> crate::protocol::server::world::ChangeDimension {
        let bounce_dim = if needs_transit_bounce {
            Some(if to_wire_dimension == 1 { 0 } else { 1 })
        } else {
            None
        };
        let loading_screen_id = None;
        let first_dim = bounce_dim.unwrap_or(to_wire_dimension);
        *self.active.write() = Some(ActiveDimensionTransition {
            operation_id,
            transit_wire_dimension: bounce_dim,
            final_wire_dimension: to_wire_dimension,
            target_position,
            respawn,
            loading_screen_id,
        });
        crate::protocol::server::world::ChangeDimension {
            dimension: first_dim,
            position: target_position,
            respawn,
            loading_screen_id,
        }
    }

    pub fn on_ack(&self) -> DimensionAckStep {
        let mut guard = self.active.write();
        let Some(state) = guard.as_mut() else {
            return DimensionAckStep::Inactive;
        };
        if state.transit_wire_dimension.take().is_some() {
            return DimensionAckStep::SendFinal(crate::protocol::server::world::ChangeDimension {
                dimension: state.final_wire_dimension,
                position: state.target_position,
                respawn: state.respawn,
                loading_screen_id: state.loading_screen_id,
            });
        }
        let finished = guard.take().expect("state checked above");
        DimensionAckStep::Complete {
            operation_id: finished.operation_id,
            confirmed_wire_dimension: finished.final_wire_dimension,
        }
    }

    pub fn abort(&self, operation_id: u64) -> bool {
        let mut guard = self.active.write();
        if let Some(state) = guard.as_ref() {
            if operation_id == 0 || state.operation_id == operation_id {
                *guard = None;
                return true;
            }
        }
        false
    }
}

impl PlayerConnection {
    pub fn new(connection: Connection, world: World, entity: EntityId) -> Self {
        Self {
            connection,
            world,
            entity,
            send_cipher: Arc::new(RwLock::new(None)),
            outbound_failed: Arc::new(AtomicBool::new(false)),
            outbound_cleanup_scheduled: Arc::new(AtomicBool::new(false)),
            delivery_barrier: Arc::new(DeliveryBarrier::new()),
            dimension_transition: DimensionTransitionBarrier::new(),
            recv_cipher: Arc::new(RwLock::new(None)),
            encoder: Arc::new(RwLock::new(PackerEncoder::new())),
            decoder: Arc::new(RwLock::new(PackerDecoder::new())),
            protocol_version: Arc::new(AtomicU32::new(0)),
            protocol_profile: Arc::new(RwLock::new(None)),
            chunk_radius: Arc::new(AtomicU32::new(0)),
            status: Arc::new(RwLock::new(PlayerConnectionStatus::None)),
            data: Arc::new(RwLock::new(PlayerConnectionData::new())),
            resource_chunks_requested: Arc::new(RwLock::new(HashMap::new())),
            resource_pack_chunk_semaphore: Arc::new(Semaphore::new(1)),
            container_data: ContainerPropertyTracker::new(),
        }
    }

    /// Check whether a container property value changed, recording the new value.
    /// Returns `true` if the value is different from the last sent value (or was not yet sent).
    pub fn track_container_property(&self, window_id: u8, property: i32, value: i32) -> bool {
        self.container_data.track(window_id, property, value)
    }

    /// Clear tracked container property values for a window (e.g. on close or reopen).
    pub fn clear_container_window(&self, window_id: u8) {
        self.container_data.clear_window(window_id);
    }

    /// 当前的硬投递上下文代次。
    ///
    /// Current hard delivery-context generation.
    pub fn context_barrier(&self) -> u64 {
        self.delivery_barrier.current()
    }

    /// 启动一个新的硬投递上下文并返回其代次。
    ///
    /// 新上下文的控制数据包在本次调用之后生成，因此排在旧上下文已接受的所有
    /// 数据包之后；旧上下文中正在进行的准备会被拒绝，而不会消耗加密计数器。
    ///
    /// Start a new hard delivery context and return its generation.
    ///
    /// Control packets of the new context are produced after this call and
    /// therefore queue behind everything the old context already admitted;
    /// in-flight preparations from the old context are refused instead of
    /// consuming a cipher counter.
    pub fn begin_context_barrier(&self) -> u64 {
        self.delivery_barrier.begin()
    }

    /// 判断在 `barrier` 代次下开始的准备是否仍可被接受。
    ///
    /// Whether a preparation started under `barrier` may still be admitted.
    pub fn barrier_is_current(&self, barrier: u64) -> bool {
        self.delivery_barrier.is_current(barrier)
    }

    pub fn is_dimension_transition_active(&self) -> bool {
        self.dimension_transition.is_active()
    }

    pub fn is_dimension_transition_bouncing(&self) -> bool {
        self.dimension_transition.is_bouncing()
    }

    pub fn begin_dimension_transition(
        &self,
        operation_id: u64,
        to_wire_dimension: i32,
        target_position: (f32, f32, f32),
        needs_transit_bounce: bool,
        respawn: bool,
    ) -> crate::protocol::server::world::ChangeDimension {
        self.delivery_barrier.begin();
        self.dimension_transition.begin(
            operation_id,
            to_wire_dimension,
            target_position,
            needs_transit_bounce,
            respawn,
        )
    }

    pub fn on_dimension_change_ack(&self) -> DimensionAckStep {
        let step = self.dimension_transition.on_ack();
        if matches!(step, DimensionAckStep::SendFinal(_)) {
            self.delivery_barrier.begin();
        }
        step
    }

    pub fn abort_dimension_transition(&self, operation_id: u64) -> bool {
        let cleared = self.dimension_transition.abort(operation_id);
        if cleared {
            self.delivery_barrier.begin();
        }
        cleared
    }

    pub fn enable_compression(&self, compression: CompressionAlgorithm) {
        self.decoder
            .write()
            .set_compression_algorithm(Some(compression));
        self.encoder
            .write()
            .set_compression_algorithm(Some(compression));
    }

    pub fn disable_compression(&self) {
        self.decoder.write().set_compression_algorithm(None);
        self.encoder.write().set_compression_algorithm(None);
    }

    pub fn enable_encryption(&self, secret_key: Vec<u8>) -> Result<(), PlayerConnectionError> {
        // Build send/recv cipher states independently: the send counter belongs
        // to SendCipher and the receive counter to RecvCipher.
        let send = SendCipher::new(secret_key.clone(), self.get_protocol_version())
            .map_err(PlayerConnectionError::encryption_init)?;
        let recv = RecvCipher::new(secret_key, self.get_protocol_version())
            .map_err(PlayerConnectionError::encryption_init)?;
        *self.send_cipher.write() = Some(send);
        *self.recv_cipher.write() = Some(recv);
        Ok(())
    }

    pub async fn recv(&self) -> Result<BatchPacket, PlayerConnectionError> {
        let packet_data = self
            .connection
            .recv()
            .await
            .map_err(PlayerConnectionError::recv)?;
        // Decrypt + decompress + parse is a synchronous CPU critical section:
        // the lock is released at the end of the block and never held across await.
        let batch = {
            let mut cipher = self.recv_cipher.write();
            self.with_codec_context(|| {
                self.decoder
                    .read()
                    .decode(packet_data, cipher.as_mut())
                    .map_err(PlayerConnectionError::encryption)
            })?
        };
        crate::packet::dump::record_batch("in", Some(self.entity), "minecraft", &batch);
        Ok(batch)
    }

    pub async fn send_packet<P: MinecraftPacket + Clone + 'static + Send + Sync>(
        &self,
        packet: P,
        immediate: bool,
    ) -> Result<(), PlayerConnectionError> {
        self.send_packet_with_outcome(packet, immediate)
            .await
            .map(|_| ())
    }

    /// 发送数据包，并区分队列接受与刻意抑制。
    ///
    /// Send a packet and distinguish queue admission from intentional suppression.
    pub async fn send_packet_with_outcome<P: MinecraftPacket + Clone + 'static + Send + Sync>(
        &self,
        packet: P,
        immediate: bool,
    ) -> Result<PacketSendOutcome, PlayerConnectionError> {
        // Derive-generated type lookup gets the discriminant without converting
        // or cloning the packet. Keep the clone fallback for custom packet
        // implementations that are not a direct MinecraftPackets variant.
        let packet_id = MinecraftPackets::packet_id_for_type::<P>()
            .unwrap_or_else(|| packet.clone().to_packets().id());

        if self.debug_packet_blocked(packet_id) {
            let name = crate::packet::dump::packet_variant_name(&packet.clone().to_packets());
            log::debug!(
                "[packet-filter] dropped {name} (0x{packet_id:x}) per debug.blocked_packets"
            );
            return Ok(PacketSendOutcome::SuppressedByDebugFilter);
        }
        let barrier = self.context_barrier();
        let permit = self
            .connection
            .reserve_outbound_slot()
            .await
            .map_err(PlayerConnectionError::send_queue)?;

        self.send_packet_with_reserved_outcome(packet, immediate, packet_id, permit, barrier)
            .await
    }

    pub(crate) async fn send_packet_with_checked_outcome<P, A>(
        &self,
        packet: P,
        immediate: bool,
        admit: A,
    ) -> Result<PacketSendOutcome, PlayerConnectionError>
    where
        P: MinecraftPacket + Clone + 'static + Send + Sync,
        A: FnOnce(
            Vec<u8>,
            sc_raknet::connection::OutboundSlotPermit,
            &mut Option<Vec<u8>>,
        ) -> Result<PacketSendOutcome, PlayerConnectionError>,
    {
        let packet_id = MinecraftPackets::packet_id_for_type::<P>()
            .unwrap_or_else(|| packet.clone().to_packets().id());
        if self.debug_packet_blocked(packet_id) {
            return Ok(PacketSendOutcome::SuppressedByDebugFilter);
        }
        let barrier = self.context_barrier();
        let permit = self
            .connection
            .reserve_outbound_slot()
            .await
            .map_err(PlayerConnectionError::send_queue)?;
        self.prepare_packet_and_admit(packet, immediate, packet_id, permit, barrier, admit)
            .await
    }

    /// 在构造大型数据包负载、运行钩子或编码之前尝试最终的入队准入。
    /// Busy 是一个可显式重试的结果。
    ///
    /// Try final packet admission before constructing a large packet payload,
    /// running hooks, or encoding. Busy is an explicit retryable result.
    pub async fn try_send_packet_with_outcome<P, F, G>(
        &self,
        packet_factory: F,
        immediate: bool,
        queue_guard: G,
    ) -> Result<PacketSendOutcome, TrySendPacketError>
    where
        P: MinecraftPacket + Clone + 'static + Send + Sync,
        F: FnOnce() -> P,
        G: Send + 'static,
    {
        self.try_send_packet_with_checked_outcome(
            packet_factory,
            immediate,
            queue_guard,
            |plain, permit, trace| {
                self.admit_prepared(plain, immediate, permit, trace)?;
                Ok(PacketSendOutcome::Queued)
            },
        )
        .await
    }

    pub(crate) async fn try_send_packet_with_checked_outcome<P, F, G, A>(
        &self,
        packet_factory: F,
        immediate: bool,
        queue_guard: G,
        admit: A,
    ) -> Result<PacketSendOutcome, TrySendPacketError>
    where
        P: MinecraftPacket + Clone + 'static + Send + Sync,
        F: FnOnce() -> P,
        G: Send + 'static,
        A: FnOnce(
            Vec<u8>,
            sc_raknet::connection::OutboundSlotPermit,
            &mut Option<Vec<u8>>,
        ) -> Result<PacketSendOutcome, PlayerConnectionError>,
    {
        let known_packet_id = MinecraftPackets::packet_id_for_type::<P>();
        if let Some(packet_id) = known_packet_id {
            if self.debug_packet_blocked(packet_id) {
                log::debug!(
                    "[packet-filter] dropped {} (0x{packet_id:x}) per debug.blocked_packets",
                    std::any::type_name::<P>()
                );
                return Ok(PacketSendOutcome::SuppressedByDebugFilter);
            }
        }

        let barrier = self.context_barrier();
        let mut permit =
            self.connection
                .try_reserve_outbound_slot()
                .map_err(|error| match error {
                    sc_raknet::connection::OutboundAdmissionError::Busy { .. } => {
                        TrySendPacketError::busy("outbound command slots busy".into())
                    }
                    sc_raknet::connection::OutboundAdmissionError::Closed { .. } => {
                        TrySendPacketError::connection(PlayerConnectionError::send_queue(
                            SendQueueError::send_error("Send error"),
                        ))
                    }
                })?;
        permit.attach_guard(queue_guard);
        let packet = packet_factory();
        let packet_id = known_packet_id.unwrap_or_else(|| packet.clone().to_packets().id());
        self.prepare_packet_and_admit(packet, immediate, packet_id, permit, barrier, admit)
            .await
            .map_err(TrySendPacketError::connection)
    }

    async fn send_packet_with_reserved_outcome<
        P: MinecraftPacket + Clone + 'static + Send + Sync,
    >(
        &self,
        packet: P,
        immediate: bool,
        packet_id: u16,
        permit: sc_raknet::connection::OutboundSlotPermit,
        barrier: u64,
    ) -> Result<PacketSendOutcome, PlayerConnectionError> {
        self.prepare_packet_and_admit(
            packet,
            immediate,
            packet_id,
            permit,
            barrier,
            |plain, permit, trace| {
                self.admit_prepared(plain, immediate, permit, trace)?;
                Ok(PacketSendOutcome::Queued)
            },
        )
        .await
    }

    async fn prepare_packet_and_admit<P, A>(
        &self,
        packet: P,
        immediate: bool,
        packet_id: u16,
        permit: sc_raknet::connection::OutboundSlotPermit,
        barrier: u64,
        admit: A,
    ) -> Result<PacketSendOutcome, PlayerConnectionError>
    where
        P: MinecraftPacket + Clone + 'static + Send + Sync,
        A: FnOnce(
            Vec<u8>,
            sc_raknet::connection::OutboundSlotPermit,
            &mut Option<Vec<u8>>,
        ) -> Result<PacketSendOutcome, PlayerConnectionError>,
    {
        // Debug filter ([debug] blocked_packets): `send_packet` is the single
        // outbound entry, so intercept by packet id here without encoding or
        // RakNet admission. Takes effect after a restart, no recompile needed.
        if self.debug_packet_blocked(packet_id) {
            // This path suppresses the send, so the rare debug-only clone is
            // preferable to imposing a payload clone on every normal send.
            let name = crate::packet::dump::packet_variant_name(&packet.clone().to_packets());
            log::debug!(
                "[packet-filter] dropped {name} (0x{packet_id:x}) per debug.blocked_packets"
            );
            return Ok(PacketSendOutcome::SuppressedByDebugFilter);
        }
        // ⓪ Barrier check before any plugin-visible work: a hard context change
        // that already happened means this packet belongs to a retired context.
        if !self.barrier_is_current(barrier) {
            return Ok(PacketSendOutcome::StaleContext);
        }
        // 1. Sync dispatch: a hook calling set_cancelled(true) cancels this send.
        let hooks = self
            .world
            .get_resource::<PacketSendHooks>()
            .map(|hooks| hooks.snapshot())
            .unwrap_or_default();
        if !hooks.is_empty() {
            let cancelled = PacketSendHooks::dispatch_snapshot(
                hooks,
                self.entity,
                packet_id,
                std::any::type_name::<P>(),
                immediate,
                &packet,
            )
            .await;
            if cancelled {
                return Ok(PacketSendOutcome::CancelledByHook); // Cancelled: skip encoding and sending.
            }
        }
        let batch = BatchPacket::single(packet);
        let delay_ms = debug_send_delay_ms();
        let _serialize_guard = if delay_ms > 0 {
            let guard = debug_send_lock().lock().await;
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            Some(guard)
        } else {
            None
        };
        // ⓑ Re-check after hooks and compression: hooks may await for several
        // ticks, during which a teleport can retire this context. Refusing here
        // keeps the plaintext envelope and, crucially, the cipher counter unused.
        if !self.barrier_is_current(barrier) {
            return Ok(PacketSendOutcome::StaleContext);
        }
        crate::packet::dump::record_batch("out", Some(self.entity), "minecraft", &batch);
        let plain =
            self.with_codec_context(|| {
                self.encoder
                    .read()
                    .prepare(batch)
                    .map_err(PlayerConnectionError::encryption)
            })?;
        let mut trace = None;
        let result = admit(plain, permit, &mut trace);
        self.close_on_admission_failure(&result);
        if let Some(bytes) = trace {
            crate::packet::dump::record_wire(
                "out",
                Some(self.entity),
                "bedrock_wire",
                &bytes,
                "batch",
            );
        }
        let outcome = result?;
        if outcome != PacketSendOutcome::Queued {
            return Ok(outcome);
        }
        // 2. Async observation (eventbus, next tick; zero cost without subscribers).
        self.world.send_sc_event(
            self.entity,
            crate::packet_hooks::PacketSendEvent {
                entity: self.entity,
                packet_id,
                packet_name: std::any::type_name::<P>(),
                immediate,
            },
        );
        Ok(PacketSendOutcome::Queued)
    }

    /// 加密锁同时对入队排序。压缩与钩子均已在此之前完成；
    /// 此临界区内不会发生 await 或诊断 I/O。
    ///
    /// The cipher lock also orders enqueue. Compression and hooks have already
    /// completed; no await or diagnostic I/O occurs in this critical section.
    pub(crate) fn admit_prepared(
        &self,
        plain: Vec<u8>,
        immediate: bool,
        permit: sc_raknet::connection::OutboundSlotPermit,
        trace: &mut Option<Vec<u8>>,
    ) -> Result<(), PlayerConnectionError> {
        let mut cipher = self.send_cipher.write();
        if self.outbound_failed.load(Ordering::Acquire) {
            return Err(PlayerConnectionError::send_queue(
                SendQueueError::send_error("Send error"),
            ));
        }
        let bytes = PackerEncoder::finish(plain, cipher.as_mut());
        if crate::packet::dump::enabled() {
            *trace = Some(bytes.clone());
        }
        let result = self
            .connection
            .try_send_owned_with_permit(bytes, immediate, permit);
        if result.is_err() {
            self.outbound_failed.store(true, Ordering::Release);
        }
        result.map_err(PlayerConnectionError::send_queue)
    }

    fn close_on_admission_failure<T>(&self, result: &Result<T, PlayerConnectionError>) {
        if matches!(result, Err(PlayerConnectionError::SendQueueError { .. }))
            && !self.outbound_cleanup_scheduled.swap(true, Ordering::AcqRel)
        {
            // A consumed cipher counter cannot be retried or skipped. Closing
            // also wakes callers awaiting an outbound count permit.
            let connection = self.connection.clone();
            sc_ecs::async_manager::SCECSAsync::runtime().spawn(async move {
                connection.close().await;
            });
            self.world.send_event(DropConnection {
                entity: self.entity,
            });
        }
    }

    fn debug_packet_blocked(&self, packet_id: u16) -> bool {
        self.world
            .get_resource::<sc_utils::game::structs::server_properties::ServerProperties>()
            .is_some_and(|properties| properties.debug_blocked_packets.contains(&packet_id))
    }

    pub async fn send_batch(
        &self,
        packet: BatchPacket,
        immediate: bool,
    ) -> Result<(), PlayerConnectionError> {
        let barrier = self.context_barrier();
        let permit = self
            .connection
            .reserve_outbound_slot()
            .await
            .map_err(PlayerConnectionError::send_queue)?;
        self.send_batch_with_permit(packet, immediate, permit, barrier)
            .await
    }

    async fn send_batch_with_permit(
        &self,
        packet: BatchPacket,
        immediate: bool,
        permit: sc_raknet::connection::OutboundSlotPermit,
        _barrier: u64,
    ) -> Result<(), PlayerConnectionError> {
        // Debug: per-packet delay on all paths (SC_SEND_DELAY_MS in ms; 0 = no delay).
        // The login sequence, chunk pipeline, and first spawn all pass through
        // here; the delay plus a mutex serializes sends at a fixed interval, so
        // the last packet before a client crash identifies the crashing packet.
        let delay_ms = debug_send_delay_ms();
        let _serialize_guard = if delay_ms > 0 {
            let guard = debug_send_lock().lock().await;
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            Some(guard)
        } else {
            None
        };
        crate::packet::dump::record_batch("out", Some(self.entity), "minecraft", &packet);
        // Compression + encryption is a synchronous CPU critical section: the
        // lock is released at the end of the block and never held across await.
        let plain =
            self.with_codec_context(|| {
                self.encoder
                    .read()
                    .prepare(packet)
                    .map_err(PlayerConnectionError::encryption)
            })?;
        let mut trace = None;
        let result = self.admit_prepared(plain, immediate, permit, &mut trace);
        self.close_on_admission_failure(&result);
        if let Some(bytes) = trace {
            crate::packet::dump::record_wire(
                "out",
                Some(self.entity),
                "bedrock_wire",
                &bytes,
                "batch",
            );
        }
        result
    }

    /// 发送一个预序列化的常量数据包（登录缓存路径）。
    ///
    /// 与 [`Self::send_packet`] 的区别：
    /// - 负载是跨玩家共享的 `Arc<Vec<u8>>`（`[u16 id BE][payload]`），
    ///   不做每玩家重建、深拷贝或 NBT 重新序列化；
    /// - 跳过数据包钩子 / 发送事件（内容为常量），但 `debug.blocked_packets`
    ///   过滤器仍然生效；
    /// - 压缩 + 加密仍使用每连接的编码器。
    ///
    /// Send a pre-serialized constant packet (login cache path).
    ///
    /// Differences from [`Self::send_packet`]:
    /// - The body is a cross-player shared `Arc<Vec<u8>>` (`[u16 id BE][payload]`)
    ///   with no per-player rebuild, deep copy, or NBT re-serialization;
    /// - Packet hooks / send events are skipped (contents are constant), while
    ///   the `debug.blocked_packets` filter still applies;
    /// - Compression + encryption still use the per-connection encoder.
    pub async fn send_raw_packet(
        &self,
        packet: Arc<Vec<u8>>,
        immediate: bool,
    ) -> Result<(), PlayerConnectionError> {
        let packet_bytes = packet.as_slice();
        if packet_bytes.len() < 2 {
            return Err(PlayerConnectionError::encryption(
                PacketEncryptionError::io(std::io::Error::other(
                    "raw packet missing u16 packet id",
                )),
            ));
        }
        let packet_id = u16::from_be_bytes([packet_bytes[0], packet_bytes[1]]);
        let debug_blocked = self
            .world
            .get_resource::<sc_utils::game::structs::server_properties::ServerProperties>()
            .is_some_and(|properties| properties.debug_blocked_packets.contains(&packet_id));
        if debug_blocked {
            log::debug!(
                "[packet-filter] dropped cached packet 0x{packet_id:x} per debug.blocked_packets"
            );
            return Ok(());
        }
        let permit = self
            .connection
            .reserve_outbound_slot()
            .await
            .map_err(PlayerConnectionError::send_queue)?;
        let plain = self
            .encoder
            .read()
            .prepare(RawBatchPacket::single(packet))
            .map_err(PlayerConnectionError::encryption)?;
        let mut trace = None;
        let result = self.admit_prepared(plain, immediate, permit, &mut trace);
        self.close_on_admission_failure(&result);
        if let Some(bytes) = trace {
            crate::packet::dump::record_wire(
                "out",
                Some(self.entity),
                "bedrock_wire",
                &bytes,
                "batch",
            );
        }
        result
    }

    pub async fn disconnect(
        &self,
        reason: &str,
        hide_disconnect_screen: bool,
    ) -> Result<(), PlayerConnectionError> {
        self.disable_compression();
        // Failed sends (dead connection, e.g. client already disconnected) still
        // go through close + event cleanup, otherwise player entities leak.
        let _ = self
            .send_packet(
                Disconnect {
                    hide_disconnect_screen,
                    kick_message: reason.to_string(),
                },
                true,
            )
            .await;
        // Send Disconnect through the RakNet reliable retransmit window before
        // close (about 5s), so the client still receives the kick reason.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        self.connection.close().await;
        self.world.send_event(DropConnection {
            entity: self.entity,
        });
        Ok(())
    }

    pub fn set_protocol_version(&self, protocol_version: u32) {
        self.protocol_version
            .store(protocol_version, Ordering::Relaxed);
    }

    pub fn get_protocol_version(&self) -> u32 {
        self.protocol_version.load(Ordering::Relaxed)
    }

    pub fn set_protocol_profile(&self, profile: Arc<crate::protocol_profile::ProtocolProfile>) {
        *self.protocol_profile.write() = Some(profile);
    }

    pub fn protocol_profile(&self) -> Option<Arc<crate::protocol_profile::ProtocolProfile>> {
        self.protocol_profile.read().clone()
    }

    /// 获取线格式编解码所用的协议版本（若版本包清单覆盖了 `codec_protocol_version` 则用其值，否则用连接协议号）。
    pub fn wire_codec_version(&self) -> u32 {
        if let Some(profile) = self.protocol_profile() {
            if profile.codec_protocol_version != profile.protocol_version {
                return profile.codec_protocol_version;
            }
        }
        self.get_protocol_version()
    }

    /// 获取本连接对应版本包的盾牌物品运行时 ID。
    pub fn shield_runtime_id(&self) -> Option<u16> {
        self.protocol_profile()
            .and_then(|profile| (profile.shield_runtime_id != u16::MAX).then_some(profile.shield_runtime_id))
    }

    /// 在本连接的编解码上下文中执行同步闭包包（绑定线协议版本与连接专属盾牌 ID）。
    pub fn with_codec_context<R>(&self, f: impl FnOnce() -> R) -> R {
        crate::protocol::version::with_protocol_codec_context(
            self.wire_codec_version(),
            self.shield_runtime_id(),
            f,
        )
    }

    /// 将客户端入站物品运行时 ID 翻译为主包权威物品 ID（未绑定档案的测试直通；已知档案中未知物品返回 `None`）。
    pub fn translate_item_inbound(&self, client_runtime_id: u16) -> Option<u16> {
        if let Some(profile) = self.protocol_profile() {
            profile
                .item_translator
                .inbound_runtime_id(client_runtime_id)
        } else {
            Some(client_runtime_id)
        }
    }

    pub fn set_chunk_radius(&self, radius: i32) {
        self.chunk_radius
            .store(radius.max(0) as u32, Ordering::Relaxed);
    }

    pub fn get_chunk_radius(&self) -> i32 {
        self.chunk_radius.load(Ordering::Relaxed) as i32
    }

    pub fn set_status(&self, status: PlayerConnectionStatus) {
        *self.status.write() = status;
    }

    pub fn get_status(&self) -> PlayerConnectionStatus {
        *self.status.read()
    }

    pub fn set_data(&self, data: PlayerConnectionData) {
        *self.data.write() = data;
    }

    pub fn get_data(&self) -> PlayerConnectionData {
        (*self.data.read()).clone()
    }

    pub fn address(&self) -> SocketAddr {
        self.connection.address
    }

    pub fn get_resource_chunks_requested(&self) -> HashMap<Uuid, HashSet<u32>> {
        (*self.resource_chunks_requested.read()).clone()
    }

    pub fn register_chunk_request(&self, pack_id: Uuid, chunk_index: u32) -> bool {
        let mut map = self.resource_chunks_requested.write();
        map.entry(pack_id)
            .or_default()
            .insert(chunk_index)
    }

    pub fn clear_chunk_requests(&self) {
        self.resource_chunks_requested.write().clear();
    }

    /// 清除所有可能占用大量内存的内部状态。由 `drop_connection` 在
    /// `world.despawn()` 之前调用，以确保每玩家缓冲区被立即释放。
    /// SendQueue/RecvQueue 已由 `Connection::close()` 清除，但每玩家的记账数据
    /// （资源包区块请求、data）也需要显式清除，因为它们位于 `Arc<RwLock<...>>`
    /// 之后，可能被尚未丢弃 future 的仍在运行的处理任务引用。
    ///
    /// Clears all internal state that could retain significant memory. Called
    /// from `drop_connection` before `world.despawn()` to ensure per-player
    /// buffers are released immediately. The SendQueue/RecvQueue are already
    /// cleared by `Connection::close()`, but the per-player bookkeeping
    /// (resource chunk requests, data) also needs explicit clearing because
    /// these are behind `Arc<RwLock<...>>` and may be referenced by
    /// still-running handler tasks whose futures haven't been dropped yet.
    pub fn cleanup(&self) {
        // Clear resource chunk request tracking — can hold hundreds of entries
        // during a resource pack download.
        let mut chunks = self.resource_chunks_requested.write();
        chunks.clear();
        chunks.shrink_to_fit();
        drop(chunks);

        // Clear player data (skin, username, etc.)
        *self.data.write() = PlayerConnectionData::new();

        // Clear encryption & profile references
        *self.send_cipher.write() = None;
        *self.recv_cipher.write() = None;
        *self.protocol_profile.write() = None;
    }
}

/// 调试用的每数据包发送延迟（毫秒），只读取一次后缓存。
/// 通过 `SC_SEND_DELAY_MS` 配置；缺失或非法时为 0（不延迟）。
///
/// Debug per-packet send delay in ms, read once then cached.
/// Configured via `SC_SEND_DELAY_MS`; missing/invalid means 0 (no delay).
fn debug_send_delay_ms() -> u64 {
    static DELAY_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *DELAY_MS.get_or_init(|| {
        std::env::var("SC_SEND_DELAY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    })
}

/// 调试延迟的全局串行锁：在启用每数据包延迟时，
/// 使跨并发任务的发送顺序与调用顺序保持一致。
///
/// Global serial lock for the debug delay: keeps send order consistent with
/// call order across concurrent tasks when per-packet delay is enabled.
fn debug_send_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[derive(Clone)]
pub struct PlayerConnectionData {
    pub uuid: Uuid,
    pub xuid: String,
    pub username: String,
    pub client_id: i64,
    pub skin: Option<Skin>,
    pub device_os: LoginDevice,
    pub device_model: String,
    pub language_code: String,
    pub game_version: String,
    pub server_address: String,
}

impl PlayerConnectionData {
    pub fn new() -> Self {
        Self {
            uuid: Uuid::nil(),
            xuid: String::new(),
            username: String::new(),
            client_id: 0,
            skin: None,
            device_os: LoginDevice::Unknown,
            device_model: String::new(),
            language_code: String::new(),
            game_version: String::new(),
            server_address: String::new(),
        }
    }

    pub fn from_login(login: &Login) -> Self {
        Self {
            uuid: login.identity,
            xuid: login.xuid.clone(),
            username: login.username.clone(),
            client_id: login.client_id,
            skin: Some(login.skin.clone()),
            device_os: LoginDevice::from_u8(login.device_os),
            device_model: login.device_model.clone(),
            language_code: login.language_code.clone(),
            game_version: login.game_version.clone(),
            server_address: login.server_address.clone(),
        }
    }

    pub fn to_client_data(&self, protocol_version: u32) -> MinecraftClientData {
        let mut data = MinecraftClientData::default();
        data.uuid = self.uuid;
        data.display_name = self.username.clone();
        data.protocol_version = protocol_version;
        data
    }
}

impl Default for PlayerConnectionData {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::DeliveryBarrier;

    #[test]
    fn a_hard_context_change_advances_the_generation_and_retires_the_old_one() {
        let barrier = DeliveryBarrier::new();
        let first = barrier.current();
        assert!(barrier.is_current(first));

        let second = barrier.begin();
        assert_eq!(second, first + 1);
        assert!(
            !barrier.is_current(first),
            "a preparation from the retired context must be refused"
        );
        assert!(barrier.is_current(second));
    }

    #[test]
    fn repeated_context_changes_keep_advancing_monotonically() {
        let barrier = DeliveryBarrier::new();
        let mut generation = barrier.current();
        for _ in 0..8 {
            let next = barrier.begin();
            assert_eq!(next, generation + 1);
            generation = next;
        }
        assert!(barrier.is_current(generation));
        assert!(!barrier.is_current(generation - 1));
    }

    #[test]
    fn concurrent_context_changes_still_retire_every_older_generation() {
        use std::sync::Arc;
        let barrier = Arc::new(DeliveryBarrier::new());
        let before = barrier.current();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || barrier.begin())
            })
            .collect();
        let mut seen: Vec<u64> = handles
            .into_iter()
            .map(|handle| handle.join().expect("barrier thread"))
            .collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(
            seen.len(),
            4,
            "every concurrent switch must get its own generation"
        );
        assert!(seen.iter().all(|generation| *generation > before));
        assert!(!barrier.is_current(before));
    }

    #[test]
    fn dimension_transition_barrier_handles_direct_and_bounce_handshakes() {
        use crate::player_connection::{DimensionAckStep, DimensionTransitionBarrier};
        let barrier = DimensionTransitionBarrier::new();
        assert!(!barrier.is_active());
        assert_eq!(barrier.on_ack(), DimensionAckStep::Inactive);

        // 1) Direct cross-dimension switch (Overworld 0 -> Nether 1): single ACK completes.
        let pkt = barrier.begin(10, 1, (12.0, 64.0, -4.0), false, false);
        assert_eq!(pkt.dimension, 1);
        assert!(barrier.is_active());
        assert_eq!(
            barrier.on_ack(),
            DimensionAckStep::Complete {
                operation_id: 10,
                confirmed_wire_dimension: 1,
            }
        );
        assert!(!barrier.is_active());

        // 2) Same-wire-dimension cross-group switch (Overworld 0 -> Overworld 0): requires transit bounce + two ACKs.
        let bounce = barrier.begin(11, 0, (100.0, 70.0, 200.0), true, false);
        assert_ne!(bounce.dimension, 0);
        assert!(barrier.is_active());
        match barrier.on_ack() {
            DimensionAckStep::SendFinal(final_pkt) => assert_eq!(final_pkt.dimension, 0),
            other => panic!("expected SendFinal, got {other:?}"),
        }
        assert!(barrier.is_active());
        assert_eq!(
            barrier.on_ack(),
            DimensionAckStep::Complete {
                operation_id: 11,
                confirmed_wire_dimension: 0,
            }
        );
        assert!(!barrier.is_active());

        // 3) Abort clears mismatched or matching barrier safely.
        barrier.begin(12, 2, (0.0, 64.0, 0.0), false, false);
        assert!(!barrier.abort(999));
        assert!(barrier.is_active());
        assert!(barrier.abort(12));
        assert!(!barrier.is_active());
    }
}
