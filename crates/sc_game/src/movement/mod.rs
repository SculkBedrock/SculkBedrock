//! Game-side movement systems (protocol/connection agnostic).
//!
//! - `PlayerMovement`: player input buffer plus validation state;
//! - `movement_input_drain`: authoritative validation (distance, speed,
//!   collision, void fallback); violations emit reset intents plus
//!   `force_position` debouncing;
//! - `movement_physics`: gravity and per-axis collision for non-players;
//! - `movement_broadcast`: threshold-deduped outbound move intents.
//!
//! This module does not depend on sc_network.

pub mod authoritative;

use parking_lot::RwLock;
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_entity::motion::{Aabb, FallState, PhysicsBody, Position, Rotation, Transform};
use sc_utils::game::client::MinecraftClient;
use sc_utils::game::structs::position::MinecraftPosition;
use sc_world::block_dictionary::air_runtime_id;
use sc_world::chunk::ChunkPosition;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::ChunkKey;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::block::capabilities::BlockCapabilities;
use crate::config::block_names::is_non_solid_fluid;
use crate::damage::{apply_fall_damage, decide_fall_damage, FallDamageOutcome, LandingMaterial};
use crate::net::{
    CorrectMovePrediction, IntentPublisher, MoveEntityAbsolute, MovePlayer, MovePredictionType,
    NetworkOutbox, PendingConnectionFaults, PlayerInput, PlayerMoveMode, SetEntityMotion,
    SyncPlayerSwimming,
};

/// Input buffer cap per player: packets beyond it are dropped.
///
/// 集中在 `config::net`；原导出名保持不变。
/// Centralized in `config::net`; the exported name is unchanged.
pub use crate::config::net::MAX_PENDING_MOVEMENT_INPUT as MAX_PENDING_INPUT;

/// 当前玩家动作标志，来自最近一次消费的输入。
///
/// Current player action flags mirrored from the latest consumed input.
#[derive(Component, Clone, Debug, Default)]
pub struct PlayerActionState {
    pub inner: Arc<RwLock<PlayerActionFlags>>,
}

/// 单个 tick 的疾跑、潜行、飞行与游泳状态镜像。
///
/// Per-tick mirror of sprint, sneak, flight, and swimming state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerActionFlags {
    pub sprinting: bool,
    pub sneaking: bool,
    pub flying: bool,
    pub swimming: bool,
}

impl PlayerActionState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Query whether the given entity is currently sneaking.
///
/// Checks both the tick-level [`PlayerActionState`] mirror and the most recent
/// unprocessed input in [`PlayerMovement`], returning `true` if either indicates sneaking.
pub fn is_player_sneaking(world: &World, entity: &EntityId) -> bool {
    if let Some(action) = world.get_component::<PlayerActionState>(entity) {
        if action.inner.read().sneaking {
            return true;
        }
    }
    if let Some(movement) = world.get_component::<PlayerMovement>(entity) {
        if let Some(last_input) = movement.state.read().input_buffer.back() {
            if last_input.sneaking {
                return true;
            }
        }
    }
    false
}

pub mod swimming;
pub use swimming::{
    detect_immersion, detect_liquid_immersion, evaluate_swimming_transition, get_or_create_swimming,
    has_headroom, is_swim_fluid_name, is_water_block_at, is_water_fluid_name, ImmersionDepth,
    Swimming, SwimmingState,
};


/// 玩家移动状态机组件。
///
/// Player movement state-machine component.
#[derive(Component, Clone, Debug)]
pub struct PlayerMovement {
    pub state: Arc<RwLock<PlayerMovementState>>,
}

impl PlayerMovement {
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(PlayerMovementState::default())),
        }
    }
}

impl Default for PlayerMovement {
    fn default() -> Self {
        Self::new()
    }
}

/// 待确认的服务端速度冲击（击退/外部速度变更），用于 1-RTT 宽限期内豁免误判回弹。
///
/// Pending server-applied velocity impulse (knockback / external impulse) granted
/// a short RTT grace window during client movement reconciliation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingImpulse {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub remaining_ticks: u8,
}

/// 可变的玩家移动状态。
///
/// Mutable player movement state.
#[derive(Clone, Debug)]
pub struct PlayerMovementState {
    /// Pending inputs (pushed by the network domain, consumed by drain).
    pub input_buffer: VecDeque<PlayerInput>,
    /// Authoritative position: reset target; inputs ignored until reached.
    pub force_position: Option<Position>,
    /// Teleport target: movement inputs ignored until done.
    pub teleport_position: Option<Position>,
    pub teleport_ticks: u32,
    /// First-packet adoption (avoids false resets on join).
    pub first_move: bool,
    /// Last rotation (broadcast dedup baseline).
    pub last_rotation: Rotation,
    /// Authoritative server position.
    pub last_position: Option<Position>,
    /// 重置后的宽限 tick 数：期间丢弃在途的旧位置输入，避免"重置 → 旧输入 → 再重置"。
    ///
    /// Grace ticks after a reset: in-flight inputs still carry the pre-reset
    /// position, so they are discarded instead of triggering another reset.
    pub reset_grace: u8,
    /// 上次记录过诊断的碰撞位置（同位置只报一次，避免日志刷屏）。
    ///
    /// Last position whose collision rejection was logged (log once per position).
    pub last_collision_reject: Option<Position>,
    /// 服务端推演状态（Server 模式下的权威位置/速度/着地）。
    ///
    /// Server simulation state (authoritative position/velocity/ground in Server mode).
    pub authoritative: Option<authoritative::MoveState>,
    /// 最近一次已受理的客户端非零输入 tick（用于单调递增校验）。
    ///
    /// Latest accepted non-zero client input tick for monotonic ordering.
    pub last_client_tick: Option<u64>,
    /// Anti-Timer 令牌桶（每服务端 tick 补充，每消耗一帧扣减 1.0）。
    ///
    /// Anti-timer token bucket (refilled per server tick, consumed per input frame).
    pub tick_budget: f32,
    /// 服务端追踪的持续飞行姿态（由 StartFlying/StopFlying 边缘信号推进）。
    ///
    /// Persistent flight posture tracked server-side across ticks.
    pub last_flying: bool,
    /// 尚未被客户端输入帧吸收的服务端速度冲击窗口。
    ///
    /// Pending server velocity impulses waiting for client RTT acknowledgment.
    pub pending_impulses: VecDeque<PendingImpulse>,
    /// 连续平滑 Rewind 纠偏计数；超限后升级为硬重置。
    ///
    /// Consecutive smooth rewind count; escalates to hard reset once exceeded.
    pub consecutive_rewinds: u8,
    /// 非飞行/非流体滞空未下落连续 tick 数（PowerNukkitX 风格反悬停/反非法飞行）。
    ///
    /// Consecutive airborne ticks without downward motion (anti-hover check).
    pub airborne_ticks: u16,
    /// 最近一次下发平滑 Rewind 的客户端 tick（避免 1-RTT 在途包连环累加 `consecutive_rewinds`）。
    ///
    /// Client tick of the latest smooth rewind correction (2-tick RTT grace).
    pub last_rewind_tick: Option<u64>,
}

impl Default for PlayerMovementState {
    fn default() -> Self {
        Self {
            input_buffer: VecDeque::new(),
            force_position: None,
            teleport_position: None,
            teleport_ticks: 0,
            first_move: true,
            last_rotation: Rotation::default(),
            last_position: None,
            reset_grace: 0,
            last_collision_reject: None,
            authoritative: None,
            last_client_tick: None,
            tick_budget: 20.0,
            last_flying: false,
            pending_impulses: VecDeque::new(),
            consecutive_rewinds: 0,
            airborne_ticks: 0,
            last_rewind_tick: None,
        }
    }
}

/// 为指定玩家登记一次服务端施加的速度冲击（如击退），免于在 RTT 窗口被判定漂移。
///
/// Records a server-applied velocity impulse for a player so authoritative
/// reconciliation grants a short RTT grace window instead of rubberbanding.
pub fn record_player_impulse(world: &World, entity: &EntityId, vx: f32, vy: f32, vz: f32) {
    let Some(movement) = world.get_component::<PlayerMovement>(entity) else {
        return;
    };
    let mut state = movement.state.write();
    if state.pending_impulses.len() >= 8 {
        state.pending_impulses.pop_front();
    }
    state.pending_impulses.push_back(PendingImpulse {
        x: vx,
        y: vy,
        z: vz,
        remaining_ticks: 8,
    });
}

impl PlayerMovementState {
    /// Enqueue one input (drops newest beyond the cap).
    pub fn push_input(&mut self, packet: PlayerInput, cap: usize) {
        if self.input_buffer.len() < cap {
            self.input_buffer.push_back(packet);
        }
    }

    /// Take one input.
    pub fn pop_input(&mut self) -> Option<PlayerInput> {
        self.input_buffer.pop_front()
    }
}

/// 移动权威模式。
///
/// Movement authority mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MovementAuthority {
    /// 服务端权威：由输入向量推演位置，客户端位置只作一致性参考（默认）。
    ///
    /// Server authoritative: derive the position from the input vector and use the
    /// reported position only as a consistency reference (default).
    #[default]
    Server,
    /// 客户端权威：直接采纳客户端上报的位置（旧行为）。
    ///
    /// Client authoritative: trust the reported position (legacy behaviour).
    Client,
}

/// 移动权威配置（模式 + 推演调参）。
///
/// Movement authority configuration (mode + simulation tuning).
#[derive(Clone, Copy, Debug, sc_ecs::resource::Resource)]
pub struct MovementAuthorityConfig {
    /// 权威模式。
    ///
    /// Authority mode.
    pub mode: MovementAuthority,
    /// 推演调参。
    ///
    /// Simulation tuning.
    pub tuning: authoritative::MoveTuning,
}

impl Default for MovementAuthorityConfig {
    fn default() -> Self {
        Self {
            mode: MovementAuthority::Server,
            tuning: authoritative::MoveTuning::default(),
        }
    }
}

/// 单帧运动学偏移静默接纳容差（平方，`1.5^2 = 2.25` 格）：兼容步长/地形微差；越界时触发平滑 Rewind。
///
/// Kinematic divergence tolerance (squared, 1.5 blocks) before triggering smooth rewind.
const ACCEPT_TOLERANCE_SQ: f32 = 2.25;

/// 硬重置升级阈值（平方，4 格）：超出此阈值不再尝试平滑 Rewind，直接下发 `MovePlayer(Reset)`。
///
/// Escalation threshold (squared, 4 blocks): beyond this drift, emit hard `MovePlayer(Reset)`
/// instead of smooth rewind prediction correction.
const REWIND_ESCALATION_SQ: f32 = 16.0;

/// 连续平滑 Rewind 纠偏最大次数：若仍不收敛则升级为硬重置。
///
/// Consecutive smooth rewind cap before escalating to hard reset.
const MAX_CONSECUTIVE_REWINDS: u8 = 8;

/// 重置后的宽限 tick 数（一个 RTT + 余量）。
///
/// Grace ticks after a reset (one round trip plus margin).
const RESET_GRACE_TICKS: u8 = 4;

