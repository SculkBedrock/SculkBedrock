//! 数据驱动原版树木引擎（PumpkinMC `feature/features/tree` 洁净室移植）。
//!
//! 与旧实现的关键差别：本模块**通过 [`FeatureAccess`] 真实读写方块**，因此能复刻原版的
//! 「可替换判定」「树干贴地泥土」「树冠避让已有树叶」「树叶 `distance` BFS」等行为，
//! 而不是先算坐标再盲写。
//!
//! 覆盖的 placer / decorator 家族与原版一致，未移植的分支确定性地不产生写入。

use sc_world::chunk::BlockRuntimeId;

use crate::layer3_decoration::access::FeatureAccess;
use crate::layer3_decoration::vanilla::ir::{
    BlockTags, FoliagePlacer, IntProvider, MangroveRootPlacerConfig, StateProvider, TreeConfig,
    TreeDecorator, TrunkPlacer, block_name, get_f32, get_i32, java_canonical_name, next_between,
    resolve_state, state_map,
};
use crate::random::ChunkRandom;

/// 树冠节点：以该点为中心生成叶团。
#[derive(Clone, Copy, Debug)]
struct TreeNode {
    center: (i32, i32, i32),
    foliage_radius: i32,
    giant_trunk: bool,
}

/// 一次树木生成的上下文（方块视图 + RNG + 标签 + 配置）。
struct TreeCtx<'a, 'b> {
    access: &'a mut FeatureAccess<'b>,
    rng: &'a mut ChunkRandom,
    tags: &'a BlockTags,
    cfg: &'a TreeConfig,
    trunk_state: BlockRuntimeId,
}

impl TreeCtx<'_, '_> {
    fn get(&self, p: (i32, i32, i32)) -> BlockRuntimeId {
        self.access.get(p.0, p.1, p.2)
    }

    fn set(&mut self, p: (i32, i32, i32), state: BlockRuntimeId) {
        self.access.set(p.0, p.1, p.2, state);
    }

    fn name_at(&self, p: (i32, i32, i32)) -> String {
        block_name(self.get(p))
            .map(|e| e.name.clone())
            .unwrap_or_default()
    }

    /// 原版 `can_replace`：空气或 `replaceable_by_trees` 标签。
    fn can_replace(&self, p: (i32, i32, i32)) -> bool {
        let name = self.name_at(p);
        name == "minecraft:air"
            || name == "minecraft:cave_air"
            || name == "minecraft:void_air"
            || self.tags.contains("minecraft:replaceable_by_trees", &name)
    }

    /// 原版 `can_replace_or_log`。
    fn can_replace_or_log(&self, p: (i32, i32, i32)) -> bool {
        self.can_replace(p) || self.tags.contains("minecraft:logs", &self.name_at(p))
    }

    fn is_air_or_leaves(&self, p: (i32, i32, i32)) -> bool {
        let name = self.name_at(p);
        name == "minecraft:air" || self.tags.contains("minecraft:leaves", &name)
    }

    /// 原版 `TrunkPlacer::set_dirt`：由 `below_trunk_provider` 决定是否替换脚下方块。
    ///
    /// 规则型 provider（`soil_beneath_tree` / `podzol_beneath_tree`）在规则不命中时返回
    /// `None`，此时不替换。
    fn set_dirt(&mut self, p: (i32, i32, i32)) -> bool {
        let Some(provider) = self.cfg.below_trunk_provider.clone() else {
            return false;
        };
        let TreeCtx {
            access,
            rng,
            tags,
            ..
        } = self;
        match provider.get_optional(rng, access, p, tags) {
            Some(state) => {
                access.set(p.0, p.1, p.2, state);
                true
            }
            None => false,
        }
    }

    fn place(&mut self, p: (i32, i32, i32)) -> bool {
        if self.can_replace(p) {
            self.set(p, self.trunk_state);
            true
        } else {
            false
        }
    }

    fn try_place(&mut self, p: (i32, i32, i32)) -> bool {
        if self.can_replace_or_log(p) {
            self.place(p)
        } else {
            false
        }
    }
}

/// 生成一棵原版树；返回是否产生了写入。
pub fn generate_tree(
    cfg: &TreeConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
) -> bool {
    let trunk_provider = cfg.trunk_provider.clone();
    let Some(trunk_provider) = trunk_provider else {
        return false;
    };

    let height = trunk_height(&cfg.trunk_placer, rng);
    let foliage_height = foliage_random_height(&cfg.foliage_placer, rng, height);
    let trunk_h = height - foliage_height;
    let foliage_radius = foliage_radius(&cfg.foliage_placer, rng, trunk_h);

    let trunk_start = cfg
        .root_placer
        .as_ref()
        .map_or(pos, |rp| (pos.0, pos.1 + rp.trunk_offset_y.get(rng), pos.2));

    let min_y = pos.1.min(trunk_start.1);
    let max_y = pos.1.max(trunk_start.1) + height + 1;
    if min_y < access.min_y() + 1 || max_y > access.max_y() {
        return false;
    }

    let clipped = max_free_tree_height(cfg, access, tags, height, trunk_start);
    if clipped < height
        && cfg
            .minimum_size
            .min_clipped_height
            .is_none_or(|min| clipped < min)
    {
        return false;
    }

    let mut roots = Vec::new();
    if let Some(rp) = &cfg.root_placer {
        match generate_mangrove_roots(rp, access, rng, tags, pos, trunk_start) {
            Some(placed) => roots = placed,
            None => return false,
        }
    }

    let trunk_state = trunk_provider.get(rng, access, pos, tags);

    let mut ctx = TreeCtx {
        access,
        rng,
        tags,
        cfg,
        trunk_state,
    };

    let (nodes, logs) = match cfg.trunk_placer.kind.as_str() {
        "minecraft:straight_trunk_placer" => straight_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:fancy_trunk_placer" => fancy_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:dark_oak_trunk_placer" => dark_oak_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:forking_trunk_placer" => forking_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:giant_trunk_placer" => giant_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:mega_jungle_trunk_placer" => {
            mega_jungle_trunk(&mut ctx, clipped as u32, trunk_start)
        }
        "minecraft:cherry_trunk_placer" => cherry_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:bending_trunk_placer" => bending_trunk(&mut ctx, clipped as u32, trunk_start),
        "minecraft:upwards_branching_trunk_placer" => {
            upwards_branching_trunk(&mut ctx, clipped as u32, trunk_start)
        }
        "minecraft:poplar_trunk_placer" => poplar_trunk(&mut ctx, clipped as u32, trunk_start),
        _ => return false,
    };

    let mut foliage_positions = Vec::new();
    for node in &nodes {
        generate_foliage(
            &mut ctx,
            node,
            foliage_height,
            foliage_radius,
            &mut foliage_positions,
        );
    }

    // 按 OpenJDK `java.util.HashSet<BlockPos>` 桶序去重，与原版/PumpkinMC 装饰器及树叶 BFS 遍历顺序一致。
    let logs = JavaBlockPosHashSet::from_iter(logs).into_vec();
    let roots = JavaBlockPosHashSet::from_iter(roots).into_vec();
    let foliage_positions = JavaBlockPosHashSet::from_iter(foliage_positions).into_vec();

    let mut raw_decorations = Vec::new();
    if !cfg.decorators.is_empty() {
        let mut sorted_logs = logs.clone();
        sorted_logs.sort_by_key(|p| p.1);
        let mut sorted_roots = roots.clone();
        sorted_roots.sort_by_key(|p| p.1);
        let mut sorted_foliage = foliage_positions.clone();
        sorted_foliage.sort_by_key(|p| p.1);
        for decorator in &cfg.decorators {
            apply_decorator(
                &mut ctx,
                decorator,
                &sorted_roots,
                &sorted_logs,
                &sorted_foliage,
                &mut raw_decorations,
            );
        }
    }
    let decorations = JavaBlockPosHashSet::from_iter(raw_decorations).into_vec();

    let mut all_blocked = roots;
    all_blocked.extend(decorations);
    update_leaf_distances(&mut ctx, &logs, &foliage_positions, &all_blocked);
    true
}

// ---------------------------------------------------------------------------
// 高度 / 半径采样
// ---------------------------------------------------------------------------

fn trunk_height(placer: &TrunkPlacer, rng: &mut ChunkRandom) -> i32 {
    placer.base_height
        + rng.next_i32_bound(placer.height_rand_a + 1)
        + rng.next_i32_bound(placer.height_rand_b + 1)
}

fn foliage_random_height(placer: &FoliagePlacer, rng: &mut ChunkRandom, trunk_h: i32) -> i32 {
    match placer.kind.as_str() {
        "minecraft:blob_foliage_placer" => get_i32(&placer.extra, "height").unwrap_or(2),
        "minecraft:fancy_foliage_placer" => get_i32(&placer.extra, "height").unwrap_or(2),
        "minecraft:bush_foliage_placer" => get_i32(&placer.extra, "height").unwrap_or(1),
        "minecraft:jungle_foliage_placer" => get_i32(&placer.extra, "height").unwrap_or(2),
        "minecraft:spruce_foliage_placer" => {
            let sampled = placer
                .extra
                .get("trunk_height")
                .map(|v| IntProvider::from_value(v).get(rng))
                .unwrap_or(0);
            (trunk_h - sampled).max(4)
        }
        "minecraft:pine_foliage_placer" => placer
            .extra
            .get("height")
            .map(|v| IntProvider::from_value(v).get(rng))
            .unwrap_or(2),
        "minecraft:mega_pine_foliage_placer" => placer
            .extra
            .get("crown_height")
            .map(|v| IntProvider::from_value(v).get(rng))
            .unwrap_or(2),
        "minecraft:dark_oak_foliage_placer" => 4,
        "minecraft:cherry_foliage_placer" | "minecraft:poplar_foliage_placer" => placer
            .extra
            .get("height")
            .map(|v| IntProvider::from_value(v).get(rng))
            .unwrap_or(5),
        "minecraft:random_spread_foliage_placer" => placer
            .extra
            .get("foliage_height")
            .map(|v| IntProvider::from_value(v).get(rng))
            .unwrap_or(2),
        _ => 0,
    }
}

