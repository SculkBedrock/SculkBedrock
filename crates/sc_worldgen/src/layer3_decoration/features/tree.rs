//! PumpkinMC / 原版对齐的树木、巨型蘑菇、下界巨型菌与紫颂植物特征生成器。

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;
use sc_world::generation::view::GenerationView;

use crate::error::WorldgenError;
use crate::layer3_decoration::placement::view_block;
use crate::random::ChunkRandom;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeSpecies {
    Oak,
    FancyOak,
    Birch,
    TallBirch,
    Spruce,
    MegaSpruce,
    Jungle,
    MegaJungle,
    JungleBush,
    Acacia,
    DarkOak,
    Cherry,
    Mangrove,
    PaleOak,
    Azalea,
    SwampOak,
    HugeRedMushroom,
    HugeBrownMushroom,
    CrimsonFungus,
    WarpedFungus,
    ChorusPlant,
}

#[inline]
fn blk(name: &str) -> BlockRuntimeId {
    BlockRuntimeId(resolve_or_register_default(name))
}

#[inline]
fn is_soil(b: u32) -> bool {
    b == resolve_or_register_default("minecraft:grass_block")
        || b == resolve_or_register_default("minecraft:dirt")
        || b == resolve_or_register_default("minecraft:coarse_dirt")
        || b == resolve_or_register_default("minecraft:podzol")
        || b == resolve_or_register_default("minecraft:dirt_with_roots")
        || b == resolve_or_register_default("minecraft:moss_block")
        || b == resolve_or_register_default("minecraft:mud")
        || b == resolve_or_register_default("minecraft:mycelium")
        || b == resolve_or_register_default("minecraft:clay")
        || b == resolve_or_register_default("minecraft:snow")
        || b == resolve_or_register_default("minecraft:powder_snow")
        || b == resolve_or_register_default("minecraft:crimson_nylium")
        || b == resolve_or_register_default("minecraft:warped_nylium")
        || b == resolve_or_register_default("minecraft:end_stone")
        || b == resolve_or_register_default("minecraft:netherrack")
}