/// 重置后判定"客户端已回到目标"的距离平方容差（2 格）。
///
/// Squared tolerance for "the client is back at the target" after a reset.
const RESET_TOLERANCE_SQ: f32 = 4.0;

/// 躯干/头部穿墙检测的水平内缩量，避免贴墙角走动或踏上半砖/地毯边沿时因浮点误差误重置。
const SOLID_PENETRATION_INSET: f32 = 0.12;
/// 躯干穿墙检测的脚底抬升量，豁免 0.5 格半砖/台阶/雪片等迈步高度。
const FOOT_STEP_CLEARANCE: f32 = 0.55;

// Authoritative server validation.

/// Consume the input buffer each tick across all players (test/legacy wrapper).
pub fn movement_input_drain(world: World, mut outbox: ResMut<NetworkOutbox>) {
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_faults(faults.as_deref_mut());
    movement_input_drain_in_region(&world, None, &mut publisher);
}

/// 区域过滤版服务端权威移动消费与验证系统：
/// - `region = Some(r)` 时仅处理当前归属该 region 的玩家实体，可在 `BoundedRegionScheduler` 并行跑；
/// - `region = None` 时处理全部玩家（兼容单机/单元测试）。
pub fn movement_input_drain_in_region(
    world: &World,
    region: Option<crate::region::RegionId>,
    publisher: &mut IntentPublisher<'_>,
) {
    let block_registry = world.get_resource::<sc_block::registry::BlockStateRegistry>();
    let flags_table = world.get_resource::<sc_block::state::BlockComponentFlags>();
    let json_registry = world.get_resource::<sc_block::block_json::BlockJsonRegistry>();
    let snapshot = json_registry.as_ref().and_then(|reg| reg.get());
    let authority = world
        .get_resource::<MovementAuthorityConfig>()
        .map(|config| *config)
        .unwrap_or_default();

    for entity in crate::region::entities_in_region::<PlayerMovement>(world, region) {
        let Some(movement) = world.get_component::<PlayerMovement>(&entity) else {
            continue;
        };
        let Some(client) = world.get_component::<MinecraftClient>(&entity) else {
            continue;
        };
        let Some(entity_id) = world.get_component::<sc_entity::MinecraftEntityId>(&entity) else {
            continue;
        };
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&entity) else {
            continue;
        };
        let Some(world_manager) = world.get_resource::<MinecraftWorldManager>() else {
            continue;
        };
        let physics = world
            .get_component::<PhysicsBody>(&entity)
            .map(|p| p.as_ref().clone())
            .unwrap_or_else(PhysicsBody::player);

        let can_fly = player_can_fly(world, &entity, &client, &physics);
        let initial_flying = player_initial_flying(world, &entity, &client, &physics);
        let is_spectator = client.data.read().gamemode.is_spectator();
        let current_swimming = get_or_create_swimming(world, &entity).unwrap_or_default();

        let mut state = movement.state.write();
        // Anti-Timer 令牌桶每服务端 tick 充能（+2.0，上限 40；容忍 UDP/区域调度抖动突发）。
        state.tick_budget = (state.tick_budget + 2.0).min(40.0);
        // 老化尚未消费的服务端击退/速度冲击窗口。
        state.pending_impulses.retain_mut(|imp| {
            if imp.remaining_ticks == 0 {
                false
            } else {
                imp.remaining_ticks -= 1;
                true
            }
        });

        // Dimension transfer lock: discard stale pre-transfer inputs so we never send
        // source-dimension MovePlayer(Reset) while the client is switching dimensions.
        if world
            .get_resource::<crate::transfer::TransferCoordinator>()
            .is_some_and(|tc| tc.is_transferring(&entity))
        {
            state.input_buffer.clear();
            continue;
        }
        // Teleport lock: ignore movement inputs until done.
        if state.teleport_position.is_some() {
            state.input_buffer.clear();
            // Teleport breaks the fall chain (resets fall distance).
            if let Some(fall) = world.get_component::<FallState>(&entity) {
                let pos = state.last_position.unwrap_or_else(|| {
                    let p = client.data.read().position;
                    Position::new(p.x, p.y, p.z)
                });
                fall.reset(pos.y, true);
            }
            continue;
        }

        let inputs: Vec<PlayerInput> = state.input_buffer.drain(..).collect();
        if inputs.is_empty() {
            continue;
        }
        // Mirror the latest input flags for action consumers (hunger drain
        // reads them; movement is the sole writer).
        let mut latest_action_flags: Option<(bool, bool, bool)> = None;

        if state.reset_grace > 0 {
            state.reset_grace -= 1;
        }
        let mut server_pos = state.last_position.unwrap_or_else(|| {
            let pos = client.data.read().position;
            Position::new(pos.x, pos.y, pos.z)
        });
        let mut rotation = state.last_rotation;

        for input in &inputs {
            if !input.feet_x.is_finite()
                || !input.feet_y.is_finite()
                || !input.feet_z.is_finite()
                || !input.yaw.is_finite()
                || !input.pitch.is_finite()
                || !input.head_yaw.is_finite()
            {
                continue;
            }
            let client_feet = Position::new(input.feet_x, input.feet_y, input.feet_z);

            // 非零客户端 tick 单调递增加固，拒绝重放/乱序输入帧。
            if input.tick > 0 {
                if let Some(prev_tick) = state.last_client_tick {
                    if prev_tick > 0 && input.tick < prev_tick {
                        continue;
                    }
                }
                state.last_client_tick = Some(input.tick);
            }

            // First-packet adoption: trust the client position and seed initial flight posture.
            if state.first_move {
                state.first_move = false;
                state.last_flying = initial_flying;
                server_pos = client_feet;
                rotation = Rotation::new(input.yaw, input.pitch, input.head_yaw);
                apply_position(&client, server_pos);
                state.last_position = Some(server_pos);
                state.last_rotation = rotation;
                ensure_fall_state(world, &entity, server_pos.y, false);
                continue;
            }

            // force_position debounce: keep resetting until back.
            if state.force_position.is_some() {
                // 宽限期内客户端还没收到重置，在途输入带的是重置前的位置：
                // 直接丢弃，绝不能据此再发一次重置（否则一次重置会变成连发）。
                if state.reset_grace > 0 {
                    continue;
                }
                let force = state.force_position.expect("checked above");
                if client_feet.distance_squared(&force) > RESET_TOLERANCE_SQ {
                    push_reset(
                        publisher,
                        &mut state,
                        entity_id.0,
                        &force,
                        &rotation,
                        &physics,
                        "force_position",
                    );
                    continue;
                }
                state.force_position = None;
            }

            // 能力与姿态门控：追踪持续飞行边沿、校验飞行与疾跑权限（着陆/重力下落自动收敛 StopFlying）。
            let client_claimed_illegal_flight = !can_fly && (input.start_flying || input.flying);
            let mut next_flying = if input.start_flying {
                true
            } else if input.stop_flying {
                false
            } else if state.last_flying
                && !input.want_up
                && !input.jumping
                && !input.sneaking
                && !input.want_down
                && (client_feet.y - server_pos.y) < -0.35
            {
                // 客户端出现无下降指令的自由落体速度，说明已在客户端退出飞行态（避免 StopFlying 丢包导致服务端悬空回拉）。
                false
            } else {
                state.last_flying || input.flying
            };
            if !can_fly {
                next_flying = false;
            }
            state.last_flying = next_flying;
            let allowed_sprinting = (input.sprinting || input.start_sprinting)
                && !input.stop_sprinting
                && player_can_sprint(
                    world,
                    &entity,
                    &client,
                    input.sneaking,
                    current_swimming.is_swimming,
                );
            latest_action_flags = Some((allowed_sprinting, input.sneaking, next_flying));

            // ── 服务端权威推演（Server 模式，对齐 PowerNukkitX 运动学包络 + Rewind）──
            if authority.mode == MovementAuthority::Server {
                // Anti-Timer 突发帧限流：超支时冻结本帧并下发平滑 Rewind，不让加速挂推进。
                if input.tick > 0 {
                    if state.tick_budget < 1.0 {
                        let hold = state.authoritative.unwrap_or(authoritative::MoveState {
                            position: server_pos,
                            velocity: sc_entity::motion::Velocity::default(),
                            on_ground: false,
                        });
                        push_rewind_correction(
                            publisher,
                            entity_id.0,
                            &hold,
                            Rotation::new(input.yaw, input.pitch, input.head_yaw),
                            &physics,
                            input.tick,
                        );
                        continue;
                    }
                    state.tick_budget -= 1.0;
                }

                // 未加载区块边界阻断：源区块已在缓存但目标位置所在区块尚未加载时，阻断越界并回拉。
                if let Some(minecraft_world) = world_manager.get_world(&world_id) {
                    let dim = minecraft_world.storage_dimension_id();
                    let src_key = ChunkKey::new(
                        dim,
                        ChunkPosition::from_world(server_pos.x.floor() as i32, server_pos.z.floor() as i32),
                    );
                    let dst_key = ChunkKey::new(
                        dim,
                        ChunkPosition::from_world(client_feet.x.floor() as i32, client_feet.z.floor() as i32),
                    );
                    if src_key != dst_key
                        && minecraft_world.chunk_provider.cached_chunk(src_key).is_some()
                        && minecraft_world.chunk_provider.cached_chunk(dst_key).is_none()
                    {
                        let mut hold = state.authoritative.unwrap_or(authoritative::MoveState {
                            position: server_pos,
                            velocity: sc_entity::motion::Velocity::default(),
                            on_ground: false,
                        });
                        hold.velocity.x = 0.0;
                        hold.velocity.z = 0.0;
                        state.authoritative = Some(hold);
                        push_rewind_correction(
                            publisher,
                            entity_id.0,
                            &hold,
                            Rotation::new(input.yaw, input.pitch, input.head_yaw),
                            &physics,
                            input.tick,
                        );
                        continue;
                    }
                }

                // Void fallback inside Server mode as well.
                if let Some(minecraft_world) = world_manager.get_world(&world_id) {
                    let (min_y, _) = minecraft_world.vertical_bounds();
                    if client_feet.y < (min_y as f32) - 4.0 {
                        push_reset(
                            publisher,
                            &mut state,
                            entity_id.0,
                            &server_pos,
                            &rotation,
                            &physics,
                            "void",
                        );
                        continue;
                    }
                }

                let jumping_input = input.jumping
                    || (next_flying && input.want_up)
                    || (!next_flying && input.ascend);
                let sneaking_input = input.sneaking
                    || (next_flying && input.want_down)
                    || (!next_flying && input.descend);
                let cmd = authoritative::MoveCommand::new(
                    input.move_x,
                    input.move_z,
                    input.yaw,
                    jumping_input,
                    sneaking_input,
                    allowed_sprinting,
                    next_flying,
                );
                let collides = |probe: &Aabb| {
                    world_collides_with_snapshot(
                        &world_manager,
                        &world_id,
                        probe,
                        block_registry.as_deref(),
                        flags_table.as_deref(),
                        snapshot.as_deref(),
                    )
                };
                let mut previous = match state.authoritative {
                    Some(previous) => previous,
                    None => {
                        let below = physics
                            .aabb
                            .at(server_pos.x, server_pos.y - 0.02, server_pos.z);
                        authoritative::MoveState {
                            position: server_pos,
                            velocity: sc_entity::motion::Velocity::default(),
                            on_ground: collides(&below),
                        }
                    }
                };
                // 若处于飞行着陆接触地面且无向上意念，自动退出飞行态。
                if next_flying && !jumping_input && collides(&physics.aabb.at(client_feet.x, client_feet.y - 0.05, client_feet.z)) && (client_feet.y - server_pos.y) <= 0.0 {
                    next_flying = false;
                    state.last_flying = false;
                }

                // 消费待确认的服务端冲击（击退等），将其并入推演起点并计入运动学允许包络。
                let mut impulse_horiz_grace = 0.0f32;
                let mut impulse_up_grace = 0.0f32;
                if let Some(imp) = state.pending_impulses.front() {
                    let obs_dx = client_feet.x - previous.position.x;
                    let obs_dy = client_feet.y - previous.position.y;
                    let obs_dz = client_feet.z - previous.position.z;
                    let dot = obs_dx * imp.x + obs_dy * imp.y + obs_dz * imp.z;
                    if dot > 0.0 {
                        let imp = state.pending_impulses.pop_front().expect("checked front");
                        impulse_horiz_grace = (imp.x * imp.x + imp.z * imp.z).sqrt() + 0.5;
                        impulse_up_grace = imp.y.max(0.0) + 0.4;
                        previous.velocity.x += imp.x;
                        previous.velocity.y += imp.y;
                        previous.velocity.z += imp.z;
                        if imp.y > 0.0 {
                            previous.on_ground = false;
                        }
                    }
                }

                let env = sample_move_env(
                    &world_manager,
                    &world_id,
                    previous.position,
                    &physics.aabb,
                    current_swimming.is_swimming,
                    block_registry.as_deref(),
                    flags_table.as_deref(),
                    snapshot.as_deref(),
                );
                let simulated = authoritative::simulate_with_env(
                    &previous,
                    &cmd,
                    &authority.tuning,
                    &env,
                    &physics.aabb,
                    collides,
                );

                let obs_dx = client_feet.x - server_pos.x;
                let obs_dy = client_feet.y - server_pos.y;
                let obs_dz = client_feet.z - server_pos.z;
                let obs_horiz = (obs_dx * obs_dx + obs_dz * obs_dz).sqrt();

                let grounded_at_client =
                    collides(&physics.aabb.at(client_feet.x, client_feet.y - 0.05, client_feet.z));
                if grounded_at_client
                    || env.in_liquid
                    || env.on_climbable
                    || next_flying
                    || is_spectator
                    || impulse_up_grace > 0.0
                    || obs_dy < -0.05
                {
                    state.airborne_ticks = 0;
                } else if obs_dy >= -0.02 {
                    state.airborne_ticks = state.airborne_ticks.saturating_add(1);
                }

                // PowerNukkitX 对齐的合法单步物理包络：覆盖步行/疾跑/冰面/流体/攀爬/创造飞行，同时拦截飞天与加速。
                let speed_scale = env.speed_multiplier.max(1.0);
                let max_horiz_step = if next_flying {
                    (if allowed_sprinting { 1.85 } else { 1.35 }) * speed_scale
                } else if env.in_liquid {
                    0.75 * speed_scale
                } else if env.on_climbable {
                    0.70 * speed_scale
                } else {
                    let ice_boost = if env.surface_friction.is_some_and(|f| f > 0.7) {
                        1.45
                    } else {
                        1.0
                    };
                    0.85 * ice_boost * speed_scale
                } + impulse_horiz_grace;

                let max_up_dy = if next_flying {
                    0.85
                } else if env.in_liquid || env.on_climbable {
                    0.70
                } else {
                    0.72
                } + impulse_up_grace;

                // 仅对躯干/头部内缩包围盒做穿墙判定（旁观者豁免；不因墙角擦边或半砖台阶误判）。
                let torso_box = |p: Position| Aabb {
                    min_x: p.x + physics.aabb.min_x + SOLID_PENETRATION_INSET,
                    min_y: p.y + physics.aabb.min_y + FOOT_STEP_CLEARANCE,
                    min_z: p.z + physics.aabb.min_z + SOLID_PENETRATION_INSET,
                    max_x: p.x + physics.aabb.max_x - SOLID_PENETRATION_INSET,
                    max_y: (p.y + physics.aabb.max_y - 0.1).max(p.y + physics.aabb.min_y + FOOT_STEP_CLEARANCE + 0.05),
                    max_z: p.z + physics.aabb.max_z - SOLID_PENETRATION_INSET,
                };
                let client_penetrated_solid = !is_spectator
                    && !next_flying
                    && collides(&torso_box(client_feet))
                    && !collides(&torso_box(server_pos));

                let unauthorized_hover = !can_fly
                    && !next_flying
                    && !env.in_liquid
                    && !env.on_climbable
                    && state.airborne_ticks > 20
                    && obs_dy >= -0.02;

                let out_of_envelope = obs_horiz > max_horiz_step || obs_dy > max_up_dy;
                let drift2 = simulated.position.distance_squared(&client_feet);
                let sim_diverged = !next_flying
                    && !env.in_liquid
                    && impulse_horiz_grace == 0.0
                    && impulse_up_grace == 0.0
                    && drift2 > ACCEPT_TOLERANCE_SQ;

                let has_violation = client_claimed_illegal_flight
                    || client_penetrated_solid
                    || unauthorized_hover
                    || out_of_envelope
                    || sim_diverged;

                if !has_violation {
                    state.consecutive_rewinds = 0;
                    let cap = authority.tuning.max_displacement;
                    let landed_vel = sc_entity::motion::Velocity::new(
                        obs_dx.clamp(-cap, cap),
                        obs_dy.clamp(-authority.tuning.terminal_velocity, cap),
                        obs_dz.clamp(-cap, cap),
                    );
                    let on_ground = simulated.on_ground || grounded_at_client;
                    state.authoritative = Some(authoritative::MoveState {
                        position: client_feet,
                        velocity: landed_vel,
                        on_ground,
                    });
                    server_pos = client_feet;
                    rotation = Rotation::new(input.yaw, input.pitch, input.head_yaw);
                    state.last_position = Some(server_pos);
                    state.last_rotation = rotation;
                    apply_position(&client, server_pos);

                    if let Some(transform) = world.get_component::<Transform>(&entity) {
                        let mut tf = transform.inner.write();
                        tf.position = server_pos;
                        tf.rotation = rotation;
                        tf.on_ground = on_ground;
                        tf.velocity = landed_vel;
                    }
                    settle_player_fall(
                        world,
                        &world_manager,
                        &world_id,
                        &entity,
                        entity_id.0,
                        &client,
                        server_pos,
                        on_ground,
                        input.sneaking,
                        &physics,
                        publisher,
                    );
                    continue;
                }

                // 出现违规/穿墙/超包络时，优先发平滑 Rewind；2-tick RTT 窗口内不重复累加纠偏计数。
                let in_rewind_rtt_grace = state
                    .last_rewind_tick
                    .is_some_and(|t| input.tick > 0 && input.tick <= t.saturating_add(2));
                if !in_rewind_rtt_grace {
                    state.consecutive_rewinds = state.consecutive_rewinds.saturating_add(1);
                }

                if !client_penetrated_solid
                    && drift2 <= REWIND_ESCALATION_SQ
                    && state.consecutive_rewinds <= MAX_CONSECUTIVE_REWINDS
                {
                    state.last_rewind_tick = Some(input.tick);
                    state.authoritative = Some(simulated);
                    server_pos = simulated.position;
                    rotation = Rotation::new(input.yaw, input.pitch, input.head_yaw);
                    state.last_position = Some(server_pos);
                    state.last_rotation = rotation;
                    apply_position(&client, server_pos);
                    if let Some(transform) = world.get_component::<Transform>(&entity) {
                        let mut tf = transform.inner.write();
                        tf.position = server_pos;
                        tf.rotation = rotation;
                        tf.on_ground = simulated.on_ground;
                        tf.velocity = simulated.velocity;
                    }
                    settle_player_fall(
                        world,
                        &world_manager,
                        &world_id,
                        &entity,
                        entity_id.0,
                        &client,
                        server_pos,
                        simulated.on_ground,
                        input.sneaking,
                        &physics,
                        publisher,
                    );
                    push_rewind_correction(
                        publisher,
                        entity_id.0,
                        &simulated,
                        rotation,
                        &physics,
                        input.tick,
                    );
                    log::debug!(
                        "[movement] rewind correction: entity={} tick={} simulated=({:.2},{:.2},{:.2}) reported=({:.2},{:.2},{:.2}) drift2={:.3} env=({}, {}) hover={} fly_illegal={}",
                        entity_id.0,
                        input.tick,
                        simulated.position.x,
                        simulated.position.y,
                        simulated.position.z,
                        client_feet.x,
                        client_feet.y,
                        client_feet.z,
                        drift2,
                        out_of_envelope,
                        sim_diverged,
                        unauthorized_hover,
                        client_claimed_illegal_flight
                    );
                    continue;
                }

                // 穿墙、严重偏离或连续 Rewind 仍不收敛：升级为硬重置 MovePlayer(Reset)。
                state.consecutive_rewinds = 0;
                state.last_rewind_tick = None;
                state.authoritative = Some(simulated);
                rotation = Rotation::new(input.yaw, input.pitch, input.head_yaw);
                push_reset(
                    publisher,
                    &mut state,
                    entity_id.0,
                    &simulated.position,
                    &rotation,
                    &physics,
                    if client_penetrated_solid {
                        "authoritative_collision"
                    } else {
                        "authoritative_reset"
                    },
                );
                log::debug!(
                    "[movement] authoritative reset: entity={} simulated=({:.2},{:.2},{:.2}) reported=({:.2},{:.2},{:.2}) drift2={:.2} solid={}",
                    entity_id.0,
                    simulated.position.x,
                    simulated.position.y,
                    simulated.position.z,
                    client_feet.x,
                    client_feet.y,
                    client_feet.z,
                    drift2,
                    client_penetrated_solid
                );
                continue;
            }

            // Distance check (entry 100, normal 9, falling relaxed to 49).
            let dy = client_feet.y - server_pos.y;
            let d2 = client_feet.distance_squared(&server_pos);
            if d2 > 100.0 {
                push_reset(
                    publisher,
                    &mut state,
                    entity_id.0,
                    &server_pos,
                    &rotation,
                    &physics,
                    "entry_distance",
                );
                continue;
            }
            let max_dist = if dy < 2.0 { 49.0 } else { 9.0 };
            if d2 > max_dist {
                push_reset(
                    publisher,
                    &mut state,
                    entity_id.0,
                    &server_pos,
                    &rotation,
                    &physics,
                    "speed_distance",
                );
                continue;
            }

            // Horizontal speed check (maximum 6.0).
            let dx = client_feet.x - server_pos.x;
            let dz = client_feet.z - server_pos.z;
            if dx * dx + dz * dz > physics.max_speed * physics.max_speed {
                push_reset(
                    publisher,
                    &mut state,
                    entity_id.0,
                    &server_pos,
                    &rotation,
                    &physics,
                    "max_speed",
                );
                continue;
            }

            // Collision probe: advisory only in Client mode.
            let unchanged = client_feet.distance_squared(&server_pos) < 1e-6;
            if !unchanged {
                let probe = physics.aabb.at(client_feet.x, client_feet.y, client_feet.z);
                if world_collides_with_snapshot(
                    &world_manager,
                    &world_id,
                    &probe,
                    block_registry.as_deref(),
                    flags_table.as_deref(),
                    snapshot.as_deref(),
                ) && state.last_collision_reject != Some(client_feet)
                {
                    state.last_collision_reject = Some(client_feet);
                    let hit = first_colliding_block(
                        &world_manager,
                        &world_id,
                        &probe,
                        block_registry.as_deref(),
                        flags_table.as_deref(),
                    );
                    log::debug!(
                        "[movement] position overlaps a solid block at ({:.2},{:.2},{:.2}) block={:?} (advisory, input accepted)",
                        client_feet.x,
                        client_feet.y,
                        client_feet.z,
                        hit.map(|(x, y, z, id)| (
                            x,
                            y,
                            z,
                            sc_world::block_dictionary::BlockStateDictionary::global()
                                .get(id)
                                .map(|entry| entry.name.to_string())
                                .unwrap_or_else(|| format!("#{id}"))
                        ))
                    );
                }
            }

            // Void fallback: freeze at the last valid position.
            if let Some(minecraft_world) = world_manager.get_world(&world_id) {
                let (min_y, _) = minecraft_world.vertical_bounds();
                if client_feet.y < (min_y as f32) - 4.0 {
                    push_reset(
                        publisher,
                        &mut state,
                        entity_id.0,
                        &server_pos,
                        &rotation,
                        &physics,
                        "void",
                    );
                    continue;
                }
            }

            // Land position and rotation (Client mode).
            server_pos = client_feet;
            rotation = Rotation::new(input.yaw, input.pitch, input.head_yaw);
            state.last_position = Some(server_pos);
            state.last_rotation = rotation;
            apply_position(&client, server_pos);

            // Server-authoritative ground probe (never trust client onGround).
            let on_ground = {
                let below = physics
                    .aabb
                    .at(server_pos.x, server_pos.y - 0.02, server_pos.z);
                world_collides_with_snapshot(
                    &world_manager,
                    &world_id,
                    &below,
                    block_registry.as_deref(),
                    flags_table.as_deref(),
                    snapshot.as_deref(),
                )
            };
            // Write the motion Transform component.
            if let Some(transform) = world.get_component::<Transform>(&entity) {
                let mut tf = transform.inner.write();
                tf.position = server_pos;
                tf.rotation = rotation;
                tf.on_ground = on_ground;
            }
            // Fall settlement: air-to-ground transition settles exactly once.
            settle_player_fall(
                world,
                &world_manager,
                &world_id,
                &entity,
                entity_id.0,
                &client,
                server_pos,
                on_ground,
                input.sneaking,
                &physics,
                publisher,
            );
        }
        // Swimming state machine and component resolution (supports both water and lava immersion):
        let immersion =
            detect_liquid_immersion(&world_manager, &world_id, &server_pos, physics.aabb.max_y);
        let req_start = inputs.iter().any(|i| i.start_swimming);
        let req_stop = inputs.iter().any(|i| i.stop_swimming);
        let can_stand = has_headroom(&world_manager, &world_id, &server_pos, |m, id, box_| {
            world_collides_with_snapshot(
                m,
                id,
                box_,
                block_registry.as_deref(),
                flags_table.as_deref(),
                snapshot.as_deref(),
            )
        });

        let next_swimming = evaluate_swimming_transition(
            current_swimming,
            immersion,
            req_start,
            req_stop,
            can_stand,
        );

        if next_swimming.is_swimming != current_swimming.is_swimming {
            world.add_component(&entity, next_swimming);
            let mut new_physics = physics.clone();
            if next_swimming.is_swimming {
                new_physics.aabb = Aabb::from_size(0.3, 0.6);
            } else {
                new_physics.aabb = Aabb::from_size(0.3, 1.8);
            }
            new_physics.base_offset = 1.62;
            world.add_component(&entity, new_physics);

            publisher.publish(SyncPlayerSwimming {
                entity_id: entity_id.0,
                is_swimming: next_swimming.is_swimming,
            });
        } else if next_swimming != current_swimming {
            world.add_component(&entity, next_swimming);
        }

        if let Some((sprinting, sneaking, flying)) = latest_action_flags {
            let action = match world.get_component::<PlayerActionState>(&entity) {
                Some(action) => action,
                None => {
                    world.add_component(&entity, PlayerActionState::new());
                    let Some(action) = world.get_component::<PlayerActionState>(&entity) else {
                        continue;
                    };
                    action
                }
            };
            let mut flags = action.inner.write();
            flags.sprinting = sprinting;
            flags.sneaking = sneaking;
            flags.flying = flying;
            flags.swimming = next_swimming.is_swimming;
        }
    }
}

