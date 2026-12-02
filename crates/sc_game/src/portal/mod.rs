//! Data-driven Nether Portal & End Portal subsystem (`portal`).
//!
//! Architecture & safety invariants (`AGENTS.md`):
//! - Block mutations never bypass Branch A `BlockChangeQueue` (casacading portal
//!   breaks, End 3x3 ignitions, destination portal frames, and End obsidian
//!   platforms all enqueue bounded `BlockChange`s committed by `apply_block_changes`).
//! - Cross-dimension destination lookup / portal construction uses bounded chunk
//!   preloading (`WorldChunkExecutor`) + lock-free worker snapshots (`plan_nether_portal_link`);
//!   the ECS tick thread never blocks on LevelDB IO or holds chunk locks across async awaits.
//! - Completed async worker plans carry `(operation_id, target_space_id, target_instance_id)`
//!   and are validated against live `MinecraftWorldManager` instances before publishing.
//! - Players arriving through a portal arm `PortalPlayerState.must_exit_portal` until
//!   they step clear of all portal blocks for `EXIT_CLEARANCE_TICKS`, preventing
//!   infinite portal bounce loops.

pub mod end;
pub mod nether;
pub mod palette;
pub mod tool;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use parking_lot::RwLock;
use sc_block::position::BlockPosition;
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue, BlockChanged};
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::event::reader::ManualEventReader;
use sc_ecs::event::Events;
use sc_ecs::params::resource::ResMut;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Position, Transform};
use sc_utils::game::client::MinecraftClient;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::chunk_executor::{ChunkLoadOutcome, WorldChunkExecutor};
use sc_world::dimension::{DimensionVisualKind, SpawnPlatformKind, WorldInstanceId};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::{ChunkColumn, ChunkKey};
use sc_world::world::MinecraftWorld;
use tokio::sync::oneshot;

use crate::block::interaction::block_at;
use crate::damage::Dead;
use crate::net::{IntentPublisher, NetworkOutbox, PlaySound, SoundCue};
use crate::respawn::resolve_respawn_target;
use crate::transfer::{TransferCoordinator, TransferOutcome, TransferReceipt, TransferRequest};

pub use end::{
    collect_broken_end_portal_tiles, detect_end_portal_activation, is_valid_end_ring,
    plan_end_spawn_platform, ActivatedEndRing, END_PLATFORM_CENTER_X, END_PLATFORM_CENTER_Z,
    END_PLATFORM_FLOOR_Y, MAX_END_PIT_BFS,
};
pub use nether::{
    collect_broken_nether_portal_panes, detect_nether_portal_frame, plan_nether_portal_link,
    verify_lit_nether_portal_at, NetherPortalAxis, NetherPortalFrame, PortalDestinationPlan,
    MAX_PORTAL_BFS, MAX_PORTAL_INNER_HEIGHT, MAX_PORTAL_INNER_WIDTH, MIN_PORTAL_INNER_HEIGHT,
    MIN_PORTAL_INNER_WIDTH, NETHER_ENTRY_SEARCH_RADIUS, OVERWORLD_ENTRY_SEARCH_RADIUS,
};
pub use palette::{CachedPortalPalette, EndPortalFrameState, FrameFacing, PortalPalette};
pub(crate) use tool::try_ignite_nether_portal_with_spec;
pub use tool::try_use_portal_tool;

/// Survival wait inside a Nether portal frame before travel begins (4s @ 20 TPS).
pub const PORTAL_CHARGE_TICKS_SURVIVAL: u16 = 80;
/// Creative wait inside a Nether portal frame.
pub const PORTAL_CHARGE_TICKS_CREATIVE: u16 = 1;
/// Consecutive portal-free ticks required before an arriving player may re-enter a portal.
pub const EXIT_CLEARANCE_TICKS: u16 = 5;
/// Minimum post-transfer tick backoff before charge begins again.
pub const PORTAL_POST_TRANSFER_COOLDOWN_TICKS: u16 = 10;
/// Bounded neighbor/activation check backlog queued from `BlockChanged` facts.
pub const MAX_PORTAL_NEIGHBOR_QUEUE: usize = 2048;
/// Bounded per-tick neighbor cleanups drained from `PortalNeighborQueue`.
pub const MAX_PORTAL_CLEANUP_PER_TICK: usize = 256;
/// Bounded concurrent portal preloading/linking jobs.
pub const MAX_CONCURRENT_PORTAL_JOBS: usize = 128;
/// Bounded concurrent background portal planner worker threads.
pub const MAX_CONCURRENT_PORTAL_WORKERS: usize = 16;
/// Maximum ticks to wait for target chunk preload or worker planning before timing out cleanly.
pub const MAX_PORTAL_PREP_TICKS: u32 = 400;

static NEXT_PORTAL_OP_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortalKind {
    Nether,
    End,
}

