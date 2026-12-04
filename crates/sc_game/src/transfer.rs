//! 跨世界/跨维度五阶段事务传送协调器（`TransferCoordinator`）。
//!
//! 5-stage transactional cross-world / cross-dimension transfer state machine:
//! `PreparingDestination` -> `SourceFenced` -> `AwaitingClientAck` ->
//! `StreamingTargetChunks` -> `Committed`.
//!
//! 硬不变量：
//! - Stage 1 异步准备目标出生区块与目标 `ProfileDomain` 快照，绝不跨 await 持锁；
//! - Stage 2 `SourceFenced` 关闭容器、清除状态、暂停旧 `ChunkView`、原子采集并入队保存来源 Profile
//!   （有界写队列满则 Fail-Closed 拒绝并保留源世界状态不变）；
//! - Stage 3 等待客户端 `DIMENSION_CHANGE_ACK`（经由 `DimensionChangeAckEvent`），超时或实例失效回滚围栏；
//! - Stage 4 仅在收到合法 ACK 后原子切换 `MinecraftWorldId` / `PlayerGameWorld` / `EntityLocation`、
//!   重设 `ChunkView` 订阅并原子交换 `PlayerProfile`，然后重同步全部客户端状态；
//! - Stage 5 目标落脚中心区块进入 `used_chunks` 后提交最终 `MovePlayer(Teleport)` 与回执。

use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use sc_ecs::entity::EntityId;
use sc_ecs::event::reader::ManualEventReader;
use sc_ecs::event::{Event, Events};
use sc_ecs::params::resource::ResMut;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_entity::motion::{Position, Rotation, Transform, Velocity};
use sc_entity::MinecraftEntityId;
use sc_utils::game::client::MinecraftClient;
use sc_world::chunk::ChunkPosition;
use sc_world::chunk_executor::{ChunkLoadOutcome, WorldChunkExecutor};
use sc_world::chunk_view::ChunkView;
use sc_world::dimension::{DimensionTypeId, ProfileDomainId, WorldGroupId, WorldInstanceId};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::ChunkKey;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::block::interaction::{force_close_open_container_with_outbox, BreakingState};
use crate::damage::Dead;
use crate::entity::visibility::fence_entity_visibility;
use crate::movement::PlayerMovement;
use crate::net::intent::player::PlayerMoveMode;
use crate::net::{
    AbortDimensionTransition, BeginDimensionTransition, FinishDimensionTransition, IntentPublisher,
    IntentReliability, MovePlayer, NetworkOutbox, ResyncInventory, SyncGamemode, SyncHealth,
    SyncHunger, SyncSpawnAndTime,
};
use crate::profile::{PlayerProfileSnapshot, PlayerProfileStore, ProfileStoreError};
use crate::world::{EntityLocation, GameWorldId, GameWorldMap, PlayerGameWorld};

// 传输事务调参集中在 `crate::config::transfer`；原路径通过 `pub use` 保留。
// Transfer tuning lives in `crate::config::transfer`; the old paths are
// preserved through `pub use`.
pub use crate::config::transfer::{
    MAX_ACK_WAIT_TICKS, MAX_CONCURRENT_TRANSFERS, MAX_PREPARE_TICKS, MAX_STREAM_BARRIER_TICKS,
};

/// 网络层解码客户端 `PlayerAction(DIMENSION_CHANGE_ACK)` 并结束同维跳板后发出。
#[derive(Event, Clone, Debug)]
pub struct DimensionChangeAckEvent {
    pub entity: EntityId,
    pub operation_id: u64,
    pub confirmed_wire_dimension: Option<i32>,
}

