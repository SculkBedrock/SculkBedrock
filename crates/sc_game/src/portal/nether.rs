//! Nether Portal geometry detection, cascading breakdown, and worker-side 8:1 linker.
//!
//! All functions in this module are pure over chunk snapshots or read closures:
//! zero ECS locks or chunk write locks are held across generation/planning work.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use sc_block::position::BlockPosition;
use sc_entity::motion::Position;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::storage::ChunkColumn;

use super::palette::{PortalBlockAxis, PortalPalette};

/// Vanilla Nether portal interior bounds.
pub const MIN_PORTAL_INNER_WIDTH: i32 = 2;
pub const MAX_PORTAL_INNER_WIDTH: i32 = 21;
pub const MIN_PORTAL_INNER_HEIGHT: i32 = 3;
pub const MAX_PORTAL_INNER_HEIGHT: i32 = 21;

/// Maximum portal panes inspected in one cascading break BFS.
pub const MAX_PORTAL_BFS: usize = 512;

/// Vanilla Nether/Overworld portal search radii (horizontal blocks).
pub const NETHER_ENTRY_SEARCH_RADIUS: i32 = 16;
pub const OVERWORLD_ENTRY_SEARCH_RADIUS: i32 = 128;

/// Preload chunk half-width around the ideal Nether/Overworld arrival chunk.
/// `1` -> 3x3 chunks (+/-24..=16 blocks around center); `2` -> 5x5 chunks.
pub const NETHER_PRELOAD_CHUNK_RADIUS: i32 = 1;
pub const OVERWORLD_PRELOAD_CHUNK_RADIUS: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NetherPortalAxis {
    /// Horizontal span along X; plane normal along Z.
    X,
    /// Horizontal span along Z; plane normal along X.
    Z,
}

impl NetherPortalAxis {
    #[inline]
    pub const fn unit_h(self) -> (i32, i32) {
        match self {
            Self::X => (1, 0),
            Self::Z => (0, 1),
        }
    }

    #[inline]
    pub const fn unit_normal(self) -> (i32, i32) {
        match self {
            Self::X => (0, 1),
            Self::Z => (1, 0),
        }
    }

    #[inline]
    pub const fn as_portal_block_axis(self) -> PortalBlockAxis {
        match self {
            Self::X => PortalBlockAxis::X,
            Self::Z => PortalBlockAxis::Z,
        }
    }

    #[inline]
    pub fn portal_state(self, palette: &PortalPalette) -> Option<BlockRuntimeId> {
        match self {
            Self::X => palette.nether_portal_x.or(palette.nether_portal_unknown),
            Self::Z => palette.nether_portal_z.or(palette.nether_portal_unknown),
        }
    }