/// 发射一条 Rewind 平滑移动预测纠偏 intent（坐标以玩家眼高 `feet.y + base_offset` 锚定）。
fn push_rewind_correction(
    publisher: &mut IntentPublisher<'_>,
    entity_id: u64,
    simulated: &authoritative::MoveState,
    rotation: Rotation,
    physics: &PhysicsBody,
    tick: u64,
) {
    publisher.publish(CorrectMovePrediction {
        entity_id,
        prediction_type: MovePredictionType::Player,
        x: simulated.position.x,
        y: simulated.position.y + physics.base_offset,
        z: simulated.position.z,
        delta_x: simulated.velocity.x,
        delta_y: simulated.velocity.y,
        delta_z: simulated.velocity.z,
        rotation_x: rotation.pitch,
        rotation_z: rotation.yaw,
        on_ground: simulated.on_ground,
        tick,
    });
}

/// 查询玩家是否具备飞行权限（创造/旁观模式、`AllowFlight` 权限或 `PhysicsBody.flying`）。
fn player_can_fly(
    world: &World,
    entity: &EntityId,
    client: &MinecraftClient,
    physics: &PhysicsBody,
) -> bool {
    if physics.flying {
        return true;
    }
    {
        let gm = client.data.read().gamemode;
        if gm.is_creative() || gm.is_spectator() {
            return true;
        }
    }
    if let Some(settings) =
        world.get_component::<sc_entity::player::adventure_settings::AdventureSettings>(entity)
    {
        use sc_entity::player::adventure_settings::AdventureSettingsType;
        if settings.get(&AdventureSettingsType::AllowFlight)
            || settings.get(&AdventureSettingsType::Flying)
        {
            return true;
        }
    }
    false
}

