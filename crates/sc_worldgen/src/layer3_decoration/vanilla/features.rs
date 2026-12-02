//! 原版 configured feature 算法族（PumpkinMC `feature/features/*` 洁净室移植）。
//!
//! 每个函数都只通过 [`FeatureAccess`] 读写方块，返回是否产生了写入。
//! 尚未移植的类型（`geode` / `monster_room` / `lake`）确定性地返回 `false`，
//! 并在 [`execute`] 中显式标注，避免「悄悄按近似写方块」破坏可验证性。


use sc_world::chunk::BlockRuntimeId;

use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::ir::{
    BlockColumnConfig, BlockPredicate, BlockTags, DiskConfig, FeatureKind, IntProvider, LakeConfig,
    MultifaceConfig, OreConfig, RandomNeighborSpreadConfig, SpringConfig, StateProvider,
    UnderwaterMagmaConfig, VegetationPatchConfig, block_name, can_survive, resolve_state,
    with_block_name,
};
use crate::layer3_decoration::vanilla::{RunCtx, features_ext, placement, tree};
use crate::random::ChunkRandom;

/// 执行一个 configured feature。
pub fn execute(
    kind: &FeatureKind,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    pos: (i32, i32, i32),
) -> bool {
    match kind {
        FeatureKind::Tree(cfg) => tree::generate_tree(cfg, access, rng, ctx.tags, pos),
        FeatureKind::FallenTree(cfg) => fallen_tree(cfg, access, rng, ctx.tags, pos),
        FeatureKind::Ore(cfg) => ore(cfg, access, rng, ctx.tags, pos),
        FeatureKind::ScatteredOre(cfg) => scattered_ore(cfg, access, rng, ctx.tags, pos),
        FeatureKind::Disk(cfg) => disk(cfg, access, rng, ctx.tags, pos),
        FeatureKind::Lake(cfg) => lake(cfg, access, rng, ctx, pos),
        FeatureKind::Spring(cfg) => spring(cfg, access, ctx.tags, pos),
        FeatureKind::SimpleBlock {
            to_place,
            schedule_tick: _,
        } => simple_block(to_place, access, rng, ctx.tags, pos),
        FeatureKind::BlockColumn(cfg) => block_column(cfg, access, rng, ctx.tags, pos),
        FeatureKind::MultifaceGrowth(cfg) => multiface_growth(cfg, access, rng, ctx.tags, pos),
        FeatureKind::UnderwaterMagma(cfg) => underwater_magma(cfg, access, rng, pos),
        FeatureKind::FreezeTopLayer => freeze_top_layer(access, rng, ctx, pos),
        FeatureKind::RandomSelector { default, features } => {
            // 原版逐项掷骰：每项消耗一次 `nextFloat`，命中即返回。
            for (chance, child) in features {
                if rng.next_f32() >= *chance {
                    continue;
                }
                let child_name = child.name.as_deref().unwrap_or(feature_name);
                return placement::run_placed(child, access, rng, ctx, child_name, pos);
            }
            let default_name = default.name.as_deref().unwrap_or(feature_name);
            placement::run_placed(default, access, rng, ctx, default_name, pos)
        }
        FeatureKind::WeightedSelector(entries) => {
            let total: u32 = entries.iter().map(|(w, _)| *w).sum();
            if total == 0 {
                return false;
            }
            let mut roll = rng.next_i32_bound(total as i32);
            for (w, child) in entries {
                roll -= *w as i32;
                if roll < 0 {
                    let child_name = child.name.as_deref().unwrap_or(feature_name);
                    return placement::run_placed(child, access, rng, ctx, child_name, pos);
                }
            }
            false
        }
        FeatureKind::SimpleSelector(children) => {
            if children.is_empty() {
                return false;
            }
            let idx = rng.next_i32_bound(children.len() as i32) as usize;
            let child = &children[idx];
            let child_name = child.name.as_deref().unwrap_or(feature_name);
            placement::run_placed(child, access, rng, ctx, child_name, pos)
        }
        FeatureKind::RandomBooleanSelector {
            probability,
            feature_true,
            feature_false,
        } => {
            let pick_true = rng.next_f32() < *probability;
            let child = if pick_true { feature_true } else { feature_false };
            let child_name = child.name.as_deref().unwrap_or(feature_name);
            placement::run_placed(child, access, rng, ctx, child_name, pos)
        }
        FeatureKind::Sequence(children) => {
            let mut any = false;
            for child in children {
                let child_name = child.name.as_deref().unwrap_or(feature_name);
                if placement::run_placed(child, access, rng, ctx, child_name, pos) {
                    any = true;
                }
            }
            any
        }
        FeatureKind::BlockPile(provider) => block_pile(provider, access, rng, ctx.tags, pos),
        FeatureKind::BlockBlob {
            state,
            can_place_on,
        } => block_blob(state, can_place_on, access, rng, ctx.tags, pos),
        FeatureKind::Bamboo { probability } => bamboo(*probability, access, rng, ctx.tags, pos),
        FeatureKind::Vines => vines(access, rng, pos),
        FeatureKind::HugeMushroom {
            is_red,
            cap_provider,
            stem_provider,
            foliage_radius,
            can_place_on,
        } => huge_mushroom(
            *is_red,
            cap_provider,
            stem_provider,
            *foliage_radius,
            can_place_on,
            access,
            rng,
            ctx.tags,
            pos,
        ),
        FeatureKind::VegetationPatch(cfg) => {
            vegetation_patch(cfg, access, rng, ctx, feature_name, pos)
        }
        FeatureKind::ReplaceBlobs {
            state,
            target,
            radius,
        } => replace_blobs(state, target, radius, access, rng, ctx.tags, pos),
        FeatureKind::DeltaFeature {
            contents,
            rim,
            size,
            rim_size,
        } => delta_feature(contents, rim, size, rim_size, access, rng, ctx.tags, pos),
        FeatureKind::RandomNeighborSpread(cfg) => {
            random_neighbor_spread(cfg, access, rng, ctx.tags, pos)
        }
        FeatureKind::EndIsland => end_island(access, rng, pos),
        FeatureKind::ChorusPlant => chorus_plant(access, rng, pos),
        FeatureKind::Geode(cfg) => features_ext::geode(cfg, access, rng, ctx.tags, pos),
        FeatureKind::Overlay(children) => {
            features_ext::overlay(children, access, rng, ctx, feature_name, pos)
        }
        FeatureKind::SingleBlockPillar(cfg) => {
            features_ext::single_block_pillar(cfg, access, rng, ctx, feature_name, pos)
        }
        FeatureKind::ProjectedRandomPatchySquare(cfg) => {
            features_ext::projected_random_patchy_square(cfg, access, rng, ctx.tags, pos)
        }
        FeatureKind::SteppedColumnCluster(cfg) => {
            features_ext::stepped_column_cluster(cfg, access, rng, ctx.tags, pos)
        }
        FeatureKind::HugeFungus(cfg) => features_ext::huge_fungus(cfg, access, rng, ctx.tags, pos),
        FeatureKind::BlueIce => features_ext::blue_ice(access, rng, pos),
        FeatureKind::Spike {
            state,
            can_place_on,
            can_replace,
        } => features_ext::spike(state, can_place_on, can_replace, access, rng, ctx.tags, pos),
        FeatureKind::Iceberg { state } => {
            features_ext::iceberg(state, access, rng, ctx.tags, pos)
        }
        FeatureKind::Fossil(cfg) => features_ext::fossil(cfg, access, rng, ctx.tags, pos),
        FeatureKind::RootSystem(cfg) => {
            features_ext::root_system(cfg, access, rng, ctx, feature_name, pos)
        }
        FeatureKind::EndSpike {
            crystal_invulnerable: _,
            spikes,
        } => features_ext::end_spike(spikes, access, pos),
        FeatureKind::EndGateway { exit: _, exact: _ } => features_ext::end_gateway(access, pos),
        FeatureKind::EndPlatform => features_ext::end_platform(access, pos),
        FeatureKind::EndPodium { active } => features_ext::end_podium(*active, access, pos),
        FeatureKind::BonusChest => features_ext::bonus_chest(access, ctx.tags, pos),
        FeatureKind::VoidStartPlatform => features_ext::void_start_platform(access, pos),
        FeatureKind::SculkPatch {
            charge_count,
            amount_per_charge,
            spread_attempts,
        } => features_ext::sculk_patch(
            *charge_count,
            *amount_per_charge,
            *spread_attempts,
            access,
            rng,
            ctx.tags,
            pos,
        ),
        FeatureKind::SpeleothemCluster { radius, height } => {
            features_ext::speleothem_cluster(radius, height, access, rng, ctx.tags, pos)
        }
        FeatureKind::LargeDripstone {
            floor_to_ceiling_search_range,
            column_radius,
        } => features_ext::large_dripstone(
            *floor_to_ceiling_search_range,
            column_radius,
            access,
            rng,
            pos,
        ),
        FeatureKind::NoOp => false,
        FeatureKind::MonsterRoom => monster_room(access, rng, pos),
    }
}

