//! 扩展原版 configured feature 算法族（PumpkinMC 洁净室 1:1 移植）：
//! - `geode`（紫水晶晶洞）
//! - `huge_fungus`（下界绯红/诡异巨型菌）
//! - `overlay` / `single_block_pillar` / `projected_random_patchy_square`（玄武岩柱 / 垂泪藤 / 缠怨藤）
//! - `stepped_column_cluster`（玄武岩三角洲阶梯柱群）
//! - `blue_ice` / `spike`（冰刺）/ `iceberg`（冰山）
//! - `fossil`（化石骨架 + 煤/钻石矿覆盖）
//! - `root_system`（杜鹃根系）
//! - `end_spike` / `end_gateway` / `end_platform` / `end_podium`（末地特征）
//! - `bonus_chest` / `void_start_platform` / `sculk_patch` / `speleothem_cluster` / `large_dripstone`

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::ir::{
    BlockPredicate, BlockTags, EndSpikeSpec, FossilConfig, GeodeConfig, HugeFungusConfig,
    IntProvider, PlacedFeature, ProjectedRandomPatchySquareConfig, RootSystemConfig,
    SingleBlockPillarConfig, StateProvider, SteppedColumnClusterConfig, block_name,
    java_canonical_name, next_between, resolve_state,
};
use crate::layer3_decoration::vanilla::{RunCtx, placement};
use crate::random::{ChunkRandom, RngSource};

fn name_at(access: &FeatureAccess<'_>, p: (i32, i32, i32)) -> String {
    block_name(access.get(p.0, p.1, p.2))
        .map(|e| e.name.clone())
        .unwrap_or_default()
}

fn canonical(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}

fn matches_tag_or_block(spec: &str, name: &str, tags: &BlockTags) -> bool {
    if spec.is_empty() {
        return false;
    }
    if let Some(tag) = spec.strip_prefix('#') {
        tags.contains(tag, name)
    } else {
        let c = canonical(spec);
        name == c || java_canonical_name(name) == c
    }
}

// ---------------------------------------------------------------------------
// 紫水晶晶洞（PumpkinMC `GeodeFeature` 1:1 移植）
// ---------------------------------------------------------------------------

