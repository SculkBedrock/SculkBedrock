//! 玩家交互（放置/破坏）边界事件与游戏域消费。
//!
//! Player interaction (place/break) boundary events and game-domain
//! consumption.
//!
//! 事件流：网络解码进入每玩家有界有序的 [`MiningInbox`] 输入/放置边界事件，
//! 然后插件行为系统（SCPluginEventUpdate，可 Deny/Handle），然后本模块的
//! 内核默认（SCEventUpdate）：校验，然后入队 [`BlockChangeQueue`]（分支 A），
//! 然后 PostUpdate apply 落地区块，然后 BlockChanged，然后广播（分支 B）。
//! Event flow: network decoding goes to per-player bounded ordered
//! [`MiningInbox`] input / place boundary events, then plugin behavior
//! systems (SCPluginEventUpdate, may Deny/Handle), then this module's
//! kernel default (SCEventUpdate): validate, then [`BlockChangeQueue`]
//! enqueue (branch A), then PostUpdate apply lands chunks, then
//! BlockChanged, then broadcast (branch B).
//!
//! 完整实现：面偏移数学、物品到方块映射（ItemRegistry）、背包抽取
//! （PlayerInventory）、距离检查（Transform 到目标方块的距离）、
//! 两段式破坏（START_BREAK 记录，STOP_BREAK 提交）。
//! Full implementation: face offset math, item-to-block mapping
//! (ItemRegistry), inventory drain (PlayerInventory), distance checks
//! (Transform to target-block distance), two-phase breaks (START_BREAK
//! records, STOP_BREAK commits).
//!
//! 破坏时长是**方块数据驱动**的：目标状态转到 `BlockStateId`，然后查方块
//! JSON 快照的固定稠密列（`minecraft:destructible_by_mining` 秒数 x 20
//! 向上取整；`sc:unbreakable` 在生存模式拒绝；未声明的状态使用
//! [`FALLBACK_BREAK_TIME_TICKS`]）。生存模式按权威服务端计时落地破坏
//! （[`advance_block_break`]）；客户端提前的 STOP_BREAK 不破坏任何东西；
//! 创造模式忽略硬度。
//! Break duration is **block-data driven**: target state goes to
//! `BlockStateId`, then the block JSON snapshot's fixed dense columns
//! (`minecraft:destructible_by_mining` seconds x 20 rounded up;
//! `sc:unbreakable` denies survival; undeclared states use
//! [`FALLBACK_BREAK_TIME_TICKS`]). Survival mode lands breaks on
//! authoritative server timing ([`advance_block_break`]); client early
//! STOP_BREAK commits break nothing; creative mode ignores hardness.

use log::{debug, info, warn};
use sc_block::block_json::BlockJsonRegistry;
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::write::{
    update_flags, BlockChangeQueue, BlockExpectation,
};
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::event::Event;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_entity::motion::Transform;
use sc_entity::MinecraftEntityId;
use sc_item::{ItemRegistry, ItemStack, PlayerInventory};
use sc_utils::game::client::MinecraftClient;
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::ChunkKey;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use crate::inventory::ContainerOpen;
use crate::net::{
    BlockBreakProgress, ClosePlayerInventory, CorrectBlockPrediction, IntentPublisher,
    NetworkOutbox, OpenPlayerInventory, PendingConnectionFaults,
    PendingInventoryResync, ResyncInventory,
};

pub mod breaking;
pub mod bucket;
pub mod mining;
pub mod placing;
pub mod use_place;

pub use breaking::handle_break_block;
pub use mining::{advance_block_break, handle_abort_break, handle_start_break};
pub use placing::{handle_place_block, resolve_block_placement_reservations};

/// 秒到 tick 的换算基数（Bedrock 每秒 20 tick）。
///
/// Seconds-to-ticks conversion base (Bedrock runs 20 ticks/second).
const TICKS_PER_SECOND: f32 = 20.0;

/// 没有 `minecraft:destructible_by_mining` 的状态使用的**显式**回退时长
/// （tick）。
///
/// **Explicit** fallback duration (ticks) for states without
/// `minecraft:destructible_by_mining`.
///
/// 不是猜测：常量被显式命名，且启动时记录未声明状态的数量（参见
/// `sc_bootstrap::load_block_bundle`）；权威数据到达后回退即消失。
/// Not a guess: the constant is named explicitly and startup logs the
/// undeclared-state count (see `sc_bootstrap::load_block_bundle`); the
/// fallback vanishes once authoritative data arrives.
pub const FALLBACK_BREAK_TIME_TICKS: i32 = 20;

/// `BlockBreakProgress` 进度分母（协议固定 0..=65535）。
///
/// `BlockBreakProgress` progress denominator (protocol-fixed 0..=65535).
const BREAK_PROGRESS_MAX: i32 = 65_535;

/// 客户端预测与权威服务端计时的容差（tick；5 tick = 250ms）。
///
/// Tolerance between client prediction and authoritative server timing
/// (ticks; 5 ticks = 250ms).
///
/// 实测（2026-10-07 线上日志）：由于服务端 `started_at` 从 START 包到达的
/// tick 才开始，比客户端按下晚网络半程加 tick 量化，客户端总是比服务端
/// 早 1-3 tick 提交（`need 60 ticks, have 58 ticks` /
/// `need 350 ticks, have 347 ticks`）。容差内的完成直接落地（不回滚）；
/// 超出容差的仍按作弊级早提交回滚并保留计时。
/// Measured (2026-10-07 live logs): clients always submit 1-3 ticks earlier
/// than the server (`need 60 ticks, have 58 ticks` /
/// `need 350 ticks, have 347 ticks`) because server-side `started_at`
/// starts on the tick the START packet arrives, later than the client press
/// by network half-trip plus tick quantization. In-tolerance completions
/// land directly (no rollback); out-of-tolerance ones still roll back as
/// cheating-level early submits and keep timing.
pub const BREAK_EARLY_TOLERANCE_TICKS: i32 = 5;

/// 最大破坏/放置交互距离平方（格²），参照 PowerNukkitX `Player.java`：
/// - 生存/冒险模式：7 格（`7² = 49.0`）
/// - 创造模式：13 格（`13² = 169.0`）
///
/// Max break/place interaction distance squared (blocks²), matching PowerNukkitX:
/// - Survival/Adventure: 7 blocks (`7² = 49.0`)
/// - Creative: 13 blocks (`13² = 169.0`)
const SURVIVAL_BLOCK_REACH_SQ: f32 = 49.0;
const CREATIVE_BLOCK_REACH_SQ: f32 = 169.0;

/// 面到偏移向量（0=down, 1=up, 2=north, 3=south, 4=west, 5=east）。
///
/// Face to offset vector (0=down, 1=up, 2=north, 3=south, 4=west, 5=east).
///
/// 面序数：DOWN=0、UP=1、NORTH=2、SOUTH=3、WEST=4、EAST=5。
/// Face ordinals: DOWN=0, UP=1, NORTH=2, SOUTH=3, WEST=4, EAST=5.
const FACE_OFFSETS: [(i32, i32, i32); 6] = [
    (0, -1, 0), // 0: DOWN
    (0, 1, 0),  // 1: UP
    (0, 0, -1), // 2: NORTH
    (0, 0, 1),  // 3: SOUTH
    (-1, 0, 0), // 4: WEST
    (1, 0, 0),  // 5: EAST
];

/// 按面 id 取偏移向量；越界的面默认向上。
///
/// Offset by face id; out-of-range faces default to up.
///
/// - `face`: 面序数
pub(crate) fn face_offset(face: u8) -> (i32, i32, i32) {
    FACE_OFFSETS
        .get(face as usize)
        .copied()
        .unwrap_or((0, 1, 0))
}

// Boundary events.

/// 开始破坏请求（网络层解码 `PlayerAction START_BREAK` 后发出）。
///
/// Start-break request (sent after the network layer decodes
/// `PlayerAction START_BREAK`).
///
/// 生存两段式破坏第一阶段：只记录 [`BreakingState`]，不破坏任何方块。
/// Survival two-phase break, phase one: record [`BreakingState`] only,
/// break nothing.
#[derive(Event, Clone, Debug)]
pub struct StartBreakRequest {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 目标方块坐标。
    ///
    /// Target block position.
    pub position: BlockPosition,
    /// 点击面序数。
    ///
    /// Clicked face ordinal.
    pub face: u8,
}

/// 中止破坏请求（网络层解码 `PlayerAction ABORT_BREAK` 后发出）。
///
/// Abort-break request (sent after the network layer decodes
/// `PlayerAction ABORT_BREAK`).
///
/// 清除匹配的 [`BreakingState`]；`None` 仅用于无目标的旧插件取消。
/// Clear the matching [`BreakingState`]; `None` is only for targetless
/// legacy-plugin cancels.
#[derive(Event, Clone, Debug)]
pub struct AbortBreakRequest {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 目标方块坐标（可为空）。
    ///
    /// Target block position (optional).
    pub position: Option<BlockPosition>,
}

/// 挖掘动作：边界事件在 inbox 中的有序表示。
///
/// Mining action: ordered representation of boundary events in the inbox.
#[derive(Clone, Debug)]
pub enum MiningAction {
    /// 开始破坏。
    ///
    /// Start breaking.
    Start {
        /// 目标方块坐标。
        ///
        /// Target block position.
        position: BlockPosition,
        /// 点击面序数。
        ///
        /// Clicked face ordinal.
        face: u8,
    },
    /// 中止破坏。
    ///
    /// Abort breaking.
    Abort {
        /// 目标方块坐标。
        ///
        /// Target block position.
        position: BlockPosition,
    },
    /// 提交破坏。
    ///
    /// Commit a break.
    Break {
        /// 目标方块坐标。
        ///
        /// Target block position.
        position: BlockPosition,
        /// 点击面序数。
        ///
        /// Clicked face ordinal.
        face: u8,
        /// 是否要求 BreakingState 匹配。
        ///
        /// Whether BreakingState must match.
        require_breaking_state: bool,
    },
    /// 切换手持槽位。
    ///
    /// Switch the held slot.
    HeldSlot {
        /// 目标槽位（0..8）。
        ///
        /// Target slot (0..8).
        slot: u8,
    },
}

/// 带世界与上下文纪元的挖掘动作（保证按世界有序处理）。
///
/// Mining action tagged with world and context epoch (ordered per-world
/// processing).
#[derive(Clone, Debug)]
pub struct OrderedMiningAction {
    /// 动作所属的存档世界 id。
    ///
    /// Save-world id the action belongs to.
    pub world_id: MinecraftWorldId,
    /// 提交时的区块视图纪元（过期动作被丢弃）。
    ///
    /// Chunk-view epoch at submit time (stale actions are dropped).
    pub context_epoch: Option<u64>,
    /// 挖掘动作。
    ///
    /// The mining action.
    pub action: MiningAction,
}

/// 每玩家的挖掘输入收件箱（有界、有序）。
///
/// Per-player mining input inbox (bounded, ordered).
#[derive(Component, Default)]
pub struct MiningInbox {
    pending: Mutex<VecDeque<OrderedMiningAction>>,
}

impl MiningInbox {
    /// 收件箱容量上限。
    ///
    /// Inbox capacity.
    pub const MAX_ACTIONS: usize = 128;

    /// 尝试入队一个动作；已满时返回 `false`（丢弃）。
    ///
    /// Tries to enqueue an action; returns `false` (dropped) when full.
    ///
    /// - `action`: 有序挖掘动作
    pub fn try_push(&self, action: OrderedMiningAction) -> bool {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if pending.len() >= Self::MAX_ACTIONS {
            return false;
        }
        pending.push_back(action);
        true
    }

    /// 取走全部待处理动作（清空收件箱）。
    ///
    /// Takes all pending actions (clearing the inbox).
    fn take(&self) -> VecDeque<OrderedMiningAction> {
        std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }
}