    #[inline]
    pub fn from_yaw(yaw_deg: f32) -> Self {
        let rad = yaw_deg.to_radians();
        // When facing mostly along Z (cos large), a portal perpendicular to view spans X;
        // when facing mostly along X (sin large), portal spans Z.
        if rad.cos().abs() >= rad.sin().abs() {
            Self::X
        } else {
            Self::Z
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetherPortalFrame {
    pub axis: NetherPortalAxis,
    /// Minimum horizontal block coordinate at the lowest interior row.
    pub bottom_origin: BlockPosition,
    pub width: i32,
    pub height: i32,
}

impl NetherPortalFrame {
    pub fn interior_positions(&self) -> Vec<BlockPosition> {
        let (dx, dz) = self.axis.unit_h();
        let mut out = Vec::with_capacity((self.width * self.height) as usize);
        for dy in 0..self.height {
            for w in 0..self.width {
                out.push(BlockPosition::new(
                    self.bottom_origin.x + dx * w,
                    self.bottom_origin.y + dy,
                    self.bottom_origin.z + dz * w,
                ));
            }
        }
        out
    }

    pub fn landing_position(&self) -> Position {
        let (dx, dz) = self.axis.unit_h();
        let center_h = self.width as f32 * 0.5;
        Position::new(
            self.bottom_origin.x as f32 + if dx != 0 { center_h } else { 0.5 },
            self.bottom_origin.y as f32,
            self.bottom_origin.z as f32 + if dz != 0 { center_h } else { 0.5 },
        )
    }
}

/// Output of the pure off-thread portal link search / destination builder.
#[derive(Clone, Debug)]
pub struct PortalDestinationPlan {
    pub landing_position: Position,
    pub yaw: f32,
    pub blocks_to_build: Vec<(BlockPosition, BlockRuntimeId)>,
    pub reused_existing: bool,
}

#[derive(Clone, Copy)]
enum FrameCheckMode {
    /// Detecting an unlit/ignitable portal frame starting at an empty/fire cell.
    ForIgnition,
    /// Verifying an already lit portal plane still has an intact enclosing obsidian frame.
    VerifyLit,
}

fn is_interior_valid(
    id: BlockRuntimeId,
    axis: NetherPortalAxis,
    mode: FrameCheckMode,
    palette: &PortalPalette,
) -> bool {
    match mode {
        FrameCheckMode::ForIgnition => {
            palette.is_replaceable_non_liquid(id)
                || palette
                    .nether_portal_axis(id)
                    .is_some_and(|a| a == axis.as_portal_block_axis() || a == PortalBlockAxis::Unknown)
        }
        FrameCheckMode::VerifyLit => palette
            .nether_portal_axis(id)
            .is_some_and(|a| a == axis.as_portal_block_axis() || a == PortalBlockAxis::Unknown),
    }
}

fn detect_frame_with_axis<F>(
    read_block: &F,
    min_y: i32,
    max_y: i32,
    origin: BlockPosition,
    axis: NetherPortalAxis,
    mode: FrameCheckMode,
    palette: &PortalPalette,
) -> Option<NetherPortalFrame>
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    if origin.y <= min_y || origin.y >= max_y {
        return None;
    }
    let start_id = read_block(origin)?;
    if !is_interior_valid(start_id, axis, mode, palette) {
        return None;
    }

    // 1. Walk downward to find the lowest interior row sitting directly atop obsidian.
    let mut bottom_y = origin.y;
    for _ in 0..=MAX_PORTAL_INNER_HEIGHT {
        if bottom_y <= min_y {
            return None;
        }
        let below = BlockPosition::new(origin.x, bottom_y - 1, origin.z);
        let below_id = read_block(below)?;
        if palette.is_nether_frame(below_id) {
            break;
        }
        if !is_interior_valid(below_id, axis, mode, palette) {
            return None;
        }
        bottom_y -= 1;
    }
    if !palette.is_nether_frame(read_block(BlockPosition::new(origin.x, bottom_y - 1, origin.z))?) {
        return None;
    }

    // 2. Scan left (-dh) at bottom_y to locate the left obsidian pillar.
    let (dx, dz) = axis.unit_h();
    let mut left_x = origin.x;
    let mut left_z = origin.z;
    for _ in 0..MAX_PORTAL_INNER_WIDTH {
        let next = BlockPosition::new(left_x - dx, bottom_y, left_z - dz);
        let next_id = read_block(next)?;
        if palette.is_nether_frame(next_id) {
            break;
        }
        if !is_interior_valid(next_id, axis, mode, palette) {
            return None;
        }
        let floor_id = read_block(BlockPosition::new(next.x, bottom_y - 1, next.z))?;
        if !palette.is_nether_frame(floor_id) {
            return None;
        }
        left_x = next.x;
        left_z = next.z;
    }
    if !palette.is_nether_frame(read_block(BlockPosition::new(
        left_x - dx,
        bottom_y,
        left_z - dz,
    ))?) {
        return None;
    }

    // 3. Scan right (+dh) from left corner to measure horizontal width (2..=21).
    let mut width = 1;
    while width <= MAX_PORTAL_INNER_WIDTH {
        let pos = BlockPosition::new(left_x + dx * width, bottom_y, left_z + dz * width);
        let id = read_block(pos)?;
        if palette.is_nether_frame(id) {
            break;
        }
        if !is_interior_valid(id, axis, mode, palette) {
            return None;
        }
        let floor_id = read_block(BlockPosition::new(pos.x, bottom_y - 1, pos.z))?;
        if !palette.is_nether_frame(floor_id) {
            return None;
        }
        width += 1;
    }
    if !(MIN_PORTAL_INNER_WIDTH..=MAX_PORTAL_INNER_WIDTH).contains(&width) {
        return None;
    }

    // 4. Scan upward row-by-row validating side walls and interior until top obsidian cap closes cleanly.
    let mut height = 0;
    let mut has_unlit_cell = false;
    while height <= MAX_PORTAL_INNER_HEIGHT {
        let y = bottom_y + height;
        if y > max_y {
            return None;
        }

        let mut all_top_frame = true;
        for w in 0..width {
            let cell = read_block(BlockPosition::new(left_x + dx * w, y, left_z + dz * w))?;
            if !palette.is_nether_frame(cell) {
                all_top_frame = false;
                break;
            }
        }
        if all_top_frame {
            if height < MIN_PORTAL_INNER_HEIGHT {
                return None;
            }
            if matches!(mode, FrameCheckMode::ForIgnition) && !has_unlit_cell {
                return None;
            }
            return Some(NetherPortalFrame {
                axis,
                bottom_origin: BlockPosition::new(left_x, bottom_y, left_z),
                width,
                height,
            });
        }

        if height == MAX_PORTAL_INNER_HEIGHT {
            return None;
        }

        // Row belongs to portal interior: verify left/right frame pillars and every interior cell.
        let left_wall = read_block(BlockPosition::new(left_x - dx, y, left_z - dz))?;
        let right_wall = read_block(BlockPosition::new(
            left_x + dx * width,
            y,
            left_z + dz * width,
        ))?;
        if !palette.is_nether_frame(left_wall) || !palette.is_nether_frame(right_wall) {
            return None;
        }
        for w in 0..width {
            let cell = read_block(BlockPosition::new(left_x + dx * w, y, left_z + dz * w))?;
            if !is_interior_valid(cell, axis, mode, palette) {
                return None;
            }
            if palette.nether_portal_axis(cell).is_none() {
                has_unlit_cell = true;
            }
        }

        height += 1;
    }

    None
}

/// Detects an unlit/partially lit obsidian Nether portal frame containing `origin`.
pub fn detect_nether_portal_frame<F>(
    read_block: &F,
    min_y: i32,
    max_y: i32,
    origin: BlockPosition,
    palette: &PortalPalette,
) -> Option<NetherPortalFrame>
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    detect_frame_with_axis(
        read_block,
        min_y,
        max_y,
        origin,
        NetherPortalAxis::X,
        FrameCheckMode::ForIgnition,
        palette,
    )
    .or_else(|| {
        detect_frame_with_axis(
            read_block,
            min_y,
            max_y,
            origin,
            NetherPortalAxis::Z,
            FrameCheckMode::ForIgnition,
            palette,
        )
    })
}

/// Validates whether `portal_pos` belongs to a still-intact same-axis obsidian frame
/// with every interior block filled by `minecraft:portal`.
pub fn verify_lit_nether_portal_at<F>(
    read_block: &F,
    min_y: i32,
    max_y: i32,
    portal_pos: BlockPosition,
    palette: &PortalPalette,
) -> Option<NetherPortalFrame>
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    let id = read_block(portal_pos)?;
    let axis_hint = palette.nether_portal_axis(id)?;
    match axis_hint {
        PortalBlockAxis::X => detect_frame_with_axis(
            read_block,
            min_y,
            max_y,
            portal_pos,
            NetherPortalAxis::X,
            FrameCheckMode::VerifyLit,
            palette,
        ),
        PortalBlockAxis::Z => detect_frame_with_axis(
            read_block,
            min_y,
            max_y,
            portal_pos,
            NetherPortalAxis::Z,
            FrameCheckMode::VerifyLit,
            palette,
        ),
        PortalBlockAxis::Unknown => detect_frame_with_axis(
            read_block,
            min_y,
            max_y,
            portal_pos,
            NetherPortalAxis::X,
            FrameCheckMode::VerifyLit,
            palette,
        )
        .or_else(|| {
            detect_frame_with_axis(
                read_block,
                min_y,
                max_y,
                portal_pos,
                NetherPortalAxis::Z,
                FrameCheckMode::VerifyLit,
                palette,
            )
        }),
    }
}