pub fn geode(
    cfg: &GeodeConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let dist_points_prov = cfg
        .distribution_points
        .clone()
        .unwrap_or(IntProvider::Uniform { min: 3, max: 4 });
    let outer_wall_prov = cfg
        .outer_wall_distance
        .clone()
        .unwrap_or(IntProvider::Uniform { min: 4, max: 5 });
    let point_offset_prov = cfg
        .point_offset
        .clone()
        .unwrap_or(IntProvider::Uniform { min: 1, max: 2 });

    let num_points = dist_points_prov.get(rng);
    let noise = rng.create_normal_noise(-4, &[1.0]);

    let crack_size_adj = num_points as f64 / outer_wall_prov.get_max().max(1) as f64;
    let inner_air = 1.0 / cfg.filling_layer.max(0.01).sqrt();
    let innermost_block_layer = 1.0 / (cfg.inner_layer_r + crack_size_adj).max(0.01).sqrt();
    let inner_crust = 1.0 / (cfg.middle_layer_r + crack_size_adj).max(0.01).sqrt();
    let outer_crust = 1.0 / (cfg.outer_layer_r + crack_size_adj).max(0.01).sqrt();
    let crack_size = 1.0
        / (cfg.base_crack_size as f64
            + rng.next_f64() / 2.0
            + if num_points > 3 { crack_size_adj } else { 0.0 })
        .max(0.01)
        .sqrt();
    let should_generate_crack = rng.next_f32() < cfg.generate_crack_chance;
    let mut num_invalid = 0;

    let mut points: Vec<((i32, i32, i32), i32)> = Vec::with_capacity(num_points.max(0) as usize);
    for _ in 0..num_points {
        let x = outer_wall_prov.get(rng);
        let y = outer_wall_prov.get(rng);
        let z = outer_wall_prov.get(rng);
        let p = (pos.0 + x, pos.1 + y, pos.2 + z);
        let n = name_at(access, p);
        if matches!(n.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
            || matches_tag_or_block(&cfg.invalid_blocks, &n, tags)
        {
            num_invalid += 1;
            if num_invalid > cfg.invalid_blocks_threshold {
                return false;
            }
        }
        let off = point_offset_prov.get(rng);
        points.push((p, off));
    }

    let mut crack_points: Vec<(i32, i32, i32)> = Vec::new();
    if should_generate_crack {
        let offset_index = rng.next_i32_bound(4);
        let co = num_points * 2 + 1;
        match offset_index {
            0 => {
                crack_points.push((pos.0 + co, pos.1 + 7, pos.2));
                crack_points.push((pos.0 + co, pos.1 + 5, pos.2));
                crack_points.push((pos.0 + co, pos.1 + 1, pos.2));
            }
            1 => {
                crack_points.push((pos.0, pos.1 + 7, pos.2 + co));
                crack_points.push((pos.0, pos.1 + 5, pos.2 + co));
                crack_points.push((pos.0, pos.1 + 1, pos.2 + co));
            }
            2 => {
                crack_points.push((pos.0 + co, pos.1 + 7, pos.2 + co));
                crack_points.push((pos.0 + co, pos.1 + 5, pos.2 + co));
                crack_points.push((pos.0 + co, pos.1 + 1, pos.2 + co));
            }
            _ => {
                crack_points.push((pos.0, pos.1 + 7, pos.2));
                crack_points.push((pos.0, pos.1 + 5, pos.2));
                crack_points.push((pos.0, pos.1 + 1, pos.2));
            }
        }
    }

    let can_replace = |access: &FeatureAccess<'_>, p: (i32, i32, i32)| -> bool {
        let n = name_at(access, p);
        matches!(n.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
            || !matches_tag_or_block(&cfg.cannot_replace, &n, tags)
    };
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    let mut potential_crystals: Vec<(i32, i32, i32)> = Vec::new();

    for x in (pos.0 + cfg.min_gen_offset)..=(pos.0 + cfg.max_gen_offset) {
        for y in (pos.1 + cfg.min_gen_offset)..=(pos.1 + cfg.max_gen_offset) {
            for z in (pos.2 + cfg.min_gen_offset)..=(pos.2 + cfg.max_gen_offset) {
                let p = (x, y, z);
                let noise_off = f64::from(noise.sample_f32(x as f64, y as f64, z as f64))
                    * cfg.noise_multiplier;
                let mut dist_shell = 0.0;
                let mut dist_crack = 0.0;
                for &(pt, off) in &points {
                    let dx = (x - pt.0) as f64;
                    let dy = (y - pt.1) as f64;
                    let dz = (z - pt.2) as f64;
                    dist_shell += 1.0 / (dx * dx + dy * dy + dz * dz + off as f64).sqrt() + noise_off;
                }
                for &pt in &crack_points {
                    let dx = (x - pt.0) as f64;
                    let dy = (y - pt.1) as f64;
                    let dz = (z - pt.2) as f64;
                    dist_crack +=
                        1.0 / (dx * dx + dy * dy + dz * dz + cfg.crack_point_offset as f64).sqrt()
                            + noise_off;
                }
                if !matches!(
                    dist_shell.partial_cmp(&outer_crust),
                    Some(Ordering::Greater | Ordering::Equal)
                ) {
                    continue;
                }
                if should_generate_crack && dist_crack >= crack_size && dist_shell < inner_air {
                    if can_replace(access, p) {
                        access.set(x, y, z, air);
                    }
                } else if dist_shell >= inner_air {
                    let state = cfg
                        .filling
                        .as_ref()
                        .map(|sp| sp.get(rng, access, p, tags))
                        .unwrap_or(air);
                    if can_replace(access, p) {
                        access.set(x, y, z, state);
                    }
                } else if dist_shell >= innermost_block_layer {
                    let use_alt = rng.next_f32() < cfg.use_alternate_layer0_chance;
                    let prov = if use_alt {
                        cfg.alternate_inner_layer.as_ref()
                    } else {
                        cfg.inner_layer.as_ref()
                    };
                    if let Some(sp) = prov {
                        let state = sp.get(rng, access, p, tags);
                        if can_replace(access, p) {
                            access.set(x, y, z, state);
                        }
                    }
                    if (!cfg.placements_require_layer0_alternate || use_alt)
                        && rng.next_f32() < cfg.use_potential_placements_chance as f32
                    {
                        potential_crystals.push(p);
                    }
                } else if dist_shell >= inner_crust {
                    if let Some(sp) = cfg.middle_layer.as_ref() {
                        let state = sp.get(rng, access, p, tags);
                        if can_replace(access, p) {
                            access.set(x, y, z, state);
                        }
                    }
                } else if dist_shell >= outer_crust {
                    if let Some(sp) = cfg.outer_layer.as_ref() {
                        let state = sp.get(rng, access, p, tags);
                        if can_replace(access, p) {
                            access.set(x, y, z, state);
                        }
                    }
                }
            }
        }
    }

    if !cfg.inner_placements.is_empty() {
        const DIRS: [([i32; 3], &str); 6] = [
            ([0, -1, 0], "down"),
            ([0, 1, 0], "up"),
            ([0, 0, -1], "north"),
            ([0, 0, 1], "south"),
            ([-1, 0, 0], "west"),
            ([1, 0, 0], "east"),
        ];
        for cp in potential_crystals {
            let idx = rng.next_i32_bound(cfg.inner_placements.len() as i32) as usize;
            let block_id = &cfg.inner_placements[idx];
            for (d, face_name) in DIRS {
                let target = (cp.0 + d[0], cp.1 + d[1], cp.2 + d[2]);
                let tn = name_at(access, target);
                let is_air = matches!(
                    tn.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                );
                let is_water = tn == "minecraft:water";
                if is_air || is_water {
                    if can_replace(access, target) {
                        let mut props = BTreeMap::new();
                        props.insert("minecraft:block_face".to_string(), face_name.to_string());
                        let state = resolve_state(block_id, &props);
                        access.set(target.0, target.1, target.2, state);
                    }
                    break;
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// 下界巨型菌（PumpkinMC `HugeFungusFeature` 1:1 移植）
// ---------------------------------------------------------------------------

pub fn huge_fungus(
    cfg: &HugeFungusConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let below_name = name_at(access, (pos.0, pos.1 - 1, pos.2));
    let expected = canonical(&cfg.valid_base_block);
    if below_name != expected && java_canonical_name(&below_name) != expected {
        return false;
    }

    let mut total_height = next_between(rng, 4, 13);
    if rng.next_i32_bound(12) == 0 {
        total_height *= 2;
    }
    if !cfg.planted && pos.1 + total_height + 1 >= access.max_y() {
        return false;
    }

    let is_huge = !cfg.planted && rng.next_f32() < 0.06;
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    access.set(pos.0, pos.1, pos.2, air);

    let stem = cfg.stem_state.get(rng, access, pos, tags);
    let hat = cfg.hat_state.get(rng, access, pos, tags);
    let decor = cfg.decor_state.get(rng, access, pos, tags);
    let hat_name = block_name(hat).map(|e| e.name.clone()).unwrap_or_default();
    let place_vines = hat_name == "minecraft:nether_wart_block";

    let is_replaceable = |access: &FeatureAccess<'_>, p: (i32, i32, i32), check_plants: bool| {
        let n = name_at(access, p);
        if matches!(n.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air") {
            true
        } else if check_plants {
            cfg.replaceable_blocks.test(access, p, tags)
        } else {
            false
        }
    };

    // Stem
    let stem_radius = i32::from(is_huge);
    for dx in -stem_radius..=stem_radius {
        for dz in -stem_radius..=stem_radius {
            let corner = is_huge && dx.abs() == stem_radius && dz.abs() == stem_radius;
            for dy in 0..total_height {
                let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                if is_replaceable(access, p, true) {
                    if cfg.planted || !corner || rng.next_f32() < 0.1 {
                        access.set(p.0, p.1, p.2, stem);
                    }
                }
            }
        }
    }

    // Hat
    let hat_height = (rng.next_i32_bound(1 + total_height / 3) + 5).min(total_height);
    let hat_start_y = total_height - hat_height;
    let weeping_plant = resolve_state("minecraft:weeping_vines_plant", &BTreeMap::new());

    let try_vines = |access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, bp: (i32, i32, i32)| {
        let mut cur = (bp.0, bp.1 - 1, bp.2);
        if access.is_air(cur.0, cur.1, cur.2) {
            let mut h = next_between(rng, 1, 5);
            if rng.next_i32_bound(7) == 0 {
                h *= 2;
            }
            for i in 0..=h {
                if access.is_air(cur.0, cur.1, cur.2) {
                    if i == h || !access.is_air(cur.0, cur.1 - 1, cur.2) {
                        let age = next_between(rng, 23, 25).to_string();
                        let tip = resolve_state(
                            "minecraft:weeping_vines",
                            &BTreeMap::from([("age".to_string(), age)]),
                        );
                        access.set(cur.0, cur.1, cur.2, tip);
                        break;
                    }
                    access.set(cur.0, cur.1, cur.2, weeping_plant);
                }
                cur.1 -= 1;
            }
        }
    };

    for dy in hat_start_y..=total_height {
        let rnd = rng.next_i32_bound(3);
        let mut radius = if hat_height > 8 && dy < hat_start_y + 4 {
            3
        } else if dy < total_height - rnd {
            2
        } else {
            1
        };
        if is_huge {
            radius += 1;
        }
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let edge_x = dx == -radius || dx == radius;
                let edge_z = dz == -radius || dz == radius;
                let inside = !edge_x && !edge_z && dy != total_height;
                let corner = edge_x && edge_z;
                let is_bottom = dy < hat_start_y + 3;
                let bp = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                if !is_replaceable(access, bp, false) {
                    continue;
                }
                if is_bottom {
                    if !inside {
                        let bn = name_at(access, (bp.0, bp.1 - 1, bp.2));
                        if bn == hat_name {
                            access.set(bp.0, bp.1, bp.2, hat);
                        } else if rng.next_f32() < 0.15 {
                            access.set(bp.0, bp.1, bp.2, hat);
                            if place_vines && rng.next_i32_bound(11) == 0 {
                                try_vines(access, rng, bp);
                            }
                        }
                    }
                } else {
                    let (dp, hp, vp) = if inside {
                        (0.1, 0.2, if place_vines { 0.1 } else { 0.0 })
                    } else if corner {
                        (0.01, 0.7, if place_vines { 0.083 } else { 0.0 })
                    } else {
                        (5.0e-4, 0.98, if place_vines { 0.07 } else { 0.0 })
                    };
                    if rng.next_f32() < dp {
                        access.set(bp.0, bp.1, bp.2, decor);
                    } else if rng.next_f32() < hp {
                        access.set(bp.0, bp.1, bp.2, hat);
                        if rng.next_f32() < vp {
                            try_vines(access, rng, bp);
                        }
                    }
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Overlay / SingleBlockPillar / ProjectedRandomPatchySquare / SteppedColumnCluster
// ---------------------------------------------------------------------------

pub fn overlay(
    children: &[PlacedFeature],
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    pos: (i32, i32, i32),
) -> bool {
    let mut any = false;
    for child in children {
        let name = child.name.as_deref().unwrap_or(feature_name);
        any |= placement::run_placed(child, access, rng, ctx, name, pos);
    }
    any
}

pub fn single_block_pillar(
    cfg: &SingleBlockPillarConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    pos: (i32, i32, i32),
) -> bool {
    let mut cur = pos;
    while cfg.can_replace.test(access, cur, ctx.tags)
        && rng.next_f32() < cfg.chance_to_continue
        && !access.out_of_height(cur.1)
    {
        let state = cfg.block.get(rng, access, cur, ctx.tags);
        access.set(cur.0, cur.1, cur.2, state);
        cur = (
            cur.0 + cfg.direction[0],
            cur.1 + cfg.direction[1],
            cur.2 + cfg.direction[2],
        );
    }
    cur = (
        cur.0 - cfg.direction[0],
        cur.1 - cfg.direction[1],
        cur.2 - cfg.direction[2],
    );
    if let Some(cap) = &cfg.cap_feature {
        let name = cap.name.as_deref().unwrap_or(feature_name);
        placement::run_placed(cap, access, rng, ctx, name, cur);
    }
    true
}

pub fn projected_random_patchy_square(
    cfg: &ProjectedRandomPatchySquareConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let size = cfg.size.get(rng);
    let bound = (size * size + 1).max(1);
    for dx in -size..=size {
        for dz in -size..=size {
            let prob = dx.abs() * dz.abs();
            if rng.next_i32_bound(bound) < bound - prob {
                let mut base = (pos.0 + dx, pos.1, pos.2 + dz);
                let mut drop = cfg.max_projection_height;
                while cfg
                    .project_through
                    .test(access, (base.0, base.1 - 1, base.2), tags)
                {
                    base.1 -= 1;
                    drop -= 1;
                    if drop <= 0 {
                        break;
                    }
                }
                if let Some(state) = cfg.block.get_optional(rng, access, base, tags) {
                    access.set(base.0, base.1, base.2, state);
                }
            }
        }
    }
    true
}

pub fn stepped_column_cluster(
    cfg: &SteppedColumnClusterConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    origin: (i32, i32, i32),
) -> bool {
    let can_place_at = |access: &FeatureAccess<'_>, p: (i32, i32, i32)| -> bool {
        if !cfg.can_replace.test(access, p, tags) {
            return false;
        }
        let bn = name_at(access, (p.0, p.1 - 1, p.2));
        !matches!(bn.as_str(), "" | "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
            && !matches_tag_or_block(&cfg.cannot_place_on, &bn, tags)
    };
    if !can_place_at(access, origin) {
        return false;
    }
    let col_h = cfg.height.get(rng);
    let cluster_reach = col_h.min(cfg.cluster_reach.get(rng)).max(0);
    let count = cfg.column_count.get(rng);
    let width = 2 * cluster_reach + 1;
    let mut placed = false;

    for _ in 0..count {
        let rx = rng.next_i32_bound(width);
        let _ry = rng.next_i32_bound(1);
        let rz = rng.next_i32_bound(width);
        let p = (
            origin.0 - cluster_reach + rx,
            origin.1,
            origin.2 - cluster_reach + rz,
        );
        let blocks_y = col_h - (p.0 - origin.0).abs() - (p.2 - origin.2).abs();
        if blocks_y >= 0 {
            let reach = cfg.column_reach.get(rng);
            for z in (p.2 - reach)..=(p.2 + reach) {
                for x in (p.0 - reach)..=(p.0 + reach) {
                    let cur = (x, p.1, z);
                    let limit = (x - p.0).abs() + (z - p.2).abs();
                    let col_pos = if cfg.can_replace.test(access, cur, tags) {
                        let mut c = cur;
                        let mut rem = limit;
                        let mut found = None;
                        while c.1 > access.min_y() + 1 && rem > 0 {
                            rem -= 1;
                            if can_place_at(access, c) {
                                found = Some(c);
                                break;
                            }
                            c.1 -= 1;
                        }
                        found
                    } else {
                        let mut c = cur;
                        let mut rem = limit;
                        let mut found = None;
                        while c.1 <= access.max_y() && rem > 0 {
                            rem -= 1;
                            let bn = name_at(access, c);
                            if matches_tag_or_block(&cfg.cannot_place_on, &bn, tags) {
                                break;
                            }
                            if access.is_air(c.0, c.1, c.2) {
                                found = Some(c);
                                break;
                            }
                            c.1 += 1;
                        }
                        found
                    };
                    if let Some(mut cursor) = col_pos {
                        let mut by = blocks_y - limit / 2;
                        while by >= 0 {
                            if cfg.can_replace.test(access, cursor, tags) {
                                let state = cfg.block.get(rng, access, cursor, tags);
                                access.set(cursor.0, cursor.1, cursor.2, state);
                                cursor.1 += 1;
                                placed = true;
                            } else if cfg.continue_through.test(access, cursor, tags) {
                                cursor.1 += 1;
                            } else {
                                break;
                            }
                            by -= 1;
                        }
                    }
                }
            }
        }
    }
    placed
}

// ---------------------------------------------------------------------------
// 蓝冰 / 冰刺 / 冰山（PumpkinMC 1:1 移植）
// ---------------------------------------------------------------------------

pub fn blue_ice(access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, pos: (i32, i32, i32)) -> bool {
    const SEA_LEVEL: i32 = 63;
    if pos.1 > SEA_LEVEL - 1 {
        return false;
    }
    let here = name_at(access, pos);
    let below = name_at(access, (pos.0, pos.1 - 1, pos.2));
    if here != "minecraft:water" && below != "minecraft:water" {
        return false;
    }
    let mut found_packed = false;
    for (dx, dy, dz) in [(0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)] {
        if name_at(access, (pos.0 + dx, pos.1 + dy, pos.2 + dz)) == "minecraft:packed_ice" {
            found_packed = true;
            break;
        }
    }
    if !found_packed {
        return false;
    }
    let blue = resolve_state("minecraft:blue_ice", &BTreeMap::new());
    access.set(pos.0, pos.1, pos.2, blue);
    for _ in 0..200 {
        let y_off = rng.next_i32_bound(5) - rng.next_i32_bound(6);
        let mut xz_diff = 3;
        if y_off < 2 {
            xz_diff += y_off / 2;
        }
        if xz_diff >= 1 {
            let p = (
                pos.0 + rng.next_i32_bound(xz_diff) - rng.next_i32_bound(xz_diff),
                pos.1 + y_off,
                pos.2 + rng.next_i32_bound(xz_diff) - rng.next_i32_bound(xz_diff),
            );
            if access.out_of_height(p.1) {
                continue;
            }
            let pn = name_at(access, p);
            if matches!(
                pn.as_str(),
                "minecraft:air"
                    | "minecraft:cave_air"
                    | "minecraft:water"
                    | "minecraft:packed_ice"
                    | "minecraft:ice"
            ) {
                for (dx, dy, dz) in [
                    (0, -1, 0),
                    (0, 1, 0),
                    (0, 0, -1),
                    (0, 0, 1),
                    (-1, 0, 0),
                    (1, 0, 0),
                ] {
                    if name_at(access, (p.0 + dx, p.1 + dy, p.2 + dz)) == "minecraft:blue_ice" {
                        access.set(p.0, p.1, p.2, blue);
                        break;
                    }
                }
            }
        }
    }
    true
}

pub fn spike(
    state_provider: &StateProvider,
    can_place_on: &BlockPredicate,
    can_replace: &BlockPredicate,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let mut origin = pos;
    while access.is_air(origin.0, origin.1, origin.2) && origin.1 > access.min_y() + 2 {
        origin.1 -= 1;
    }
    if !can_place_on.test(access, origin, tags) {
        return false;
    }
    origin.1 += rng.next_i32_bound(4);
    let height = rng.next_i32_bound(4) + 7;
    let width = height / 4 + rng.next_i32_bound(2);
    if width > 1 && rng.next_i32_bound(60) == 0 {
        origin.1 += 10 + rng.next_i32_bound(30);
    }
    let block = state_provider.get(rng, access, origin, tags);
    let replaceable = |access: &FeatureAccess<'_>, p: (i32, i32, i32)| -> bool {
        let n = name_at(access, p);
        matches!(n.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:snow_block" | "minecraft:ice")
            || tags.contains("minecraft:dirt", &n)
            || can_replace.test(access, p, tags)
    };
    for y_off in 0..height {
        let scale = (1.0f32 - y_off as f32 / height as f32) * width as f32;
        let nw = scale.ceil() as i32;
        for xo in -nw..=nw {
            let dx = xo.abs() as f32 - 0.25;
            for zo in -nw..=nw {
                let dz = zo.abs() as f32 - 0.25;
                let in_sphere = (xo == 0 && zo == 0) || (dx * dx + dz * dz <= scale * scale);
                let edge_ok = (xo != -nw && xo != nw && zo != -nw && zo != nw)
                    || rng.next_f32() <= 0.75;
                if in_sphere && edge_ok {
                    let p = (origin.0 + xo, origin.1 + y_off, origin.2 + zo);
                    if replaceable(access, p) {
                        access.set(p.0, p.1, p.2, block);
                    }
                    if y_off != 0 && nw > 1 {
                        let q = (origin.0 + xo, origin.1 - y_off, origin.2 + zo);
                        if replaceable(access, q) {
                            access.set(q.0, q.1, q.2, block);
                        }
                    }
                }
            }
        }
    }
    let pw = (width - 1).clamp(0, 1);
    for xo in -pw..=pw {
        for zo in -pw..=pw {
            let mut cur = (origin.0 + xo, origin.1 - 1, origin.2 + zo);
            let mut run = if xo.abs() == 1 && zo.abs() == 1 {
                rng.next_i32_bound(5)
            } else {
                50
            };
            while cur.1 > 50 {
                let n = name_at(access, cur);
                if !replaceable(access, cur) && n != "minecraft:packed_ice" {
                    break;
                }
                access.set(cur.0, cur.1, cur.2, block);
                cur.1 -= 1;
                run -= 1;
                if run <= 0 {
                    cur.1 -= rng.next_i32_bound(5) + 1;
                    run = rng.next_i32_bound(5);
                }
            }
        }
    }
    true
}

pub fn iceberg(
    state_provider: &StateProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let origin = (pos.0, 63, pos.2);
    let main_block = state_provider.get(rng, access, origin, tags);
    let snow_block = resolve_state("minecraft:snow_block", &BTreeMap::new());
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    let water = resolve_state("minecraft:water", &BTreeMap::new());

    let snow_on_top = rng.next_f64() > 0.7;
    let shape_angle = rng.next_f64() * 2.0 * std::f64::consts::PI;
    let shape_a = 11 - rng.next_i32_bound(5);
    let shape_c = 3 + rng.next_i32_bound(3);
    let is_ellipse = rng.next_f64() > 0.7;

    let mut over_h = if is_ellipse {
        rng.next_i32_bound(6) + 6
    } else {
        rng.next_i32_bound(15) + 3
    };
    if !is_ellipse && rng.next_f64() > 0.9 {
        over_h += rng.next_i32_bound(19) + 7;
    }
    let under_h = (over_h + rng.next_i32_bound(11)).min(18);
    let width = (over_h + rng.next_i32_bound(7) - rng.next_i32_bound(5)).min(11);
    let a = if is_ellipse { shape_a } else { 11 };

    let signed_ellipse = |xo: i32, zo: i32, ox: i32, oz: i32, sa: i32, sc: i32, ang: f64| -> f64 {
        let dx = (xo - ox) as f64;
        let dz = (zo - oz) as f64;
        let c = ang.cos();
        let s = ang.sin();
        ((dx * c - dz * s) / sa.max(1) as f64).powi(2)
            + ((dx * s + dz * c) / sc.max(1) as f64).powi(2)
            - 1.0
    };
    let ellipse_c = |y_off: i32, h: i32, sc: i32| -> i32 {
        if y_off > 0 && h - y_off <= 3 {
            sc - (4 - (h - y_off))
        } else {
            sc
        }
    };
    let radius_round = |rng: &mut ChunkRandom, y_off: i32, h: i32, w: i32| -> i32 {
        let k = 3.5f32 - rng.next_f32();
        let y2 = (y_off as f64).powi(2) as f32;
        let scale = if h > 15 + rng.next_i32_bound(5) {
            let ty = if y_off < 3 + rng.next_i32_bound(6) {
                y_off / 2
            } else {
                y_off
            };
            (1.0 - ty as f32 / (h as f32 * k * 0.4)) * w as f32
        } else {
            (1.0 - y2 / (h as f32 * k)) * w as f32
        };
        (scale / 2.0).ceil() as i32
    };
    let radius_ellipse = |y_off: i32, h: i32, w: i32| -> i32 {
        let y2 = (y_off as f64).powi(2) as f32;
        let scale = (1.0 - y2 / h.max(1) as f32) * w as f32;
        (scale / 2.0).ceil() as i32
    };
    let radius_steep = |rng: &mut ChunkRandom, y_off: i32, h: i32, w: i32| -> i32 {
        let k = 1.0 + rng.next_f32() / 2.0;
        let scale = (1.0 - y_off as f32 / (h.max(1) as f32 * k)) * w as f32;
        (scale / 2.0).ceil() as i32
    };
    let is_iceberg_name = |n: &str| {
        matches!(n, "minecraft:packed_ice" | "minecraft:snow_block" | "minecraft:blue_ice")
    };

    let place_block = |access: &mut FeatureAccess<'_>,
                           rng: &mut ChunkRandom,
                           h: i32,
                           xo: i32,
                           y_off: i32,
                           zo: i32,
                           r: i32,
                           sa: i32| {
        let sd = if is_ellipse {
            signed_ellipse(xo, zo, 0, 0, sa, ellipse_c(y_off, h, shape_c), shape_angle)
        } else {
            let off = 10.0f32 * rng.next_f32().clamp(0.2, 0.8) / r.max(1) as f32;
            off as f64 + (xo as f64).powi(2) + (zo as f64).powi(2) - (r as f64).powi(2)
        };
        if sd < 0.0 {
            let cmp = if is_ellipse {
                -0.5
            } else {
                -6.0 - rng.next_i32_bound(3) as f64
            };
            if sd > cmp && rng.next_f64() > 0.9 {
                return;
            }
            let p = (origin.0 + xo, origin.1 + y_off, origin.2 + zo);
            let n = name_at(access, p);
            if matches!(
                n.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:snow_block" | "minecraft:ice" | "minecraft:water"
            ) {
                let rand_ok = !is_ellipse || rng.next_f64() > 0.05;
                let div = if is_ellipse { 3 } else { 2 };
                let thresh =
                    rng.next_i32_bound((h / div).max(1)) as f64 + h as f64 * 0.6;
                if snow_on_top && n != "minecraft:water" && (h - y_off) as f64 <= thresh && rand_ok {
                    access.set(p.0, p.1, p.2, snow_block);
                } else {
                    access.set(p.0, p.1, p.2, main_block);
                }
            }
        }
    };

    // Above-water pass
    for xo in -a..a {
        for zo in -a..a {
            for y_off in 0..over_h {
                let r = if is_ellipse {
                    radius_ellipse(y_off, over_h, width)
                } else {
                    radius_round(rng, y_off, over_h, width)
                };
                if is_ellipse || xo < r {
                    place_block(access, rng, over_h, xo, y_off, zo, r, a);
                }
            }
        }
    }

    // Smooth
    let sa = if is_ellipse { shape_a } else { width / 2 };
    for x in -sa..=sa {
        for z in -sa..=sa {
            for y_off in 0..=over_h {
                let p = (origin.0 + x, origin.1 + y_off, origin.2 + z);
                let n = name_at(access, p);
                if is_iceberg_name(&n) || n == "minecraft:snow_layer" {
                    if access.is_air(p.0, p.1 - 1, p.2) {
                        access.set(p.0, p.1, p.2, air);
                        access.set(p.0, p.1 + 1, p.2, air);
                    } else if is_iceberg_name(&n) {
                        let non_ice = [(-1, 0), (1, 0), (0, -1), (0, 1)]
                            .iter()
                            .filter(|(dx, dz)| !is_iceberg_name(&name_at(access, (p.0 + dx, p.1, p.2 + dz))))
                            .count();
                        if non_ice >= 3 {
                            access.set(p.0, p.1, p.2, air);
                        }
                    }
                }
            }
        }
    }

    // Below-water pass
    for xo in -a..a {
        for zo in -a..a {
            for y_neg in 1..under_h {
                let y_off = -y_neg;
                let new_a = if is_ellipse {
                    let y2 = (y_off as f64).powi(2) as f32;
                    (a as f32 * (1.0 - y2 / (under_h.max(1) as f32 * 8.0))).ceil() as i32
                } else {
                    a
                };
                let r = radius_steep(rng, -y_off, under_h, width);
                if xo < r {
                    place_block(access, rng, under_h, xo, y_off, zo, r, new_a);
                }
            }
        }
    }

    // Cutout
    let do_cut = if is_ellipse {
        rng.next_f64() > 0.1
    } else {
        rng.next_f64() > 0.7
    };
    if do_cut {
        let sx = if rng.next_bool() { -1 } else { 1 };
        let sz = if rng.next_bool() { -1 } else { 1 };
        let mut x_off = if rng.next_bool() {
            width / 2 + 1 - rng.next_i32_bound((width - width / 2 - 1).max(1))
        } else {
            rng.next_i32_bound((width / 2 - 2).max(1))
        };
        let mut z_off = if rng.next_bool() {
            width / 2 + 1 - rng.next_i32_bound((width - width / 2 - 1).max(1))
        } else {
            rng.next_i32_bound((width / 2 - 2).max(1))
        };
        if is_ellipse {
            let v = rng.next_i32_bound((shape_a - 5).max(1));
            x_off = v;
            z_off = v;
        }
        let lo = (sx * x_off, 0, sz * z_off);
        let ang = if is_ellipse {
            shape_angle + std::f64::consts::FRAC_PI_2
        } else {
            rng.next_f64() * 2.0 * std::f64::consts::PI
        };
        let carve = |access: &mut FeatureAccess<'_>, r: i32, y_off: i32, underwater: bool| {
            let ca = r + 1 + shape_a / 3;
            let cc = (r - 3).min(3) + shape_c / 2 - 1;
            for xo in -ca..ca {
                for zo in -ca..ca {
                    if signed_ellipse(xo, zo, lo.0, lo.2, ca, cc, ang) < 0.0 {
                        let p = (origin.0 + xo, origin.1 + y_off, origin.2 + zo);
                        let n = name_at(access, p);
                        if is_iceberg_name(&n) {
                            if underwater {
                                access.set(p.0, p.1, p.2, water);
                            } else {
                                access.set(p.0, p.1, p.2, air);
                                if name_at(access, (p.0, p.1 + 1, p.2)) == "minecraft:snow_layer" {
                                    access.set(p.0, p.1 + 1, p.2, air);
                                }
                            }
                        }
                    }
                }
            }
        };
        for y_off in 0..(over_h - 3) {
            let r = radius_round(rng, y_off, over_h, width);
            carve(access, r, y_off, false);
        }
        let mut y_off = -1;
        while y_off > -over_h + rng.next_i32_bound(5) {
            let r = radius_steep(rng, -y_off, over_h, width);
            carve(access, r, y_off, true);
            y_off -= 1;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// 化石（骨块肋骨 + 煤/深板岩钻石矿点缀）
// ---------------------------------------------------------------------------

pub fn fossil(
    cfg: &FossilConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let rot = rng.next_i32_bound(4);
    let _variant = rng.next_i32_bound(8);
    let (sx, sy, sz) = if rot % 2 == 0 { (5, 5, 9) } else { (9, 5, 5) };
    let ox = pos.0 - sx / 2;
    let oz = pos.2 - sz / 2;
    let mut floor = pos.1;
    for x in ox..(ox + sx) {
        for z in oz..(oz + sz) {
            floor = floor.min(access.base_ocean_floor_y(x, z, tags) + 1);
        }
    }
    let oy = (floor - 15 - rng.next_i32_bound(10)).max(access.min_y() + 10);
    let mut empty_corners = 0;
    for x in [ox, ox + sx - 1] {
        for y in [oy, oy + sy - 1] {
            for z in [oz, oz + sz - 1] {
                let n = name_at(access, (x, y, z));
                if matches!(
                    n.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:water" | "minecraft:lava"
                ) {
                    empty_corners += 1;
                }
            }
        }
    }
    if empty_corners > cfg.max_empty_corners_allowed {
        return false;
    }
    let bone = resolve_state("minecraft:bone_block", &BTreeMap::new());
    let ore = resolve_state(
        if cfg.is_diamond {
            "minecraft:deepslate_diamond_ore"
        } else {
            "minecraft:coal_ore"
        },
        &BTreeMap::new(),
    );
    let len = sx.max(sz);
    for i in 0..len {
        let is_rib = i % 2 == 0;
        for h in 0..sy {
            let pts: Vec<(i32, i32, i32)> = if rot % 2 == 0 {
                if h == sy - 1 {
                    vec![(ox + 2, oy + h, oz + i)]
                } else if is_rib && h > 0 {
                    vec![(ox, oy + h, oz + i), (ox + sx - 1, oy + h, oz + i)]
                } else {
                    Vec::new()
                }
            } else if h == sy - 1 {
                vec![(ox + i, oy + h, oz + 2)]
            } else if is_rib && h > 0 {
                vec![(ox + i, oy + h, oz), (ox + i, oy + h, oz + sz - 1)]
            } else {
                Vec::new()
            };
            for p in pts {
                if rng.next_f32() < 0.9 {
                    let b = if rng.next_f32() < 0.1 { ore } else { bone };
                    access.set(p.0, p.1, p.2, b);
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// 根系（PumpkinMC `RootSystemFeature` 1:1 移植）
// ---------------------------------------------------------------------------

pub fn root_system(
    cfg: &RootSystemConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    pos: (i32, i32, i32),
) -> bool {
    if !access.is_air(pos.0, pos.1, pos.2) {
        return false;
    }
    let mut wp = pos;
    let mut placed_tree = false;
    for y in 0..cfg.root_column_max_height {
        wp.1 += 1;
        if access.surface_y(wp.0, wp.2) + 1 < wp.1 {
            break;
        }
        let mut space_ok = true;
        for i in 1..=cfg.required_vertical_space_for_tree {
            let n = name_at(access, (wp.0, wp.1 + i, wp.2));
            let ok = matches!(n.as_str(), "minecraft:air" | "minecraft:cave_air")
                || (i + 1 <= cfg.allowed_vertical_water_for_tree && n == "minecraft:water");
            if !ok {
                space_ok = false;
                break;
            }
        }
        if space_ok && cfg.allowed_tree_position.test(access, wp, ctx.tags) {
            let bn = name_at(access, (wp.0, wp.1 - 1, wp.2));
            if bn == "minecraft:lava"
                || matches!(bn.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:water")
            {
                break;
            }
            let child_name = cfg.feature.name.as_deref().unwrap_or(feature_name);
            if placement::run_placed(&cfg.feature, access, rng, ctx, child_name, wp) {
                for ry in pos.1..(pos.1 + y) {
                    for _ in 0..cfg.root_placement_attempts {
                        let rp = (
                            pos.0 + rng.next_i32_bound(cfg.root_radius.max(1))
                                - rng.next_i32_bound(cfg.root_radius.max(1)),
                            ry,
                            pos.2 + rng.next_i32_bound(cfg.root_radius.max(1))
                                - rng.next_i32_bound(cfg.root_radius.max(1)),
                        );
                        if cfg.root_replaceable.test(access, rp, ctx.tags) {
                            let s = cfg.root_state_provider.get(rng, access, rp, ctx.tags);
                            access.set(rp.0, rp.1, rp.2, s);
                        }
                    }
                }
                placed_tree = true;
                break;
            }
        }
    }
    if placed_tree {
        for _ in 0..cfg.hanging_root_placement_attempts {
            let p = (
                pos.0 + rng.next_i32_bound(cfg.hanging_root_radius.max(1))
                    - rng.next_i32_bound(cfg.hanging_root_radius.max(1)),
                pos.1 + rng.next_i32_bound(cfg.hanging_roots_vertical_span.max(1))
                    - rng.next_i32_bound(cfg.hanging_roots_vertical_span.max(1)),
                pos.2 + rng.next_i32_bound(cfg.hanging_root_radius.max(1))
                    - rng.next_i32_bound(cfg.hanging_root_radius.max(1)),
            );
            if access.is_air(p.0, p.1, p.2) && !access.is_air(p.0, p.1 + 1, p.2) {
                let s = cfg.hanging_root_state_provider.get(rng, access, p, ctx.tags);
                access.set(p.0, p.1, p.2, s);
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// 末地特征（PumpkinMC 1:1 移植）：EndSpike / EndGateway / EndPlatform / EndPodium
// ---------------------------------------------------------------------------

pub fn end_spike(
    spikes: &[EndSpikeSpec],
    access: &mut FeatureAccess<'_>,
    pos: (i32, i32, i32),
) -> bool {
    let list: Vec<EndSpikeSpec> = if spikes.is_empty() {
        default_end_spikes_seed0().to_vec()
    } else {
        spikes.to_vec()
    };
    let obsidian = resolve_state("minecraft:obsidian", &BTreeMap::new());
    let bedrock = resolve_state("minecraft:bedrock", &BTreeMap::new());
    let iron_bars = resolve_state("minecraft:iron_bars", &BTreeMap::new());
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    for spike in list {
        if pos.0.div_euclid(16) != spike.center_x.div_euclid(16)
            || pos.2.div_euclid(16) != spike.center_z.div_euclid(16)
        {
            continue;
        }
        let r = spike.radius;
        for x in (spike.center_x - r)..=(spike.center_x + r) {
            for z in (spike.center_z - r)..=(spike.center_z + r) {
                let d2 = (x - spike.center_x).pow(2) + (z - spike.center_z).pow(2);
                for y in access.min_y()..=(spike.height + 10) {
                    if d2 <= r * r + 1 && y < spike.height {
                        access.set(x, y, z, obsidian);
                    } else if y > 65 {
                        access.set(x, y, z, air);
                    }
                }
            }
        }
        if spike.guarded {
            for dx in -2i32..=2 {
                for dz in -2i32..=2 {
                    for dy in 0i32..=3 {
                        let edge = dx.abs() == 2 || dz.abs() == 2;
                        let roof = dy == 3;
                        if edge || roof {
                            access.set(
                                spike.center_x + dx,
                                spike.height + dy,
                                spike.center_z + dz,
                                iron_bars,
                            );
                        }
                    }
                }
            }
        }
        access.set(spike.center_x, spike.height, spike.center_z, bedrock);
    }
    true
}

fn default_end_spikes_seed0() -> [EndSpikeSpec; 10] {
    let mut rng = crate::random::LegacyRandom::new(0);
    let key = (rng.next_i64() & 65535) as i64;
    let mut key_rng = crate::random::LegacyRandom::new(key);
    let mut sizes = [0i32, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    for i in (1..10usize).rev() {
        let j = key_rng.next_i32_bound(i as i32 + 1) as usize;
        sizes.swap(i, j);
    }
    let mut out = [EndSpikeSpec {
        center_x: 0,
        center_z: 0,
        radius: 2,
        height: 76,
        guarded: false,
    }; 10];
    for i in 0..10 {
        let angle = 2.0 * (-std::f64::consts::PI + (std::f64::consts::PI / 10.0) * i as f64);
        let size = sizes[i];
        out[i] = EndSpikeSpec {
            center_x: (42.0 * angle.cos()).floor() as i32,
            center_z: (42.0 * angle.sin()).floor() as i32,
            radius: 2 + size / 3,
            height: 76 + size * 3,
            guarded: size == 1 || size == 2,
        };
    }
    out
}

pub fn end_gateway(access: &mut FeatureAccess<'_>, pos: (i32, i32, i32)) -> bool {
    let gateway = resolve_state("minecraft:end_gateway", &BTreeMap::new());
    let bedrock = resolve_state("minecraft:bedrock", &BTreeMap::new());
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    for dx in -1i32..=1 {
        for dy in -2i32..=2 {
            for dz in -1i32..=1 {
                let end = dy.abs() == 2;
                let b = if dx == 0 && dy == 0 && dz == 0 {
                    gateway
                } else if dy == 0 {
                    air
                } else if (end && dx == 0 && dz == 0) || ((dx == 0 || dz == 0) && !end) {
                    bedrock
                } else {
                    air
                };
                access.set(pos.0 + dx, pos.1 + dy, pos.2 + dz, b);
            }
        }
    }
    true
}

pub fn end_platform(access: &mut FeatureAccess<'_>, pos: (i32, i32, i32)) -> bool {
    let obsidian = resolve_state("minecraft:obsidian", &BTreeMap::new());
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    for dx in -2..=2 {
        for dz in -2..=2 {
            for dy in -1..3 {
                access.set(pos.0 + dx, pos.1 + dy, pos.2 + dz, if dy == -1 { obsidian } else { air });
            }
        }
    }
    true
}

pub fn end_podium(active: bool, access: &mut FeatureAccess<'_>, pos: (i32, i32, i32)) -> bool {
    let bedrock = resolve_state("minecraft:bedrock", &BTreeMap::new());
    let end_stone = resolve_state("minecraft:end_stone", &BTreeMap::new());
    let portal = resolve_state("minecraft:end_portal", &BTreeMap::new());
    let air = resolve_state("minecraft:air", &BTreeMap::new());
    let torch = resolve_state("minecraft:torch", &BTreeMap::new());
    let oy = if pos.1 < 50 { 65 } else { pos.1 };
    for y in (oy - 1)..=(oy + 32) {
        for x in (pos.0 - 4)..=(pos.0 + 4) {
            for z in (pos.2 - 4)..=(pos.2 + 4) {
                let d2 = ((x - pos.0) as f64).powi(2)
                    + ((y - oy) as f64).powi(2)
                    + ((z - pos.2) as f64).powi(2);
                let c25 = d2 < 2.5 * 2.5;
                let c35 = d2 < 3.5 * 3.5;
                if c25 || c35 {
                    let b = if y < oy {
                        if c25 { bedrock } else { end_stone }
                    } else if y > oy {
                        air
                    } else if !c25 {
                        bedrock
                    } else if active {
                        portal
                    } else {
                        air
                    };
                    access.set(x, y, z, b);
                }
            }
        }
    }
    for y in 0..4 {
        access.set(pos.0, oy + y, pos.2, bedrock);
    }
    for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
        access.set(pos.0 + dx, oy + 2, pos.2 + dz, torch);
    }
    true
}

// ---------------------------------------------------------------------------
// 其余特征：BonusChest / VoidStartPlatform / SculkPatch / Dripstone
// ---------------------------------------------------------------------------

pub fn bonus_chest(
    access: &mut FeatureAccess<'_>,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let y = access.motion_blocking_y(pos.0, pos.2, true, tags) + 1;
    let chest = resolve_state("minecraft:chest", &BTreeMap::new());
    let torch = resolve_state("minecraft:torch", &BTreeMap::new());
    access.set(pos.0, y, pos.2, chest);
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        if access.is_air(pos.0 + dx, y, pos.2 + dz) && !access.is_air(pos.0 + dx, y - 1, pos.2 + dz) {
            access.set(pos.0 + dx, y, pos.2 + dz, torch);
        }
    }
    true
}

pub fn void_start_platform(access: &mut FeatureAccess<'_>, pos: (i32, i32, i32)) -> bool {
    let stone = resolve_state("minecraft:stone", &BTreeMap::new());
    let cobble = resolve_state("minecraft:cobblestone", &BTreeMap::new());
    for dx in -16i32..=16 {
        for dz in -16i32..=16 {
            let x: i32 = 8 + dx;
            let z: i32 = 8 + dz;
            if x.div_euclid(16) == pos.0.div_euclid(16) && z.div_euclid(16) == pos.2.div_euclid(16) {
                access.set(x, 3, z, if x == 8 && z == 8 { cobble } else { stone });
            }
        }
    }
    true
}

pub fn sculk_patch(
    charge_count: i32,
    amount_per_charge: i32,
    spread_attempts: i32,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let sculk = resolve_state("minecraft:sculk", &BTreeMap::new());
    let mut placed = false;
    let total = (charge_count * amount_per_charge).min(spread_attempts * 4).max(0);
    for _ in 0..total {
        let dx = next_between(rng, -4, 4);
        let dy = next_between(rng, -2, 2);
        let dz = next_between(rng, -4, 4);
        let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
        let n = name_at(access, p);
        if tags.contains("minecraft:sculk_replaceable", &n) {
            let exposed = [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 1, 0),
                (0, -1, 0),
                (0, 0, 1),
                (0, 0, -1),
            ]
            .iter()
            .any(|(ax, ay, az)| access.is_air(p.0 + ax, p.1 + ay, p.2 + az));
            if exposed {
                access.set(p.0, p.1, p.2, sculk);
                placed = true;
            }
        }
    }
    placed
}

pub fn speleothem_cluster(
    radius: &IntProvider,
    height: &IntProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let rx = radius.get(rng);
    let rz = radius.get(rng);
    let dripstone = resolve_state("minecraft:dripstone_block", &BTreeMap::new());
    let pointed = resolve_state("minecraft:pointed_dripstone", &BTreeMap::new());
    let mut any = false;
    for dx in -rx..=rx {
        for dz in -rz..=rz {
            if dx * dx + dz * dz > rx.max(rz).pow(2) {
                continue;
            }
            let h = height.get(rng).max(1);
            for dy in -h..=h {
                let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let n = name_at(access, p);
                if tags.contains("minecraft:dripstone_replaceable_blocks", &n) {
                    if access.is_air(p.0, p.1 + 1, p.2) || access.is_air(p.0, p.1 - 1, p.2) {
                        access.set(p.0, p.1, p.2, dripstone);
                        if access.is_air(p.0, p.1 - 1, p.2) && rng.next_f32() < 0.35 {
                            access.set(p.0, p.1 - 1, p.2, pointed);
                        }
                        any = true;
                    }
                }
            }
        }
    }
    any
}

pub fn large_dripstone(
    search_range: i32,
    column_radius: &IntProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    pos: (i32, i32, i32),
) -> bool {
    if !access.is_air(pos.0, pos.1, pos.2) {
        return false;
    }
    let mut ceiling = None;
    let mut floor = None;
    for dy in 1..=search_range {
        if ceiling.is_none() && !access.is_air(pos.0, pos.1 + dy, pos.2) {
            ceiling = Some(pos.1 + dy);
        }
        if floor.is_none() && !access.is_air(pos.0, pos.1 - dy, pos.2) {
            floor = Some(pos.1 - dy);
        }
        if ceiling.is_some() && floor.is_some() {
            break;
        }
    }
    let dripstone = resolve_state("minecraft:dripstone_block", &BTreeMap::new());
    let r = column_radius.get(rng).clamp(1, 5);
    let mut any = false;
    if let Some(fy) = floor {
        let h = (r * 2).min(search_range);
        for dy in 0..h {
            let lr = ((h - dy) * r / h.max(1)).max(0);
            for dx in -lr..=lr {
                for dz in -lr..=lr {
                    if dx * dx + dz * dz <= lr * lr {
                        let p = (pos.0 + dx, fy + dy, pos.2 + dz);
                        if access.is_air(p.0, p.1, p.2) || dy == 0 {
                            access.set(p.0, p.1, p.2, dripstone);
                            any = true;
                        }
                    }
                }
            }
        }
    }
    if let Some(cy) = ceiling {
        let h = (r * 2).min(search_range);
        for dy in 0..h {
            let lr = ((h - dy) * r / h.max(1)).max(0);
            for dx in -lr..=lr {
                for dz in -lr..=lr {
                    if dx * dx + dz * dz <= lr * lr {
                        let p = (pos.0 + dx, cy - dy, pos.2 + dz);
                        if access.is_air(p.0, p.1, p.2) || dy == 0 {
                            access.set(p.0, p.1, p.2, dripstone);
                            any = true;
                        }
                    }
                }
            }
        }
    }
    any
}
