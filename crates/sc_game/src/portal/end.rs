//! End Portal 3x3 frame ring activation, cascading break, and End Obsidian Platform builder.

use std::collections::{HashSet, VecDeque};

use sc_block::position::BlockPosition;
use sc_entity::motion::Position;
use sc_world::chunk::BlockRuntimeId;

use super::palette::{FrameFacing, PortalPalette};

/// Vanilla End arrival platform center (`minecraft:the_end`).
pub const END_PLATFORM_CENTER_X: i32 = 100;
pub const END_PLATFORM_FLOOR_Y: i32 = 48;
pub const END_PLATFORM_CENTER_Z: i32 = 0;

/// Maximum contiguous `end_portal` tiles scanned on break cleanup.
pub const MAX_END_PIT_BFS: usize = 64;

/// 12 ring slot offsets relative to a 3x3 End Portal center `(cx, y, cz)` and their
/// required inward facing orientation.
pub const END_RING_SLOTS: [(i32, i32, FrameFacing); 12] = [
    // North edge (z = cz - 2): faces South (+Z) into pit
    (-1, -2, FrameFacing::South),
    (0, -2, FrameFacing::South),
    (1, -2, FrameFacing::South),
    // South edge (z = cz + 2): faces North (-Z) into pit
    (-1, 2, FrameFacing::North),
    (0, 2, FrameFacing::North),
    (1, 2, FrameFacing::North),
    // West edge (x = cx - 2): faces East (+X) into pit
    (-2, -1, FrameFacing::East),
    (-2, 0, FrameFacing::East),
    (-2, 1, FrameFacing::East),
    // East edge (x = cx + 2): faces West (-X) into pit
    (2, -1, FrameFacing::West),
    (2, 0, FrameFacing::West),
    (2, 1, FrameFacing::West),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivatedEndRing {
    pub center: BlockPosition,
    pub fill_positions: Vec<BlockPosition>,
}

/// Checks if the 3x3 ring centered at `(center.x, center.y, center.z)` has all 12
/// `minecraft:end_portal_frame` blocks eye-filled and facing inward.
pub fn is_valid_end_ring<F>(
    read_block: &F,
    center: BlockPosition,
    require_all_portal_filled: bool,
    palette: &PortalPalette,
) -> bool
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    for (ox, oz, expected_facing) in END_RING_SLOTS {
        let p = BlockPosition::new(center.x + ox, center.y, center.z + oz);
        let Some(id) = read_block(p) else {
            return false;
        };
        let Some(state) = palette.end_portal_frame_state(id) else {
            return false;
        };
        if !state.eye_bit || state.facing != expected_facing {
            return false;
        }
    }

    if require_all_portal_filled {
        for dx in -1..=1 {
            for dz in -1..=1 {
                let p = BlockPosition::new(center.x + dx, center.y, center.z + dz);
                if !read_block(p).is_some_and(|id| palette.is_end_portal(id)) {
                    return false;
                }
            }
        }
    }

    true
}

/// Inspects a newly filled `minecraft:end_portal_frame` at `frame_pos`; if its enclosing
/// 3x3 ring now has all 12 inward-facing eyes, returns the 3x3 interior coordinates to ignite.
pub fn detect_end_portal_activation<F>(
    read_block: &F,
    frame_pos: BlockPosition,
    palette: &PortalPalette,
) -> Option<ActivatedEndRing>
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    let frame_id = read_block(frame_pos)?;
    let frame_state = palette.end_portal_frame_state(frame_id)?;
    if !frame_state.eye_bit {
        return None;
    }

    for (ox, oz, expected_facing) in END_RING_SLOTS {
        if frame_state.facing != expected_facing {
            continue;
        }
        let center = BlockPosition::new(frame_pos.x - ox, frame_pos.y, frame_pos.z - oz);
        if is_valid_end_ring(read_block, center, false, palette) {
            let mut fill_positions = Vec::with_capacity(9);
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let p = BlockPosition::new(center.x + dx, center.y, center.z + dz);
                    if !read_block(p).is_some_and(|id| palette.is_end_portal(id)) {
                        fill_positions.push(p);
                    }
                }
            }
            return Some(ActivatedEndRing {
                center,
                fill_positions,
            });
        }
    }

    None
}

fn tile_has_intact_end_ring<F>(
    read_block: &F,
    tile_pos: BlockPosition,
    palette: &PortalPalette,
) -> bool
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    for ox in -1..=1 {
        for oz in -1..=1 {
            let center = BlockPosition::new(tile_pos.x - ox, tile_pos.y, tile_pos.z - oz);
            if is_valid_end_ring(read_block, center, true, palette) {
                return true;
            }
        }
    }
    false
}

/// Collects orphaned `minecraft:end_portal` blocks near `changed_pos` whose enclosing
/// 3x3 frame ring is broken or missing a filled inward eye.
pub fn collect_broken_end_portal_tiles<F>(
    read_block: &F,
    changed_pos: BlockPosition,
    visited_global: &mut HashSet<BlockPosition>,
    palette: &PortalPalette,
) -> Vec<BlockPosition>
where
    F: Fn(BlockPosition) -> Option<BlockRuntimeId>,
{
    const SEEDS: [(i32, i32); 5] = [(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)];
    const HORIZ: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

    let mut to_clear = Vec::new();
    for (sx, sz) in SEEDS {
        let seed = BlockPosition::new(changed_pos.x + sx, changed_pos.y, changed_pos.z + sz);
        if visited_global.contains(&seed) {
            continue;
        }
        if !read_block(seed).is_some_and(|id| palette.is_end_portal(id)) {
            continue;
        }
        if tile_has_intact_end_ring(read_block, seed, palette) {
            continue;
        }

        let mut queue = VecDeque::new();
        queue.push_back(seed);
        visited_global.insert(seed);

        while let Some(pos) = queue.pop_front() {
            if !tile_has_intact_end_ring(read_block, pos, palette) {
                to_clear.push(pos);
            }
            if to_clear.len() >= MAX_END_PIT_BFS {
                break;
            }
            for (hx, hz) in HORIZ {
                let next = BlockPosition::new(pos.x + hx, pos.y, pos.z + hz);
                if visited_global.contains(&next) {
                    continue;
                }
                if read_block(next).is_some_and(|id| palette.is_end_portal(id)) {
                    visited_global.insert(next);
                    queue.push_back(next);
                }
            }
        }
    }

    to_clear
}

/// Builds the vanilla End arrival `5x5` obsidian platform at `(100, 48, 0)` and clears
/// a `5x3x5` air box directly above (`y in 49..=51`), returning `(landing_pos, yaw, blocks)`.
pub fn plan_end_spawn_platform(
    palette: &PortalPalette,
) -> (Position, f32, Vec<(BlockPosition, BlockRuntimeId)>) {
    let mut blocks = Vec::with_capacity(100);
    for dx in -2..=2 {
        for dz in -2..=2 {
            let x = END_PLATFORM_CENTER_X + dx;
            let z = END_PLATFORM_CENTER_Z + dz;
            blocks.push((BlockPosition::new(x, END_PLATFORM_FLOOR_Y, z), palette.obsidian));
            for dy in 1..=3 {
                blocks.push((
                    BlockPosition::new(x, END_PLATFORM_FLOOR_Y + dy, z),
                    palette.air,
                ));
            }
        }
    }
    let landing = Position::new(
        END_PLATFORM_CENTER_X as f32 + 0.5,
        (END_PLATFORM_FLOOR_Y + 1) as f32,
        END_PLATFORM_CENTER_Z as f32 + 0.5,
    );
    (landing, 90.0, blocks)
}
