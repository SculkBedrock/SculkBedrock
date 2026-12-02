//! 放置修饰器求值（PumpkinMC `generate_with_modifiers` 零分配洁净室移植）。
//!
//! 递归顺序与 RNG 消费顺序严格对齐：每个修饰器直接驱动下一层修饰器递归，
//! 避免为每个单点/计数修饰器分配临时堆 `Vec`。条件型修饰器只做布尔筛选
//! （`rarity_filter` 除外，它会先消耗一次随机）。

use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::features;
use crate::layer3_decoration::vanilla::ir::{
    block_flags, BlockPredicate, IntProvider, Modifier, PlacedFeature, BLOCK_FLAG_AIR,
    BLOCK_FLAG_BEDROCK, BLOCK_FLAG_FLUID,
};
use crate::layer3_decoration::vanilla::RunCtx;
use crate::random::ChunkRandom;

/// 执行一个 placed feature：先跑修饰器链，命中位置后调用特征本体。
pub fn run_placed(
    placed: &PlacedFeature,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    origin: (i32, i32, i32),
) -> bool {
    generate_with_modifiers(placed, access, rng, ctx, feature_name, 0, origin)
}

fn generate_with_modifiers(
    placed: &PlacedFeature,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    index: usize,
    pos: (i32, i32, i32),
) -> bool {
    if index == placed.placement.len() {
        return features::execute(&placed.feature, access, rng, ctx, feature_name, pos);
    }
    let next_idx = index + 1;
    match &placed.placement[index] {
        Modifier::Count(provider) => {
            let n = provider.get(rng).max(0) as usize;
            let mut any = false;
            for _ in 0..n {
                if generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos) {
                    any = true;
                }
            }
            any
        }
        Modifier::CountOnEveryLayer(provider) => {
            let positions = count_on_every_layer(provider, access, rng, ctx.tags, pos);
            let mut any = false;
            for next in positions {
                if generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, next) {
                    any = true;
                }
            }
            any
        }
        Modifier::InSquare => {
            let x = pos.0 + rng.next_i32_bound(16);
            let z = pos.2 + rng.next_i32_bound(16);
            generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, (x, pos.1, z))
        }
        Modifier::Heightmap(kind) => {
            let top = kind.top_exclusive(access, ctx.tags, pos.0, pos.2);
            if top > ctx.min_y {
                generate_with_modifiers(
                    placed,
                    access,
                    rng,
                    ctx,
                    feature_name,
                    next_idx,
                    (pos.0, top, pos.2),
                )
            } else {
                false
            }
        }
        Modifier::HeightRange(provider) => {
            let y = provider.get(rng, ctx.min_y, ctx.height);
            generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, (pos.0, y, pos.2))
        }
        Modifier::RandomOffset { xz, y } => {
            let dx = xz.get(rng);
            let dy = y.get(rng);
            let dz = xz.get(rng);
            generate_with_modifiers(
                placed,
                access,
                rng,
                ctx,
                feature_name,
                next_idx,
                (pos.0 + dx, pos.1 + dy, pos.2 + dz),
            )
        }
        Modifier::Offset { x, y, z } => {
            let dx = x.get(rng);
            let dy = y.get(rng);
            let dz = z.get(rng);
            generate_with_modifiers(
                placed,
                access,
                rng,
                ctx,
                feature_name,
                next_idx,
                (pos.0 + dx, pos.1 + dy, pos.2 + dz),
            )
        }
        Modifier::Rarity(chance) => {
            if rng.next_f32() < 1.0 / *chance as f32 {
                generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos)
            } else {
                false
            }
        }
        Modifier::Biome => {
            let biome = ctx.biome_name_at(access, pos);
            if !biome.is_empty() && ctx.biome_has_feature(biome, feature_name) {
                generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos)
            } else {
                false
            }
        }
        Modifier::SurfaceWaterDepth(max) => {
            let top = access.surface_y(pos.0, pos.2) + 1;
            let floor = access.ocean_floor_y(pos.0, pos.2, ctx.tags) + 1;
            if top - floor <= *max {
                generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos)
            } else {
                false
            }
        }
        Modifier::SurfaceRelativeThreshold { heightmap, min, max } => {
            let y = heightmap.top_exclusive(access, ctx.tags, pos.0, pos.2);
            let lo = min.map_or(i32::MIN, |m| y.saturating_add(m));
            let hi = max.map_or(i32::MAX, |m| y.saturating_add(m));
            if lo <= pos.1 && pos.1 <= hi {
                generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos)
            } else {
                false
            }
        }
        Modifier::BlockPredicate(pred) => {
            if pred.test(access, pos, ctx.tags) {
                generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos)
            } else {
                false
            }
        }
        Modifier::EnvironmentScan {
            direction,
            target,
            allowed,
            max_steps,
        } => {
            if let Some(found) =
                environment_scan(*direction, target, allowed.as_ref(), *max_steps, access, ctx, pos)
            {
                generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, found)
            } else {
                false
            }
        }
        Modifier::Fixed(list) => {
            let mut any = false;
            for p in list {
                let next = (pos.0 + p.0, pos.1 + p.1, pos.2 + p.2);
                if generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, next) {
                    any = true;
                }
            }
            any
        }
        Modifier::NoiseBasedCount {
            ratio,
            factor,
            offset,
        } => {
            let noise = crate::noise::simplex::foliage_noise().sample(
                pos.0 as f64 / *factor,
                pos.2 as f64 / *factor,
                false,
            );
            let n = ((noise + *offset) * *ratio as f64).ceil() as i32;
            let mut any = false;
            for _ in 0..n.max(0) {
                if generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos) {
                    any = true;
                }
            }
            any
        }
        Modifier::NoiseThresholdCount {
            noise_level,
            below,
            above,
        } => {
            let noise = crate::noise::simplex::foliage_noise().sample(
                pos.0 as f64 / 200.0,
                pos.2 as f64 / 200.0,
                false,
            );
            let n = if noise < *noise_level { *below } else { *above };
            let mut any = false;
            for _ in 0..n.max(0) {
                if generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos) {
                    any = true;
                }
            }
            any
        }
        Modifier::Unsupported => {
            generate_with_modifiers(placed, access, rng, ctx, feature_name, next_idx, pos)
        }
    }
}