/// 原版 `DungeonFeature`：先校验外壳完整与洞口数量，再挖空并砌墙。
fn monster_room(access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, pos: (i32, i32, i32)) -> bool {
    let xr = rng.next_i32_bound(2) + 2;
    let zr = rng.next_i32_bound(2) + 2;
    let (min_x, max_x) = (-xr - 1, xr + 1);
    let (min_z, max_z) = (-zr - 1, zr + 1);
    let solid_at = |access: &FeatureAccess<'_>, p: (i32, i32, i32)| -> bool {
        let name = block_name(access.get(p.0, p.1, p.2))
            .map(|e| e.name.clone())
            .unwrap_or_default();
        !matches!(
            name.as_str(),
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:water"
                | "minecraft:lava"
        )
    };

    let mut hole_count = 0;
    for dx in min_x..=max_x {
        for dy in -1..=4 {
            for dz in min_z..=max_z {
                let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let solid = solid_at(access, p);
                if (dy == -1 || dy == 4) && !solid {
                    return false;
                }
                let on_wall = dx == min_x || dx == max_x || dz == min_z || dz == max_z;
                if on_wall
                    && dy == 0
                    && access.is_air(p.0, p.1, p.2)
                    && access.is_air(p.0, p.1 + 1, p.2)
                {
                    hole_count += 1;
                }
            }
        }
    }
    if !(1..=5).contains(&hole_count) {
        return false;
    }

    let cave_air = resolve_state("minecraft:cave_air", &Default::default());
    let air = resolve_state("minecraft:air", &Default::default());
    let cave_air = if block_name(cave_air).is_some_and(|e| e.name == "minecraft:cave_air") {
        cave_air
    } else {
        air
    };
    let cobble = resolve_state("minecraft:cobblestone", &Default::default());
    let mossy = resolve_state("minecraft:mossy_cobblestone", &Default::default());

    for dx in min_x..=max_x {
        for dy in (-1..=3).rev() {
            for dz in min_z..=max_z {
                let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let on_boundary = dx == min_x
                    || dy == -1
                    || dz == min_z
                    || dx == max_x
                    || dy == 4
                    || dz == max_z;
                if on_boundary {
                    let below = (p.0, p.1 - 1, p.2);
                    let below_solid = solid_at(access, below);
                    let cur_solid = solid_at(access, p);
                    let cur_name = block_name(access.get(p.0, p.1, p.2))
                        .map(|e| e.name.clone())
                        .unwrap_or_default();
                    if p.1 >= access.min_y() && !below_solid {
                        access.set(p.0, p.1, p.2, cave_air);
                    } else if cur_solid && cur_name != "minecraft:chest" {
                        if dy == -1 && rng.next_i32_bound(4) != 0 {
                            access.set(p.0, p.1, p.2, mossy);
                        } else {
                            access.set(p.0, p.1, p.2, cobble);
                        }
                    }
                } else {
                    let name = block_name(access.get(p.0, p.1, p.2))
                        .map(|e| e.name.clone())
                        .unwrap_or_default();
                    if name != "minecraft:chest" && name != "minecraft:mob_spawner" {
                        access.set(p.0, p.1, p.2, cave_air);
                    }
                }
            }
        }
    }

    // 箱子候选（只放置方块本体，方块实体由持久化层按需补写）。
    let chest = resolve_state("minecraft:chest", &Default::default());
    for _ in 0..2 {
        for _ in 0..3 {
            let cx = pos.0 + rng.next_i32_bound(xr * 2 + 1) - xr;
            let cz = pos.2 + rng.next_i32_bound(zr * 2 + 1) - zr;
            let cp = (cx, pos.1, cz);
            if !access.is_air(cp.0, cp.1, cp.2) {
                continue;
            }
            let walls = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .iter()
                .filter(|(dx, dz)| solid_at(access, (cx + dx, cp.1, cz + dz)))
                .count();
            if walls == 1 {
                access.set(cp.0, cp.1, cp.2, chest);
                let _ = rng.next_i64();
                break;
            }
        }
    }
    // 刷怪笼（方块实体内容不影响方块状态哈希）。
    let spawner = resolve_state("minecraft:mob_spawner", &Default::default());
    access.set(pos.0, pos.1, pos.2, spawner);
    let _ = rng.next_i32_bound(4);
    true
}

// ---------------------------------------------------------------------------
// 矿石
// ---------------------------------------------------------------------------

/// 原版 65536 项查表正弦（`Mth.sin` / PumpkinMC `pumpkin_util::math::sin`）。
fn mc_sin(value: f32) -> f32 {
    use std::sync::LazyLock;
    const SIN_SCALE: f64 = 10430.378350470453;
    const SIN_MASK: i64 = 65535;
    static SIN: LazyLock<[f32; 65536]> =
        LazyLock::new(|| std::array::from_fn(|i| (f64::from(i as u32) / SIN_SCALE).sin() as f32));
    SIN[((value as f64 * SIN_SCALE) as i64 & SIN_MASK) as usize]
}