#[derive(Clone, Debug, Default)]
pub struct PortalPlayerStateData {
    pub active_kind: Option<PortalKind>,
    pub charge_ticks: u16,
    pub must_exit_portal: bool,
    pub exit_clearance_ticks: u16,
    pub cooldown_ticks: u16,
}

/// Per-player portal charge & anti-retrigger fence state.
#[derive(Component, Clone, Debug, Default)]
pub struct PortalPlayerState {
    pub inner: Arc<RwLock<PortalPlayerStateData>>,
}

impl PortalPlayerState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Bounded queue of `(world_id, position)` candidates observed in `PostUpdate`
/// block facts (`BlockChanged`) requiring portal cascade break or End 3x3 ring checks.
#[derive(Resource, Default)]
pub struct PortalNeighborQueue {
    queue: VecDeque<(MinecraftWorldId, BlockPosition)>,
    palette: CachedPortalPalette,
    dropped_overflows: u64,
}

impl PortalNeighborQueue {
    pub fn push_bounded(&mut self, world_id: MinecraftWorldId, pos: BlockPosition) {
        if self.queue.len() >= MAX_PORTAL_NEIGHBOR_QUEUE {
            self.dropped_overflows = self.dropped_overflows.saturating_add(1);
            if self.dropped_overflows.is_power_of_two() {
                log::warn!(
                    "[portal] neighbor queue full ({MAX_PORTAL_NEIGHBOR_QUEUE}), dropped {} event(s)",
                    self.dropped_overflows
                );
            }
            return;
        }
        self.queue.push_back((world_id, pos));
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }
}

/// Called from `crate::block::facts::block_changed_to_outbox` (`PostUpdate`) to enqueue
/// portal-relevant block changes without mutating `BlockChangeQueue` inside `PostUpdate`.
pub fn record_portal_block_change(world: &World, change: &BlockChanged) {
    if change.layer != 0 {
        return;
    }
    let Some(mut neighbor_queue) = world.get_resource_mut::<PortalNeighborQueue>() else {
        return;
    };
    let palette = neighbor_queue.palette.get_or_build(world);
    let relevant = |id: BlockRuntimeId| {
        palette.is_nether_portal(id)
            || palette.is_nether_frame(id)
            || palette.is_end_portal(id)
            || palette.end_portal_frame_state(id).is_some()
    };
    if relevant(change.previous) || relevant(change.current) {
        neighbor_queue.push_bounded(change.world_id.clone(), change.position);
    }
}

enum PortalPrepStage {
    LoadingChunks {
        waiters: Vec<(
            ChunkKey,
            ChunkPosition,
            oneshot::Receiver<Arc<ChunkLoadOutcome>>,
        )>,
        ticks_elapsed: u32,
    },
    PlanningWorker {
        rx: std::sync::Mutex<Receiver<(u64, WorldInstanceId, PortalDestinationPlan)>>,
        ticks_elapsed: u32,
    },
}

struct ActivePortalPrep {
    operation_id: u64,
    entity: EntityId,
    kind: PortalKind,
    source_space_id: MinecraftWorldId,
    source_instance_id: WorldInstanceId,
    target_space_id: MinecraftWorldId,
    target_instance_id: WorldInstanceId,
    target_min_y: i32,
    target_max_y: i32,
    ideal_x: i32,
    ideal_y: i32,
    ideal_z: i32,
    search_radius: i32,
    preferred_axis: NetherPortalAxis,
    preferred_yaw: f32,
    preferred_pitch: f32,
    spawn_platform: SpawnPlatformKind,
    is_respawn_return: bool,
    stage: PortalPrepStage,
}

/// Coordinates async portal destination chunk preloading, background worker portal
/// search/layout, and handoff into `TransferRequest`.
#[derive(Resource, Default)]
pub struct PortalTransitCoordinator {
    pending: HashMap<EntityId, ActivePortalPrep>,
    receipt_reader: ManualEventReader<TransferReceipt>,
    palette: CachedPortalPalette,
    active_workers: Arc<AtomicUsize>,
}

impl PortalTransitCoordinator {
    pub fn in_flight_count(&self) -> usize {
        self.pending.len()
    }
}

