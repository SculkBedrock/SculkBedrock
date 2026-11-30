//! 原版废弃矿井（PumpkinMC `structure/structures/mineshaft.rs` 1:1 移植）。

use std::collections::BTreeMap;

use sc_world::chunk::BlockRuntimeId;

use crate::layer2_structure::vanilla::{
    is_air_block, is_full_solid_cube, is_liquid_block, is_replaceable_by_structures,
    large_feature_seed, BlockBox, BlockDirection, StructurePiece,
};
use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::ir::{block_name, resolve_state, BlockTags};
use crate::random::{ChunkRandom, LegacyRandom, RngSource};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MineshaftType {
    Normal,
    Mesa,
}

impl MineshaftType {
    fn wood(self) -> BlockRuntimeId {
        let mut p = BTreeMap::new();
        p.insert("axis".to_string(), "y".to_string());
        match self {
            Self::Normal => resolve_state("minecraft:oak_log", &p),
            Self::Mesa => resolve_state("minecraft:dark_oak_log", &p),
        }
    }

    fn planks(self) -> BlockRuntimeId {
        match self {
            Self::Normal => resolve_state("minecraft:oak_planks", &BTreeMap::new()),
            Self::Mesa => resolve_state("minecraft:dark_oak_planks", &BTreeMap::new()),
        }
    }

    fn fence_name(self) -> &'static str {
        match self {
            Self::Normal => "minecraft:oak_fence",
            Self::Mesa => "minecraft:dark_oak_fence",
        }
    }

    fn fence(self) -> BlockRuntimeId {
        resolve_state(self.fence_name(), &BTreeMap::new())
    }

    fn fence_with_side(self, side: &str) -> BlockRuntimeId {
        let mut p = BTreeMap::new();
        p.insert("east".to_string(), (side == "east").to_string());
        p.insert("north".to_string(), (side == "north").to_string());
        p.insert("south".to_string(), (side == "south").to_string());
        p.insert("waterlogged".to_string(), "false".to_string());
        p.insert("west".to_string(), (side == "west").to_string());
        resolve_state(self.fence_name(), &p)
    }
}

#[derive(Clone, Debug)]
pub enum MineshaftPiece {
    Room(MineShaftRoom),
    Corridor(MineShaftCorridor),
    Crossing(MineShaftCrossing),
    Stairs(MineShaftStairs),
}

impl MineshaftPiece {
    fn bounding_box(&self) -> BlockBox {
        match self {
            Self::Room(p) => p.piece.bounding_box,
            Self::Corridor(p) => p.piece.bounding_box,
            Self::Crossing(p) => p.piece.bounding_box,
            Self::Stairs(p) => p.piece.bounding_box,
        }
    }

    fn translate(&mut self, dx: i32, dy: i32, dz: i32) {
        match self {
            Self::Room(p) => {
                p.piece.translate(dx, dy, dz);
                for b in &mut p.child_entrance_boxes {
                    b.move_pos(dx, dy, dz);
                }
            }
            Self::Corridor(p) => p.piece.translate(dx, dy, dz),
            Self::Crossing(p) => p.piece.translate(dx, dy, dz),
            Self::Stairs(p) => p.piece.translate(dx, dy, dz),
        }
    }
}

#[derive(Clone, Debug)]
pub struct MineshaftStart {
    pub start_pos: (i32, i32, i32),
    pub bounding_box: BlockBox,
    pub pieces: Vec<MineshaftPiece>,
}

struct PieceList {
    pieces: Vec<MineshaftPiece>,
}

impl PieceList {
    fn new() -> Self {
        Self { pieces: Vec::new() }
    }

    fn add_piece(&mut self, p: MineshaftPiece) {
        self.pieces.push(p);
    }

    fn has_intersecting(&self, bb: &BlockBox) -> bool {
        self.pieces.iter().any(|p| p.bounding_box().intersects(bb))
    }

    fn bounding_box(&self) -> BlockBox {
        BlockBox::encompass_all(self.pieces.iter().map(MineshaftPiece::bounding_box))
            .unwrap_or_else(|| BlockBox::new(0, 0, 0, 0, 0, 0))
    }

    fn shift(&mut self, dy: i32) {
        for p in &mut self.pieces {
            p.translate(0, dy, 0);
        }
    }

    fn shift_into(
        &mut self,
        top_y: i32,
        bottom_y: i32,
        rng: &mut LegacyRandom,
        top_penalty: i32,
    ) -> i32 {
        let i = top_y - top_penalty;
        let bb = self.bounding_box();
        let mut j = (bb.max_y - bb.min_y + 1) + bottom_y + 1;
        if j < i {
            j += rng.next_i32_bound(i - j);
        }
        let k = j - bb.max_y;
        self.shift(k);
        k
    }
}

pub fn generate_mineshaft_start(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    sea_level: i32,
    is_mesa: bool,
) -> MineshaftStart {
    let seed = large_feature_seed(world_seed, chunk_x, chunk_z);
    let mut rng = LegacyRandom::new(seed);
    let _ = rng.next_f64();

    let start_x = chunk_x << 4;
    let start_z = chunk_z << 4;
    let room_x = start_x + 2;
    let room_z = start_z + 2;
    let shaft_type = if is_mesa {
        MineshaftType::Mesa
    } else {
        MineshaftType::Normal
    };

    let start_room = MineShaftRoom::new(0, &mut rng, room_x, room_z, shaft_type);
    let start_piece_box = start_room.piece.bounding_box;

    let mut list = PieceList::new();
    list.add_piece(MineshaftPiece::Room(start_room));

    let mut entrances = Vec::new();
    MineShaftRoom::add_room_children(
        &start_piece_box,
        shaft_type,
        &mut list,
        &mut rng,
        &mut entrances,
    );
    if let Some(MineshaftPiece::Room(room)) = list.pieces.first_mut() {
        room.child_entrance_boxes = entrances;
    }

    let dy = if is_mesa {
        let bbox = list.bounding_box();
        let center_y = i32::midpoint(bbox.min_y, bbox.max_y);
        let dy = sea_level - center_y;
        list.shift(dy);
        dy
    } else {
        list.shift_into(sea_level, min_y, &mut rng, 10)
    };

    let bounding_box = list.bounding_box();
    MineshaftStart {
        start_pos: (start_x + 8, 50 + dy, start_z),
        bounding_box,
        pieces: list.pieces,
    }
}