fn foliage_radius(placer: &FoliagePlacer, rng: &mut ChunkRandom, trunk_h: i32) -> i32 {
    if placer.kind == "minecraft:pine_foliage_placer" {
        let base = placer.radius.as_ref().map(|p| p.get(rng)).unwrap_or(0);
        return base + rng.next_i32_bound((trunk_h + 1).max(1));
    }
    placer.radius.as_ref().map(|p| p.get(rng)).unwrap_or(0)
}

/// 原版 `get_max_free_tree_height`：自下而上找第一个被遮挡的层。
fn max_free_tree_height(
    cfg: &TreeConfig,
    access: &FeatureAccess<'_>,
    tags: &BlockTags,
    max_height: i32,
    tree_pos: (i32, i32, i32),
) -> i32 {
    for y in 0..=(max_height + 1) {
        let r = size_radius(&cfg.minimum_size, max_height, y);
        for dx in -r..=r {
            for dz in -r..=r {
                let p = (tree_pos.0 + dx, tree_pos.1 + y, tree_pos.2 + dz);
                let state = access.get(p.0, p.1, p.2);
                let name = block_name(state).map(|e| e.name.clone()).unwrap_or_default();
                let replaceable = name == "minecraft:air"
                    || name == "minecraft:cave_air"
                    || tags.contains("minecraft:replaceable_by_trees", &name)
                    || tags.contains("minecraft:logs", &name);
                let can_grow_through = cfg.trunk_placer.can_grow_through.iter().any(|n| {
                    if let Some(tag) = n.strip_prefix('#') {
                        tags.contains(tag, &name)
                    } else {
                        *n == name
                    }
                });
                if (replaceable || can_grow_through)
                    && (cfg.ignore_vines || name != "minecraft:vine")
                {
                    continue;
                }
                return y - 2;
            }
        }
    }
    max_height
}

fn size_radius(size: &crate::layer3_decoration::vanilla::ir::FeatureSize, height: i32, y: i32) -> i32 {
    if size.kind == "minecraft:three_layers_feature_size" {
        if y < size.limit {
            size.lower_size
        } else if y >= height - size.upper_limit {
            size.upper_size
        } else {
            size.middle_size
        }
    } else if y < size.limit {
        size.lower_size
    } else {
        size.upper_size
    }
}

// ---------------------------------------------------------------------------
// 树干 placer
// ---------------------------------------------------------------------------

fn straight_trunk(ctx: &mut TreeCtx<'_, '_>, height: u32, start: (i32, i32, i32)) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    if ctx.set_dirt(below) {
        logs.push(below);
    }
    for i in 0..height as i32 {
        let p = (start.0, start.1 + i, start.2);
        if ctx.place(p) {
            logs.push(p);
        }
    }
    (
        vec![TreeNode {
            center: (start.0, start.1 + height as i32, start.2),
            foliage_radius: 0,
            giant_trunk: false,
        }],
        logs,
    )
}

fn giant_trunk(ctx: &mut TreeCtx<'_, '_>, height: u32, start: (i32, i32, i32)) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let p = (below.0 + dx, below.1, below.2 + dz);
        if ctx.set_dirt(p) {
            logs.push(p);
        }
    }
    for y in 0..height as i32 {
        let p = (start.0, start.1 + y, start.2);
        if ctx.try_place(p) {
            logs.push(p);
        }
        if y >= height as i32 - 1 {
            continue;
        }
        for (dx, dz) in [(1, 0), (1, 1), (0, 1)] {
            let q = (start.0 + dx, start.1 + y, start.2 + dz);
            if ctx.try_place(q) {
                logs.push(q);
            }
        }
    }
    (
        vec![TreeNode {
            center: (start.0, start.1 + height as i32, start.2),
            foliage_radius: 0,
            giant_trunk: true,
        }],
        logs,
    )
}

fn mega_jungle_trunk(ctx: &mut TreeCtx<'_, '_>, height: u32, start: (i32, i32, i32)) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let (mut nodes, mut logs) = giant_trunk(ctx, height, start);
    let mut i = height as i32 - 2 - ctx.rng.next_i32_bound(4);
    let (mut jv, mut kv) = (0, 0);
    while i > height as i32 / 2 {
        let f = ctx.rng.next_f32() * std::f32::consts::TAU;
        for l in 0..5 {
            jv = (1.5f32 + f.cos() * l as f32) as i32;
            kv = (1.5f32 + f.sin() * l as f32) as i32;
            let p = (start.0 + jv, start.1 + i - 3 + l / 2, start.2 + kv);
            if ctx.place(p) {
                logs.push(p);
            }
        }
        nodes.push(TreeNode {
            center: (start.0 + jv, start.1 + i, start.2 + kv),
            foliage_radius: -2,
            giant_trunk: false,
        });
        i -= 2 + ctx.rng.next_i32_bound(4);
    }
    (nodes, logs)
}

fn dark_oak_trunk(ctx: &mut TreeCtx<'_, '_>, height: u32, start: (i32, i32, i32)) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let p = (below.0 + dx, below.1, below.2 + dz);
        if ctx.set_dirt(p) {
            logs.push(p);
        }
    }
    let dir = random_horizontal(ctx.rng);
    let lean_height = height as i32 - ctx.rng.next_i32_bound(4);
    let mut lean_steps = 2 - ctx.rng.next_i32_bound(3);
    let (mut tx, mut tz) = (start.0, start.2);
    let ey = start.1 + height as i32 - 1;
    for dy in 0..height as i32 {
        if dy >= lean_height && lean_steps > 0 {
            tx += dir.0;
            tz += dir.1;
            lean_steps -= 1;
        }
        let p = (tx, start.1 + dy, tz);
        if ctx.is_air_or_leaves(p) {
            for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let q = (p.0 + dx, p.1, p.2 + dz);
                if ctx.try_place(q) {
                    logs.push(q);
                }
            }
        }
    }
    let mut nodes = vec![TreeNode {
        center: (tx, ey, tz),
        foliage_radius: 0,
        giant_trunk: true,
    }];
    for ox in -1..=2 {
        for oz in -1..=2 {
            let inner = (0..=1).contains(&ox) && (0..=1).contains(&oz);
            if !inner && ctx.rng.next_i32_bound(3) <= 0 {
                let len = ctx.rng.next_i32_bound(3) + 2;
                for by in 0..len {
                    let p = (start.0 + ox, ey - by - 1, start.2 + oz);
                    if ctx.try_place(p) {
                        logs.push(p);
                    }
                }
                nodes.push(TreeNode {
                    center: (start.0 + ox, ey, start.2 + oz),
                    foliage_radius: 0,
                    giant_trunk: false,
                });
            }
        }
    }
    (nodes, logs)
}

fn forking_trunk(ctx: &mut TreeCtx<'_, '_>, height: u32, start: (i32, i32, i32)) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let mut nodes = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    if ctx.set_dirt(below) {
        logs.push(below);
    }
    let dir = random_horizontal(ctx.rng);
    let lean_height = height as i32 - ctx.rng.next_i32_bound(4) - 1;
    let mut lean_steps = 3 - ctx.rng.next_i32_bound(3);
    let (mut tx, mut tz) = (start.0, start.2);
    let mut last_y = None;
    for yo in 0..height as i32 {
        let yy = start.1 + yo;
        if yo >= lean_height && lean_steps > 0 {
            tx += dir.0;
            tz += dir.1;
            lean_steps -= 1;
        }
        let p = (tx, yy, tz);
        if ctx.place(p) {
            logs.push(p);
            last_y = Some(yy + 1);
        }
    }
    if let Some(ey) = last_y {
        nodes.push(TreeNode {
            center: (tx, ey, tz),
            foliage_radius: 1,
            giant_trunk: false,
        });
    }
    let branch_dir = random_horizontal(ctx.rng);
    if branch_dir != dir {
        let branch_pos = lean_height - ctx.rng.next_i32_bound(2) - 1;
        let mut branch_steps = 1 + ctx.rng.next_i32_bound(3);
        let (mut bx, mut bz) = (start.0, start.2);
        let mut branch_last = None;
        let mut yo = branch_pos;
        while yo < height as i32 && branch_steps > 0 {
            if yo >= 1 {
                bx += branch_dir.0;
                bz += branch_dir.1;
                let p = (bx, start.1 + yo, bz);
                if ctx.place(p) {
                    logs.push(p);
                    branch_last = Some(start.1 + yo + 1);
                }
            }
            yo += 1;
            branch_steps -= 1;
        }
        if let Some(ey) = branch_last {
            nodes.push(TreeNode {
                center: (bx, ey, bz),
                foliage_radius: 0,
                giant_trunk: false,
            });
        }
    }
    (nodes, logs)
}