/// Inspects a changed block at `changed_pos` (portal removed, obsidian broken, etc.)
/// and returns all orphaned `minecraft:portal` pane coordinates in any adjacent broken plane.
pub fn collect_broken_nether_portal_panes<F>(
    read_block: &F,
    min_y: i32,
    max_y: i32,
    changed_pos: BlockPosition,
    visited_global: &mut HashSet<BlockPosition>,
    palette: &PortalPalette,
) -> Vec<BlockPosition>
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    const DIRS: [(i32, i32, i32); 7] = [
        (0, 0, 0),
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ];

    let mut to_clear = Vec::new();
    for (dx, dy, dz) in DIRS {
        let seed = BlockPosition::new(changed_pos.x + dx, changed_pos.y + dy, changed_pos.z + dz);
        if visited_global.contains(&seed) {
            continue;
        }
        let Some(seed_id) = read_block(seed) else {
            continue;
        };
        let Some(seed_axis) = palette.nether_portal_axis(seed_id) else {
            continue;
        };
        if verify_lit_nether_portal_at(read_block, min_y, max_y, seed, palette).is_some() {
            continue;
        }

        // Plane is broken: bounded BFS within the matching portal plane.
        let mut queue = VecDeque::new();
        queue.push_back(seed);
        visited_global.insert(seed);

        let plane_steps: [(i32, i32, i32); 4] = match seed_axis {
            PortalBlockAxis::X => [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0)],
            PortalBlockAxis::Z => [(0, 0, 1), (0, 0, -1), (0, 1, 0), (0, -1, 0)],
            PortalBlockAxis::Unknown => [(1, 0, 0), (-1, 0, 0), (0, 0, 1), (0, 0, -1)],
        };

        while let Some(pos) = queue.pop_front() {
            to_clear.push(pos);
            if to_clear.len() >= MAX_PORTAL_BFS {
                break;
            }
            for (sx, sy, sz) in plane_steps {
                let next = BlockPosition::new(pos.x + sx, pos.y + sy, pos.z + sz);
                if visited_global.contains(&next) {
                    continue;
                }
                if let Some(next_id) = read_block(next) {
                    let Some(next_axis) = palette.nether_portal_axis(next_id) else {
                        continue;
                    };
                    let compatible = seed_axis == PortalBlockAxis::Unknown
                        || next_axis == PortalBlockAxis::Unknown
                        || next_axis == seed_axis;
                    if compatible {
                        visited_global.insert(next);
                        queue.push_back(next);
                    }
                }
            }
            // Also check vertical Y when seed_axis was Unknown.
            if seed_axis == PortalBlockAxis::Unknown {
                for sy in [-1, 1] {
                    let next = BlockPosition::new(pos.x, pos.y + sy, pos.z);
                    if !visited_global.contains(&next)
                        && read_block(next).is_some_and(|id| palette.is_nether_portal(id))
                    {
                        visited_global.insert(next);
                        queue.push_back(next);
                    }
                }
            }
        }
    }

    to_clear
}

