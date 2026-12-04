//! Data-driven portal subsystem (`sc:portal`).
//!
//! Architecture & safety invariants (`AGENTS.md`):
//! - All portal entry, charging duration, sounds, destination resolution, arrival placement,
//!   and entity/item admission rules come from the compiled `sc:portal` block component.
//! - Block mutations never bypass Branch A `BlockChangeQueue` (cascading portal breaks,
//!   End 3x3 ignitions, destination portal frames, and End obsidian platforms all enqueue
//!   bounded `BlockChange`s committed by `apply_block_changes`).
//! - Non-player ECS entities and dropped items requiring structure construction wait in
//!   `WaitingBlockCommit` (`BlockChangeResult`) before landing, preventing falls into unbuilt
//!   structures/voids.
//! - Cross-dimension destination lookup / portal construction uses bounded chunk preloading
//!   (`WorldChunkExecutor`) + lock-free worker snapshots (`plan_portal_link_with_options`);
//!   the ECS tick thread never blocks on LevelDB IO or holds chunk locks across async awaits.
//! - Completed async worker plans carry `(operation_id, target_space_id, target_instance_id)`
//!   and are validated against live `MinecraftWorldManager` instances before publishing.

pub mod end;
pub mod nether;
pub mod palette;
pub mod tool;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use parking_lot::RwLock;
use sc_block::block_json::{
    PortalArrivalCompiled, PortalCompiled, PortalDestinationCompiled, PortalLinkBuildCompiled,
};
use sc_block::position::BlockPosition;
use sc_block::write::{
    update_flags, BlockChange, BlockChangeCause, BlockChangeQueue, BlockChangeResult, BlockChanged,
};
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::event::reader::ManualEventReader;
use sc_ecs::event::Events;
use sc_ecs::params::resource::ResMut;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_entity::motion::{Aabb, PhysicsBody, Position, Rotation, Transform, Velocity};
use sc_packloader::entity::{MinecraftEntity, MinecraftMob};
use sc_utils::game::client::MinecraftClient;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::chunk_executor::{ChunkLoadOutcome, WorldChunkExecutor};
use sc_world::dimension::{DimensionVisualKind, SpawnPlatformKind, WorldInstanceId};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::{ChunkColumn, ChunkKey};
use sc_world::world::MinecraftWorld;
use tokio::sync::oneshot;

use crate::block::interaction::{block_at, block_snapshot};
use crate::damage::Dead;
use crate::entity::spawn::living_entity_count;
use crate::entity::visibility::fence_entity_visibility;
use crate::entity::MAX_SPAWNED_ENTITIES_PER_WORLD;
use crate::item::drop::{DropHandle, ItemDropStore};
use crate::net::{IntentPublisher, NetworkOutbox, PlaySound, SoundCue};
use crate::respawn::resolve_respawn_target;
use crate::transfer::{TransferCoordinator, TransferOutcome, TransferReceipt, TransferRequest};
use crate::world::{EntityLocation, GameWorldMap};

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
use nether::{plan_portal_link_with_options, PortalLinkPlanOptions};
pub use palette::{CachedPortalPalette, EndPortalFrameState, FrameFacing, PortalPalette};
pub(crate) use tool::try_ignite_nether_portal_with_spec;
pub use tool::try_use_portal_tool;

// 传送门调参集中在 `crate::config::portal`；原路径通过 `pub use` 保留。
// Portal tuning lives in `crate::config::portal`; the old paths are preserved
// through `pub use`.
pub use crate::config::portal::{
    EXIT_CLEARANCE_TICKS, MAX_CONCURRENT_PORTAL_JOBS, MAX_CONCURRENT_PORTAL_WORKERS,
    MAX_NON_PLAYER_PORTAL_JOBS, MAX_NON_PLAYER_PORTAL_SCANS_PER_TICK, MAX_PORTAL_CLEANUP_PER_TICK,
    MAX_PORTAL_NEIGHBOR_QUEUE, MAX_PORTAL_PREP_TICKS, PORTAL_CHARGE_TICKS_CREATIVE,
    PORTAL_CHARGE_TICKS_SURVIVAL, PORTAL_POST_TRANSFER_COOLDOWN_TICKS,
};

static NEXT_PORTAL_OP_ID: AtomicU64 = AtomicU64::new(1);

const NON_PLAYER_FALLBACK_AABB: Aabb = Aabb {
    min_x: -0.3,
    min_y: 0.0,
    min_z: -0.3,
    max_x: 0.3,
    max_y: 0.9,
    max_z: 0.3,
};