/// Drains `PortalNeighborQueue` in `Update` (ahead of `PostUpdate::apply_block_changes`):
/// - breaks orphaned Nether Portal panes when obsidian frames break or panes detach;
/// - ignites 3x3 End Portal tiles (`SoundCue::EndPortalSpawn`) when all 12 inward-facing
///   frames hold Ender Eyes;
/// - breaks orphaned End Portal tiles if any frame is broken/emptied.
pub fn portal_cleanup_tick(
    world: World,
    mut neighbor_queue: ResMut<PortalNeighborQueue>,
    mut change_queue: ResMut<BlockChangeQueue>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    if neighbor_queue.queue.is_empty() {
        return;
    }
    let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
        return;
    };
    let palette = neighbor_queue.palette.get_or_build(&world);

    let mut visited_nether: HashMap<MinecraftWorldId, HashSet<BlockPosition>> = HashMap::new();
    let mut visited_end: HashMap<MinecraftWorldId, HashSet<BlockPosition>> = HashMap::new();
    let mut cleared_positions: HashSet<(MinecraftWorldId, BlockPosition)> = HashSet::new();
    let mut activated_centers: HashSet<(MinecraftWorldId, BlockPosition)> = HashSet::new();

    for _ in 0..MAX_PORTAL_CLEANUP_PER_TICK {
        let Some((world_id, pos)) = neighbor_queue.queue.pop_front() else {
            break;
        };
        let Some(mc_world) = manager.get_world(&world_id) else {
            continue;
        };
        let (min_y, max_y) = mc_world.vertical_bounds();
        let read_fn = |p: BlockPosition| block_at(&manager, &world_id, &p);

        // 1. Cascading Nether Portal break check.
        let visited_n = visited_nether.entry(world_id.clone()).or_default();
        for pane_pos in
            collect_broken_nether_portal_panes(&read_fn, min_y, max_y, pos, visited_n, &palette)
        {
            if cleared_positions.insert((world_id.clone(), pane_pos)) {
                let _ = change_queue.push(BlockChange {
                    world_id: world_id.clone(),
                    position: pane_pos,
                    layer: 0,
                    state: palette.air,
                    cause: BlockChangeCause::Command,
                    flags: update_flags::DEFAULT | update_flags::NO_GRAPHIC,
                });
            }
        }

        // 2. End Portal 3x3 ring activation (if changed block is a newly eye-filled frame) OR break.
        if let Some(end_portal_id) = palette.end_portal {
            let cur_state = read_fn(pos);
            let mut ring_activated = false;
            if cur_state
                .and_then(|id| palette.end_portal_frame_state(id))
                .is_some_and(|st| st.eye_bit)
            {
                if let Some(ring) = detect_end_portal_activation(&read_fn, pos, &palette) {
                    ring_activated = true;
                    if !ring.fill_positions.is_empty()
                        && activated_centers.insert((world_id.clone(), ring.center))
                    {
                        for fill_pos in &ring.fill_positions {
                            let _ = change_queue.push(BlockChange {
                                world_id: world_id.clone(),
                                position: *fill_pos,
                                layer: 0,
                                state: end_portal_id,
                                cause: BlockChangeCause::Command,
                                flags: update_flags::DEFAULT | update_flags::NO_GRAPHIC,
                            });
                        }
                        let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
                        publisher.publish(PlaySound {
                            world_id: world_id.clone(),
                            cue: SoundCue::EndPortalSpawn,
                            data: 0,
                            x: ring.center.x as f32 + 0.5,
                            y: ring.center.y as f32 + 0.5,
                            z: ring.center.z as f32 + 0.5,
                        });
                    }
                }
            }

            if !ring_activated {
                let visited_e = visited_end.entry(world_id.clone()).or_default();
                for tile_pos in
                    collect_broken_end_portal_tiles(&read_fn, pos, visited_e, &palette)
                {
                    if cleared_positions.insert((world_id.clone(), tile_pos)) {
                        let _ = change_queue.push(BlockChange {
                            world_id: world_id.clone(),
                            position: tile_pos,
                            layer: 0,
                            state: palette.air,
                            cause: BlockChangeCause::Command,
                            flags: update_flags::DEFAULT | update_flags::NO_GRAPHIC,
                        });
                    }
                }
            }
        }
    }
}