impl MineshaftStart {
    pub fn place_in_chunk(
        &self,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        rng: &mut ChunkRandom,
        chunk_box: &BlockBox,
    ) {
        for piece in &self.pieces {
            if !piece.bounding_box().intersects(chunk_box) {
                continue;
            }
            match piece {
                MineshaftPiece::Room(r) => r.place(access, chunk_box),
                MineshaftPiece::Corridor(c) => c.place(access, tags, rng, chunk_box),
                MineshaftPiece::Crossing(cr) => cr.place(access, tags, chunk_box),
                MineshaftPiece::Stairs(s) => s.place(access, chunk_box),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 递归子片生成
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn create_random_shaft_piece(
    list: &PieceList,
    rng: &mut LegacyRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: BlockDirection,
    gen_depth: u32,
    shaft_type: MineshaftType,
) -> Option<MineshaftPiece> {
    let sel = rng.next_i32_bound(100);
    if sel >= 80 {
        if let Some(bb) =
            MineShaftCrossing::find_crossing(list, rng, foot_x, foot_y, foot_z, direction)
        {
            return Some(MineshaftPiece::Crossing(MineShaftCrossing::new(
                gen_depth,
                bb,
                Some(direction),
                shaft_type,
            )));
        }
    } else if sel >= 70 {
        if let Some(bb) = MineShaftStairs::find_stairs(list, foot_x, foot_y, foot_z, direction) {
            return Some(MineshaftPiece::Stairs(MineShaftStairs::new(
                gen_depth, bb, direction, shaft_type,
            )));
        }
    } else if let Some(bb) =
        MineShaftCorridor::find_corridor_size(list, rng, foot_x, foot_y, foot_z, direction)
    {
        return Some(MineshaftPiece::Corridor(MineShaftCorridor::new(
            gen_depth, rng, bb, direction, shaft_type,
        )));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn generate_and_add_piece(
    start_piece_box: &BlockBox,
    list: &mut PieceList,
    rng: &mut LegacyRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: BlockDirection,
    depth: u32,
    shaft_type: MineshaftType,
) -> Option<BlockBox> {
    if depth > 8 {
        return None;
    }
    if (foot_x - start_piece_box.min_x).abs() <= 80
        && (foot_z - start_piece_box.min_z).abs() <= 80
    {
        if let Some(new_piece) = create_random_shaft_piece(
            list,
            rng,
            foot_x,
            foot_y,
            foot_z,
            direction,
            depth + 1,
            shaft_type,
        ) {
            let piece_box = new_piece.bounding_box();
            match new_piece {
                MineshaftPiece::Corridor(c) => {
                    let bb = c.piece.bounding_box;
                    let orientation = c.piece.facing.unwrap_or(BlockDirection::North);
                    list.add_piece(MineshaftPiece::Corridor(c));
                    MineShaftCorridor::add_corridor_children(
                        &bb,
                        depth + 1,
                        orientation,
                        start_piece_box,
                        shaft_type,
                        list,
                        rng,
                    );
                }
                MineshaftPiece::Crossing(cr) => {
                    let bb = cr.piece.bounding_box;
                    let dir = cr.direction;
                    let is_two_floored = cr.is_two_floored;
                    list.add_piece(MineshaftPiece::Crossing(cr));
                    MineShaftCrossing::add_crossing_children(
                        &bb,
                        depth + 1,
                        dir,
                        is_two_floored,
                        start_piece_box,
                        shaft_type,
                        list,
                        rng,
                    );
                }
                MineshaftPiece::Stairs(s) => {
                    let bb = s.piece.bounding_box;
                    let facing = s.piece.facing;
                    list.add_piece(MineshaftPiece::Stairs(s));
                    MineShaftStairs::add_stairs_children(
                        &bb,
                        depth + 1,
                        facing,
                        start_piece_box,
                        shaft_type,
                        list,
                        rng,
                    );
                }
                MineshaftPiece::Room(_) => {}
            }
            return Some(piece_box);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 公共环境检查
// ---------------------------------------------------------------------------

fn is_falling_block(rid: BlockRuntimeId) -> bool {
    let Some(entry) = block_name(rid) else {
        return false;
    };
    let n = entry.name.as_str();
    matches!(
        n,
        "minecraft:sand"
            | "minecraft:red_sand"
            | "minecraft:gravel"
            | "minecraft:suspicious_sand"
            | "minecraft:suspicious_gravel"
            | "minecraft:anvil"
            | "minecraft:chipped_anvil"
            | "minecraft:damaged_anvil"
            | "minecraft:dragon_egg"
    ) || n.ends_with("_concrete_powder")
}

fn is_in_invalid_location(
    piece_bb: &BlockBox,
    access: &FeatureAccess<'_>,
    chunk_box: &BlockBox,
) -> bool {
    let x0 = (piece_bb.min_x - 1).max(chunk_box.min_x);
    let y0 = (piece_bb.min_y - 1).max(chunk_box.min_y);
    let z0 = (piece_bb.min_z - 1).max(chunk_box.min_z);
    let x1 = (piece_bb.max_x + 1).min(chunk_box.max_x);
    let y1 = (piece_bb.max_y + 1).min(chunk_box.max_y);
    let z1 = (piece_bb.max_z + 1).min(chunk_box.max_z);

    if x0 > x1 || y0 > y1 || z0 > z1 {
        return false;
    }

    let mid_x = i32::midpoint(x0, x1);
    let mid_y = i32::midpoint(y0, y1);
    let mid_z = i32::midpoint(z0, z1);
    if access.biome_id(mid_x, mid_y, mid_z) == 190 {
        // Bedrock ID 190 = minecraft:deep_dark
        return true;
    }

    for x in x0..=x1 {
        for z in z0..=z1 {
            if is_liquid_block(access.get(x, y0, z)) || is_liquid_block(access.get(x, y1, z)) {
                return true;
            }
        }
    }
    for x in x0..=x1 {
        for y in y0..=y1 {
            if is_liquid_block(access.get(x, y, z0)) || is_liquid_block(access.get(x, y, z1)) {
                return true;
            }
        }
    }
    for z in z0..=z1 {
        for y in y0..=y1 {
            if is_liquid_block(access.get(x0, y, z)) || is_liquid_block(access.get(x1, y, z)) {
                return true;
            }
        }
    }
    false
}

fn cave_air() -> BlockRuntimeId {
    resolve_state("minecraft:cave_air", &BTreeMap::new())
}

// ---------------------------------------------------------------------------
// MineShaftRoom
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct MineShaftRoom {
    pub piece: StructurePiece,
    pub shaft_type: MineshaftType,
    pub child_entrance_boxes: Vec<BlockBox>,
}

impl MineShaftRoom {
    fn new(
        gen_depth: u32,
        rng: &mut LegacyRandom,
        west: i32,
        north: i32,
        shaft_type: MineshaftType,
    ) -> Self {
        let max_x = west + 7 + rng.next_i32_bound(6);
        let max_y = 54 + rng.next_i32_bound(6);
        let max_z = north + 7 + rng.next_i32_bound(6);
        let bb = BlockBox::new(west, 50, north, max_x, max_y, max_z);
        Self {
            piece: StructurePiece::new(bb, gen_depth),
            shaft_type,
            child_entrance_boxes: Vec::new(),
        }
    }

    fn add_room_children(
        start_piece_box: &BlockBox,
        shaft_type: MineshaftType,
        list: &mut PieceList,
        rng: &mut LegacyRandom,
        child_entrance_boxes: &mut Vec<BlockBox>,
    ) {
        let depth = 0;
        let y_span = start_piece_box.max_y - start_piece_box.min_y + 1;
        let height_space = (y_span - 4).max(1);
        let x_span = start_piece_box.max_x - start_piece_box.min_x + 1;
        let z_span = start_piece_box.max_z - start_piece_box.min_z + 1;

        let mut pos = 0;
        while pos < x_span {
            pos += rng.next_i32_bound(x_span);
            if pos + 3 > x_span {
                break;
            }
            let cx = start_piece_box.min_x + pos;
            let cy = start_piece_box.min_y + rng.next_i32_bound(height_space) + 1;
            let cz = start_piece_box.min_z - 1;
            if let Some(cb) = generate_and_add_piece(
                start_piece_box,
                list,
                rng,
                cx,
                cy,
                cz,
                BlockDirection::North,
                depth,
                shaft_type,
            ) {
                child_entrance_boxes.push(BlockBox::new(
                    cb.min_x,
                    cb.min_y,
                    start_piece_box.min_z,
                    cb.max_x,
                    cb.max_y,
                    start_piece_box.min_z + 1,
                ));
            }
            pos += 4;
        }

        pos = 0;
        while pos < x_span {
            pos += rng.next_i32_bound(x_span);
            if pos + 3 > x_span {
                break;
            }
            let cx = start_piece_box.min_x + pos;
            let cy = start_piece_box.min_y + rng.next_i32_bound(height_space) + 1;
            let cz = start_piece_box.max_z + 1;
            if let Some(cb) = generate_and_add_piece(
                start_piece_box,
                list,
                rng,
                cx,
                cy,
                cz,
                BlockDirection::South,
                depth,
                shaft_type,
            ) {
                child_entrance_boxes.push(BlockBox::new(
                    cb.min_x,
                    cb.min_y,
                    start_piece_box.max_z - 1,
                    cb.max_x,
                    cb.max_y,
                    start_piece_box.max_z,
                ));
            }
            pos += 4;
        }

        pos = 0;
        while pos < z_span {
            pos += rng.next_i32_bound(z_span);
            if pos + 3 > z_span {
                break;
            }
            let cx = start_piece_box.min_x - 1;
            let cy = start_piece_box.min_y + rng.next_i32_bound(height_space) + 1;
            let cz = start_piece_box.min_z + pos;
            if let Some(cb) = generate_and_add_piece(
                start_piece_box,
                list,
                rng,
                cx,
                cy,
                cz,
                BlockDirection::West,
                depth,
                shaft_type,
            ) {
                child_entrance_boxes.push(BlockBox::new(
                    start_piece_box.min_x,
                    cb.min_y,
                    cb.min_z,
                    start_piece_box.min_x + 1,
                    cb.max_y,
                    cb.max_z,
                ));
            }
            pos += 4;
        }

        pos = 0;
        while pos < z_span {
            pos += rng.next_i32_bound(z_span);
            if pos + 3 > z_span {
                break;
            }
            let cx = start_piece_box.max_x + 1;
            let cy = start_piece_box.min_y + rng.next_i32_bound(height_space) + 1;
            let cz = start_piece_box.min_z + pos;
            if let Some(cb) = generate_and_add_piece(
                start_piece_box,
                list,
                rng,
                cx,
                cy,
                cz,
                BlockDirection::East,
                depth,
                shaft_type,
            ) {
                child_entrance_boxes.push(BlockBox::new(
                    start_piece_box.max_x - 1,
                    cb.min_y,
                    cb.min_z,
                    start_piece_box.max_x,
                    cb.max_y,
                    cb.max_z,
                ));
            }
            pos += 4;
        }
    }

    fn place(&self, access: &mut FeatureAccess<'_>, chunk_box: &BlockBox) {
        if is_in_invalid_location(&self.piece.bounding_box, access, chunk_box) {
            return;
        }
        let air = cave_air();
        let bb = self.piece.bounding_box;

        let max_clear_y = (bb.min_y + 3).min(bb.max_y);
        for y in (bb.min_y + 1)..=max_clear_y {
            for x in bb.min_x..=bb.max_x {
                for z in bb.min_z..=bb.max_z {
                    if chunk_box.contains(x, y, z) {
                        access.set(x, y, z, air);
                    }
                }
            }
        }

        for entrance in &self.child_entrance_boxes {
            for y in (entrance.max_y - 2)..=entrance.max_y {
                for x in entrance.min_x..=entrance.max_x {
                    for z in entrance.min_z..=entrance.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
            }
        }

        let diag_x = (bb.max_x - bb.min_x + 1) as f32;
        let diag_y = (bb.max_y - (bb.min_y + 4) + 1) as f32;
        let diag_z = (bb.max_z - bb.min_z + 1) as f32;
        let cx = bb.min_x as f32 + diag_x / 2.0;
        let cz = bb.min_z as f32 + diag_z / 2.0;
        let y0 = bb.min_y + 4;

        if diag_y > 0.0 {
            for y in y0..=bb.max_y {
                let ny = (y - y0) as f32 / diag_y;
                for x in bb.min_x..=bb.max_x {
                    let nx = (x as f32 - cx) / (diag_x * 0.5);
                    for z in bb.min_z..=bb.max_z {
                        let nz = (z as f32 - cz) / (diag_z * 0.5);
                        if nx * nx + ny * ny + nz * nz <= 1.05 && chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// MineShaftCorridor
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct MineShaftCorridor {
    pub piece: StructurePiece,
    pub shaft_type: MineshaftType,
    pub has_rails: bool,
    pub spider_corridor: bool,
    pub num_sections: i32,
}

impl MineShaftCorridor {
    fn new(
        gen_depth: u32,
        rng: &mut LegacyRandom,
        bounding_box: BlockBox,
        direction: BlockDirection,
        shaft_type: MineshaftType,
    ) -> Self {
        let has_rails = rng.next_i32_bound(3) == 0;
        let spider_corridor = !has_rails && rng.next_i32_bound(23) == 0;
        let num_sections = if direction.is_z_axis() {
            (bounding_box.max_z - bounding_box.min_z + 1) / 5
        } else {
            (bounding_box.max_x - bounding_box.min_x + 1) / 5
        };
        let mut piece = StructurePiece::new(bounding_box, gen_depth);
        piece.set_facing(Some(direction));
        Self {
            piece,
            shaft_type,
            has_rails,
            spider_corridor,
            num_sections,
        }
    }

    fn find_corridor_size(
        list: &PieceList,
        rng: &mut LegacyRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: BlockDirection,
    ) -> Option<BlockBox> {
        let max_len = rng.next_i32_bound(3) + 2;
        for corridor_length in (1..=max_len).rev() {
            let block_length = corridor_length * 5;
            let mut box_cand = match direction {
                BlockDirection::South => BlockBox::new(0, 0, 0, 2, 2, block_length - 1),
                BlockDirection::West => BlockBox::new(-(block_length - 1), 0, 0, 0, 2, 2),
                BlockDirection::East => BlockBox::new(0, 0, 0, block_length - 1, 2, 2),
                _ => BlockBox::new(0, 0, -(block_length - 1), 2, 2, 0),
            };
            box_cand.move_pos(foot_x, foot_y, foot_z);
            if !list.has_intersecting(&box_cand) {
                return Some(box_cand);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn add_corridor_children(
        bb: &BlockBox,
        depth: u32,
        orientation: BlockDirection,
        start_piece_box: &BlockBox,
        shaft_type: MineshaftType,
        list: &mut PieceList,
        rng: &mut LegacyRandom,
    ) {
        let end_selection = rng.next_i32_bound(4);
        let rand_y = bb.min_y - 1 + rng.next_i32_bound(3);

        match orientation {
            BlockDirection::North => {
                if end_selection <= 1 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x,
                        rand_y,
                        bb.min_z - 1,
                        orientation,
                        depth,
                        shaft_type,
                    );
                } else if end_selection == 2 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x - 1,
                        rand_y,
                        bb.min_z,
                        BlockDirection::West,
                        depth,
                        shaft_type,
                    );
                } else {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.max_x + 1,
                        rand_y,
                        bb.min_z,
                        BlockDirection::East,
                        depth,
                        shaft_type,
                    );
                }
            }
            BlockDirection::South => {
                if end_selection <= 1 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x,
                        rand_y,
                        bb.max_z + 1,
                        orientation,
                        depth,
                        shaft_type,
                    );
                } else if end_selection == 2 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x - 1,
                        rand_y,
                        bb.max_z - 3,
                        BlockDirection::West,
                        depth,
                        shaft_type,
                    );
                } else {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.max_x + 1,
                        rand_y,
                        bb.max_z - 3,
                        BlockDirection::East,
                        depth,
                        shaft_type,
                    );
                }
            }
            BlockDirection::West => {
                if end_selection <= 1 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x - 1,
                        rand_y,
                        bb.min_z,
                        orientation,
                        depth,
                        shaft_type,
                    );
                } else if end_selection == 2 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x,
                        rand_y,
                        bb.min_z - 1,
                        BlockDirection::North,
                        depth,
                        shaft_type,
                    );
                } else {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.min_x,
                        rand_y,
                        bb.max_z + 1,
                        BlockDirection::South,
                        depth,
                        shaft_type,
                    );
                }
            }
            BlockDirection::East => {
                if end_selection <= 1 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.max_x + 1,
                        rand_y,
                        bb.min_z,
                        orientation,
                        depth,
                        shaft_type,
                    );
                } else if end_selection == 2 {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.max_x - 3,
                        rand_y,
                        bb.min_z - 1,
                        BlockDirection::North,
                        depth,
                        shaft_type,
                    );
                } else {
                    generate_and_add_piece(
                        start_piece_box,
                        list,
                        rng,
                        bb.max_x - 3,
                        rand_y,
                        bb.max_z + 1,
                        BlockDirection::South,
                        depth,
                        shaft_type,
                    );
                }
            }
            _ => {}
        }

        if depth < 8 {
            if orientation != BlockDirection::North && orientation != BlockDirection::South {
                let mut x = bb.min_x + 3;
                while x + 3 <= bb.max_x {
                    let sel = rng.next_i32_bound(5);
                    if sel == 0 {
                        generate_and_add_piece(
                            start_piece_box,
                            list,
                            rng,
                            x,
                            bb.min_y,
                            bb.min_z - 1,
                            BlockDirection::North,
                            depth + 1,
                            shaft_type,
                        );
                    } else if sel == 1 {
                        generate_and_add_piece(
                            start_piece_box,
                            list,
                            rng,
                            x,
                            bb.min_y,
                            bb.max_z + 1,
                            BlockDirection::South,
                            depth + 1,
                            shaft_type,
                        );
                    }
                    x += 5;
                }
            } else {
                let mut z = bb.min_z + 3;
                while z + 3 <= bb.max_z {
                    let sel = rng.next_i32_bound(5);
                    if sel == 0 {
                        generate_and_add_piece(
                            start_piece_box,
                            list,
                            rng,
                            bb.min_x - 1,
                            bb.min_y,
                            z,
                            BlockDirection::West,
                            depth + 1,
                            shaft_type,
                        );
                    } else if sel == 1 {
                        generate_and_add_piece(
                            start_piece_box,
                            list,
                            rng,
                            bb.max_x + 1,
                            bb.min_y,
                            z,
                            BlockDirection::East,
                            depth + 1,
                            shaft_type,
                        );
                    }
                    z += 5;
                }
            }
        }
    }

    fn is_interior(
        &self,
        access: &FeatureAccess<'_>,
        tags: &BlockTags,
        x: i32,
        y: i32,
        z: i32,
        chunk_box: &BlockBox,
    ) -> bool {
        let pos = self.piece.offset_pos(x, y + 1, z);
        chunk_box.contains_pos(pos) && pos.1 < access.base_ocean_floor_y(pos.0, pos.2, tags) + 1
    }

    fn has_sturdy_neighbours(
        &self,
        access: &FeatureAccess<'_>,
        chunk_box: &BlockBox,
        x: i32,
        y: i32,
        z: i32,
        count: i32,
    ) -> bool {
        let wp = self.piece.offset_pos(x, y, z);
        let mut sturdy = 0;
        for dir in BlockDirection::ALL {
            let (dx, dy, dz) = dir.offset();
            let np = (wp.0 + dx, wp.1 + dy, wp.2 + dz);
            if chunk_box.contains_pos(np) && is_full_solid_cube(access.get(np.0, np.1, np.2)) {
                sturdy += 1;
                if sturdy >= count {
                    return true;
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn maybe_place_cobweb(
        &self,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        chunk_box: &BlockBox,
        rng: &mut ChunkRandom,
        prob: f32,
        x: i32,
        y: i32,
        z: i32,
    ) {
        if self.is_interior(access, tags, x, y, z, chunk_box)
            && rng.next_f32() < prob
            && self.has_sturdy_neighbours(access, chunk_box, x, y, z, 2)
        {
            let cobweb = resolve_state("minecraft:cobweb", &BTreeMap::new());
            self.piece.add_block(access, cobweb, x, y, z, chunk_box);
        }
    }

    fn is_supporting_box(
        &self,
        access: &FeatureAccess<'_>,
        chunk_box: &BlockBox,
        x0: i32,
        x1: i32,
        y1: i32,
        z0: i32,
    ) -> bool {
        for x in x0..=x1 {
            let wp = self.piece.offset_pos(x, y1 + 1, z0);
            if !chunk_box.contains_pos(wp) || is_air_block(access.get(wp.0, wp.1, wp.2)) {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn place_support(
        &self,
        access: &mut FeatureAccess<'_>,
        chunk_box: &BlockBox,
        x0: i32,
        y0: i32,
        z: i32,
        y1: i32,
        x1: i32,
        rng: &mut ChunkRandom,
    ) {
        if !self.is_supporting_box(access, chunk_box, x0, x1, y1, z) {
            return;
        }
        let planks = self.shaft_type.planks();
        let fence_w = self.shaft_type.fence_with_side("west");
        let fence_e = self.shaft_type.fence_with_side("east");

        self.piece
            .fill(access, chunk_box, x0, y0, z, x0, y1 - 1, z, fence_w);
        self.piece
            .fill(access, chunk_box, x1, y0, z, x1, y1 - 1, z, fence_e);

        if rng.next_i32_bound(4) == 0 {
            self.piece
                .fill(access, chunk_box, x0, y1, z, x0, y1, z, planks);
            self.piece
                .fill(access, chunk_box, x1, y1, z, x1, y1, z, planks);
        } else {
            self.piece
                .fill(access, chunk_box, x0, y1, z, x1, y1, z, planks);

            let mut ps = BTreeMap::new();
            ps.insert("facing".to_string(), "south".to_string());
            let torch_s = resolve_state("minecraft:wall_torch", &ps);

            let mut pn = BTreeMap::new();
            pn.insert("facing".to_string(), "north".to_string());
            let torch_n = resolve_state("minecraft:wall_torch", &pn);

            if rng.next_f32() < 0.05 {
                self.piece
                    .add_block(access, torch_s, x0 + 1, y1, z - 1, chunk_box);
            }
            if rng.next_f32() < 0.05 {
                self.piece
                    .add_block(access, torch_n, x0 + 1, y1, z + 1, chunk_box);
            }
        }
    }

    fn create_chest(
        &self,
        access: &mut FeatureAccess<'_>,
        chunk_box: &BlockBox,
        rng: &mut ChunkRandom,
        x: i32,
        y: i32,
        z: i32,
    ) -> bool {
        let pos = self.piece.offset_pos(x, y, z);
        if chunk_box.contains_pos(pos) {
            let cur = access.get(pos.0, pos.1, pos.2);
            let below = access.get(pos.0, pos.1 - 1, pos.2);
            if is_air_block(cur) && !is_air_block(below) {
                let shape = if rng.next_bool() {
                    "north_south"
                } else {
                    "east_west"
                };
                let mut props = BTreeMap::new();
                props.insert("shape".to_string(), shape.to_string());
                props.insert("waterlogged".to_string(), "false".to_string());
                let rail_state = resolve_state("minecraft:rail", &props);
                self.piece
                    .add_block(access, rail_state, x, y, z, chunk_box);
                let _loot_seed = rng.next_i64();
                return true;
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn set_planks_block(
        &self,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        chunk_box: &BlockBox,
        planks: BlockRuntimeId,
        x: i32,
        y: i32,
        z: i32,
    ) {
        if !self.is_interior(access, tags, x, y, z, chunk_box) {
            return;
        }
        let pos = self.piece.offset_pos(x, y, z);
        if !is_full_solid_cube(access.get(pos.0, pos.1, pos.2)) {
            access.set(pos.0, pos.1, pos.2, planks);
        }
    }

    fn place_double_lower_or_upper_support(
        &self,
        access: &mut FeatureAccess<'_>,
        chunk_box: &BlockBox,
        x: i32,
        y: i32,
        z: i32,
    ) {
        let wood = self.shaft_type.wood();
        let planks = self.shaft_type.planks();

        let p1 = self.piece.offset_pos(x, y, z);
        if chunk_box.contains_pos(p1) && access.get(p1.0, p1.1, p1.2) == planks {
            self.fill_pillar_down_or_chain_up(access, wood, x, y, z, chunk_box);
        }

        let p2 = self.piece.offset_pos(x + 2, y, z);
        if chunk_box.contains_pos(p2) && access.get(p2.0, p2.1, p2.2) == planks {
            self.fill_pillar_down_or_chain_up(access, wood, x + 2, y, z, chunk_box);
        }
    }

    fn fill_pillar_down_or_chain_up(
        &self,
        access: &mut FeatureAccess<'_>,
        pillar_state: BlockRuntimeId,
        x: i32,
        y: i32,
        z: i32,
        chunk_box: &BlockBox,
    ) {
        let wp = self.piece.offset_pos(x, y, z);
        if !chunk_box.contains_pos(wp) {
            return;
        }
        let wy = wp.1;
        let mut dist = 1;
        let mut check_below = true;
        let mut check_above = true;
        let min_y = access.min_y();
        let max_y = access.max_y();

        while check_below || check_above {
            if check_below {
                let by = wy - dist;
                let bs = access.get(wp.0, by, wp.2);
                let is_lava = block_name(bs).is_some_and(|e| e.name == "minecraft:lava");
                let empty_below = is_replaceable_by_structures(bs) && !is_lava;

                if !empty_below && is_full_solid_cube(bs) {
                    for py in (by + 1)..wy {
                        access.set(wp.0, py, wp.2, pillar_state);
                    }
                    return;
                }
                check_below = dist <= 20 && empty_below && by > min_y + 1;
            }

            if check_above {
                let ay = wy + dist;
                let astate = access.get(wp.0, ay, wp.2);
                let empty_above = is_replaceable_by_structures(astate);

                if !empty_above && is_full_solid_cube(astate) && !is_falling_block(astate) {
                    access.set(wp.0, wy + 1, wp.2, self.shaft_type.fence());
                    let chain = resolve_state("minecraft:iron_chain", &BTreeMap::new());
                    for py in (wy + 2)..ay {
                        access.set(wp.0, py, wp.2, chain);
                    }
                    return;
                }
                check_above = dist <= 50 && empty_above && ay < max_y;
            }
            dist += 1;
        }
    }

    fn place(
        &self,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        rng: &mut ChunkRandom,
        chunk_box: &BlockBox,
    ) {
        if is_in_invalid_location(&self.piece.bounding_box, access, chunk_box) {
            return;
        }

        let air = cave_air();
        let length = self.num_sections * 5 - 1;
        let planks = self.shaft_type.planks();

        self.piece
            .fill(access, chunk_box, 0, 0, 0, 2, 1, length, air);

        for x in 0..=2 {
            for z in 0..=length {
                if rng.next_f32() <= 0.8 {
                    self.piece.add_block(access, air, x, 2, z, chunk_box);
                }
            }
        }

        if self.spider_corridor {
            let cobweb = resolve_state("minecraft:cobweb", &BTreeMap::new());
            for y in 0..=1 {
                for x in 0..=2 {
                    for z in 0..=length {
                        if rng.next_f32() <= 0.6
                            && self.is_interior(access, tags, x, y, z, chunk_box)
                        {
                            self.piece.add_block(access, cobweb, x, y, z, chunk_box);
                        }
                    }
                }
            }
        }

        let mut has_placed_spider = false;
        for section in 0..self.num_sections {
            let z = 2 + section * 5;
            self.place_support(access, chunk_box, 0, 0, z, 2, 2, rng);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.1, 0, 2, z - 1);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.1, 2, 2, z - 1);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.1, 0, 2, z + 1);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.1, 2, 2, z + 1);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.05, 0, 2, z - 2);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.05, 2, 2, z - 2);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.05, 0, 2, z + 2);
            self.maybe_place_cobweb(access, tags, chunk_box, rng, 0.05, 2, 2, z + 2);

            if rng.next_i32_bound(100) == 0 {
                self.create_chest(access, chunk_box, rng, 2, 0, z - 1);
            }
            if rng.next_i32_bound(100) == 0 {
                self.create_chest(access, chunk_box, rng, 0, 0, z + 1);
            }

            if self.spider_corridor && !has_placed_spider {
                let spawner_z = z - 1 + rng.next_i32_bound(3);
                let spawner_pos = self.piece.offset_pos(1, 0, spawner_z);
                if chunk_box.contains_pos(spawner_pos)
                    && self.is_interior(access, tags, 1, 0, spawner_z, chunk_box)
                {
                    has_placed_spider = true;
                    let spawner = resolve_state("minecraft:spawner", &BTreeMap::new());
                    access.set(spawner_pos.0, spawner_pos.1, spawner_pos.2, spawner);
                }
            }
        }

        for x in 0..=2 {
            for z2 in 0..=length {
                self.set_planks_block(access, tags, chunk_box, planks, x, -1, z2);
            }
        }

        self.place_double_lower_or_upper_support(access, chunk_box, 0, -1, 2);
        if self.num_sections > 1 {
            let last_support = length - 2;
            self.place_double_lower_or_upper_support(access, chunk_box, 0, -1, last_support);
        }

        if self.has_rails {
            let mut props = BTreeMap::new();
            props.insert("shape".to_string(), "north_south".to_string());
            props.insert("waterlogged".to_string(), "false".to_string());
            let rail_state = resolve_state("minecraft:rail", &props);
            for z3 in 0..=length {
                let floor_pos = self.piece.offset_pos(1, -1, z3);
                if chunk_box.contains_pos(floor_pos) {
                    let floor = access.get(floor_pos.0, floor_pos.1, floor_pos.2);
                    if !is_air_block(floor) && is_full_solid_cube(floor) {
                        let prob = if self.is_interior(access, tags, 1, 0, z3, chunk_box) {
                            0.7
                        } else {
                            0.9
                        };
                        if rng.next_f32() < prob {
                            self.piece
                                .add_block(access, rail_state, 1, 0, z3, chunk_box);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// MineShaftCrossing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct MineShaftCrossing {
    pub piece: StructurePiece,
    pub shaft_type: MineshaftType,
    pub direction: Option<BlockDirection>,
    pub is_two_floored: bool,
}

impl MineShaftCrossing {
    const fn new(
        gen_depth: u32,
        bounding_box: BlockBox,
        direction: Option<BlockDirection>,
        shaft_type: MineshaftType,
    ) -> Self {
        let is_two_floored = bounding_box.max_y - bounding_box.min_y + 1 > 3;
        let mut piece = StructurePiece::new(bounding_box, gen_depth);
        piece.set_facing(direction);
        Self {
            piece,
            shaft_type,
            direction,
            is_two_floored,
        }
    }

    fn find_crossing(
        list: &PieceList,
        rng: &mut LegacyRandom,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: BlockDirection,
    ) -> Option<BlockBox> {
        let y1 = if rng.next_i32_bound(4) == 0 { 6 } else { 2 };
        let mut box_cand = match direction {
            BlockDirection::South => BlockBox::new(-1, 0, 0, 3, y1, 4),
            BlockDirection::West => BlockBox::new(-4, 0, -1, 0, y1, 3),
            BlockDirection::East => BlockBox::new(0, 0, -1, 4, y1, 3),
            _ => BlockBox::new(-1, 0, -4, 3, y1, 0),
        };
        box_cand.move_pos(foot_x, foot_y, foot_z);
        (!list.has_intersecting(&box_cand)).then_some(box_cand)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_crossing_children(
        bb: &BlockBox,
        depth: u32,
        direction: Option<BlockDirection>,
        is_two_floored: bool,
        start_piece_box: &BlockBox,
        shaft_type: MineshaftType,
        list: &mut PieceList,
        rng: &mut LegacyRandom,
    ) {
        let dir = direction.unwrap_or(BlockDirection::North);
        match dir {
            BlockDirection::North => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.min_z - 1,
                    BlockDirection::North,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x - 1,
                    bb.min_y,
                    bb.min_z + 1,
                    BlockDirection::West,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.max_x + 1,
                    bb.min_y,
                    bb.min_z + 1,
                    BlockDirection::East,
                    depth,
                    shaft_type,
                );
            }
            BlockDirection::South => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.max_z + 1,
                    BlockDirection::South,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x - 1,
                    bb.min_y,
                    bb.min_z + 1,
                    BlockDirection::West,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.max_x + 1,
                    bb.min_y,
                    bb.min_z + 1,
                    BlockDirection::East,
                    depth,
                    shaft_type,
                );
            }
            BlockDirection::West => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.min_z - 1,
                    BlockDirection::North,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.max_z + 1,
                    BlockDirection::South,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x - 1,
                    bb.min_y,
                    bb.min_z + 1,
                    BlockDirection::West,
                    depth,
                    shaft_type,
                );
            }
            BlockDirection::East => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.min_z - 1,
                    BlockDirection::North,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y,
                    bb.max_z + 1,
                    BlockDirection::South,
                    depth,
                    shaft_type,
                );
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.max_x + 1,
                    bb.min_y,
                    bb.min_z + 1,
                    BlockDirection::East,
                    depth,
                    shaft_type,
                );
            }
            _ => {}
        }

        if is_two_floored {
            if rng.next_bool() {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y + 4,
                    bb.min_z - 1,
                    BlockDirection::North,
                    depth,
                    shaft_type,
                );
            }
            if rng.next_bool() {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x - 1,
                    bb.min_y + 4,
                    bb.min_z + 1,
                    BlockDirection::West,
                    depth,
                    shaft_type,
                );
            }
            if rng.next_bool() {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.max_x + 1,
                    bb.min_y + 4,
                    bb.min_z + 1,
                    BlockDirection::East,
                    depth,
                    shaft_type,
                );
            }
            if rng.next_bool() {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x + 1,
                    bb.min_y + 4,
                    bb.max_z + 1,
                    BlockDirection::South,
                    depth,
                    shaft_type,
                );
            }
        }
    }

    fn place(&self, access: &mut FeatureAccess<'_>, tags: &BlockTags, chunk_box: &BlockBox) {
        if is_in_invalid_location(&self.piece.bounding_box, access, chunk_box) {
            return;
        }
        let air = cave_air();
        let planks = self.shaft_type.planks();
        let bb = self.piece.bounding_box;

        if self.is_two_floored {
            for y in bb.min_y..=(bb.min_y + 2) {
                for x in (bb.min_x + 1)..bb.max_x {
                    for z in bb.min_z..=bb.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
                for x in bb.min_x..=bb.max_x {
                    for z in (bb.min_z + 1)..bb.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
            }
            for y in (bb.max_y - 2)..=bb.max_y {
                for x in (bb.min_x + 1)..bb.max_x {
                    for z in bb.min_z..=bb.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
                for x in bb.min_x..=bb.max_x {
                    for z in (bb.min_z + 1)..bb.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
            }
            let mid_y = bb.min_y + 3;
            for x in (bb.min_x + 1)..bb.max_x {
                for z in (bb.min_z + 1)..bb.max_z {
                    if chunk_box.contains(x, mid_y, z) {
                        access.set(x, mid_y, z, air);
                    }
                }
            }
        } else {
            for y in bb.min_y..=bb.max_y {
                for x in (bb.min_x + 1)..bb.max_x {
                    for z in bb.min_z..=bb.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
                for x in bb.min_x..=bb.max_x {
                    for z in (bb.min_z + 1)..bb.max_z {
                        if chunk_box.contains(x, y, z) {
                            access.set(x, y, z, air);
                        }
                    }
                }
            }
        }

        for (cx, cz) in [
            (bb.min_x + 1, bb.min_z + 1),
            (bb.min_x + 1, bb.max_z - 1),
            (bb.max_x - 1, bb.min_z + 1),
            (bb.max_x - 1, bb.max_z - 1),
        ] {
            let above = (cx, bb.max_y + 1, cz);
            if chunk_box.contains_pos(above) && !is_air_block(access.get(above.0, above.1, above.2))
            {
                for py in bb.min_y..=bb.max_y {
                    if chunk_box.contains(cx, py, cz) {
                        access.set(cx, py, cz, planks);
                    }
                }
            }
        }

        let floor_y = bb.min_y - 1;
        for x in bb.min_x..=bb.max_x {
            for z in bb.min_z..=bb.max_z {
                let inside = (x, bb.min_y, z);
                if chunk_box.contains_pos(inside)
                    && inside.1 < access.base_ocean_floor_y(inside.0, inside.2, tags) + 1
                {
                    let cur = access.get(x, floor_y, z);
                    if !is_full_solid_cube(cur) {
                        access.set(x, floor_y, z, planks);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// MineShaftStairs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct MineShaftStairs {
    pub piece: StructurePiece,
    pub shaft_type: MineshaftType,
}

impl MineShaftStairs {
    const fn new(
        gen_depth: u32,
        bounding_box: BlockBox,
        direction: BlockDirection,
        shaft_type: MineshaftType,
    ) -> Self {
        let mut piece = StructurePiece::new(bounding_box, gen_depth);
        piece.set_facing(Some(direction));
        Self { piece, shaft_type }
    }

    fn find_stairs(
        list: &PieceList,
        foot_x: i32,
        foot_y: i32,
        foot_z: i32,
        direction: BlockDirection,
    ) -> Option<BlockBox> {
        let mut box_cand = match direction {
            BlockDirection::South => BlockBox::new(0, -5, 0, 2, 2, 8),
            BlockDirection::West => BlockBox::new(-8, -5, 0, 0, 2, 2),
            BlockDirection::East => BlockBox::new(0, -5, 0, 8, 2, 2),
            _ => BlockBox::new(0, -5, -8, 2, 2, 0),
        };
        box_cand.move_pos(foot_x, foot_y, foot_z);
        (!list.has_intersecting(&box_cand)).then_some(box_cand)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_stairs_children(
        bb: &BlockBox,
        depth: u32,
        direction: Option<BlockDirection>,
        start_piece_box: &BlockBox,
        shaft_type: MineshaftType,
        list: &mut PieceList,
        rng: &mut LegacyRandom,
    ) {
        let dir = direction.unwrap_or(BlockDirection::North);
        match dir {
            BlockDirection::North => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x,
                    bb.min_y,
                    bb.min_z - 1,
                    BlockDirection::North,
                    depth,
                    shaft_type,
                );
            }
            BlockDirection::South => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x,
                    bb.min_y,
                    bb.max_z + 1,
                    BlockDirection::South,
                    depth,
                    shaft_type,
                );
            }
            BlockDirection::West => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.min_x - 1,
                    bb.min_y,
                    bb.min_z,
                    BlockDirection::West,
                    depth,
                    shaft_type,
                );
            }
            BlockDirection::East => {
                generate_and_add_piece(
                    start_piece_box,
                    list,
                    rng,
                    bb.max_x + 1,
                    bb.min_y,
                    bb.min_z,
                    BlockDirection::East,
                    depth,
                    shaft_type,
                );
            }
            _ => {}
        }
    }

    fn place(&self, access: &mut FeatureAccess<'_>, chunk_box: &BlockBox) {
        if is_in_invalid_location(&self.piece.bounding_box, access, chunk_box) {
            return;
        }
        let air = cave_air();
        self.piece.fill(access, chunk_box, 0, 5, 0, 2, 7, 1, air);
        self.piece.fill(access, chunk_box, 0, 0, 7, 2, 2, 8, air);

        for i in 0..5 {
            let y_min = 5 - i - i32::from(i < 4);
            let y_max = 7 - i;
            let z = 2 + i;
            self.piece
                .fill(access, chunk_box, 0, y_min, z, 2, y_max, z, air);
        }
    }
}