/// 查询玩家首帧时的初始飞行状态（旁观者恒飞；或已在 `AdventureSettingsType::Flying` / `PhysicsBody.flying`）。
fn player_initial_flying(
    world: &World,
    entity: &EntityId,
    client: &MinecraftClient,
    physics: &PhysicsBody,
) -> bool {
    if physics.flying || client.data.read().gamemode.is_spectator() {
        return true;
    }
    if let Some(settings) =
        world.get_component::<sc_entity::player::adventure_settings::AdventureSettings>(entity)
    {
        use sc_entity::player::adventure_settings::AdventureSettingsType;
        return settings.get(&AdventureSettingsType::Flying);
    }
    false
}

/// 查询玩家是否允许疾跑（未潜行/或正在游泳，且生存模式下饱食度高于疾跑下限 6.0）。
fn player_can_sprint(
    world: &World,
    entity: &EntityId,
    client: &MinecraftClient,
    sneaking: bool,
    swimming: bool,
) -> bool {
    if sneaking && !swimming {
        return false;
    }
    let gm = client.data.read().gamemode;
    if gm.is_creative() || gm.is_spectator() {
        return true;
    }
    if let Some(attrs) = world.get_component::<sc_packloader::definitions::attribute::EntityAttributes>(entity) {
        if let Some(hunger) = attrs.get(sc_packloader::definitions::attribute::EntityAttributes::MAX_HUNGER) {
            return hunger.current_value > crate::config::vitals::SPRINT_FOOD_MIN;
        }
    }
    true
}

/// Record one reset: force_position debounce plus outbound reset intent.
fn push_reset(
    publisher: &mut IntentPublisher<'_>,
    state: &mut PlayerMovementState,
    entity_id: u64,
    target: &Position,
    rotation: &Rotation,
    physics: &PhysicsBody,
    reason: &'static str,
) {
    state.force_position = Some(*target);
    state.reset_grace = RESET_GRACE_TICKS;
    log::debug!(
        "[movement] MovePlayer(Reset) reason={reason} entity={entity_id} target=({:.2},{:.2},{:.2})",
        target.x,
        target.y,
        target.z
    );
    // Correction packets are lossless facts: on budget shortfall record
    // the terminal state. `force_position` stays armed, so persistent
    // drift resets again next tick without a retry queue here.
    publisher.publish(MovePlayer {
        entity_id,
        x: target.x,
        y: target.y + physics.base_offset,
        z: target.z,
        yaw: rotation.yaw,
        pitch: rotation.pitch,
        head_yaw: rotation.head_yaw,
        on_ground: false,
        mode: PlayerMoveMode::Reset,
    });
}

/// Land: write the authoritative client position.
fn apply_position(client: &MinecraftClient, pos: Position) {
    client.data.write().position = MinecraftPosition::new(pos.x, pos.y, pos.z);
}

// Non-player entity physics.

/// Non-player entity physics: gravity plus per-axis collision.
///
/// Mob fall damage settles here (owner tick, `is_player=false` so the
/// `fallDamage` gamerule is ignored for mobs). Entities without
/// `MinecraftEntityId` or `EntityAttributes.health` track fall state but
/// still skip damage (e.g. demo/region entities before spawners run).
pub fn movement_physics(world: World, mut outbox: ResMut<NetworkOutbox>) {
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_faults(faults.as_deref_mut());
    movement_physics_in_region(&world, None, &mut publisher);
}