/// 读取实体的区块视图纪元（动作新鲜度校验用）。
///
/// Reads an entity's chunk-view epoch (action freshness check).
///
/// - `world`: ECS 世界
/// - `entity`: 实体 id
pub fn mining_context_epoch(world: &World, entity: &EntityId) -> Option<u64> {
    world
        .get_component::<sc_world::chunk_view::ChunkView>(entity)
        .map(|view| view.read().epoch)
}

/// 排空所有玩家的挖掘收件箱并分发到对应处理器。
///
/// Drains every player's mining inbox and dispatches to the matching
/// handlers.
///
/// 世界不匹配或纪元过期的动作被丢弃。
/// Actions with a mismatched world or stale epoch are dropped.
///
/// - `world`: ECS 世界
/// - `queue`: 方块变更队列
/// - `outbox`: 网络 outbox
pub fn drain_mining_actions(
    world: World,
    mut queue: ResMut<BlockChangeQueue>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    for entity in world.entities_with_component::<MiningInbox>() {
        let Some(inbox) = world.get_component::<MiningInbox>(&entity) else {
            continue;
        };
        for request in inbox.take() {
            let current_world = world.get_component::<MinecraftWorldId>(&entity);
            if current_world.as_deref() != Some(&request.world_id)
                || mining_context_epoch(&world, &entity) != request.context_epoch
            {
                continue;
            }
            match request.action {
                MiningAction::Start { position, face } => mining::start_break(
                    &world,
                    &StartBreakRequest {
                        entity,
                        position,
                        face,
                    },
                    &mut queue,
                    &mut outbox,
                ),
                MiningAction::Abort { position } => mining::abort_break(
                    &world,
                    &AbortBreakRequest {
                        entity,
                        position: Some(position),
                    },
                    &mut queue,
                    &mut outbox,
                ),
                MiningAction::Break {
                    position,
                    face,
                    require_breaking_state,
                } => breaking::break_block(
                    &world,
                    &BreakBlockRequest {
                        entity,
                        position,
                        face,
                        require_breaking_state,
                    },
                    &mut queue,
                    &mut outbox,
                ),
                MiningAction::HeldSlot { slot } => {
                    if slot <= 8 {
                        if let Some(inventory) = world.get_component::<PlayerInventory>(&entity) {
                            if inventory.selected_slot() != slot
                                && inventory.set_selected_slot(slot)
                            {
                                cancel_break(&world, &entity, &mut outbox);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 提交破坏请求（网络层解码 `PlayerAction STOP_BREAK` 或
/// `CREATIVE_PLAYER_DESTROY_BLOCK` 后发出）。
///
/// Commit-break request (sent after the network layer decodes
/// `PlayerAction STOP_BREAK` or `CREATIVE_PLAYER_DESTROY_BLOCK`).
///
/// `require_breaking_state=true`（生存 STOP_BREAK）时 [`BreakingState`]
/// 的位置必须匹配；`false`（创造瞬间破坏）时跳过校验直接破坏。
/// With `require_breaking_state=true` (survival STOP_BREAK), the
/// [`BreakingState`] position must match; with `false` (creative instant
/// destroy), skip validation and break.
#[derive(Event, Clone, Debug)]
pub struct BreakBlockRequest {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 目标方块坐标。
    ///
    /// Target block position.
    pub position: BlockPosition,
    /// 点击面序数。
    ///
    /// Clicked face ordinal.
    pub face: u8,
    /// 是否要求 BreakingState 匹配（生存 STOP_BREAK=true，创造破坏=false）。
    ///
    /// Whether BreakingState must match (survival STOP_BREAK=true, creative
    /// destroy=false).
    pub require_breaking_state: bool,
}

/// 放置方块请求（网络层解码 `InventoryTransaction USE_ITEM` 后发出）。
///
/// Place-block request (sent after the network layer decodes
/// `InventoryTransaction USE_ITEM`).
#[derive(Event, Clone, Debug)]
pub struct PlaceBlockRequest {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 被点击的方块坐标（放置目标 = 该坐标加面偏移）。
    ///
    /// Clicked block coordinates (place target = these plus the face
    /// offset).
    pub position: BlockPosition,
    /// 点击面序数。
    ///
    /// Clicked face ordinal.
    pub face: u8,
    /// 使用的快捷栏槽位。
    ///
    /// Hotbar slot used.
    pub hotbar_slot: i32,
    /// 手持物品运行时 id（0 = 空气）。
    ///
    /// Held item runtime id (0 = air).
    pub item_id: i32,
    /// 协议给出的绝对点击点 Y；格内分数决定楼梯/活板门倒置
    /// （0.0 即方块基部，保持旧的下半部放置）。
    ///
    /// Absolute click-point Y from the protocol; the within-block fraction
    /// decides stairs/trapdoor upside-down (0.0, the block base, keeps the
    /// legacy bottom-half placement).
    pub click_y: f32,
}

/// 手持槽位切换请求（网络层解码 `MobEquipment` 后发出）。
///
/// Hotbar slot switch request (sent after the network layer decodes
/// `MobEquipment`).
#[derive(Event, Clone, Debug)]
pub struct HeldSlotChanged {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 新手持槽位（0..8）。
    ///
    /// New hotbar slot (0..8).
    pub slot: u8,
}

/// 打开背包/容器请求。
///
/// Open-inventory request.
#[derive(Event, Clone, Debug)]
pub struct OpenInventoryRequest {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 目标容器的实体运行时 id。
    ///
    /// Target container entity runtime id.
    pub target_entity_id: u64,
}

/// 关闭背包/容器请求。
///
/// Close-inventory request.
#[derive(Event, Clone, Debug)]
pub struct CloseInventoryRequest {
    /// 发起交互的实体。
    ///
    /// Entity that initiated the interaction.
    pub entity: EntityId,
    /// 窗口 id。
    ///
    /// Window id.
    pub window_id: u8,
    /// 容器类型字节。
    ///
    /// Container type byte.
    pub container_type: i8,
    /// 是否由服务端主动发起。
    ///
    /// Whether the close was server-initiated.
    pub was_server_initiated: bool,
}

// Components.

/// 等待权威方块写入的背包预留。
///
/// Inventory reservations waiting for the authoritative block write.
#[derive(sc_ecs::resource::Resource, Default)]
pub struct BlockPlacementReservations {
    pending: HashMap<u64, InventoryReservation>,
}

impl BlockPlacementReservations {
    /// Registers an inventory slot-snapshot rollback & optional applied sound/particle cue
    /// keyed by the primary `BlockChangeQueue` `request_id`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reserve_slot_snapshots(
        &mut self,
        request_id: u64,
        entity: EntityId,
        inventory: Option<(PlayerInventory, Vec<(usize, ItemStack)>)>,
        on_applied_effect: Option<(
            MinecraftWorldId,
            BlockPosition,
            crate::net::SoundCue,
            Option<crate::net::ParticleCue>,
        )>,
    ) {
        let (inventory, rollback) = match inventory {
            Some((inv, slots)) => (Some(inv), Some(ReservationKind::SlotSnapshots(slots))),
            None => (None, None),
        };
        self.pending.insert(
            request_id,
            InventoryReservation {
                entity,
                inventory,
                rollback,
                on_applied_effect,
            },
        );
    }
}

pub(super) enum ReservationKind {
    /// 普通单方块放置失败时退回 1 个放置物品。
    PlacedOne { slot: usize, item: ItemStack },
    /// 桶/双格互换操作失败时按整槽快照精确还原。
    SlotSnapshots(Vec<(usize, ItemStack)>),
}

/// 单条背包预留：放置落地后要扣除的物品。
///
/// One inventory reservation: the item to deduct once the placement lands.
pub(super) struct InventoryReservation {
    /// 预留所属实体。
    ///
    /// Entity owning the reservation.
    entity: EntityId,
    /// 预留时点的背包快照（创造模式等不改背包时可为 `None`）。
    ///
    /// Inventory snapshot taken at reservation time (`None` when inventory was untouched).
    inventory: Option<PlayerInventory>,
    /// 失败回滚指令（创造模式仅需音效时为 `None`）。
    rollback: Option<ReservationKind>,
    /// 权威提交成功后才发射的补充表现副作用（如倒水/取水音效，避免失败幽灵音）。
    on_applied_effect: Option<(
        MinecraftWorldId,
        BlockPosition,
        crate::net::SoundCue,
        Option<crate::net::ParticleCue>,
    )>,
}

/// 玩家正在破坏的方块状态（挂在玩家实体上的组件）。
///
/// Block state a player is breaking (component on the player entity).
///
/// 生存模式：START_BREAK 启动权威服务端计时（时长取自方块 JSON 稠密列，
/// 参见 [`MiningProfile`]）；每 tick [`advance_block_break`] 推进它，
/// 到期即落地破坏。客户端 STOP_BREAK 只在计时完成后才提交；提前提交被拒绝。
/// 创造模式：CREATIVE_PLAYER_DESTROY_BLOCK 直接提交（无 BreakingState、
/// 无挖掘时长检查，与创造模式基岩版破坏一致）。
/// Survival: START_BREAK starts authoritative server timing (durations from
/// the block JSON dense columns, see [`MiningProfile`]); each tick
/// [`advance_block_break`] advances it, and expiry lands the break. Client
/// STOP_BREAK only commits once timing completes; early commits are
/// rejected. Creative: CREATIVE_PLAYER_DESTROY_BLOCK commits directly (no
/// BreakingState, no mining-time check, matching creative bedrock breaking).
#[derive(Component, Clone, Debug, Default)]
pub struct BreakingState {
    /// 正在破坏的位置（None = 未在破坏）。
    ///
    /// Position under breaking (None = not breaking).
    pub position: Option<BlockPosition>,
    /// 破坏开始时的面（用于日志/调试）。
    ///
    /// Face at break start (for logs/debugging).
    pub face: u8,
    /// 破坏开始时的目标方块（提交/到期时复查，目标变化绝不破坏）。
    ///
    /// Target block at break start (rechecked on commit/expiry so changed
    /// targets never break).
    pub target: Option<BlockRuntimeId>,
    /// 破坏该状态所需 tick 数（取自方块 JSON 挖掘秒数列）。
    ///
    /// Ticks to break this state (from the block JSON mining-seconds column).
    pub required_ticks: i32,
    /// 由单调耗时换算的 tick 数，仅用于诊断。
    ///
    /// Ticks converted from monotonic elapsed time, diagnostics only.
    pub elapsed_ticks: i32,
    /// 破坏所属的存档世界。
    ///
    /// Save world the break belongs to.
    pub world_id: Option<MinecraftWorldId>,
    /// 破坏开始时的区块视图纪元。
    ///
    /// Chunk-view epoch at break start.
    pub context_epoch: Option<u64>,
    /// 破坏开始时的世界实例号。
    ///
    /// World incarnation at break start.
    pub incarnation: u128,
    /// 破坏开始时的手持物快照。
    ///
    /// Hand snapshot at break start.
    pub hand: sc_block::mining_drops::HandSnapshot,
    /// 是否为创造模式破坏。
    ///
    /// Whether the break is creative-mode.
    pub creative: bool,
    /// 所有者接受破坏开始时的单调时间；客户端时钟无法推进它。
    ///
    /// Monotonic time when the owner accepted the break start; client clocks
    /// cannot advance it.
    pub started_at: Option<Instant>,
}

impl BreakingState {
    /// 到 `now` 为止经过的 tick 数（由单调时钟换算）。
    ///
    /// Elapsed ticks as of `now` (converted from the monotonic clock).
    ///
    /// - `now`: 当前单调时间
    fn elapsed_at(&self, now: Instant) -> i32 {
        self.started_at
            .map(|start| {
                (now.saturating_duration_since(start).as_millis() / 50).min(i32::MAX as u128) as i32
            })
            .unwrap_or(0)
    }

    /// 到 `now` 为止是否已完成破坏计时。
    ///
    /// Whether the break timing is complete as of `now`.
    ///
    /// - `now`: 当前单调时间
    fn complete_at(&self, now: Instant) -> bool {
        self.elapsed_at(now) >= self.required_ticks.max(1)
    }
}

// Break durations (block JSON data-driven).

/// 一个状态的挖掘判定（取自固定的方块 JSON 稠密列，而非硬编码表）。
///
/// Mining decision for one state (from fixed block JSON dense columns, not
/// hardcoded tables).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MiningProfile {
    /// 挖掘所需 tick 数（`minecraft:destructible_by_mining` 秒数 x 20
    /// 向上取整，或 `sc:mining` `base/(tool*enchant)` 换算）。
    ///
    /// Ticks to mine (`minecraft:destructible_by_mining` seconds x 20
    /// rounded up, or `sc:mining` `base/(tool*enchant)` conversion).
    pub required_ticks: i32,
    /// `sc:unbreakable`：生存模式不可破坏。
    ///
    /// `sc:unbreakable`: unbreakable in survival.
    pub unbreakable: bool,
    /// 时长是否来自声明数据（false = 未声明，使用显式回退）。
    ///
    /// Whether the duration comes from declared data (false = undeclared,
    /// uses the explicit fallback).
    pub declared: bool,
    /// `sc:mining` `can_mine`（`false` = 该工具在生存模式被拒；创造绕过）。
    ///
    /// `sc:mining` `can_mine` (`false` = this tool is refused in survival;
    /// creative bypasses).
    pub can_mine: bool,
}

impl MiningProfile {
    /// 未声明挖掘秒数的显式回退（常量且可统计）。
    ///
    /// Explicit fallback for undeclared mining seconds (constant and
    /// countable).
    pub const fn fallback() -> Self {
        Self {
            required_ticks: FALLBACK_BREAK_TIME_TICKS,
            unbreakable: false,
            declared: false,
            can_mine: true,
        }
    }

    /// 不可破坏（`sc:unbreakable`）。
    ///
    /// Unbreakable (`sc:unbreakable`).
    pub const fn unbreakable() -> Self {
        Self {
            required_ticks: i32::MAX,
            unbreakable: true,
            declared: true,
            can_mine: true,
        }
    }

    /// 工具无法挖掘（`sc:mining` `can_mine=false`；生存拒绝，创造绕过）。
    ///
    /// Tool cannot mine (`sc:mining` `can_mine=false`; refused in survival,
    /// creative bypasses).
    pub const fn denied() -> Self {
        Self {
            required_ticks: i32::MAX,
            unbreakable: false,
            declared: true,
            can_mine: false,
        }
    }

    /// 秒转 tick（向上取整，至少 1 tick；非有限/负值视为未声明）。
    ///
    /// Seconds to ticks (rounded up, at least 1 tick; non-finite/negative
    /// counts as undeclared).
    ///
    /// - `seconds`: 秒数
    pub fn from_seconds(seconds: f32) -> Self {
        if !seconds.is_finite() || seconds < 0.0 {
            return Self::fallback();
        }
        let ticks = (seconds * TICKS_PER_SECOND).ceil() as i32;
        Self {
            required_ticks: ticks.max(1),
            unbreakable: false,
            declared: true,
            can_mine: true,
        }
    }
}

/// Break-progress packet `event_data` value: **per-tick increments** (not absolute progress).
///
/// `BLOCK_START_BREAK` speed parameter is `65535 / breakTick`.
/// Stock blocks show client-predicted cracks; no per-tick UPDATE_BREAK here.
///
/// Steps are at least 1 (even very long breaks must visibly advance); illegal tick counts degrade to full,
/// never dividing by zero or going negative.
pub fn break_progress_step(required_ticks: i32) -> i32 {
    if required_ticks <= 0 {
        return BREAK_PROGRESS_MAX;
    }
    (BREAK_PROGRESS_MAX / required_ticks).max(1)
}

/// Target-block mining decision: `runtime_id` goes to `BlockStateId`, then block JSON dense columns.
///
/// Missing snapshot/registry (old packs without declared block_data) or unregistered states fall back
/// to the explicit [`MiningProfile::fallback`]: never silently guessing values, with startup logging the scale.
///
/// Legacy format compatibility: without `sc:mining`, keep `minecraft:destructible_by_mining` (or fall back).
pub fn mining_profile(world: &World, runtime_id: BlockRuntimeId) -> MiningProfile {
    mining_profile_with_hand(
        world,
        runtime_id,
        &sc_block::mining_drops::HandSnapshot::default(),
    )
}

/// Hand snapshot (by-value item stack copy from the break request; holds no inventory lock).
///
/// - Empty hands always take the `default` rule, matching no `tools[].items`;
/// - Enchant levels are a limited first implementation: the protocol has no enchant table yet,
///   so live paths use `0` (no bonus, no error); tests inject levels through pure functions.
///   Undeclared enchants do nothing; unknown enchant keys are rejected at load and never run.
pub fn hand_snapshot(world: &World, entity: &EntityId) -> sc_block::mining_drops::HandSnapshot {
    let Some(inventory) = world.get_component::<PlayerInventory>(entity) else {
        return sc_block::mining_drops::HandSnapshot::default();
    };
    let slot = inventory.selected_slot() as usize;
    let Some(stack) = inventory.get(slot) else {
        return sc_block::mining_drops::HandSnapshot::default();
    };
    if stack.is_empty() {
        return sc_block::mining_drops::HandSnapshot::default();
    }
    let item = world
        .get_resource::<ItemRegistry>()
        .and_then(|registry| registry.get(stack.runtime_id))
        .map(|def| def.name.to_string());
    sc_block::mining_drops::HandSnapshot {
        item,
        efficiency_level: 0,
        fortune_level: 0,
    }
}

/// Tool/enchant-aware mining decision (tool multipliers and efficiency when `sc:mining` exists).
pub fn mining_profile_with_hand(
    world: &World,
    runtime_id: BlockRuntimeId,
    hand: &sc_block::mining_drops::HandSnapshot,
) -> MiningProfile {
    let Some(snapshot) = world
        .get_resource::<BlockJsonRegistry>()
        .and_then(|registry| registry.get())
    else {
        return MiningProfile::fallback();
    };
    let Some(state_id) = world
        .get_resource::<BlockStateRegistry>()
        .and_then(|registry| registry.by_runtime_id(runtime_id))
    else {
        return MiningProfile::fallback();
    };
    if snapshot.is_unbreakable(state_id.0) {
        return MiningProfile::unbreakable();
    }
    if let Some(compiled) = snapshot.mining_of(state_id.0) {
        match sc_block::mining_drops::mining_decision(compiled, hand) {
            sc_block::mining_drops::MineDecision::Deny => return MiningProfile::denied(),
            sc_block::mining_drops::MineDecision::Mine { required_ticks, .. } => {
                return MiningProfile {
                    required_ticks,
                    unbreakable: false,
                    declared: true,
                    can_mine: true,
                };
            }
        }
    }
    match snapshot.mining_seconds_of(state_id.0) {
        Some(seconds) => MiningProfile::from_seconds(seconds),
        None => MiningProfile::fallback(),
    }
}

// Validation helpers.

/// Distance check: player-to-target-center distance squared must stay within the
/// gamemode reach limit (`CREATIVE_BLOCK_REACH_SQ` = 13², `SURVIVAL_BLOCK_REACH_SQ` = 7²).
/// Entities without Transform (not yet initialized) skip validation and may act.
pub(crate) fn in_reach(world: &World, entity: &EntityId, target: &BlockPosition) -> bool {
    let Some(transform) = world.get_component::<Transform>(entity) else {
        return true; // No position info; skip the reach check.
    };
    let pos = { transform.read().position };
    let dx = pos.x - (target.x as f32 + 0.5);
    let dy = pos.y - (target.y as f32 + 0.5);
    let dz = pos.z - (target.z as f32 + 0.5);
    let max_dist_sq = if is_creative(world, entity) {
        CREATIVE_BLOCK_REACH_SQ
    } else {
        SURVIVAL_BLOCK_REACH_SQ
    };
    dx * dx + dy * dy + dz * dz <= max_dist_sq
}

/// 创造模式手持物品是否允许破坏方块（参照 PowerNukkitX `PlayerAuthInputHandler`
/// 与原版基岩版规则：声明 `sc:sword` 或 `minecraft:can_destroy_in_creative: false`
/// 的物品在创造模式下不能破坏方块）。
fn can_destroy_in_creative(world: &World, entity: &EntityId) -> bool {
    if let (Some(inventory), Some(components)) = (
        world.get_component::<PlayerInventory>(entity),
        world.get_resource::<sc_packloader::item::ItemComponentTable>(),
    ) {
        let slot = inventory.selected_slot() as usize;
        if let Some(stack) = inventory.get(slot).filter(|s| !s.is_empty()) {
            if components
                .get::<sc_packloader::item::Sword>(stack.runtime_id)
                .is_some_and(|s| s.0)
            {
                return false;
            }
            if let Some(sc_packloader::item::ItemComponents::Map(map)) =
                components.raw(stack.runtime_id)
            {
                if let Some(value) = map.get("minecraft:can_destroy_in_creative") {
                    let allowed = value
                        .as_bool()
                        .or_else(|| value.get("value").and_then(|v| v.as_bool()))
                        .unwrap_or(true);
                    if !allowed {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Whether the player is in creative (creative placement never spends server inventory).
/// Entities without MinecraftClient count as non-creative (inventory is spent).
pub(crate) fn is_creative(world: &World, entity: &EntityId) -> bool {
    world
        .get_component::<MinecraftClient>(entity)
        .map(|client| client.data.read().gamemode.is_creative())
        .unwrap_or(false)
}

/// Entity runtime id (routes ResyncInventory intents; None without the component).
fn runtime_id_of(world: &World, entity: &EntityId) -> Option<u64> {
    world
        .get_component::<MinecraftEntityId>(entity)
        .map(|id| id.0)
}

/// Push one authoritative-inventory-resync intent to the network layer (rolls back client prediction when placement fails validation).
///
/// When budget runs out, escalate to a bounded deferred resync request (see `net_backpressure`) so the client
/// still receives authoritative inventory state instead of losing the rollback fact.
pub(crate) fn request_inventory_resync(world: &World, outbox: &mut NetworkOutbox, entity: &EntityId) {
    let Some(runtime_id) = runtime_id_of(world, entity) else {
        return;
    };
    let mut pending = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    IntentPublisher::new(outbox)
        .with_world(world)
        .maybe_with_pending_resync(pending.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut())
        .publish(ResyncInventory {
            entity_id: runtime_id,
        });
}

/// Read the block at coordinates (None when unloaded or out of bounds).
pub(crate) fn block_at(
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    target: &BlockPosition,
) -> Option<BlockRuntimeId> {
    block_snapshot(manager, world_id, target).map(|snapshot| snapshot.state)
}

pub(crate) fn block_snapshot(
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    target: &BlockPosition,
) -> Option<BlockExpectation> {
    block_snapshot_layer(manager, world_id, target, 0)
}

pub(super) fn block_snapshot_layer(
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    target: &BlockPosition,
    layer: u8,
) -> Option<BlockExpectation> {
    let minecraft_world = manager.get_world(world_id)?;
    let (min_y, max_y) = minecraft_world.vertical_bounds();
    if target.y < min_y || target.y > max_y {
        return None;
    }
    let key = ChunkKey::new(
        minecraft_world.storage_dimension_id(),
        target.chunk_position(),
    );
    let column = minecraft_world.chunk_provider.cached_chunk(key)?;
    let chunk = column.read();
    let state = if layer == 0 {
        chunk.block_at_layer(0, target.local_x(), target.y, target.local_z())?
    } else {
        chunk
            .block_at_layer(0, target.local_x(), target.y, target.local_z())?;
        chunk
            .block_at_layer(layer as usize, target.local_x(), target.y, target.local_z())
            .unwrap_or_else(|| BlockRuntimeId(sc_world::block_dictionary::air_runtime_id()))
    };
    Some(BlockExpectation {
        state,
        incarnation: column.incarnation(),
        generation: column.generation(),
    })
}

fn correct_predicted_break(world: &World, entity: &EntityId, position: BlockPosition) {
    let Some(world_id) = world.get_component::<MinecraftWorldId>(entity) else {
        return;
    };
    let Some(view) = world.get_component::<sc_world::chunk_view::ChunkView>(entity) else {
        return;
    };
    let dimension = view.read().dimension;
    crate::net::request_column_refresh(
        world,
        &world_id,
        dimension,
        position.chunk_position(),
    );
}

/// Single-block prediction rollback: send the authoritative state at this position only to the predicting player.
///
/// A full-column refresh resends the whole chunk (74KB plus a full redraw, a visible flicker),
/// so it stays reserved for blind spots with no authoritative state. All other rejections come here: the client only predicted
/// cracks (Stop clears progress) or one ghost block, healed by a single rollback packet.
fn revert_single_block(
    world: &World,
    outbox: &mut NetworkOutbox,
    entity: &EntityId,
    position: BlockPosition,
) {
    let (Some(world_id), Some(manager)) = (
        world.get_component::<MinecraftWorldId>(entity),
        world.get_resource::<MinecraftWorldManager>(),
    ) else {
        return;
    };
    let Some(state) = block_at(&manager, &world_id, &position) else {
        correct_predicted_break(world, entity, position);
        return;
    };
    let Some(actor) = runtime_id_of(world, entity) else {
        return;
    };
    let Some(minecraft_world) = manager.get_world(world_id.as_ref()) else {
        return;
    };
    crate::net::IntentPublisher::new(outbox)
        .with_world(world)
        .publish(CorrectBlockPrediction {
            entity_id: actor,
            world_id: world_id.as_ref().clone(),
            dimension: minecraft_world.storage_dimension_id(),
            x: position.x,
            y: position.y,
            z: position.z,
            runtime_id: state.0,
            flags: update_flags::DEFAULT,
            layer: 0,
        });
}

fn cancel_break(world: &World, entity: &EntityId, outbox: &mut NetworkOutbox) {
    if let Some(position) = world
        .get_component::<BreakingState>(entity)
        .and_then(|state| state.position)
    {
        emit_break_progress(
            world,
            outbox,
            entity,
            crate::net::BlockBreakProgressCue::Stop,
            position,
            0,
        );
        // Aborting/switching targets shows at most cracks (Stop clears them); server blocks never move,
        // so no column refresh (whole-column resends visibly flicker).
    }
    world.remove_component::<BreakingState>(entity);
}

/// Finish an old break inside the tolerance (called on ABORT release / START target switch).
///
/// Client prediction always runs 1-3 ticks ahead of the server (network half-trip plus tick
/// quantization, see [`BREAK_EARLY_TOLERANCE_TICKS`]): when the player releases on seeing the block
/// vanish, `advance_block_break` usually still needs 1-3 ticks. Cancelling outright would lose this break
/// forever while the earlier ghost rollback flashes. When remaining time fits the tolerance and target/tool/epoch/
/// distance/mode still hold, land the break directly and return true; otherwise return false with no effects.


fn emit_break_progress(
    world: &World,
    outbox: &mut NetworkOutbox,
    entity: &EntityId,
    cue: crate::net::BlockBreakProgressCue,
    position: BlockPosition,
    data: i32,
) {
    let Some(world_id) = world.get_component::<MinecraftWorldId>(entity) else {
        return;
    };
    // Break progress is presentation state: safely ignored when budget runs out (rebroadcast next tick).
    IntentPublisher::new(outbox).publish(BlockBreakProgress {
        world_id: world_id.as_ref().clone(),
        cue,
        data,
        x: position.x as f32,
        y: position.y as f32,
        z: position.z as f32,
    });
}


fn same_mining_target(
    state: &BreakingState,
    position: BlockPosition,
    world_id: &MinecraftWorldId,
    epoch: Option<u64>,
    target: BlockExpectation,
    hand: &sc_block::mining_drops::HandSnapshot,
) -> bool {
    state.position == Some(position)
        && state.world_id.as_ref() == Some(world_id)
        && state.context_epoch == epoch
        && state.target == Some(target.state)
        && state.incarnation == target.incarnation
        && &state.hand == hand
}


// Hotbar systems.

/// Hotbar slot switch: update PlayerInventory.selected_slot.
///
/// Sent after the network layer decodes `MobEquipment` (0x1f) as [`HeldSlotChanged`];
/// this system only updates server state; the network outbox translation layer broadcasts.
pub fn handle_held_slot_changed(world: World, mut reader: EventReader<HeldSlotChanged>) {
    for event in reader.read() {
        let slot = event.slot;
        if slot > 8 {
            warn!("[interaction] HeldSlotChanged 槽位越界: {}", slot);
            continue;
        }
        if let Some(inventory) = world.get_component::<PlayerInventory>(&event.entity) {
            if inventory.set_selected_slot(slot) {
                info!("[interaction] 热栏切换: slot={}", slot);
                // 切槽即中断手上的持续使用（进食等）：不结算、不扣物品。
                crate::item::cancel_item_use(&world, &event.entity);
            }
        }
    }
}

pub fn handle_open_inventory(world: World, mut reader: EventReader<OpenInventoryRequest>) {
    for request in reader.read() {
        let Some(runtime_id) = runtime_id_of(&world, &request.entity) else {
            continue;
        };
        if runtime_id != request.target_entity_id {
            warn!(
                "[interaction] OpenInventoryRequest target mismatch: player={} target={}",
                runtime_id, request.target_entity_id
            );
            continue;
        }
        if world
            .get_component::<PlayerInventory>(&request.entity)
            .is_none()
        {
            warn!(
                "[interaction] player has no PlayerInventory: entity={:?}",
                request.entity
            );
            continue;
        }
        // One window per client, other half: no workstation window while the inventory window is open.
        // Component presence means "window open", so clear old window state before registering the new one.
        if let Some(previous) = world.get_component::<ContainerOpen>(&request.entity).map(|open| (*open).clone()) {
            debug!(
                "[interaction] 打开背包前先关掉旧容器窗口 window={} type={}",
                previous.window_id,
                previous.kind_name()
            );
            crate::inventory::craft_inventory::return_items(&world, request.entity);
            world.remove_component::<ContainerOpen>(&request.entity);
        }
        world.add_component(&request.entity, ContainerOpen::player_inventory());
        outbox_for_open_inventory(&world, runtime_id);
    }
}

/// Close the container window a player currently has open.
///
/// [`ContainerOpen`] is the single source of truth: a present component gets removed, and
/// an absent one means the server never opened a window, so the client close is dropped. Nothing
/// `window_id` / `container_type` ——
///
/// - `window_id` allocates incrementally per player (1..99); whatever the
/// client echoes never changes our recorded id (replies use the recorded `open.window_id`);
/// - `container_type` may echo `NONE` (-9, as vanilla does closing workstations),
///   and matching on it would drop closes on id mismatch, leaving `ContainerOpen`
///   on the entity forever so the player can never open containers again.
pub fn handle_close_inventory(world: World, mut reader: EventReader<CloseInventoryRequest>) {
    for request in reader.read() {
        close_open_container(&world, &request);
    }
}

/// Close the container window this player has open (when one is open).
///
/// One close handled per function call, so tests can pin the "presence closes, client bytes never parse" invariant directly.
fn close_open_container(world: &World, request: &CloseInventoryRequest) {
    close_open_container_inner(world, request, None);
}

fn close_open_container_inner(
    world: &World,
    request: &CloseInventoryRequest,
    mut external_outbox: Option<&mut NetworkOutbox>,
) {
    let Some(open) = world.get_component::<ContainerOpen>(&request.entity).map(|open| (*open).clone()) else {
        debug!(
            "[interaction] 丢弃无对应窗口的 ContainerClose: window_id={} container_type={}",
            request.window_id, request.container_type
        );
        return;
    };
    crate::inventory::craft_inventory::return_items(world, request.entity);
    // Component presence means "window open"; removing it closes the window. This cannot fail,
    // so no path leaves a stuck marker behind.
    world.remove_component::<ContainerOpen>(&request.entity);
    if let Some(outbox) = external_outbox.as_deref_mut() {
        request_inventory_resync(world, outbox, &request.entity);
    } else if let Some(mut outbox) = world.get_resource_mut::<NetworkOutbox>() {
        request_inventory_resync(world, &mut outbox, &request.entity);
    }
    if request.window_id != open.window_id {
        debug!(
            "[interaction] ContainerClose window_id={} 与服务端窗口 {} 不一致，按服务端窗口关闭",
            request.window_id, open.window_id
        );
    }
    let Some(runtime_id) = runtime_id_of(world, &request.entity) else {
        return;
    };
    if request.was_server_initiated {
        return;
    }
    let mut owned_outbox_guard = if external_outbox.is_none() {
        world.get_resource_mut::<NetworkOutbox>()
    } else {
        None
    };
    let outbox: &mut NetworkOutbox = match external_outbox {
        Some(ob) => ob,
        None => match owned_outbox_guard.as_deref_mut() {
            Some(ob) => ob,
            None => return,
        },
    };
    // Reply type uses the server-registered real type, never reflected client bytes:
    // vanilla closes workstations with NONE (-9), and reflecting it
    // would corrupt client window tracking so later windows close instantly.
    // Resolved from the workstation decl at the bound block; missing decls
    // fall back to 0 (the client already closed locally, the byte only
    // feeds tracking cleanup). The inventory window keeps -1.
    let container_type = if open.is_player_inventory() {
        -1
    } else if let Some((world_id, pos, _)) = open.chest_info() {
        crate::inventory::crafting::container_type_at(&world, &world_id, pos).unwrap_or(0)
    } else {
        open.workstation()
            .and_then(|(_, world_id, pos)| {
                crate::inventory::crafting::container_type_at(&world, &world_id, pos)
            })
            .unwrap_or(0)
    };
    if let Some((world_id, (x, y, z), paired)) = open.chest_info() {
        let remaining_viewers = crate::inventory::chest_viewer_count(
            world,
            &world_id,
            (x, y, z),
            paired,
            Some(request.entity),
        );
        if remaining_viewers == 0 {
            let (sound_x, sound_y, sound_z) = if let Some((px, _, pz)) = paired {
                (
                    (x as f32 + px as f32) / 2.0 + 0.5,
                    y as f32 + 0.5,
                    (z as f32 + pz as f32) / 2.0 + 0.5,
                )
            } else {
                (x as f32 + 0.5, y as f32 + 0.5, z as f32 + 0.5)
            };
            IntentPublisher::new(outbox).publish(crate::net::PlaySound {
                cue: crate::net::SoundCue::ChestClose,
                world_id: world_id.clone(),
                data: -1,
                x: sound_x,
                y: sound_y,
                z: sound_z,
            });
            IntentPublisher::new(outbox).publish(crate::net::PlayBlockAnimation {
                world_id: world_id.clone(),
                cue: crate::net::BlockAnimationCue::ChestLid,
                data: 0,
                x,
                y,
                z,
            });
            if let Some((px, py, pz)) = paired {
                IntentPublisher::new(outbox).publish(crate::net::PlayBlockAnimation {
                    world_id: world_id.clone(),
                    cue: crate::net::BlockAnimationCue::ChestLid,
                    data: 0,
                    x: px,
                    y: py,
                    z: pz,
                });
            }
        }
    }
    IntentPublisher::new(outbox).publish(ClosePlayerInventory {
        entity_id: runtime_id,
        window_id: open.window_id,
        container_type,
    });
}

/// 跨维度/传送或死亡前强制关闭玩家当前打开的容器（归还合成栏物品、移除 `ContainerOpen` 并通知客户端关闭窗口）。
///
/// Server-initiated container close for Stage 2 (`SourceFenced`): returns transient
/// craft items, removes `ContainerOpen`, releases chest viewer count, and queues `ClosePlayerInventory`.
pub fn force_close_open_container(world: &World, entity: EntityId) {
    let Some(open) = world
        .get_component::<ContainerOpen>(&entity)
        .map(|open| (*open).clone())
    else {
        return;
    };
    close_open_container_inner(
        world,
        &CloseInventoryRequest {
            entity,
            window_id: open.window_id,
            container_type: if open.is_player_inventory() { -1 } else { 0 },
            was_server_initiated: false,
        },
        None,
    );
}

/// 与 [`force_close_open_container`] 相同，但复用调用方已持有的 `NetworkOutbox` 可变引用以避免同一系统内重入锁。
pub(crate) fn force_close_open_container_with_outbox(
    world: &World,
    entity: EntityId,
    outbox: &mut NetworkOutbox,
) {
    let Some(open) = world
        .get_component::<ContainerOpen>(&entity)
        .map(|open| (*open).clone())
    else {
        return;
    };
    close_open_container_inner(
        world,
        &CloseInventoryRequest {
            entity,
            window_id: open.window_id,
            container_type: if open.is_player_inventory() { -1 } else { 0 },
            was_server_initiated: false,
        },
        Some(outbox),
    );
}

fn outbox_for_open_inventory(world: &World, runtime_id: u64) {
    let Some(mut outbox) = world.get_resource_mut::<NetworkOutbox>() else {
        return;
    };
    IntentPublisher::new(&mut outbox).publish(
        OpenPlayerInventory { entity_id: runtime_id });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetworkIntent;
    use sc_ecs::system::{IntoSystem, System};

    #[test]
    fn monotonic_deadline_is_independent_of_update_frequency() {
        let start = Instant::now();
        let state = BreakingState {
            started_at: Some(start),
            required_ticks: 150,
            ..Default::default()
        };
        assert!(!state.complete_at(start + Duration::from_millis(7499)));
        assert!(state.complete_at(start + Duration::from_millis(7500)));
        assert_eq!(state.elapsed_at(start + Duration::from_millis(7518)), 150);
        for _ in 0..1000 {
            assert!(!state.complete_at(start));
        }
    }

    #[test]
    fn slow_tick_completes_without_waiting_for_150_system_calls() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        let state = world.get_component::<BreakingState>(&entity).unwrap();
        world.add_component(
            &entity,
            BreakingState {
                required_ticks: 150,
                elapsed_ticks: 139,
                started_at: Some(Instant::now() - Duration::from_millis(7518)),
                ..state.as_ref().clone()
            },
        );
        advance_block_break.into_system().run(&world);
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
        assert!(world.get_component::<BreakingState>(&entity).is_none());
    }

    #[test]
    fn vanilla_mining_does_not_emit_per_tick_update_break() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        for _ in 0..5 {
            advance(&world);
        }
        let intents = world.get_resource_mut::<NetworkOutbox>().unwrap().drain();
        assert_eq!(
            intents
                .iter()
                .filter(|intent| matches!(
                    intent,
                    NetworkIntent::BlockBreakProgress(p)
                        if p.cue == crate::net::BlockBreakProgressCue::Start
                ))
                .count(),
            1
        );
        assert!(!intents.iter().any(|intent| matches!(
            intent,
            NetworkIntent::BlockBreakProgress(p)
                if p.cue == crate::net::BlockBreakProgressCue::Update
        )));
    }

    fn mining_world() -> (
        World,
        EntityId,
        std::sync::Arc<sc_world::storage::ChunkColumn>,
    ) {
        use sc_world::chunk::ChunkPosition;
        use sc_world::storage::{EmptyWorldStorage, WorldChunkProvider};
        let world = World::new();
        let provider = WorldChunkProvider::new(std::sync::Arc::new(EmptyWorldStorage));
        let column = provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
            .unwrap();
        {
            let mut chunk = column.write();
            for x in 0..3 {
                chunk.set_block_at(0, x, 64, 0, BlockRuntimeId(32000));
            }
        }
        let mut manager = MinecraftWorldManager::new();
        let id = manager.push_world(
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
        let view = sc_world::chunk_view::ChunkView::new(id.clone(), 0, 2, ChunkPosition::new(0, 0));
        view.write()
            .desired_chunks
            .insert(ChunkKey::new(0, ChunkPosition::new(0, 0)));
        let entity = world.spawn((
            id,
            view,
            MiningInbox::default(),
            PlayerInventory::new(36),
            sc_entity::MinecraftEntityId(7),
        ));
        world.insert_resource(manager);
        world.insert_resource(BlockChangeQueue::default());
        world.insert_resource(sc_block::write::BlockChangedQueue::default());
        world.insert_resource(sc_block::write::PendingBlockChangeLoads::default());
        world.insert_resource(NetworkOutbox::default());
        world.insert_resource(ItemRegistry::new());
        (world, entity, column)
    }

    fn enqueue(world: &World, entity: EntityId, action: MiningAction) {
        let id = world.get_component::<MinecraftWorldId>(&entity).unwrap();
        assert!(world
            .get_component::<MiningInbox>(&entity)
            .unwrap()
            .try_push(OrderedMiningAction {
                world_id: id.as_ref().clone(),
                context_epoch: mining_context_epoch(world, &entity),
                action,
            }));
    }

    fn drain(world: &World) {
        drain_mining_actions.into_system().run(world);
    }
    fn advance(world: &World) {
        for entity in world.entities_with_component::<BreakingState>() {
            let state = world.get_component::<BreakingState>(&entity).unwrap();
            let mut next = state.as_ref().clone();
            next.started_at = next
                .started_at
                .map(|start| start - Duration::from_millis(50));
            world.add_component(&entity, next);
        }
        advance_block_break.into_system().run(world);
    }
    fn apply(world: &World) {
        sc_block::write::apply_block_changes
            .into_system()
            .run(world);
    }

    #[test]
    fn changing_face_preserves_progress_without_extra_crack_packets() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 2 });
        drain(&world);
        for _ in 0..17 {
            advance(&world);
        }
        let count = world.get_resource::<NetworkOutbox>().unwrap().pending();
        enqueue(&world, entity, MiningAction::Start { position, face: 5 });
        drain(&world);
        let state = world.get_component::<BreakingState>(&entity).unwrap();
        assert_eq!(state.elapsed_ticks, 17);
        assert_eq!(state.face, 5);
        assert_eq!(
            world.get_resource::<NetworkOutbox>().unwrap().pending(),
            count
        );
        for _ in 0..3 {
            advance(&world);
        }
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
    }

    #[test]
    fn ordered_completion_then_new_start_keeps_both_operations() {
        let (world, entity, column) = mining_world();
        let a = BlockPosition::new(0, 64, 0);
        let b = BlockPosition::new(1, 64, 0);
        enqueue(
            &world,
            entity,
            MiningAction::Start {
                position: a,
                face: 1,
            },
        );
        drain(&world);
        let state = world.get_component::<BreakingState>(&entity).unwrap();
        world.add_component(
            &entity,
            BreakingState {
                elapsed_ticks: state.required_ticks,
                started_at: Some(
                    Instant::now() - Duration::from_millis(state.required_ticks as u64 * 50),
                ),
                ..state.as_ref().clone()
            },
        );
        enqueue(
            &world,
            entity,
            MiningAction::Break {
                position: a,
                face: 1,
                require_breaking_state: true,
            },
        );
        enqueue(
            &world,
            entity,
            MiningAction::Start {
                position: b,
                face: 1,
            },
        );
        drain(&world);
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .position,
            Some(b)
        );
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
        apply(&world);
        assert_eq!(
            column.read().block_at(0, 64, 0),
            Some(BlockRuntimeId(sc_world::block_dictionary::air_runtime_id()))
        );
        assert_eq!(
            column.read().block_at(1, 64, 0),
            Some(BlockRuntimeId(32000))
        );
    }

    #[test]
    fn final_timer_tick_completes_before_next_input_phase_changes_target() {
        let (world, entity, column) = mining_world();
        let a = BlockPosition::new(0, 64, 0);
        let b = BlockPosition::new(1, 64, 0);
        enqueue(
            &world,
            entity,
            MiningAction::Start {
                position: a,
                face: 1,
            },
        );
        drain(&world);
        for _ in 0..19 {
            advance(&world);
        }
        enqueue(
            &world,
            entity,
            MiningAction::Break {
                position: a,
                face: 1,
                require_breaking_state: true,
            },
        );
        enqueue(
            &world,
            entity,
            MiningAction::Start {
                position: b,
                face: 1,
            },
        );
        // Match the existing schedule: Update timer, SCEventUpdate input, PostUpdate write.
        advance(&world);
        drain(&world);
        apply(&world);
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .position,
            Some(b)
        );
        assert_eq!(
            column.read().block_at(0, 64, 0),
            Some(BlockRuntimeId(sc_world::block_dictionary::air_runtime_id()))
        );
        assert_eq!(
            world
                .get_resource::<sc_block::write::BlockChangedQueue>()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn stale_abort_does_not_cancel_a_new_target() {
        let (world, entity, _) = mining_world();
        let a = BlockPosition::new(0, 64, 0);
        let b = BlockPosition::new(1, 64, 0);
        enqueue(
            &world,
            entity,
            MiningAction::Start {
                position: a,
                face: 1,
            },
        );
        enqueue(&world, entity, MiningAction::Abort { position: a });
        enqueue(
            &world,
            entity,
            MiningAction::Start {
                position: b,
                face: 1,
            },
        );
        enqueue(&world, entity, MiningAction::Abort { position: a });
        drain(&world);
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .position,
            Some(b)
        );
    }

    #[test]
    fn start_and_predict_in_one_batch_keep_authoritative_timing_and_resync() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        enqueue(
            &world,
            entity,
            MiningAction::Break {
                position,
                face: 1,
                require_breaking_state: true,
            },
        );
        drain(&world);
        assert!(world.get_resource::<BlockChangeQueue>().unwrap().is_empty());
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .elapsed_ticks,
            0
        );
        // Early submit: the server keeps timing; ghost air rolls back single-block, never a column refresh.
        // (Whole-column resends visibly flicker on clients).
        assert!(world
            .get_component::<sc_world::chunk_view::ChunkView>(&entity)
            .unwrap()
            .read()
            .refresh_required
            .is_empty());
        let intents = world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain();
        assert!(intents.iter().any(|intent| matches!(
            intent,
            NetworkIntent::CorrectBlockPrediction(p)
                if p.x == 0 && p.y == 64 && p.z == 0 && p.runtime_id == 32000
        )));
        for _ in 0..20 {
            advance(&world);
        }
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
    }

    /// Measured live (2026-10-07): clients always finish prediction 1-3 ticks early;
    /// (`need 60 ticks, have 58 ticks`). In-tolerance early submits must land directly, 
    /// never rolling back, or every break would flash the old block once.
    #[test]
    fn predict_within_tolerance_completes_without_revert() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        // Fallback duration 20 ticks: mined 17 (3 left, within tolerance 5).
        backdate_breaking(&world, entity, 17 * 50);
        enqueue(
            &world,
            entity,
            MiningAction::Break {
                position,
                face: 1,
                require_breaking_state: true,
            },
        );
        drain(&world);
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
        assert!(world.get_component::<BreakingState>(&entity).is_none());
        let intents = world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain();
        assert!(
            !intents.iter().any(|intent| matches!(
                intent,
                NetworkIntent::CorrectBlockPrediction(_)
            )),
            "in-tolerance completions must not roll back (rollback flashes)"
        );
    }

    /// Out-of-tolerance early submits are still cheating-level: roll back and keep timing (no leniency on instabreak).
    #[test]
    fn predict_beyond_tolerance_still_reverts_and_keeps_mining() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        // Mined 10 ticks (10 left, over tolerance 5): genuinely early.
        backdate_breaking(&world, entity, 10 * 50);
        enqueue(
            &world,
            entity,
            MiningAction::Break {
                position,
                face: 1,
                require_breaking_state: true,
            },
        );
        drain(&world);
        assert!(world.get_resource::<BlockChangeQueue>().unwrap().is_empty());
        assert!(world.get_component::<BreakingState>(&entity).is_some());
        let intents = world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain();
        assert!(intents.iter().any(|intent| matches!(
            intent,
            NetworkIntent::CorrectBlockPrediction(_)
        )));
    }

    /// Letting go on seeing the block vanish (prediction sent, ABORT right after) is a normal finish:
    /// in-tolerance releases land directly, losing no break.
    #[test]
    fn abort_within_tolerance_finishes_the_break() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        backdate_breaking(&world, entity, 18 * 50);
        enqueue(&world, entity, MiningAction::Abort { position });
        drain(&world);
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
        assert!(world.get_component::<BreakingState>(&entity).is_none());
    }

    /// 创造模式 `START_BREAK` 必须立即入队破坏，不挂载 `BreakingState`、不发
    /// `BlockBreakProgress` 进度条，且同批紧随的 `PREDICT_DESTROY_BLOCK` 不会误回滚。
    #[test]
    fn creative_start_break_lands_immediately_without_progress_bar() {
        use sc_utils::game::gamemode::Gamemode;

        let (world, entity, _) = mining_world();
        let mut data = sc_utils::world::client_data::MinecraftClientData::default();
        data.gamemode = Gamemode::Creative;
        world.add_component(
            &entity,
            sc_utils::game::client::MinecraftClient::new(entity, world.clone(), data),
        );

        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        enqueue(
            &world,
            entity,
            MiningAction::Break {
                position,
                face: 1,
                require_breaking_state: true,
            },
        );
        drain(&world);

        assert_eq!(
            world.get_resource::<BlockChangeQueue>().unwrap().len(),
            1,
            "creative START_BREAK + PREDICT_DESTROY_BLOCK in one batch must enqueue exactly one break"
        );
        assert!(
            world.get_component::<BreakingState>(&entity).is_none(),
            "creative break must not attach BreakingState"
        );
        let intents = world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain();
        assert!(
            !intents
                .iter()
                .any(|intent| matches!(intent, NetworkIntent::BlockBreakProgress(_))),
            "creative break must not emit BLOCK_START_BREAK progress bar: {intents:?}"
        );
        assert!(
            !intents
                .iter()
                .any(|intent| matches!(intent, NetworkIntent::CorrectBlockPrediction(_))),
            "creative PREDICT_DESTROY_BLOCK after START_BREAK must not roll back: {intents:?}"
        );
    }

    /// 创造模式交互距离为 13 格（生存为 7 格），且手持声明 `sc:sword` 的物品不能破坏方块；
    /// 命名后缀 `_sword`（无 `sc:sword`）与 `trident` 不再走硬编码屏蔽。
    #[test]
    fn creative_reach_allows_13_blocks_and_sword_cannot_break() {
        use sc_item::{ItemDefinition, ItemStack};
        use sc_packloader::item::{ItemComponentTable, ItemComponents};
        use sc_utils::game::gamemode::Gamemode;
        use serde_json::json;

        let (world, entity, _) = mining_world();
        world.add_component(
            &entity,
            Transform::new(
                sc_entity::motion::Position::new(0.0, 64.0, 0.0),
                sc_entity::motion::Rotation::default(),
            ),
        );
        // 玩家在 (0, 64, 0)；10 格远的方块：生存不可达（>7），创造可达（<=13）；14 格远创造也不可达。
        let far_10 = BlockPosition::new(10, 64, 0);
        let far_14 = BlockPosition::new(14, 64, 0);
        assert!(!in_reach(&world, &entity, &far_10), "survival cannot reach 10 blocks");

        let mut data = sc_utils::world::client_data::MinecraftClientData::default();
        data.gamemode = Gamemode::Creative;
        world.add_component(
            &entity,
            sc_utils::game::client::MinecraftClient::new(entity, world.clone(), data),
        );
        assert!(in_reach(&world, &entity, &far_10), "creative must reach 10 blocks (<=13)");
        assert!(!in_reach(&world, &entity, &far_14), "creative must reject 14 blocks (>13)");

        let registry = world.get_resource::<ItemRegistry>().expect("registry");
        registry.upsert(ItemDefinition::new(316, "custom:obsidian_blade"));
        registry.upsert(ItemDefinition::new(317, "custom:foam_sword"));
        registry.upsert(ItemDefinition::new(318, "minecraft:trident"));

        let mut components = ItemComponentTable::new();
        components.insert(
            316,
            serde_json::from_value::<ItemComponents>(json!({ "sc:sword": true })).unwrap(),
        );
        world.insert_resource(components);

        let inv = world
            .get_component::<PlayerInventory>(&entity)
            .expect("inventory");
        inv.set(0, ItemStack::new(316, 1));
        inv.set(1, ItemStack::new(317, 1));
        inv.set(2, ItemStack::new(318, 1));
        inv.set_selected_slot(0);

        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        assert!(
            world.get_resource::<BlockChangeQueue>().unwrap().is_empty(),
            "creative sc:sword START_BREAK must not break blocks"
        );
        assert!(world.get_component::<BreakingState>(&entity).is_none());
        let intents = world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain();
        assert!(!intents
            .iter()
            .any(|intent| matches!(intent, NetworkIntent::BlockBreakProgress(_))));

        // Without sc:sword, neither `custom:foam_sword` nor `minecraft:trident` is blocked by name.
        inv.set_selected_slot(1);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        assert_eq!(world.get_resource_mut::<BlockChangeQueue>().unwrap().drain().len(), 1);

        inv.set_selected_slot(2);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        assert_eq!(world.get_resource_mut::<BlockChangeQueue>().unwrap().drain().len(), 1);
    }

    /// Releasing far too early still cancels: nothing breaks.
    #[test]
    fn abort_beyond_tolerance_still_cancels() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        backdate_breaking(&world, entity, 5 * 50);
        enqueue(&world, entity, MiningAction::Abort { position });
        drain(&world);
        assert!(world.get_resource::<BlockChangeQueue>().unwrap().is_empty());
        assert!(world.get_component::<BreakingState>(&entity).is_none());
    }

    /// Chain-mining while holding: when the new START covers the old target inside the tolerance, land the old break first,
    /// then open the new target: the old block is never lost and fresh cracks appear.
    #[test]
    fn target_switch_within_tolerance_lands_old_and_starts_new() {
        let (world, entity, _) = mining_world();
        let a = BlockPosition::new(0, 64, 0);
        let b = BlockPosition::new(1, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position: a, face: 1 });
        drain(&world);
        backdate_breaking(&world, entity, 17 * 50);
        enqueue(&world, entity, MiningAction::Start { position: b, face: 1 });
        drain(&world);
        assert_eq!(world.get_resource::<BlockChangeQueue>().unwrap().len(), 1);
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .position,
            Some(b)
        );
        // The new target gets START crack broadcasts (cracks never break).
        let intents = world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain();
        assert!(intents.iter().any(|intent| matches!(
            intent,
            NetworkIntent::BlockBreakProgress(p)
                if p.cue == crate::net::BlockBreakProgressCue::Start
        )));
    }

    /// Move `BreakingState.started_at` back by milliseconds (simulating mined time).
    fn backdate_breaking(world: &World, entity: EntityId, millis: u64) {
        let state = world.get_component::<BreakingState>(&entity).unwrap();
        world.add_component(
            &entity,
            BreakingState {
                started_at: Some(
                    Instant::now() - Duration::from_millis(millis),
                ),
                ..state.as_ref().clone()
            },
        );
    }

    #[test]
    fn tool_switch_cancels_old_progress_but_duplicate_equipment_does_not() {
        let (world, entity, _) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        advance(&world);
        enqueue(&world, entity, MiningAction::HeldSlot { slot: 0 });
        drain(&world);
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .elapsed_ticks,
            1
        );
        enqueue(&world, entity, MiningAction::HeldSlot { slot: 1 });
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        assert_eq!(
            world
                .get_component::<BreakingState>(&entity)
                .unwrap()
                .elapsed_ticks,
            0
        );
    }

    #[test]
    fn replaced_target_and_retired_context_cannot_finish_old_mining() {
        let (world, entity, column) = mining_world();
        let position = BlockPosition::new(0, 64, 0);
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        drain(&world);
        column
            .write()
            .set_block_at(0, 0, 64, 0, BlockRuntimeId(32001));
        advance(&world);
        assert!(world.get_component::<BreakingState>(&entity).is_none());
        enqueue(&world, entity, MiningAction::Start { position, face: 1 });
        world
            .get_component::<sc_world::chunk_view::ChunkView>(&entity)
            .unwrap()
            .write()
            .epoch += 1;
        drain(&world);
        assert!(world.get_component::<BreakingState>(&entity).is_none());
        assert!(world.get_resource::<BlockChangeQueue>().unwrap().is_empty());
    }

    #[test]
    fn mining_inbox_rejects_overflow_without_evicting_accepted_actions() {
        let inbox = MiningInbox::default();
        let world_id = MinecraftWorldId::random();
        for x in 0..MiningInbox::MAX_ACTIONS {
            assert!(inbox.try_push(OrderedMiningAction {
                world_id: world_id.clone(),
                context_epoch: None,
                action: MiningAction::Start {
                    position: BlockPosition::new(x as i32, 64, 0),
                    face: 1
                }
            }));
        }
        assert!(!inbox.try_push(OrderedMiningAction {
            world_id,
            context_epoch: None,
            action: MiningAction::Abort {
                position: BlockPosition::new(0, 64, 0)
            }
        }));
        let actions = inbox.take();
        assert_eq!(actions.len(), MiningInbox::MAX_ACTIONS);
        assert!(
            matches!(actions.front().unwrap().action, MiningAction::Start { position, .. } if position.x == 0)
        );
    }

    /// [`ContainerOpen`] is the container window's single source of truth, so closing never parses
    /// `window_id` / `container_type`: even a client `NONE` (-9) echo still closes.
    ///
    /// Regression guard: this used to match `window_id == server id || window_id == 1 &&
    /// type in {1,29}`; past window id 2 nothing matched anymore and `ContainerOpen`
    /// stayed on the entity forever so the player could never open containers.
    #[test]
    fn close_inventory_clears_the_component_regardless_of_client_window_bytes() {
        fn workstation_entity(world: &World) -> EntityId {
            world.spawn(ContainerOpen::at_workstation(
                7,
                sc_recipe::StationKind::CraftingTable,
                sc_world::manager::MinecraftWorldId::random(),
                (1, 2, 3),
            ))
        }

        // Client echoes window_id=7 but container_type=NONE (-9): vanilla workstation close
        // behavior. Still closes.
        let world = World::new();
        let entity = workstation_entity(&world);
        assert!(world.get_component::<ContainerOpen>(&entity).is_some());
        close_open_container(
            &world,
            &CloseInventoryRequest {
                entity,
                window_id: 7,
                container_type: -9,
                was_server_initiated: false,
            },
        );
        assert!(world.get_component::<ContainerOpen>(&entity).is_none());

        // Fully mismatched window ids (client 3, server 7) still close.
        let entity = workstation_entity(&world);
        close_open_container(
            &world,
            &CloseInventoryRequest {
                entity,
                window_id: 3,
                container_type: 0,
                was_server_initiated: false,
            },
        );
        assert!(world.get_component::<ContainerOpen>(&entity).is_none());

        // Server never opened a window: drop it, state unchanged (nothing created or cleared).
        let entity = workstation_entity(&world);
        let stranger = world.spawn(sc_utils::components::DisplayName("stranger".to_string()));
        close_open_container(
            &world,
            &CloseInventoryRequest {
                entity: stranger,
                window_id: 1,
                container_type: 1,
                was_server_initiated: false,
            },
        );
        assert!(world.get_component::<ContainerOpen>(&entity).is_some());
    }

    /// Close replies must carry the decl container type (workstation=1), never reflected
    /// client NONE (-9): close replies take the bound block's workstation decl, and the comment
    /// "Client always wants a response. If not sent, inventores won't open
    /// anymore." A wrong reply type corrupts client window tracking, so later windows close instantly.
    #[test]
    fn close_inventory_echoes_server_window_type_not_client_none() {
        use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
        use sc_packloader::block::{
            fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
        };
        use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
        use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};

        let air = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:air", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [0]
            }
        }"#;
        let table = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:crafting_table", "states": {}},
                "components": {
                    "sc:crafting_table": {
                        "grid": 3
                    }
                },
                "sc:protocol_runtime_ids": [50]
            }
        }"#;
        let raws: Vec<(&str, &str)> = vec![
            ("blocks/minecraft/air.json", air),
            (
                "blocks/minecraft/crafting_table.json",
                table,
            ),
        ];
        let budgets = BlockBundleBudgets::default();
        let mut refs: Vec<(&str, &[u8])> = raws.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
        refs.sort_by(|a, b| a.0.cmp(b.0));
        let files = refs
            .iter()
            .map(|(p, b)| parse_block_file("test", p, b).expect("夹具应合法"))
            .collect();
        let bundle = BlockJsonBundle {
            schema_version: 1,
            network_id_mode: "hashed".to_string(),
            fingerprint: fingerprint_bundle(&refs, "hashed"),
            files,
            loot_tables: Default::default(),
        };
        let snapshot = compile_bundle(&bundle, "test", &budgets, &|_| None, &|_| true)
            .expect("应编译")
            .0;
        let registry = BlockStateRegistry::from_block_snapshot(&snapshot);
        let table_runtime = registry
            .runtime_id(
                registry
                    .state_of("minecraft:crafting_table", &[])
                    .expect("工作台应在 bundle 中"),
            )
            .expect("runtime id");

        let world = World::new();
        world.insert_resource(NetworkOutbox::default());
        // One-chunk world with a real workbench at the bound position.
        let provider = WorldChunkProvider::new(std::sync::Arc::new(EmptyWorldStorage));
        let column = provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
            .unwrap();
        column
            .write()
            .set_block_at(0, 1, 2, 3, BlockRuntimeId(table_runtime.0));
        let mut manager = sc_world::manager::MinecraftWorldManager::new();
        let world_id = manager.push_world(
            sc_utils::world::r#type::WorldType::Overworld,
            sc_world::world::MinecraftWorld::new(
                sc_world::manager::MinecraftWorldId::random(),
                "test".into(),
                std::path::PathBuf::new(),
                sc_utils::world::data::MinecraftWorldData {
                    world_type: Some(sc_utils::world::r#type::WorldType::Overworld),
                    ..Default::default()
                },
                provider,
            ),
        );
        world.insert_resource(manager);
        world.insert_resource(registry);
        let published = BlockJsonRegistry::new();
        published.publish(std::sync::Arc::new(snapshot));
        world.insert_resource(published);
        let entity = world.spawn((
            ContainerOpen::at_workstation(
                7,
                sc_recipe::StationKind::CraftingTable,
                world_id,
                (1, 2, 3),
            ),
            MinecraftEntityId(42),
        ));
        close_open_container(
            &world,
            &CloseInventoryRequest {
                entity,
                window_id: 7,
                container_type: -9,
                was_server_initiated: false,
            },
        );
        let outbox = world
            .get_resource_mut::<NetworkOutbox>()
            .expect("outbox resource");
        let mut outbox = outbox;
        let intents = outbox.drain();
        let close = intents.iter().find_map(|intent| match intent {
            NetworkIntent::ClosePlayerInventory(payload) => {
                Some((payload.window_id, payload.container_type))
            }
            _ => None,
        });
        assert_eq!(close, Some((7, 1)), "回显窗口号 7、真实类型 WORKBENCH(1)");
    }

    /// Break progress is a **per-tick increment** (accumulated by clients); the step formula matches `65535 / breakTick`.
    #[test]
    fn break_progress_step_matches_formula() {
        assert_eq!(break_progress_step(20), 65_535 / 20); // legacy constant (fallback duration)
        assert_eq!(break_progress_step(30), 65_535 / 30); // stone 1.5s
        assert_eq!(break_progress_step(60), 65_535 / 60); // coal_ore 3s
        assert_eq!(break_progress_step(2000), 65_535 / 2000); // water 100s
        assert_eq!(break_progress_step(1), 65_535);
        // At least 1: even very long breaks must visibly advance (never a 0 step).
        assert_eq!(break_progress_step(1_000_000), 1);
        // Illegal inputs never degrade to 0 and never divide by zero.
        assert_eq!(break_progress_step(0), 65_535);
        assert_eq!(break_progress_step(-5), 65_535);
        assert_eq!(break_progress_step(i32::MAX), 1);
    }

    /// Client accumulation invariant: `required` increments must land near 65535 (never early-full, never overflowing).
    #[test]
    fn accumulated_progress_reaches_full_at_required_ticks() {
        for required in [1, 2, 12, 20, 30, 60, 700, 2000, 65_535] {
            let step = break_progress_step(required);
            let accumulated = step as i64 * required as i64;
            assert!(
                accumulated <= 65_535,
                "{required} tick 累加溢出：{accumulated}"
            );
            assert!(
                accumulated > 65_535 - required as i64,
                "{required} tick 累加不足（裂纹到不了最后阶段）：{accumulated}"
            );
        }
    }

    /// Mining durations come from block JSON seconds: rounded up to ticks, at least 1 tick.
    #[test]
    fn mining_profile_converts_declared_seconds_to_ticks() {
        // stone: minecraft:destructible_by_mining 1.5s → 30 tick.
        let stone = MiningProfile::from_seconds(1.5);
        assert_eq!(stone.required_ticks, 30);
        assert!(stone.declared);
        assert!(!stone.unbreakable);
        // Sub-tick durations still take 1 tick (0 seconds goes to 1 tick, never an instant break).
        assert_eq!(MiningProfile::from_seconds(0.0).required_ticks, 1);
        assert_eq!(MiningProfile::from_seconds(0.01).required_ticks, 1);
        // Non-finite/negative values are not guesses: fall back to the explicit constant and mark undeclared.
        for bad in [f32::NAN, f32::INFINITY, -1.0] {
            let profile = MiningProfile::from_seconds(bad);
            assert_eq!(profile.required_ticks, FALLBACK_BREAK_TIME_TICKS);
            assert!(!profile.declared);
        }
        // sc:unbreakable goes to unbreakable.
        let bedrock = MiningProfile::unbreakable();
        assert!(bedrock.unbreakable);
        assert!(bedrock.declared);
        // Undeclared goes to the explicit fallback (countable, never silent).
        assert_eq!(MiningProfile::fallback().required_ticks, 20);
        assert!(!MiningProfile::fallback().declared);
    }

    /// End to end: break durations really come from `.json` dense columns (not hardcoded tables).
    #[test]
    fn mining_profile_reads_json_snapshot_columns() {
        use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
        use sc_packloader::block::{
            fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
        };

        let air = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:air", "states": {}},
                "components": {"minecraft:destructible_by_mining": {"value": 0.0}},
                "sc:protocol_runtime_ids": [0]
            }
        }"#;
        let stone = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:stone", "states": {}},
                "components": {"minecraft:destructible_by_mining": {"value": 1.5}},
                "sc:protocol_runtime_ids": [7]
            }
        }"#;
        let bedrock = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:bedrock", "states": {}},
                "components": {"sc:unbreakable": {}},
                "sc:protocol_runtime_ids": [9]
            }
        }"#;
        let undeclared = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "test:undeclared", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [11]
            }
        }"#;
        let raws: Vec<(&str, &str)> = vec![
            ("blocks/minecraft/air.json", air),
            ("blocks/minecraft/bedrock.json", bedrock),
            ("blocks/minecraft/stone.json", stone),
            ("blocks/test/undeclared.json", undeclared),
        ];
        let budgets = BlockBundleBudgets::default();
        let mut refs: Vec<(&str, &[u8])> = raws.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
        refs.sort_by(|a, b| a.0.cmp(b.0));
        let files = refs
            .iter()
            .map(|(p, b)| parse_block_file("test", p, b).expect("夹具应合法"))
            .collect();
        let bundle = BlockJsonBundle {
            schema_version: 1,
            network_id_mode: "hashed".to_string(),
            fingerprint: fingerprint_bundle(&refs, "hashed"),
            files,
            loot_tables: Default::default(),
        };
        let snapshot = compile_bundle(&bundle, "test", &budgets, &|_| None, &|_| true)
            .expect("应编译")
            .0;
        let registry = BlockStateRegistry::from_block_snapshot(&snapshot);
        // Take all runtime ids first, then move the snapshot (never borrow across move).
        let runtime_of = |id: &str| {
            let state = snapshot
                .default_state_idx(id)
                .unwrap_or_else(|| panic!("{id} 应有默认态"));
            registry
                .runtime_id(sc_block::state::BlockStateId(state))
                .unwrap_or_else(|| panic!("{id} 应有 runtime id"))
        };
        let stone_runtime = runtime_of("minecraft:stone");
        let air_runtime = runtime_of("minecraft:air");
        let bedrock_runtime = runtime_of("minecraft:bedrock");
        let undeclared_runtime = runtime_of("test:undeclared");

        let world = World::new();
        world.insert_resource(BlockStateRegistry::from_block_snapshot(&snapshot));
        let published = BlockJsonRegistry::new();
        published.publish(std::sync::Arc::new(snapshot));
        world.insert_resource(published);

        // stone 1.5s goes to 30 ticks; air 0s goes to 1 tick; bedrock is unbreakable.
        let stone_profile = mining_profile(&world, stone_runtime);
        assert_eq!(stone_profile.required_ticks, 30);
        assert!(stone_profile.declared);
        assert!(!stone_profile.unbreakable);
        let air_profile = mining_profile(&world, air_runtime);
        assert_eq!(air_profile.required_ticks, 1);
        assert!(air_profile.declared);
        assert!(mining_profile(&world, bedrock_runtime).unbreakable);
        // Undeclared goes to the explicit fallback constant (never guessing values).
        let fallback = mining_profile(&world, undeclared_runtime);
        assert_eq!(fallback.required_ticks, FALLBACK_BREAK_TIME_TICKS);
        assert!(!fallback.declared);
        // Unregistered runtime ids (old packs/bootstrap dictionary) take the same explicit fallback, never panic.
        assert_eq!(
            mining_profile(&world, BlockRuntimeId(u32::MAX)).required_ticks,
            FALLBACK_BREAK_TIME_TICKS
        );
    }

    /// Tool matching and default rules: empty hands/misses take default, hits take tool entries (exact ids, no wildcards).
    #[test]
    fn tool_matching_uses_default_for_empty_and_miss() {
        use sc_block::block_json::{compile_bundle, BlockJsonRegistry};
        use sc_block::mining_drops::HandSnapshot;
        use sc_packloader::block::{
            fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
        };
        let air = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "minecraft:air", "states": {}},
                "components": {},
                "sc:protocol_runtime_ids": [0]
            }
        }"#;
        let ore = r#"{
            "format_version": "1.10.0",
            "minecraft:block": {
                "description": {"identifier": "example:ore", "states": {}},
                "components": {
                    "sc:mining": {
                        "formula_version": 1,
                        "base_time_seconds": 3.0,
                        "default": {"can_mine": false, "harvest": false, "speed_multiplier": 1.0},
                        "tools": [
                            {"items": ["minecraft:iron_pickaxe", "minecraft:diamond_pickaxe"], "can_mine": true, "harvest": true, "speed_multiplier": 5.0}
                        ]
                    }
                },
                "sc:protocol_runtime_ids": [32000]
            }
        }"#;
        let raws: Vec<(&str, &str)> = vec![
            ("blocks/minecraft/air.json", air),
            ("blocks/example/ore.json", ore),
        ];
        let budgets = BlockBundleBudgets::default();
        let mut refs: Vec<(&str, &[u8])> = raws.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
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
            loot_tables: Default::default(),
        };
        // Item existence: test items pass.
        let allow = |id: &str| {
            matches!(
                id,
                "minecraft:iron_pickaxe" | "minecraft:diamond_pickaxe" | "minecraft:wooden_pickaxe"
            )
        };
        let snapshot = compile_bundle(&bundle, "test", &budgets, &|_| None, &allow)
            .expect("应编译")
            .0;
        let registry = BlockStateRegistry::from_block_snapshot(&snapshot);
        let ore_runtime = {
            let idx = snapshot.default_state_idx("example:ore").unwrap();
            registry
                .runtime_id(sc_block::state::BlockStateId(idx))
                .unwrap()
        };
        let world = World::new();
        world.insert_resource(BlockStateRegistry::from_block_snapshot(&snapshot));
        let published = BlockJsonRegistry::new();
        published.publish(std::sync::Arc::new(snapshot));
        world.insert_resource(published);

        // Empty hands go to default (can_mine=false) and are refused.
        let empty = mining_profile_with_hand(&world, ore_runtime, &HandSnapshot::default());
        assert!(!empty.can_mine);
        assert_eq!(empty, MiningProfile::denied());
        // Wooden-pickaxe misses take default too and are refused.
        let miss = mining_profile_with_hand(
            &world,
            ore_runtime,
            &HandSnapshot {
                item: Some("minecraft:wooden_pickaxe".to_string()),
                efficiency_level: 0,
                fortune_level: 0,
            },
        );
        assert!(!miss.can_mine);
        // Iron-pickaxe hits: 3/5=0.6s goes to 12 ticks.
        let hit = mining_profile_with_hand(
            &world,
            ore_runtime,
            &HandSnapshot {
                item: Some("minecraft:iron_pickaxe".to_string()),
                efficiency_level: 0,
                fortune_level: 0,
            },
        );
        assert!(hit.can_mine);
        assert_eq!(hit.required_ticks, 18);
        // Diamond-pickaxe hits (multi-item entries) also take 18 ticks (exact ids, no priority guessing).
        let hit2 = mining_profile_with_hand(
            &world,
            ore_runtime,
            &HandSnapshot {
                item: Some("minecraft:diamond_pickaxe".to_string()),
                efficiency_level: 0,
                fortune_level: 0,
            },
        );
        assert_eq!(hit2.required_ticks, 18);
    }

    /// Mining time conversion (exact formula): `time=base*branch/(tool+eff)` goes to `max(1, ceil(time*20))`.
    #[test]
    fn mining_time_conversion_matches_formula() {
        use sc_block::mining_drops::{
            mining_decision, EfficiencyCompiled, HandSnapshot, MineDecision, MiningCompiled,
            ToolRuleCompiled,
        };
        use std::collections::HashMap;
        let mut tools = HashMap::new();
        tools.insert(
            Box::from("minecraft:iron_pickaxe"),
            ToolRuleCompiled {
                can_mine: true,
                harvest: true,
                speed_multiplier: 5.0,
            },
        );
        let compiled = MiningCompiled {
            base_seconds: 3.0,
            base_from_destructible: false,
            penalty: 5.0,
            default_rule: ToolRuleCompiled {
                can_mine: true,
                harvest: false,
                speed_multiplier: 1.0,
            },
            tools,
            efficiency: Some(EfficiencyCompiled { max_level: 5 }),
            formula_version: 1,
        };
        // No enchants: 3*1.5/5=0.9s goes to 18 ticks (harvested).
        assert_eq!(
            mining_decision(
                &compiled,
                &HandSnapshot {
                    item: Some("minecraft:iron_pickaxe".to_string()),
                    efficiency_level: 0,
                    fortune_level: 0
                }
            ),
            MineDecision::Mine {
                required_ticks: 18,
                harvested: true,
                correct_tool: true
            }
        );
        // Efficiency III (exact formula): speed=5+(9+1)=15, 4.5/15=0.3s goes to 6 ticks.
        assert_eq!(
            mining_decision(
                &compiled,
                &HandSnapshot {
                    item: Some("minecraft:iron_pickaxe".to_string()),
                    efficiency_level: 3,
                    fortune_level: 0
                }
            ),
            MineDecision::Mine {
                required_ticks: 6,
                harvested: true,
                correct_tool: true
            }
        );
        // Unmatched tools take default (unharvested): 3*5/1=15s goes to 300 ticks.
        assert_eq!(
            mining_decision(
                &compiled,
                &HandSnapshot {
                    item: Some("minecraft:stick".to_string()),
                    efficiency_level: 0,
                    fortune_level: 0
                }
            ),
            MineDecision::Mine {
                required_ticks: 300,
                harvested: false,
                correct_tool: false
            }
        );
        // base 0 goes to the 1-tick floor.
        let mut instant = compiled.clone();
        instant.base_seconds = 0.0;
        assert_eq!(
            mining_decision(&instant, &HandSnapshot::default()),
            MineDecision::Mine {
                required_ticks: 1,
                harvested: false,
                correct_tool: false
            }
        );
    }

    /// 注册一个可召唤/可刷怪实体定义并返回运行时管理器。
    ///
    /// Registers one summonable/spawnable entity definition and returns the
    /// runtime manager.
    fn egg_runtime_manager(identifier: &str) -> sc_packloader::version_control::runtime::MinecraftRuntimeManager {
        use sc_packloader::entity::MinecraftEntitySpawner;
        use std::collections::HashMap;
        let mut manager = sc_packloader::version_control::runtime::MinecraftRuntimeManager::new(Vec::new());
        let spawner: MinecraftEntitySpawner =
            serde_json::from_value(serde_json::json!({
                "description": {
                    "identifier": identifier,
                    "is_summonable": true,
                    "is_spawnable": true
                },
                "components": {
                    "minecraft:collision_box": { "width": 0.9, "height": 1.4 },
                    "minecraft:health": { "max": 10, "value": 10 }
                }
            }))
            .expect("entity spawner");
        let mut entities = HashMap::new();
        entities.insert(identifier.to_string(), spawner);
        manager.push_entity_map(entities);
        manager
    }

    /// 组装刷怪蛋场景：世界 + 玩家（背包里有一组蛋）+ 两张只读表。
    ///
    /// Builds the spawn-egg scene: world, player holding eggs, and the tables.
    fn egg_scene(egg_runtime_id: u16, identifier: &str) -> (World, EntityId, MinecraftWorldId) {
        use sc_item::ItemStack;
        use sc_packloader::item::SpawnEggTable;
        let (world, entity, _column) = mining_world();
        world.insert_resource(egg_runtime_manager(identifier));
        world.insert_resource(sc_entity::manager::MinecraftEntitiesManager::new());
        let table = SpawnEggTable::default();
        table.insert(egg_runtime_id, identifier);
        world.insert_resource(table);
        let inventory = world.get_component::<PlayerInventory>(&entity).expect("inventory");
        inventory.set(0, ItemStack::new(egg_runtime_id, 3));
        // 观察者必须真的持有目标区块：介绍事实是定向的，视野为空时一条都不发。
        // The viewer must actually hold the target chunk: intros are addressed, so an
        // empty view publishes nothing at all.
        {
            use sc_world::chunk_view::AdmittedChunkBaseline;
            let view = world
                .get_component::<sc_world::chunk_view::ChunkView>(&entity)
                .expect("chunk view");
            view.write().delivery_ledger.insert(
                ChunkKey::new(0, sc_world::chunk::ChunkPosition::new(0, 0)),
                AdmittedChunkBaseline {
                    incarnation: 1,
                    generation: 1,
                },
            );
        }
        let world_id = world
            .get_component::<MinecraftWorldId>(&entity)
            .expect("world id")
            .as_ref()
            .clone();
        (world, entity, world_id)
    }

    fn egg_request(entity: EntityId, item_id: i32) -> PlaceBlockRequest {
        PlaceBlockRequest {
            entity,
            position: BlockPosition::new(0, 64, 0),
            face: 1, // UP
            hotbar_slot: 0,
            item_id,
            click_y: 0.5,
        }
    }

    /// 该世界内真正由版本包定义生成的实体数量（`MinecraftEntity` 是标记）。
    ///
    /// Number of entities actually spawned from a version-pack definition
    /// (`MinecraftEntity` is the marker); the hand-built test player is excluded.
    fn mob_count(world: &World, world_id: &MinecraftWorldId) -> usize {
        world
            .entities_with_component::<sc_packloader::entity::MinecraftEntity>()
            .into_iter()
            .filter(|entity| world.get_component::<MinecraftClient>(entity).is_none())
            .filter(|entity| {
                world
                    .get_component::<MinecraftWorldId>(entity)
                    .is_some_and(|id| id.as_ref() == world_id)
            })
            .count()
    }

    /// 生存模式使用刷怪蛋：生成实体、扣 1 个蛋、发一条生成事实。
    ///
    /// Survival egg use: spawns the entity, consumes one egg, publishes one fact.
    #[test]
    fn spawn_egg_spawns_and_consumes_in_survival() {
        let (world, entity, world_id) = egg_scene(500, "minecraft:cow");
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().expect("outbox");
            assert!(
                crate::block::interaction::placing::use_spawn_egg(&world, &egg_request(entity, 500), &mut outbox),
                "the egg branch owns the request"
            );
        }
        assert_eq!(mob_count(&world, &world_id), 1, "one mob exists");
        let inventory = world.get_component::<PlayerInventory>(&entity).expect("inventory");
        assert_eq!(inventory.get(0).expect("slot").count, 2, "one egg consumed");
        let outbox = world.get_resource::<NetworkOutbox>().expect("outbox");
        assert_eq!(outbox.pending(), 1, "exactly one spawn fact");
    }

    /// 创造模式用蛋不扣物品；失败路径把蛋还回槽位并请求背包重同步。
    ///
    /// Creative use consumes nothing; a failed spawn restores the egg and asks for
    /// an authoritative inventory resync.
    #[test]
    fn spawn_egg_creative_and_failure_paths() {
        use sc_item::ItemStack;
        use sc_utils::game::gamemode::Gamemode;

        // Creative: the egg stays in the slot.
        let (world, entity, world_id) = egg_scene(500, "minecraft:cow");
        let mut data = sc_utils::world::client_data::MinecraftClientData::default();
        data.gamemode = Gamemode::Creative;
        world.add_component(
            &entity,
            sc_utils::game::client::MinecraftClient::new(entity, world.clone(), data),
        );
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().expect("outbox");
            assert!(crate::block::interaction::placing::use_spawn_egg(
                &world,
                &egg_request(entity, 500),
                &mut outbox
            ));
        }
        assert_eq!(mob_count(&world, &world_id), 1);
        assert_eq!(
            world
                .get_component::<PlayerInventory>(&entity)
                .expect("inventory")
                .get(0)
                .expect("slot")
                .count,
            3,
            "creative never spends the egg"
        );

        // Failure: the target chunk is not loaded, so nothing spawns and the
        // reserved egg goes back (plus an authoritative resync fact).
        let (world, entity, world_id) = egg_scene(500, "minecraft:cow");
        let mut request = egg_request(entity, 500);
        request.position = BlockPosition::new(400, 64, 400);
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().expect("outbox");
            assert!(crate::block::interaction::placing::use_spawn_egg(
                &world, &request, &mut outbox
            ));
            let intents = outbox.drain();
            assert!(
                intents.iter().any(|intent| matches!(
                    intent,
                    crate::net::NetworkIntent::ResyncInventory(_)
                )),
                "a refused egg use must roll the client prediction back"
            );
        }
        assert_eq!(mob_count(&world, &world_id), 0, "nothing spawned");
        assert_eq!(
            world
                .get_component::<PlayerInventory>(&entity)
                .expect("inventory")
                .get(0)
                .expect("slot")
                .count,
            3,
            "the reserved egg was restored"
        );
    }

    /// 非蛋物品不被本分支处理（继续走方块放置）。
    ///
    /// A non-egg item is not handled here (placement keeps owning it).
    #[test]
    fn spawn_egg_branch_ignores_plain_items() {
        let (world, entity, world_id) = egg_scene(500, "minecraft:cow");
        let mut outbox = world.get_resource_mut::<NetworkOutbox>().expect("outbox");
        assert!(
            !crate::block::interaction::placing::use_spawn_egg(&world, &egg_request(entity, 999), &mut outbox),
            "unknown item runtime id is not an egg"
        );
        assert_eq!(mob_count(&world, &world_id), 0);
    }
}