/// Runs every tick in `Update` BEFORE `transfer_tick`:
/// - consumes `TransferReceipt` events to maintain post-arrival portal exit fencing;
/// - advances async chunk-preload & worker-thread portal planning jobs;
/// - tracks per-player portal overlap charge time and initiates dimension portal transits.
pub fn portal_transit_tick(
    world: World,
    mut coordinator: ResMut<PortalTransitCoordinator>,
    mut change_queue: ResMut<BlockChangeQueue>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    // 1. Drain TransferReceipt events via ManualEventReader (no dual Local deadlock).
    if let Some(receipts) = world.get_resource::<Events<TransferReceipt>>() {
        let mut drained = Vec::new();
        for receipt in coordinator.receipt_reader.read(&receipts) {
            drained.push(receipt.clone());
        }
        for receipt in drained {
            coordinator.pending.remove(&receipt.entity);
            if world.get_component::<MinecraftClient>(&receipt.entity).is_none() {
                continue;
            }
            let state = ensure_portal_state(&world, &receipt.entity);
            let mut guard = state.inner.write();
            guard.active_kind = None;
            guard.charge_ticks = 0;
            match receipt.outcome {
                TransferOutcome::Succeeded => {
                    guard.must_exit_portal = true;
                    guard.exit_clearance_ticks = 0;
                    guard.cooldown_ticks = PORTAL_POST_TRANSFER_COOLDOWN_TICKS;
                }
                TransferOutcome::Aborted(_) => {
                    guard.cooldown_ticks = 20;
                }
            }
        }
    }

    let palette = coordinator.palette.get_or_build(&world);
    let executor = world.get_resource::<WorldChunkExecutor>();
    let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
        return;
    };

    // 2. Advance in-flight async portal preloads / worker planner jobs.
    let transfer_busy: HashSet<EntityId> = world
        .get_resource::<TransferCoordinator>()
        .map(|tc| {
            coordinator
                .pending
                .keys()
                .copied()
                .filter(|e| (*tc).is_transferring(e))
                .collect()
        })
        .unwrap_or_default();

    let mut finished_preps: Vec<(ActivePortalPrep, PortalDestinationPlan)> = Vec::new();
    let mut remove_entities: Vec<EntityId> = Vec::new();
    let mut aborted_entities: Vec<EntityId> = Vec::new();
    let active_workers = Arc::clone(&coordinator.active_workers);

    for (&entity, prep) in coordinator.pending.iter_mut() {
        if world.get_component::<MinecraftClient>(&entity).is_none()
            || world.get_component::<Dead>(&entity).is_some()
            || transfer_busy.contains(&entity)
        {
            remove_entities.push(entity);
            continue;
        }
        let Some(src_live) = manager.get_world(&prep.source_space_id) else {
            remove_entities.push(entity);
            aborted_entities.push(entity);
            continue;
        };
        let Some(dst_live) = manager.get_world(&prep.target_space_id) else {
            remove_entities.push(entity);
            aborted_entities.push(entity);
            continue;
        };
        if src_live.instance_id != prep.source_instance_id
            || dst_live.instance_id != prep.target_instance_id
        {
            // Stale world instance rejected fail-closed.
            remove_entities.push(entity);
            aborted_entities.push(entity);
            continue;
        }

        enum Transition {
            None,
            Cancel,
            StartWorker,
            Completed(PortalDestinationPlan),
        }

        let transition = match &mut prep.stage {
            PortalPrepStage::LoadingChunks {
                waiters,
                ticks_elapsed,
            } => {
                *ticks_elapsed += 1;
                if *ticks_elapsed > MAX_PORTAL_PREP_TICKS {
                    Transition::Cancel
                } else {
                    let mut all_ready = true;
                    let mut i = 0;
                    while i < waiters.len() {
                        match waiters[i].2.try_recv() {
                            Ok(outcome) => {
                                let (key, _cpos, _) = waiters.swap_remove(i);
                                match outcome.as_ref() {
                                    Ok(None) => {
                                        let _ = dst_live.chunk_provider.insert_empty_chunk(
                                            key,
                                            prep.target_min_y,
                                            prep.target_max_y,
                                        );
                                    }
                                    Err(err) => {
                                        log::warn!("[portal] preload chunk failed: {err}");
                                    }
                                    Ok(Some(_)) => {}
                                }
                            }
                            Err(oneshot::error::TryRecvError::Empty) => {
                                all_ready = false;
                                i += 1;
                            }
                            Err(oneshot::error::TryRecvError::Closed) => {
                                waiters.swap_remove(i);
                            }
                        }
                    }
                    if all_ready {
                        if prep.kind == PortalKind::End {
                            if prep.spawn_platform == SpawnPlatformKind::ObsidianPlatform {
                                let (landing, yaw, blocks) = plan_end_spawn_platform(&palette);
                                Transition::Completed(PortalDestinationPlan {
                                    landing_position: landing,
                                    yaw,
                                    blocks_to_build: blocks,
                                    reused_existing: false,
                                })
                            } else if prep.is_respawn_return {
                                let (rx, ry, rz) = resolve_end_exit_coords(
                                    &world,
                                    &entity,
                                    &prep.source_space_id,
                                    dst_live,
                                );
                                Transition::Completed(PortalDestinationPlan {
                                    landing_position: Position::new(rx, ry, rz),
                                    yaw: prep.preferred_yaw,
                                    blocks_to_build: Vec::new(),
                                    reused_existing: true,
                                })
                            } else {
                                let safe = dst_live.get_safe_spawn_position();
                                Transition::Completed(PortalDestinationPlan {
                                    landing_position: Position::new(safe.x, safe.y, safe.z),
                                    yaw: prep.preferred_yaw,
                                    blocks_to_build: Vec::new(),
                                    reused_existing: true,
                                })
                            }
                        } else {
                            Transition::StartWorker
                        }
                    } else {
                        Transition::None
                    }
                }
            }
            PortalPrepStage::PlanningWorker { rx, ticks_elapsed } => {
                *ticks_elapsed += 1;
                if *ticks_elapsed > MAX_PORTAL_PREP_TICKS {
                    Transition::Cancel
                } else if let Ok(guard) = rx.lock() {
                    match guard.try_recv() {
                        Ok((op_id, inst_id, plan)) => {
                            if op_id == prep.operation_id && inst_id == prep.target_instance_id {
                                Transition::Completed(plan)
                            } else {
                                Transition::Cancel
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => Transition::None,
                        Err(mpsc::TryRecvError::Disconnected) => Transition::Cancel,
                    }
                } else {
                    Transition::Cancel
                }
            }
        };

        match transition {
            Transition::None => {}
            Transition::Cancel => {
                remove_entities.push(entity);
                aborted_entities.push(entity);
            }
            Transition::StartWorker => {
                if active_workers.load(Ordering::Acquire) >= MAX_CONCURRENT_PORTAL_WORKERS {
                    // Keep waiting one tick until worker concurrency slot frees cleanly.
                    continue;
                }
                let chunks = collect_search_chunk_snapshots(
                    dst_live,
                    prep.ideal_x,
                    prep.ideal_z,
                    prep.search_radius,
                );
                let op_id = prep.operation_id;
                let inst_id = prep.target_instance_id;
                let ideal_x = prep.ideal_x;
                let ideal_y = prep.ideal_y;
                let ideal_z = prep.ideal_z;
                let search_radius = prep.search_radius;
                let min_y = prep.target_min_y;
                let max_y = prep.target_max_y;
                let axis = prep.preferred_axis;
                let yaw = prep.preferred_yaw;
                let worker_palette = Arc::clone(&palette);
                let workers_ref = Arc::clone(&active_workers);
                let (tx, rx) = mpsc::channel();

                workers_ref.fetch_add(1, Ordering::AcqRel);
                let spawn_res = std::thread::Builder::new()
                    .name("sc-portal-planner".to_string())
                    .spawn(move || {
                        let plan = plan_nether_portal_link(
                            &chunks,
                            ideal_x,
                            ideal_y,
                            ideal_z,
                            search_radius,
                            min_y,
                            max_y,
                            axis,
                            yaw,
                            &worker_palette,
                        );
                        let _ = tx.send((op_id, inst_id, plan));
                        workers_ref.fetch_sub(1, Ordering::AcqRel);
                    });
                if spawn_res.is_err() {
                    active_workers.fetch_sub(1, Ordering::AcqRel);
                    remove_entities.push(entity);
                    aborted_entities.push(entity);
                } else {
                    prep.stage = PortalPrepStage::PlanningWorker {
                        rx: std::sync::Mutex::new(rx),
                        ticks_elapsed: 0,
                    };
                }
            }
            Transition::Completed(plan) => {
                // Handled right after loop so we can remove from `coordinator.pending` cleanly.
                let _ = plan;
                remove_entities.push(entity);
                // Store placeholder in `finished_preps`? We'll pop in a second pass? Wait: move right here!
                // Cannot move `prep` while borrowing `coordinator.pending`; tag in a map instead.
                finished_preps.push((
                    ActivePortalPrep {
                        operation_id: prep.operation_id,
                        entity: prep.entity,
                        kind: prep.kind,
                        source_space_id: prep.source_space_id.clone(),
                        source_instance_id: prep.source_instance_id,
                        target_space_id: prep.target_space_id.clone(),
                        target_instance_id: prep.target_instance_id,
                        target_min_y: prep.target_min_y,
                        target_max_y: prep.target_max_y,
                        ideal_x: prep.ideal_x,
                        ideal_y: prep.ideal_y,
                        ideal_z: prep.ideal_z,
                        search_radius: prep.search_radius,
                        preferred_axis: prep.preferred_axis,
                        preferred_yaw: prep.preferred_yaw,
                        preferred_pitch: prep.preferred_pitch,
                        spawn_platform: prep.spawn_platform,
                        is_respawn_return: prep.is_respawn_return,
                        stage: PortalPrepStage::LoadingChunks {
                            waiters: Vec::new(),
                            ticks_elapsed: 0,
                        },
                    },
                    plan,
                ));
            }
        }
    }

    for entity in remove_entities {
        coordinator.pending.remove(&entity);
    }
    for entity in aborted_entities {
        if let Some(state_comp) = world.get_component::<PortalPlayerState>(&entity) {
            let mut guard = state_comp.inner.write();
            guard.active_kind = None;
            guard.charge_ticks = 0;
            guard.cooldown_ticks = guard.cooldown_ticks.max(20);
        }
    }

    // Publish completed worker plans on owner tick thread: blocks -> BlockChangeQueue, then TransferRequest.
    let mut transfer_requests = Vec::new();
    for (prep, plan) in finished_preps {
        let Some(dst_live) = manager.get_world(&prep.target_space_id) else {
            continue;
        };
        if dst_live.instance_id != prep.target_instance_id {
            continue;
        }

        for (pos, state) in plan.blocks_to_build {
            let _ = change_queue.push(BlockChange {
                world_id: prep.target_space_id.clone(),
                position: pos,
                layer: 0,
                state,
                cause: BlockChangeCause::Generation,
                flags: update_flags::DEFAULT | update_flags::NO_GRAPHIC,
            });
        }

        if let Some(state_comp) = world.get_component::<PortalPlayerState>(&prep.entity) {
            let mut guard = state_comp.inner.write();
            guard.active_kind = None;
            guard.charge_ticks = 0;
            guard.must_exit_portal = true;
            guard.exit_clearance_ticks = 0;
            guard.cooldown_ticks = PORTAL_POST_TRANSFER_COOLDOWN_TICKS;
        }

        let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
        publisher.publish(PlaySound {
            world_id: prep.source_space_id.clone(),
            cue: SoundCue::PortalTravel,
            data: 0,
            x: plan.landing_position.x,
            y: plan.landing_position.y,
            z: plan.landing_position.z,
        });

        transfer_requests.push(TransferRequest {
            entity: prep.entity,
            target_space_id: prep.target_space_id,
            target_position: plan.landing_position,
            yaw: Some(plan.yaw),
            pitch: Some(prep.preferred_pitch),
            respawn: prep.is_respawn_return,
        });
    }

    if !transfer_requests.is_empty() {
        if let Some(mut events) = world.get_resource_mut::<Events<TransferRequest>>() {
            for req in transfer_requests {
                events.send(req);
            }
        }
    }

    // 3. Scan players for portal immersion & charge progression.
    let tc_busy_ref = world.get_resource::<TransferCoordinator>();
    for entity in world.entities_with_component::<MinecraftClient>() {
        if world.get_component::<Dead>(&entity).is_some() {
            continue;
        }
        if coordinator.pending.contains_key(&entity) {
            continue;
        }
        if tc_busy_ref
            .as_ref()
            .is_some_and(|tc| (**tc).is_transferring(&entity))
        {
            continue;
        }

        let (Some(world_id), Some(transform), Some(client)) = (
            world.get_component::<MinecraftWorldId>(&entity),
            world.get_component::<Transform>(&entity),
            world.get_component::<MinecraftClient>(&entity),
        ) else {
            continue;
        };
        let Some(src_world) = manager.get_world(&world_id) else {
            continue;
        };
        let physics = world
            .get_component::<PhysicsBody>(&entity)
            .map(|b| b.as_ref().clone())
            .unwrap_or_else(PhysicsBody::player);
        let creative = client.data.read().gamemode.is_creative();
        let (pos, rot) = {
            let tf = transform.read();
            (tf.position, tf.rotation)
        };

        let touched_portal = detect_entity_overlapping_portal(
            &manager,
            &world_id,
            &pos,
            &physics,
            &palette,
        );

        let state_comp = ensure_portal_state(&world, &entity);
        let start_transit: Option<PortalKind> = {
            let mut guard = state_comp.inner.write();
            if guard.cooldown_ticks > 0 {
                guard.cooldown_ticks -= 1;
            }
            if guard.must_exit_portal {
                if touched_portal.is_some() {
                    guard.exit_clearance_ticks = 0;
                    guard.charge_ticks = 0;
                    guard.active_kind = None;
                } else {
                    guard.exit_clearance_ticks = guard.exit_clearance_ticks.saturating_add(1);
                    if guard.exit_clearance_ticks >= EXIT_CLEARANCE_TICKS
                        && guard.cooldown_ticks == 0
                    {
                        guard.must_exit_portal = false;
                        guard.exit_clearance_ticks = 0;
                    }
                }
                None
            } else if let Some(kind) = touched_portal {
                if guard.cooldown_ticks > 0 {
                    None
                } else {
                    if guard.active_kind != Some(kind) {
                        guard.active_kind = Some(kind);
                        guard.charge_ticks = 0;
                    }
                    guard.charge_ticks = guard.charge_ticks.saturating_add(1);

                    let required = match kind {
                        PortalKind::End => 1,
                        PortalKind::Nether => {
                            if creative {
                                PORTAL_CHARGE_TICKS_CREATIVE
                            } else {
                                PORTAL_CHARGE_TICKS_SURVIVAL
                            }
                        }
                    };
                    if kind == PortalKind::Nether
                        && !creative
                        && guard.charge_ticks % 20 == 1
                        && guard.charge_ticks < required
                    {
                        let mut publisher =
                            IntentPublisher::new(&mut outbox).with_world(&world);
                        publisher.publish(PlaySound {
                            world_id: world_id.as_ref().clone(),
                            cue: SoundCue::PortalTrigger,
                            data: 0,
                            x: pos.x,
                            y: pos.y,
                            z: pos.z,
                        });
                    }
                    if guard.charge_ticks >= required {
                        guard.charge_ticks = 0;
                        Some(kind)
                    } else {
                        None
                    }
                }
            } else {
                guard.active_kind = None;
                guard.charge_ticks = 0;
                None
            }
        };

        let Some(kind) = start_transit else {
            continue;
        };
        if coordinator.pending.len() >= MAX_CONCURRENT_PORTAL_JOBS {
            log::warn!(
                "[portal] transit queue full ({MAX_CONCURRENT_PORTAL_JOBS}), skipping trigger"
            );
            continue;
        }

        let target_ident = match kind {
            PortalKind::Nether => src_world.dimension_type.portal.nether_portal_target.as_deref(),
            PortalKind::End => src_world.dimension_type.portal.end_portal_target.as_deref(),
        };
        let Some(target_ident) = target_ident else {
            state_comp.inner.write().cooldown_ticks = 20;
            continue;
        };
        let Some(dst_world) = manager.resolve_sibling(&world_id, target_ident) else {
            state_comp.inner.write().cooldown_ticks = 20;
            continue;
        };

        let (dst_min_y, dst_max_y) = dst_world.vertical_bounds();
        let src_scale = effective_coordinate_scale(src_world, &manager);
        let dst_scale = effective_coordinate_scale(dst_world, &manager);
        let ratio = src_scale / dst_scale;
        let ideal_x = (pos.x as f64 * ratio).round() as i32;
        let ideal_z = (pos.z as f64 * ratio).round() as i32;
        let ideal_y = (pos.y.floor() as i32).clamp(dst_min_y + 2, (dst_max_y - 6).max(dst_min_y + 2));

        let is_end_to_overworld = kind == PortalKind::End
            && dst_world.dimension_type.portal.spawn_platform == SpawnPlatformKind::None
            && dst_world.dimension_type.visual_kind == DimensionVisualKind::Overworld;

        let (search_radius, preload_targets): (i32, Vec<ChunkPosition>) = match kind {
            PortalKind::Nether => {
                let (radius, chunk_rad) = if dst_scale > src_scale {
                    (NETHER_ENTRY_SEARCH_RADIUS, nether::NETHER_PRELOAD_CHUNK_RADIUS)
                } else {
                    (
                        OVERWORLD_ENTRY_SEARCH_RADIUS,
                        nether::OVERWORLD_PRELOAD_CHUNK_RADIUS,
                    )
                };
                let icx = ideal_x.div_euclid(16);
                let icz = ideal_z.div_euclid(16);
                let mut targets = Vec::new();
                for dcx in -chunk_rad..=chunk_rad {
                    for dcz in -chunk_rad..=chunk_rad {
                        targets.push(ChunkPosition::new(icx + dcx, icz + dcz));
                    }
                }
                (radius, targets)
            }
            PortalKind::End => {
                let mut targets = Vec::new();
                if dst_world.dimension_type.portal.spawn_platform
                    == SpawnPlatformKind::ObsidianPlatform
                {
                    let min_cx = (END_PLATFORM_CENTER_X - 2).div_euclid(16);
                    let max_cx = (END_PLATFORM_CENTER_X + 2).div_euclid(16);
                    let min_cz = (END_PLATFORM_CENTER_Z - 2).div_euclid(16);
                    let max_cz = (END_PLATFORM_CENTER_Z + 2).div_euclid(16);
                    for cx in min_cx..=max_cx {
                        for cz in min_cz..=max_cz {
                            targets.push(ChunkPosition::new(cx, cz));
                        }
                    }
                }
                (0, targets)
            }
        };

        let mut waiters = Vec::new();
        let mut submit_failed = false;
        if let Some(exec) = &executor {
            for cpos in preload_targets {
                let key = dst_world.chunk_key(cpos);
                if dst_world.chunk_provider.cached_chunk(key).is_some() {
                    continue;
                }
                match exec.try_submit(
                    dst_world.world_id.clone(),
                    dst_world.chunk_provider.clone(),
                    key,
                    dst_min_y,
                    dst_max_y,
                ) {
                    Ok(rx) => waiters.push((key, cpos, rx)),
                    Err(err) => {
                        log::warn!("[portal] preload submit busy: {err}");
                        submit_failed = true;
                        break;
                    }
                }
            }
        }
        if submit_failed {
            state_comp.inner.write().cooldown_ticks = 10;
            continue;
        }

        let op_id = NEXT_PORTAL_OP_ID.fetch_add(1, Ordering::Relaxed);
        coordinator.pending.insert(
            entity,
            ActivePortalPrep {
                operation_id: op_id,
                entity,
                kind,
                source_space_id: src_world.world_id.clone(),
                source_instance_id: src_world.instance_id,
                target_space_id: dst_world.world_id.clone(),
                target_instance_id: dst_world.instance_id,
                target_min_y: dst_min_y,
                target_max_y: dst_max_y,
                ideal_x,
                ideal_y,
                ideal_z,
                search_radius,
                preferred_axis: NetherPortalAxis::from_yaw(rot.yaw),
                preferred_yaw: rot.yaw,
                preferred_pitch: rot.pitch,
                spawn_platform: dst_world.dimension_type.portal.spawn_platform,
                is_respawn_return: is_end_to_overworld,
                stage: PortalPrepStage::LoadingChunks {
                    waiters,
                    ticks_elapsed: 0,
                },
            },
        );
    }
}

fn ensure_portal_state(world: &World, entity: &EntityId) -> PortalPlayerState {
    if let Some(existing) = world.get_component::<PortalPlayerState>(entity) {
        return existing.as_ref().clone();
    }
    let created = PortalPlayerState::new();
    world.add_component(entity, created.clone());
    world
        .get_component::<PortalPlayerState>(entity)
        .map(|c| c.as_ref().clone())
        .unwrap_or(created)
}

fn detect_entity_overlapping_portal(
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    pos: &Position,
    physics: &PhysicsBody,
    palette: &PortalPalette,
) -> Option<PortalKind> {
    const EPS: f32 = 1e-4;
    let min_x = (pos.x + physics.aabb.min_x + EPS).floor() as i32;
    let max_x = (pos.x + physics.aabb.max_x - EPS).floor() as i32;
    let min_y = (pos.y + physics.aabb.min_y + EPS).floor() as i32;
    let max_y = (pos.y + physics.aabb.max_y - EPS).floor() as i32;
    let min_z = (pos.z + physics.aabb.min_z + EPS).floor() as i32;
    let max_z = (pos.z + physics.aabb.max_z - EPS).floor() as i32;

    if max_x < min_x || max_y < min_y || max_z < min_z {
        return None;
    }
    // Sanity bound against huge custom AABBs.
    let max_x = max_x.min(min_x + 4);
    let max_y = max_y.min(min_y + 6);
    let max_z = max_z.min(min_z + 4);

    let mut found_nether = false;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            for z in min_z..=max_z {
                let Some(id) = block_at(manager, world_id, &BlockPosition::new(x, y, z)) else {
                    continue;
                };
                if palette.is_end_portal(id) {
                    return Some(PortalKind::End);
                }
                if palette.is_nether_portal(id) {
                    found_nether = true;
                }
            }
        }
    }

    if found_nether {
        Some(PortalKind::Nether)
    } else {
        None
    }
}