/// Options governing data-driven `LinkOrBuildPortal` target resolution.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PortalLinkPlanOptions<'a> {
    pub portal_kind: &'a str,
    pub frame_block: &'a str,
    pub allow_create_structure: bool,
}

impl Default for PortalLinkPlanOptions<'_> {
    fn default() -> Self {
        Self {
            portal_kind: "nether",
            frame_block: "minecraft:obsidian",
            allow_create_structure: true,
        }
    }
}

/// Pure off-thread worker planner for Nether Portal linking / creation.
///
/// Operates exclusively on pre-cloned `(ChunkPosition, Arc<ChunkColumn>)` snapshots and
/// immutable `PortalPalette`; holds zero ECS or global locks.
#[allow(clippy::too_many_arguments)]
pub fn plan_nether_portal_link(
    chunks: &HashMap<ChunkPosition, Arc<ChunkColumn>>,
    ideal_x: i32,
    ideal_y: i32,
    ideal_z: i32,
    search_radius: i32,
    dst_min_y: i32,
    dst_max_y: i32,
    preferred_axis: NetherPortalAxis,
    preferred_yaw: f32,
    palette: &PortalPalette,
) -> PortalDestinationPlan {
    plan_portal_link_with_options(
        chunks,
        ideal_x,
        ideal_y,
        ideal_z,
        search_radius,
        dst_min_y,
        dst_max_y,
        preferred_axis,
        preferred_yaw,
        palette,
        PortalLinkPlanOptions::default(),
    )
    .expect("default options allow creating destination structure")
}

