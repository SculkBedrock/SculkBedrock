//! 放置修饰器求值（PumpkinMC `generate_with_modifiers` 洁净室移植）。
//!
//! 递归顺序与 RNG 消费顺序严格对齐：每个修饰器产出位置集合，逐位置递归进入下一个
//! 修饰器，直到末尾才调用特征本体。条件型修饰器只做布尔筛选（`rarity_filter` 除外，
//! 它会先消耗一次随机）。

use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::features;
use crate::layer3_decoration::vanilla::ir::{IntProvider, Modifier, PlacedFeature};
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
    let positions = positions_for(
        &placed.placement[index],
        access,
        rng,
        ctx,
        feature_name,
        pos,
    );
    let mut any = false;
    for next in positions {
        if generate_with_modifiers(placed, access, rng, ctx, feature_name, index + 1, next) {
            any = true;
        }
    }
    any
}

fn positions_for(
    modifier: &Modifier,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    ctx: &RunCtx<'_>,
    feature_name: &str,
    pos: (i32, i32, i32),
) -> Vec<(i32, i32, i32)> {
    match modifier {
        Modifier::Count(provider) => {
            let n = provider.get(rng).max(0) as usize;
            vec![pos; n]
        }
        Modifier::CountOnEveryLayer(provider) => count_on_every_layer(provider, access, rng, ctx.tags, pos),
        Modifier::InSquare => {
            let x = pos.0 + rng.next_i32_bound(16);
            let z = pos.2 + rng.next_i32_bound(16);
            vec![(x, pos.1, z)]
        }
        Modifier::Heightmap(kind) => {
            let top = kind.top_exclusive(access, ctx.tags, pos.0, pos.2);
            if top > ctx.min_y {
                vec![(pos.0, top, pos.2)]
            } else {
                Vec::new()
            }
        }
        Modifier::HeightRange(provider) => {
            vec![(pos.0, provider.get(rng, ctx.min_y, ctx.height), pos.2)]
        }
        Modifier::RandomOffset { xz, y } => {
            let dx = xz.get(rng);
            let dy = y.get(rng);
            let dz = xz.get(rng);
            vec![(pos.0 + dx, pos.1 + dy, pos.2 + dz)]
        }
        Modifier::Offset { x, y, z } => {
            let dx = x.get(rng);
            let dy = y.get(rng);
            let dz = z.get(rng);
            vec![(pos.0 + dx, pos.1 + dy, pos.2 + dz)]
        }
        Modifier::Rarity(chance) => {
            if rng.next_f32() < 1.0 / *chance as f32 {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Modifier::Biome => {
            let biome = ctx.biome_name_at(access, pos);
            if !biome.is_empty() && ctx.biome_has_feature(biome, feature_name) {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Modifier::SurfaceWaterDepth(max) => {
            // 原版比较「世界顶」与「海底」的排他高度：差值即水深。
            let top = access.surface_y(pos.0, pos.2) + 1;
            let floor = access.ocean_floor_y(pos.0, pos.2, ctx.tags) + 1;
            if top - floor <= *max {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Modifier::SurfaceRelativeThreshold { heightmap, min, max } => {
            // 原版直接用 `get_top_y`（排他高度）作为基准，不再减 1。
            let y = heightmap.top_exclusive(access, ctx.tags, pos.0, pos.2);
            let lo = min.map_or(i32::MIN, |m| y.saturating_add(m));
            let hi = max.map_or(i32::MAX, |m| y.saturating_add(m));
            if lo <= pos.1 && pos.1 <= hi {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Modifier::BlockPredicate(pred) => {
            if pred.test(access, pos, ctx.tags) {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Modifier::EnvironmentScan {
            direction,
            target,
            allowed,
            max_steps,
        } => environment_scan(*direction, target, allowed.as_ref(), *max_steps, access, ctx, pos),
        Modifier::Fixed(list) => list
            .iter()
            .map(|p| (pos.0 + p.0, pos.1 + p.1, pos.2 + p.2))
            .collect(),
        Modifier::NoiseBasedCount {
            ratio,
            factor,
            offset,
        } => {
            // 原版：`ceil((FOLIAGE_NOISE(x/factor, z/factor) + offset) * ratio)`。
            let noise = crate::noise::simplex::foliage_noise().sample(
                pos.0 as f64 / *factor,
                pos.2 as f64 / *factor,
                false,
            );
            let n = ((noise + *offset) * *ratio as f64).ceil() as i32;
            vec![pos; n.max(0) as usize]
        }
        Modifier::NoiseThresholdCount {
            noise_level,
            below,
            above,
        } => {
            // 原版：`FOLIAGE_NOISE(x/200, z/200) < noise_level ? below : above`。
            let noise = crate::noise::simplex::foliage_noise().sample(
                pos.0 as f64 / 200.0,
                pos.2 as f64 / 200.0,
                false,
            );
            let n = if noise < *noise_level { *below } else { *above };
            vec![pos; n.max(0) as usize]
        }
        Modifier::Unsupported => vec![pos],
    }
}

fn environment_scan(
    direction: [i32; 3],
    target: &crate::layer3_decoration::vanilla::ir::BlockPredicate,
    allowed: Option<&crate::layer3_decoration::vanilla::ir::BlockPredicate>,
    max_steps: i32,
    access: &FeatureAccess<'_>,
    ctx: &RunCtx<'_>,
    pos: (i32, i32, i32),
) -> Vec<(i32, i32, i32)> {
    let allowed_ok = |p: (i32, i32, i32)| {
        allowed.is_none_or(|a| a.test(access, p, ctx.tags))
    };
    if !allowed_ok(pos) {
        return Vec::new();
    }
    let mut p = pos;
    for _ in 0..max_steps {
        if target.test(access, p, ctx.tags) {
            return vec![p];
        }
        p = (p.0 + direction[0], p.1 + direction[1], p.2 + direction[2]);
        if access.out_of_height(p.1) {
            return Vec::new();
        }
        if !allowed_ok(p) {
            break;
        }
    }
    if target.test(access, p, ctx.tags) {
        vec![p]
    } else {
        Vec::new()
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
            match find_pos(access, x, top, z, target_layer) {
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
        let next_spawn = access.blocks_spawn(x, y, z);
        let current_spawn = is_spawn_block(current);
        if !next_spawn && current_spawn && block_name_of(next) != "minecraft:bedrock" {
            if found == target_y {
                return Some(y + 1);
            }
            found += 1;
        }
        current = next;
    }
    None
}

fn is_spawn_block(state: sc_world::chunk::BlockRuntimeId) -> bool {
    let name = block_name_of(state);
    name == "minecraft:air"
        || name == "minecraft:cave_air"
        || name == "minecraft:water"
        || name == "minecraft:lava"
}

fn block_name_of(state: sc_world::chunk::BlockRuntimeId) -> String {
    crate::layer3_decoration::vanilla::ir::block_name(state)
        .map(|e| e.name.clone())
        .unwrap_or_default()
}
