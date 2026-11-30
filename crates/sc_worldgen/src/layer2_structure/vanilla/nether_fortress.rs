//! 原版下界要塞（PumpkinMC `structure/structures/nether_fortress/` 1:1 移植）。

use std::collections::BTreeMap;

use sc_world::chunk::BlockRuntimeId;

use crate::layer2_structure::vanilla::{
    large_feature_seed, BlockBox, BlockDirection, StructurePiece,
};
use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::ir::resolve_state;
use crate::random::{ChunkRandom, LegacyRandom, RngSource};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FortressPieceKind {
    Bridge,
    BridgeCrossing,
    BridgeSmallCrossing,
    BridgeStairs,
    BridgePlatform,
    CorridorExit,
    SmallCorridor,
    CorridorCrossing,
    CorridorRightTurn,
    CorridorLeftTurn,
    CorridorStairs,
    CorridorBalcony,
    CorridorNetherWartsRoom,
    BridgeEnd,
}

#[derive(Clone, Debug)]
pub struct FortressPiece {
    pub kind: FortressPieceKind,
    pub piece: StructurePiece,
    /// `BridgeEnd` 的局部破碎种子；`CorridorLeftTurn`/`CorridorRightTurn` 的宝箱标记。
    pub extra_seed: u32,
    pub contains_chest: bool,
}

#[derive(Clone, Debug)]
pub struct NetherFortressStart {
    pub start_pos: (i32, i32, i32),
    pub bounding_box: BlockBox,
    pub pieces: Vec<FortressPiece>,
}

#[derive(Clone, Debug)]
struct PieceWeight {
    kind: FortressPieceKind,
    weight: i32,
    limit: u32,
    generated_count: u32,
    repeatable: bool,
}

impl PieceWeight {
    const fn new(kind: FortressPieceKind, weight: i32, limit: u32, repeatable: bool) -> Self {
        Self {
            kind,
            weight,
            limit,
            generated_count: 0,
            repeatable,
        }
    }