/// Parameterized off-thread worker planner for `PortalArrivalCompiled::LinkOrBuildPortal`.
///
/// Returns `None` when no matching portal exists within `search_radius` and
/// `options.allow_create_structure` is `false`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_portal_link_with_options(
    chunks: &HashMap<ChunkPosition, Arc<ChunkColumn>>,
    ideal_x: i32,
    ideal_y: i32,
    ideal_z: i32,
    search_radius: i32,
    dst_min_y: i32,
    dst_max_y: i32,
    preferred_axis: NetherPortalAxis,
    preferred_yaw: f32,
    palette: &PortalPalette,
    options: PortalLinkPlanOptions<'_>,
) -> Option<PortalDestinationPlan> {
    // Stage 1: Scan loaded/preloaded chunks within horizontal `search_radius` for closest existing portal.
    if let Some((best_pos, _best_axis)) = find_closest_portal_pane_for_kind(
        chunks,
        ideal_x,
        ideal_y,
        ideal_z,
        search_radius,
        dst_min_y,
        dst_max_y,
        palette,
        options.portal_kind,
    ) {
        let read_fn = |p: BlockPosition| read_block_map(chunks, dst_min_y, dst_max_y, p);
        if options.portal_kind == "nether" && options.frame_block == "minecraft:obsidian" {
            if let Some(frame) =
                verify_lit_nether_portal_at(&read_fn, dst_min_y, dst_max_y, best_pos, palette)
            {
                return Some(PortalDestinationPlan {
                    landing_position: frame.landing_position(),
                    yaw: preferred_yaw,
                    blocks_to_build: Vec::new(),
                    reused_existing: true,
                });
            }
        }
        let center = fallback_center_for_portal_kind(
            &read_fn,
            dst_min_y,
            dst_max_y,
            best_pos,
            palette,
            options.portal_kind,
        );
        return Some(PortalDestinationPlan {
            landing_position: center,
            yaw: preferred_yaw,
            blocks_to_build: Vec::new(),
            reused_existing: true,
        });
    }

    if !options.allow_create_structure {
        return None;
    }

    // Stage 2: Build a safe 2x3 frame + portal structure around `(ideal_x, ideal_y, ideal_z)`.
    let (build_origin, build_axis) = find_safe_build_spot(
        chunks,
        ideal_x,
        ideal_y,
        ideal_z,
        dst_min_y,
        dst_max_y,
        preferred_axis,
        palette,
    );
    Some(build_2x3_portal_plan(
        chunks,
        dst_min_y,
        dst_max_y,
        build_origin,
        build_axis,
        preferred_yaw,
        palette,
        options.portal_kind,
        options.frame_block,
    ))
}

#[inline]
fn read_block_map(
    chunks: &HashMap<ChunkPosition, Arc<ChunkColumn>>,
    min_y: i32,
    max_y: i32,
    pos: BlockPosition,
) -> Option<BlockRuntimeId> {
    if pos.y < min_y || pos.y > max_y {
        return None;
    }
    let chunk_pos = ChunkPosition::from_world(pos.x, pos.z);
    let col = chunks.get(&chunk_pos)?;
    let lx = pos.x.rem_euclid(16) as u8;
    let lz = pos.z.rem_euclid(16) as u8;
    col.read().block_at(lx, pos.y, lz)
}