/// 在 `(wx, wy, wz)` 放置树木或大型菌物，自动检验脚下泥土及上方留空。
pub fn place_tree_feature(
    species: TreeSpecies,
    wx: i32,
    mut wy: i32,
    wz: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let snow_layer = resolve_or_register_default("minecraft:snow_layer");
    if view_block(view, wx, wy - 1, wz)? == snow_layer {
        wy -= 1;
    }
    let below = view_block(view, wx, wy - 1, wz)?;
    if !is_soil(below) {
        return Ok(());
    }
    let here = view_block(view, wx, wy, wz)?;
    let allow_water_base = matches!(species, TreeSpecies::SwampOak | TreeSpecies::Mangrove);
    let water = resolve_or_register_default("minecraft:water");
    let flowing_water = resolve_or_register_default("minecraft:flowing_water");
    if here != air && !(allow_water_base && (here == water || here == flowing_water)) {
        return Ok(());
    }

    match species {
        TreeSpecies::Oak | TreeSpecies::SwampOak => {
            let h = 4 + rng.next_i32_bound(3);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:oak_log");
            let leaves = blk("minecraft:oak_leaves");
            place_blob_canopy(wx, wy, wz, h, log, leaves, rng, out);
        }
        TreeSpecies::FancyOak => {
            let h = 6 + rng.next_i32_bound(4);
            if !has_clearance(view, wx, wy, wz, h + 2, air)? {
                return Ok(());
            }
            let log = blk("minecraft:oak_log");
            let leaves = blk("minecraft:oak_leaves");
            place_blob_canopy(wx, wy, wz, h, log, leaves, rng, out);
            for (bx, bz) in [(2, 1), (-2, -1)] {
                let by = wy + h - 3;
                out.push((wx + bx / 2, by, wz + bz / 2, log));
                place_leaf_ball(wx + bx, by + 1, wz + bz, 2, leaves, out);
            }
        }
        TreeSpecies::Birch => {
            let h = 5 + rng.next_i32_bound(3);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            place_blob_canopy(wx, wy, wz, h, blk("minecraft:birch_log"), blk("minecraft:birch_leaves"), rng, out);
        }
        TreeSpecies::TallBirch => {
            let h = 8 + rng.next_i32_bound(4);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            place_blob_canopy(wx, wy, wz, h, blk("minecraft:birch_log"), blk("minecraft:birch_leaves"), rng, out);
        }
        TreeSpecies::Spruce => {
            let h = 6 + rng.next_i32_bound(4);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            place_conical_spruce(
                wx,
                wy,
                wz,
                h,
                blk("minecraft:spruce_log"),
                blk("minecraft:spruce_leaves"),
                out,
            );
        }
        TreeSpecies::MegaSpruce => {
            let h = 13 + rng.next_i32_bound(8);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:spruce_log");
            let leaves = blk("minecraft:spruce_leaves");
            place_2x2_trunk(wx, wy, wz, h, log, out);
            for dy in (h / 3)..=h + 1 {
                let r = if dy >= h { 1 } else { 3 - ((dy * 2) / h).min(2) };
                place_leaf_disk(wx, wy + dy, wz, r, leaves, out);
            }
        }
        TreeSpecies::Jungle => {
            let h = 5 + rng.next_i32_bound(5);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            place_blob_canopy(wx, wy, wz, h, blk("minecraft:jungle_log"), blk("minecraft:jungle_leaves"), rng, out);
        }
        TreeSpecies::MegaJungle => {
            let h = 14 + rng.next_i32_bound(10);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:jungle_log");
            let leaves = blk("minecraft:jungle_leaves");
            place_2x2_trunk(wx, wy, wz, h, log, out);
            place_leaf_disk(wx, wy + h, wz, 3, leaves, out);
            place_leaf_disk(wx, wy + h + 1, wz, 2, leaves, out);
        }
        TreeSpecies::JungleBush => {
            let log = blk("minecraft:jungle_log");
            let leaves = blk("minecraft:jungle_leaves");
            out.push((wx, wy, wz, log));
            place_leaf_disk(wx, wy, wz, 2, leaves, out);
            place_leaf_disk(wx, wy + 1, wz, 1, leaves, out);
        }
        TreeSpecies::Acacia => {
            let h = 5 + rng.next_i32_bound(3);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:acacia_log");
            let leaves = blk("minecraft:acacia_leaves");
            let dx = if rng.next_bool() { 1 } else { -1 };
            let dz = if rng.next_bool() { 1 } else { -1 };
            for dy in 0..h {
                let shift = (dy - 2).max(0) / 2;
                out.push((wx + dx * shift, wy + dy, wz + dz * shift, log));
            }
            let top_x = wx + dx * ((h - 3).max(0) / 2);
            let top_z = wz + dz * ((h - 3).max(0) / 2);
            place_leaf_disk(top_x, wy + h - 1, top_z, 3, leaves, out);
            place_leaf_disk(top_x, wy + h, top_z, 2, leaves, out);
        }
        TreeSpecies::DarkOak => {
            let h = 6 + rng.next_i32_bound(3);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:dark_oak_log");
            let leaves = blk("minecraft:dark_oak_leaves");
            place_2x2_trunk(wx, wy, wz, h, log, out);
            place_leaf_disk(wx, wy + h - 2, wz, 3, leaves, out);
            place_leaf_disk(wx, wy + h - 1, wz, 3, leaves, out);
            place_leaf_disk(wx, wy + h, wz, 2, leaves, out);
        }
        TreeSpecies::Cherry => {
            let h = 6 + rng.next_i32_bound(3);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:cherry_log");
            let leaves = blk("minecraft:cherry_leaves");
            for dy in 0..h {
                out.push((wx, wy + dy, wz, log));
            }
            for (bx, bz) in [(2, 0), (-2, 1), (0, -2)] {
                out.push((wx + bx / 2, wy + h - 2, wz + bz / 2, log));
                place_leaf_ball(wx + bx, wy + h - 1, wz + bz, 2, leaves, out);
            }
        }
        TreeSpecies::Mangrove => {
            let h = 6 + rng.next_i32_bound(4);
            let roots = blk("minecraft:mangrove_roots");
            let log = blk("minecraft:mangrove_log");
            let leaves = blk("minecraft:mangrove_leaves");
            for (rx, rz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                out.push((wx + rx, wy, wz + rz, roots));
                out.push((wx + rx, wy + 1, wz + rz, roots));
            }
            place_blob_canopy(wx, wy + 2, wz, h - 2, log, leaves, rng, out);
        }
        TreeSpecies::PaleOak => {
            let h = 6 + rng.next_i32_bound(3);
            if !has_clearance(view, wx, wy, wz, h + 1, air)? {
                return Ok(());
            }
            let log = blk("minecraft:pale_oak_log");
            let leaves = blk("minecraft:pale_oak_leaves");
            place_2x2_trunk(wx, wy, wz, h, log, out);
            place_leaf_disk(wx, wy + h - 1, wz, 3, leaves, out);
            place_leaf_disk(wx, wy + h, wz, 2, leaves, out);
        }
        TreeSpecies::Azalea => {
            let log = blk("minecraft:oak_log");
            let leaves = blk("minecraft:azalea_leaves");
            place_blob_canopy(wx, wy, wz, 4, log, leaves, rng, out);
        }
        TreeSpecies::HugeRedMushroom => {
            let stem = blk("minecraft:mushroom_stem");
            let cap = blk("minecraft:red_mushroom_block");
            let h = 4 + rng.next_i32_bound(2);
            for dy in 0..h {
                out.push((wx, wy + dy, wz, stem));
            }
            for dx in -2i32..=2 {
                for dz in -2i32..=2 {
                    if dx.abs() == 2 && dz.abs() == 2 {
                        continue;
                    }
                    out.push((wx + dx, wy + h, wz + dz, cap));
                    if dx.abs() == 2 || dz.abs() == 2 {
                        out.push((wx + dx, wy + h - 1, wz + dz, cap));
                    }
                }
            }
        }
        TreeSpecies::HugeBrownMushroom => {
            let stem = blk("minecraft:mushroom_stem");
            let cap = blk("minecraft:brown_mushroom_block");
            let h = 4 + rng.next_i32_bound(3);
            for dy in 0..h {
                out.push((wx, wy + dy, wz, stem));
            }
            place_leaf_disk(wx, wy + h, wz, 3, cap, out);
        }
        TreeSpecies::CrimsonFungus | TreeSpecies::WarpedFungus => {
            let is_crimson = matches!(species, TreeSpecies::CrimsonFungus);
            let stem = blk(if is_crimson {
                "minecraft:crimson_stem"
            } else {
                "minecraft:warped_stem"
            });
            let cap = blk(if is_crimson {
                "minecraft:nether_wart_block"
            } else {
                "minecraft:warped_wart_block"
            });
            let shroom = blk("minecraft:shroomlight");
            let h = 5 + rng.next_i32_bound(5);
            for dy in 0..h {
                out.push((wx, wy + dy, wz, stem));
            }
            place_leaf_disk(wx, wy + h - 2, wz, 2, cap, out);
            place_leaf_disk(wx, wy + h - 1, wz, 2, cap, out);
            place_leaf_disk(wx, wy + h, wz, 1, cap, out);
            out.push((wx + 1, wy + h - 2, wz, shroom));
        }
        TreeSpecies::ChorusPlant => {
            let plant = blk("minecraft:chorus_plant");
            let flower = blk("minecraft:chorus_flower");
            let h = 4 + rng.next_i32_bound(4);
            for dy in 0..h {
                out.push((wx, wy + dy, wz, plant));
            }
            out.push((wx, wy + h, wz, flower));
        }
    }

    Ok(())
}