    const fn can_generate(&self) -> bool {
        self.limit == 0 || self.generated_count < self.limit
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingChild {
    kind: FortressPieceKind,
    bbox: BlockBox,
    orientation: BlockDirection,
    depth: u32,
}

struct FortressState {
    previous_piece: Option<FortressPieceKind>,
    available_bridge_pieces: Vec<PieceWeight>,
    available_castle_pieces: Vec<PieceWeight>,
}

fn random_horizontal_direction(rng: &mut LegacyRandom) -> BlockDirection {
    match rng.next_i32_bound(4) {
        0 => BlockDirection::North,
        1 => BlockDirection::East,
        2 => BlockDirection::South,
        _ => BlockDirection::West,
    }
}

fn is_in_bounds(bb: &BlockBox) -> bool {
    bb.min_y > 10
}

fn has_intersecting(pieces: &[FortressPiece], bb: &BlockBox) -> bool {
    pieces.iter().any(|p| p.piece.bounding_box.intersects(bb))
}

pub fn generate_nether_fortress_start(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
) -> NetherFortressStart {
    let seed = large_feature_seed(world_seed, chunk_x, chunk_z);
    let mut rng = LegacyRandom::new(seed);

    let start_x = (chunk_x << 4) + 2;
    let start_z = (chunk_z << 4) + 2;
    let start_orientation = random_horizontal_direction(&mut rng);
    let start_box = BlockBox::create_box(
        start_x,
        64,
        start_z,
        start_orientation.is_z_axis(),
        19,
        10,
        19,
    );
    let mut sp = StructurePiece::new(start_box, 0);
    sp.set_facing(Some(start_orientation));

    let mut pieces = vec![FortressPiece {
        kind: FortressPieceKind::BridgeCrossing,
        piece: sp,
        extra_seed: 0,
        contains_chest: false,
    }];

    let start_child = PendingChild {
        kind: FortressPieceKind::BridgeCrossing,
        bbox: start_box,
        orientation: start_orientation,
        depth: 0,
    };

    let mut state = FortressState {
        previous_piece: None,
        available_bridge_pieces: vec![
            PieceWeight::new(FortressPieceKind::Bridge, 30, 0, true),
            PieceWeight::new(FortressPieceKind::BridgeCrossing, 10, 4, false),
            PieceWeight::new(FortressPieceKind::BridgeSmallCrossing, 10, 4, false),
            PieceWeight::new(FortressPieceKind::BridgeStairs, 10, 3, false),
            PieceWeight::new(FortressPieceKind::BridgePlatform, 5, 2, false),
            PieceWeight::new(FortressPieceKind::CorridorExit, 5, 1, false),
        ],
        available_castle_pieces: vec![
            PieceWeight::new(FortressPieceKind::SmallCorridor, 25, 0, true),
            PieceWeight::new(FortressPieceKind::CorridorCrossing, 15, 5, false),
            PieceWeight::new(FortressPieceKind::CorridorRightTurn, 5, 10, false),
            PieceWeight::new(FortressPieceKind::CorridorLeftTurn, 5, 10, false),
            PieceWeight::new(FortressPieceKind::CorridorStairs, 10, 3, true),
            PieceWeight::new(FortressPieceKind::CorridorBalcony, 7, 2, false),
            PieceWeight::new(FortressPieceKind::CorridorNetherWartsRoom, 5, 2, false),
        ],
    };

    let mut pending = Vec::new();
    add_children(
        &start_child,
        &start_box,
        &mut state,
        &mut rng,
        &mut pieces,
        &mut pending,
    );

    while !pending.is_empty() {
        let idx = rng.next_i32_bound(pending.len() as i32) as usize;
        let child = pending.remove(idx);
        add_children(
            &child,
            &start_box,
            &mut state,
            &mut rng,
            &mut pieces,
            &mut pending,
        );
    }

    // move_inside_heights(48, 70)
    let mut bbox = BlockBox::encompass_all(pieces.iter().map(|p| p.piece.bounding_box))
        .unwrap_or(start_box);
    let y_span = bbox.max_y - bbox.min_y + 1;
    let height_span = 70 - 48 + 1 - y_span;
    let y0_pos = if height_span > 1 {
        48 + rng.next_i32_bound(height_span)
    } else {
        48
    };
    let dy = y0_pos - bbox.min_y;
    for p in &mut pieces {
        p.piece.translate(0, dy, 0);
    }
    bbox.move_pos(0, dy, 0);

    NetherFortressStart {
        start_pos: (chunk_x << 4, 64, chunk_z << 4),
        bounding_box: bbox,
        pieces,
    }
}

fn add_children(
    child: &PendingChild,
    start_box: &BlockBox,
    state: &mut FortressState,
    rng: &mut LegacyRandom,
    pieces: &mut Vec<FortressPiece>,
    pending: &mut Vec<PendingChild>,
) {
    match child.kind {
        FortressPieceKind::BridgeCrossing => {
            gen_forward(child, start_box, state, rng, pieces, pending, 8, 3, false);
            gen_left(child, start_box, state, rng, pieces, pending, 3, 8, false);
            gen_right(child, start_box, state, rng, pieces, pending, 3, 8, false);
        }
        FortressPieceKind::Bridge => {
            gen_forward(child, start_box, state, rng, pieces, pending, 1, 3, false);
        }
        FortressPieceKind::BridgeSmallCrossing => {
            gen_forward(child, start_box, state, rng, pieces, pending, 2, 0, false);
            gen_left(child, start_box, state, rng, pieces, pending, 0, 2, false);
            gen_right(child, start_box, state, rng, pieces, pending, 0, 2, false);
        }
        FortressPieceKind::BridgeStairs => {
            gen_right(child, start_box, state, rng, pieces, pending, 6, 2, false);
        }
        FortressPieceKind::BridgePlatform | FortressPieceKind::BridgeEnd => {}
        FortressPieceKind::CorridorExit => {
            gen_forward(child, start_box, state, rng, pieces, pending, 5, 3, true);
        }
        FortressPieceKind::SmallCorridor | FortressPieceKind::CorridorStairs => {
            gen_forward(child, start_box, state, rng, pieces, pending, 1, 0, true);
        }
        FortressPieceKind::CorridorCrossing => {
            gen_forward(child, start_box, state, rng, pieces, pending, 1, 0, true);
            gen_left(child, start_box, state, rng, pieces, pending, 0, 1, true);
            gen_right(child, start_box, state, rng, pieces, pending, 0, 1, true);
        }
        FortressPieceKind::CorridorRightTurn => {
            gen_right(child, start_box, state, rng, pieces, pending, 0, 1, true);
        }
        FortressPieceKind::CorridorLeftTurn => {
            gen_left(child, start_box, state, rng, pieces, pending, 0, 1, true);
        }
        FortressPieceKind::CorridorBalcony => {
            let z_off = match child.orientation {
                BlockDirection::West | BlockDirection::North => 5,
                _ => 1,
            };
            let is_castle_left = rng.next_i32_bound(8) > 0;
            gen_left(
                child,
                start_box,
                state,
                rng,
                pieces,
                pending,
                0,
                z_off,
                is_castle_left,
            );
            let is_castle_right = rng.next_i32_bound(8) > 0;
            gen_right(
                child,
                start_box,
                state,
                rng,
                pieces,
                pending,
                0,
                z_off,
                is_castle_right,
            );
        }
        FortressPieceKind::CorridorNetherWartsRoom => {
            gen_forward(child, start_box, state, rng, pieces, pending, 5, 3, true);
            gen_forward(child, start_box, state, rng, pieces, pending, 5, 11, true);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn gen_forward(
    parent: &PendingChild,
    start_box: &BlockBox,
    state: &mut FortressState,
    rng: &mut LegacyRandom,
    pieces: &mut Vec<FortressPiece>,
    pending: &mut Vec<PendingChild>,
    x_off: i32,
    y_off: i32,
    is_castle: bool,
) {
    let (nx, ny, nz) = match parent.orientation {
        BlockDirection::North => (
            parent.bbox.min_x + x_off,
            parent.bbox.min_y + y_off,
            parent.bbox.min_z - 1,
        ),
        BlockDirection::South => (
            parent.bbox.min_x + x_off,
            parent.bbox.min_y + y_off,
            parent.bbox.max_z + 1,
        ),
        BlockDirection::West => (
            parent.bbox.min_x - 1,
            parent.bbox.min_y + y_off,
            parent.bbox.min_z + x_off,
        ),
        BlockDirection::East => (
            parent.bbox.max_x + 1,
            parent.bbox.min_y + y_off,
            parent.bbox.min_z + x_off,
        ),
        _ => return,
    };
    generate_and_add(
        start_box,
        state,
        rng,
        pieces,
        pending,
        nx,
        ny,
        nz,
        parent.orientation,
        parent.depth,
        is_castle,
    );
}

#[allow(clippy::too_many_arguments)]
fn gen_left(
    parent: &PendingChild,
    start_box: &BlockBox,
    state: &mut FortressState,
    rng: &mut LegacyRandom,
    pieces: &mut Vec<FortressPiece>,
    pending: &mut Vec<PendingChild>,
    y_off: i32,
    z_off: i32,
    is_castle: bool,
) {
    let (nx, ny, nz, next_facing) = match parent.orientation {
        BlockDirection::North | BlockDirection::South => (
            parent.bbox.min_x - 1,
            parent.bbox.min_y + y_off,
            parent.bbox.min_z + z_off,
            BlockDirection::West,
        ),
        BlockDirection::West | BlockDirection::East => (
            parent.bbox.min_x + z_off,
            parent.bbox.min_y + y_off,
            parent.bbox.min_z - 1,
            BlockDirection::North,
        ),
        _ => return,
    };
    generate_and_add(
        start_box,
        state,
        rng,
        pieces,
        pending,
        nx,
        ny,
        nz,
        next_facing,
        parent.depth,
        is_castle,
    );
}

#[allow(clippy::too_many_arguments)]
fn gen_right(
    parent: &PendingChild,
    start_box: &BlockBox,
    state: &mut FortressState,
    rng: &mut LegacyRandom,
    pieces: &mut Vec<FortressPiece>,
    pending: &mut Vec<PendingChild>,
    y_off: i32,
    z_off: i32,
    is_castle: bool,
) {
    let (nx, ny, nz, next_facing) = match parent.orientation {
        BlockDirection::North | BlockDirection::South => (
            parent.bbox.max_x + 1,
            parent.bbox.min_y + y_off,
            parent.bbox.min_z + z_off,
            BlockDirection::East,
        ),
        BlockDirection::West | BlockDirection::East => (
            parent.bbox.min_x + z_off,
            parent.bbox.min_y + y_off,
            parent.bbox.max_z + 1,
            BlockDirection::South,
        ),
        _ => return,
    };
    generate_and_add(
        start_box,
        state,
        rng,
        pieces,
        pending,
        nx,
        ny,
        nz,
        next_facing,
        parent.depth,
        is_castle,
    );
}

#[allow(clippy::too_many_arguments)]
fn generate_and_add(
    start_box: &BlockBox,
    state: &mut FortressState,
    rng: &mut LegacyRandom,
    pieces: &mut Vec<FortressPiece>,
    pending: &mut Vec<PendingChild>,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: BlockDirection,
    depth: u32,
    is_castle: bool,
) {
    if (foot_x - start_box.min_x).abs() <= 112 && (foot_z - start_box.min_z).abs() <= 112 {
        let (piece_opt, child_opt) = generate_piece(
            state,
            is_castle,
            pieces,
            rng,
            foot_x,
            foot_y,
            foot_z,
            direction,
            depth + 1,
        );
        if let Some(p) = piece_opt {
            pieces.push(p);
            if let Some(ch) = child_opt {
                pending.push(ch);
            }
        }
    } else {
        let _ = create_piece(
            FortressPieceKind::BridgeEnd,
            pieces,
            rng,
            foot_x,
            foot_y,
            foot_z,
            direction,
            depth,
        );
    }
}

fn update_piece_weight(weights: &[PieceWeight]) -> i32 {
    let mut has_any = false;
    let mut total = 0;
    for w in weights {
        if w.limit > 0 && w.generated_count < w.limit {
            has_any = true;
        }
        total += w.weight;
    }
    if has_any { total } else { -1 }
}

#[allow(clippy::too_many_arguments)]
fn generate_piece(
    state: &mut FortressState,
    is_castle: bool,
    pieces: &[FortressPiece],
    rng: &mut LegacyRandom,
    foot_x: i32,
    foot_y: i32,
    foot_z: i32,
    direction: BlockDirection,
    depth: u32,
) -> (Option<FortressPiece>, Option<PendingChild>) {
    let weights = if is_castle {
        &mut state.available_castle_pieces
    } else {
        &mut state.available_bridge_pieces
    };

    let total_weight = update_piece_weight(weights);
    let do_stuff = total_weight > 0 && depth <= 30;
    let mut attempts = 0;

    while attempts < 5 && do_stuff {
        attempts += 1;
        let mut sel = rng.next_i32_bound(total_weight);
        for i in 0..weights.len() {
            sel -= weights[i].weight;
            if sel < 0 {
                let pw = &weights[i];
                let same_as_prev = state.previous_piece == Some(pw.kind) && !pw.repeatable;
                if !pw.can_generate() || same_as_prev {
                    break;
                }
                let kind = pw.kind;
                if let Some((piece, child)) =
                    create_piece(kind, pieces, rng, foot_x, foot_y, foot_z, direction, depth)
                {
                    weights[i].generated_count += 1;
                    state.previous_piece = Some(kind);
                    if !weights[i].can_generate() {
                        weights.remove(i);
                    }
                    return (Some(piece), Some(child));
                }
            }
        }
    }

    create_piece(
        FortressPieceKind::BridgeEnd,
        pieces,
        rng,
        foot_x,
        foot_y,
        foot_z,
        direction,
        depth,
    )
    .map_or((None, None), |(p, c)| (Some(p), Some(c)))
}

#[allow(clippy::too_many_arguments)]
fn create_piece(
    kind: FortressPieceKind,
    pieces: &[FortressPiece],
    rng: &mut LegacyRandom,
    x: i32,
    y: i32,
    z: i32,
    orientation: BlockDirection,
    depth: u32,
) -> Option<(FortressPiece, PendingChild)> {
    let bbox = match kind {
        FortressPieceKind::Bridge => BlockBox::rotated(x, y, z, -1, -3, 0, 5, 10, 19, orientation),
        FortressPieceKind::BridgeCrossing => {
            BlockBox::rotated(x, y, z, -8, -3, 0, 19, 10, 19, orientation)
        }
        FortressPieceKind::BridgeSmallCrossing => {
            BlockBox::rotated(x, y, z, -2, 0, 0, 7, 9, 7, orientation)
        }
        FortressPieceKind::BridgeStairs => {
            BlockBox::rotated(x, y, z, -2, 0, 0, 7, 11, 7, orientation)
        }
        FortressPieceKind::BridgePlatform => {
            BlockBox::rotated(x, y, z, -2, 0, 0, 7, 8, 9, orientation)
        }
        FortressPieceKind::CorridorExit | FortressPieceKind::CorridorNetherWartsRoom => {
            BlockBox::rotated(x, y, z, -5, -3, 0, 13, 14, 13, orientation)
        }
        FortressPieceKind::SmallCorridor
        | FortressPieceKind::CorridorCrossing
        | FortressPieceKind::CorridorRightTurn
        | FortressPieceKind::CorridorLeftTurn => {
            BlockBox::rotated(x, y, z, -1, 0, 0, 5, 7, 5, orientation)
        }
        FortressPieceKind::CorridorStairs => {
            BlockBox::rotated(x, y, z, -1, -7, 0, 5, 14, 10, orientation)
        }
        FortressPieceKind::CorridorBalcony => {
            BlockBox::rotated(x, y, z, -3, 0, 0, 9, 7, 9, orientation)
        }
        FortressPieceKind::BridgeEnd => {
            BlockBox::rotated(x, y, z, -1, -3, 0, 5, 10, 8, orientation)
        }
    };

    if !is_in_bounds(&bbox) || has_intersecting(pieces, &bbox) {
        return None;
    }

    let extra_seed = if kind == FortressPieceKind::BridgeEnd {
        rng.next_i32() as u32
    } else {
        0
    };
    let contains_chest = matches!(
        kind,
        FortressPieceKind::CorridorLeftTurn | FortressPieceKind::CorridorRightTurn
    ) && rng.next_i32_bound(3) == 0;

    let mut sp = StructurePiece::new(bbox, depth);
    sp.set_facing(Some(orientation));

    let fp = FortressPiece {
        kind,
        piece: sp,
        extra_seed,
        contains_chest,
    };
    let child = PendingChild {
        kind,
        bbox,
        orientation,
        depth,
    };
    Some((fp, child))
}

// ---------------------------------------------------------------------------
// 放置逻辑
// ---------------------------------------------------------------------------

fn nb_fence(west: bool, east: bool, north: bool, south: bool) -> BlockRuntimeId {
    let mut p = BTreeMap::new();
    p.insert("east".to_string(), east.to_string());
    p.insert("north".to_string(), north.to_string());
    p.insert("south".to_string(), south.to_string());
    p.insert("waterlogged".to_string(), "false".to_string());
    p.insert("west".to_string(), west.to_string());
    resolve_state("minecraft:nether_brick_fence", &p)
}

fn nb_stairs(facing: &str) -> BlockRuntimeId {
    let mut p = BTreeMap::new();
    p.insert("facing".to_string(), facing.to_string());
    p.insert("half".to_string(), "bottom".to_string());
    p.insert("shape".to_string(), "straight".to_string());
    p.insert("waterlogged".to_string(), "false".to_string());
    resolve_state("minecraft:nether_brick_stairs", &p)
}

impl NetherFortressStart {
    pub fn place_in_chunk(
        &self,
        access: &mut FeatureAccess<'_>,
        rng: &mut ChunkRandom,
        chunk_box: &BlockBox,
    ) {
        for piece in &self.pieces {
            if !piece.piece.bounding_box.intersects(chunk_box) {
                continue;
            }
            piece.place(access, rng, chunk_box);
        }
    }
}

impl FortressPiece {
    #[allow(clippy::too_many_lines)]
    fn place(&self, access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, bb: &BlockBox) {
        let p = &self.piece;
        let nb = resolve_state("minecraft:nether_bricks", &BTreeMap::new());
        let air = resolve_state("minecraft:air", &BTreeMap::new());

        match self.kind {
            FortressPieceKind::Bridge => {
                p.fill_with_outline(access, bb, false, 0, 3, 0, 4, 4, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 5, 0, 3, 7, 18, air, air);
                p.fill_with_outline(access, bb, false, 0, 5, 0, 0, 5, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 5, 0, 4, 5, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 4, 2, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 13, 4, 2, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 0, 0, 4, 1, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 0, 15, 4, 1, 18, nb, nb);
                for i in 0..=4 {
                    for j in 0..=2 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                        p.fill_downwards(access, nb, i, -1, 18 - j, bb);
                    }
                }
                let fence_east = nb_fence(false, true, true, true);
                let fence_west = nb_fence(true, false, true, true);
                p.fill_with_outline(access, bb, false, 0, 1, 1, 0, 4, 1, fence_east, fence_east);
                p.fill_with_outline(access, bb, false, 0, 3, 4, 0, 4, 4, fence_east, fence_east);
                p.fill_with_outline(access, bb, false, 0, 3, 14, 0, 4, 14, fence_east, fence_east);
                p.fill_with_outline(access, bb, false, 0, 1, 17, 0, 4, 17, fence_east, fence_east);
                p.fill_with_outline(access, bb, false, 4, 1, 1, 4, 4, 1, fence_west, fence_west);
                p.fill_with_outline(access, bb, false, 4, 3, 4, 4, 4, 4, fence_west, fence_west);
                p.fill_with_outline(access, bb, false, 4, 3, 14, 4, 4, 14, fence_west, fence_west);
                p.fill_with_outline(access, bb, false, 4, 1, 17, 4, 4, 17, fence_west, fence_west);
            }
            FortressPieceKind::BridgeCrossing => {
                p.fill_with_outline(access, bb, false, 7, 3, 0, 11, 4, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 3, 7, 18, 4, 11, nb, nb);
                p.fill_with_outline(access, bb, false, 8, 5, 0, 10, 7, 18, air, air);
                p.fill_with_outline(access, bb, false, 0, 5, 8, 18, 7, 10, air, air);
                p.fill_with_outline(access, bb, false, 7, 5, 0, 7, 5, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 7, 5, 11, 7, 5, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 11, 5, 0, 11, 5, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 11, 5, 11, 11, 5, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 5, 7, 7, 5, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 11, 5, 7, 18, 5, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 5, 11, 7, 5, 11, nb, nb);
                p.fill_with_outline(access, bb, false, 11, 5, 11, 18, 5, 11, nb, nb);
                p.fill_with_outline(access, bb, false, 7, 2, 0, 11, 2, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 7, 2, 13, 11, 2, 18, nb, nb);
                p.fill_with_outline(access, bb, false, 7, 0, 0, 11, 1, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 7, 0, 15, 11, 1, 18, nb, nb);
                for i in 7..=11 {
                    for j in 0..=2 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                        p.fill_downwards(access, nb, i, -1, 18 - j, bb);
                    }
                }
                p.fill_with_outline(access, bb, false, 0, 2, 7, 5, 2, 11, nb, nb);
                p.fill_with_outline(access, bb, false, 13, 2, 7, 18, 2, 11, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 0, 7, 3, 1, 11, nb, nb);
                p.fill_with_outline(access, bb, false, 15, 0, 7, 18, 1, 11, nb, nb);
                for i in 0..=2 {
                    for j in 7..=11 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                        p.fill_downwards(access, nb, 18 - i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::BridgeEnd => {
                let mut local = LegacyRandom::new(i64::from(self.extra_seed));
                for i in 0..=4 {
                    for j in 3..=4 {
                        let k = local.next_i32_bound(8);
                        p.fill_with_outline(access, bb, false, i, j, 0, i, j, k, nb, nb);
                    }
                }
                let k0 = local.next_i32_bound(8);
                p.fill_with_outline(access, bb, false, 0, 5, 0, 0, 5, k0, nb, nb);
                let k1 = local.next_i32_bound(8);
                p.fill_with_outline(access, bb, false, 4, 5, 0, 4, 5, k1, nb, nb);
                for i in 0..=4 {
                    let j = local.next_i32_bound(5);
                    p.fill_with_outline(access, bb, false, i, 2, 0, i, 2, j, nb, nb);
                }
                for i in 0..=4 {
                    for j in 0..=1 {
                        let k = local.next_i32_bound(3);
                        p.fill_with_outline(access, bb, false, i, j, 0, i, j, k, nb, nb);
                    }
                }
            }
            FortressPieceKind::BridgePlatform => {
                p.fill_with_outline(access, bb, false, 0, 2, 0, 6, 7, 7, air, air);
                p.fill_with_outline(access, bb, false, 1, 0, 0, 5, 1, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 2, 1, 5, 2, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 3, 2, 5, 3, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 4, 3, 5, 4, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 2, 0, 1, 4, 2, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 2, 0, 5, 4, 2, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 5, 2, 1, 5, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 5, 2, 5, 5, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 5, 3, 0, 5, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 5, 3, 6, 5, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 5, 8, 5, 5, 8, nb, nb);
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                p.add_block(access, nb_fence(true, false, false, false), 1, 6, 3, bb);
                p.add_block(access, nb_fence(false, true, false, false), 5, 6, 3, bb);
                p.add_block(access, nb_fence(false, true, true, false), 0, 6, 3, bb);
                p.add_block(access, nb_fence(true, false, true, false), 6, 6, 3, bb);
                p.fill_with_outline(access, bb, false, 0, 6, 4, 0, 6, 7, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 6, 6, 4, 6, 6, 7, f_ns, f_ns);
                p.add_block(access, nb_fence(false, true, false, true), 0, 6, 8, bb);
                p.add_block(access, nb_fence(true, false, false, true), 6, 6, 8, bb);
                p.fill_with_outline(access, bb, false, 1, 6, 8, 5, 6, 8, f_ew, f_ew);
                p.add_block(access, nb_fence(false, true, false, false), 1, 7, 8, bb);
                p.fill_with_outline(access, bb, false, 2, 7, 8, 4, 7, 8, f_ew, f_ew);
                p.add_block(access, nb_fence(true, false, false, false), 5, 7, 8, bb);
                p.add_block(access, nb_fence(false, true, false, false), 2, 8, 8, bb);
                p.add_block(access, f_ew, 3, 8, 8, bb);
                p.add_block(access, nb_fence(true, false, false, false), 4, 8, 8, bb);

                let spawner_pos = p.offset_pos(3, 5, 5);
                if bb.contains_pos(spawner_pos) {
                    let spawner = resolve_state("minecraft:spawner", &BTreeMap::new());
                    access.set(spawner_pos.0, spawner_pos.1, spawner_pos.2, spawner);
                }
                for i in 0..=6 {
                    for j in 0..=6 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::BridgeSmallCrossing => {
                p.fill_with_outline(access, bb, false, 0, 0, 0, 6, 1, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 6, 7, 6, air, air);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 1, 6, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 6, 1, 6, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 2, 0, 6, 6, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 2, 6, 6, 6, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 0, 6, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 5, 0, 6, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 2, 0, 6, 6, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 2, 5, 6, 6, 6, nb, nb);
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                p.fill_with_outline(access, bb, false, 2, 6, 0, 4, 6, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 0, 4, 5, 0, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 2, 6, 6, 4, 6, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 6, 4, 5, 6, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 0, 6, 2, 0, 6, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 5, 2, 0, 5, 4, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 6, 6, 2, 6, 6, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 5, 2, 6, 5, 4, f_ns, f_ns);
                for i in 0..=6 {
                    for j in 0..=6 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::BridgeStairs => {
                p.fill_with_outline(access, bb, false, 0, 0, 0, 6, 1, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 6, 10, 6, air, air);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 1, 8, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 2, 0, 6, 8, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 1, 0, 8, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 2, 1, 6, 8, 6, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 2, 6, 5, 8, 6, nb, nb);
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                p.fill_with_outline(access, bb, false, 0, 3, 2, 0, 5, 4, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 6, 3, 2, 6, 5, 2, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 6, 3, 4, 6, 5, 4, f_ns, f_ns);
                p.add_block(access, nb, 5, 2, 5, bb);
                p.fill_with_outline(access, bb, false, 4, 2, 5, 4, 3, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 3, 2, 5, 3, 4, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 2, 5, 2, 5, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 2, 5, 1, 6, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 7, 1, 5, 7, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 8, 2, 6, 8, 4, air, air);
                p.fill_with_outline(access, bb, false, 2, 6, 0, 4, 8, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 0, 4, 5, 0, f_ew, f_ew);
                for i in 0..=6 {
                    for j in 0..=6 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::CorridorBalcony => {
                let f_ns = nb_fence(false, false, true, true);
                let f_ew = nb_fence(true, true, false, false);
                p.fill_with_outline(access, bb, false, 0, 0, 0, 8, 1, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 8, 5, 8, air, air);
                p.fill_with_outline(access, bb, false, 0, 6, 0, 8, 6, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 2, 5, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 2, 0, 8, 5, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 3, 0, 1, 4, 0, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 7, 3, 0, 7, 4, 0, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 0, 2, 4, 8, 2, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 1, 4, 2, 2, 4, air, air);
                p.fill_with_outline(access, bb, false, 6, 1, 4, 7, 2, 4, air, air);
                p.fill_with_outline(access, bb, false, 1, 3, 8, 7, 3, 8, f_ew, f_ew);
                p.add_block(access, nb_fence(false, true, false, true), 0, 3, 8, bb);
                p.add_block(access, nb_fence(true, false, false, true), 8, 3, 8, bb);
                p.fill_with_outline(access, bb, false, 0, 3, 6, 0, 3, 7, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 8, 3, 6, 8, 3, 7, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 0, 3, 4, 0, 5, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 8, 3, 4, 8, 5, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 3, 5, 2, 5, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 3, 5, 7, 5, 5, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 4, 5, 1, 5, 5, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 7, 4, 5, 7, 5, 5, f_ew, f_ew);
                for i in 0..=5 {
                    for j in 0..=8 {
                        p.fill_downwards(access, nb, j, -1, i, bb);
                    }
                }
            }
            FortressPieceKind::CorridorCrossing => {
                p.fill_with_outline(access, bb, false, 0, 0, 0, 4, 1, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 4, 5, 4, air, air);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 0, 5, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 2, 0, 4, 5, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 4, 0, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 2, 4, 4, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 6, 0, 4, 6, 4, nb, nb);
                for i in 0..=4 {
                    for j in 0..=4 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::CorridorExit => {
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                let f_none = nb_fence(false, false, false, false);
                p.fill_with_outline(access, bb, false, 0, 3, 0, 12, 4, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 5, 0, 12, 13, 12, air, air);
                p.fill_with_outline(access, bb, false, 0, 5, 0, 1, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 11, 5, 0, 12, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 11, 4, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 8, 5, 11, 10, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 9, 11, 7, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 0, 4, 12, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 8, 5, 0, 10, 12, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 9, 0, 7, 12, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 11, 2, 10, 12, 10, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 8, 0, 7, 8, 0, f_none, f_none);
                let mut i = 1;
                while i <= 11 {
                    p.fill_with_outline(access, bb, false, i, 10, 0, i, 11, 0, f_ew, f_ew);
                    p.fill_with_outline(access, bb, false, i, 10, 12, i, 11, 12, f_ew, f_ew);
                    p.fill_with_outline(access, bb, false, 0, 10, i, 0, 11, i, f_ns, f_ns);
                    p.fill_with_outline(access, bb, false, 12, 10, i, 12, 11, i, f_ns, f_ns);
                    p.add_block(access, nb, i, 13, 0, bb);
                    p.add_block(access, nb, i, 13, 12, bb);
                    p.add_block(access, nb, 0, 13, i, bb);
                    p.add_block(access, nb, 12, 13, i, bb);
                    if i != 11 {
                        p.add_block(access, f_ew, i + 1, 13, 0, bb);
                        p.add_block(access, f_ew, i + 1, 13, 12, bb);
                        p.add_block(access, f_ns, 0, 13, i + 1, bb);
                        p.add_block(access, f_ns, 12, 13, i + 1, bb);
                    }
                    i += 2;
                }
                p.add_block(access, nb_fence(false, true, true, false), 0, 13, 0, bb);
                p.add_block(access, nb_fence(false, true, false, true), 0, 13, 12, bb);
                p.add_block(access, nb_fence(true, false, false, true), 12, 13, 12, bb);
                p.add_block(access, nb_fence(true, false, true, false), 12, 13, 0, bb);
                let mut i = 3;
                while i <= 9 {
                    p.fill_with_outline(access, bb, false, 1, 7, i, 1, 8, i, f_ns, f_ns);
                    p.fill_with_outline(access, bb, false, 11, 7, i, 11, 8, i, f_ns, f_ns);
                    i += 2;
                }
                p.fill_with_outline(access, bb, false, 4, 2, 0, 8, 2, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 4, 12, 2, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 0, 0, 8, 1, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 0, 9, 8, 1, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 0, 4, 3, 1, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 9, 0, 4, 12, 1, 8, nb, nb);
                for i in 4..=8 {
                    for j in 0..=2 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                        p.fill_downwards(access, nb, i, -1, 12 - j, bb);
                    }
                }
                for i in 0..=2 {
                    for j in 4..=8 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                        p.fill_downwards(access, nb, 12 - i, -1, j, bb);
                    }
                }
                p.fill_with_outline(access, bb, false, 5, 5, 5, 7, 5, 7, nb, nb);
                p.fill_with_outline(access, bb, false, 6, 1, 6, 6, 4, 6, air, air);
                p.add_block(access, nb, 6, 0, 6, bb);
                let lava = resolve_state("minecraft:lava", &BTreeMap::new());
                p.add_block(access, lava, 6, 5, 6, bb);
            }
            FortressPieceKind::CorridorLeftTurn => {
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                p.fill_with_outline(access, bb, false, 0, 0, 0, 4, 1, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 4, 5, 4, air, air);
                p.fill_with_outline(access, bb, false, 4, 2, 0, 4, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 3, 1, 4, 4, 1, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 4, 3, 3, 4, 4, 3, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 0, 5, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 4, 3, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 3, 4, 1, 4, 4, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 3, 3, 4, 3, 4, 4, f_ew, f_ew);
                if self.contains_chest {
                    let cp = p.offset_pos(3, 2, 3);
                    if bb.contains_pos(cp) {
                        p.add_chest(access, bb, rng, 3, 2, 3);
                    }
                }
                p.fill_with_outline(access, bb, false, 0, 6, 0, 4, 6, 4, nb, nb);
                for i in 0..=4 {
                    for j in 0..=4 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::CorridorRightTurn => {
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                p.fill_with_outline(access, bb, false, 0, 0, 0, 4, 1, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 4, 5, 4, air, air);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 0, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 3, 1, 0, 4, 1, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 0, 3, 3, 0, 4, 3, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 4, 2, 0, 4, 5, 0, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 2, 4, 4, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 1, 3, 4, 1, 4, 4, f_ew, f_ew);
                p.fill_with_outline(access, bb, false, 3, 3, 4, 3, 4, 4, f_ew, f_ew);
                if self.contains_chest {
                    let cp = p.offset_pos(1, 2, 3);
                    if bb.contains_pos(cp) {
                        p.add_chest(access, bb, rng, 1, 2, 3);
                    }
                }
                p.fill_with_outline(access, bb, false, 0, 6, 0, 4, 6, 4, nb, nb);
                for i in 0..=4 {
                    for j in 0..=4 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
            FortressPieceKind::CorridorNetherWartsRoom => {
                let f_ew = nb_fence(true, true, false, false);
                let f_ns = nb_fence(false, false, true, true);
                let f_ns_west = nb_fence(true, false, true, true);
                let f_ns_east = nb_fence(false, true, true, true);
                p.fill_with_outline(access, bb, false, 0, 3, 0, 12, 4, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 5, 0, 12, 13, 12, air, air);
                p.fill_with_outline(access, bb, false, 0, 5, 0, 1, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 11, 5, 0, 12, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 11, 4, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 8, 5, 11, 10, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 9, 11, 7, 12, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 0, 4, 12, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 8, 5, 0, 10, 12, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 5, 9, 0, 7, 12, 1, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 11, 2, 10, 12, 10, nb, nb);
                let mut i = 1;
                while i <= 11 {
                    p.fill_with_outline(access, bb, false, i, 10, 0, i, 11, 0, f_ew, f_ew);
                    p.fill_with_outline(access, bb, false, i, 10, 12, i, 11, 12, f_ew, f_ew);
                    p.fill_with_outline(access, bb, false, 0, 10, i, 0, 11, i, f_ns, f_ns);
                    p.fill_with_outline(access, bb, false, 12, 10, i, 12, 11, i, f_ns, f_ns);
                    p.add_block(access, nb, i, 13, 0, bb);
                    p.add_block(access, nb, i, 13, 12, bb);
                    p.add_block(access, nb, 0, 13, i, bb);
                    p.add_block(access, nb, 12, 13, i, bb);
                    if i != 11 {
                        p.add_block(access, f_ew, i + 1, 13, 0, bb);
                        p.add_block(access, f_ew, i + 1, 13, 12, bb);
                        p.add_block(access, f_ns, 0, 13, i + 1, bb);
                        p.add_block(access, f_ns, 12, 13, i + 1, bb);
                    }
                    i += 2;
                }
                p.add_block(access, nb_fence(false, true, true, false), 0, 13, 0, bb);
                p.add_block(access, nb_fence(false, true, false, true), 0, 13, 12, bb);
                p.add_block(access, nb_fence(true, false, false, true), 12, 13, 12, bb);
                p.add_block(access, nb_fence(true, false, true, false), 12, 13, 0, bb);
                let mut i = 3;
                while i <= 9 {
                    p.fill_with_outline(access, bb, false, 1, 7, i, 1, 8, i, f_ns_west, f_ns_west);
                    p.fill_with_outline(access, bb, false, 11, 7, i, 11, 8, i, f_ns_east, f_ns_east);
                    i += 2;
                }
                let stair_n = nb_stairs("north");
                let stair_e = nb_stairs("east");
                let stair_w = nb_stairs("west");
                for j in 0..=6 {
                    let k = j + 4;
                    for l in 5..=7 {
                        p.add_block(access, stair_n, l, 5 + j, k, bb);
                    }
                    if (5..=8).contains(&k) {
                        p.fill_with_outline(access, bb, false, 5, 5, k, 7, j + 4, k, nb, nb);
                    } else if (9..=10).contains(&k) {
                        p.fill_with_outline(access, bb, false, 5, 8, k, 7, j + 4, k, nb, nb);
                    }
                    if j >= 1 {
                        p.fill_with_outline(access, bb, false, 5, 6 + j, k, 7, 9 + j, k, air, air);
                    }
                }
                for l in 5..=7 {
                    p.add_block(access, stair_n, l, 12, 11, bb);
                }
                p.fill_with_outline(access, bb, false, 5, 6, 7, 5, 7, 7, f_ns_east, f_ns_east);
                p.fill_with_outline(access, bb, false, 7, 6, 7, 7, 7, 7, f_ns_west, f_ns_west);
                p.fill_with_outline(access, bb, false, 5, 13, 12, 7, 13, 12, air, air);
                p.fill_with_outline(access, bb, false, 2, 5, 2, 3, 5, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 9, 3, 5, 10, nb, nb);
                p.fill_with_outline(access, bb, false, 2, 5, 4, 2, 5, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 9, 5, 2, 10, 5, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 9, 5, 9, 10, 5, 10, nb, nb);
                p.fill_with_outline(access, bb, false, 10, 5, 4, 10, 5, 8, nb, nb);
                p.add_block(access, stair_w, 4, 5, 2, bb);
                p.add_block(access, stair_w, 4, 5, 3, bb);
                p.add_block(access, stair_w, 4, 5, 9, bb);
                p.add_block(access, stair_w, 4, 5, 10, bb);
                p.add_block(access, stair_e, 8, 5, 2, bb);
                p.add_block(access, stair_e, 8, 5, 3, bb);
                p.add_block(access, stair_e, 8, 5, 9, bb);
                p.add_block(access, stair_e, 8, 5, 10, bb);
                let soul_sand = resolve_state("minecraft:soul_sand", &BTreeMap::new());
                let nether_wart = resolve_state("minecraft:nether_wart", &BTreeMap::new());
                p.fill_with_outline(access, bb, false, 3, 4, 4, 4, 4, 8, soul_sand, soul_sand);
                p.fill_with_outline(access, bb, false, 8, 4, 4, 9, 4, 8, soul_sand, soul_sand);
                p.fill_with_outline(access, bb, false, 3, 5, 4, 4, 5, 8, nether_wart, nether_wart);
                p.fill_with_outline(access, bb, false, 8, 5, 4, 9, 5, 8, nether_wart, nether_wart);
                p.fill_with_outline(access, bb, false, 4, 2, 0, 8, 2, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 4, 12, 2, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 0, 0, 8, 1, 3, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 0, 9, 8, 1, 12, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 0, 4, 3, 1, 8, nb, nb);
                p.fill_with_outline(access, bb, false, 9, 0, 4, 12, 1, 8, nb, nb);
                for l in 4..=8 {
                    for m in 0..=2 {
                        p.fill_downwards(access, nb, l, -1, m, bb);
                        p.fill_downwards(access, nb, l, -1, 12 - m, bb);
                    }
                }
                for l in 0..=2 {
                    for m in 4..=8 {
                        p.fill_downwards(access, nb, l, -1, m, bb);
                        p.fill_downwards(access, nb, 12 - l, -1, m, bb);
                    }
                }
            }
            FortressPieceKind::CorridorStairs => {
                let stair = nb_stairs("south");
                let f_ns = nb_fence(false, false, true, true);
                for i in 0..=9 {
                    let j = 1.max(7 - i);
                    let k = (j + 5).min(14 - i).min(13);
                    p.fill_with_outline(access, bb, false, 0, 0, i, 4, j, i, nb, nb);
                    p.fill_with_outline(access, bb, false, 1, j + 1, i, 3, k - 1, i, air, air);
                    if i <= 6 {
                        p.add_block(access, stair, 1, j + 1, i, bb);
                        p.add_block(access, stair, 2, j + 1, i, bb);
                        p.add_block(access, stair, 3, j + 1, i, bb);
                    }
                    p.fill_with_outline(access, bb, false, 0, k, i, 4, k, i, nb, nb);
                    p.fill_with_outline(access, bb, false, 0, j + 1, i, 0, k - 1, i, nb, nb);
                    p.fill_with_outline(access, bb, false, 4, j + 1, i, 4, k - 1, i, nb, nb);
                    if (i & 1) == 0 {
                        p.fill_with_outline(access, bb, false, 0, j + 2, i, 0, j + 3, i, f_ns, f_ns);
                        p.fill_with_outline(access, bb, false, 4, j + 2, i, 4, j + 3, i, f_ns, f_ns);
                    }
                    for m in 0..=4 {
                        p.fill_downwards(access, nb, m, -1, i, bb);
                    }
                }
            }
            FortressPieceKind::SmallCorridor => {
                let f_ns = nb_fence(false, false, true, true);
                p.fill_with_outline(access, bb, false, 0, 0, 0, 4, 1, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 4, 5, 4, air, air);
                p.fill_with_outline(access, bb, false, 0, 2, 0, 0, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 4, 2, 0, 4, 5, 4, nb, nb);
                p.fill_with_outline(access, bb, false, 0, 3, 1, 0, 4, 1, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 0, 3, 3, 0, 4, 3, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 4, 3, 1, 4, 4, 1, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 4, 3, 3, 4, 4, 3, f_ns, f_ns);
                p.fill_with_outline(access, bb, false, 0, 6, 0, 4, 6, 4, nb, nb);
                for i in 0..=4 {
                    for j in 0..=4 {
                        p.fill_downwards(access, nb, i, -1, j, bb);
                    }
                }
            }
        }
    }
}