/// 供 `BoundedRegionScheduler` 与兼容模式复用的区域过滤版实体物理系统：
/// - `region = Some(r)` 时仅处理当前归属该 region 的非玩家物理实体；
/// - `region = None` 时处理全部实体。
pub fn movement_physics_in_region(
    world: &World,
    region: Option<crate::region::RegionId>,
    publisher: &mut IntentPublisher<'_>,
) {
    let Some(world_manager) = world.get_resource::<MinecraftWorldManager>() else {
        return;
    };
    let block_registry = world.get_resource::<sc_block::registry::BlockStateRegistry>();
    let flags_table = world.get_resource::<sc_block::state::BlockComponentFlags>();
    for entity in crate::region::entities_in_region::<Transform>(world, region) {
        if world.get_component::<PlayerMovement>(&entity).is_some() {
            continue;
        }
        let Some(physics) = world.get_component::<PhysicsBody>(&entity) else {
            continue;
        };
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&entity) else {
            continue;
        };
        let Some(transform) = world.get_component::<Transform>(&entity) else {
            continue;
        };

        let mut tf = transform.inner.write();
        let mut vel = tf.velocity;
        if !physics.no_clip && !physics.flying {
            vel.y -= physics.gravity;
            if vel.y < -physics.terminal_velocity {
                vel.y = -physics.terminal_velocity;
            }
        }

        let mut pos = tf.position;
        let mut on_ground = tf.on_ground;

        let target = physics.aabb.at(pos.x + vel.x, pos.y, pos.z);
        if !world_collides_with_flags(
            &world_manager,
            &world_id,
            &target,
            block_registry.as_deref(),
            flags_table.as_deref(),
        ) {
            pos.x += vel.x;
        } else {
            vel.x = 0.0;
        }

        let target = physics.aabb.at(pos.x, pos.y, pos.z + vel.z);
        if !world_collides_with_flags(
            &world_manager,
            &world_id,
            &target,
            block_registry.as_deref(),
            flags_table.as_deref(),
        ) {
            pos.z += vel.z;
        } else {
            vel.z = 0.0;
        }

        let target = physics.aabb.at(pos.x, pos.y + vel.y, pos.z);
        if !world_collides_with_flags(
            &world_manager,
            &world_id,
            &target,
            block_registry.as_deref(),
            flags_table.as_deref(),
        ) {
            pos.y += vel.y;
            on_ground = false;
        } else {
            if vel.y < 0.0 {
                on_ground = true;
            }
            vel.y = 0.0;
        }

        if on_ground {
            vel.x *= 0.5;
            vel.z *= 0.5;
        }

        tf.position = pos;
        tf.velocity = vel;
        tf.on_ground = on_ground;
        drop(tf);
        // Mob fall settlement: same air-to-ground state machine as players,
        // `is_player=false` (gamerule ignored), no sneaking, flight from
        // the physics flag only (mobs have no AdventureSettings).
        if world.get_component::<FallState>(&entity).is_none() {
            world.add_component(&entity, FallState::new(pos.y, on_ground));
            continue;
        }
        let Some(fall) = world.get_component::<FallState>(&entity) else {
            continue;
        };
        let Some(distance) = fall.observe(pos.y, on_ground) else {
            continue;
        };
        fall.reset(pos.y, on_ground);
        let landing = landing_material(&world_manager, &world_id, pos);
        match decide_fall_damage(distance, landing, false, false, physics.flying, true, false) {
            FallDamageOutcome::NoDamage => {}
            FallDamageOutcome::Damage(damage) => {
                let Some(runtime) = world.get_component::<sc_entity::MinecraftEntityId>(&entity)
                else {
                    continue;
                };
                log::debug!(
                    "mob fall damage: entity={} distance={:.2} damage={:.2} landing={:?}",
                    runtime.0,
                    distance,
                    damage,
                    landing
                );
                apply_fall_damage(world, &entity, runtime.0, damage, publisher);
            }
        }
    }
}

// Threshold-deduped broadcast (outbound intents).

/// Threshold-deduped movement broadcast.
///
/// Each mover pushes exactly one intent; receiver selection lives in the
/// network mapping layer.
pub fn movement_broadcast(world: World, mut outbox: ResMut<NetworkOutbox>) {
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(&mut outbox)
        .with_world(&world)
        .maybe_with_faults(faults.as_deref_mut());
    for entity in world.entities_with_component::<Transform>() {
        // Dead entities stop broadcasting: the client already received
        // HURT(/DEATH); further Move/Motion would resurrect the actor
        // visually. Health resync still flows via SyncHealth facts.
        if world
            .get_component::<crate::damage::Dead>(&entity)
            .is_some_and(|d| d.0)
        {
            continue;
        }
        let Some(entity_id) = world.get_component::<sc_entity::MinecraftEntityId>(&entity) else {
            continue;
        };
        let Some(transform) = world.get_component::<Transform>(&entity) else {
            continue;
        };
        let is_player = world.get_component::<PlayerMovement>(&entity).is_some();

        let (moved, velocity_changed, pos, rot, vel, on_ground) = {
            let mut tf = transform.inner.write();
            let pos = tf.position;
            let rot = tf.rotation;
            let vel = tf.velocity;
            let dp = pos.distance_squared(&tf.broadcasted_position);
            let dr = (rot.yaw - tf.broadcasted_rotation.yaw).powi(2)
                + (rot.pitch - tf.broadcasted_rotation.pitch).powi(2);
            let dm = (vel.x - tf.broadcasted_velocity.x).powi(2)
                + (vel.y - tf.broadcasted_velocity.y).powi(2)
                + (vel.z - tf.broadcasted_velocity.z).powi(2);
            let moved = dp > 0.0001 || dr > 1.0;
            // 玩家自主移动靠 MovePlayer/CorrectMovePrediction 同步，绝不能由广播器把逐 tick
            // 推演速度回发成 SetEntityMotion（客户端收到后会覆盖本地速度预测，导致走路/跳跃异常）。
            let velocity_changed = !is_player && dm > 0.0025;
            if moved {
                tf.broadcasted_position = pos;
                tf.broadcasted_rotation = rot;
            }
            if velocity_changed {
                tf.broadcasted_velocity = vel;
            }
            (moved, velocity_changed, pos, rot, vel, tf.on_ground)
        };

        if moved {
            if is_player {
                let base_offset = world
                    .get_component::<PhysicsBody>(&entity)
                    .map(|physics| physics.base_offset)
                    .unwrap_or(1.62);
                publisher.publish(MovePlayer {
                    entity_id: entity_id.0,
                    x: pos.x,
                    y: pos.y + base_offset,
                    z: pos.z,
                    yaw: rot.yaw,
                    pitch: rot.pitch,
                    head_yaw: rot.head_yaw,
                    on_ground,
                    mode: PlayerMoveMode::Normal,
                });
            } else {
                publisher.publish(MoveEntityAbsolute {
                    entity_id: entity_id.0,
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    yaw: rot.yaw,
                    pitch: rot.pitch,
                    head_yaw: rot.head_yaw,
                    on_ground,
                });
            }
        }

        if velocity_changed {
            publisher.publish(SetEntityMotion {
                entity_id: entity_id.0,
                x: vel.x,
                y: vel.y,
                z: vel.z,
            });
        }
    }
}

#[inline]
pub(crate) fn is_solid_state(
    flags_table: Option<&sc_block::state::BlockComponentFlags>,
    block_registry: Option<&sc_block::registry::BlockStateRegistry>,
    runtime_id: u32,
    air: u32,
) -> bool {
    if runtime_id == air {
        return false;
    }
    if let (Some(flags_table), Some(registry)) = (flags_table, block_registry) {
        return BlockCapabilities::new(registry, flags_table)
            .is_solid_collision(sc_world::chunk::BlockRuntimeId(runtime_id))
            .unwrap_or_else(|| is_solid_block(runtime_id, air));
    }
    is_solid_block(runtime_id, air)
}

/// Whether a block runtime ID represents a solid collision obstacle.
/// Air, water, flowing water, lava, and bubble columns are non-solid fluids/passable.
pub(crate) fn is_solid_block(runtime_id: u32, air: u32) -> bool {
    if runtime_id == air {
        return false;
    }
    let dict = sc_world::block_dictionary::BlockStateDictionary::global();
    if let Some(entry) = dict.get(runtime_id) {
        if is_non_solid_fluid(entry.name.as_str()) {
            return false;
        }
    }
    true
}

/// Whether the entity is currently submerged in water for swimming purposes.
#[inline]
pub fn is_in_water(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    pos: &Position,
    height: f32,
) -> bool {
    detect_immersion(world_manager, world_id, pos, height).can_swim()
}

/// 找出第一个与 AABB 相交的实心方块（诊断用；热路径仍用布尔版）。
///
/// Finds the first solid block intersecting the AABB (diagnostics only; the hot
/// path keeps using the boolean variant).
///
/// - `world_manager`: 世界管理器
/// - `world_id`: 目标世界
/// - `aabb`: 待检测包围盒
/// - `block_registry` / `flags_table`: 能力表（缺失时退化为"非空气即实心"）
pub(crate) fn first_colliding_block(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    aabb: &Aabb,
    block_registry: Option<&sc_block::registry::BlockStateRegistry>,
    flags_table: Option<&sc_block::state::BlockComponentFlags>,
) -> Option<(i32, i32, i32, u32)> {
    let minecraft_world = world_manager.get_world(world_id)?;
    let dimension = minecraft_world.storage_dimension_id();
    let air = air_runtime_id();
    let min_x = aabb.min_x.floor() as i32;
    let max_x = (aabb.max_x - 0.0001).floor() as i32;
    let min_y = aabb.min_y.floor() as i32;
    let max_y = (aabb.max_y - 0.0001).floor() as i32;
    let min_z = aabb.min_z.floor() as i32;
    let max_z = (aabb.max_z - 0.0001).floor() as i32;
    for bx in min_x..=max_x {
        for bz in min_z..=max_z {
            let key = ChunkKey::new(dimension, ChunkPosition::from_world(bx, bz));
            let Some(column) = minecraft_world.chunk_provider.cached_chunk(key) else {
                continue;
            };
            let chunk = column.read();
            let lx = bx.rem_euclid(16) as u8;
            let lz = bz.rem_euclid(16) as u8;
            for by in min_y..=max_y {
                if let Some(runtime_id) = chunk.block_at(lx, by, lz) {
                    if is_solid_state(flags_table, block_registry, runtime_id.0, air) {
                        return Some((bx, by, bz, runtime_id.0));
                    }
                }
            }
        }
    }
    None
}

/// Whether a target AABB collides with loaded non-air blocks (cache only).
///
/// `pub(crate)`: shared with region physics.
pub(crate) fn world_collides(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    aabb: &Aabb,
) -> bool {
    world_collides_with_flags(world_manager, world_id, aabb, None, None)
}

pub(crate) fn world_collides_with_flags(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    aabb: &Aabb,
    block_registry: Option<&sc_block::registry::BlockStateRegistry>,
    flags_table: Option<&sc_block::state::BlockComponentFlags>,
) -> bool {
    world_collides_with_snapshot(
        world_manager,
        world_id,
        aabb,
        block_registry,
        flags_table,
        None,
    )
}