fn fancy_trunk(ctx: &mut TreeCtx<'_, '_>, height: u32, start: (i32, i32, i32)) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let j = height as i32 + 2;
    let k = ((j as f64) * 0.618).floor() as i32;
    let mut logs = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    if ctx.set_dirt(below) {
        logs.push(below);
    }
    let l = (((1.382 + (1.0 * (j as f64) / 13.0).powi(2)).floor() as i32).min(1)).max(0);
    let m = start.1 + k;
    let mut branches: Vec<((i32, i32, i32), i32)> =
        vec![((start.0, start.1 + j - 5, start.2), m)];

    for n in (0..=(j - 5)).rev() {
        let f = should_generate_branch(j, n);
        if f < 0.0 {
            continue;
        }
        for _ in 0..l {
            let g = f as f64 * (ctx.rng.next_f32() as f64 + 0.328);
            let h = (ctx.rng.next_f32() * 2.0) as f64 * std::f64::consts::PI;
            let p = (g * h.sin() + 0.5).floor() as i32;
            let q = (g * h.cos() + 0.5).floor() as i32;
            let branch = (start.0 + p, start.1 + n - 1, start.2 + q);
            let top = (branch.0, branch.1 + 5, branch.2);
            let (ok, new_logs) = make_or_check_branch(ctx, branch, top, false);
            logs.extend(new_logs);
            if !ok {
                continue;
            }
            let r = start.0 - branch.0;
            let s = start.2 - branch.2;
            let t = branch.1 as f64 - (((r * r + s * s) as f64).sqrt() * 0.381);
            let u = if t > m as f64 { m } else { t as i32 };
            let attach = (start.0, u, start.2);
            let (ok2, new_logs2) = make_or_check_branch(ctx, attach, branch, false);
            logs.extend(new_logs2);
            if !ok2 {
                continue;
            }
            branches.push((branch, attach.1));
        }
    }

    let (_, trunk_logs) = make_or_check_branch(
        ctx,
        start,
        (start.0, start.1 + k, start.2),
        true,
    );
    logs.extend(trunk_logs);

    // make_branches
    for (node_center, end_y) in branches.clone() {
        let base = (start.0, end_y, start.2);
        if base == node_center || !is_high_enough(j, end_y - start.1) {
            continue;
        }
        let (_, new_logs) = make_or_check_branch(ctx, base, node_center, true);
        logs.extend(new_logs);
    }

    let nodes = branches
        .into_iter()
        .filter(|(_, end_y)| is_high_enough(j, end_y - start.1))
        .map(|(center, _)| TreeNode {
            center,
            foliage_radius: 0,
            giant_trunk: false,
        })
        .collect();
    (nodes, logs)
}

fn should_generate_branch(tree_height: i32, height: i32) -> f32 {
    if (height as f32) < (tree_height as f32) * 0.3 {
        return -1.0;
    }
    let f = tree_height as f32 / 2.0;
    let g = f - height as f32;
    let mut h = (f * f - g * g).max(0.0).sqrt();
    if g == 0.0 {
        h = f;
    } else if g.abs() >= f {
        return 0.0;
    }
    h * 0.5
}

fn is_high_enough(tree_height: i32, height: i32) -> bool {
    (height as f64) >= (tree_height as f64) * 0.2
}

/// 原版 `make_or_check_branch`：沿线段放原木，轴按最大位移方向。
fn make_or_check_branch(
    ctx: &mut TreeCtx<'_, '_>,
    start: (i32, i32, i32),
    end: (i32, i32, i32),
    make: bool,
) -> (bool, Vec<(i32, i32, i32)>) {
    if !make && start == end {
        return (true, Vec::new());
    }
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let dz = end.2 - start.2;
    let longest = dx.abs().max(dy.abs()).max(dz.abs()).max(1);
    let fx = dx as f32 / longest as f32;
    let fy = dy as f32 / longest as f32;
    let fz = dz as f32 / longest as f32;
    let mut logs = Vec::new();
    for step in 0..=longest {
        let p = (
            start.0 + (0.5 + step as f32 * fx).floor() as i32,
            start.1 + (0.5 + step as f32 * fy).floor() as i32,
            start.2 + (0.5 + step as f32 * fz).floor() as i32,
        );
        if make {
            if ctx.can_replace(p) {
                let axis = log_axis(start, p);
                let state = with_log_axis(ctx.trunk_state, axis);
                ctx.set(p, state);
                logs.push(p);
            }
        } else if !ctx.can_replace_or_log(p) {
            return (false, Vec::new());
        }
    }
    (true, logs)
}

fn log_axis(start: (i32, i32, i32), end: (i32, i32, i32)) -> &'static str {
    let x = (end.0 - start.0).abs();
    let z = (end.2 - start.2).abs();
    let max = x.max(z);
    if max > 0 {
        if x == max { "x" } else { "z" }
    } else {
        "y"
    }
}

fn with_log_axis(state: BlockRuntimeId, axis: &str) -> BlockRuntimeId {
    let Some(entry) = block_name(state) else {
        return state;
    };
    let mut props = state_map(&entry);
    if props.contains_key("pillar_axis") {
        props.insert("pillar_axis".to_string(), axis.to_string());
        resolve_state(&entry.name, &props)
    } else if props.contains_key("axis") {
        props.insert("axis".to_string(), axis.to_string());
        resolve_state(&entry.name, &props)
    } else {
        state
    }
}

/// 樱花树干 placer（PumpkinMC `CherryTrunkPlacer` 1:1 移植）。
fn cherry_trunk(
    ctx: &mut TreeCtx<'_, '_>,
    height: u32,
    start: (i32, i32, i32),
) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    if ctx.set_dirt(below) {
        logs.push(below);
    }

    let extra = &ctx.cfg.trunk_placer.extra;
    let start_min = extra
        .get("branch_start_offset_from_top")
        .and_then(|v| get_i32(v, "min_inclusive"))
        .unwrap_or(-4);
    let start_max = extra
        .get("branch_start_offset_from_top")
        .and_then(|v| get_i32(v, "max_inclusive"))
        .unwrap_or(-3);
    let first_start = crate::layer3_decoration::vanilla::ir::next_between(ctx.rng, start_min, start_max);
    let first_branch_offset = (height as i32 - 1 + first_start).max(0);
    let second_start =
        crate::layer3_decoration::vanilla::ir::next_between(ctx.rng, start_min, start_max - 1);
    let mut second_branch_offset = (height as i32 - 1 + second_start).max(0);
    if second_branch_offset >= first_branch_offset {
        second_branch_offset += 1;
    }

    let branch_count = extra
        .get("branch_count")
        .map(|v| IntProvider::from_value(v).get(ctx.rng))
        .unwrap_or(1);
    let has_middle_branch = branch_count == 3;
    let has_both_side_branches = branch_count >= 2;
    let trunk_height = if has_middle_branch {
        height as i32
    } else if has_both_side_branches {
        first_branch_offset.max(second_branch_offset) + 1
    } else {
        first_branch_offset + 1
    };

    for y in 0..trunk_height {
        let p = (start.0, start.1 + y, start.2);
        if ctx.place(p) {
            logs.push(p);
        }
    }

    let mut nodes = Vec::new();
    if has_middle_branch {
        nodes.push(TreeNode {
            center: (start.0, start.1 + trunk_height, start.2),
            foliage_radius: 0,
            giant_trunk: false,
        });
    }

    const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
    let branch_dir = DIRS[ctx.rng.next_i32_bound(4) as usize];

    let (node1, logs1) = cherry_branch(
        ctx,
        height as i32,
        start,
        branch_dir,
        first_branch_offset,
        first_branch_offset < trunk_height - 1,
    );
    nodes.push(node1);
    logs.extend(logs1);

    if has_both_side_branches {
        let opp = (-branch_dir.0, -branch_dir.1);
        let (node2, logs2) = cherry_branch(
            ctx,
            height as i32,
            start,
            opp,
            second_branch_offset,
            second_branch_offset < trunk_height - 1,
        );
        nodes.push(node2);
        logs.extend(logs2);
    }

    (nodes, logs)
}

fn cherry_branch(
    ctx: &mut TreeCtx<'_, '_>,
    tree_height: i32,
    origin: (i32, i32, i32),
    dir: (i32, i32),
    offset_from_origin: i32,
    middle_continues_upwards: bool,
) -> (TreeNode, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let mut log_pos = (origin.0, origin.1 + offset_from_origin, origin.2);
    let extra = &ctx.cfg.trunk_placer.extra;
    let end_offset = extra
        .get("branch_end_offset_from_top")
        .map(|v| IntProvider::from_value(v).get(ctx.rng))
        .unwrap_or(0);
    let branch_end_pos_offset = tree_height - 1 + end_offset;
    let extend_away = middle_continues_upwards || branch_end_pos_offset < offset_from_origin;
    let horiz_len = extra
        .get("branch_horizontal_length")
        .map(|v| IntProvider::from_value(v).get(ctx.rng))
        .unwrap_or(2);
    let dist_to_trunk = horiz_len + i32::from(extend_away);
    let branch_end = (
        origin.0 + dir.0 * dist_to_trunk,
        origin.1 + branch_end_pos_offset,
        origin.2 + dir.1 * dist_to_trunk,
    );

    let steps_horiz = if extend_away { 2 } else { 1 };
    let axis = if dir.0 != 0 { "x" } else { "z" };
    let sideways_state = with_log_axis(ctx.trunk_state, axis);

    for _ in 0..steps_horiz {
        log_pos = (log_pos.0 + dir.0, log_pos.1, log_pos.2 + dir.1);
        if ctx.can_replace(log_pos) {
            ctx.set(log_pos, sideways_state);
            logs.push(log_pos);
        }
    }

    let vdir = if branch_end.1 > log_pos.1 { 1 } else { -1 };
    loop {
        let dist = (branch_end.0 - log_pos.0).abs()
            + (branch_end.1 - log_pos.1).abs()
            + (branch_end.2 - log_pos.2).abs();
        if dist == 0 {
            return (
                TreeNode {
                    center: (branch_end.0, branch_end.1 + 1, branch_end.2),
                    foliage_radius: 0,
                    giant_trunk: false,
                },
                logs,
            );
        }
        let chance_vert = (branch_end.1 - log_pos.1).abs() as f32 / dist as f32;
        if ctx.rng.next_f32() < chance_vert {
            log_pos = (log_pos.0, log_pos.1 + vdir, log_pos.2);
            if ctx.place(log_pos) {
                logs.push(log_pos);
            }
        } else {
            log_pos = (log_pos.0 + dir.0, log_pos.1, log_pos.2 + dir.1);
            if ctx.can_replace(log_pos) {
                ctx.set(log_pos, sideways_state);
                logs.push(log_pos);
            }
        }
    }
}