fn ore(
    cfg: &OreConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let f = rng.next_f32() * std::f32::consts::PI;
    let g = cfg.size as f32 / 8.0;
    let i = (((cfg.size as f32 / 16.0) * 2.0 + 1.0) / 2.0).ceil() as i32;
    let d = pos.0 as f64 + (f as f64).sin() * g as f64;
    let e = pos.0 as f64 - (f as f64).sin() * g as f64;
    let h = pos.2 as f64 + (f as f64).cos() * g as f64;
    let j = pos.2 as f64 - (f as f64).cos() * g as f64;
    let l = pos.1 as f64 + rng.next_i32_bound(3) as f64 - 2.0;
    let m = pos.1 as f64 + rng.next_i32_bound(3) as f64 - 2.0;
    let n = pos.0 - g.ceil() as i32 - i;
    let o = pos.1 - 2 - i;
    let p = pos.2 - g.ceil() as i32 - i;
    let q = 2 * (g.ceil() as i32 + i);
    let r = 2 * (2 + i);
    for xprobe in n..=(n + q) {
        for zprobe in p..=(p + q) {
            if o <= access.base_ocean_floor_y(xprobe, zprobe, tags) + 1 {
                return vein_part(cfg, access, rng, tags, d, e, h, j, l, m, n, o, p, q, r);
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn vein_part(
    cfg: &OreConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    start_x: f64,
    end_x: f64,
    start_z: f64,
    end_z: f64,
    start_y: f64,
    end_y: f64,
    x_bound: i32,
    y_bound: i32,
    z_bound: i32,
    horizontal_size: i32,
    vertical_size: i32,
) -> bool {
    let j = cfg.size;
    if j <= 0 || cfg.targets.is_empty() {
        return false;
    }
    thread_local! {
        static ORE_BITSET: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
        static ORE_DS: std::cell::RefCell<Vec<f64>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let empty_props = std::collections::BTreeMap::new();
    let mut target_rids: [sc_world::chunk::BlockRuntimeId; 8] =
        [sc_world::chunk::BlockRuntimeId(0); 8];
    let mut target_rids_overflow: Vec<sc_world::chunk::BlockRuntimeId> = Vec::new();
    if cfg.targets.len() <= 8 {
        for (idx, t) in cfg.targets.iter().enumerate() {
            target_rids[idx] = resolve_state(&t.state, &empty_props);
        }
    } else {
        target_rids_overflow = cfg
            .targets
            .iter()
            .map(|t| resolve_state(&t.state, &empty_props))
            .collect();
    }

    let bitset_bits = (horizontal_size * vertical_size * horizontal_size).max(0) as usize;
    let bitset_words = (bitset_bits + 63) >> 6;
    let ds_len = (j * 4) as usize;
    let mut placed = 0;

    ORE_BITSET.with(|bs_cell| {
        ORE_DS.with(|ds_cell| {
            let mut bit_set = bs_cell.borrow_mut();
            bit_set.clear();
            bit_set.resize(bitset_words, 0u64);
            let mut ds = ds_cell.borrow_mut();
            ds.clear();
            ds.resize(ds_len, 0.0f64);

            for k in 0..j {
                let f = k as f32 / j as f32;
                let d = lerp(f as f64, start_x, end_x);
                let e = lerp(f as f64, start_y, end_y);
                let g = lerp(f as f64, start_z, end_z);
                let h = rng.next_f64() * j as f64 / 16.0;
                // 原版 `Mth.midpoint((Mth.sin(PI*f) + 1) * h, 1.0)`（使用 65536 项查表正弦）。
                let l = f64::midpoint((mc_sin(std::f32::consts::PI * f) + 1.0) as f64 * h, 1.0);
                let base = k as usize * 4;
                ds[base] = d;
                ds[base + 1] = e;
                ds[base + 2] = g;
                ds[base + 3] = l;
            }
            for k in 0..(j - 1) {
                let kb = k as usize * 4;
                if ds[kb + 3] <= 0.0 {
                    continue;
                }
                for m in (k + 1)..j {
                    let mb = m as usize * 4;
                    if ds[mb + 3] <= 0.0 {
                        continue;
                    }
                    let h_val = ds[kb + 3] - ds[mb + 3];
                    let d_val = ds[kb] - ds[mb];
                    let e_val = ds[kb + 1] - ds[mb + 1];
                    let g_val = ds[kb + 2] - ds[mb + 2];
                    if h_val * h_val > d_val * d_val + e_val * e_val + g_val * g_val {
                        if h_val > 0.0 {
                            ds[mb + 3] = -1.0;
                            continue;
                        }
                        ds[kb + 3] = -1.0;
                    }
                }
            }
            let hv_stride = horizontal_size * vertical_size;
            for m_idx in 0..j {
                let mb = m_idx as usize * 4;
                let d_val = ds[mb + 3];
                if d_val < 0.0 {
                    continue;
                }
                let e_val = ds[mb];
                let g_val = ds[mb + 1];
                let h_val = ds[mb + 2];
                let n_bound = ((e_val - d_val).floor() as i32).max(x_bound);
                let o_bound = ((g_val - d_val).floor() as i32).max(y_bound);
                let p_bound = ((h_val - d_val).floor() as i32).max(z_bound);
                let q_bound = ((e_val + d_val).floor() as i32).max(n_bound);
                let r_bound = ((g_val + d_val).floor() as i32).max(o_bound);
                let s_bound = ((h_val + d_val).floor() as i32).max(p_bound);
                for t_val in n_bound..=q_bound {
                    let u_val = (t_val as f64 + 0.5 - e_val) / d_val;
                    let u2 = u_val * u_val;
                    if u2 >= 1.0 {
                        continue;
                    }
                    let tx_off = t_val - x_bound;
                    for v_val in o_bound..=r_bound {
                        if access.out_of_height(v_val) {
                            continue;
                        }
                        let w_val = (v_val as f64 + 0.5 - g_val) / d_val;
                        let uw2 = u2 + w_val * w_val;
                        if uw2 >= 1.0 {
                            continue;
                        }
                        let base_idx = tx_off + (v_val - y_bound) * horizontal_size;
                        for aa_val in p_bound..=s_bound {
                            let ab_val = (aa_val as f64 + 0.5 - h_val) / d_val;
                            if uw2 + ab_val * ab_val >= 1.0 {
                                continue;
                            }
                            let ac = (base_idx + (aa_val - z_bound) * hv_stride) as usize;
                            if ac >= bitset_bits {
                                continue;
                            }
                            let word = ac >> 6;
                            let mask = 1u64 << (ac & 63);
                            if (bit_set[word] & mask) != 0 {
                                continue;
                            }
                            bit_set[word] |= mask;
                            let p = (t_val, v_val, aa_val);
                            let cur_block = access.get(p.0, p.1, p.2);
                            for (t_idx, target) in cfg.targets.iter().enumerate() {
                                if should_place_ore_rid(
                                    cfg.discard_chance_on_air_exposure,
                                    access,
                                    cur_block,
                                    tags,
                                    rng,
                                    target,
                                    p,
                                ) {
                                    let ore_rid = if cfg.targets.len() <= 8 {
                                        target_rids[t_idx]
                                    } else {
                                        target_rids_overflow[t_idx]
                                    };
                                    access.set(p.0, p.1, p.2, ore_rid);
                                    placed += 1;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });
    });
    placed > 0
}

#[inline]
fn should_place_ore_rid(
    discard_chance: f32,
    access: &FeatureAccess<'_>,
    cur_block: sc_world::chunk::BlockRuntimeId,
    tags: &BlockTags,
    rng: &mut ChunkRandom,
    target: &crate::layer3_decoration::vanilla::ir::OreTarget,
    pos: (i32, i32, i32),
) -> bool {
    if !target.target.test_rid(cur_block, pos.1, tags, rng) {
        return false;
    }
    // 原版 `should_not_discard`：chance<=0 必放；chance>=1 必不放；
    // 否则掷骰决定，未命中则仅在「未暴露于空气」时放置。
    if discard_chance <= 0.0 {
        return true;
    }
    if discard_chance < 1.0 && rng.next_f32() >= discard_chance {
        return true;
    }
    !is_exposed_to_air(access, pos)
}

fn is_exposed_to_air(access: &FeatureAccess<'_>, pos: (i32, i32, i32)) -> bool {
    for (dx, dy, dz) in [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ] {
        let b = access.get(pos.0 + dx, pos.1 + dy, pos.2 + dz);
        if access.is_air_id(b)
            && with_block_name(b, |name| name == "minecraft:air" || name == "minecraft:cave_air")
        {
            return true;
        }
    }
    false
}

fn scattered_ore(
    cfg: &OreConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let count = rng.next_i32_bound(cfg.size + 1);
    for i in 0..count {
        let max_dist = i.min(7);
        let ox = random_offset(rng, max_dist);
        let oy = random_offset(rng, max_dist);
        let oz = random_offset(rng, max_dist);
        let p = (pos.0 + ox, pos.1 + oy, pos.2 + oz);
        if access.out_of_height(p.1) {
            continue;
        }
        let cur_block = access.get(p.0, p.1, p.2);
        for target in &cfg.targets {
            if should_place_ore_rid(
                cfg.discard_chance_on_air_exposure,
                access,
                cur_block,
                tags,
                rng,
                target,
                p,
            ) {
                access.set(p.0, p.1, p.2, resolve_state(&target.state, &Default::default()));
                break;
            }
        }
    }
    true
}

fn random_offset(rng: &mut ChunkRandom, max_dist: i32) -> i32 {
    let f1 = rng.next_f32();
    let f2 = rng.next_f32();
    ((f1 - f2) * max_dist as f32).round() as i32
}

fn lerp(delta: f64, start: f64, end: f64) -> f64 {
    start + delta * (end - start)
}

// ---------------------------------------------------------------------------
// 圆盘 / 湖泊 / 泉水
// ---------------------------------------------------------------------------

fn disk(
    cfg: &DiskConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let mut any = false;
    let top = pos.1 + cfg.half_height;
    let bottom = pos.1 - cfg.half_height - 1;
    let r = cfg.radius.get(rng);
    for dx in -r..=r {
        for dz in -r..=r {
            if dx * dx + dz * dz > r * r {
                continue;
            }
            let x = pos.0 + dx;
            let z = pos.2 + dz;
            let mut y = top;
            while y > bottom {
                let p = (x, y, z);
                if cfg.target.test(access, p, tags) {
                    let state = cfg.state_provider.get(rng, access, p, tags);
                    access.set(x, y, z, state);
                    any = true;
                }
                y -= 1;
            }
        }
    }
    any
}

fn lake(
    cfg: &LakeConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    pos: (i32, i32, i32),
) -> bool {
    let tags = ctx.tags;
    // 原版 `LakeFeature`：在 16x8x16 网格内叠若干椭球，先校验外壳完整性，
    // 再填充流体/空气，最后补 barrier 并按温度结冰。
    if pos.1 <= access.min_y() + 4 {
        return false;
    }
    let origin = (pos.0 - 8, pos.1 - 4, pos.2 - 8);
    let mut grid = [false; 2048];
    let spots = rng.next_i32_bound(4) + 4;
    for _ in 0..spots {
        let xr = rng.next_f64() * 6.0 + 3.0;
        let yr = rng.next_f64() * 4.0 + 2.0;
        let zr = rng.next_f64() * 6.0 + 3.0;
        let xp = rng.next_f64() * (16.0 - xr - 2.0) + 1.0 + xr / 2.0;
        let yp = rng.next_f64() * (8.0 - yr - 4.0) + 2.0 + yr / 2.0;
        let zp = rng.next_f64() * (16.0 - zr - 2.0) + 1.0 + zr / 2.0;
        for xx in 1..15 {
            for zz in 1..15 {
                for yy in 1..7 {
                    let xd = (xx as f64 - xp) / (xr / 2.0);
                    let yd = (yy as f64 - yp) / (yr / 2.0);
                    let zd = (zz as f64 - zp) / (zr / 2.0);
                    if xd * xd + yd * yd + zd * zd < 1.0 {
                        grid[((xx * 16 + zz) * 8 + yy) as usize] = true;
                    }
                }
            }
        }
    }

    let fluid_state = cfg.fluid.get(rng, access, origin, tags);
    let fluid_name = block_name(fluid_state)
        .map(|e| e.name.clone())
        .unwrap_or_default();

    // 外壳校验：上方露出流体或外壳内出现非固体（且非本流体）时放弃。
    for xx in 0..16 {
        for zz in 0..16 {
            for yy in 0..8 {
                let idx = ((xx * 16 + zz) * 8 + yy) as usize;
                if grid[idx] || !lake_shell(grid, xx, zz, yy) {
                    continue;
                }
                let p = (origin.0 + xx, origin.1 + yy, origin.2 + zz);
                let name = name_at(access, p);
                if yy >= 4 && is_liquid(&name) {
                    return false;
                }
                if yy < 4 && !is_solid(&name) && name != fluid_name {
                    return false;
                }
            }
        }
    }

    let cave_air = cave_air_state();
    for xx in 0..16 {
        for zz in 0..16 {
            for yy in 0..8 {
                if !grid[((xx * 16 + zz) * 8 + yy) as usize] {
                    continue;
                }
                let p = (origin.0 + xx, origin.1 + yy, origin.2 + zz);
                let name = name_at(access, p);
                if tags.contains("minecraft:features_cannot_replace", &name) {
                    continue;
                }
                access.set(p.0, p.1, p.2, if yy >= 4 { cave_air } else { fluid_state });
            }
        }
    }

    let barrier_state = cfg.barrier.get(rng, access, origin, tags);
    if block_name(barrier_state).is_some_and(|e| e.name != "minecraft:air") {
        for xx in 0..16 {
            for zz in 0..16 {
                for yy in 0..8 {
                    let idx = ((xx * 16 + zz) * 8 + yy) as usize;
                    if grid[idx] || !lake_shell(grid, xx, zz, yy) {
                        continue;
                    }
                    if yy >= 4 && rng.next_i32_bound(2) == 0 {
                        continue;
                    }
                    let p = (origin.0 + xx, origin.1 + yy, origin.2 + zz);
                    let name = name_at(access, p);
                    if is_solid(&name)
                        && !tags.contains("minecraft:lava_pool_stone_cannot_replace", &name)
                    {
                        access.set(p.0, p.1, p.2, barrier_state);
                    }
                }
            }
        }
    }

    // 水面结冰：原版按群系温度 < 0.15。
    if fluid_name == "minecraft:water" {
        for xx in 0..16 {
            for zz in 0..16 {
                let p = (origin.0 + xx, origin.1 + 4, origin.2 + zz);
                let name = name_at(access, p);
                if tags.contains("minecraft:features_cannot_replace", &name) {
                    continue;
                }
                let biome_id = access.biome_id(p.0, p.1, p.2);
                let biome = ctx
                    .biome_names
                    .get(&biome_id)
                    .map(String::as_str)
                    .unwrap_or("minecraft:plains");
                let temp = crate::noise::simplex::compute_biome_temperature(
                    biome,
                    p.0 as f64,
                    p.1,
                    p.2 as f64,
                    63,
                );
                if temp < 0.15 {
                    access.set(p.0, p.1, p.2, resolve_state("minecraft:ice", &Default::default()));
                }
            }
        }
    }
    true
}

/// 该网格单元是否为「洞壁」（自身不是空洞，但六邻域中存在空洞）。
fn lake_shell(grid: [bool; 2048], xx: i32, zz: i32, yy: i32) -> bool {
    let at = |x: i32, z: i32, y: i32| -> bool {
        if !(0..16).contains(&x) || !(0..16).contains(&z) || !(0..8).contains(&y) {
            return false;
        }
        grid[((x * 16 + z) * 8 + y) as usize]
    };
    at(xx + 1, zz, yy)
        || at(xx - 1, zz, yy)
        || at(xx, zz + 1, yy)
        || at(xx, zz - 1, yy)
        || at(xx, zz, yy + 1)
        || at(xx, zz, yy - 1)
}

fn name_at(access: &FeatureAccess<'_>, p: (i32, i32, i32)) -> String {
    block_name(access.get(p.0, p.1, p.2))
        .map(|e| e.name.clone())
        .unwrap_or_default()
}

fn is_liquid(name: &str) -> bool {
    name == "minecraft:water"
        || name == "minecraft:lava"
        || name == "minecraft:flowing_water"
        || name == "minecraft:flowing_lava"
}

fn is_solid(name: &str) -> bool {
    !matches!(
        name,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:short_grass"
            | "minecraft:tall_grass"
            | "minecraft:fern"
            | "minecraft:large_fern"
            | "minecraft:snow_layer"
            | "minecraft:seagrass"
            | "minecraft:dead_bush"
    ) && !is_liquid(name)
}

fn cave_air_state() -> BlockRuntimeId {
    let state = resolve_state("minecraft:cave_air", &Default::default());
    if block_name(state).is_some_and(|e| e.name == "minecraft:cave_air") {
        state
    } else {
        resolve_state("minecraft:air", &Default::default())
    }
}

fn spring(
    cfg: &SpringConfig,
    access: &mut FeatureAccess<'_>,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let valid = |p: (i32, i32, i32)| -> bool {
        let name = block_name(access.get(p.0, p.1, p.2))
            .map(|e| e.name.clone())
            .unwrap_or_default();
        let jname = crate::layer3_decoration::vanilla::ir::java_canonical_name(&name);
        cfg.valid_blocks.iter().any(|b| {
            let c = canonical(b);
            c == name || c == jname
        })
    };
    let above = (pos.0, pos.1 + 1, pos.2);
    if !valid(above) {
        return false;
    }
    let below = (pos.0, pos.1 - 1, pos.2);
    if cfg.requires_block_below && !valid(below) {
        return false;
    }
    let here = block_name(access.get(pos.0, pos.1, pos.2))
        .map(|e| e.name.clone())
        .unwrap_or_default();
    if here != "minecraft:air" && !valid(pos) {
        return false;
    }
    let mut rock = 0;
    let mut hole = 0;
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let p = (pos.0 + dx, pos.1, pos.2 + dz);
        if valid(p) {
            rock += 1;
        }
        if access.is_air(p.0, p.1, p.2) {
            hole += 1;
        }
    }
    if valid(below) {
        rock += 1;
    }
    if access.is_air(below.0, below.1, below.2) {
        hole += 1;
    }
    if rock == cfg.rock_count && hole == cfg.hole_count {
        access.set(pos.0, pos.1, pos.2, resolve_state(&state_id(&cfg.state), &Default::default()));
        let _ = tags;
        true
    } else {
        false
    }
}

fn state_id(provider: &StateProvider) -> String {
    match provider {
        StateProvider::Simple { id, .. } => id.clone(),
        _ => "minecraft:air".to_string(),
    }
}

// ---------------------------------------------------------------------------
// 简单方块 / 方块柱 / 多面生长
// ---------------------------------------------------------------------------

fn simple_block(
    to_place: &StateProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let state = to_place.get(rng, access, pos, tags);
    let Some(entry) = block_name(state) else {
        return false;
    };
    if !can_survive(&entry.name, access, pos, tags) {
        return false;
    }
    // 高海草：Bedrock 调色板用 `minecraft:seagrass` + `sea_grass_type=double_bot/double_top`，
    // 且要求上下两格均为水。
    if entry.name == "minecraft:tall_seagrass" {
        let above = (pos.0, pos.1 + 1, pos.2);
        let above_is_water = block_name(access.get(above.0, above.1, above.2))
            .is_some_and(|e| e.name == "minecraft:water");
        if !above_is_water {
            return false;
        }
        let mut bot_props = std::collections::BTreeMap::new();
        bot_props.insert("sea_grass_type".to_string(), "double_bot".to_string());
        let mut top_props = std::collections::BTreeMap::new();
        top_props.insert("sea_grass_type".to_string(), "double_top".to_string());
        access.set(pos.0, pos.1, pos.2, resolve_state("minecraft:seagrass", &bot_props));
        access.set(above.0, above.1, above.2, resolve_state("minecraft:seagrass", &top_props));
        return true;
    }
    // 双格高陆生植物：先检查上方为空气，再同步放置下半与上半（兼容 Bedrock `upper_block_bit` 与 Java `half`）。
    let double = matches!(
        entry.name.as_str(),
        "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
            | "minecraft:small_dripleaf"
    );
    if double {
        let above = (pos.0, pos.1 + 1, pos.2);
        if !access.is_air(above.0, above.1, above.2) {
            return false;
        }
        access.set(pos.0, pos.1, pos.2, state);
        let mut props = crate::layer3_decoration::vanilla::ir::state_map(&entry);
        if props.contains_key("upper_block_bit") {
            props.insert("upper_block_bit".to_string(), "1".to_string());
        } else {
            props.insert("half".to_string(), "upper".to_string());
        }
        let upper = resolve_state(&entry.name, &props);
        access.set(above.0, above.1, above.2, upper);
        return true;
    }
    access.set(pos.0, pos.1, pos.2, state);
    true
}

fn block_column(
    cfg: &BlockColumnConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let n_layers = cfg.layers.len();
    let mut heights = vec![0i32; n_layers];
    let mut total = 0i32;
    for (k, layer) in cfg.layers.iter().enumerate() {
        let h = layer.height.get(rng);
        heights[k] = h;
        total += h;
    }
    if total == 0 {
        return false;
    }
    let dir = cfg.direction;
    let mut probe = (pos.0 + dir[0], pos.1 + dir[1], pos.2 + dir[2]);
    let mut actual = 0;
    while actual < total {
        if !cfg.allowed_placement.test(access, probe, tags) {
            let mut excess = total - actual;
            let step: i32 = if cfg.prioritize_tip { 1 } else { -1 };
            let mut idx: i32 = if cfg.prioritize_tip { 0 } else { n_layers as i32 - 1 };
            let end: i32 = if cfg.prioritize_tip { n_layers as i32 } else { -1 };
            while idx != end && excess > 0 {
                let take = heights[idx as usize].min(excess);
                heights[idx as usize] -= take;
                excess -= take;
                idx += step;
            }
            break;
        }
        probe = (probe.0 + dir[0], probe.1 + dir[1], probe.2 + dir[2]);
        actual += 1;
    }
    let mut cursor = pos;
    for (k, &h) in heights.iter().enumerate() {
        if h <= 0 {
            continue;
        }
        let layer = &cfg.layers[k];
        for _ in 0..h {
            let state = layer.provider.get(rng, access, cursor, tags);
            access.set(cursor.0, cursor.1, cursor.2, state);
            cursor = (cursor.0 + dir[0], cursor.1 + dir[1], cursor.2 + dir[2]);
        }
    }
    true
}

/// 六个面：Up / Down / North / East / South / West（与原版 `BlockDirection` 一致）。
const FACES: [([i32; 3], &str); 6] = [
    ([0, 1, 0], "up"),
    ([0, -1, 0], "down"),
    ([0, 0, -1], "north"),
    ([1, 0, 0], "east"),
    ([0, 0, 1], "south"),
    ([-1, 0, 0], "west"),
];

fn multiface_growth(
    cfg: &MultifaceConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let _ = tags;
    let place_block = canonical(&cfg.block);
    let can_be_placed_on: Vec<String> = cfg.can_be_placed_on.iter().map(|b| canonical(b)).collect();
    if !is_air_or_water(access, pos) {
        return false;
    }
    let dirs = shuffled_valid_directions(cfg, rng);
    if place_growth_if_possible(
        access,
        rng,
        &place_block,
        &can_be_placed_on,
        pos,
        &dirs,
        cfg.chance_of_spreading,
    ) {
        return true;
    }
    for &search in &dirs {
        // 原版在检查相邻格是否为空气/水之前就先对 placement 方向洗牌（RNG 消费顺序对齐）。
        let placement = shuffled_valid_directions_except(cfg, rng, opposite(search));
        let cur = offset(pos, search);
        let cur_name = name_at(access, cur);
        if !is_air_or_water(access, cur) && cur_name != place_block {
            continue;
        }
        if place_growth_if_possible(
            access,
            rng,
            &place_block,
            &can_be_placed_on,
            cur,
            &placement,
            cfg.chance_of_spreading,
        ) {
            return true;
        }
    }
    false
}

#[inline]
fn offset(p: (i32, i32, i32), face: usize) -> (i32, i32, i32) {
    let d = FACES[face].0;
    (p.0 + d[0], p.1 + d[1], p.2 + d[2])
}

/// 面索引的对立面。
fn opposite(face: usize) -> usize {
    match face {
        0 => 1,
        1 => 0,
        2 => 4,
        4 => 2,
        3 => 5,
        _ => 3,
    }
}

fn face_axis(face: usize) -> u8 {
    match face {
        0 | 1 => 1, // Y
        2 | 4 => 2, // Z
        _ => 0,     // X
    }
}

fn is_air_or_water(access: &FeatureAccess<'_>, p: (i32, i32, i32)) -> bool {
    matches!(
        name_at(access, p).as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" | "minecraft:water"
    )
}

fn valid_directions(cfg: &MultifaceConfig) -> Vec<usize> {
    let mut dirs = Vec::with_capacity(6);
    if cfg.can_place_on_ceiling {
        dirs.push(0);
    }
    if cfg.can_place_on_floor {
        dirs.push(1);
    }
    if cfg.can_place_on_wall {
        // 原版 `horizontal_worldgen`：North, East, South, West
        dirs.extend([2, 3, 4, 5]);
    }
    dirs
}

fn shuffle(dirs: &mut [usize], rng: &mut ChunkRandom) {
    for i in (1..dirs.len()).rev() {
        let j = rng.next_i32_bound((i + 1) as i32) as usize;
        dirs.swap(i, j);
    }
}

fn shuffled_valid_directions(cfg: &MultifaceConfig, rng: &mut ChunkRandom) -> Vec<usize> {
    let mut dirs = valid_directions(cfg);
    shuffle(&mut dirs, rng);
    dirs
}

fn shuffled_valid_directions_except(
    cfg: &MultifaceConfig,
    rng: &mut ChunkRandom,
    exclude: usize,
) -> Vec<usize> {
    let mut dirs: Vec<usize> = valid_directions(cfg)
        .into_iter()
        .filter(|&d| d != exclude)
        .collect();
    shuffle(&mut dirs, rng);
    dirs
}

fn has_face(access: &FeatureAccess<'_>, p: (i32, i32, i32), block: &str, face: usize) -> bool {
    if name_at(access, p) != block {
        return false;
    }
    access.face_bits(p.0, p.1, p.2) & (1u8 << face) != 0
}

#[allow(clippy::too_many_arguments)]
fn place_growth_if_possible(
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    block: &str,
    can_be_placed_on: &[String],
    pos: (i32, i32, i32),
    placement_directions: &[usize],
    chance_of_spreading: f32,
) -> bool {
    for &face in placement_directions {
        let neighbor = offset(pos, face);
        let neighbor_name = name_at(access, neighbor);
        if !can_be_placed_on.iter().any(|b| *b == neighbor_name) {
            continue;
        }
        if !is_valid_state_for_placement(access, pos, block, face) {
            return false;
        }
        place_face(access, pos, block, face);
        if rng.next_f32() < chance_of_spreading {
            spread_from_face(access, rng, block, pos, face, chance_of_spreading);
        }
        return true;
    }
    false
}

fn is_valid_state_for_placement(
    access: &FeatureAccess<'_>,
    pos: (i32, i32, i32),
    block: &str,
    face: usize,
) -> bool {
    if has_face(access, pos, block, face) {
        return false;
    }
    let neighbor_name = name_at(access, offset(pos, face));
    is_support_face(&neighbor_name)
}

/// 能否作为「可贴附面」：需要完整实心方块（排除地衣/藤蔓等非满方块自身）。
fn is_support_face(name: &str) -> bool {
    if matches!(
        name,
        "minecraft:glow_lichen"
            | "minecraft:sculk_vein"
            | "minecraft:vine"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
            | "minecraft:moss_carpet"
            | "minecraft:pale_moss_carpet"
            | "minecraft:snow_layer"
            | "minecraft:cobweb"
            | "minecraft:rail"
            | "minecraft:wall_torch"
            | "minecraft:torch"
            | "minecraft:iron_chain"
            | "minecraft:chain"
            | "minecraft:spawner"
    ) || name.ends_with("_fence")
        || name.ends_with("_bars")
        || name.ends_with("_wall")
        || name.ends_with("_stairs")
        || name.ends_with("_slab")
    {
        return false;
    }
    is_solid(name)
}

fn can_spread_into(
    access: &FeatureAccess<'_>,
    pos: (i32, i32, i32),
    block: &str,
    face: usize,
) -> bool {
    let current = name_at(access, pos);
    let replaceable = matches!(
        current.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" | "minecraft:water"
    ) || current == block;
    replaceable && is_valid_state_for_placement(access, pos, block, face)
}

fn place_face(access: &mut FeatureAccess<'_>, pos: (i32, i32, i32), block: &str, face: usize) {
    let current_name = name_at(access, pos);
    if current_name == "minecraft:water" {
        access.add_face_bit(pos.0, pos.1, pos.2, 6);
    }
    access.add_face_bit(pos.0, pos.1, pos.2, face as u8);
    let bits = access.face_bits(pos.0, pos.1, pos.2);
    let up = (bits & (1 << 0)) != 0;
    let down = (bits & (1 << 1)) != 0;
    let north = (bits & (1 << 2)) != 0;
    let east = (bits & (1 << 3)) != 0;
    let south = (bits & (1 << 4)) != 0;
    let west = (bits & (1 << 5)) != 0;
    let waterlogged = (bits & (1 << 6)) != 0;

    // Bedrock 调色板优先：使用 `multi_face_direction_bits` (Down=1, Up=2, South=4, West=8, North=16, East=32)。
    let bedrock_mask: i32 = i32::from(down)
        | (i32::from(up) << 1)
        | (i32::from(south) << 2)
        | (i32::from(west) << 3)
        | (i32::from(north) << 4)
        | (i32::from(east) << 5);
    let dict = sc_world::block_dictionary::BlockStateDictionary::global();
    let bedrock_str = bedrock_mask.to_string();
    if let Some(h) = dict.find_hash_by_state(block, "multi_face_direction_bits", &bedrock_str) {
        access.set(pos.0, pos.1, pos.2, BlockRuntimeId(h));
        return;
    }

    let mut props = std::collections::BTreeMap::new();
    props.insert("down".to_string(), down.to_string());
    props.insert("east".to_string(), east.to_string());
    props.insert("north".to_string(), north.to_string());
    props.insert("south".to_string(), south.to_string());
    props.insert("up".to_string(), up.to_string());
    props.insert("waterlogged".to_string(), waterlogged.to_string());
    props.insert("west".to_string(), west.to_string());
    access.set(pos.0, pos.1, pos.2, resolve_state(block, &props));
}

fn spread_from_face(
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    block: &str,
    pos: (i32, i32, i32),
    starting_face: usize,
    chance_of_spreading: f32,
) {
    // 原版：Down, Up, North, South, West, East
    let mut dirs = [1usize, 0, 2, 4, 5, 3];
    for i in (1..dirs.len()).rev() {
        let j = rng.next_i32_bound((i + 1) as i32) as usize;
        dirs.swap(i, j);
    }
    for spread in dirs {
        if face_axis(spread) == face_axis(starting_face) {
            continue;
        }
        if has_face(access, pos, block, spread) {
            continue;
        }
        let step = offset(pos, spread);
        let candidates = [
            (pos, spread),
            (step, starting_face),
            (offset(step, starting_face), opposite(spread)),
        ];
        for (target, face) in candidates {
            if can_spread_into(access, target, block, face) {
                place_face(access, target, block, face);
                let _ = chance_of_spreading;
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 水下岩浆 / 顶层冻结
// ---------------------------------------------------------------------------

fn underwater_magma(
    cfg: &UnderwaterMagmaConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    pos: (i32, i32, i32),
) -> bool {
    let Some(floor_y) = floor_of_water(access, pos, cfg.floor_search_range) else {
        return false;
    };
    let mut placed = 0;
    let r = cfg.placement_radius_around_floor;
    for dy in -r..=r {
        for dz in -r..=r {
            for dx in -r..=r {
                if rng.next_f32() >= cfg.placement_probability_per_valid_position {
                    continue;
                }
                let p = (pos.0 + dx, floor_y + dy, pos.2 + dz);
                if !valid_magma_placement(access, p) {
                    continue;
                }
                access.set(p.0, p.1, p.2, resolve_state("minecraft:magma", &Default::default()));
                placed += 1;
            }
        }
    }
    placed > 0
}

fn floor_of_water(
    access: &FeatureAccess<'_>,
    origin: (i32, i32, i32),
    range: i32,
) -> Option<i32> {
    let is_water = |y: i32| {
        block_name(access.get(origin.0, y, origin.2))
            .is_some_and(|e| e.name == "minecraft:water")
    };
    if !is_water(origin.1) {
        return None;
    }
    let mut y = origin.1;
    for _ in 1..range {
        if !is_water(y) {
            break;
        }
        y -= 1;
    }
    (!is_water(y)).then_some(y)
}

fn valid_magma_placement(access: &FeatureAccess<'_>, p: (i32, i32, i32)) -> bool {
    let name = |x: i32, y: i32, z: i32| {
        block_name(access.get(x, y, z))
            .map(|e| e.name.clone())
            .unwrap_or_default()
    };
    let here = name(p.0, p.1, p.2);
    if here == "minecraft:water" || here == "minecraft:air" {
        return false;
    }
    let below = name(p.0, p.1 - 1, p.2);
    if below == "minecraft:water" || below == "minecraft:air" {
        return false;
    }
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let n = name(p.0 + dx, p.1, p.2 + dz);
        if n == "minecraft:water" || n == "minecraft:air" {
            return false;
        }
    }
    true
}

fn freeze_top_layer(
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    origin: (i32, i32, i32),
) -> bool {
    let _ = rng;
    for dx in 0..16 {
        for dz in 0..16 {
            let x = origin.0 + dx;
            let z = origin.2 + dz;
            let top = access.surface_y(x, z) + 1;
            let below_y = top - 1;
            let below = block_name(access.get(x, below_y, z))
                .map(|e| e.name.clone())
                .unwrap_or_default();
            let biome_id = access.biome_id(x, top, z);
            let cold = ctx.cold_biomes.contains(&biome_id);
            if cold && below == "minecraft:water" {
                access.set(x, below_y, z, resolve_state("minecraft:ice", &Default::default()));
                continue;
            }
            if cold {
                let top_name = block_name(access.get(x, top, z))
                    .map(|e| e.name.clone())
                    .unwrap_or_default();
                if (top_name == "minecraft:air" || top_name == "minecraft:cave_air")
                    && below != "minecraft:air"
                    && below != "minecraft:water"
                {
                    access.set(x, top, z, resolve_state("minecraft:snow_layer", &Default::default()));
                    if below == "minecraft:grass_block" {
                        access.set(
                            x,
                            below_y,
                            z,
                            resolve_state(
                                "minecraft:grass_block",
                                &std::collections::BTreeMap::from([(
                                    "snowy".to_string(),
                                    "true".to_string(),
                                )]),
                            ),
                        );
                    }
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// 倒木
// ---------------------------------------------------------------------------

fn fallen_tree(
    cfg: &crate::layer3_decoration::vanilla::ir::FallenTreeConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let Some(provider) = cfg.trunk_provider.clone() else {
        return false;
    };
    let length = cfg.log_length.as_ref().map(|p| p.get(rng)).unwrap_or(4);
    let mut y = pos.1;
    while y > access.min_y() && access.is_air(pos.0, y - 1, pos.2) {
        y -= 1;
    }
    if !access.is_air(pos.0, y + 1, pos.2) {
        return false;
    }
    let dir = match rng.next_i32_bound(4) {
        0 => (1, 0),
        1 => (-1, 0),
        2 => (0, 1),
        _ => (0, -1),
    };
    let mut logs = Vec::new();
    for i in 0..length {
        let p = (pos.0 + dir.0 * i, y + 1, pos.2 + dir.1 * i);
        if !access.is_air(p.0, p.1, p.2) {
            break;
        }
        let state = provider.get(rng, access, p, tags);
        access.set(p.0, p.1, p.2, state);
        logs.push(p);
    }
    if logs.is_empty() {
        return false;
    }
    let mut any = true;
    for decorator in &cfg.log_decorators {
        any |= apply_fallen_decorator(decorator, access, rng, tags, &logs);
    }
    any
}

fn apply_fallen_decorator(
    decorator: &crate::layer3_decoration::vanilla::ir::TreeDecorator,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    logs: &[(i32, i32, i32)],
) -> bool {
    match decorator {
        crate::layer3_decoration::vanilla::ir::TreeDecorator::AttachedToLogs {
            provider,
            probability,
            directions,
        } => {
            let mut any = false;
            for &p in logs {
                if rng.next_f32() >= *probability {
                    continue;
                }
                for d in directions {
                    let q = (p.0 + d[0], p.1 + d[1], p.2 + d[2]);
                    if access.is_air(q.0, q.1, q.2) {
                        let state = provider.get(rng, access, q, tags);
                        access.set(q.0, q.1, q.2, state);
                        any = true;
                        break;
                    }
                }
            }
            any
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 扩展原版特征：方块堆 / 苔石块 / 竹子 / 藤蔓 / 巨型蘑菇 / 植被斑块 /
// 下界替换团 / 熔岩三角洲 / 萤石簇 / 末地岛 / 紫颂树
// ---------------------------------------------------------------------------

fn block_pile(
    provider: &StateProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    if pos.1 < access.min_y() + 5 {
        return false;
    }
    let rx = 2 + rng.next_i32_bound(2);
    let rz = 2 + rng.next_i32_bound(2);
    let mut any = false;
    for dx in -rx..=rx {
        for dz in -rz..=rz {
            for dy in 0..=1 {
                let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let dist = dx * dx + dz * dz;
                let place = if dist <= (rng.next_f32() * 10.0 - rng.next_f32() * 6.0) as i32 {
                    true
                } else {
                    rng.next_f32() < 0.031
                };
                if !place {
                    continue;
                }
                if access.is_air(p.0, p.1, p.2) && !access.is_air(p.0, p.1 - 1, p.2) {
                    let b = provider.get(rng, access, p, tags);
                    access.set(p.0, p.1, p.2, b);
                    any = true;
                }
            }
        }
    }
    any
}

fn block_blob(
    state_provider: &StateProvider,
    can_place_on: &BlockPredicate,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let mut y = pos.1;
    while y > access.min_y() + 3 {
        if !access.is_air(pos.0, y - 1, pos.2)
            && can_place_on.test(access, (pos.0, y - 1, pos.2), tags)
        {
            break;
        }
        y -= 1;
    }
    if y <= access.min_y() + 3 {
        return false;
    }
    let mut cur = (pos.0, y, pos.2);
    let block = state_provider.get(rng, access, cur, tags);
    for _ in 0..3 {
        let rx = rng.next_i32_bound(2);
        let ry = rng.next_i32_bound(2);
        let rz = rng.next_i32_bound(2);
        let rad = (rx + ry + rz) as f32 * 0.333 + 0.5;
        let rad_sq = rad * rad;
        for dx in -rx..=rx {
            for dy in -ry..=ry {
                for dz in -rz..=rz {
                    if (dx * dx + dy * dy + dz * dz) as f32 <= rad_sq {
                        access.set(cur.0 + dx, cur.1 + dy, cur.2 + dz, block);
                    }
                }
            }
        }
        cur = (
            cur.0 - 1 + rng.next_i32_bound(2),
            cur.1 - rng.next_i32_bound(2),
            cur.2 - 1 + rng.next_i32_bound(2),
        );
    }
    true
}

fn bamboo(
    probability: f32,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    if !access.is_air(pos.0, pos.1, pos.2) {
        return false;
    }
    if !can_survive("minecraft:bamboo", access, pos, tags) {
        return false;
    }
    let height = rng.next_i32_bound(12) + 5;
    if rng.next_f32() < probability {
        let r = rng.next_i32_bound(4) + 1;
        let podzol = resolve_state("minecraft:podzol", &Default::default());
        for xx in (pos.0 - r)..=(pos.0 + r) {
            for zz in (pos.2 - r)..=(pos.2 + r) {
                let xd = xx - pos.0;
                let zd = zz - pos.2;
                if xd * xd + zd * zd <= r * r {
                    let sy = access.surface_y(xx, zz);
                    let below = (xx, sy, zz);
                    let bn = name_at(access, below);
                    if tags.contains("minecraft:beneath_bamboo_podzol_replaceable", &bn)
                        || tags.contains("minecraft:dirt", &bn)
                    {
                        access.set(below.0, below.1, below.2, podzol);
                    }
                }
            }
        }
    }
    let make_bamboo = |age: &str, leaves: &str, stage: &str| {
        let mut p = std::collections::BTreeMap::new();
        p.insert("age".to_string(), age.to_string());
        p.insert("leaves".to_string(), leaves.to_string());
        p.insert("stage".to_string(), stage.to_string());
        resolve_state("minecraft:bamboo", &p)
    };
    let trunk_state = make_bamboo("1", "none", "0");
    let mut cur_y = pos.1;
    for _ in 0..height {
        if access.is_air(pos.0, cur_y, pos.2) {
            access.set(pos.0, cur_y, pos.2, trunk_state);
            cur_y += 1;
        } else {
            break;
        }
    }
    if cur_y - pos.1 >= 3 {
        access.set(pos.0, cur_y, pos.2, make_bamboo("1", "large", "1"));
        access.set(pos.0, cur_y - 1, pos.2, make_bamboo("1", "large", "0"));
        access.set(pos.0, cur_y - 2, pos.2, make_bamboo("1", "small", "0"));
    }
    true
}

fn vines(access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, pos: (i32, i32, i32)) -> bool {
    if !access.is_air(pos.0, pos.1, pos.2) {
        return false;
    }
    let _ = rng;
    // BlockDirection::all() order excluding Down: Up, North, South, West, East
    for (dx, dy, dz, prop) in [
        (0, 1, 0, "up"),
        (0, 0, -1, "north"),
        (0, 0, 1, "south"),
        (-1, 0, 0, "west"),
        (1, 0, 0, "east"),
    ] {
        let n = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
        let n_name = name_at(access, n);
        if is_full_cube_for_vine(n_name.as_str()) {
            let mut props = std::collections::BTreeMap::new();
            props.insert(prop.to_string(), "true".to_string());
            let vine = resolve_state("minecraft:vine", &props);
            access.set(pos.0, pos.1, pos.2, vine);
            return true;
        }
    }
    false
}

fn is_full_cube_for_vine(name: &str) -> bool {
    if name.is_empty()
        || matches!(
            name,
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:water"
                | "minecraft:lava"
                | "minecraft:vine"
                | "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:dead_bush"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
                | "minecraft:kelp"
                | "minecraft:kelp_plant"
                | "minecraft:bamboo"
                | "minecraft:bamboo_sapling"
                | "minecraft:sugar_cane"
                | "minecraft:cocoa"
                | "minecraft:leaf_litter"
                | "minecraft:wildflowers"
                | "minecraft:pink_petals"
                | "minecraft:glow_lichen"
                | "minecraft:moss_carpet"
                | "minecraft:snow"
                | "minecraft:brown_mushroom"
                | "minecraft:red_mushroom"
        )
        || name.ends_with("_sapling")
        || name.ends_with("_tulip")
        || name.ends_with("_bush")
        || matches!(
            name,
            "minecraft:dandelion"
                | "minecraft:poppy"
                | "minecraft:blue_orchid"
                | "minecraft:allium"
                | "minecraft:azure_bluet"
                | "minecraft:oxeye_daisy"
                | "minecraft:cornflower"
                | "minecraft:lily_of_the_valley"
                | "minecraft:sunflower"
                | "minecraft:lilac"
                | "minecraft:rose_bush"
                | "minecraft:peony"
        )
    {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn huge_mushroom(
    is_red: bool,
    cap_provider: &StateProvider,
    stem_provider: &StateProvider,
    foliage_radius: i32,
    can_place_on: &BlockPredicate,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let mut height = rng.next_i32_bound(3) + 4;
    if rng.next_i32_bound(12) == 0 {
        height *= 2;
    }
    if pos.1 < access.min_y() + 1 || pos.1 + height + 1 > access.max_y() {
        return false;
    }
    if !can_place_on.test(access, (pos.0, pos.1 - 1, pos.2), tags) {
        return false;
    }
    for dy in 0..=height {
        let r = if dy <= 3 { 0 } else { foliage_radius };
        for dx in -r..=r {
            for dz in -r..=r {
                let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let n = name_at(access, p);
                if n != "minecraft:air"
                    && n != "minecraft:cave_air"
                    && !tags.contains("minecraft:leaves", &n)
                {
                    return false;
                }
            }
        }
    }
    let stem = stem_provider.get(rng, access, pos, tags);
    for dy in 0..height {
        access.set(pos.0, pos.1 + dy, pos.2, stem);
    }
    let cap = cap_provider.get(rng, access, pos, tags);
    if is_red {
        for dy in (height - 3)..=height {
            let r = if dy < height { foliage_radius } else { foliage_radius - 1 };
            for dx in -r..=r {
                for dz in -r..=r {
                    let is_edge = dx.abs() == r || dz.abs() == r;
                    if dy < height && !is_edge {
                        continue;
                    }
                    if dx.abs() == r && dz.abs() == r {
                        continue;
                    }
                    let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                    if access.is_air(p.0, p.1, p.2) {
                        access.set(p.0, p.1, p.2, cap);
                    }
                }
            }
        }
    } else {
        let r = foliage_radius;
        for dx in -r..=r {
            for dz in -r..=r {
                if dx.abs() == r && dz.abs() == r {
                    continue;
                }
                let p = (pos.0 + dx, pos.1 + height, pos.2 + dz);
                if access.is_air(p.0, p.1, p.2) {
                    access.set(p.0, p.1, p.2, cap);
                }
            }
        }
    }
    true
}

fn vegetation_patch(
    cfg: &VegetationPatchConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    pos: (i32, i32, i32),
) -> bool {
    let tags = ctx.tags;
    let rx = cfg.xz_radius.get(rng) + 1;
    let rz = cfg.xz_radius.get(rng) + 1;
    let dir_y = if cfg.ceiling { 1 } else { -1 };
    let replaceable_tag = cfg.replaceable.trim_start_matches('#');
    let mut surface_positions = Vec::new();
    let water = resolve_state("minecraft:water", &Default::default());

    for dx in -rx..=rx {
        for dz in -rz..=rz {
            let edge_x = dx.abs() == rx;
            let edge_z = dz.abs() == rz;
            if edge_x && edge_z {
                continue;
            }
            if (edge_x || edge_z)
                && (cfg.extra_edge_column_chance == 0.0
                    || rng.next_f32() > cfg.extra_edge_column_chance)
            {
                continue;
            }
            let mut y = pos.1;
            let mut found = None;
            for _ in 0..cfg.vertical_range {
                let cur = (pos.0 + dx, y, pos.2 + dz);
                let next = (pos.0 + dx, y + dir_y, pos.2 + dz);
                let cur_air = access.is_air(cur.0, cur.1, cur.2);
                let next_name = name_at(access, next);
                if cur_air && tags.contains(replaceable_tag, &next_name) {
                    found = Some(next);
                    break;
                }
                y += dir_y;
            }
            if let Some(ground) = found {
                let mut depth = cfg.depth.get(rng);
                if cfg.extra_bottom_block_chance > 0.0
                    && rng.next_f32() < cfg.extra_bottom_block_chance
                {
                    depth += 1;
                }
                for d in 0..depth {
                    let gp = (ground.0, ground.1 + dir_y * d, ground.2);
                    let gn = name_at(access, gp);
                    if !tags.contains(replaceable_tag, &gn) {
                        break;
                    }
                    let b = if cfg.waterlogged && d == 0 && !edge_x && !edge_z {
                        water
                    } else {
                        cfg.ground_state.get(rng, access, gp, tags)
                    };
                    access.set(gp.0, gp.1, gp.2, b);
                }
                surface_positions.push(ground);
            }
        }
    }

    if surface_positions.is_empty() {
        return false;
    }
    let veg_name = cfg
        .vegetation_feature
        .name
        .as_deref()
        .unwrap_or(feature_name);
    for gp in surface_positions {
        if cfg.vegetation_chance > 0.0 && rng.next_f32() < cfg.vegetation_chance {
            let vp = (gp.0, gp.1 - dir_y, gp.2);
            placement::run_placed(&cfg.vegetation_feature, access, rng, ctx, veg_name, vp);
        }
    }
    true
}

fn replace_blobs(
    state_provider: &StateProvider,
    target: &str,
    radius: &IntProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let target_name = canonical(target);
    let mut y = pos.1;
    while y > access.min_y() + 1 {
        if name_at(access, (pos.0, y, pos.2)) == target_name {
            break;
        }
        y -= 1;
    }
    if y <= access.min_y() + 1 {
        return false;
    }
    let rx = radius.get(rng);
    let ry = radius.get(rng);
    let rz = radius.get(rng);
    let max_r = rx.max(ry).max(rz);
    let mut any = false;
    let state = state_provider.get(rng, access, (pos.0, y, pos.2), tags);
    for dx in -rx..=rx {
        for dy in -ry..=ry {
            for dz in -rz..=rz {
                if dx.abs() + dy.abs() + dz.abs() > max_r {
                    continue;
                }
                let p = (pos.0 + dx, y + dy, pos.2 + dz);
                if name_at(access, p) == target_name {
                    access.set(p.0, p.1, p.2, state);
                    any = true;
                }
            }
        }
    }
    any
}

fn iterate_outwards(
    center: (i32, i32, i32),
    range_x: i32,
    range_y: i32,
    range_z: i32,
) -> Vec<(i32, i32, i32)> {
    let max_dist = range_x + range_y + range_z;
    let mut out = Vec::new();
    for dist in 0..=max_dist {
        let limit_x = range_x.min(dist);
        for dx in -limit_x..=limit_x {
            let limit_y = range_y.min(dist - dx.abs());
            for dy in -limit_y..=limit_y {
                let dz = dist - dx.abs() - dy.abs();
                if dz <= range_z {
                    out.push((center.0 + dx, center.1 + dy, center.2 + dz));
                    if dz != 0 {
                        out.push((center.0 + dx, center.1 + dy, center.2 - dz));
                    }
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn delta_feature(
    contents_provider: &StateProvider,
    rim_provider: &StateProvider,
    size: &IntProvider,
    rim_size: &IntProvider,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let spawn_rim = rng.next_f64() < 0.9;
    let rim_x = if spawn_rim { rim_size.get(rng) } else { 0 };
    let rim_z = if spawn_rim { rim_size.get(rng) } else { 0 };
    let has_rim = spawn_rim && rim_x != 0 && rim_z != 0;
    let radius_x = size.get(rng);
    let radius_z = size.get(rng);
    let radius_limit = radius_x.max(radius_z);
    let contents = contents_provider.get(rng, access, pos, tags);
    let rim = rim_provider.get(rng, access, pos, tags);
    let contents_name = block_name(contents).map(|e| e.name.clone()).unwrap_or_default();

    let is_clear = |access: &FeatureAccess<'_>, p: (i32, i32, i32)| -> bool {
        let cur = name_at(access, p);
        if cur == contents_name {
            return false;
        }
        if matches!(
            cur.as_str(),
            "minecraft:bedrock"
                | "minecraft:nether_bricks"
                | "minecraft:nether_brick_fence"
                | "minecraft:nether_brick_stairs"
                | "minecraft:nether_wart"
                | "minecraft:chest"
                | "minecraft:spawner"
                | "minecraft:mob_spawner"
        ) {
            return false;
        }
        for (dx, dy, dz) in [
            (0, -1, 0),
            (0, 1, 0),
            (0, 0, -1),
            (0, 0, 1),
            (-1, 0, 0),
            (1, 0, 0),
        ] {
            let nb = name_at(access, (p.0 + dx, p.1 + dy, p.2 + dz));
            let nb_air = matches!(nb.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air");
            let is_up = dy == 1;
            if (nb_air && !is_up) || (!nb_air && is_up) {
                return false;
            }
        }
        true
    };

    let mut any = false;
    for p in iterate_outwards(pos, radius_x, 0, radius_z) {
        if (p.0 - pos.0).abs() + (p.1 - pos.1).abs() + (p.2 - pos.2).abs() > radius_limit {
            break;
        }
        if is_clear(access, p) {
            if has_rim {
                any = true;
                access.set(p.0, p.1, p.2, rim);
            }
            let offset_p = (p.0 + rim_x, p.1, p.2 + rim_z);
            if is_clear(access, offset_p) {
                any = true;
                access.set(offset_p.0, offset_p.1, offset_p.2, contents);
            }
        }
    }
    any
}

fn random_neighbor_spread(
    cfg: &RandomNeighborSpreadConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let origin_block = cfg.block.get(rng, access, pos, tags);
    access.set(pos.0, pos.1, pos.2, origin_block);
    let accepted: Vec<String> = cfg.accepted_neighbors.iter().map(|s| canonical(s)).collect();
    for _ in 0..cfg.attempts {
        let dx = cfg.xz_offset.get(rng);
        let dy = cfg.y_offset.get(rng);
        let dz = cfg.xz_offset.get(rng);
        let p = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
        if !cfg.can_replace.test(access, p, tags) {
            continue;
        }
        let mut count = 0;
        for (nx, ny, nz) in [
            (0, -1, 0),
            (0, 1, 0),
            (0, 0, -1),
            (0, 0, 1),
            (-1, 0, 0),
            (1, 0, 0),
        ] {
            let nb = name_at(access, (p.0 + nx, p.1 + ny, p.2 + nz));
            if accepted.iter().any(|a| a == &nb) {
                count += 1;
                if count > 1 {
                    break;
                }
            }
        }
        if count == 1 {
            let state = cfg.block.get(rng, access, p, tags);
            access.set(p.0, p.1, p.2, state);
        }
    }
    true
}

fn end_island(access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, pos: (i32, i32, i32)) -> bool {
    let mut f = (rng.next_i32_bound(3) + 4) as f32;
    let end_stone = resolve_state("minecraft:end_stone", &Default::default());
    let mut y = 0;
    while f > 0.5 {
        let r = f.ceil() as i32;
        for dx in -r..=r {
            for dz in -r..=r {
                if ((dx * dx + dz * dz) as f32) <= (f + 1.0) * (f + 1.0) {
                    access.set(pos.0 + dx, pos.1 + y, pos.2 + dz, end_stone);
                }
            }
        }
        f -= rng.next_i32_bound(2) as f32 + 0.5;
        y -= 1;
    }
    true
}

fn chorus_plant(access: &mut FeatureAccess<'_>, rng: &mut ChunkRandom, pos: (i32, i32, i32)) -> bool {
    if !access.is_air(pos.0, pos.1, pos.2)
        || name_at(access, (pos.0, pos.1 - 1, pos.2)) != "minecraft:end_stone"
    {
        return false;
    }
    let plant = resolve_state("minecraft:chorus_plant", &Default::default());
    let flower = resolve_state("minecraft:chorus_flower", &Default::default());
    access.set(pos.0, pos.1, pos.2, plant);
    grow_chorus_branch(access, rng, pos, pos, 8, 0, plant, flower);
    true
}

#[allow(clippy::too_many_arguments)]
fn grow_chorus_branch(
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    cur: (i32, i32, i32),
    origin: (i32, i32, i32),
    max_horiz: i32,
    depth: i32,
    plant: BlockRuntimeId,
    flower: BlockRuntimeId,
) {
    let mut height = rng.next_i32_bound(4) + 1;
    if depth == 0 {
        height += 1;
    }
    for i in 0..height {
        let p = (cur.0, cur.1 + i + 1, cur.2);
        if !access.is_air(p.0, p.1, p.2) {
            return;
        }
        access.set(p.0, p.1, p.2, plant);
    }
    let top = (cur.0, cur.1 + height, cur.2);
    let mut branched = false;
    if depth < 4 {
        let mut branches = rng.next_i32_bound(4);
        if depth == 0 {
            branches += 1;
        }
        const DIRS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
        for _ in 0..branches {
            let (dx, dz) = DIRS[rng.next_i32_bound(4) as usize];
            let bp = (top.0 + dx, top.1, top.2 + dz);
            if (bp.0 - origin.0).abs() < max_horiz
                && (bp.2 - origin.2).abs() < max_horiz
                && access.is_air(bp.0, bp.1, bp.2)
                && access.is_air(bp.0, bp.1 - 1, bp.2)
            {
                access.set(bp.0, bp.1, bp.2, plant);
                grow_chorus_branch(access, rng, bp, origin, max_horiz, depth + 1, plant, flower);
                branched = true;
            }
        }
    }
    if !branched {
        access.set(top.0, top.1 + 1, top.2, flower);
    }
}

fn canonical(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}