fn effective_coordinate_scale(world: &MinecraftWorld, manager: &MinecraftWorldManager) -> f64 {
    if world.dimension_type.visual_kind == DimensionVisualKind::Nether {
        if let Some(override_scale) = manager
            .get_group(&world.group_id)
            .and_then(|g| g.policy.nether_scale_override)
            .filter(|s| s.is_finite() && *s > 0.0)
        {
            return override_scale;
        }
    }
    if world.dimension_type.coordinate_scale.is_finite()
        && world.dimension_type.coordinate_scale > 0.0
    {
        world.dimension_type.coordinate_scale
    } else {
        1.0
    }
}

fn collect_search_chunk_snapshots(
    dst_world: &MinecraftWorld,
    ideal_x: i32,
    ideal_z: i32,
    radius: i32,
) -> HashMap<ChunkPosition, Arc<ChunkColumn>> {
    let min_cx = (ideal_x - radius).div_euclid(16);
    let max_cx = (ideal_x + radius).div_euclid(16);
    let min_cz = (ideal_z - radius).div_euclid(16);
    let max_cz = (ideal_z + radius).div_euclid(16);
    let mut map = HashMap::new();
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            let cpos = ChunkPosition::new(cx, cz);
            let key = dst_world.chunk_key(cpos);
            if let Some(col) = dst_world.chunk_provider.cached_chunk(key) {
                map.insert(cpos, col);
            }
        }
    }
    map
}

fn resolve_end_exit_coords(
    world: &World,
    entity: &EntityId,
    source_space_id: &MinecraftWorldId,
    dst_world: &MinecraftWorld,
) -> (f32, f32, f32) {
    if let Some((_target_world_id, (x, y, z))) =
        resolve_respawn_target(world, entity, source_space_id)
    {
        return (x as f32 + 0.5, y as f32, z as f32 + 0.5);
    }
    let safe = dst_world.get_safe_spawn_position();
    (safe.x, safe.y, safe.z)
}

#[cfg(test)]
mod tests;