#[allow(clippy::too_many_arguments)]
fn find_closest_portal_pane_for_kind(
    chunks: &HashMap<ChunkPosition, Arc<ChunkColumn>>,
    ideal_x: i32,
    ideal_y: i32,
    ideal_z: i32,
    radius: i32,
    min_y: i32,
    max_y: i32,
    palette: &PortalPalette,
    portal_kind: &str,
) -> Option<(BlockPosition, PortalBlockAxis)> {
    let min_cx = (ideal_x - radius).div_euclid(16);
    let max_cx = (ideal_x + radius).div_euclid(16);
    let min_cz = (ideal_z - radius).div_euclid(16);
    let max_cz = (ideal_z + radius).div_euclid(16);

    let mut best: Option<(i64, BlockPosition, PortalBlockAxis)> = None;

    for (&chunk_pos, col) in chunks {
        if chunk_pos.x < min_cx
            || chunk_pos.x > max_cx
            || chunk_pos.z < min_cz
            || chunk_pos.z > max_cz
        {
            continue;
        }
        let base_x = chunk_pos.x * 16;
        let base_z = chunk_pos.z * 16;
        let x_start = (ideal_x - radius - base_x).clamp(0, 15);
        let x_end = (ideal_x + radius - base_x).clamp(0, 15);
        let z_start = (ideal_z - radius - base_z).clamp(0, 15);
        let z_end = (ideal_z + radius - base_z).clamp(0, 15);
        if x_start > x_end || z_start > z_end {
            continue;
        }

        let guard = col.read();
        for lx in x_start..=x_end {
            let wx = base_x + lx;
            let dx = (wx - ideal_x) as i64;
            for lz in z_start..=z_end {
                let wz = base_z + lz;
                let dz = (wz - ideal_z) as i64;
                for wy in min_y..=max_y {
                    let Some(id) = guard.block_at(lx as u8, wy, lz as u8) else {
                        continue;
                    };
                    if !palette.is_portal_of_kind(id, portal_kind) {
                        continue;
                    }
                    let axis = palette
                        .nether_portal_axis(id)
                        .unwrap_or(PortalBlockAxis::Unknown);
                    let dy = (wy - ideal_y) as i64;
                    let d2 = dx * dx + dy * dy + dz * dz;
                    let candidate = BlockPosition::new(wx, wy, wz);
                    let replace = match best {
                        None => true,
                        Some((best_d2, best_pos, _)) => {
                            d2 < best_d2
                                || (d2 == best_d2
                                    && (candidate.y < best_pos.y
                                        || (candidate.y == best_pos.y
                                            && (candidate.x, candidate.z)
                                                < (best_pos.x, best_pos.z))))
                        }
                    };
                    if replace {
                        best = Some((d2, candidate, axis));
                    }
                }
            }
        }
    }

    best.map(|(_, pos, axis)| (pos, axis))
}

fn fallback_center_for_portal_kind<F>(
    read_block: &F,
    min_y: i32,
    max_y: i32,
    pane: BlockPosition,
    palette: &PortalPalette,
    portal_kind: &str,
) -> Position
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    let mut bottom_y = pane.y;
    while bottom_y > min_y {
        let below = BlockPosition::new(pane.x, bottom_y - 1, pane.z);
        if read_block(below).is_some_and(|id| palette.is_portal_of_kind(id, portal_kind)) {
            bottom_y -= 1;
        } else {
            break;
        }
    }
    let axis = read_block(pane)
        .and_then(|id| palette.nether_portal_axis(id))
        .unwrap_or(PortalBlockAxis::Unknown);
    let (dx, dz) = match axis {
        PortalBlockAxis::Z => (0, 1),
        _ => (1, 0),
    };
    let mut min_h = 0;
    while min_h > -MAX_PORTAL_INNER_WIDTH {
        let p = BlockPosition::new(pane.x + dx * (min_h - 1), bottom_y, pane.z + dz * (min_h - 1));
        if read_block(p).is_some_and(|id| palette.is_portal_of_kind(id, portal_kind)) {
            min_h -= 1;
        } else {
            break;
        }
    }
    let mut max_h = 0;
    while max_h < MAX_PORTAL_INNER_WIDTH {
        let p = BlockPosition::new(pane.x + dx * (max_h + 1), bottom_y, pane.z + dz * (max_h + 1));
        if read_block(p).is_some_and(|id| palette.is_portal_of_kind(id, portal_kind)) {
            max_h += 1;
        } else {
            break;
        }
    }
    let _ = max_y;
    let center_offset = (min_h + max_h) as f32 * 0.5 + 0.5;
    Position::new(
        pane.x as f32 + if dx != 0 { center_offset } else { 0.5 },
        bottom_y as f32,
        pane.z as f32 + if dz != 0 { center_offset } else { 0.5 },
    )
}