/// 弯曲树干 placer（杜鹃树，PumpkinMC `BendingTrunkPlacer` 1:1 移植）。
fn bending_trunk(
    ctx: &mut TreeCtx<'_, '_>,
    height: u32,
    start: (i32, i32, i32),
) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let dir = random_horizontal(ctx.rng);
    let log_height = height as i32 - 1;
    let mut pos = start;
    let mut logs = Vec::new();
    let mut nodes = Vec::new();
    let below = (pos.0, pos.1 - 1, pos.2);
    if ctx.set_dirt(below) {
        logs.push(below);
    }

    let min_height_for_leaves =
        get_i32(&ctx.cfg.trunk_placer.extra, "min_height_for_leaves").unwrap_or(1);
    for i in 0..=log_height {
        if i + 1 >= log_height + ctx.rng.next_i32_bound(2) {
            pos = (pos.0 + dir.0, pos.1, pos.2 + dir.1);
        }
        if ctx.place(pos) {
            logs.push(pos);
        }
        if i >= min_height_for_leaves {
            nodes.push(TreeNode {
                center: pos,
                foliage_radius: 0,
                giant_trunk: false,
            });
        }
        pos = (pos.0, pos.1 + 1, pos.2);
    }

    let bend_len = ctx
        .cfg
        .trunk_placer
        .extra
        .get("bend_length")
        .map(|v| IntProvider::from_value(v).get(ctx.rng))
        .unwrap_or(1);
    for _ in 0..=bend_len {
        if ctx.place(pos) {
            logs.push(pos);
        }
        nodes.push(TreeNode {
            center: pos,
            foliage_radius: 0,
            giant_trunk: false,
        });
        pos = (pos.0 + dir.0, pos.1, pos.2 + dir.1);
    }
    (nodes, logs)
}

/// 向上分枝树干 placer（红树，PumpkinMC `UpwardsBranchingTrunkPlacer` 1:1 移植）。
fn upwards_branching_trunk(
    ctx: &mut TreeCtx<'_, '_>,
    height: u32,
    start: (i32, i32, i32),
) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut nodes = Vec::new();
    let mut logs = Vec::new();
    let prob = get_f32(
        &ctx.cfg.trunk_placer.extra,
        "place_branch_per_log_probability",
    )
    .unwrap_or(0.5);

    let place_special = |ctx: &mut TreeCtx<'_, '_>, p: (i32, i32, i32)| -> bool {
        let name = ctx.name_at(p);
        let grow = ctx.cfg.trunk_placer.can_grow_through.iter().any(|n| {
            if let Some(tag) = n.strip_prefix('#') {
                ctx.tags.contains(tag, &name)
            } else {
                *n == name
            }
        });
        if ctx.can_replace(p) || grow {
            ctx.set(p, ctx.trunk_state);
            true
        } else {
            false
        }
    };

    for h in 0..height as i32 {
        let cur = (start.0, start.1 + h, start.2);
        if place_special(ctx, cur) {
            logs.push(cur);
            if h < height as i32 - 1 && ctx.rng.next_f32() < prob {
                let branch_dir = random_horizontal(ctx.rng);
                let extra = &ctx.cfg.trunk_placer.extra;
                let len1 = extra
                    .get("extra_branch_length")
                    .map(|v| IntProvider::from_value(v).get(ctx.rng))
                    .unwrap_or(0);
                let len2 = extra
                    .get("extra_branch_length")
                    .map(|v| IntProvider::from_value(v).get(ctx.rng))
                    .unwrap_or(0);
                let branch_pos = (len1 - len2 - 1).max(0);
                let mut branch_steps = extra
                    .get("extra_branch_steps")
                    .map(|v| IntProvider::from_value(v).get(ctx.rng))
                    .unwrap_or(1);

                let mut height_along = cur.1 + branch_pos;
                let (mut lx, mut lz) = (cur.0, cur.2);
                let mut idx = branch_pos;
                while idx < height as i32 && branch_steps > 0 {
                    if idx >= 1 {
                        let py = cur.1 + idx;
                        lx += branch_dir.0;
                        lz += branch_dir.1;
                        height_along = py;
                        let p = (lx, py, lz);
                        if place_special(ctx, p) {
                            logs.push(p);
                            height_along = py + 1;
                        }
                        nodes.push(TreeNode {
                            center: p,
                            foliage_radius: 0,
                            giant_trunk: false,
                        });
                    }
                    idx += 1;
                    branch_steps -= 1;
                }
                if height_along - cur.1 > 1 {
                    nodes.push(TreeNode {
                        center: (lx, height_along, lz),
                        foliage_radius: 0,
                        giant_trunk: false,
                    });
                    nodes.push(TreeNode {
                        center: (lx, height_along - 2, lz),
                        foliage_radius: 0,
                        giant_trunk: false,
                    });
                }
            }
        }
        if h == height as i32 - 1 {
            nodes.push(TreeNode {
                center: (cur.0, cur.1 + 1, cur.2),
                foliage_radius: 0,
                giant_trunk: false,
            });
        }
    }
    (nodes, logs)
}

/// 杨树树干 placer（PumpkinMC `PoplarTrunkPlacer` 1:1 移植）。
fn poplar_trunk(
    ctx: &mut TreeCtx<'_, '_>,
    height: u32,
    start: (i32, i32, i32),
) -> (Vec<TreeNode>, Vec<(i32, i32, i32)>) {
    let mut logs = Vec::new();
    let below = (start.0, start.1 - 1, start.2);
    if ctx.set_dirt(below) {
        logs.push(below);
    }
    let extra = &ctx.cfg.trunk_placer.extra;
    let above_branches = extra
        .get("trunk_height_above_branches")
        .map(|v| IntProvider::from_value(v).get(ctx.rng))
        .unwrap_or(4);
    let branch_height = height as i32 - above_branches;

    for y in 0..height as i32 {
        let p = (start.0, start.1 + y, start.2);
        if ctx.place(p) {
            logs.push(p);
        }
        // 原版每层洗牌 6 个方向再丢弃上下两向。
        let mut dirs = [
            (0, -1, 0, "y"),
            (0, 1, 0, "y"),
            (0, 0, -1, "z"),
            (0, 0, 1, "z"),
            (-1, 0, 0, "x"),
            (1, 0, 0, "x"),
        ];
        for i in (1..dirs.len()).rev() {
            let j = ctx.rng.next_i32_bound(i as i32 + 1) as usize;
            dirs.swap(i, j);
        }
        if branch_height - 1 != y {
            continue;
        }
        let branch_count = extra
            .get("branch_amount")
            .map(|v| IntProvider::from_value(v).get(ctx.rng))
            .unwrap_or(1)
            .max(0) as usize;
        for (dx, _, dz, axis) in dirs.into_iter().filter(|d| d.3 != "y").take(branch_count) {
            let bp = (p.0 + dx, p.1, p.2 + dz);
            let sideways = with_log_axis(ctx.trunk_state, axis);
            if ctx.can_replace(bp) {
                ctx.set(bp, sideways);
                logs.push(bp);
            }
        }
    }
    (
        vec![TreeNode {
            center: (start.0, start.1 + branch_height, start.2),
            foliage_radius: 0,
            giant_trunk: false,
        }],
        logs,
    )
}

/// 水平四方向之一（原版 `BlockDirection::random_horizontal`）。
fn random_horizontal(rng: &mut ChunkRandom) -> (i32, i32) {
    match rng.next_i32_bound(4) {
        0 => (1, 0),
        1 => (-1, 0),
        2 => (0, 1),
        _ => (0, -1),
    }
}

// ---------------------------------------------------------------------------
// 树冠 placer
// ---------------------------------------------------------------------------

