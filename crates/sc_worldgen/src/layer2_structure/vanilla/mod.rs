//! 原版 / PumpkinMC 1:1 对齐的 Layer 2 结构引擎。
//!
//! 职责边界（遵循 `AGENTS.md`）：
//! - **Layer 2a (`StructureStart`)**：纯种子 + 只读群系/高度采样的确定性结构起始与片列表求解，
//!   结果放入有界分片缓存（锁绝不跨越计算边界）。
//! - **Layer 2b (`generate_structure_step`)**：在目标区块的 `FeatureAccess` 上按原版
//!   `step in 0..11` 与 `STRUCTURES_PER_STEP[step]` 精确索引顺序执行片放置，写入经由
//!   `FeatureAccess` 投影为目标区块自有片段，绝不跨 Region 持有锁。

pub mod mineshaft;
pub mod nether_fortress;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use sc_world::chunk::BlockRuntimeId;

use crate::config::DimensionKind;
use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::ir::{
    block_name, resolve_state, state_map, BlockTags,
};
use crate::random::{ChunkRandom, LegacyRandom, RngSource};

// ---------------------------------------------------------------------------
// 几何原语：BlockBox / BlockDirection / Mirror / Rotation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl BlockBox {
    #[inline]
    pub const fn new(
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    ) -> Self {
        Self {
            min_x,
            min_y,
            min_z,
            max_x,
            max_y,
            max_z,
        }
    }

    #[inline]
    pub const fn move_pos(&mut self, dx: i32, dy: i32, dz: i32) {
        self.min_x += dx;
        self.min_y += dy;
        self.min_z += dz;
        self.max_x += dx;
        self.max_y += dy;
        self.max_z += dz;
    }

    #[inline]
    pub const fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        x >= self.min_x
            && x <= self.max_x
            && y >= self.min_y
            && y <= self.max_y
            && z >= self.min_z
            && z <= self.max_z
    }

    #[inline]
    pub const fn contains_pos(&self, p: (i32, i32, i32)) -> bool {
        self.contains(p.0, p.1, p.2)
    }

    #[inline]
    pub const fn intersects(&self, other: &Self) -> bool {
        self.max_x >= other.min_x
            && self.min_x <= other.max_x
            && self.max_z >= other.min_z
            && self.min_z <= other.max_z
            && self.max_y >= other.min_y
            && self.min_y <= other.max_y
    }

    #[inline]
    pub const fn intersects_raw_xz(&self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool {
        self.max_x >= min_x && self.min_x <= max_x && self.max_z >= min_z && self.min_z <= max_z
    }

    pub fn encompass_all(iter: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut out: Option<Self> = None;
        for b in iter {
            out = Some(match out {
                None => b,
                Some(acc) => Self {
                    min_x: acc.min_x.min(b.min_x),
                    min_y: acc.min_y.min(b.min_y),
                    min_z: acc.min_z.min(b.min_z),
                    max_x: acc.max_x.max(b.max_x),
                    max_y: acc.max_y.max(b.max_y),
                    max_z: acc.max_z.max(b.max_z),
                },
            });
        }
        out
    }

    #[inline]
    pub const fn expand(&self, dx: i32, dy: i32, dz: i32) -> Self {
        Self {
            min_x: self.min_x - dx,
            min_y: self.min_y - dy,
            min_z: self.min_z - dz,
            max_x: self.max_x + dx,
            max_y: self.max_y + dy,
            max_z: self.max_z + dz,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub const fn rotated(
        x: i32,
        y: i32,
        z: i32,
        offset_x: i32,
        offset_y: i32,
        offset_z: i32,
        size_x: i32,
        size_y: i32,
        size_z: i32,
        facing: BlockDirection,
    ) -> Self {
        match facing {
            BlockDirection::North => Self::new(
                x + offset_x,
                y + offset_y,
                z - size_z + 1 + offset_z,
                x + size_x - 1 + offset_x,
                y + size_y - 1 + offset_y,
                z + offset_z,
            ),
            BlockDirection::West => Self::new(
                x - size_z + 1 + offset_z,
                y + offset_y,
                z + offset_x,
                x + offset_z,
                y + size_y - 1 + offset_y,
                z + size_x - 1 + offset_x,
            ),
            BlockDirection::East => Self::new(
                x + offset_z,
                y + offset_y,
                z + offset_x,
                x + size_z - 1 + offset_z,
                y + size_y - 1 + offset_y,
                z + size_x - 1 + offset_x,
            ),
            _ => Self::new(
                x + offset_x,
                y + offset_y,
                z + offset_z,
                x + size_x - 1 + offset_x,
                y + size_y - 1 + offset_y,
                z + size_z - 1 + offset_z,
            ),
        }
    }

    pub const fn create_box(
        x: i32,
        y: i32,
        z: i32,
        z_axis: bool,
        width: i32,
        height: i32,
        depth: i32,
    ) -> Self {
        if z_axis {
            Self::new(x, y, z, x + width - 1, y + height - 1, z + depth - 1)
        } else {
            Self::new(x, y, z, x + depth - 1, y + height - 1, z + width - 1)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockDirection {
    Down,
    Up,
    North,
    South,
    West,
    East,
}

impl BlockDirection {
    pub const ALL: [Self; 6] = [
        Self::Down,
        Self::Up,
        Self::North,
        Self::South,
        Self::West,
        Self::East,
    ];

    pub const HORIZONTAL: [Self; 4] = [Self::North, Self::South, Self::West, Self::East];

    #[inline]
    pub const fn offset(self) -> (i32, i32, i32) {
        match self {
            Self::Down => (0, -1, 0),
            Self::Up => (0, 1, 0),
            Self::North => (0, 0, -1),
            Self::South => (0, 0, 1),
            Self::West => (-1, 0, 0),
            Self::East => (1, 0, 0),
        }
    }

    #[inline]
    pub const fn is_z_axis(self) -> bool {
        matches!(self, Self::North | Self::South)
    }

    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Down => Self::Up,
            Self::Up => Self::Down,
            Self::North => Self::South,
            Self::South => Self::North,
            Self::West => Self::East,
            Self::East => Self::West,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Up => "up",
            Self::North => "north",
            Self::South => "south",
            Self::West => "west",
            Self::East => "east",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockMirror {
    None,
    LeftRight,
    FrontBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockRotation {
    None,
    Clockwise90,
    Clockwise180,
    CounterClockwise90,
}

/// 对原版方块状态施加 Mirror + Rotation（对齐 PumpkinMC `BlockState::mirror` / `rotate`）。
pub fn transform_block_state(
    rid: BlockRuntimeId,
    mirror: BlockMirror,
    rotation: BlockRotation,
) -> BlockRuntimeId {
    if mirror == BlockMirror::None && rotation == BlockRotation::None {
        return rid;
    }
    let Some(entry) = block_name(rid) else {
        return rid;
    };
    let Some(_) = entry.states else {
        return rid;
    };
    let mut props = state_map(&entry);
    if props.is_empty() {
        return rid;
    }

    let mut changed = false;

    // 1. Mirror
    if mirror != BlockMirror::None {
        if let Some(f) = props.get("facing").cloned() {
            let nf = mirror_facing(&f, mirror);
            if nf != f {
                props.insert("facing".to_string(), nf.to_string());
                changed = true;
            }
        }
        if let Some(shape) = props.get("shape").cloned() {
            let ns = mirror_rail_shape(&shape, mirror);
            if ns != shape {
                props.insert("shape".to_string(), ns.to_string());
                changed = true;
            }
        }
        if has_cardinal_booleans(&props) {
            let (n, s, w, e) = (
                props.get("north").cloned(),
                props.get("south").cloned(),
                props.get("west").cloned(),
                props.get("east").cloned(),
            );
            match mirror {
                BlockMirror::LeftRight => {
                    if let Some(v) = s {
                        props.insert("north".to_string(), v);
                    }
                    if let Some(v) = n {
                        props.insert("south".to_string(), v);
                    }
                    changed = true;
                }
                BlockMirror::FrontBack => {
                    if let Some(v) = e {
                        props.insert("west".to_string(), v);
                    }
                    if let Some(v) = w {
                        props.insert("east".to_string(), v);
                    }
                    changed = true;
                }
                BlockMirror::None => {}
            }
        }
    }

    // 2. Rotation
    if rotation != BlockRotation::None {
        if let Some(f) = props.get("facing").cloned() {
            let nf = rotate_facing(&f, rotation);
            if nf != f {
                props.insert("facing".to_string(), nf.to_string());
                changed = true;
            }
        }
        if let Some(axis) = props.get("axis").cloned() {
            let na = match rotation {
                BlockRotation::Clockwise90 | BlockRotation::CounterClockwise90 => match axis.as_str()
                {
                    "x" => "z",
                    "z" => "x",
                    other => other,
                },
                _ => axis.as_str(),
            };
            if na != axis {
                props.insert("axis".to_string(), na.to_string());
                changed = true;
            }
        }
        if let Some(shape) = props.get("shape").cloned() {
            let ns = rotate_rail_shape(&shape, rotation);
            if ns != shape {
                props.insert("shape".to_string(), ns.to_string());
                changed = true;
            }
        }
        if has_cardinal_booleans(&props) {
            let (n, s, w, e) = (
                props.get("north").cloned(),
                props.get("south").cloned(),
                props.get("west").cloned(),
                props.get("east").cloned(),
            );
            match rotation {
                BlockRotation::Clockwise90 => {
                    if let Some(v) = w {
                        props.insert("north".to_string(), v);
                    }
                    if let Some(v) = n {
                        props.insert("east".to_string(), v);
                    }
                    if let Some(v) = e {
                        props.insert("south".to_string(), v);
                    }
                    if let Some(v) = s {
                        props.insert("west".to_string(), v);
                    }
                    changed = true;
                }
                BlockRotation::Clockwise180 => {
                    if let Some(v) = s {
                        props.insert("north".to_string(), v);
                    }
                    if let Some(v) = n {
                        props.insert("south".to_string(), v);
                    }
                    if let Some(v) = e {
                        props.insert("west".to_string(), v);
                    }
                    if let Some(v) = w {
                        props.insert("east".to_string(), v);
                    }
                    changed = true;
                }
                BlockRotation::CounterClockwise90 => {
                    if let Some(v) = e {
                        props.insert("north".to_string(), v);
                    }
                    if let Some(v) = s {
                        props.insert("east".to_string(), v);
                    }
                    if let Some(v) = w {
                        props.insert("south".to_string(), v);
                    }
                    if let Some(v) = n {
                        props.insert("west".to_string(), v);
                    }
                    changed = true;
                }
                BlockRotation::None => {}
            }
        }
    }

    if changed {
        resolve_state(&entry.name, &props)
    } else {
        rid
    }
}

fn has_cardinal_booleans(props: &BTreeMap<String, String>) -> bool {
    props.contains_key("north")
        || props.contains_key("south")
        || props.contains_key("east")
        || props.contains_key("west")
}

fn mirror_facing(f: &str, mirror: BlockMirror) -> &str {
    match mirror {
        BlockMirror::LeftRight => match f {
            "north" => "south",
            "south" => "north",
            other => other,
        },
        BlockMirror::FrontBack => match f {
            "west" => "east",
            "east" => "west",
            other => other,
        },
        BlockMirror::None => f,
    }
}

fn rotate_facing(f: &str, rot: BlockRotation) -> &str {
    match rot {
        BlockRotation::None => f,
        BlockRotation::Clockwise90 => match f {
            "north" => "east",
            "east" => "south",
            "south" => "west",
            "west" => "north",
            other => other,
        },
        BlockRotation::Clockwise180 => match f {
            "north" => "south",
            "south" => "north",
            "east" => "west",
            "west" => "east",
            other => other,
        },
        BlockRotation::CounterClockwise90 => match f {
            "north" => "west",
            "west" => "south",
            "south" => "east",
            "east" => "north",
            other => other,
        },
    }
}

fn mirror_rail_shape(shape: &str, mirror: BlockMirror) -> &str {
    match mirror {
        BlockMirror::LeftRight => match shape {
            "ascending_north" => "ascending_south",
            "ascending_south" => "ascending_north",
            "south_east" => "north_east",
            "south_west" => "north_west",
            "north_west" => "south_west",
            "north_east" => "south_east",
            other => other,
        },
        BlockMirror::FrontBack => match shape {
            "ascending_east" => "ascending_west",
            "ascending_west" => "ascending_east",
            "south_east" => "south_west",
            "south_west" => "south_east",
            "north_west" => "north_east",
            "north_east" => "north_west",
            other => other,
        },
        BlockMirror::None => shape,
    }
}

fn rotate_rail_shape(shape: &str, rot: BlockRotation) -> &str {
    match rot {
        BlockRotation::None => shape,
        BlockRotation::Clockwise180 => match shape {
            "ascending_east" => "ascending_west",
            "ascending_west" => "ascending_east",
            "ascending_north" => "ascending_south",
            "ascending_south" => "ascending_north",
            "south_east" => "north_west",
            "south_west" => "north_east",
            "north_west" => "south_east",
            "north_east" => "south_west",
            other => other,
        },
        BlockRotation::Clockwise90 => match shape {
            "north_south" => "east_west",
            "east_west" => "north_south",
            "ascending_east" => "ascending_south",
            "ascending_west" => "ascending_north",
            "ascending_north" => "ascending_east",
            "ascending_south" => "ascending_west",
            "south_east" => "south_west",
            "south_west" => "north_west",
            "north_west" => "north_east",
            "north_east" => "south_east",
            other => other,
        },
        BlockRotation::CounterClockwise90 => match shape {
            "north_south" => "east_west",
            "east_west" => "north_south",
            "ascending_east" => "ascending_north",
            "ascending_west" => "ascending_south",
            "ascending_north" => "ascending_west",
            "ascending_south" => "ascending_east",
            "south_east" => "north_east",
            "south_west" => "south_east",
            "north_west" => "south_west",
            "north_east" => "north_west",
            other => other,
        },
    }
}

// ---------------------------------------------------------------------------
// StructurePiece 基础与辅助方法（对齐 PumpkinMC `StructurePiece`）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct StructurePiece {
    pub bounding_box: BlockBox,
    pub facing: Option<BlockDirection>,
    pub mirror: BlockMirror,
    pub rotation: BlockRotation,
    pub chain_length: u32,
}

impl StructurePiece {
    pub const fn new(bounding_box: BlockBox, chain_length: u32) -> Self {
        Self {
            bounding_box,
            facing: None,
            mirror: BlockMirror::None,
            rotation: BlockRotation::None,
            chain_length,
        }
    }

    pub const fn set_facing(&mut self, facing: Option<BlockDirection>) {
        self.facing = facing;
        match facing {
            Some(BlockDirection::South) => {
                self.mirror = BlockMirror::LeftRight;
                self.rotation = BlockRotation::None;
            }
            Some(BlockDirection::West) => {
                self.mirror = BlockMirror::LeftRight;
                self.rotation = BlockRotation::Clockwise90;
            }
            Some(BlockDirection::East) => {
                self.mirror = BlockMirror::None;
                self.rotation = BlockRotation::Clockwise90;
            }
            _ => {
                self.mirror = BlockMirror::None;
                self.rotation = BlockRotation::None;
            }
        }
    }

    pub const fn translate(&mut self, dx: i32, dy: i32, dz: i32) {
        self.bounding_box.move_pos(dx, dy, dz);
    }

    #[inline]
    pub const fn offset_pos(&self, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
        (
            self.apply_x_transform(x, z),
            self.apply_y_transform(y),
            self.apply_z_transform(x, z),
        )
    }

    #[inline]
    const fn apply_x_transform(&self, x: i32, z: i32) -> i32 {
        match self.facing {
            Some(BlockDirection::North | BlockDirection::South) => self.bounding_box.min_x + x,
            Some(BlockDirection::West) => self.bounding_box.max_x - z,
            Some(BlockDirection::East) => self.bounding_box.min_x + z,
            _ => x,
        }
    }

    #[inline]
    const fn apply_y_transform(&self, y: i32) -> i32 {
        match self.facing {
            None => y,
            Some(_) => y + self.bounding_box.min_y,
        }
    }

    #[inline]
    const fn apply_z_transform(&self, x: i32, z: i32) -> i32 {
        match self.facing {
            Some(BlockDirection::North) => self.bounding_box.max_z - z,
            Some(BlockDirection::South) => self.bounding_box.min_z + z,
            Some(BlockDirection::West | BlockDirection::East) => self.bounding_box.min_z + x,
            _ => z,
        }
    }

    pub fn add_block(
        &self,
        access: &mut FeatureAccess<'_>,
        state: BlockRuntimeId,
        x: i32,
        y: i32,
        z: i32,
        chunk_box: &BlockBox,
    ) {
        let pos = self.offset_pos(x, y, z);
        if !chunk_box.contains_pos(pos) {
            return;
        }
        let transformed = transform_block_state(state, self.mirror, self.rotation);
        access.set(pos.0, pos.1, pos.2, transformed);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill(
        &self,
        access: &mut FeatureAccess<'_>,
        chunk_box: &BlockBox,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
        state: BlockRuntimeId,
    ) {
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                for z in min_z..=max_z {
                    self.add_block(access, state, x, y, z, chunk_box);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_with_outline(
        &self,
        access: &mut FeatureAccess<'_>,
        chunk_box: &BlockBox,
        cant_replace_air: bool,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
        outline: BlockRuntimeId,
        inside: BlockRuntimeId,
    ) {
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                for z in min_z..=max_z {
                    if cant_replace_air {
                        let p = self.offset_pos(x, y, z);
                        if !chunk_box.contains_pos(p) || is_air_block(access.get(p.0, p.1, p.2)) {
                            continue;
                        }
                    }
                    let is_border = x == min_x
                        || x == max_x
                        || y == min_y
                        || y == max_y
                        || z == min_z
                        || z == max_z;
                    let state = if is_border { outline } else { inside };
                    self.add_block(access, state, x, y, z, chunk_box);
                }
            }
        }
    }

    pub fn fill_downwards(
        &self,
        access: &mut FeatureAccess<'_>,
        state: BlockRuntimeId,
        x: i32,
        y: i32,
        z: i32,
        chunk_box: &BlockBox,
    ) {
        let wp = self.offset_pos(x, y, z);
        if !chunk_box.contains_pos(wp) {
            return;
        }
        let min_fill_y = access.min_y() + 1;
        let mut cy = wp.1;
        while cy > min_fill_y {
            let cur = access.get(wp.0, cy, wp.2);
            if !is_replaceable_by_structures(cur) {
                break;
            }
            access.set(wp.0, cy, wp.2, state);
            cy -= 1;
        }
    }

    pub fn add_chest(
        &self,
        access: &mut FeatureAccess<'_>,
        chunk_box: &BlockBox,
        rng: &mut ChunkRandom,
        x: i32,
        y: i32,
        z: i32,
    ) -> bool {
        let wp = self.offset_pos(x, y, z);
        if !chunk_box.contains_pos(wp) {
            return false;
        }
        if block_name(access.get(wp.0, wp.1, wp.2)).is_some_and(|e| e.name == "minecraft:chest") {
            return false;
        }
        let mut props = BTreeMap::new();
        props.insert("facing".to_string(), "north".to_string());
        props.insert("type".to_string(), "single".to_string());
        props.insert("waterlogged".to_string(), "false".to_string());
        let mut solid_nb: Option<BlockDirection> = None;
        let mut has_adj_chest = false;
        for dir in BlockDirection::HORIZONTAL {
            let (dx, dy, dz) = dir.offset();
            let nb = access.get(wp.0 + dx, wp.1 + dy, wp.2 + dz);
            if block_name(nb).is_some_and(|e| e.name == "minecraft:chest") {
                has_adj_chest = true;
                break;
            }
            if is_full_solid_cube(nb) {
                if solid_nb.is_some() {
                    solid_nb = None;
                    break;
                }
                solid_nb = Some(dir);
            }
        }
        if !has_adj_chest {
            if let Some(d) = solid_nb {
                props.insert("facing".to_string(), d.opposite().as_str().to_string());
            } else {
                let mut lock = BlockDirection::North;
                let (dx, dy, dz) = lock.offset();
                if is_full_solid_cube(access.get(wp.0 + dx, wp.1 + dy, wp.2 + dz)) {
                    lock = lock.opposite();
                }
                let (dx, dy, dz) = lock.offset();
                if is_full_solid_cube(access.get(wp.0 + dx, wp.1 + dy, wp.2 + dz)) {
                    lock = match lock {
                        BlockDirection::North => BlockDirection::East,
                        BlockDirection::East => BlockDirection::South,
                        BlockDirection::South => BlockDirection::West,
                        _ => BlockDirection::North,
                    };
                }
                let (dx, dy, dz) = lock.offset();
                if is_full_solid_cube(access.get(wp.0 + dx, wp.1 + dy, wp.2 + dz)) {
                    lock = lock.opposite();
                }
                props.insert("facing".to_string(), lock.as_str().to_string());
            }
        }
        let chest = resolve_state("minecraft:chest", &props);
        access.set(wp.0, wp.1, wp.2, chest);
        let _loot_seed = rng.next_i64();
        true
    }
}

pub fn is_air_block(rid: BlockRuntimeId) -> bool {
    let Some(entry) = block_name(rid) else {
        return true;
    };
    matches!(
        entry.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    )
}

pub fn is_liquid_block(rid: BlockRuntimeId) -> bool {
    let Some(entry) = block_name(rid) else {
        return false;
    };
    matches!(entry.name.as_str(), "minecraft:water" | "minecraft:lava")
}

pub fn is_replaceable_by_structures(rid: BlockRuntimeId) -> bool {
    let Some(entry) = block_name(rid) else {
        return true;
    };
    matches!(
        entry.name.as_str(),
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:lava"
            | "minecraft:glow_lichen"
            | "minecraft:seagrass"
            | "minecraft:tall_seagrass"
    )
}

/// 近似原版 `BlockState::is_side_solid` / `is_full_cube`（用于矿井支撑/蜘蛛网/铁轨判定）。
pub fn is_full_solid_cube(rid: BlockRuntimeId) -> bool {
    let Some(entry) = block_name(rid) else {
        return false;
    };
    let n = entry.name.as_str();
    if matches!(
        n,
        "" | "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:lava"
            | "minecraft:cobweb"
            | "minecraft:rail"
            | "minecraft:wall_torch"
            | "minecraft:torch"
            | "minecraft:oak_fence"
            | "minecraft:dark_oak_fence"
            | "minecraft:nether_brick_fence"
            | "minecraft:iron_chain"
            | "minecraft:chain"
            | "minecraft:glow_lichen"
            | "minecraft:sculk_vein"
            | "minecraft:vine"
            | "minecraft:short_grass"
            | "minecraft:tall_grass"
            | "minecraft:fern"
            | "minecraft:large_fern"
            | "minecraft:seagrass"
            | "minecraft:tall_seagrass"
            | "minecraft:kelp"
            | "minecraft:kelp_plant"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
            | "minecraft:pointed_dripstone"
            | "minecraft:amethyst_cluster"
            | "minecraft:large_amethyst_bud"
            | "minecraft:medium_amethyst_bud"
            | "minecraft:small_amethyst_bud"
            | "minecraft:brown_mushroom"
            | "minecraft:red_mushroom"
            | "minecraft:spawner"
    ) || n.ends_with("_sapling")
        || n.ends_with("_fence")
        || n.ends_with("_wall")
        || n.ends_with("_stairs")
        || n.ends_with("_slab")
        || n.ends_with("_bars")
        || n.ends_with("_carpet")
    {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// 原版种子与 StructureSet 放置数学（对齐 PumpkinMC `structure/placement.rs`）
// ---------------------------------------------------------------------------

#[inline]
pub fn large_feature_seed(world_seed: i64, chunk_x: i32, chunk_z: i32) -> i64 {
    let mut rng = LegacyRandom::new(world_seed);
    let a = rng.next_i64();
    let b = rng.next_i64();
    (i64::from(chunk_x).wrapping_mul(a))
        ^ (i64::from(chunk_z).wrapping_mul(b))
        ^ world_seed
}

#[inline]
pub fn region_seed(world_seed: i64, region_x: i32, region_z: i32, salt: u32) -> i64 {
    i64::from(region_x)
        .wrapping_mul(34_187_312_871_2_i64)
        .wrapping_add(i64::from(region_z).wrapping_mul(132_897_987_541_i64))
        .wrapping_add(world_seed)
        .wrapping_add(i64::from(salt))
}

#[inline]
fn floor_div(a: i32, b: i32) -> i32 {
    a.div_euclid(b)
}

#[inline]
pub fn is_random_spread_start(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    spacing: i32,
    separation: i32,
    salt: u32,
) -> bool {
    let rx = floor_div(chunk_x, spacing);
    let rz = floor_div(chunk_z, spacing);
    let seed = region_seed(world_seed, rx, rz, salt);
    let mut rng = LegacyRandom::new(seed);
    let bound = spacing - separation;
    let sx = rx * spacing + rng.next_i32_bound(bound);
    let sz = rz * spacing + rng.next_i32_bound(bound);
    chunk_x == sx && chunk_z == sz
}

#[inline]
pub fn passes_legacy_type3_frequency(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    frequency: f32,
) -> bool {
    let seed = large_feature_seed(world_seed, chunk_x, chunk_z);
    let mut rng = LegacyRandom::new(seed);
    rng.next_f64() < f64::from(frequency)
}

/// 原版 `weighted_structure_order`（对齐 PumpkinMC `ProtoChunk::weighted_structure_order`）。
pub fn weighted_structure_order<T: Copy>(
    entries: &[(T, u32)],
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
) -> Vec<T> {
    let mut candidates: Vec<(T, u32)> = entries.to_vec();
    let seed = large_feature_seed(world_seed, chunk_x, chunk_z);
    let mut rng = LegacyRandom::new(seed);
    let mut total_weight: u32 = candidates.iter().map(|(_, w)| *w).sum();
    let mut ordered = Vec::with_capacity(candidates.len());

    while !candidates.is_empty() {
        let mut roll = rng.next_i32_bound(total_weight as i32);
        let mut selected_idx = 0;
        for (i, &(_, w)) in candidates.iter().enumerate() {
            roll -= w as i32;
            if roll < 0 {
                selected_idx = i;
                break;
            }
        }
        let (item, w) = candidates.remove(selected_idx);
        total_weight -= w;
        ordered.push(item);
    }
    ordered
}

// ---------------------------------------------------------------------------
// VanillaStructureEngine：有界分片缓存 + 按 step 放置
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VanillaStructureKey {
    Mineshaft,
    MineshaftMesa,
    Fortress,
}

impl VanillaStructureKey {
    /// 对齐 PumpkinMC `STRUCTURES_PER_STEP[step]` 中的精确索引。
    pub const fn step_and_index(self) -> (usize, usize) {
        match self {
            Self::Mineshaft => (3, 1),
            Self::MineshaftMesa => (3, 2),
            Self::Fortress => (7, 1),
        }
    }
}

#[derive(Clone, Debug)]
pub enum VanillaStructureStart {
    Mineshaft(mineshaft::MineshaftStart),
    Fortress(nether_fortress::NetherFortressStart),
}

impl VanillaStructureStart {
    pub fn bounding_box(&self) -> BlockBox {
        match self {
            Self::Mineshaft(s) => s.bounding_box,
            Self::Fortress(s) => s.bounding_box,
        }
    }

    pub fn place_in_chunk(
        &self,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        rng: &mut ChunkRandom,
        center_cx: i32,
        center_cz: i32,
    ) {
        let start_x = center_cx << 4;
        let start_z = center_cz << 4;
        let chunk_box = BlockBox::new(
            start_x,
            access.min_y() + 1,
            start_z,
            start_x + 15,
            access.max_y(),
            start_z + 15,
        );
        match self {
            Self::Mineshaft(s) => s.place_in_chunk(access, tags, rng, &chunk_box),
            Self::Fortress(s) => s.place_in_chunk(access, rng, &chunk_box),
        }
    }
}

const START_CACHE_SHARDS: usize = 16;
const MAX_STARTS_PER_SHARD: usize = 256;

#[derive(Debug)]
struct BoundedStartShard {
    map: HashMap<(VanillaStructureKey, i32, i32), Option<Arc<VanillaStructureStart>>>,
    fifo: VecDeque<(VanillaStructureKey, i32, i32)>,
}

impl BoundedStartShard {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            fifo: VecDeque::new(),
        }
    }

    fn get(
        &self,
        k: (VanillaStructureKey, i32, i32),
    ) -> Option<Option<Arc<VanillaStructureStart>>> {
        self.map.get(&k).cloned()
    }

    fn insert(
        &mut self,
        k: (VanillaStructureKey, i32, i32),
        v: Option<Arc<VanillaStructureStart>>,
    ) {
        if self.map.contains_key(&k) {
            return;
        }
        if self.fifo.len() >= MAX_STARTS_PER_SHARD {
            if let Some(old) = self.fifo.pop_front() {
                self.map.remove(&old);
            }
        }
        self.fifo.push_back(k);
        self.map.insert(k, v);
    }
}

/// 线程安全、无跨计算持锁、有界缓存的原版结构引擎。
pub struct VanillaStructureEngine {
    pub world_seed: i64,
    pub dimension: DimensionKind,
    pub min_y: i32,
    pub sea_level: i32,
    shards: [Mutex<BoundedStartShard>; START_CACHE_SHARDS],
}

impl std::fmt::Debug for VanillaStructureEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VanillaStructureEngine")
            .field("world_seed", &self.world_seed)
            .field("dimension", &self.dimension)
            .finish()
    }
}

impl VanillaStructureEngine {
    pub fn new(world_seed: i64, dimension: DimensionKind, min_y: i32, sea_level: i32) -> Self {
        Self {
            world_seed,
            dimension,
            min_y,
            sea_level,
            shards: std::array::from_fn(|_| Mutex::new(BoundedStartShard::new())),
        }
    }

    #[inline]
    fn shard_idx(key: VanillaStructureKey, cx: i32, cz: i32) -> usize {
        let h = (cx.wrapping_mul(73_856_093) ^ cz.wrapping_mul(19_349_663) ^ (key as i32)) as usize;
        h & (START_CACHE_SHARDS - 1)
    }

    /// 针对 `(start_cx, start_cz)` 计算并缓存指定结构的 `StructureStart`（不持锁执行计算）。
    pub fn get_or_compute_start(
        &self,
        key: VanillaStructureKey,
        start_cx: i32,
        start_cz: i32,
        biome_at: &dyn Fn(i32, i32, i32) -> Option<String>,
    ) -> Option<Arc<VanillaStructureStart>> {
        // 无锁数学快路径：99.6%+ 的区块在锁分片前即被直接淘汰，避免 17x17 扫描刷爆锁缓存行。
        match key {
            VanillaStructureKey::Mineshaft | VanillaStructureKey::MineshaftMesa => {
                if self.dimension != DimensionKind::Overworld
                    || !passes_legacy_type3_frequency(self.world_seed, start_cx, start_cz, 0.004)
                {
                    return None;
                }
            }
            VanillaStructureKey::Fortress => {
                if self.dimension != DimensionKind::Nether
                    || !is_random_spread_start(
                        self.world_seed,
                        start_cx,
                        start_cz,
                        27,
                        4,
                        30_084_232,
                    )
                {
                    return None;
                }
            }
        }
        let cache_key = (key, start_cx, start_cz);
        let shard = &self.shards[Self::shard_idx(key, start_cx, start_cz)];
        if let Ok(g) = shard.lock() {
            if let Some(hit) = g.get(cache_key) {
                return hit;
            }
        }
        let computed = self.compute_start(key, start_cx, start_cz, biome_at).map(Arc::new);
        if let Ok(mut g) = shard.lock() {
            g.insert(cache_key, computed.clone());
        }
        computed
    }

    fn compute_start(
        &self,
        key: VanillaStructureKey,
        start_cx: i32,
        start_cz: i32,
        biome_at: &dyn Fn(i32, i32, i32) -> Option<String>,
    ) -> Option<VanillaStructureStart> {
        match key {
            VanillaStructureKey::Mineshaft | VanillaStructureKey::MineshaftMesa => {
                if self.dimension != DimensionKind::Overworld {
                    return None;
                }
                if !passes_legacy_type3_frequency(self.world_seed, start_cx, start_cz, 0.004) {
                    return None;
                }
                let ordered = weighted_structure_order(
                    &[
                        (VanillaStructureKey::Mineshaft, 1),
                        (VanillaStructureKey::MineshaftMesa, 1),
                    ],
                    self.world_seed,
                    start_cx,
                    start_cz,
                );
                // 原版按加权回退顺序尝试第一个通过群系检查的候选，只有选中项与 `key` 一致时才生成。
                let mut selected_for_key = None;
                for cand in ordered {
                    let is_mesa = cand == VanillaStructureKey::MineshaftMesa;
                    let start = mineshaft::generate_mineshaft_start(
                        self.world_seed,
                        start_cx,
                        start_cz,
                        self.min_y,
                        self.sea_level,
                        is_mesa,
                    );
                    let p = start.start_pos;
                    let biome = biome_at(p.0, p.1, p.2).unwrap_or_default();
                    let ok = if is_mesa {
                        is_mineshaft_mesa_biome(&biome)
                    } else {
                        is_mineshaft_normal_biome(&biome)
                    };
                    if ok {
                        if cand == key {
                            selected_for_key = Some(VanillaStructureStart::Mineshaft(start));
                        }
                        break;
                    }
                }
                selected_for_key
            }
            VanillaStructureKey::Fortress => {
                if self.dimension != DimensionKind::Nether {
                    return None;
                }
                if !is_random_spread_start(self.world_seed, start_cx, start_cz, 27, 4, 30_084_232) {
                    return None;
                }
                // `NETHER_COMPLEXES` 权重：Fortress(2), BastionRemnant(3)。
                // Fortress 在所有下界群系均有效；BastionRemnant 在除 basalt_deltas 外的下界群系有效。
                #[derive(Clone, Copy, PartialEq, Eq)]
                enum NetherComplex {
                    Fortress,
                    Bastion,
                }
                let ordered = weighted_structure_order(
                    &[(NetherComplex::Fortress, 2), (NetherComplex::Bastion, 3)],
                    self.world_seed,
                    start_cx,
                    start_cz,
                );
                let biome = biome_at(start_cx << 4, 64, start_cz << 4).unwrap_or_default();
                for cand in ordered {
                    match cand {
                        NetherComplex::Fortress => {
                            let start = nether_fortress::generate_nether_fortress_start(
                                self.world_seed,
                                start_cx,
                                start_cz,
                            );
                            return Some(VanillaStructureStart::Fortress(start));
                        }
                        NetherComplex::Bastion => {
                            if biome != "minecraft:basalt_deltas" && biome != "basalt_deltas" {
                                return None;
                            }
                        }
                    }
                }
                None
            }
        }
    }

    /// 在目标区块的 `step` 阶段放置所有覆盖该区块的已对齐结构（精确复刻 `generate_structure_step`）。
    pub fn generate_structure_step(
        &self,
        step: usize,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        population_seed: i64,
        center_cx: i32,
        center_cz: i32,
        biome_at: &dyn Fn(i32, i32, i32) -> Option<String>,
    ) {
        let keys: &[VanillaStructureKey] = match (self.dimension, step) {
            (DimensionKind::Overworld, 3) => &[
                VanillaStructureKey::Mineshaft,
                VanillaStructureKey::MineshaftMesa,
            ],
            (DimensionKind::Nether, 7) => &[VanillaStructureKey::Fortress],
            _ => return,
        };

        let start_x = center_cx << 4;
        let start_z = center_cz << 4;
        let end_x = start_x + 15;
        let end_z = start_z + 15;

        for &key in keys {
            let mut tasks: Vec<Arc<VanillaStructureStart>> = Vec::new();
            // 原版顺序：先中心区块 (0,0)，再 dx in -8..=8, dz in -8..=8（跳过 0,0）。
            if let Some(st) = self.get_or_compute_start(key, center_cx, center_cz, biome_at) {
                tasks.push(st);
            }
            for dx in -8..=8 {
                for dz in -8..=8 {
                    if dx == 0 && dz == 0 {
                        continue;
                    }
                    let nx = center_cx + dx;
                    let nz = center_cz + dz;
                    if let Some(st) = self.get_or_compute_start(key, nx, nz, biome_at) {
                        if st.bounding_box().intersects_raw_xz(start_x, start_z, end_x, end_z) {
                            tasks.push(st);
                        }
                    }
                }
            }
            if tasks.is_empty() {
                continue;
            }
            let (step_idx, struct_idx) = key.step_and_index();
            let mut rng = ChunkRandom::new(0, false);
            rng.set_decorator_seed(population_seed, struct_idx as i32, step_idx as i32);
            for st in tasks {
                st.place_in_chunk(access, tags, &mut rng, center_cx, center_cz);
            }
        }
    }
}

fn is_mineshaft_mesa_biome(biome: &str) -> bool {
    matches!(
        biome,
        "minecraft:badlands"
            | "minecraft:eroded_badlands"
            | "minecraft:wooded_badlands"
            | "badlands"
            | "eroded_badlands"
            | "wooded_badlands"
    )
}

fn is_mineshaft_normal_biome(biome: &str) -> bool {
    // 原版 `#minecraft:has_structure/mineshaft` 覆盖主世界绝大多数非 void 群系（含海洋、河流、洞穴、森林、平原、沙漠、丛林等）。
    !biome.is_empty()
        && !matches!(
            biome,
            "minecraft:the_void"
                | "the_void"
                | "minecraft:nether_wastes"
                | "minecraft:soul_sand_valley"
                | "minecraft:crimson_forest"
                | "minecraft:warped_forest"
                | "minecraft:basalt_deltas"
                | "minecraft:the_end"
                | "minecraft:end_highlands"
                | "minecraft:end_midlands"
                | "minecraft:small_end_islands"
                | "minecraft:end_barrens"
        )
}