#[allow(clippy::too_many_arguments)]
fn find_safe_build_spot(
    chunks: &HashMap<ChunkPosition, Arc<ChunkColumn>>,
    ideal_x: i32,
    ideal_y: i32,
    ideal_z: i32,
    min_y: i32,
    max_y: i32,
    preferred_axis: NetherPortalAxis,
    palette: &PortalPalette,
) -> (BlockPosition, NetherPortalAxis) {
    // Keep headroom for 4-block portal height + sill below roof (e.g. y <= 122 in Nether).
    let y_lo = (min_y + 2).min(max_y);
    let y_hi = (max_y - 6).max(y_lo);
    let clamped_ideal_y = ideal_y.clamp(y_lo, y_hi);

    let read = |p: BlockPosition| read_block_map(chunks, min_y, max_y, p);
    let mut best_dry: Option<(i64, BlockPosition, NetherPortalAxis)> = None;
    let mut best_open: Option<(i64, BlockPosition, NetherPortalAxis)> = None;

    for r in 0_i32..=12 {
        for dx in -r..=r {
            for dz in -r..=r {
                if dx.abs() != r && dz.abs() != r {
                    continue;
                }
                let wx = ideal_x + dx;
                let wz = ideal_z + dz;
                let horiz_d2 = (dx * dx + dz * dz) as i64;
                if let Some((best_d2, _, _)) = best_dry {
                    if horiz_d2 >= best_d2 {
                        continue;
                    }
                }
                // Check preferred axis first; scan downward then upward from clamped_ideal_y.
                let (hx, hz) = preferred_axis.unit_h();
                let (nx, nz) = preferred_axis.unit_normal();

                for dy_mag in 0..=(y_hi - y_lo) {
                    for &sign in if dy_mag == 0 { &[1][..] } else { &[-1, 1][..] } {
                        let wy = clamped_ideal_y + sign * dy_mag;
                        if wy < y_lo || wy > y_hi {
                            continue;
                        }
                        let d2 = horiz_d2 + (wy - clamped_ideal_y).pow(2) as i64;
                        let candidate = BlockPosition::new(wx, wy, wz);
                        let p2 = BlockPosition::new(wx + hx, wy, wz + hz);

                        let (Some(f1), Some(f2)) = (
                            read(BlockPosition::new(wx, wy - 1, wz)),
                            read(BlockPosition::new(p2.x, wy - 1, p2.z)),
                        ) else {
                            continue;
                        };
                        let both_solid =
                            palette.is_solid_ground(f1) && palette.is_solid_ground(f2);
                        let any_liquid_floor = palette.is_liquid(f1) || palette.is_liquid(f2);

                        // Check 2x3 interior and step-off clearance (1 block front/back).
                        let mut liquid_hazard = any_liquid_floor;
                        let mut air_open = true;
                        'check: for sy in 0..3 {
                            for w in 0..2 {
                                for n in [-1, 0, 1] {
                                    let p = BlockPosition::new(
                                        wx + hx * w + nx * n,
                                        wy + sy,
                                        wz + hz * w + nz * n,
                                    );
                                    let Some(id) = read(p) else {
                                        air_open = false;
                                        break 'check;
                                    };
                                    if palette.is_liquid(id) {
                                        liquid_hazard = true;
                                        air_open = false;
                                        break 'check;
                                    }
                                    if n != 0 && !palette.is_replaceable_non_liquid(id) {
                                        air_open = false;
                                    }
                                }
                            }
                        }
                        if liquid_hazard {
                            continue;
                        }
                        if both_solid && air_open {
                            if best_dry.is_none_or(|(bd, _, _)| d2 < bd) {
                                best_dry = Some((d2, candidate, preferred_axis));
                            }
                        } else if air_open && best_open.is_none_or(|(bd, _, _)| d2 < bd) {
                            best_open = Some((d2, candidate, preferred_axis));
                        }
                    }
                }
            }
        }
        if best_dry.is_some() {
            break;
        }
    }

    if let Some((_, pos, axis)) = best_dry.or(best_open) {
        return (pos, axis);
    }

    (
        BlockPosition::new(ideal_x, clamped_ideal_y, ideal_z),
        preferred_axis,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_2x3_portal_plan(
    chunks: &HashMap<ChunkPosition, Arc<ChunkColumn>>,
    min_y: i32,
    max_y: i32,
    bottom_origin: BlockPosition,
    axis: NetherPortalAxis,
    yaw: f32,
    palette: &PortalPalette,
    portal_kind: &str,
    frame_block: &str,
) -> PortalDestinationPlan {
    let frame_id = palette.frame_block_default(frame_block);
    let portal_id = palette
        .portal_state_for_kind(portal_kind, axis.as_portal_block_axis())
        .or_else(|| axis.portal_state(palette))
        .unwrap_or(frame_id);
    let air = palette.air;
    let (hx, hz) = axis.unit_h();
    let (nx, nz) = axis.unit_normal();

    let mut blocks = Vec::with_capacity(48);

    // Clear 3-tall step-off clearance on both normal sides and provide frame support beneath if needed.
    for w in 0..2 {
        for &n in &[-1, 1] {
            let floor_pos = BlockPosition::new(
                bottom_origin.x + hx * w + nx * n,
                bottom_origin.y - 1,
                bottom_origin.z + hz * w + nz * n,
            );
            let floor_solid = read_block_map(chunks, min_y, max_y, floor_pos)
                .is_some_and(|id| palette.is_solid_ground(id));
            if !floor_solid {
                blocks.push((floor_pos, frame_id));
            }
            for dy in 0..3 {
                blocks.push((
                    BlockPosition::new(
                        bottom_origin.x + hx * w + nx * n,
                        bottom_origin.y + dy,
                        bottom_origin.z + hz * w + nz * n,
                    ),
                    air,
                ));
            }
        }
    }

    // Build full 4x5 frame ring (bottom sill y-1, top cap y+3, side walls w=-1 and w=2).
    for w in -1..=2 {
        blocks.push((
            BlockPosition::new(
                bottom_origin.x + hx * w,
                bottom_origin.y - 1,
                bottom_origin.z + hz * w,
            ),
            frame_id,
        ));
        blocks.push((
            BlockPosition::new(
                bottom_origin.x + hx * w,
                bottom_origin.y + 3,
                bottom_origin.z + hz * w,
            ),
            frame_id,
        ));
    }
    for dy in 0..3 {
        blocks.push((
            BlockPosition::new(
                bottom_origin.x - hx,
                bottom_origin.y + dy,
                bottom_origin.z - hz,
            ),
            frame_id,
        ));
        blocks.push((
            BlockPosition::new(
                bottom_origin.x + hx * 2,
                bottom_origin.y + dy,
                bottom_origin.z + hz * 2,
            ),
            frame_id,
        ));
    }

    // Fill 2x3 portal panes inside the frame.
    let frame = NetherPortalFrame {
        axis,
        bottom_origin,
        width: 2,
        height: 3,
    };
    for pos in frame.interior_positions() {
        blocks.push((pos, portal_id));
    }

    PortalDestinationPlan {
        landing_position: frame.landing_position(),
        yaw,
        blocks_to_build: blocks,
        reused_existing: false,
    }
}