/// 跨世界/跨维度传送事务请求事件（由传送门、重生、命令 `/dimension` 等提交）。
#[derive(Event, Clone, Debug)]
pub struct TransferRequest {
    pub entity: EntityId,
    pub target_space_id: MinecraftWorldId,
    pub target_position: Position,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    pub respawn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferAbortReason {
    AlreadyInProgress,
    CapacityExceeded,
    DestinationUnavailable,
    InstanceStale,
    EntityGone,
    PlayerDead,
    ProfileLoadFailed(String),
    ProfileStoreBusy,
    OutboxBusy,
    ClientAckTimeout,
    ChunkPreloadTimeout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    Succeeded,
    Aborted(TransferAbortReason),
}

/// 传送事务终态回执（可由观测系统、传送门冷却或测试消费）。
#[derive(Event, Clone, Debug)]
pub struct TransferReceipt {
    pub operation_id: u64,
    pub entity: EntityId,
    pub target_space_id: MinecraftWorldId,
    pub outcome: TransferOutcome,
}

enum TransferStage {
    PreparingDestination {
        chunk_waiters: Vec<(ChunkKey, oneshot::Receiver<Arc<ChunkLoadOutcome>>)>,
        profile_rx: Option<std::sync::Mutex<Receiver<Result<PlayerProfileSnapshot, ProfileStoreError>>>>,
        prepared_profile: Option<PlayerProfileSnapshot>,
        ticks_elapsed: u32,
    },
    AwaitingClientAck {
        prepared_profile: Option<PlayerProfileSnapshot>,
        ticks_elapsed: u32,
    },
    StreamingTargetChunks {
        center_key: ChunkKey,
        ticks_elapsed: u32,
    },
}

struct ActiveTransfer {
    operation_id: u64,
    entity: EntityId,
    player_uuid: Uuid,
    runtime_id: u64,
    source_space_id: MinecraftWorldId,
    source_instance_id: WorldInstanceId,
    source_domain: ProfileDomainId,
    source_wire_dim: i32,
    target_space_id: MinecraftWorldId,
    target_instance_id: WorldInstanceId,
    target_game_world_id: GameWorldId,
    target_world_group: WorldGroupId,
    target_dim_type: DimensionTypeId,
    target_domain: ProfileDomainId,
    target_wire_dim: i32,
    target_storage_dim: i32,
    target_position: Position,
    yaw: f32,
    pitch: f32,
    respawn: bool,
    needs_profile_swap: bool,
    needs_wire_dimension_change: bool,
    needs_transit_bounce: bool,
    stage: TransferStage,
}

/// 跨维度传输协调器（ECS 资源，单主根协调状态机）。
#[derive(Resource)]
pub struct TransferCoordinator {
    next_operation_id: u64,
    active: HashMap<EntityId, ActiveTransfer>,
    request_reader: ManualEventReader<TransferRequest>,
    ack_reader: ManualEventReader<DimensionChangeAckEvent>,
    completed_operations: u64,
    aborted_operations: u64,
}

impl Default for TransferCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl TransferCoordinator {
    pub fn is_transferring(&self, entity: &EntityId) -> bool {
        self.active.contains_key(entity)
    }
    pub fn new() -> Self {
        Self {
            next_operation_id: 1,
            active: HashMap::new(),
            request_reader: ManualEventReader::default(),
            ack_reader: ManualEventReader::default(),
            completed_operations: 0,
            aborted_operations: 0,
        }
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn active_operation_id(&self, entity: &EntityId) -> Option<u64> {
        self.active.get(entity).map(|t| t.operation_id)
    }

    pub fn stats(&self) -> (usize, u64, u64) {
        (
            self.active.len(),
            self.completed_operations,
            self.aborted_operations,
        )
    }

    fn alloc_op_id(&mut self) -> u64 {
        let id = self.next_operation_id;
        self.next_operation_id = self.next_operation_id.wrapping_add(1).max(1);
        id
    }
}

/// 驱动跨维度五阶段事务的系统（在 `Update` 调度阶段运行）。
pub fn transfer_tick(
    world: World,
    mut coordinator: ResMut<TransferCoordinator>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    let coord = &mut *coordinator;
    // 1) Collect ACKs delivered this tick into lookup map by (entity, operation_id).
    let mut ack_map: HashMap<(EntityId, u64), Option<i32>> = HashMap::new();
    if let Some(ack_events) = world.get_resource::<Events<DimensionChangeAckEvent>>() {
        for ack in coord.ack_reader.read(&ack_events) {
            ack_map.insert((ack.entity, ack.operation_id), ack.confirmed_wire_dimension);
        }
    }

    // 2) Admit new TransferRequest events (fail-closed on capacity / invalid destination / duplicate).
    let pending_requests: Vec<TransferRequest> = world
        .get_resource::<Events<TransferRequest>>()
        .map(|req_events| coord.request_reader.read(&req_events).cloned().collect())
        .unwrap_or_default();
    for req in pending_requests {
        admit_request(&world, coord, req);
    }

    if coord.active.is_empty() {
        return;
    }

    let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
    let entity_keys: Vec<EntityId> = coord.active.keys().copied().collect();

    for entity in entity_keys {
        let Some(mut tx) = coord.active.remove(&entity) else {
            continue;
        };

        // Validate entity still exists and target WorldInstanceId has not gone stale.
        let Some((cur_space_id, cur_instance_id, target_valid, is_dead, has_client)) =
            validate_live_instances(&world, &tx)
        else {
            abort_transfer(
                &world,
                coord,
                &mut publisher,
                tx,
                TransferAbortReason::EntityGone,
            );
            continue;
        };
        if !has_client {
            abort_transfer(
                &world,
                coord,
                &mut publisher,
                tx,
                TransferAbortReason::EntityGone,
            );
            continue;
        }
        if is_dead && !tx.respawn {
            abort_transfer(
                &world,
                coord,
                &mut publisher,
                tx,
                TransferAbortReason::PlayerDead,
            );
            continue;
        }
        if !target_valid {
            abort_transfer(
                &world,
                coord,
                &mut publisher,
                tx,
                TransferAbortReason::InstanceStale,
            );
            continue;
        }

        match &mut tx.stage {
            TransferStage::PreparingDestination { .. } | TransferStage::AwaitingClientAck { .. } => {
                if cur_space_id != tx.source_space_id || cur_instance_id != tx.source_instance_id {
                    abort_transfer(
                        &world,
                        coord,
                        &mut publisher,
                        tx,
                        TransferAbortReason::InstanceStale,
                    );
                    continue;
                }
            }
            TransferStage::StreamingTargetChunks { .. } => {
                if cur_space_id != tx.target_space_id || cur_instance_id != tx.target_instance_id {
                    abort_transfer(
                        &world,
                        coord,
                        &mut publisher,
                        tx,
                        TransferAbortReason::InstanceStale,
                    );
                    continue;
                }
            }
        }

        let next_state = advance_transfer(&world, &mut tx, &mut ack_map, &mut publisher);
        match next_state {
            AdvanceOutcome::KeepGoing => {
                coord.active.insert(entity, tx);
            }
            AdvanceOutcome::Completed => {
                coord.completed_operations = coord.completed_operations.saturating_add(1);
                world.send_event(TransferReceipt {
                    operation_id: tx.operation_id,
                    entity: tx.entity,
                    target_space_id: tx.target_space_id,
                    outcome: TransferOutcome::Succeeded,
                });
            }
            AdvanceOutcome::Aborted(reason) => {
                abort_transfer(&world, coord, &mut publisher, tx, reason);
            }
        }
    }
}

enum AdvanceOutcome {
    KeepGoing,
    Completed,
    Aborted(TransferAbortReason),
}

fn admit_request(
    world: &World,
    coordinator: &mut TransferCoordinator,
    req: TransferRequest,
) {
    let op_id = coordinator.alloc_op_id();
    let fail = |reason: TransferAbortReason, coord: &mut TransferCoordinator| {
        coord.aborted_operations = coord.aborted_operations.saturating_add(1);
        world.send_event(TransferReceipt {
            operation_id: op_id,
            entity: req.entity,
            target_space_id: req.target_space_id.clone(),
            outcome: TransferOutcome::Aborted(reason),
        });
    };

    if coordinator.active.contains_key(&req.entity) {
        fail(TransferAbortReason::AlreadyInProgress, coordinator);
        return;
    }
    if coordinator.active.len() >= MAX_CONCURRENT_TRANSFERS {
        fail(TransferAbortReason::CapacityExceeded, coordinator);
        return;
    }

    let (
        Some(client),
        Some(mc_id),
        Some(src_world_id),
        Some(manager),
        Some(game_map),
    ) = (
        world.get_component::<MinecraftClient>(&req.entity),
        world.get_component::<MinecraftEntityId>(&req.entity),
        world.get_component::<MinecraftWorldId>(&req.entity),
        world.get_resource::<MinecraftWorldManager>(),
        world.get_resource::<GameWorldMap>(),
    ) else {
        fail(TransferAbortReason::EntityGone, coordinator);
        return;
    };

    if world.get_component::<Dead>(&req.entity).is_some_and(|d| d.0) && !req.respawn {
        fail(TransferAbortReason::PlayerDead, coordinator);
        return;
    }

    let Some(src_world) = manager.get_world(src_world_id.as_ref()) else {
        fail(TransferAbortReason::InstanceStale, coordinator);
        return;
    };
    let Some(dst_world) = manager.get_world(&req.target_space_id) else {
        fail(TransferAbortReason::DestinationUnavailable, coordinator);
        return;
    };
    let Some(target_game_world_id) = game_map.find_by_world(&req.target_space_id) else {
        fail(TransferAbortReason::DestinationUnavailable, coordinator);
        return;
    };

    let (min_y, max_y) = dst_world.vertical_bounds();
    if !req.target_position.y.is_finite()
        || !req.target_position.x.is_finite()
        || !req.target_position.z.is_finite()
    {
        fail(TransferAbortReason::DestinationUnavailable, coordinator);
        return;
    }
    let clamped_pos = Position::new(
        req.target_position.x,
        req.target_position.y.clamp(min_y as f32 + 1.0, (max_y - 2).max(min_y + 1) as f32),
        req.target_position.z,
    );

    let client_data = client.data.read();
    let player_uuid = client_data.uuid;
    let default_gamemode = client_data.gamemode;
    drop(client_data);

    let (default_yaw, default_pitch) = world
        .get_component::<Transform>(&req.entity)
        .map(|t| {
            let r = t.inner.read().rotation;
            (r.yaw, r.pitch)
        })
        .unwrap_or((0.0, 0.0));

    let source_domain = manager.profile_domain_of(src_world_id.as_ref());
    let target_domain = manager.profile_domain_of(&req.target_space_id);
    let needs_profile_swap = source_domain != target_domain;

    let same_space = *src_world_id.as_ref() == req.target_space_id;
    let src_wire = src_world.wire_dimension_id();
    let dst_wire = dst_world.wire_dimension_id();
    let needs_wire_dimension_change = !same_space;
    let needs_transit_bounce = !same_space && src_wire == dst_wire;

    // Submit non-blocking Stage 1 chunk preload for destination landing column.
    let center_pos = ChunkPosition::from_world(
        clamped_pos.x.floor() as i32,
        clamped_pos.z.floor() as i32,
    );
    let center_key = dst_world.chunk_key(center_pos);
    let mut chunk_waiters = Vec::new();
    if dst_world.chunk_provider.cached_chunk(center_key).is_none() {
        if let Some(executor) = world.get_resource::<WorldChunkExecutor>() {
            match executor.try_submit(
                dst_world.world_id.clone(),
                dst_world.chunk_provider.clone(),
                center_key,
                min_y,
                max_y,
            ) {
                Ok(rx) => chunk_waiters.push((center_key, rx)),
                Err(err) => {
                    log::warn!("[transfer] chunk preload submit refused: {err}");
                    fail(TransferAbortReason::CapacityExceeded, coordinator);
                    return;
                }
            }
        }
    }

    // Submit non-blocking Stage 1 profile load when crossing ProfileDomain boundaries.
    let mut profile_rx = None;
    let mut prepared_profile = None;
    if needs_profile_swap {
        if let Some(store) = world.get_resource::<PlayerProfileStore>() {
            if let Some(cached) = store.try_get_cached(player_uuid, &target_domain) {
                prepared_profile = Some(cached);
            } else {
                match store.try_submit_load(player_uuid, &target_domain, default_gamemode) {
                    Ok(rx) => profile_rx = Some(std::sync::Mutex::new(rx)),
                    Err(_) => {
                        fail(TransferAbortReason::ProfileStoreBusy, coordinator);
                        return;
                    }
                }
            }
        } else {
            prepared_profile = Some(PlayerProfileSnapshot::default_for(default_gamemode));
        }
    }

    coordinator.active.insert(
        req.entity,
        ActiveTransfer {
            operation_id: op_id,
            entity: req.entity,
            player_uuid,
            runtime_id: mc_id.0,
            source_space_id: src_world.world_id.clone(),
            source_instance_id: src_world.instance_id,
            source_domain,
            source_wire_dim: src_wire,
            target_space_id: dst_world.world_id.clone(),
            target_instance_id: dst_world.instance_id,
            target_game_world_id,
            target_world_group: dst_world.group_id,
            target_dim_type: dst_world.dimension_type.type_id,
            target_domain,
            target_wire_dim: dst_wire,
            target_storage_dim: dst_world.storage_dimension_id(),
            target_position: clamped_pos,
            yaw: req.yaw.unwrap_or(default_yaw),
            pitch: req.pitch.unwrap_or(default_pitch),
            respawn: req.respawn,
            needs_profile_swap,
            needs_wire_dimension_change,
            needs_transit_bounce,
            stage: TransferStage::PreparingDestination {
                chunk_waiters,
                profile_rx,
                prepared_profile,
                ticks_elapsed: 0,
            },
        },
    );
}

fn validate_live_instances(
    world: &World,
    tx: &ActiveTransfer,
) -> Option<(MinecraftWorldId, WorldInstanceId, bool, bool, bool)> {
    let cur_space_id = world
        .get_component::<MinecraftWorldId>(&tx.entity)?
        .as_ref()
        .clone();
    let manager = world.get_resource::<MinecraftWorldManager>()?;
    let cur_world = manager.get_world(&cur_space_id)?;
    let target_valid = manager
        .get_world(&tx.target_space_id)
        .is_some_and(|dst| dst.instance_id == tx.target_instance_id);
    let is_dead = world.get_component::<Dead>(&tx.entity).is_some_and(|d| d.0);
    let has_client = world.get_component::<MinecraftClient>(&tx.entity).is_some();
    Some((
        cur_space_id,
        cur_world.instance_id,
        target_valid,
        is_dead,
        has_client,
    ))
}

fn advance_transfer(
    world: &World,
    tx: &mut ActiveTransfer,
    ack_map: &mut HashMap<(EntityId, u64), Option<i32>>,
    publisher: &mut IntentPublisher<'_>,
) -> AdvanceOutcome {
    match &mut tx.stage {
        TransferStage::PreparingDestination {
            chunk_waiters,
            profile_rx,
            prepared_profile,
            ticks_elapsed,
        } => {
            *ticks_elapsed = ticks_elapsed.saturating_add(1);
            if *ticks_elapsed > MAX_PREPARE_TICKS {
                return AdvanceOutcome::Aborted(TransferAbortReason::ChunkPreloadTimeout);
            }

            if let Some(rx_mutex) = profile_rx.take() {
                let try_res = rx_mutex
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .try_recv();
                match try_res {
                    Ok(Ok(snap)) => *prepared_profile = Some(snap),
                    Ok(Err(e)) => {
                        return AdvanceOutcome::Aborted(TransferAbortReason::ProfileLoadFailed(
                            e.to_string(),
                        ))
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        *profile_rx = Some(rx_mutex);
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return AdvanceOutcome::Aborted(TransferAbortReason::ProfileLoadFailed(
                            "profile loader disconnected".to_string(),
                        ));
                    }
                }
            }

            let mut remaining = Vec::with_capacity(chunk_waiters.len());
            for (key, mut rx) in chunk_waiters.drain(..) {
                match rx.try_recv() {
                    Ok(outcome) => match outcome.as_ref() {
                        Ok(_) => {}
                        Err(err) => {
                            return AdvanceOutcome::Aborted(
                                TransferAbortReason::ProfileLoadFailed(format!(
                                    "destination chunk {key:?} load failed: {err}"
                                )),
                            );
                        }
                    },
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                        remaining.push((key, rx));
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        return AdvanceOutcome::Aborted(TransferAbortReason::DestinationUnavailable);
                    }
                }
            }
            *chunk_waiters = remaining;

            let profile_done = !tx.needs_profile_swap || prepared_profile.is_some();
            if !chunk_waiters.is_empty() || !profile_done {
                return AdvanceOutcome::KeepGoing;
            }

            let ready_profile = prepared_profile.take();
            enter_source_fenced(world, tx, ready_profile, publisher)
        }
        TransferStage::AwaitingClientAck {
            prepared_profile,
            ticks_elapsed,
        } => {
            if ack_map.remove(&(tx.entity, tx.operation_id)).is_some() {
                let ready_profile = prepared_profile.take();
                return commit_world_switch_and_stream(world, tx, ready_profile, publisher);
            }
            *ticks_elapsed = ticks_elapsed.saturating_add(1);
            if *ticks_elapsed >= MAX_ACK_WAIT_TICKS {
                return AdvanceOutcome::Aborted(TransferAbortReason::ClientAckTimeout);
            }
            AdvanceOutcome::KeepGoing
        }
        TransferStage::StreamingTargetChunks {
            center_key,
            ticks_elapsed,
        } => {
            *ticks_elapsed = ticks_elapsed.saturating_add(1);
            let chunks_ready = world.get_component::<ChunkView>(&tx.entity).is_none_or(|view| {
                let data = view.read();
                let min_ready = if data.radius <= 0 { 1 } else { 9 };
                data.used_chunks.contains(center_key) && data.used_chunks.len() >= min_ready
            });
            if !chunks_ready && *ticks_elapsed < MAX_STREAM_BARRIER_TICKS {
                return AdvanceOutcome::KeepGoing;
            }
            if !publisher.admits(IntentReliability::ReliableFact) {
                return AdvanceOutcome::KeepGoing;
            }
            if let Some(movement) = world.get_component::<PlayerMovement>(&tx.entity) {
                let mut state = movement.state.write();
                state.teleport_position = None;
                state.teleport_ticks = 0;
                state.last_position = Some(tx.target_position);
            }
            if tx.needs_wire_dimension_change {
                publisher.publish(FinishDimensionTransition {
                    entity_id: tx.runtime_id,
                    operation_id: tx.operation_id,
                });
            }
            let base_offset = world
                .get_component::<sc_entity::motion::PhysicsBody>(&tx.entity)
                .map(|p| p.base_offset)
                .unwrap_or(1.62);
            publisher.publish(MovePlayer {
                entity_id: tx.runtime_id,
                x: tx.target_position.x,
                y: tx.target_position.y + base_offset,
                z: tx.target_position.z,
                pitch: tx.pitch,
                yaw: tx.yaw,
                head_yaw: tx.yaw,
                mode: PlayerMoveMode::Teleport,
                on_ground: true,
            });
            attach_region_at_position(
                world,
                &tx.entity,
                &tx.target_space_id,
                tx.target_position.x,
                tx.target_position.z,
            );
            AdvanceOutcome::Completed
        }
    }
}

fn enter_source_fenced(
    world: &World,
    tx: &mut ActiveTransfer,
    prepared_profile: Option<PlayerProfileSnapshot>,
    publisher: &mut IntentPublisher<'_>,
) -> AdvanceOutcome {
    if tx.needs_wire_dimension_change && !publisher.admits(IntentReliability::ReliableFact) {
        return AdvanceOutcome::Aborted(TransferAbortReason::OutboxBusy);
    }

    // 1) Snapshot & enqueue source ProfileDomain writeback FIRST (fail-closed before mutating source state!).
    if tx.needs_profile_swap {
        if let Some(store) = world.get_resource::<PlayerProfileStore>() {
            if let Some(source_snapshot) = PlayerProfileSnapshot::capture(world, &tx.entity) {
                if let Err(err) =
                    store.try_enqueue_save(tx.player_uuid, &tx.source_domain, source_snapshot)
                {
                    log::warn!("[transfer] profile save refused ({err}); aborting transfer safely");
                    return AdvanceOutcome::Aborted(TransferAbortReason::ProfileStoreBusy);
                }
            }
        }
    }

    // 2) Close open containers & cancel transient interaction/motion state cleanly.
    force_close_open_container_with_outbox(world, tx.entity, publisher.outbox_mut());
    world.remove_component::<BreakingState>(&tx.entity);
    if let Some(transform) = world.get_component::<Transform>(&tx.entity) {
        let mut t = transform.inner.write();
        t.velocity = Velocity::new(0.0, 0.0, 0.0);
    }
    if let Some(movement) = world.get_component::<PlayerMovement>(&tx.entity) {
        let mut state = movement.state.write();
        state.teleport_position = None;
        state.teleport_ticks = 0;
    }

    // 3) Detach source visibility, fence active region ownership, and suspend old ChunkView stream.
    crate::region::fence_entity_region(world, &tx.entity);
    world.remove_component::<crate::region::Migrating<crate::region::RegionId>>(&tx.entity);
    fence_entity_visibility(world, &tx.entity, publisher);
    if let Some(view) = world.get_component::<ChunkView>(&tx.entity) {
        view.set_paused(true);
    }

    // 4) Switch wire dimension (with automatic transit bounce when same wire dim across groups).
    //
    // In Bedrock Edition (1.18+ / 1.26.40), after receiving `ChangeDimension` for a direct
    // cross-dimension change (`!needs_transit_bounce`), the client enters the loading screen
    // and waits for the server to stream the NEW dimension's `NetworkChunkPublisherUpdate`
    // and `LevelChunk` packets BEFORE sending `PlayerAction(DIMENSION_CHANGE_ACK)`.
    // Pausing `ChunkView` until `DIMENSION_CHANGE_ACK` deadlocks the client; therefore direct
    // cross-dimension transfers commit world ownership & begin streaming destination chunks
    // immediately after queuing `ChangeDimension`. Only same-wire-dimension bounce transfers
    // wait in `AwaitingClientAck` for the intermediate bounce handshake.
    if tx.needs_wire_dimension_change {
        publisher.publish(BeginDimensionTransition {
            entity_id: tx.runtime_id,
            operation_id: tx.operation_id,
            from_wire_dimension: tx.source_wire_dim,
            to_wire_dimension: tx.target_wire_dim,
            target_x: tx.target_position.x,
            target_y: tx.target_position.y,
            target_z: tx.target_position.z,
            needs_transit_bounce: tx.needs_transit_bounce,
            respawn: tx.respawn,
        });
        if tx.needs_transit_bounce {
            tx.stage = TransferStage::AwaitingClientAck {
                prepared_profile,
                ticks_elapsed: 0,
            };
            return AdvanceOutcome::KeepGoing;
        }
    }

    commit_world_switch_and_stream(world, tx, prepared_profile, publisher)
}

fn commit_world_switch_and_stream(
    world: &World,
    tx: &mut ActiveTransfer,
    prepared_profile: Option<PlayerProfileSnapshot>,
    publisher: &mut IntentPublisher<'_>,
) -> AdvanceOutcome {
    // 1) Atomic world ownership switch (MinecraftWorldId + PlayerGameWorld + EntityLocation).
    world.remove_component::<MinecraftWorldId>(&tx.entity);
    world.add_component(&tx.entity, tx.target_space_id.clone());
    world.remove_component::<PlayerGameWorld>(&tx.entity);
    world.add_component(&tx.entity, PlayerGameWorld(tx.target_game_world_id));
    world.remove_component::<EntityLocation>(&tx.entity);
    world.add_component(
        &tx.entity,
        EntityLocation {
            world_group: tx.target_world_group,
            dimension_type: tx.target_dim_type,
            wire_dimension: tx.target_wire_dim,
            storage_dimension: tx.target_storage_dim,
            space_id: tx.target_space_id.clone(),
            instance_id: tx.target_instance_id,
            game_world_id: tx.target_game_world_id,
        },
    );

    // 2) Clear Dead if respawn transfer + move Transform / clear velocity.
    if tx.respawn {
        world.remove_component::<Dead>(&tx.entity);
    }
    if let Some(transform) = world.get_component::<Transform>(&tx.entity) {
        let mut t = transform.inner.write();
        t.position = tx.target_position;
        t.velocity = Velocity::new(0.0, 0.0, 0.0);
        t.on_ground = true;
        t.rotation = Rotation {
            yaw: tx.yaw,
            pitch: tx.pitch,
            head_yaw: tx.yaw,
        };
    }
    if let Some(client) = world.get_component::<MinecraftClient>(&tx.entity) {
        client.data.write().position = sc_utils::game::structs::position::MinecraftPosition {
            x: tx.target_position.x,
            y: tx.target_position.y,
            z: tx.target_position.z,
        };
    }

    // 3) Atomic ProfileDomain swap after ACK commit point (zero partial duplication on Stage 2/3 aborts).
    if tx.needs_profile_swap {
        if let Some(snap) = prepared_profile {
            log::debug!(
                "[transfer] op={} swapped profile domain '{}' -> '{}'",
                tx.operation_id,
                tx.source_domain.0,
                tx.target_domain.0
            );
            snap.apply(world, &tx.entity);
            publisher.publish(ResyncInventory {
                entity_id: tx.runtime_id,
            });
            publisher.publish(SyncHealth {
                entity_id: tx.runtime_id,
            });
            publisher.publish(SyncHunger {
                entity_id: tx.runtime_id,
            });
            publisher.publish(SyncGamemode {
                entity_id: tx.runtime_id,
                gamemode: snap.parsed_gamemode().to_i32(),
            });
        }
    }

    // 4) Sync destination spawn/time/difficulty metadata cleanly.
    if let Some(manager) = world.get_resource::<MinecraftWorldManager>() {
        if let Some(dst) = manager.get_world(&tx.target_space_id) {
            publisher.publish(SyncSpawnAndTime {
                entity_id: tx.runtime_id,
                wire_dimension: tx.target_wire_dim,
                spawn_x: dst.world_data.spawn_x,
                spawn_y: dst.world_data.spawn_y,
                spawn_z: dst.world_data.spawn_z,
                time: dst.world_data.time as i32,
                difficulty: dst.world_data.difficulty.to_i32(),
            });
        }
    }

    // 5) Reset ChunkView to target space.
    // When a direct wire `ChangeDimension` was just queued in `NetworkOutbox` (which flushes in
    // `Last`, AFTER `SCChunkReorder`/`SCChunkSend` in the current tick), keep `ChunkView` paused
    // until `sc_network::outbox` actually writes `ChangeDimension` + `NetworkChunkPublisherUpdate`
    // to the wire, preventing `NetworkChunkPublisherUpdate` / `LevelChunk` from racing ahead of
    // `ChangeDimension` and leaving the client with an unset chunk publisher (blank void).
    let target_chunk = ChunkPosition::from_world(
        tx.target_position.x.floor() as i32,
        tx.target_position.z.floor() as i32,
    );
    let center_key = ChunkKey::new(tx.target_storage_dim, target_chunk);
    if let Some(view) = world.get_component::<ChunkView>(&tx.entity) {
        let radius = view.read().radius;
        view.reset_subscription_with_wire(
            tx.target_space_id.clone(),
            tx.target_storage_dim,
            tx.target_wire_dim,
            radius,
            target_chunk,
        );
        if tx.needs_wire_dimension_change && !tx.needs_transit_bounce {
            view.set_paused(true);
        }
    }

    tx.stage = TransferStage::StreamingTargetChunks {
        center_key,
        ticks_elapsed: 0,
    };
    AdvanceOutcome::KeepGoing
}

fn abort_transfer(
    world: &World,
    coordinator: &mut TransferCoordinator,
    publisher: &mut IntentPublisher<'_>,
    tx: ActiveTransfer,
    reason: TransferAbortReason,
) {
    if let Some(view) = world.get_component::<ChunkView>(&tx.entity) {
        if view.is_paused() {
            view.set_paused(false);
        }
    }
    if let (Some(wid), Some(tf)) = (
        world.get_component::<MinecraftWorldId>(&tx.entity),
        world.get_component::<Transform>(&tx.entity),
    ) {
        let pos = tf.inner.read().position;
        attach_region_at_position(world, &tx.entity, wid.as_ref(), pos.x, pos.z);
    }
    if publisher.admits(IntentReliability::ReliableFact) {
        publisher.publish(AbortDimensionTransition {
            entity_id: tx.runtime_id,
            operation_id: tx.operation_id,
        });
    }
    coordinator.aborted_operations = coordinator.aborted_operations.saturating_add(1);
    world.send_event(TransferReceipt {
        operation_id: tx.operation_id,
        entity: tx.entity,
        target_space_id: tx.target_space_id,
        outcome: TransferOutcome::Aborted(reason),
    });
}

fn attach_region_at_position(
    world: &World,
    entity: &EntityId,
    space_id: &MinecraftWorldId,
    x: f32,
    z: f32,
) {
    if let Some(map) = world.get_resource::<GameWorldMap>() {
        if let Some(gw_id) = map.find_by_world(space_id) {
            let region = crate::region::region_of_world_pos(gw_id, x, z);
            crate::region::ensure_entity_region(world, entity, region);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use sc_block::position::BlockPosition;
    use sc_ecs::app::App;
    use sc_ecs::event::EnumEvents;
    use sc_ecs::params::event::EventReader;
    use sc_ecs::schedule::{PostUpdate, Update};
    use sc_item::{ItemStack, PlayerInventory};
    use sc_packloader::definitions::attribute::{EntityAttribute, EntityAttributes};
    use sc_utils::components::DisplayName;
    use sc_utils::game::difficulty::Difficulty;
    use sc_utils::game::gamemode::Gamemode;
    use sc_utils::world::client_data::MinecraftClientData;
    use sc_utils::world::data::MinecraftWorldData;
    use sc_utils::world::r#type::WorldType;
    use sc_world::dimension::DimensionRegistrySnapshot;
    use sc_world::manager::WorldGroupPolicy;
    use sc_world::storage::{EmptyWorldStorage, WorldChunkProvider};
    use sc_world::world::MinecraftWorld;

    use crate::inventory::container::ContainerOpen;
    use crate::net::NetworkIntent;
    use crate::profile::SavedItemSlot;
    use crate::world::{GameWorldEntry, WorldHub};

    #[derive(Resource, Default)]
    struct CollectedReceipts(Vec<TransferReceipt>);

    fn collect_receipts(
        mut reader: EventReader<TransferReceipt>,
        mut out: ResMut<CollectedReceipts>,
    ) {
        for r in reader.read() {
            out.0.push(r.clone());
        }
    }

    fn policy_with_domain(name: &str) -> WorldGroupPolicy {
        WorldGroupPolicy {
            profile_domain: ProfileDomainId::new(name),
            ..Default::default()
        }
    }

    fn make_world(world_type: WorldType, name: &str, spawn: (i32, i32, i32)) -> MinecraftWorld {
        let mut data = MinecraftWorldData::default();
        data.world_type = Some(world_type);
        data.difficulty = Difficulty::Normal;
        data.spawn_x = spawn.0;
        data.spawn_y = spawn.1;
        data.spawn_z = spawn.2;
        let provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
        MinecraftWorld::new(
            MinecraftWorldId::random(),
            name.to_string(),
            PathBuf::new(),
            data,
            provider,
        )
    }

    fn make_test_app(profile_store: PlayerProfileStore) -> App {
        let app = App::new();
        crate::plugin::GameEvents::add_events(&app);
        app.insert_resource(WorldHub::default())
            .insert_resource(GameWorldMap::default())
            .insert_resource(NetworkOutbox::default())
            .insert_resource(crate::entity::visibility::ChunkEntityIndex::default())
            .insert_resource(crate::inventory::crafting::SharedRecipeRegistry::default())
            .insert_resource(profile_store)
            .insert_resource(TransferCoordinator::default())
            .insert_resource(CollectedReceipts::default())
            .add_systems(Update, transfer_tick)
            .add_systems(PostUpdate, collect_receipts);
        // Advance past first_run (Startup) so subsequent app.update() calls execute Update/PostUpdate.
        app.update();
        app
    }

    fn mount_world(
        manager: &mut MinecraftWorldManager,
        game_map: &mut GameWorldMap,
        group: WorldGroupId,
        reg: &DimensionRegistrySnapshot,
        dim_ident: &str,
        world_type: WorldType,
        game_world_id: GameWorldId,
        spawn: (i32, i32, i32),
    ) -> MinecraftWorldId {
        let dim = reg.by_identifier(dim_ident).expect("dim in snapshot").clone();
        let mc_world = make_world(world_type.clone(), dim_ident, spawn);
        let id = manager.push_world_in_group(group, world_type, mc_world);
        assert!(manager.rebind_world_dimension(&id, group, dim));
        let w = manager.get_world(&id).unwrap();
        game_map.insert(game_world_id, GameWorldEntry::from_world(w));
        id
    }

    fn spawn_transfer_player(
        world: &World,
        manager: &MinecraftWorldManager,
        space_id: &MinecraftWorldId,
        game_world_id: GameWorldId,
        uuid: Uuid,
        gamemode: Gamemode,
    ) -> EntityId {
        let mc_world = manager.get_world(space_id).expect("spawn world");
        let entity = world.spawn(DisplayName("transfer-tester".to_string()));
        world.add_component(&entity, space_id.clone());
        world.add_component(&entity, PlayerGameWorld(game_world_id));
        world.add_component(
            &entity,
            EntityLocation::from_world(mc_world, game_world_id),
        );
        world.add_component(&entity, MinecraftEntityId(42));
        world.add_component(
            &entity,
            MinecraftClient::new(
                entity,
                world.clone(),
                MinecraftClientData {
                    display_name: "transfer-tester".into(),
                    uuid,
                    gamemode,
                    ..Default::default()
                },
            ),
        );
        world.add_component(
            &entity,
            Transform::new(Position::new(100.0, 70.0, 200.0), Rotation::default()),
        );
        world.add_component(&entity, PlayerMovement::default());
        world.add_component(&entity, PlayerInventory::new(36));
        let mut attrs = HashMap::new();
        let mk = |cur: f32, max: f32| EntityAttribute {
            min_value: 0.0,
            max_value: max,
            default_min_value: 0.0,
            default_max_value: max,
            default_value: cur,
            current_value: cur,
            should_send: true,
        };
        attrs.insert(EntityAttributes::MAX_HEALTH.to_string(), mk(18.0, 20.0));
        attrs.insert(EntityAttributes::MAX_HUNGER.to_string(), mk(16.0, 20.0));
        attrs.insert(EntityAttributes::SATURATION.to_string(), mk(4.0, 20.0));
        attrs.insert(EntityAttributes::EXHAUSTION.to_string(), mk(0.5, 40.0));
        world.add_component(&entity, EntityAttributes::from_map(attrs));
        world.add_component(
            &entity,
            ChunkView::new_with_wire(
                space_id.clone(),
                mc_world.storage_dimension_id(),
                mc_world.wire_dimension_id(),
                4,
                ChunkPosition::new(6, 12),
            ),
        );
        entity
    }

    #[test]
    fn five_stage_overworld_to_nether_happy_path() {
        let store = PlayerProfileStore::in_memory(8, 8).unwrap();
        let app = make_test_app(store);
        let reg = DimensionRegistrySnapshot::vanilla_builtin();
        let mut manager = MinecraftWorldManager::new();
        let ow_group = WorldGroupId::from_group_name("survival");
        manager.ensure_group(
            ow_group,
            "survival",
            PathBuf::new(),
            policy_with_domain("survival"),
            true,
        );
        let ow_id;
        let nether_id;
        {
            let world = app.world();
            let mut game_map = world.get_resource_mut::<GameWorldMap>().unwrap();
            ow_id = mount_world(
                &mut manager,
                &mut game_map,
                ow_group,
                &reg,
                "minecraft:overworld",
                WorldType::Overworld,
                GameWorldId(0),
                (0, 64, 0),
            );
            nether_id = mount_world(
                &mut manager,
                &mut game_map,
                ow_group,
                &reg,
                "minecraft:the_nether",
                WorldType::TheNether,
                GameWorldId(1),
                (0, 64, 0),
            );
        }
        // Cache target chunk so Stage 1 preload finishes immediately without WorldChunkExecutor.
        let target_key = ChunkKey::new(1, ChunkPosition::new(0, 1));
        manager
            .get_world(&nether_id)
            .unwrap()
            .chunk_provider
            .insert_empty_chunk(target_key, 0, 128)
            .unwrap();
        app.insert_resource(manager);

        let entity = {
            let world = app.world();
            let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
            spawn_transfer_player(
                world,
                &mgr,
                &ow_id,
                GameWorldId(0),
                Uuid::new_v4(),
                Gamemode::Survival,
            )
        };
        app.world().add_component(&entity, ContainerOpen::player_inventory());
        app.world().add_component(
            &entity,
            BreakingState {
                position: Some(BlockPosition { x: 1, y: 64, z: 1 }),
                face: 0,
                ..Default::default()
            },
        );

        app.world().send_event(TransferRequest {
            entity,
            target_space_id: nether_id.clone(),
            target_position: Position::new(12.5, 64.0, 25.0),
            yaw: Some(90.0),
            pitch: Some(15.0),
            respawn: false,
        });

        // Tick 1: Direct cross-dimension transfer (0 -> 1) closes container, clears BreakingState,
        // emits BeginDimensionTransition(from=0 -> to=1), AND immediately switches ChunkView to
        // Nether so destination chunks stream without deadlocking the Bedrock loading screen.
        app.update();

        assert!(app.world().get_component::<ContainerOpen>(&entity).is_none());
        assert!(app.world().get_component::<BreakingState>(&entity).is_none());
        let op_id = {
            let mut outbox = app.world().get_resource_mut::<NetworkOutbox>().unwrap();
            let intents = outbox.drain();
            let begin = intents
                .iter()
                .find_map(|intent| match intent {
                    NetworkIntent::BeginDimensionTransition(b) => Some(b.clone()),
                    _ => None,
                })
                .expect("BeginDimensionTransition intent");
            assert_eq!(begin.from_wire_dimension, 0);
            assert_eq!(begin.to_wire_dimension, 1);
            assert!(!begin.needs_transit_bounce);
            begin.operation_id
        };

        assert_eq!(
            *app.world().get_component::<MinecraftWorldId>(&entity).unwrap(),
            nether_id
        );
        assert_eq!(
            app.world().get_component::<PlayerGameWorld>(&entity).unwrap().0,
            GameWorldId(1)
        );
        let loc = app.world().get_component::<EntityLocation>(&entity).unwrap();
        assert_eq!(loc.wire_dimension, 1);
        assert_eq!(loc.storage_dimension, 1);
        let view = app.world().get_component::<ChunkView>(&entity).unwrap();
        assert!(
            view.is_paused(),
            "ChunkView stays paused until outbox writes ChangeDimension + NetworkChunkPublisherUpdate"
        );
        assert_eq!(view.read().world_id, nether_id);

        // Simulate outbox resuming ChunkView after ChangeDimension + NetworkChunkPublisherUpdate,
        // and delivering a 3x3 ring of destination chunks around target_key.
        view.set_paused(false);
        {
            let mut guard = view.write();
            for dx in -1..=1 {
                for dz in -1..=1 {
                    guard.used_chunks.insert(ChunkKey::new(
                        1,
                        ChunkPosition::new(target_key.position.x + dx, target_key.position.z + dz),
                    ));
                }
            }
        }
        drop(view);
        app.update();

        let intents = app.world().get_resource_mut::<NetworkOutbox>().unwrap().drain();
        assert!(intents.iter().any(|intent| matches!(
            intent,
            NetworkIntent::FinishDimensionTransition(f) if f.operation_id == op_id
        )));
        assert!(intents.iter().any(|intent| matches!(
            intent,
            NetworkIntent::MovePlayer(mp)
                if mp.mode == PlayerMoveMode::Teleport
                    && (mp.x - 12.5).abs() < 0.001
                    && (mp.y - (64.0 + 1.62)).abs() < 0.001
        )));
        let receipts = app
            .world()
            .get_resource::<CollectedReceipts>()
            .unwrap()
            .0
            .clone();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].operation_id, op_id);
        assert_eq!(receipts[0].outcome, TransferOutcome::Succeeded);
        assert_eq!(
            app.world().get_resource::<TransferCoordinator>().unwrap().stats(),
            (0, 1, 0)
        );
    }

    #[test]
    fn cross_group_profile_swap_isolation_rollback_and_backpressure() {
        let dir = std::env::temp_dir().join(format!("sc-transfer-prof-{}", Uuid::new_v4()));
        let store = PlayerProfileStore::new(Some(dir.clone()), 8, 8).unwrap();
        let player_uuid = Uuid::new_v4();

        // Pre-seed creative domain profile on disk cleanly.
        let mut creative_snap = PlayerProfileSnapshot::default_for(Gamemode::Creative);
        creative_snap.slots[1] = SavedItemSlot {
            runtime_id: 99,
            item_identifier: Some("minecraft:emerald".into()),
            count: 3,
            damage: 0,
            block_runtime_id: 0,
            nbt_bytes: None,
        };
        store
            .try_enqueue_save(player_uuid, &ProfileDomainId::new("creative"), creative_snap)
            .unwrap();
        // Flush so disk file exists before cold reload.
        assert_eq!(store.flush_and_shutdown(Duration::from_secs(2)), 0);

        let store = PlayerProfileStore::new(Some(dir.clone()), 8, 8).unwrap();
        let app = make_test_app(store.clone());
        let reg = DimensionRegistrySnapshot::vanilla_builtin();
        let mut manager = MinecraftWorldManager::new();
        let g_surv = WorldGroupId::from_group_name("survival");
        manager.ensure_group(
            g_surv,
            "survival",
            PathBuf::new(),
            policy_with_domain("survival"),
            true,
        );
        let g_crea = WorldGroupId::from_group_name("creative");
        manager.ensure_group(
            g_crea,
            "creative",
            PathBuf::new(),
            policy_with_domain("creative"),
            false,
        );
        let surv_ow;
        let crea_ow;
        {
            let world = app.world();
            let mut game_map = world.get_resource_mut::<GameWorldMap>().unwrap();
            surv_ow = mount_world(
                &mut manager,
                &mut game_map,
                g_surv,
                &reg,
                "minecraft:overworld",
                WorldType::Overworld,
                GameWorldId(0),
                (0, 64, 0),
            );
            crea_ow = mount_world(
                &mut manager,
                &mut game_map,
                g_crea,
                &reg,
                "minecraft:overworld",
                WorldType::Overworld,
                GameWorldId(3),
                (16, 70, 16),
            );
        }
        let target_key = ChunkKey::new(0, ChunkPosition::new(1, 1));
        manager
            .get_world(&crea_ow)
            .unwrap()
            .chunk_provider
            .insert_empty_chunk(target_key, -64, 320)
            .unwrap();
        app.insert_resource(manager);

        let entity = {
            let world = app.world();
            let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
            spawn_transfer_player(
                world,
                &mgr,
                &surv_ow,
                GameWorldId(0),
                player_uuid,
                Gamemode::Survival,
            )
        };
        {
            let inv = app.world().get_component::<PlayerInventory>(&entity).unwrap();
            inv.set(0, ItemStack::new(42, 5));
        }

        // Part A: ACK timeout aborts without swapping or duplicating items.
        app.world().send_event(TransferRequest {
            entity,
            target_space_id: crea_ow.clone(),
            target_position: Position::new(16.0, 70.0, 16.0),
            yaw: None,
            pitch: None,
            respawn: false,
        });
        for _ in 0..(MAX_ACK_WAIT_TICKS + 4) {
            app.update();
            std::thread::sleep(Duration::from_millis(2));
        }
        let aborts = app
            .world()
            .get_resource::<CollectedReceipts>()
            .unwrap()
            .0
            .clone();
        assert_eq!(aborts.len(), 1);
        assert_eq!(
            aborts[0].outcome,
            TransferOutcome::Aborted(TransferAbortReason::ClientAckTimeout)
        );
        assert_eq!(
            *app.world().get_component::<MinecraftWorldId>(&entity).unwrap(),
            surv_ow
        );
        assert!(!app.world().get_component::<ChunkView>(&entity).unwrap().is_paused());
        {
            let inv = app.world().get_component::<PlayerInventory>(&entity).unwrap();
            let snap = inv.snapshot();
            assert_eq!(snap[0].count, 5);
            assert!(snap[1].is_empty());
        }
        app.world().get_resource_mut::<NetworkOutbox>().unwrap().drain();

        // Part B: Happy swap across same-wire-dimension groups sets needs_transit_bounce=true
        // and swaps inventory/gamemode atomically on ACK while persisting source profile.
        app.world().send_event(TransferRequest {
            entity,
            target_space_id: crea_ow,
            target_position: Position::new(16.0, 70.0, 16.0),
            yaw: None,
            pitch: None,
            respawn: false,
        });
        let mut op_id = None;
        for _ in 0..10 {
            app.update();
            std::thread::sleep(Duration::from_millis(5));
            let intents = app.world().get_resource_mut::<NetworkOutbox>().unwrap().drain();
            if let Some(begin) = intents.iter().find_map(|intent| match intent {
                NetworkIntent::BeginDimensionTransition(b) => Some(b.clone()),
                _ => None,
            }) {
                assert!(begin.needs_transit_bounce);
                op_id = Some(begin.operation_id);
                break;
            }
        }
        let op_id = op_id.expect("BeginDimensionTransition received");
        app.world().send_event(DimensionChangeAckEvent {
            entity,
            operation_id: op_id,
            confirmed_wire_dimension: Some(0),
        });
        app.update();
        {
            let view = app.world().get_component::<ChunkView>(&entity).unwrap();
            let mut guard = view.write();
            for dx in -1..=1 {
                for dz in -1..=1 {
                    guard.used_chunks.insert(ChunkKey::new(
                        target_key.dimension,
                        ChunkPosition::new(target_key.position.x + dx, target_key.position.z + dz),
                    ));
                }
            }
        }
        app.update();

        let receipts = app
            .world()
            .get_resource::<CollectedReceipts>()
            .unwrap()
            .0
            .clone();
        assert_eq!(receipts.last().unwrap().outcome, TransferOutcome::Succeeded);
        // Live inventory now has Creative slot[1] = emerald(99)x3 and empty slot[0].
        {
            let inv = app.world().get_component::<PlayerInventory>(&entity).unwrap();
            let snap = inv.snapshot();
            assert!(snap[0].is_empty());
            assert_eq!((snap[1].runtime_id, snap[1].count), (99, 3));
        }
        assert_eq!(
            app.world()
                .get_component::<MinecraftClient>(&entity)
                .unwrap()
                .data
                .read()
                .gamemode,
            Gamemode::Creative
        );

        // Source Survival profile preserved in store!
        assert_eq!(store.flush_and_shutdown(Duration::from_secs(2)), 0);
        let reopened = PlayerProfileStore::new(Some(dir.clone()), 4, 4).unwrap();
        let saved_surv = reopened
            .try_submit_load(player_uuid, &ProfileDomainId::new("survival"), Gamemode::Adventure)
            .unwrap()
            .recv()
            .unwrap()
            .unwrap();
        assert_eq!((saved_surv.slots[0].runtime_id, saved_surv.slots[0].count), (42, 5));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_profile_write_queue_aborts_fail_closed() {
        let (held_store, _held_rx) = PlayerProfileStore::with_held_writer_for_test(4, 1);
        // Fill write queue capacity=1 so next enqueue is rejected as QueueFull.
        held_store
            .try_enqueue_save(
                Uuid::new_v4(),
                &ProfileDomainId::new("other"),
                PlayerProfileSnapshot::default_for(Gamemode::Survival),
            )
            .unwrap();

        let app = make_test_app(held_store);
        let reg = DimensionRegistrySnapshot::vanilla_builtin();
        let mut manager = MinecraftWorldManager::new();
        let g_a = WorldGroupId::from_group_name("a");
        manager.ensure_group(
            g_a,
            "a",
            PathBuf::new(),
            policy_with_domain("dom_a"),
            true,
        );
        let g_b = WorldGroupId::from_group_name("b");
        manager.ensure_group(
            g_b,
            "b",
            PathBuf::new(),
            policy_with_domain("dom_b"),
            false,
        );
        let world_a;
        let world_b;
        {
            let world = app.world();
            let mut game_map = world.get_resource_mut::<GameWorldMap>().unwrap();
            world_a = mount_world(
                &mut manager,
                &mut game_map,
                g_a,
                &reg,
                "minecraft:overworld",
                WorldType::Overworld,
                GameWorldId(0),
                (0, 64, 0),
            );
            world_b = mount_world(
                &mut manager,
                &mut game_map,
                g_b,
                &reg,
                "minecraft:overworld",
                WorldType::Overworld,
                GameWorldId(3),
                (0, 64, 0),
            );
        }
        manager
            .get_world(&world_b)
            .unwrap()
            .chunk_provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 320)
            .unwrap();
        app.insert_resource(manager);

        let entity = {
            let world = app.world();
            let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
            spawn_transfer_player(
                world,
                &mgr,
                &world_a,
                GameWorldId(0),
                Uuid::new_v4(),
                Gamemode::Survival,
            )
        };
        app.world().send_event(TransferRequest {
            entity,
            target_space_id: world_b,
            target_position: Position::new(0.0, 64.0, 0.0),
            yaw: None,
            pitch: None,
            respawn: false,
        });

        for _ in 0..8 {
            app.update();
            std::thread::sleep(Duration::from_millis(2));
        }
        let receipts = app
            .world()
            .get_resource::<CollectedReceipts>()
            .unwrap()
            .0
            .clone();
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            receipts[0].outcome,
            TransferOutcome::Aborted(TransferAbortReason::ProfileStoreBusy)
        );
        assert_eq!(
            *app.world().get_component::<MinecraftWorldId>(&entity).unwrap(),
            world_a
        );
    }
}