fn has_clearance(
    view: &GenerationView,
    wx: i32,
    wy: i32,
    wz: i32,
    height: i32,
    air: u32,
) -> Result<bool, WorldgenError> {
    let water = resolve_or_register_default("minecraft:water");
    let flowing_water = resolve_or_register_default("minecraft:flowing_water");
    for dy in 1..=height {
        let b = view_block(view, wx, wy + dy, wz)?;
        if b != air && !(dy <= 2 && (b == water || b == flowing_water)) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn place_blob_canopy(
    wx: i32,
    wy: i32,
    wz: i32,
    h: i32,
    log: BlockRuntimeId,
    leaves: BlockRuntimeId,
    rng: &mut ChunkRandom,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) {
    for dy in (h - 3)..=h {
        let r: i32 = if dy < h - 1 { 2 } else { 1 };
        for dx in -r..=r {
            for dz in -r..=r {
                if dx.abs() == r && dz.abs() == r && (dy == h || rng.next_bool()) {
                    continue;
                }
                if dx != 0 || dz != 0 || dy == h {
                    out.push((wx + dx, wy + dy, wz + dz, leaves));
                }
            }
        }
    }
    for dy in 0..h {
        out.push((wx, wy + dy, wz, log));
    }
}

fn place_conical_spruce(
    wx: i32,
    wy: i32,
    wz: i32,
    h: i32,
    log: BlockRuntimeId,
    leaves: BlockRuntimeId,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) {
    let mut radius = 0;
    for dy in (2..=h + 1).rev() {
        place_leaf_disk(wx, wy + dy, wz, radius, leaves, out);
        radius = if radius >= 2 { 1 } else { radius + 1 };
    }
    for dy in 0..h {
        out.push((wx, wy + dy, wz, log));
    }
}

fn place_2x2_trunk(
    wx: i32,
    wy: i32,
    wz: i32,
    h: i32,
    log: BlockRuntimeId,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) {
    for dy in 0..h {
        for dx in 0..=1 {
            for dz in 0..=1 {
                out.push((wx + dx, wy + dy, wz + dz, log));
            }
        }
    }
}

fn place_leaf_disk(
    wx: i32,
    wy: i32,
    wz: i32,
    radius: i32,
    leaves: BlockRuntimeId,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) {
    for dx in -radius..=radius {
        for dz in -radius..=radius {
            if radius > 1 && dx.abs() == radius && dz.abs() == radius {
                continue;
            }
            out.push((wx + dx, wy, wz + dz, leaves));
        }
    }
}

fn place_leaf_ball(
    wx: i32,
    wy: i32,
    wz: i32,
    r: i32,
    leaves: BlockRuntimeId,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) {
    for dy in -1..=1 {
        place_leaf_disk(wx, wy + dy, wz, if dy == 0 { r } else { r - 1 }, leaves, out);
    }
}