const ITEM_DROP_PORTAL_AABB: Aabb = Aabb {
    min_x: -0.125,
    min_y: -0.15,
    min_z: -0.125,
    max_x: 0.125,
    max_y: 0.25,
    max_z: 0.125,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortalKind {
    Nether,
    End,
}

impl PortalKind {
    fn from_str(kind: &str) -> Option<Self> {
        match kind {
            "nether" => Some(Self::Nether),
            "end" => Some(Self::End),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PortalPresenceData {
    pub active_kind: Option<PortalKind>,
    pub active_portal_kind: Option<Arc<str>>,
    pub charge_ticks: u16,
    pub must_exit_portal: bool,
    pub exit_clearance_ticks: u16,
    pub required_clearance_ticks: u16,
    pub cooldown_ticks: u16,
    pub pending_post_transfer_cooldown: u16,
}

impl Default for PortalPresenceData {
    fn default() -> Self {
        Self {
            active_kind: None,
            active_portal_kind: None,
            charge_ticks: 0,
            must_exit_portal: false,
            exit_clearance_ticks: 0,
            required_clearance_ticks: EXIT_CLEARANCE_TICKS,
            cooldown_ticks: 0,
            pending_post_transfer_cooldown: PORTAL_POST_TRANSFER_COOLDOWN_TICKS,
        }
    }
}

pub type PortalPlayerStateData = PortalPresenceData;

/// Per-entity (player or non-player mob/inanimate) portal charge & anti-retrigger fence state.
#[derive(Component, Clone, Debug, Default)]
pub struct PortalPresenceState {
    pub inner: Arc<RwLock<PortalPresenceData>>,
}

impl PortalPresenceState {
    pub fn new() -> Self {
        Self::default()
    }
}

pub type PortalPlayerState = PortalPresenceState;

/// Key uniquely identifying an in-flight portal transit job across ECS entities and item drops.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PortalTravelerKey {
    Entity(EntityId),
    ItemDrop {
        world_id: MinecraftWorldId,
        handle: DropHandle,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortalTravelerClass {
    Player,
    NonPlayerEntity,
    ItemDrop,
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
        preload_failed: bool,
    },
    PlanningWorker {
        rx: std::sync::Mutex<Receiver<(u64, WorldInstanceId, Option<PortalDestinationPlan>)>>,
        ticks_elapsed: u32,
    },
    WaitingBlockCommit {
        pending_req_ids: HashSet<u64>,
        plan: PortalDestinationPlan,
        ticks_elapsed: u32,
    },
}

struct ActivePortalPrep {
    operation_id: u64,
    key: PortalTravelerKey,
    traveler_class: PortalTravelerClass,
    portal: Arc<PortalCompiled>,
    source_space_id: MinecraftWorldId,
    source_instance_id: WorldInstanceId,
    departure_pos: Position,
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

impl ActivePortalPrep {
    fn clone_metadata_for_commit(&self) -> Self {
        Self {
            operation_id: self.operation_id,
            key: self.key.clone(),
            traveler_class: self.traveler_class,
            portal: Arc::clone(&self.portal),
            source_space_id: self.source_space_id.clone(),
            source_instance_id: self.source_instance_id,
            departure_pos: self.departure_pos,
            target_space_id: self.target_space_id.clone(),
            target_instance_id: self.target_instance_id,
            target_min_y: self.target_min_y,
            target_max_y: self.target_max_y,
            ideal_x: self.ideal_x,
            ideal_y: self.ideal_y,
            ideal_z: self.ideal_z,
            search_radius: self.search_radius,
            preferred_axis: self.preferred_axis,
            preferred_yaw: self.preferred_yaw,
            preferred_pitch: self.preferred_pitch,
            spawn_platform: self.spawn_platform,
            is_respawn_return: self.is_respawn_return,
            stage: PortalPrepStage::LoadingChunks {
                waiters: Vec::new(),
                ticks_elapsed: 0,
                preload_failed: false,
            },
        }
    }
}

/// Coordinates async portal destination chunk preloading, background worker portal
/// search/layout, block commit barriers, and cross-dimension transfers.
#[derive(Resource, Default)]
pub struct PortalTransitCoordinator {
    pending: HashMap<PortalTravelerKey, ActivePortalPrep>,
    receipt_reader: ManualEventReader<TransferReceipt>,
    block_result_reader: ManualEventReader<BlockChangeResult>,
    palette: CachedPortalPalette,
    active_workers: Arc<AtomicUsize>,
    entity_scan_cursor: usize,
    drop_scan_cursor: usize,
}

impl PortalTransitCoordinator {
    pub fn in_flight_count(&self) -> usize {
        self.pending.len()
    }

    pub fn non_player_in_flight_count(&self) -> usize {
        self.pending
            .values()
            .filter(|prep| prep.traveler_class != PortalTravelerClass::Player)
            .count()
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
                // 带前置期望：Region 并行下流体可能已抢先占据该格。若此时它不再是
                // 传送门方块，写入被拒绝，水流不会被抹成空气。
                let Some(expectation) = block_snapshot(&manager, &world_id, &pane_pos) else {
                    continue;
                };
                if !palette.is_nether_portal(expectation.state) {
                    continue;
                }
                let _ = change_queue.try_push_with_expectation(
                    BlockChange {
                        world_id: world_id.clone(),
                        position: pane_pos,
                        layer: 0,
                        state: palette.air,
                        cause: BlockChangeCause::Command,
                        // 清理必须让客户端立刻重绘，否则会留下"幽灵"传送门方块。
                        flags: update_flags::DEFAULT,
                    },
                    expectation,
                );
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
                            // 激活填充同样带前置期望：并发流体/玩家改动会让写入安全失败，
                            // 而不是把已变化的格子覆盖成传送门。
                            let Some(expectation) = block_snapshot(&manager, &world_id, fill_pos)
                            else {
                                continue;
                            };
                            let _ = change_queue.try_push_with_expectation(
                                BlockChange {
                                    world_id: world_id.clone(),
                                    position: *fill_pos,
                                    layer: 0,
                                    state: end_portal_id,
                                    cause: BlockChangeCause::Command,
                                    // 末地传送门 3x3 必须在激活瞬间对客户端可见。
                                    flags: update_flags::DEFAULT,
                                },
                                expectation,
                            );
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
                        let Some(expectation) = block_snapshot(&manager, &world_id, &tile_pos)
                        else {
                            continue;
                        };
                        if !palette.is_end_portal(expectation.state) {
                            continue;
                        }
                        let _ = change_queue.try_push_with_expectation(
                            BlockChange {
                                world_id: world_id.clone(),
                                position: tile_pos,
                                layer: 0,
                                state: palette.air,
                                cause: BlockChangeCause::Command,
                                // 同上：碎裂的末地传送门方块必须立即从客户端消失。
                                flags: update_flags::DEFAULT,
                            },
                            expectation,
                        );
                    }
                }
            }
        }
    }
}

/// Runs every tick in `Update` BEFORE `transfer_tick`:
/// - consumes `TransferReceipt` and `BlockChangeResult` events cleanly via `ManualEventReader`
///   (zero dual-`EventReader` lock hazard);
/// - advances async chunk-preload, worker planning, and `WaitingBlockCommit` barriers;
/// - scans players (`MinecraftClient`), non-player ECS entities (`MinecraftEntity`), and
///   dropped items (`ItemDropStore`) against data-driven `sc:portal` definitions.
pub fn portal_transit_tick(
    world: World,
    mut coordinator: ResMut<PortalTransitCoordinator>,
    mut change_queue: ResMut<BlockChangeQueue>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    // 1a. Drain TransferReceipt events via ManualEventReader.
    if let Some(receipts) = world.get_resource::<Events<TransferReceipt>>() {
        let drained: Vec<TransferReceipt> =
            coordinator.receipt_reader.read(&receipts).cloned().collect();
        for receipt in drained {
            coordinator
                .pending
                .remove(&PortalTravelerKey::Entity(receipt.entity));
            if world.get_component::<MinecraftClient>(&receipt.entity).is_none() {
                continue;
            }
            let state = ensure_portal_state(&world, &receipt.entity);
            let mut guard = state.inner.write();
            guard.active_kind = None;
            guard.active_portal_kind = None;
            guard.charge_ticks = 0;
            match receipt.outcome {
                TransferOutcome::Succeeded => {
                    guard.must_exit_portal = true;
                    guard.exit_clearance_ticks = 0;
                    guard.cooldown_ticks = guard
                        .cooldown_ticks
                        .max(guard.pending_post_transfer_cooldown);
                }
                TransferOutcome::Aborted(_) => {
                    guard.cooldown_ticks = guard.cooldown_ticks.max(20);
                }
            }
        }
    }

    // 1b. Drain BlockChangeResult events via ManualEventReader (for WaitingBlockCommit barriers).
    let mut applied_results: HashMap<u64, bool> = HashMap::new();
    if let Some(block_results) = world.get_resource::<Events<BlockChangeResult>>() {
        for res in coordinator.block_result_reader.read(&block_results) {
            applied_results.insert(res.request_id, res.applied);
        }
    }

    let palette = coordinator.palette.get_or_build(&world);
    let executor = world.get_resource::<WorldChunkExecutor>();
    let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
        return;
    };

    // 2. Advance in-flight async portal preloads / worker planner jobs / block commit barriers.
    let transfer_busy: HashSet<EntityId> = world
        .get_resource::<TransferCoordinator>()
        .map(|tc| {
            coordinator
                .pending
                .keys()
                .filter_map(|k| match k {
                    PortalTravelerKey::Entity(e) if (*tc).is_transferring(e) => Some(*e),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let drop_live_snapshot: HashMap<(MinecraftWorldId, DropHandle), bool> = world
        .get_resource::<ItemDropStore>()
        .map(|store| {
            coordinator
                .pending
                .keys()
                .filter_map(|k| match k {
                    PortalTravelerKey::ItemDrop { world_id, handle } => {
                        Some(((world_id.clone(), *handle), store.is_handle_live(world_id, *handle)))
                    }
                    PortalTravelerKey::Entity(_) => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut ready_commits: Vec<(ActivePortalPrep, PortalDestinationPlan)> = Vec::new();
    let mut remove_keys: Vec<PortalTravelerKey> = Vec::new();
    let mut aborted_keys: Vec<PortalTravelerKey> = Vec::new();
    let active_workers = Arc::clone(&coordinator.active_workers);

    for (key, prep) in coordinator.pending.iter_mut() {
        let traveler_alive = match (&prep.key, prep.traveler_class) {
            (PortalTravelerKey::Entity(entity), PortalTravelerClass::Player) => {
                world.get_component::<MinecraftClient>(entity).is_some()
                    && world.get_component::<Dead>(entity).is_none()
                    && !transfer_busy.contains(entity)
            }
            (PortalTravelerKey::Entity(entity), PortalTravelerClass::NonPlayerEntity) => {
                world.get_component::<MinecraftEntity>(entity).is_some()
                    && world.get_component::<MinecraftClient>(entity).is_none()
                    && world.get_component::<Dead>(entity).is_none()
            }
            (PortalTravelerKey::ItemDrop { world_id, handle }, PortalTravelerClass::ItemDrop) => {
                drop_live_snapshot
                    .get(&(world_id.clone(), *handle))
                    .copied()
                    .unwrap_or(false)
            }
            _ => false,
        };
        if !traveler_alive {
            remove_keys.push(key.clone());
            continue;
        }

        let Some(src_live) = manager.get_world(&prep.source_space_id) else {
            remove_keys.push(key.clone());
            aborted_keys.push(key.clone());
            continue;
        };
        let Some(dst_live) = manager.get_world(&prep.target_space_id) else {
            remove_keys.push(key.clone());
            aborted_keys.push(key.clone());
            continue;
        };
        if src_live.instance_id != prep.source_instance_id
            || dst_live.instance_id != prep.target_instance_id
        {
            // Stale world instance rejected fail-closed.
            remove_keys.push(key.clone());
            aborted_keys.push(key.clone());
            continue;
        }

        enum Transition {
            None,
            Cancel,
            StartWorker,
            Planned(PortalDestinationPlan),
            ReadyToCommit(PortalDestinationPlan),
        }

        let transition = match &mut prep.stage {
            PortalPrepStage::LoadingChunks {
                waiters,
                ticks_elapsed,
                preload_failed,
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
                                let (chunk_key, _cpos, _) = waiters.swap_remove(i);
                                match outcome.as_ref() {
                                    Ok(None) => {
                                        let _ = dst_live.chunk_provider.insert_empty_chunk(
                                            chunk_key,
                                            prep.target_min_y,
                                            prep.target_max_y,
                                        );
                                    }
                                    Err(err) => {
                                        log::warn!("[portal] preload chunk failed: {err}");
                                        *preload_failed = true;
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
                    if *preload_failed {
                        Transition::Cancel
                    } else if all_ready {
                        match prep.portal.arrival {
                            PortalArrivalCompiled::LinkOrBuildPortal => Transition::StartWorker,
                            PortalArrivalCompiled::PlatformOrRespawn => {
                                if prep.spawn_platform == SpawnPlatformKind::ObsidianPlatform {
                                    let allow_build = prep.traveler_class
                                        == PortalTravelerClass::Player
                                        || prep.portal.entities.non_player_can_create_structure;
                                    if allow_build {
                                        let (landing, yaw, blocks) =
                                            plan_end_spawn_platform(&palette);
                                        Transition::Planned(PortalDestinationPlan {
                                            landing_position: landing,
                                            yaw,
                                            blocks_to_build: blocks,
                                            reused_existing: false,
                                        })
                                    } else {
                                        let floor_exists = block_at(
                                            &manager,
                                            &prep.target_space_id,
                                            &BlockPosition::new(
                                                END_PLATFORM_CENTER_X,
                                                END_PLATFORM_FLOOR_Y,
                                                END_PLATFORM_CENTER_Z,
                                            ),
                                        )
                                        .is_some_and(|id| palette.is_solid_ground(id));
                                        if floor_exists {
                                            Transition::Planned(PortalDestinationPlan {
                                                landing_position: Position::new(
                                                    END_PLATFORM_CENTER_X as f32 + 0.5,
                                                    (END_PLATFORM_FLOOR_Y + 1) as f32,
                                                    END_PLATFORM_CENTER_Z as f32 + 0.5,
                                                ),
                                                yaw: 90.0,
                                                blocks_to_build: Vec::new(),
                                                reused_existing: true,
                                            })
                                        } else {
                                            Transition::Cancel
                                        }
                                    }
                                } else if prep.is_respawn_return {
                                    if let PortalTravelerKey::Entity(entity) = prep.key {
                                        if prep.traveler_class == PortalTravelerClass::Player {
                                            let (rx, ry, rz) = resolve_end_exit_coords(
                                                &world,
                                                &entity,
                                                &prep.source_space_id,
                                                dst_live,
                                            );
                                            Transition::Planned(PortalDestinationPlan {
                                                landing_position: Position::new(rx, ry, rz),
                                                yaw: prep.preferred_yaw,
                                                blocks_to_build: Vec::new(),
                                                reused_existing: true,
                                            })
                                        } else {
                                            let safe = dst_live.get_safe_spawn_position();
                                            Transition::Planned(PortalDestinationPlan {
                                                landing_position: Position::new(
                                                    safe.x, safe.y, safe.z,
                                                ),
                                                yaw: prep.preferred_yaw,
                                                blocks_to_build: Vec::new(),
                                                reused_existing: true,
                                            })
                                        }
                                    } else {
                                        let safe = dst_live.get_safe_spawn_position();
                                        Transition::Planned(PortalDestinationPlan {
                                            landing_position: Position::new(safe.x, safe.y, safe.z),
                                            yaw: prep.preferred_yaw,
                                            blocks_to_build: Vec::new(),
                                            reused_existing: true,
                                        })
                                    }
                                } else {
                                    let safe = dst_live.get_safe_spawn_position();
                                    Transition::Planned(PortalDestinationPlan {
                                        landing_position: Position::new(safe.x, safe.y, safe.z),
                                        yaw: prep.preferred_yaw,
                                        blocks_to_build: Vec::new(),
                                        reused_existing: true,
                                    })
                                }
                            }
                            PortalArrivalCompiled::DimensionSpawn => {
                                let safe = dst_live.get_safe_spawn_position();
                                Transition::Planned(PortalDestinationPlan {
                                    landing_position: Position::new(safe.x, safe.y, safe.z),
                                    yaw: prep.preferred_yaw,
                                    blocks_to_build: Vec::new(),
                                    reused_existing: true,
                                })
                            }
                            PortalArrivalCompiled::FixedPosition { x, y, z } => {
                                Transition::Planned(PortalDestinationPlan {
                                    landing_position: Position::new(
                                        x as f32 + 0.5,
                                        y as f32,
                                        z as f32 + 0.5,
                                    ),
                                    yaw: prep.preferred_yaw,
                                    blocks_to_build: Vec::new(),
                                    reused_existing: true,
                                })
                            }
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
                        Ok((op_id, inst_id, maybe_plan)) => {
                            if op_id == prep.operation_id && inst_id == prep.target_instance_id {
                                match maybe_plan {
                                    Some(plan) => Transition::Planned(plan),
                                    None => Transition::Cancel,
                                }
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
            PortalPrepStage::WaitingBlockCommit {
                pending_req_ids,
                plan,
                ticks_elapsed,
            } => {
                *ticks_elapsed += 1;
                let mut failed = false;
                pending_req_ids.retain(|req_id| match applied_results.get(req_id) {
                    Some(true) => false,
                    Some(false) => {
                        failed = true;
                        true
                    }
                    None => true,
                });
                if failed || *ticks_elapsed > MAX_PORTAL_PREP_TICKS {
                    Transition::Cancel
                } else if pending_req_ids.is_empty() {
                    Transition::ReadyToCommit(plan.clone())
                } else {
                    Transition::None
                }
            }
        };

        match transition {
            Transition::None => {}
            Transition::Cancel => {
                remove_keys.push(key.clone());
                aborted_keys.push(key.clone());
            }
            Transition::StartWorker => {
                if active_workers.load(Ordering::Acquire) >= MAX_CONCURRENT_PORTAL_WORKERS {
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
                let portal_kind: String = prep.portal.kind.to_string();
                let frame_block: String = prep
                    .portal
                    .link_spec
                    .as_ref()
                    .map(|s| s.frame_block.to_string())
                    .unwrap_or_else(|| "minecraft:obsidian".to_string());
                let allow_create_structure = prep.traveler_class == PortalTravelerClass::Player
                    || prep.portal.entities.non_player_can_create_structure;
                let (tx, rx) = mpsc::channel();

                workers_ref.fetch_add(1, Ordering::AcqRel);
                let spawn_res = std::thread::Builder::new()
                    .name("sc-portal-planner".to_string())
                    .spawn(move || {
                        let plan = plan_portal_link_with_options(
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
                            PortalLinkPlanOptions {
                                portal_kind: &portal_kind,
                                frame_block: &frame_block,
                                allow_create_structure,
                            },
                        );
                        let _ = tx.send((op_id, inst_id, plan));
                        workers_ref.fetch_sub(1, Ordering::AcqRel);
                    });
                if spawn_res.is_err() {
                    active_workers.fetch_sub(1, Ordering::AcqRel);
                    remove_keys.push(key.clone());
                    aborted_keys.push(key.clone());
                } else {
                    prep.stage = PortalPrepStage::PlanningWorker {
                        rx: std::sync::Mutex::new(rx),
                        ticks_elapsed: 0,
                    };
                }
            }
            Transition::Planned(plan) => {
                if prep.traveler_class != PortalTravelerClass::Player
                    && !plan.blocks_to_build.is_empty()
                    && world.get_resource::<Events<BlockChangeResult>>().is_some()
                {
                    let mut req_ids = HashSet::with_capacity(plan.blocks_to_build.len());
                    for (pos, state) in &plan.blocks_to_build {
                        let req_id = change_queue.push(BlockChange {
                            world_id: prep.target_space_id.clone(),
                            position: *pos,
                            layer: 0,
                            state: *state,
                            cause: BlockChangeCause::Generation,
                            flags: update_flags::DEFAULT | update_flags::NO_GRAPHIC,
                        });
                        req_ids.insert(req_id);
                    }
                    prep.stage = PortalPrepStage::WaitingBlockCommit {
                        pending_req_ids: req_ids,
                        plan,
                        ticks_elapsed: 0,
                    };
                } else {
                    for (pos, state) in &plan.blocks_to_build {
                        let _ = change_queue.push(BlockChange {
                            world_id: prep.target_space_id.clone(),
                            position: *pos,
                            layer: 0,
                            state: *state,
                            cause: BlockChangeCause::Generation,
                            flags: update_flags::DEFAULT | update_flags::NO_GRAPHIC,
                        });
                    }
                    remove_keys.push(key.clone());
                    ready_commits.push((prep.clone_metadata_for_commit(), plan));
                }
            }
            Transition::ReadyToCommit(plan) => {
                remove_keys.push(key.clone());
                ready_commits.push((prep.clone_metadata_for_commit(), plan));
            }
        }
    }

    for key in remove_keys {
        coordinator.pending.remove(&key);
    }
    for key in aborted_keys {
        if let PortalTravelerKey::Entity(entity) = key {
            if let Some(state_comp) = world.get_component::<PortalPresenceState>(&entity) {
                let mut guard = state_comp.inner.write();
                guard.active_kind = None;
                guard.active_portal_kind = None;
                guard.charge_ticks = 0;
                guard.cooldown_ticks = guard.cooldown_ticks.max(20);
            }
        }
    }

    // Deterministic commit ordering regardless of HashMap iteration order.
    ready_commits.sort_by_key(|(prep, _)| prep.operation_id);

    // Commit completed portal transfers atomically on the owner tick thread.
    let mut transfer_requests = Vec::new();
    for (prep, plan) in ready_commits {
        let Some(dst_live) = manager.get_world(&prep.target_space_id) else {
            continue;
        };
        if dst_live.instance_id != prep.target_instance_id {
            continue;
        }

        if let Some(sound_name) = prep.portal.travel_sound.as_deref() {
            let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
            publisher.publish(PlaySound {
                world_id: prep.source_space_id.clone(),
                cue: SoundCue::from_spec(sound_name),
                data: 0,
                x: prep.departure_pos.x,
                y: prep.departure_pos.y,
                z: prep.departure_pos.z,
            });
        }

        match (prep.key.clone(), prep.traveler_class) {
            (PortalTravelerKey::Entity(entity), PortalTravelerClass::Player) => {
                if let Some(state_comp) = world.get_component::<PortalPresenceState>(&entity) {
                    let mut guard = state_comp.inner.write();
                    guard.active_kind = None;
                    guard.active_portal_kind = None;
                    guard.charge_ticks = 0;
                    guard.must_exit_portal = true;
                    guard.exit_clearance_ticks = 0;
                    guard.required_clearance_ticks = prep.portal.exit_clearance_ticks;
                    guard.cooldown_ticks = prep.portal.cooldown_ticks;
                    guard.pending_post_transfer_cooldown = prep.portal.cooldown_ticks;
                }
                transfer_requests.push(TransferRequest {
                    entity,
                    target_space_id: prep.target_space_id,
                    target_position: plan.landing_position,
                    yaw: Some(plan.yaw),
                    pitch: Some(prep.preferred_pitch),
                    respawn: prep.is_respawn_return,
                });
            }
            (PortalTravelerKey::Entity(entity), PortalTravelerClass::NonPlayerEntity) => {
                commit_non_player_ecs_transfer(
                    &world,
                    &entity,
                    &prep,
                    &plan,
                    dst_live,
                    &mut outbox,
                );
            }
            (PortalTravelerKey::ItemDrop { world_id, handle }, PortalTravelerClass::ItemDrop) => {
                if let Some(mut drop_store) = world.get_resource_mut::<ItemDropStore>() {
                    let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
                    let _ = drop_store.transfer_drop_between_worlds(
                        &world_id,
                        handle,
                        &prep.target_space_id,
                        plan.landing_position,
                        prep.portal.entities.non_player_cooldown_ticks,
                        &mut publisher,
                    );
                }
            }
            _ => {}
        }
    }

    if !transfer_requests.is_empty() {
        if let Some(mut events) = world.get_resource_mut::<Events<TransferRequest>>() {
            for req in transfer_requests {
                events.send(req);
            }
        }
    }

    // 3a. Scan players (`MinecraftClient`) for portal immersion & charge progression.
    let tc_busy_ref = world.get_resource::<TransferCoordinator>();
    for entity in world.entities_with_component::<MinecraftClient>() {
        if world.get_component::<Dead>(&entity).is_some() {
            continue;
        }
        let traveler_key = PortalTravelerKey::Entity(entity);
        if coordinator.pending.contains_key(&traveler_key) {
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

        let overlap = detect_entity_overlapping_portal(
            &manager,
            &world_id,
            &pos,
            &physics.aabb,
            &palette,
            |p| p.entities.players,
        );

        let state_comp = ensure_portal_state(&world, &entity);
        let start_transit = advance_portal_presence_state(
            &state_comp,
            &overlap,
            &world_id,
            &pos,
            &world,
            &mut outbox,
            |portal| {
                let req = if creative {
                    portal.charge_ticks_creative
                } else {
                    portal.charge_ticks_survival
                };
                (req, !creative)
            },
        );

        let Some(portal) = start_transit else {
            continue;
        };
        if coordinator.pending.len() >= MAX_CONCURRENT_PORTAL_JOBS {
            log::warn!(
                "[portal] transit queue full ({MAX_CONCURRENT_PORTAL_JOBS}), skipping player trigger"
            );
            continue;
        }

        if !try_enqueue_portal_prep(
            &mut coordinator,
            traveler_key,
            PortalTravelerClass::Player,
            portal,
            src_world,
            &manager,
            executor.as_deref(),
            pos,
            rot.yaw,
            rot.pitch,
        ) {
            let mut guard = state_comp.inner.write();
            guard.cooldown_ticks = guard.cooldown_ticks.max(20);
        }
    }

    // 3b. Bounded scan of non-player ECS entities (`MinecraftEntity` without `MinecraftClient`).
    let mut non_player_entities: Vec<EntityId> = world
        .entities_with_component::<MinecraftEntity>()
        .into_iter()
        .filter(|e| {
            world.get_component::<MinecraftClient>(e).is_none()
                && world.get_component::<Dead>(e).is_none()
                && !coordinator
                    .pending
                    .contains_key(&PortalTravelerKey::Entity(*e))
        })
        .collect();
    if !non_player_entities.is_empty() {
        let total = non_player_entities.len();
        let start = coordinator.entity_scan_cursor % total;
        let count = total.min(MAX_NON_PLAYER_PORTAL_SCANS_PER_TICK);
        for step in 0..count {
            let entity = non_player_entities[(start + step) % total];
            let (Some(world_id), Some(transform), Some(mc_entity)) = (
                world.get_component::<MinecraftWorldId>(&entity),
                world.get_component::<Transform>(&entity),
                world.get_component::<MinecraftEntity>(&entity),
            ) else {
                continue;
            };
            let Some(src_world) = manager.get_world(&world_id) else {
                continue;
            };
            let identifier = mc_entity
                .description
                .as_ref()
                .map(|d| d.identifier.as_str())
                .unwrap_or("");
            let is_mob = world.get_component::<MinecraftMob>(&entity).is_some();
            let aabb = world
                .get_component::<PhysicsBody>(&entity)
                .map(|b| b.aabb)
                .unwrap_or(NON_PLAYER_FALLBACK_AABB);
            let (pos, rot) = {
                let tf = transform.read();
                (tf.position, tf.rotation)
            };

            let overlap =
                detect_entity_overlapping_portal(&manager, &world_id, &pos, &aabb, &palette, |p| {
                    p.entities.permits_ecs_entity(identifier, is_mob)
                });

            let existing_state = world
                .get_component::<PortalPresenceState>(&entity)
                .map(|c| c.as_ref().clone());
            if existing_state.is_none() && !overlap.touched_any_portal {
                continue;
            }
            let state_comp = existing_state.unwrap_or_else(|| ensure_portal_state(&world, &entity));
            let start_transit = advance_portal_presence_state(
                &state_comp,
                &overlap,
                &world_id,
                &pos,
                &world,
                &mut outbox,
                |portal| (portal.entities.charge_ticks_non_player, true),
            );
            let Some(portal) = start_transit else {
                continue;
            };
            if coordinator.pending.len() >= MAX_CONCURRENT_PORTAL_JOBS
                || coordinator.non_player_in_flight_count() >= MAX_NON_PLAYER_PORTAL_JOBS
            {
                break;
            }

            if !try_enqueue_portal_prep(
                &mut coordinator,
                PortalTravelerKey::Entity(entity),
                PortalTravelerClass::NonPlayerEntity,
                portal,
                src_world,
                &manager,
                executor.as_deref(),
                pos,
                rot.yaw,
                rot.pitch,
            ) {
                let mut guard = state_comp.inner.write();
                guard.cooldown_ticks = guard.cooldown_ticks.max(20);
            }
        }
        coordinator.entity_scan_cursor = (start + count) % total;
    } else {
        coordinator.entity_scan_cursor = 0;
    }
    non_player_entities.clear();

    // 3c. Bounded scan of lightweight `ItemDrop` entities (`ItemDropStore`).
    let drop_candidates = world
        .get_resource::<ItemDropStore>()
        .map(|store| {
            store.collect_portal_drop_candidates(
                &mut coordinator.drop_scan_cursor,
                MAX_NON_PLAYER_PORTAL_SCANS_PER_TICK,
            )
        })
        .unwrap_or_default();

    if !drop_candidates.is_empty() {
        let mut drop_updates: Vec<(MinecraftWorldId, DropHandle, Option<Arc<str>>, u16, Option<u16>)> =
            Vec::new();
        for cand in drop_candidates {
            if cand.portal_cooldown_ticks > 0 {
                continue;
            }
            let traveler_key = PortalTravelerKey::ItemDrop {
                world_id: cand.world_id.clone(),
                handle: cand.handle,
            };
            if coordinator.pending.contains_key(&traveler_key) {
                continue;
            }
            let Some(src_world) = manager.get_world(&cand.world_id) else {
                continue;
            };
            let overlap = detect_entity_overlapping_portal(
                &manager,
                &cand.world_id,
                &cand.position,
                &ITEM_DROP_PORTAL_AABB,
                &palette,
                |p| p.entities.items,
            );
            if let Some(portal) = overlap.triggered_portal {
                let next_charge = if cand.portal_kind.as_deref() == Some(portal.kind.as_ref()) {
                    cand.portal_charge_ticks.saturating_add(1)
                } else {
                    1
                };
                if next_charge >= portal.entities.charge_ticks_non_player {
                    if coordinator.pending.len() >= MAX_CONCURRENT_PORTAL_JOBS
                        || coordinator.non_player_in_flight_count() >= MAX_NON_PLAYER_PORTAL_JOBS
                    {
                        continue;
                    }
                    if try_enqueue_portal_prep(
                        &mut coordinator,
                        traveler_key,
                        PortalTravelerClass::ItemDrop,
                        portal,
                        src_world,
                        &manager,
                        executor.as_deref(),
                        cand.position,
                        0.0,
                        0.0,
                    ) {
                        drop_updates.push((cand.world_id, cand.handle, None, 0, None));
                    } else {
                        drop_updates.push((cand.world_id, cand.handle, None, 0, Some(20)));
                    }
                } else {
                    drop_updates.push((
                        cand.world_id,
                        cand.handle,
                        Some(Arc::from(portal.kind.as_ref())),
                        next_charge,
                        None,
                    ));
                }
            } else if cand.portal_kind.is_some() || cand.portal_charge_ticks > 0 {
                drop_updates.push((cand.world_id, cand.handle, None, 0, None));
            }
        }

        if !drop_updates.is_empty() {
            if let Some(mut drop_store) = world.get_resource_mut::<ItemDropStore>() {
                for (wid, handle, kind, charge, cooldown) in drop_updates {
                    drop_store.update_drop_portal_state(&wid, handle, kind, charge, cooldown);
                }
            }
        }
    }
}

fn commit_non_player_ecs_transfer(
    world: &World,
    entity: &EntityId,
    prep: &ActivePortalPrep,
    plan: &PortalDestinationPlan,
    dst_live: &MinecraftWorld,
    outbox: &mut NetworkOutbox,
) {
    if prep.source_space_id != prep.target_space_id
        && living_entity_count(world, &prep.target_space_id) >= MAX_SPAWNED_ENTITIES_PER_WORLD
    {
        if let Some(state_comp) = world.get_component::<PortalPresenceState>(entity) {
            let mut guard = state_comp.inner.write();
            guard.active_kind = None;
            guard.active_portal_kind = None;
            guard.charge_ticks = 0;
            guard.cooldown_ticks = guard.cooldown_ticks.max(20);
        }
        return;
    }

    {
        let mut publisher = IntentPublisher::new(outbox).with_world(world);
        fence_entity_visibility(world, entity, &mut publisher);
    }
    crate::region::fence_entity_region(world, entity);
    world.remove_component::<crate::region::Migrating<crate::region::RegionId>>(entity);

    world.remove_component::<MinecraftWorldId>(entity);
    world.add_component(entity, prep.target_space_id.clone());

    if let Some(gw_id) = world
        .get_resource::<GameWorldMap>()
        .and_then(|map| map.find_by_world(&prep.target_space_id))
    {
        world.remove_component::<EntityLocation>(entity);
        world.add_component(entity, EntityLocation::from_world(dst_live, gw_id));
        let dst_region = crate::region::region_of_world_pos(
            gw_id,
            plan.landing_position.x,
            plan.landing_position.z,
        );
        crate::region::ensure_entity_region(world, entity, dst_region);
    }

    if let Some(transform) = world.get_component::<Transform>(entity) {
        let mut t = transform.inner.write();
        t.position = plan.landing_position;
        t.velocity = Velocity::new(0.0, 0.0, 0.0);
        t.on_ground = false;
        t.rotation = Rotation {
            yaw: plan.yaw,
            pitch: prep.preferred_pitch,
            head_yaw: plan.yaw,
        };
    }

    let state_comp = ensure_portal_state(world, entity);
    let mut guard = state_comp.inner.write();
    guard.active_kind = None;
    guard.active_portal_kind = None;
    guard.charge_ticks = 0;
    guard.must_exit_portal = true;
    guard.exit_clearance_ticks = 0;
    guard.required_clearance_ticks = prep.portal.exit_clearance_ticks;
    guard.cooldown_ticks = prep.portal.entities.non_player_cooldown_ticks;
}

fn advance_portal_presence_state<F>(
    state_comp: &PortalPresenceState,
    overlap: &PortalOverlapHit,
    world_id: &MinecraftWorldId,
    pos: &Position,
    world: &World,
    outbox: &mut NetworkOutbox,
    charge_policy: F,
) -> Option<Arc<PortalCompiled>>
where
    F: Fn(&PortalCompiled) -> (u16, bool),
{
    let mut guard = state_comp.inner.write();
    if guard.cooldown_ticks > 0 {
        guard.cooldown_ticks -= 1;
    }
    if guard.must_exit_portal {
        if overlap.touched_any_portal {
            guard.exit_clearance_ticks = 0;
            guard.charge_ticks = 0;
            guard.active_kind = None;
            guard.active_portal_kind = None;
        } else {
            guard.exit_clearance_ticks = guard.exit_clearance_ticks.saturating_add(1);
            if guard.exit_clearance_ticks >= guard.required_clearance_ticks
                && guard.cooldown_ticks == 0
            {
                guard.must_exit_portal = false;
                guard.exit_clearance_ticks = 0;
            }
        }
        return None;
    }

    if let Some(portal) = overlap.triggered_portal.as_ref() {
        if guard.cooldown_ticks > 0 {
            return None;
        }
        if guard.active_portal_kind.as_deref() != Some(portal.kind.as_ref()) {
            guard.active_portal_kind = Some(Arc::from(portal.kind.as_ref()));
            guard.active_kind = PortalKind::from_str(portal.kind.as_ref());
            guard.charge_ticks = 0;
        }
        guard.charge_ticks = guard.charge_ticks.saturating_add(1);

        let (required, allow_trigger_sound) = charge_policy(portal);
        if allow_trigger_sound && required > 1 && guard.charge_ticks < required {
            if let Some(sound_name) = portal.trigger_sound.as_deref() {
                let interval = portal.trigger_sound_interval.max(1);
                if (guard.charge_ticks - 1).is_multiple_of(interval) {
                    let mut publisher = IntentPublisher::new(outbox).with_world(world);
                    publisher.publish(PlaySound {
                        world_id: world_id.clone(),
                        cue: SoundCue::from_spec(sound_name),
                        data: 0,
                        x: pos.x,
                        y: pos.y,
                        z: pos.z,
                    });
                }
            }
        }
        if guard.charge_ticks >= required {
            guard.charge_ticks = 0;
            return Some(Arc::clone(portal));
        }
        None
    } else {
        guard.active_kind = None;
        guard.active_portal_kind = None;
        guard.charge_ticks = 0;
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn try_enqueue_portal_prep(
    coordinator: &mut PortalTransitCoordinator,
    key: PortalTravelerKey,
    traveler_class: PortalTravelerClass,
    portal: Arc<PortalCompiled>,
    src_world: &MinecraftWorld,
    manager: &MinecraftWorldManager,
    executor: Option<&WorldChunkExecutor>,
    pos: Position,
    yaw: f32,
    pitch: f32,
) -> bool {
    let Some(dst_world) = resolve_destination_world(manager, src_world, &portal.destination)
    else {
        return false;
    };

    let (dst_min_y, dst_max_y) = dst_world.vertical_bounds();
    let src_scale = effective_coordinate_scale(src_world, manager);
    let dst_scale = effective_coordinate_scale(dst_world, manager);
    let ratio = src_scale / dst_scale;
    let ideal_x = (pos.x as f64 * ratio).round() as i32;
    let ideal_z = (pos.z as f64 * ratio).round() as i32;
    let ideal_y =
        (pos.y.floor() as i32).clamp(dst_min_y + 2, (dst_max_y - 6).max(dst_min_y + 2));

    let is_respawn_return = matches!(portal.arrival, PortalArrivalCompiled::PlatformOrRespawn)
        && dst_world.dimension_type.portal.spawn_platform == SpawnPlatformKind::None
        && dst_world.dimension_type.visual_kind == DimensionVisualKind::Overworld;

    let (search_radius, preload_targets): (i32, Vec<ChunkPosition>) = match portal.arrival {
        PortalArrivalCompiled::LinkOrBuildPortal => {
            let default_spec = PortalLinkBuildCompiled::default();
            let spec = portal.link_spec.as_ref().unwrap_or(&default_spec);
            let (radius, chunk_rad) = if dst_scale > src_scale {
                (
                    spec.compressed_search_radius,
                    nether::NETHER_PRELOAD_CHUNK_RADIUS,
                )
            } else {
                (
                    spec.expanded_search_radius,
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
        PortalArrivalCompiled::PlatformOrRespawn => {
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
        PortalArrivalCompiled::DimensionSpawn => {
            let safe = dst_world.get_safe_spawn_position();
            (
                0,
                vec![ChunkPosition::from_world(
                    safe.x.floor() as i32,
                    safe.z.floor() as i32,
                )],
            )
        }
        PortalArrivalCompiled::FixedPosition { x, y: _, z } => {
            (0, vec![ChunkPosition::from_world(x, z)])
        }
    };

    let mut waiters = Vec::new();
    if let Some(exec) = executor {
        for cpos in preload_targets {
            let chunk_key = dst_world.chunk_key(cpos);
            if dst_world.chunk_provider.cached_chunk(chunk_key).is_some() {
                continue;
            }
            match exec.try_submit(
                dst_world.world_id.clone(),
                dst_world.chunk_provider.clone(),
                chunk_key,
                dst_min_y,
                dst_max_y,
            ) {
                Ok(rx) => waiters.push((chunk_key, cpos, rx)),
                Err(err) => {
                    log::warn!("[portal] preload submit busy: {err}");
                    return false;
                }
            }
        }
    }

    let op_id = NEXT_PORTAL_OP_ID.fetch_add(1, Ordering::Relaxed);
    coordinator.pending.insert(
        key.clone(),
        ActivePortalPrep {
            operation_id: op_id,
            key,
            traveler_class,
            portal,
            source_space_id: src_world.world_id.clone(),
            source_instance_id: src_world.instance_id,
            departure_pos: pos,
            target_space_id: dst_world.world_id.clone(),
            target_instance_id: dst_world.instance_id,
            target_min_y: dst_min_y,
            target_max_y: dst_max_y,
            ideal_x,
            ideal_y,
            ideal_z,
            search_radius,
            preferred_axis: NetherPortalAxis::from_yaw(yaw),
            preferred_yaw: yaw,
            preferred_pitch: pitch,
            spawn_platform: dst_world.dimension_type.portal.spawn_platform,
            is_respawn_return,
            stage: PortalPrepStage::LoadingChunks {
                waiters,
                ticks_elapsed: 0,
                preload_failed: false,
            },
        },
    );
    true
}

fn resolve_destination_world<'a>(
    manager: &'a MinecraftWorldManager,
    src_world: &MinecraftWorld,
    destination: &PortalDestinationCompiled,
) -> Option<&'a MinecraftWorld> {
    match destination {
        PortalDestinationCompiled::DimensionLink { channel } => {
            let target_ident = src_world.dimension_type.portal.resolve_target(channel)?;
            manager.resolve_sibling(&src_world.world_id, target_ident)
        }
        PortalDestinationCompiled::FixedDimension {
            dimension,
            world_group,
        } => match world_group {
            Some(group_name) => {
                let group = manager.get_group_by_name(group_name)?;
                manager.resolve_in_group(&group.id, dimension)
            }
            None => manager.resolve_sibling(&src_world.world_id, dimension),
        },
    }
}

fn ensure_portal_state(world: &World, entity: &EntityId) -> PortalPresenceState {
    if let Some(existing) = world.get_component::<PortalPresenceState>(entity) {
        return existing.as_ref().clone();
    }
    let created = PortalPresenceState::new();
    world.add_component(entity, created.clone());
    world
        .get_component::<PortalPresenceState>(entity)
        .map(|c| c.as_ref().clone())
        .unwrap_or(created)
}

#[derive(Default)]
struct PortalOverlapHit {
    touched_any_portal: bool,
    triggered_portal: Option<Arc<PortalCompiled>>,
}

fn detect_entity_overlapping_portal<F>(
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    pos: &Position,
    aabb: &Aabb,
    palette: &PortalPalette,
    permits: F,
) -> PortalOverlapHit
where
    F: Fn(&PortalCompiled) -> bool,
{
    const EPS: f32 = 1e-4;
    let min_x = (pos.x + aabb.min_x + EPS).floor() as i32;
    let max_x = (pos.x + aabb.max_x - EPS).floor() as i32;
    let min_y = (pos.y + aabb.min_y + EPS).floor() as i32;
    let max_y = (pos.y + aabb.max_y - EPS).floor() as i32;
    let min_z = (pos.z + aabb.min_z + EPS).floor() as i32;
    let max_z = (pos.z + aabb.max_z - EPS).floor() as i32;

    if max_x < min_x || max_y < min_y || max_z < min_z {
        return PortalOverlapHit::default();
    }
    // Sanity bound against huge custom AABBs.
    let max_x = max_x.min(min_x + 4);
    let max_y = max_y.min(min_y + 6);
    let max_z = max_z.min(min_z + 4);

    let mut hit = PortalOverlapHit::default();
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            for z in min_z..=max_z {
                let Some(id) = block_at(manager, world_id, &BlockPosition::new(x, y, z)) else {
                    continue;
                };
                let Some(portal) = palette.portal_of(id) else {
                    continue;
                };
                hit.touched_any_portal = true;
                if permits(portal) {
                    let replace = hit
                        .triggered_portal
                        .as_ref()
                        .is_none_or(|best| portal.priority > best.priority);
                    if replace {
                        hit.triggered_portal = Some(Arc::clone(portal));
                    }
                }
            }
        }
    }
    hit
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