fn environment_scan(
    direction: [i32; 3],
    target: &BlockPredicate,
    allowed: Option<&BlockPredicate>,
    max_steps: i32,
    access: &FeatureAccess<'_>,
    ctx: &RunCtx<'_>,
    pos: (i32, i32, i32),
) -> Option<(i32, i32, i32)> {
    let allowed_ok = |p: (i32, i32, i32)| allowed.is_none_or(|a| a.test(access, p, ctx.tags));
    if !allowed_ok(pos) {
        return None;
    }
    let mut p = pos;
    for _ in 0..max_steps {
        if target.test(access, p, ctx.tags) {
            return Some(p);
        }
        p = (p.0 + direction[0], p.1 + direction[1], p.2 + direction[2]);
        if access.out_of_height(p.1) {
            return None;
        }
        if !allowed_ok(p) {
            break;
        }
    }
    if target.test(access, p, ctx.tags) {
        Some(p)
    } else {
        None
    }
}

/// 原版 `count_on_every_layer`：按层自下而上找可生成点。
fn count_on_every_layer(
    provider: &IntProvider,
    access: &FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &crate::layer3_decoration::vanilla::ir::BlockTags,
    pos: (i32, i32, i32),
) -> Vec<(i32, i32, i32)> {
    let mut out = Vec::new();
    let mut target_layer = 0;
    loop {
        let mut any = false;
        let n = provider.get(rng).max(0);
        for _ in 0..n {
            let x = rng.next_i32_bound(16) + pos.0;
            let z = rng.next_i32_bound(16) + pos.2;
            let top = access.motion_blocking_y(x, z, false, tags) + 1;
            match find_pos(access, tags, x, top, z, target_layer) {
                Some(y) => {
                    out.push((x, y, z));
                    any = true;
                }
                None => continue,
            }
        }
        target_layer += 1;
        if !any {
            break;
        }
    }
    out
}

fn find_pos(
    access: &FeatureAccess<'_>,
    tags: &crate::layer3_decoration::vanilla::ir::BlockTags,
    x: i32,
    top: i32,
    z: i32,
    target_y: i32,
) -> Option<i32> {
    let mut found = 0;
    let mut current = access.get(x, top, z);
    let mut y = top;
    while y > access.min_y() {
        y -= 1;
        let next = access.get(x, y, z);
        let next_flags = block_flags(next, tags);
        let cur_flags = block_flags(current, tags);
        let next_spawn = (next_flags & (BLOCK_FLAG_AIR | BLOCK_FLAG_FLUID)) != 0;
        let current_spawn = (cur_flags & (BLOCK_FLAG_AIR | BLOCK_FLAG_FLUID)) != 0;
        if !next_spawn && current_spawn && (next_flags & BLOCK_FLAG_BEDROCK) == 0 {
            if found == target_y {
                return Some(y + 1);
            }
            found += 1;
        }
        current = next;
    }
    None
}