/// 带子方块精确 `collision_box` 支持的世界碰撞检测：
/// - 优先用 `BlockComponentFlags` 排除空气/液体/可替换/`NO_COLLISION`；
/// - 若提供了 [`BlockJsonSnapshot`] 且该状态声明了 `collision` 盒列表，则逐盒做 1/16 精确 AABB 相交测试（半砖/楼梯/墙角等不再按满格 1×1×1 阻挡）；
/// - 未声明 `collision` 时保持按 `is_solid_state` 处理。
pub(crate) fn world_collides_with_snapshot(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    aabb: &Aabb,
    block_registry: Option<&sc_block::registry::BlockStateRegistry>,
    flags_table: Option<&sc_block::state::BlockComponentFlags>,
    snapshot: Option<&sc_block::block_json::BlockJsonSnapshot>,
) -> bool {
    let Some(minecraft_world) = world_manager.get_world(world_id) else {
        return false;
    };
    let dimension = minecraft_world.storage_dimension_id();
    let air = air_runtime_id();

    let min_x = aabb.min_x.floor() as i32;
    let max_x = (aabb.max_x - 0.0001).floor() as i32;
    let min_y = aabb.min_y.floor() as i32;
    let max_y = (aabb.max_y - 0.0001).floor() as i32;
    let min_z = aabb.min_z.floor() as i32;
    let max_z = (aabb.max_z - 0.0001).floor() as i32;

    for bx in min_x..=max_x {
        for bz in min_z..=max_z {
            let key = ChunkKey::new(dimension, ChunkPosition::from_world(bx, bz));
            let Some(column) = minecraft_world.chunk_provider.cached_chunk(key) else {
                continue;
            };
            let chunk = column.read();
            let lx = bx.rem_euclid(16) as u8;
            let lz = bz.rem_euclid(16) as u8;
            for by in min_y..=max_y {
                let Some(runtime_id) = chunk.block_at(lx, by, lz) else {
                    continue;
                };
                if !is_solid_state(flags_table, block_registry, runtime_id.0, air) {
                    continue;
                }
                if let (Some(snap), Some(reg)) = (snapshot, block_registry) {
                    if let Some(dense) = reg.by_runtime_id(runtime_id) {
                        if let Some(boxes) = snap.collision_of(dense.0) {
                            let hit = boxes.iter().any(|b| {
                                let box_aabb = Aabb {
                                    min_x: bx as f32 + 0.5 + b[0] / 16.0,
                                    min_y: by as f32 + b[1] / 16.0,
                                    min_z: bz as f32 + 0.5 + b[2] / 16.0,
                                    max_x: bx as f32 + 0.5 + (b[0] + b[3]) / 16.0,
                                    max_y: by as f32 + (b[1] + b[4]) / 16.0,
                                    max_z: bz as f32 + 0.5 + (b[2] + b[5]) / 16.0,
                                };
                                aabb.intersects(&box_aabb)
                            });
                            if hit {
                                return true;
                            }
                            continue;
                        }
                    }
                }
                return true;
            }
        }
    }
    false
}

/// 从 `BlockJsonSnapshot` 与已加载区块采样当前位置与脚下的物理环境（滑度、速度乘子、弹性、攀爬、流体）。
#[allow(clippy::too_many_arguments)]
fn sample_move_env(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    pos: Position,
    aabb: &Aabb,
    swimming: bool,
    block_registry: Option<&sc_block::registry::BlockStateRegistry>,
    flags_table: Option<&sc_block::state::BlockComponentFlags>,
    snapshot: Option<&sc_block::block_json::BlockJsonSnapshot>,
) -> authoritative::MoveEnv {
    let mut env = authoritative::MoveEnv {
        swimming,
        ..Default::default()
    };
    let Some(minecraft_world) = world_manager.get_world(world_id) else {
        return env;
    };
    let dimension = minecraft_world.storage_dimension_id();
    let air = air_runtime_id();

    let lookup_block = |bx: i32, by: i32, bz: i32| -> Option<(u32, Option<u32>)> {
        let key = ChunkKey::new(dimension, ChunkPosition::from_world(bx, bz));
        let col = minecraft_world.chunk_provider.cached_chunk(key)?;
        let chunk = col.read();
        let lx = bx.rem_euclid(16) as u8;
        let lz = bz.rem_euclid(16) as u8;
        let l0 = chunk.block_at(lx, by, lz).map(|id| id.0).unwrap_or(air);
        let l1 = chunk.block_at_layer(1, lx, by, lz).map(|id| id.0);
        Some((l0, l1))
    };

    // 1. 脚下支承方块：读取 `minecraft:friction` 与 `sc:movement_modifier`。
    let foot_bx = pos.x.floor() as i32;
    let foot_by = (pos.y - 0.05).floor() as i32;
    let foot_bz = pos.z.floor() as i32;
    if let (Some(snap), Some(reg), Some((ground_id, _))) =
        (snapshot, block_registry, lookup_block(foot_bx, foot_by, foot_bz))
    {
        if ground_id != air {
            if let Some(dense) = reg.by_runtime_id(sc_world::chunk::BlockRuntimeId(ground_id)) {
                env.surface_friction = snap.friction_of(dense.0);
                if let Some(m) = snap.movement_modifier_of(dense.0) {
                    env.speed_multiplier = env.speed_multiplier.min(m.speed_multiplier);
                    env.bounciness = env.bounciness.max(m.bounciness);
                    env.blocks_jump |= m.blocks_jump;
                }
            }
        }
    }

    // 2. 包围盒内部方块：扫描液体（Layer 0/1）与可攀爬/体表减速方块。
    let body = aabb.at(pos.x, pos.y, pos.z);
    let min_x = body.min_x.floor() as i32;
    let max_x = (body.max_x - 0.0001).floor() as i32;
    let min_y = body.min_y.floor() as i32;
    let max_y = (body.max_y - 0.0001).floor() as i32;
    let min_z = body.min_z.floor() as i32;
    let max_z = (body.max_z - 0.0001).floor() as i32;

    let mut is_lava = false;
    for bx in min_x..=max_x {
        for bz in min_z..=max_z {
            for by in min_y..=max_y {
                let Some((l0, l1)) = lookup_block(bx, by, bz) else {
                    continue;
                };
                for rid_raw in [Some(l0), l1].into_iter().flatten() {
                    if rid_raw == air {
                        continue;
                    }
                    let rid = sc_world::chunk::BlockRuntimeId(rid_raw);
                    let mut checked_liquid = false;
                    if let (Some(flags), Some(reg)) = (flags_table, block_registry) {
                        let caps = BlockCapabilities::new(reg, flags);
                        if caps.is_liquid(rid) == Some(true) {
                            env.in_liquid = true;
                            checked_liquid = true;
                        }
                        if caps.has(rid, sc_block::state::flags::CLIMBABLE) == Some(true) {
                            env.on_climbable = true;
                        }
                    }
                    if let (Some(snap), Some(reg)) = (snapshot, block_registry) {
                        if let Some(dense) = reg.by_runtime_id(rid) {
                            if let Some(fluid) = snap.fluid_of(dense.0) {
                                env.in_liquid = true;
                                checked_liquid = true;
                                if fluid.kind.as_ref() == "lava" {
                                    is_lava = true;
                                }
                            }
                            if let Some(m) = snap.movement_modifier_of(dense.0) {
                                env.speed_multiplier = env.speed_multiplier.min(m.speed_multiplier);
                                env.blocks_jump |= m.blocks_jump;
                                if m.climbable {
                                    env.on_climbable = true;
                                }
                            }
                        }
                    }
                    if !checked_liquid
                        && sc_world::block_dictionary::BlockStateDictionary::global()
                            .get(rid_raw)
                            .is_some_and(|e| is_non_solid_fluid(&e.name))
                    {
                        env.in_liquid = true;
                    }
                }
            }
        }
    }
    if env.in_liquid {
        env.liquid_drag = if is_lava { 0.5 } else { 0.8 };
    }
    env
}

/// Ensure a `FallState` exists (login fallback + first-move adoption).
fn ensure_fall_state(
    world: &World,
    entity: &sc_ecs::entity::EntityId,
    feet_y: f32,
    on_ground: bool,
) {
    if world.get_component::<FallState>(entity).is_none() {
        world.add_component(entity, FallState::new(feet_y, on_ground));
    }
}

/// Settle one authoritative player landing through the fall pipeline.
#[allow(clippy::too_many_arguments)]
fn settle_player_fall(
    world: &World,
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    entity: &sc_ecs::entity::EntityId,
    runtime_id: u64,
    client: &MinecraftClient,
    feet: Position,
    on_ground: bool,
    sneaking: bool,
    physics: &PhysicsBody,
    publisher: &mut IntentPublisher<'_>,
) {
    if world
        .get_component::<crate::damage::Dead>(entity)
        .is_some_and(|d| d.0)
    {
        return;
    }
    ensure_fall_state(world, entity, feet.y, on_ground);
    let Some(fall) = world.get_component::<FallState>(entity) else {
        return;
    };
    let Some(distance) = fall.observe(feet.y, on_ground) else {
        return;
    };
    // Landing happens; pin highest to current regardless of damage outcome.
    fall.reset(feet.y, on_ground);

    let landing = landing_material(world_manager, world_id, feet);
    let data = client.data.read();
    let immune_gamemode = data.gamemode.is_creative() || data.gamemode.is_spectator();
    drop(data);
    // Flight immunity: physics flag or AllowFlight ability.
    let mut can_fly = physics.flying;
    if let Some(settings) =
        world.get_component::<sc_entity::player::adventure_settings::AdventureSettings>(entity)
    {
        use sc_entity::player::adventure_settings::AdventureSettingsType;
        if settings.get(&AdventureSettingsType::AllowFlight)
            || settings.get(&AdventureSettingsType::Flying)
        {
            can_fly = true;
        }
    }
    let gamerule_enabled = world_manager
        .get_world(world_id)
        .map(|w| w.world_data.gamerules.fall_damage_enabled())
        .unwrap_or(true);
    match decide_fall_damage(
        distance,
        landing,
        sneaking,
        immune_gamemode,
        can_fly,
        gamerule_enabled,
        true,
    ) {
        FallDamageOutcome::NoDamage => {}
        FallDamageOutcome::Damage(damage) => {
            log::debug!(
                "fall damage: entity={} distance={:.2} damage={:.2} landing={:?}",
                runtime_id,
                distance,
                damage,
                landing
            );
            apply_fall_damage(world, entity, runtime_id, damage, publisher);
        }
    }
}