fn generate_foliage(
    ctx: &mut TreeCtx<'_, '_>,
    node: &TreeNode,
    foliage_height: i32,
    radius: i32,
    out: &mut Vec<(i32, i32, i32)>,
) {
    let offset = ctx
        .cfg
        .foliage_placer
        .offset
        .as_ref()
        .map(|p| p.get(ctx.rng))
        .unwrap_or(0);
    match ctx.cfg.foliage_placer.kind.as_str() {
        "minecraft:blob_foliage_placer" => {
            for y in (offset - foliage_height..=offset).rev() {
                let r = (radius + node.foliage_radius - 1 - y / 2).max(0);
                generate_square(ctx, node, r, y, out, |rng, dx, y, dz, r| {
                    dx == r && dz == r && (rng.next_i32_bound(2) == 0 || y == 0)
                });
            }
        }
        "minecraft:fancy_foliage_placer" => {
            for y in (offset - foliage_height..=offset).rev() {
                let r = radius + i32::from(!(y == offset || y == offset - foliage_height));
                generate_square(ctx, node, r, y, out, |_rng, dx, _y, dz, r| {
                    (dx as f32 + 0.5).powi(2) + (dz as f32 + 0.5).powi(2) > (r * r) as f32
                });
            }
        }
        "minecraft:bush_foliage_placer" => {
            for y in (offset - foliage_height..=offset).rev() {
                let r = radius + node.foliage_radius - 1 - y;
                generate_square(ctx, node, r, y, out, |rng, dx, _y, dz, r| {
                    dx == r && dz == r && rng.next_i32_bound(2) == 0
                });
            }
        }
        "minecraft:jungle_foliage_placer" => {
            let h = if node.giant_trunk {
                foliage_height
            } else {
                1 + ctx.rng.next_i32_bound(2)
            };
            for y in (offset - h..=offset).rev() {
                let r = radius + node.foliage_radius + 1 - y;
                generate_square(ctx, node, r, y, out, |_rng, dx, _y, dz, r| {
                    dx + dz >= 7 || dx * dx + dz * dz > r * r
                });
            }
        }
        "minecraft:acacia_foliage_placer" => {
            generate_square(ctx, node, radius + node.foliage_radius, -1, out, |_rng, dx, y, dz, r| {
                if y == 0 {
                    return (dx > 1 || dz > 1) && dx != 0 && dz != 0;
                }
                dx == r && dz == r && r > 0
            });
            generate_square(ctx, node, radius - 1, -foliage_height, out, |_rng, dx, y, dz, r| {
                if y == 0 {
                    return (dx > 1 || dz > 1) && dx != 0 && dz != 0;
                }
                dx == r && dz == r && r > 0
            });
            generate_square(
                ctx,
                node,
                radius + node.foliage_radius - 1,
                0,
                out,
                |_rng, dx, y, dz, r| {
                    if y == 0 {
                        return (dx > 1 || dz > 1) && dx != 0 && dz != 0;
                    }
                    dx == r && dz == r && r > 0
                },
            );
        }
        "minecraft:dark_oak_foliage_placer" => {
            let center = (node.center.0, node.center.1 + offset, node.center.2);
            let n = TreeNode {
                center,
                ..*node
            };
            generate_dark_oak_square(ctx, &n, radius + 2, -1, out);
            if node.giant_trunk {
                generate_dark_oak_square(ctx, &n, radius + 3, 0, out);
                generate_dark_oak_square(ctx, &n, radius + 2, 1, out);
                if ctx.rng.next_bool() {
                    generate_dark_oak_square(ctx, &n, radius, 2, out);
                }
            } else {
                generate_dark_oak_square(ctx, &n, radius + 1, 0, out);
            }
        }
        "minecraft:spruce_foliage_placer" => {
            let mut r = ctx.rng.next_i32_bound(2);
            let mut max = 1;
            let mut next = 0;
            for y in (-foliage_height..=offset).rev() {
                generate_square(ctx, node, r, y, out, |_rng, dx, _y, dz, r| {
                    dx == r && dz == r && r > 0
                });
                if r >= max {
                    r = next;
                    next = 1;
                    max = (radius + node.foliage_radius).min(max + 1);
                } else {
                    r += 1;
                }
            }
        }
        "minecraft:pine_foliage_placer" => {
            let mut r = 0;
            for y in (offset - foliage_height..=offset).rev() {
                generate_square(ctx, node, r, y, out, |_rng, dx, _y, dz, r| {
                    dx == r && dz == r && r > 0
                });
                if r >= 1 && y == offset - foliage_height + 1 {
                    r -= 1;
                } else if r < radius + node.foliage_radius {
                    r += 1;
                }
            }
        }
        "minecraft:mega_pine_foliage_placer" => {
            let mut current = 0;
            for y in (node.center.1 - foliage_height + offset)..=(node.center.1 + offset) {
                let delta = node.center.1 - y;
                let computed = radius
                    + node.foliage_radius
                    + ((delta as f32 / foliage_height as f32) * 3.5).floor() as i32;
                let r = if delta > 0 && computed == current && (y & 1) == 0 {
                    computed + 1
                } else {
                    computed
                };
                let n = TreeNode {
                    center: (node.center.0, y, node.center.2),
                    ..*node
                };
                generate_square(ctx, &n, r, 0, out, |_rng, dx, _y, dz, r| {
                    dx + dz >= 7 || dx * dx + dz * dz > r * r
                });
                current = computed;
            }
        }
        "minecraft:random_spread_foliage_placer" => {
            let attempts = get_i32(&ctx.cfg.foliage_placer.extra, "leaf_placement_attempts")
                .unwrap_or(0);
            for _ in 0..attempts {
                let p = (
                    node.center.0 + ctx.rng.next_i32_bound(radius.max(1))
                        - ctx.rng.next_i32_bound(radius.max(1)),
                    node.center.1 + ctx.rng.next_i32_bound(foliage_height.max(1))
                        - ctx.rng.next_i32_bound(foliage_height.max(1)),
                    node.center.2 + ctx.rng.next_i32_bound(radius.max(1))
                        - ctx.rng.next_i32_bound(radius.max(1)),
                );
                if place_foliage_block(ctx, p) {
                    out.push(p);
                }
            }
        }
        "minecraft:cherry_foliage_placer" => {
            let pos = (node.center.0, node.center.1 + offset, node.center.2);
            let n = TreeNode { center: pos, ..*node };
            let cur_r = radius + node.foliage_radius - 1;
            let extra = &ctx.cfg.foliage_placer.extra;
            let wide_hole = get_f32(extra, "wide_bottom_layer_hole_chance").unwrap_or(0.25);
            let corner_hole = get_f32(extra, "corner_hole_chance").unwrap_or(0.25);
            let hang_chance = get_f32(extra, "hanging_leaves_chance").unwrap_or(0.16666667);
            let hang_ext =
                get_f32(extra, "hanging_leaves_extension_chance").unwrap_or(0.33333334);
            let invalid = |rng: &mut ChunkRandom, dx: i32, y: i32, dz: i32, r: i32| {
                if y == -1 && (dx == r || dz == r) && rng.next_f32() < wide_hole {
                    return true;
                }
                let corner = dx == r && dz == r;
                if r > 2 {
                    corner || (dx + dz > r * 2 - 2 && rng.next_f32() < corner_hole)
                } else {
                    corner && rng.next_f32() < corner_hole
                }
            };
            generate_square(ctx, &n, cur_r - 2, foliage_height - 3, out, invalid);
            generate_square(ctx, &n, cur_r - 1, foliage_height - 4, out, invalid);
            for y in (0..=(foliage_height - 5)).rev() {
                generate_square(ctx, &n, cur_r, y, out, invalid);
            }
            generate_square_with_hanging_leaves(
                ctx,
                &n,
                cur_r,
                -1,
                out,
                hang_chance,
                hang_ext,
                invalid,
            );
            generate_square_with_hanging_leaves(
                ctx,
                &n,
                cur_r - 1,
                -2,
                out,
                hang_chance,
                hang_ext,
                invalid,
            );
        }
        "minecraft:poplar_foliage_placer" => {
            let pos = (node.center.0, node.center.1 + offset, node.center.2);
            let cur_r = radius + node.foliage_radius - 1;
            let flipped = ctx.rng.next_bool();
            let side_hole =
                get_f32(&ctx.cfg.foliage_placer.extra, "side_hole_chance").unwrap_or(0.15);
            let mut layers = vec![
                (cur_r - 2, foliage_height - 1),
                (cur_r - 1, foliage_height - 2),
                (cur_r - 1, foliage_height - 3),
            ];
            for y in (1..=(foliage_height - 4)).rev() {
                layers.push((cur_r, y));
            }
            layers.push((cur_r - 1, 0));
            layers.push(((cur_r - 2).clamp(1, 2), -1));
            let i = i32::from(node.giant_trunk);
            for (r, y) in layers {
                let partial = foliage_height - 1 == y || foliage_height - 2 == y;
                for dx in -r..=(r + i) {
                    for dz in -r..=(r + i) {
                        let abs_dx = dx.abs();
                        let abs_dz = dz.abs();
                        if partial && (abs_dx == r || abs_dz == r) {
                            continue;
                        }
                        let small_corner = if flipped {
                            (dx > 0 && dz > 0) || (dz < 0 && dx < 0)
                        } else {
                            (dx > 0 && dz < 0) || (dz > 0 && dx < 0)
                        };
                        let corner = if small_corner {
                            r - 1
                        } else if partial {
                            r + 1
                        } else {
                            r
                        };
                        let hole = i32::from(ctx.rng.next_f32() <= side_hole);
                        if abs_dx + abs_dz > r * 2 - (corner + hole) {
                            continue;
                        }
                        let p = (pos.0 + dx, pos.1 + y, pos.2 + dz);
                        if place_foliage_block(ctx, p) {
                            out.push(p);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// 原版 `DarkOakFoliagePlacer::is_position_invalid` + `is_invalid_for_leaves`。
fn generate_dark_oak_square(
    ctx: &mut TreeCtx<'_, '_>,
    node: &TreeNode,
    radius: i32,
    y: i32,
    out: &mut Vec<(i32, i32, i32)>,
) {
    let i = i32::from(node.giant_trunk);
    for dx in -radius..=(radius + i) {
        for dz in -radius..=(radius + i) {
            if !(y != 0
                || !node.giant_trunk
                || (dx != -radius && dx < radius)
                || (dz != -radius && dz < radius))
            {
                continue;
            }
            let (x, z) = if node.giant_trunk {
                (dx.abs().min((dx - 1).abs()), dz.abs().min((dz - 1).abs()))
            } else {
                (dx.abs(), dz.abs())
            };
            let invalid = if y == -1 && !node.giant_trunk {
                x == radius && z == radius
            } else if y == 1 {
                x + z > radius * 2 - 2
            } else {
                false
            };
            if invalid {
                continue;
            }
            let p = (node.center.0 + dx, node.center.1 + y, node.center.2 + dz);
            if place_foliage_block(ctx, p) {
                out.push(p);
            }
        }
    }
}

/// 原版 `FoliagePlacer::generate_square_with_hanging_leaves`（樱花垂叶）。
#[allow(clippy::too_many_arguments)]
fn generate_square_with_hanging_leaves<F>(
    ctx: &mut TreeCtx<'_, '_>,
    node: &TreeNode,
    radius: i32,
    y: i32,
    out: &mut Vec<(i32, i32, i32)>,
    hanging_chance: f32,
    extension_chance: f32,
    invalid: F,
) where
    F: FnMut(&mut ChunkRandom, i32, i32, i32, i32) -> bool,
{
    generate_square(ctx, node, radius, y, out, invalid);
    let i = i32::from(node.giant_trunk);
    let log_pos = (node.center.0, node.center.1 - 1, node.center.2);
    // (along_edge, to_edge = along_edge.rotate_clockwise(), to_edge_positive)
    const EDGES: [((i32, i32), (i32, i32), bool); 4] = [
        ((0, -1), (1, 0), true),   // North -> East (+)
        ((1, 0), (0, 1), true),    // East  -> South (+)
        ((0, 1), (-1, 0), false),  // South -> West (-)
        ((-1, 0), (0, -1), false), // West  -> North (-)
    ];
    let try_ext = |ctx: &mut TreeCtx<'_, '_>,
                   out: &mut Vec<(i32, i32, i32)>,
                   chance: f32,
                   p: (i32, i32, i32)|
     -> bool {
        let dist = (p.0 - log_pos.0).abs() + (p.1 - log_pos.1).abs() + (p.2 - log_pos.2).abs();
        if dist >= 7 || ctx.rng.next_f32() > chance {
            false
        } else if place_foliage_block(ctx, p) {
            out.push(p);
            true
        } else {
            false
        }
    };
    for (along, to_edge, to_pos) in EDGES {
        let offset_to_edge = if to_pos { radius + i } else { radius };
        let mut p = (
            node.center.0 + to_edge.0 * offset_to_edge - along.0 * radius,
            node.center.1 + y - 1,
            node.center.2 + to_edge.1 * offset_to_edge - along.1 * radius,
        );
        for _ in -radius..(radius + i) {
            let above = (p.0, p.1 + 1, p.2);
            if out.contains(&above) && try_ext(ctx, out, hanging_chance, p) {
                try_ext(ctx, out, extension_chance, (p.0, p.1 - 1, p.2));
            }
            p = (p.0 + along.0, p.1, p.2 + along.1);
        }
    }
}

/// 原版 `generate_square`：在 `center + (dx, y, dz)` 范围内铺叶。
fn generate_square<F>(
    ctx: &mut TreeCtx<'_, '_>,
    node: &TreeNode,
    radius: i32,
    y: i32,
    out: &mut Vec<(i32, i32, i32)>,
    mut invalid: F,
) where
    F: FnMut(&mut ChunkRandom, i32, i32, i32, i32) -> bool,
{
    let i = i32::from(node.giant_trunk);
    for dx in -radius..=(radius + i) {
        for dz in -radius..=(radius + i) {
            let (x, z) = if node.giant_trunk {
                (dx.abs().min((dx - 1).abs()), dz.abs().min((dz - 1).abs()))
            } else {
                (dx.abs(), dz.abs())
            };
            if invalid(ctx.rng, x, y, z, radius) {
                continue;
            }
            let p = (node.center.0 + dx, node.center.1 + y, node.center.2 + dz);
            if place_foliage_block(ctx, p) {
                out.push(p);
            }
        }
    }
}

fn place_foliage_block(ctx: &mut TreeCtx<'_, '_>, p: (i32, i32, i32)) -> bool {
    let existing = ctx.get(p);
    let Some(entry) = block_name(existing) else {
        return false;
    };
    // 已有持久化树叶时不覆盖（兼容 Bedrock `persistent_bit` 与 Java `persistent`）。
    if ctx.tags.contains("minecraft:leaves", &entry.name) {
        let props = state_map(&entry);
        if props.get("persistent").is_some_and(|v| v == "true")
            || props.get("persistent_bit").is_some_and(|v| v == "1")
        {
            return false;
        }
    }
    if !ctx.can_replace(p) {
        return false;
    }
    let Some(provider) = ctx.cfg.foliage_provider.clone() else {
        return false;
    };
    let mut state = provider.get(ctx.rng, ctx.access, p, ctx.tags);
    if entry.name == "minecraft:water" {
        state = with_property(state, "waterlogged", "true");
    }
    ctx.set(p, state);
    true
}

fn with_property(state: BlockRuntimeId, key: &str, value: &str) -> BlockRuntimeId {
    let Some(entry) = block_name(state) else {
        return state;
    };
    let mut props = state_map(&entry);
    if !props.contains_key(key) {
        return state;
    }
    props.insert(key.to_string(), value.to_string());
    resolve_state(&entry.name, &props)
}

// ---------------------------------------------------------------------------
// 装饰器
// ---------------------------------------------------------------------------

fn apply_decorator(
    ctx: &mut TreeCtx<'_, '_>,
    decorator: &TreeDecorator,
    roots: &[(i32, i32, i32)],
    logs: &[(i32, i32, i32)],
    foliage: &[(i32, i32, i32)],
    out: &mut Vec<(i32, i32, i32)>,
) {
    match decorator {
        TreeDecorator::PlaceOnGround {
            tries,
            radius,
            height,
            provider,
        } => {
            // 原版 `PlaceOnGroundTreeDecorator`（落叶层）：以最底层原木/树根包围盒扩展 (radius, height, radius)，
            // 抽样 `tries` 次，在 `MotionBlockingNoLeaves` 之上的实心表面铺设落叶。
            let base_list: &[(i32, i32, i32)] = if !roots.is_empty() { roots } else { logs };
            let Some(&first) = base_list.first() else {
                return;
            };
            let min_y = first.1;
            let (mut min_x, mut max_x, mut min_z, mut max_z) =
                (first.0, first.0, first.2, first.2);
            for &p in base_list {
                if p.1 != min_y {
                    continue;
                }
                min_x = min_x.min(p.0);
                max_x = max_x.max(p.0);
                min_z = min_z.min(p.2);
                max_z = max_z.max(p.2);
            }
            let (bx0, bx1) = (min_x - *radius, max_x + *radius);
            let (by0, by1) = (min_y - *height, min_y + *height);
            let (bz0, bz1) = (min_z - *radius, max_z + *radius);
            for _ in 0..(*tries).max(0) {
                let p = (
                    next_between(ctx.rng, bx0, bx1),
                    next_between(ctx.rng, by0, by1),
                    next_between(ctx.rng, bz0, bz1),
                );
                let above = (p.0, p.1 + 1, p.2);
                let above_name = ctx.name_at(above);
                let ground_name = ctx.name_at(p);
                let above_ok = matches!(
                    above_name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" | "minecraft:vine"
                );
                let ground_solid = !matches!(
                    ground_name.as_str(),
                    "" | "minecraft:air"
                        | "minecraft:cave_air"
                        | "minecraft:void_air"
                        | "minecraft:water"
                        | "minecraft:lava"
                ) && !ctx.tags.contains("minecraft:leaves", &ground_name)
                    && !crate::layer3_decoration::vanilla::ir::is_non_motion_blocking(
                        &ground_name,
                        ctx.tags,
                    );
                if above_ok
                    && ground_solid
                    && ctx.access.motion_blocking_y(p.0, p.2, true, ctx.tags) + 1 <= above.1
                {
                    let state = provider.get(ctx.rng, ctx.access, above, ctx.tags);
                    ctx.set(above, state);
                    out.push(above);
                }
            }
        }
        TreeDecorator::AlterGround { provider } => {
            // 原版 `AlterGroundTreeDecorator`：只在最底层原木周围铺 4 个圆 + 5 个随机边缘圆，
            // 每列自 `dy=2` 向下找到第一个「可替换」位置替换一次。
            let Some(&first) = logs.first() else {
                return;
            };
            let min_y = logs.iter().map(|p| p.1).min().unwrap_or(first.1);
            let lowest: Vec<(i32, i32, i32)> = logs
                .iter()
                .copied()
                .filter(|p| p.1 == min_y)
                .collect();
            for pos in lowest {
                let corners = [
                    (pos.0 - 1, pos.1, pos.2 - 1),
                    (pos.0 + 2, pos.1, pos.2 - 1),
                    (pos.0 - 1, pos.1, pos.2 + 2),
                    (pos.0 + 2, pos.1, pos.2 + 2),
                ];
                for corner in corners {
                    place_ground_circle(ctx, provider, corner, out);
                }
                for _ in 0..5 {
                    let placement = ctx.rng.next_i32_bound(64);
                    let xx = placement % 8;
                    let zz = placement / 8;
                    if xx == 0 || xx == 7 || zz == 0 || zz == 7 {
                        place_ground_circle(
                            ctx,
                            provider,
                            (pos.0 - 3 + xx, pos.1, pos.2 - 3 + zz),
                            out,
                        );
                    }
                }
            }
        }
        TreeDecorator::Beehive { probability } => {
            if logs.is_empty() || ctx.rng.next_f32() >= *probability {
                return;
            }
            let hive_y = if let Some(first_leaf) = foliage.first() {
                (first_leaf.1 - 1).max(logs[0].1 + 1)
            } else {
                let last_log_y = logs.last().map_or(0, |p| p.1);
                (logs[0].1 + 1 + ctx.rng.next_i32_bound(3)).min(last_log_y)
            };
            let spawn_dirs = [(1, 0), (0, 1), (-1, 0)]; // East, South, West
            let mut candidates: Vec<(i32, i32, i32)> = Vec::new();
            for &p in logs.iter().filter(|p| p.1 == hive_y) {
                for d in spawn_dirs {
                    candidates.push((p.0 + d.0, p.1, p.2 + d.1));
                }
            }
            if candidates.is_empty() {
                return;
            }
            for i in (1..candidates.len()).rev() {
                let j = ctx.rng.next_i32_bound((i + 1) as i32) as usize;
                candidates.swap(i, j);
            }
            for pos in candidates {
                let in_front = (pos.0, pos.1, pos.2 + 1); // South
                if ctx.access.is_air(pos.0, pos.1, pos.2)
                    && ctx.access.is_air(in_front.0, in_front.1, in_front.2)
                {
                    ctx.set(
                        pos,
                        resolve_state(
                            "minecraft:bee_nest",
                            &std::collections::BTreeMap::from([
                                ("facing".to_string(), "south".to_string()),
                                ("honey_level".to_string(), "0".to_string()),
                            ]),
                        ),
                    );
                    let num_bees = 2 + ctx.rng.next_i32_bound(2);
                    for _ in 0..num_bees {
                        let _ = ctx.rng.next_i32_bound(599);
                    }
                    out.push(pos);
                    break;
                }
            }
        }
        TreeDecorator::LeaveVine { probability } => {
            // 原版顺序：West(east), East(west), North(south), South(north)，每次先掷骰再判 is_air，向下垂挂 4 格。
            let dirs = [
                ((-1, 0), "east"),
                ((1, 0), "west"),
                ((0, -1), "south"),
                ((0, 1), "north"),
            ];
            for &p in foliage {
                for (d, face) in dirs {
                    if ctx.rng.next_f32() < *probability {
                        let target = (p.0 + d.0, p.1, p.2 + d.1);
                        if ctx.access.is_air(target.0, target.1, target.2) {
                            let state = resolve_state(
                                "minecraft:vine",
                                &std::collections::BTreeMap::from([(
                                    face.to_string(),
                                    "true".to_string(),
                                )]),
                            );
                            ctx.set(target, state);
                            out.push(target);
                            let mut cur = (target.0, target.1 - 1, target.2);
                            for _ in 0..4 {
                                if !ctx.access.is_air(cur.0, cur.1, cur.2) {
                                    break;
                                }
                                ctx.set(cur, state);
                                out.push(cur);
                                cur.1 -= 1;
                            }
                        }
                    }
                }
            }
        }
        TreeDecorator::TrunkVine => {
            let dirs = [
                ((-1, 0), "east"),
                ((1, 0), "west"),
                ((0, -1), "south"),
                ((0, 1), "north"),
            ];
            for &p in logs {
                for (d, face) in dirs {
                    if ctx.rng.next_i32_bound(3) > 0 {
                        let target = (p.0 + d.0, p.1, p.2 + d.1);
                        if ctx.access.is_air(target.0, target.1, target.2) {
                            let state = resolve_state(
                                "minecraft:vine",
                                &std::collections::BTreeMap::from([(
                                    face.to_string(),
                                    "true".to_string(),
                                )]),
                            );
                            ctx.set(target, state);
                            out.push(target);
                        }
                    }
                }
            }
        }
        TreeDecorator::Cocoa { probability } => {
            if ctx.rng.next_f32() >= *probability || logs.is_empty() {
                return;
            }
            let tree_y = logs[0].1;
            // 原版 `horizontal_worldgen`: North, East, South, West；挂在 opposite 侧，facing 指向原木。
            let dirs = [
                ((0, 1), "north"),
                ((-1, 0), "east"),
                ((0, -1), "south"),
                ((1, 0), "west"),
            ];
            for &p in logs.iter().filter(|p| p.1 - tree_y <= 2) {
                for (opp, facing) in dirs {
                    if ctx.rng.next_f32() <= 0.25 {
                        let q = (p.0 + opp.0, p.1, p.2 + opp.1);
                        if ctx.access.is_air(q.0, q.1, q.2) {
                            let age = ctx.rng.next_i32_bound(3).to_string();
                            ctx.set(
                                q,
                                resolve_state(
                                    "minecraft:cocoa",
                                    &std::collections::BTreeMap::from([
                                        ("age".to_string(), age),
                                        ("facing".to_string(), facing.to_string()),
                                    ]),
                                ),
                            );
                            out.push(q);
                        }
                    }
                }
            }
        }
        TreeDecorator::AttachedToLeaves {
            provider,
            probability,
            directions,
        } => {
            for &p in foliage {
                if ctx.rng.next_f32() >= *probability {
                    continue;
                }
                for d in directions {
                    let q = (p.0 + d[0], p.1 + d[1], p.2 + d[2]);
                    if ctx.access.is_air(q.0, q.1, q.2) {
                        let state = provider.get(ctx.rng, ctx.access, q, ctx.tags);
                        if state.0 != 0 {
                            ctx.set(q, state);
                            out.push(q);
                        }
                        break;
                    }
                }
            }
        }
        TreeDecorator::AttachedToLogs {
            provider,
            probability,
            directions,
        } => {
            if directions.is_empty() || logs.is_empty() {
                return;
            }
            let mut shuffled = logs.to_vec();
            for i in (1..shuffled.len()).rev() {
                let j = ctx.rng.next_i32_bound((i + 1) as i32) as usize;
                shuffled.swap(i, j);
            }
            for p in shuffled {
                let d = directions[ctx.rng.next_i32_bound(directions.len() as i32) as usize];
                let q = (p.0 + d[0], p.1 + d[1], p.2 + d[2]);
                if ctx.rng.next_f32() <= *probability && ctx.access.is_air(q.0, q.1, q.2) {
                    let state = provider.get(ctx.rng, ctx.access, q, ctx.tags);
                    if state.0 != 0 {
                        ctx.set(q, state);
                        out.push(q);
                    }
                }
            }
        }
    }
}

/// 原版 `AlterGroundTreeDecorator::placeCircle`：5x5 去角。
fn place_ground_circle(
    ctx: &mut TreeCtx<'_, '_>,
    provider: &StateProvider,
    center: (i32, i32, i32),
    out: &mut Vec<(i32, i32, i32)>,
) {
    for xx in -2i32..=2 {
        for zz in -2i32..=2 {
            if xx.abs() == 2 && zz.abs() == 2 {
                continue;
            }
            place_ground_at(
                ctx,
                provider,
                (center.0 + xx, center.1, center.2 + zz),
                out,
            );
        }
    }
}

/// 原版 `AlterGroundTreeDecorator::placeBlockAt`：自 `dy=2` 向下找第一个可替换位置。
fn place_ground_at(
    ctx: &mut TreeCtx<'_, '_>,
    provider: &StateProvider,
    pos: (i32, i32, i32),
    out: &mut Vec<(i32, i32, i32)>,
) {
    for dy in (0..=5).rev() {
        let cursor = (pos.0, pos.1 + dy - 3, pos.2);
        let TreeCtx {
            access,
            rng,
            tags,
            ..
        } = ctx;
        if let Some(state) = provider.get_optional(rng, access, cursor, tags) {
            access.set(cursor.0, cursor.1, cursor.2, state);
            out.push(cursor);
            break;
        }
        if !access.is_air(cursor.0, cursor.1, cursor.2) && dy - 3 < 0 {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// 树叶 distance BFS
// ---------------------------------------------------------------------------

/// 复刻 OpenJDK `java.util.HashSet<BlockPos>` 桶与扩容遍历顺序。
#[derive(Clone, Debug)]
struct JavaBlockPosHashSet {
    buckets: Vec<Vec<(i32, (i32, i32, i32))>>,
    len: usize,
    threshold: usize,
}

impl Default for JavaBlockPosHashSet {
    fn default() -> Self {
        Self::new()
    }
}

impl JavaBlockPosHashSet {
    fn new() -> Self {
        Self {
            buckets: vec![Vec::new(); 16],
            len: 0,
            threshold: 12,
        }
    }

    const fn hash(pos: (i32, i32, i32)) -> i32 {
        let h = pos
            .1
            .wrapping_add(pos.2.wrapping_mul(31))
            .wrapping_mul(31)
            .wrapping_add(pos.0);
        h ^ ((h as u32 >> 16) as i32)
    }

    fn insert(&mut self, pos: (i32, i32, i32)) -> bool {
        let hash = Self::hash(pos);
        let cap = self.buckets.len();
        let idx = (hash as usize) & (cap - 1);
        if self.buckets[idx].iter().any(|&(_, p)| p == pos) {
            return false;
        }
        self.buckets[idx].push((hash, pos));
        self.len += 1;
        if self.len > self.threshold {
            self.resize();
        }
        true
    }

    const fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn pop_first(&mut self) -> Option<(i32, i32, i32)> {
        for bucket in &mut self.buckets {
            if !bucket.is_empty() {
                self.len -= 1;
                return Some(bucket.remove(0).1);
            }
        }
        None
    }

    fn into_vec(self) -> Vec<(i32, i32, i32)> {
        let mut out = Vec::with_capacity(self.len);
        for bucket in self.buckets {
            for (_, pos) in bucket {
                out.push(pos);
            }
        }
        out
    }

    fn resize(&mut self) {
        let old_cap = self.buckets.len();
        let new_cap = old_cap << 1;
        self.threshold <<= 1;
        let mut new_buckets = vec![Vec::new(); new_cap];
        for (j, bucket) in self.buckets.drain(..).enumerate() {
            for (hash, pos) in bucket {
                if (hash as usize & old_cap) == 0 {
                    new_buckets[j].push((hash, pos));
                } else {
                    new_buckets[j + old_cap].push((hash, pos));
                }
            }
        }
        self.buckets = new_buckets;
    }
}

impl FromIterator<(i32, i32, i32)> for JavaBlockPosHashSet {
    fn from_iter<T: IntoIterator<Item = (i32, i32, i32)>>(iter: T) -> Self {
        let mut set = Self::new();
        for pos in iter {
            set.insert(pos);
        }
        set
    }
}

/// 原版 `TreeFeature::update_leaves` 1:1 移植：在 (logs + roots + foliage + decorations)
/// 的包围盒内按 7 级 `JavaBlockPosHashSet` 桶扩散，完整复刻原版/PumpkinMC 的距离写入顺序。
fn update_leaf_distances(
    ctx: &mut TreeCtx<'_, '_>,
    logs: &[(i32, i32, i32)],
    foliage: &[(i32, i32, i32)],
    decorations: &[(i32, i32, i32)],
) {
    if logs.is_empty() && foliage.is_empty() {
        return;
    }
    let (mut min_x, mut min_y, mut min_z) = (i32::MAX, i32::MAX, i32::MAX);
    let (mut max_x, mut max_y, mut max_z) = (i32::MIN, i32::MIN, i32::MIN);
    for &p in logs.iter().chain(foliage.iter()).chain(decorations.iter()) {
        min_x = min_x.min(p.0);
        min_y = min_y.min(p.1);
        min_z = min_z.min(p.2);
        max_x = max_x.max(p.0);
        max_y = max_y.max(p.1);
        max_z = max_z.max(p.2);
    }
    let x_span = (max_x - min_x + 1) as usize;
    let y_span = (max_y - min_y + 1) as usize;
    let z_span = (max_z - min_z + 1) as usize;
    let mut shape = vec![false; x_span * y_span * z_span];
    let get_idx = |p: (i32, i32, i32)| -> Option<usize> {
        (p.0 >= min_x && p.0 <= max_x && p.1 >= min_y && p.1 <= max_y && p.2 >= min_z && p.2 <= max_z)
            .then(|| {
                (((p.0 - min_x) as usize * y_span + (p.1 - min_y) as usize) * z_span)
                    + (p.2 - min_z) as usize
            })
    };

    for &p in decorations {
        if let Some(idx) = get_idx(p) {
            shape[idx] = true;
        }
    }

    let mut to_check: [JavaBlockPosHashSet; 7] = Default::default();
    for &p in logs {
        to_check[0].insert(p);
    }

    let mut smallest = 0usize;
    loop {
        while smallest >= 7 || !to_check[smallest].is_empty() {
            if smallest >= 7 {
                return;
            }
            let Some(pos) = to_check[smallest].pop_first() else {
                break;
            };
            let Some(idx) = get_idx(pos) else {
                continue;
            };
            if smallest != 0 {
                if let Some(entry) = block_name(ctx.get(pos)) {
                    if ctx.tags.contains("minecraft:leaves", &entry.name) {
                        let mut props = state_map(&entry);
                        props.insert("distance".to_string(), smallest.to_string());
                        let state = resolve_state(&entry.name, &props);
                        ctx.set(pos, state);
                    }
                }
            }
            shape[idx] = true;
            for (dx, dy, dz) in [
                (0, -1, 0),
                (0, 1, 0),
                (0, 0, -1),
                (0, 0, 1),
                (-1, 0, 0),
                (1, 0, 0),
            ] {
                let nb = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let Some(n_idx) = get_idx(nb) else {
                    continue;
                };
                if shape[n_idx] {
                    continue;
                }
                let Some(entry) = block_name(ctx.get(nb)) else {
                    continue;
                };
                let existing_dist = if ctx.tags.contains("minecraft:logs", &entry.name)
                    || ctx
                        .tags
                        .contains("minecraft:prevents_nearby_leaf_decay", &entry.name)
                {
                    Some(0usize)
                } else if ctx.tags.contains("minecraft:leaves", &entry.name) {
                    let props = state_map(&entry);
                    let d = props
                        .get("distance")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(7);
                    Some(d)
                } else {
                    None
                };
                if let Some(d) = existing_dist {
                    let nd = d.min(smallest + 1);
                    if nd < 7 {
                        to_check[nd].insert(nb);
                        smallest = smallest.min(nd);
                    }
                }
            }
        }
        smallest += 1;
    }
}

/// 红树根系 placer（PumpkinMC `MangroveRootPlacer` 1:1 移植）。
fn generate_mangrove_roots(
    rp: &MangroveRootPlacerConfig,
    access: &mut FeatureAccess<'_>,
    rng: &mut ChunkRandom,
    tags: &BlockTags,
    pos: (i32, i32, i32),
    trunk_pos: (i32, i32, i32),
) -> Option<Vec<(i32, i32, i32)>> {
    let matches_list = |list: &[String], name: &str| -> bool {
        let jname = java_canonical_name(name);
        list.iter().any(|item| {
            if let Some(tag) = item.strip_prefix('#') {
                tags.contains(tag, name)
            } else {
                item == name || item == jname
            }
        })
    };
    let can_grow_through = |access: &FeatureAccess<'_>, p: (i32, i32, i32)| -> bool {
        let name = block_name(access.get(p.0, p.1, p.2))
            .map(|e| e.name.clone())
            .unwrap_or_default();
        matches!(name.as_str(), "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
            || tags.contains("minecraft:replaceable_by_trees", &name)
            || matches_list(&rp.can_grow_through, &name)
    };

    let mut roots: Vec<(i32, i32, i32)> = Vec::new();
    let mut walker = pos;
    while walker.1 < trunk_pos.1 {
        if !can_grow_through(access, walker) {
            return None;
        }
        walker.1 += 1;
    }
    roots.push((trunk_pos.0, trunk_pos.1 - 1, trunk_pos.2));

    #[allow(clippy::too_many_arguments)]
    fn can_grow(
        rp: &MangroveRootPlacerConfig,
        access: &FeatureAccess<'_>,
        rng: &mut ChunkRandom,
        tags: &BlockTags,
        p: (i32, i32, i32),
        dir: (i32, i32),
        origin: (i32, i32, i32),
        offshoots: &mut Vec<(i32, i32, i32)>,
        len: i32,
    ) -> bool {
        if len == rp.max_root_length || offshoots.len() > rp.max_root_length.max(0) as usize {
            return false;
        }
        let down = (p.0, p.1 - 1, p.2);
        let sideways = (p.0 + dir.0, p.1, p.2 + dir.1);
        let dist = (p.0 - origin.0).abs() + (p.1 - origin.1).abs() + (p.2 - origin.2).abs();
        let nexts = if dist > rp.max_root_width - 3 && dist <= rp.max_root_width {
            if rng.next_f32() < rp.random_skew_chance {
                vec![down, (sideways.0, sideways.1 - 1, sideways.2)]
            } else {
                vec![down]
            }
        } else if dist > rp.max_root_width || rng.next_f32() < rp.random_skew_chance {
            vec![down]
        } else if rng.next_bool() {
            vec![sideways]
        } else {
            vec![down]
        };
        for next in nexts {
            let name = block_name(access.get(next.0, next.1, next.2))
                .map(|e| e.name.clone())
                .unwrap_or_default();
            let jname = java_canonical_name(&name);
            let ok = matches!(
                name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            ) || tags.contains("minecraft:replaceable_by_trees", &name)
                || rp.can_grow_through.iter().any(|item| {
                    if let Some(tag) = item.strip_prefix('#') {
                        tags.contains(tag, &name)
                    } else {
                        item == &name || item == jname
                    }
                });
            if ok {
                offshoots.push(next);
                if !can_grow(rp, access, rng, tags, next, dir, origin, offshoots, len + 1) {
                    return false;
                }
            }
        }
        true
    }

    // North, East, South, West (`horizontal_worldgen`)
    for dir in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
        let start = (trunk_pos.0 + dir.0, trunk_pos.1, trunk_pos.2 + dir.1);
        let mut offshoots = Vec::new();
        if !can_grow(rp, access, rng, tags, start, dir, trunk_pos, &mut offshoots, 0) {
            return None;
        }
        roots.extend(offshoots);
        roots.push(start);
    }

    let mut placed = Vec::new();
    for root_pos in roots {
        let existing_name = block_name(access.get(root_pos.0, root_pos.1, root_pos.2))
            .map(|e| e.name.clone())
            .unwrap_or_default();
        if matches_list(&rp.muddy_roots_in, &existing_name) {
            let state = rp.muddy_roots_provider.get(rng, access, root_pos, tags);
            access.set(root_pos.0, root_pos.1, root_pos.2, state);
            placed.push(root_pos);
            continue;
        }
        if !can_grow_through(access, root_pos) {
            continue;
        }
        let mut state = rp.root_provider.get(rng, access, root_pos, tags);
        if existing_name == "minecraft:water" {
            state = with_property(state, "waterlogged", "true");
        }
        access.set(root_pos.0, root_pos.1, root_pos.2, state);
        placed.push(root_pos);
        if let Some(above_provider) = &rp.above_root_provider {
            let above = (root_pos.0, root_pos.1 + 1, root_pos.2);
            if rng.next_f32() < rp.above_root_placement_chance
                && access.is_air(above.0, above.1, above.2)
            {
                let above_state = above_provider.get(rng, access, above, tags);
                access.set(above.0, above.1, above.2, above_state);
            }
        }
    }
    Some(placed)
}