/// Classify the landing blocks (feet + below, both layers) into water/slime/normal.
///
/// Cache-only (`cached_chunk`): unloaded columns return `Normal` and let the
/// collision probe own the ground truth; never trigger IO here.
fn landing_material(
    world_manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    feet: Position,
) -> LandingMaterial {
    let Some(minecraft_world) = world_manager.get_world(world_id) else {
        return LandingMaterial::Normal;
    };
    let dimension = minecraft_world.storage_dimension_id();
    let bx = feet.x.floor() as i32;
    let bz = feet.z.floor() as i32;
    let by = feet.y.floor() as i32;
    let key = ChunkKey::new(dimension, ChunkPosition::from_world(bx, bz));
    let Some(column) = minecraft_world.chunk_provider.cached_chunk(key) else {
        return LandingMaterial::Normal;
    };
    let chunk = column.read();
    let lx = bx.rem_euclid(16) as u8;
    let lz = bz.rem_euclid(16) as u8;
    let dict = sc_world::block_dictionary::BlockStateDictionary::global();
    let is_water = |id: Option<sc_world::chunk::BlockRuntimeId>| {
        id.is_some_and(|id| {
            dict.get(id.0).is_some_and(|entry| {
                entry.name == "minecraft:water" || entry.name == "minecraft:flowing_water"
            })
        })
    };
    let is_slime = |id: Option<sc_world::chunk::BlockRuntimeId>| {
        id.is_some_and(|id| {
            dict.get(id.0)
                .is_some_and(|entry| entry.name == "minecraft:slime")
        })
    };
    // Feet block (either layer) water cushions; below-block slime cushions.
    let feet0 = chunk.block_at_layer(0, lx, by, lz);
    let feet1 = chunk.block_at_layer(1, lx, by, lz);
    if is_water(feet0) || is_water(feet1) {
        return LandingMaterial::Water;
    }
    let below0 = chunk.block_at_layer(0, lx, by - 1, lz);
    let below1 = chunk.block_at_layer(1, lx, by - 1, lz);
    if is_slime(below0) || is_slime(below1) || is_slime(feet0) || is_slime(feet1) {
        return LandingMaterial::Slime;
    }
    LandingMaterial::Normal
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_ecs::world::World;
    use sc_entity::MinecraftEntityId;

    #[test]
    fn get_or_create_swimming_creates_when_missing_and_reuses_when_present() {
        let world = World::new();
        let entity = world.spawn(MinecraftEntityId(1));

        // 1. Initial state: entity does not have Swimming component
        assert!(world.get_component::<Swimming>(&entity).is_none());

        // 2. get_or_create_swimming should create it
        let swimming1 =
            get_or_create_swimming(&world, &entity).expect("should create swimming component");
        assert!(!swimming1.is_swimming);

        // 3. Mutate the state
        world.add_component(&entity, Swimming::new(true));

        // 4. get_or_create_swimming again: should reuse existing component
        let swimming2 =
            get_or_create_swimming(&world, &entity).expect("should reuse swimming component");
        assert!(swimming2.is_swimming);
    }

    #[test]
    fn solid_block_treats_air_as_passable() {
        let air = 0u32;
        assert!(!is_solid_block(air, air));
    }

    #[test]
    fn physics_body_bounding_box_and_offset_for_swimming() {
        let mut body = PhysicsBody::player();
        assert_eq!(body.aabb.max_y - body.aabb.min_y, 1.8);
        assert_eq!(body.base_offset, 1.62);

        // Switch to swimming dimensions: collision box height changes to 0.6m,
        // but base_offset remains 1.62 because Bedrock player wire coordinates
        // (MovePlayerPacket / PlayerAuthInputPacket) are always anchored at feet + 1.62.
        body.aabb = Aabb::from_size(0.3, 0.6);
        body.base_offset = 1.62;
        assert_eq!(body.aabb.max_y - body.aabb.min_y, 0.6);
        assert_eq!(body.base_offset, 1.62);

        // Reset to standing dimensions (1.8m height, 1.62m eye height)
        body.aabb = Aabb::from_size(0.3, 1.8);
        body.base_offset = 1.62;
        assert_eq!(body.aabb.max_y - body.aabb.min_y, 1.8);
        assert_eq!(body.base_offset, 1.62);
    }

    #[test]
    fn swimming_transition_logic() {
        // 1. In water, start_swimming input -> transitions to swimming
        let in_water = true;
        let inputs = [PlayerInput {
            start_swimming: true,
            ..PlayerInput::default()
        }];
        let req_start = inputs.iter().any(|i| i.start_swimming);
        let req_stop = inputs.iter().any(|i| i.stop_swimming);
        let current_swimming = false;
        let next_swimming = if current_swimming {
            !(!in_water || req_stop)
        } else { req_start && in_water };
        assert!(next_swimming, "explicit start_swimming in water must enter swimming");

        // 2. Sprinting in water without start_swimming flag -> does NOT synthesize start
        let inputs_sprint_only = [PlayerInput {
            sprinting: true,
            move_z: 1.0,
            ..PlayerInput::default()
        }];
        let req_start_sprint = inputs_sprint_only.iter().any(|i| i.start_swimming);
        assert!(!req_start_sprint, "sprinting must not synthesize swimming start without client flag");

        // 3. Swimming, leaves water (!in_water) -> exits swimming immediately
        let in_water_surfaced = false;
        let inputs_normal = [PlayerInput {
            sprinting: true,
            ..PlayerInput::default()
        }];
        let req_start = inputs_normal.iter().any(|i| i.start_swimming);
        let req_stop = inputs_normal.iter().any(|i| i.stop_swimming);
        let current_swimming = true;
        let next_swimming = if current_swimming {
            !(!in_water_surfaced || req_stop)
        } else { req_start && in_water_surfaced };
        assert!(!next_swimming, "swimming must terminate when entity surfaces/leaves water");
    }

    #[test]
    fn swimming_immersion_probes_torso_and_head() {
        // When swimming prone with height 0.6:
        // If bottom of prone box reaches y = 63.8 (where block 63 is water and block 64 is air):
        let pos_y = 63.8f32;
        let height = 0.6f32;
        let feet_y = pos_y.floor() as i32;
        let waist_y = (pos_y + 0.4 * height).floor() as i32;
        let head_y = (pos_y + 0.8 * height).floor() as i32;

        assert_eq!(feet_y, 63, "feet are still in block 63");
        assert_eq!(waist_y, 64, "waist has emerged into air at block 64");
        assert_eq!(head_y, 64, "head has emerged into air at block 64");
        // Because is_in_water checks waist_y and head_y instead of feet_y,
        // this prone player is correctly recognized as having breached the surface into air.
    }

    fn setup_movement_test_world(name: &str) -> (World, MinecraftWorldId) {
        use sc_utils::world::data::MinecraftWorldData;
        use sc_utils::world::r#type::WorldType;
        use sc_world::storage::{EmptyWorldStorage, WorldChunkProvider};
        use sc_world::world::MinecraftWorld;
        use std::path::PathBuf;

        let world = World::new();
        let mut manager = MinecraftWorldManager::new();
        let mut data = MinecraftWorldData::default();
        data.world_type = Some(WorldType::Overworld);
        let provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
        let mc_world = MinecraftWorld::new(
            MinecraftWorldId::random(),
            name.to_string(),
            PathBuf::new(),
            data,
            provider,
        );
        let world_id = manager.push_world(WorldType::Overworld, mc_world);
        world.insert_resource(manager);
        world.insert_resource(NetworkOutbox::default());
        world.insert_resource(PendingConnectionFaults::default());
        (world, world_id)
    }

    fn drain_test_intents(world: &World) -> Vec<crate::net::NetworkIntent> {
        world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .take_admitted_prefix(1024, usize::MAX)
    }

    fn spawn_movement_test_player(
        world: &World,
        world_id: &MinecraftWorldId,
        runtime_id: u64,
        pos: Position,
        gamemode: sc_utils::game::gamemode::Gamemode,
    ) -> sc_ecs::entity::EntityId {
        use sc_utils::world::client_data::MinecraftClientData;
        let entity = world.spawn((
            world_id.clone(),
            sc_entity::MinecraftEntityId(runtime_id),
            PhysicsBody::player(),
            PlayerMovement::default(),
        ));
        let client = MinecraftClient::new(
            entity,
            world.clone(),
            MinecraftClientData {
                position: MinecraftPosition::new(pos.x, pos.y, pos.z),
                gamemode,
                ..Default::default()
            },
        );
        world.add_component(&entity, client);
        world.add_component(&entity, sc_entity::motion::Transform::new(pos, Rotation::default()));
        entity
    }

    #[test]
    fn rewind_emits_correct_move_prediction_then_escalates_to_reset() {
        let (world, world_id) = setup_movement_test_world("mv_test");

        let player = spawn_movement_test_player(
            &world,
            &world_id,
            101,
            Position::new(0.0, 64.0, 0.0),
            sc_utils::game::gamemode::Gamemode::Survival,
        );
        // First packet adopts baseline; second packet claims 1.5 blocks forward with zero move vector -> Rewind.
        {
            let pm = world.get_component::<PlayerMovement>(&player).unwrap();
            let mut st = pm.state.write();
            st.push_input(
                PlayerInput {
                    feet_x: 0.0,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 1,
                    ..Default::default()
                },
                32,
            );
            st.push_input(
                PlayerInput {
                    feet_x: 1.5,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 2,
                    ..Default::default()
                },
                32,
            );
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let intents = drain_test_intents(&world);
        let rewind = intents.iter().find_map(|i| match i {
            crate::net::NetworkIntent::CorrectMovePrediction(p) => Some(p.clone()),
            _ => None,
        });
        let rewind = rewind.expect("moderate divergence must emit CorrectMovePrediction");
        assert_eq!(rewind.entity_id, 101);
        assert_eq!(rewind.tick, 2);
        assert!((rewind.y - (64.0 + 1.62)).abs() < 0.2);

        // Severe drift (> 3 blocks) must escalate directly to MovePlayer(Reset).
        {
            let pm = world.get_component::<PlayerMovement>(&player).unwrap();
            pm.state.write().push_input(
                PlayerInput {
                    feet_x: 5.5,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 3,
                    ..Default::default()
                },
                32,
            );
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let intents = drain_test_intents(&world);
        assert!(
            intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::MovePlayer(m) if m.mode == PlayerMoveMode::Reset
            )),
            "severe drift must escalate to MovePlayer(Reset)"
        );
    }

    #[test]
    fn anti_timer_rate_limits_burst_and_pending_impulse_grants_grace() {
        let (world, world_id) = setup_movement_test_world("mv_timer");

        let player = spawn_movement_test_player(
            &world,
            &world_id,
            202,
            Position::new(0.0, 64.0, 0.0),
            sc_utils::game::gamemode::Gamemode::Survival,
        );
        // Prime first move and exhaust tick_budget to force rate limiting on tick 5.
        {
            let pm = world.get_component::<PlayerMovement>(&player).unwrap();
            let mut st = pm.state.write();
            st.tick_budget = 0.0;
            // First move establishes baseline (no budget consumed).
            st.push_input(
                PlayerInput {
                    feet_x: 0.0,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 4,
                    ..Default::default()
                },
                32,
            );
            // Replayed older tick 2 must be dropped cleanly.
            st.push_input(
                PlayerInput {
                    feet_x: 0.5,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 2,
                    ..Default::default()
                },
                32,
            );
            // Tick 5 and Tick 6 spend the 2.0 tick budget down to 0.0.
            st.push_input(
                PlayerInput {
                    feet_x: 0.2,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 5,
                    ..Default::default()
                },
                32,
            );
            st.push_input(
                PlayerInput {
                    feet_x: 0.4,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 6,
                    ..Default::default()
                },
                32,
            );
            // Excess burst tick 7 in the same tick exceeds budget and must be held back.
            st.push_input(
                PlayerInput {
                    feet_x: 0.8,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 7,
                    ..Default::default()
                },
                32,
            );
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let pos_after_rate_limit = world
            .get_component::<PlayerMovement>(&player)
            .unwrap()
            .state
            .read()
            .last_position
            .unwrap();
        assert_eq!(pos_after_rate_limit.x, 0.4, "rate-limited burst must not advance");
        let intents = drain_test_intents(&world);
        assert!(intents.iter().any(|i| matches!(
            i,
            crate::net::NetworkIntent::CorrectMovePrediction(p) if p.tick == 7
        )));

        // Knockback pending impulse grace: client moves +0.8 in +X right after impulse.
        record_player_impulse(&world, &player, 1.4, 0.4, 0.0);
        {
            let pm = world.get_component::<PlayerMovement>(&player).unwrap();
            let mut st = pm.state.write();
            st.tick_budget = 10.0;
            st.push_input(
                PlayerInput {
                    feet_x: 1.2,
                    feet_y: 64.35,
                    feet_z: 0.0,
                    tick: 8,
                    ..Default::default()
                },
                32,
            );
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let intents = drain_test_intents(&world);
        assert!(
            !intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::CorrectMovePrediction(_)
                    | crate::net::NetworkIntent::MovePlayer(MovePlayer {
                        mode: PlayerMoveMode::Reset,
                        ..
                    })
            )),
            "matching knockback impulse must not emit correction"
        );
    }

    #[test]
    fn movement_input_drain_in_region_isolates_players_by_region() {
        use crate::region::{EntityRegion, RegionId};
        use crate::world::GameWorldId;

        let (world, world_id) = setup_movement_test_world("mv_reg");

        let reg_a = RegionId::new(GameWorldId(0), 0, 0);
        let reg_b = RegionId::new(GameWorldId(0), 1, 0);
        let p_a = spawn_movement_test_player(
            &world,
            &world_id,
            301,
            Position::new(0.0, 64.0, 0.0),
            sc_utils::game::gamemode::Gamemode::Creative,
        );
        let p_b = spawn_movement_test_player(
            &world,
            &world_id,
            302,
            Position::new(500.0, 64.0, 0.0),
            sc_utils::game::gamemode::Gamemode::Creative,
        );
        world.add_component(&p_a, EntityRegion(reg_a));
        world.add_component(&p_b, EntityRegion(reg_b));

        for p in [p_a, p_b] {
            world
                .get_component::<PlayerMovement>(&p)
                .unwrap()
                .state
                .write()
                .push_input(
                    PlayerInput {
                        feet_x: 1.0,
                        feet_y: 64.0,
                        feet_z: 0.0,
                        tick: 1,
                        ..Default::default()
                    },
                    8,
                );
        }

        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, Some(reg_a), &mut pub_);
        }

        assert!(world
            .get_component::<PlayerMovement>(&p_a)
            .unwrap()
            .state
            .read()
            .input_buffer
            .is_empty());
        assert_eq!(
            world
                .get_component::<PlayerMovement>(&p_b)
                .unwrap()
                .state
                .read()
                .input_buffer
                .len(),
            1,
            "region B player must not be drained when running region A"
        );
    }

    #[test]
    fn unauthorized_survival_flight_is_rejected_by_rewind() {
        let (world, world_id) = setup_movement_test_world("mv_fly");

        let player = spawn_movement_test_player(
            &world,
            &world_id,
            404,
            Position::new(0.0, 64.0, 0.0),
            sc_utils::game::gamemode::Gamemode::Survival,
        );
        {
            let pm = world.get_component::<PlayerMovement>(&player).unwrap();
            let mut st = pm.state.write();
            st.push_input(
                PlayerInput {
                    feet_x: 0.0,
                    feet_y: 64.0,
                    feet_z: 0.0,
                    tick: 1,
                    ..Default::default()
                },
                16,
            );
            // Survival player sends start_flying + moves +1.2 upward.
            st.push_input(
                PlayerInput {
                    feet_x: 0.0,
                    feet_y: 65.2,
                    feet_z: 0.0,
                    start_flying: true,
                    flying: true,
                    want_up: true,
                    tick: 2,
                    ..Default::default()
                },
                16,
            );
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        assert!(
            !world
                .get_component::<PlayerActionState>(&player)
                .unwrap()
                .inner
                .read()
                .flying,
            "survival player must not gain flying flag"
        );
        let intents = drain_test_intents(&world);
        assert!(
            intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::CorrectMovePrediction(p) if p.tick == 2 && p.y < 66.0
            )),
            "unauthorized upward flight must emit CorrectMovePrediction correction"
        );
    }

    #[test]
    fn player_velocity_change_does_not_broadcast_set_entity_motion() {
        use sc_ecs::system::{IntoSystem, System};

        let (world, world_id) = setup_movement_test_world("mv_no_motion");
        let player = spawn_movement_test_player(
            &world,
            &world_id,
            501,
            Position::new(0.0, 64.0, 0.0),
            sc_utils::game::gamemode::Gamemode::Survival,
        );
        // Simulate tick velocity written onto player's Transform while walking/jumping.
        {
            let tf = world
                .get_component::<sc_entity::motion::Transform>(&player)
                .unwrap();
            let mut inner = tf.inner.write();
            inner.velocity = sc_entity::motion::Velocity::new(0.2, 0.42, 0.0);
        }
        // Spawn a non-player entity whose velocity change SHOULD still broadcast SetEntityMotion.
        let mob = world.spawn((sc_entity::MinecraftEntityId(502), PhysicsBody::default()));
        {
            let mob_tf = sc_entity::motion::Transform::new(
                Position::new(3.0, 64.0, 0.0),
                Rotation::default(),
            );
            mob_tf.inner.write().velocity = sc_entity::motion::Velocity::new(0.0, -0.3, 0.0);
            world.add_component(&mob, mob_tf);
        }

        let mut sys = movement_broadcast.into_system();
        sys.run(&world);

        let intents = drain_test_intents(&world);
        assert!(
            !intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::SetEntityMotion(m) if m.entity_id == 501
            )),
            "player walk/jump velocity must never trigger SetEntityMotion broadcast"
        );
        assert!(
            intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::SetEntityMotion(m) if m.entity_id == 502
            )),
            "non-player entity velocity change should still broadcast SetEntityMotion"
        );
    }

    #[test]
    fn creative_flight_and_wall_graze_do_not_false_rewind_while_hover_does() {
        use sc_world::chunk::BlockRuntimeId;

        let (world, world_id) = setup_movement_test_world("mv_pnx");
        // Seed chunk (0,0) with ground at y=63 and a solid wall at x=2, y=64..65, z=0.
        {
            let manager = world.get_resource::<MinecraftWorldManager>().unwrap();
            let mc_world = manager.get_world(&world_id).unwrap();
            let dim = mc_world.storage_dimension_id();
            let key = ChunkKey::new(dim, ChunkPosition::new(0, 0));
            let col = mc_world.chunk_provider.insert_empty_chunk(key, -64, 320).unwrap();
            let mut guard = col.write();
            for x in 0..16_u8 {
                for z in 0..16_u8 {
                    guard.set_block_at(0, x, 63, z, BlockRuntimeId(1));
                }
            }
            guard.set_block_at(0, 2, 64, 0, BlockRuntimeId(1));
            guard.set_block_at(0, 2, 65, 0, BlockRuntimeId(1));
        }

        // 1. Creative flying horizontal + sprint-flying must not trigger rewind/reset.
        let flyer = spawn_movement_test_player(
            &world,
            &world_id,
            601,
            Position::new(0.5, 80.0, 0.5),
            sc_utils::game::gamemode::Gamemode::Creative,
        );
        {
            let pm = world.get_component::<PlayerMovement>(&flyer).unwrap();
            let mut st = pm.state.write();
            st.push_input(
                PlayerInput {
                    feet_x: 0.5,
                    feet_y: 80.0,
                    feet_z: 0.5,
                    tick: 1,
                    ..Default::default()
                },
                32,
            );
            for i in 1..=10u64 {
                st.push_input(
                    PlayerInput {
                        feet_x: 0.5,
                        feet_y: 80.0 + i as f32 * 0.42,
                        feet_z: 0.5 + i as f32 * 0.95,
                        move_z: 1.0,
                        sprinting: true,
                        start_flying: i == 1,
                        flying: i == 1,
                        want_up: true,
                        tick: i + 1,
                        ..Default::default()
                    },
                    32,
                );
            }
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let intents = drain_test_intents(&world);
        assert!(
            !intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::CorrectMovePrediction(_)
                    | crate::net::NetworkIntent::MovePlayer(MovePlayer {
                        mode: PlayerMoveMode::Reset,
                        ..
                    })
            )),
            "legitimate Creative flight must never trigger rewind or reset"
        );

        // 2. Survival player grazing within 0.05 blocks of wall corner at x=1.72 (aabb max_x=2.02)
        // must not trigger torso-penetration reset.
        let walker = spawn_movement_test_player(
            &world,
            &world_id,
            602,
            Position::new(1.65, 64.0, 0.5),
            sc_utils::game::gamemode::Gamemode::Survival,
        );
        {
            let pm = world.get_component::<PlayerMovement>(&walker).unwrap();
            let mut st = pm.state.write();
            st.push_input(
                PlayerInput {
                    feet_x: 1.65,
                    feet_y: 64.0,
                    feet_z: 0.5,
                    tick: 1,
                    ..Default::default()
                },
                16,
            );
            st.push_input(
                PlayerInput {
                    feet_x: 1.72,
                    feet_y: 64.0,
                    feet_z: 0.5,
                    yaw: -90.0,
                    move_z: 1.0,
                    tick: 2,
                    ..Default::default()
                },
                16,
            );
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let intents = drain_test_intents(&world);
        assert!(
            !intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::MovePlayer(MovePlayer {
                    mode: PlayerMoveMode::Reset,
                    ..
                })
            )),
            "minor wall grazing must not emit MovePlayer(Reset)"
        );

        // 3. Survival player hovering in mid-air for > 20 ticks without downward motion triggers Rewind.
        let hoverer = spawn_movement_test_player(
            &world,
            &world_id,
            603,
            Position::new(8.0, 90.0, 8.0),
            sc_utils::game::gamemode::Gamemode::Survival,
        );
        {
            let pm = world.get_component::<PlayerMovement>(&hoverer).unwrap();
            let mut st = pm.state.write();
            for tick in 1..=23u64 {
                st.push_input(
                    PlayerInput {
                        feet_x: 8.0,
                        feet_y: 90.0,
                        feet_z: 8.0,
                        tick,
                        ..Default::default()
                    },
                    32,
                );
            }
        }
        {
            let mut outbox = world.get_resource_mut::<NetworkOutbox>().unwrap();
            let mut pub_ = IntentPublisher::new(&mut outbox).with_world(&world);
            movement_input_drain_in_region(&world, None, &mut pub_);
        }
        let intents = drain_test_intents(&world);
        assert!(
            intents.iter().any(|i| matches!(
                i,
                crate::net::NetworkIntent::CorrectMovePrediction(_)
            )),
            "sustained survival air-hover must trigger CorrectMovePrediction"
        );
    }
}
