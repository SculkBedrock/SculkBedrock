//! 中/大型复杂原版结构程序化扩展生成器（Village, PillagerOutpost, OceanMonument, WoodlandMansion, Stronghold, Mineshaft, TrailRuins, AncientCity, TrialChambers, NetherFortress, BastionRemnant, EndCity）。

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;

use crate::random::ChunkRandom;

use super::PieceCollector;

#[inline]
fn blk(name: &str) -> BlockRuntimeId {
    BlockRuntimeId(resolve_or_register_default(name))
}

#[inline]
fn air() -> BlockRuntimeId {
    BlockRuntimeId(air_runtime_id())
}

/// 村庄主体核心片（中心水井 + 道路 + 3~5 栋标准木石农舍，按邻居高度图自动找地面）。
pub fn build_village(
    out: &mut PieceCollector,
    ax: i32,
    az: i32,
    surface_fn: &dyn Fn(i32, i32) -> i32,
    start_seed: i64,
    is_desert: bool,
) {
    let (wall, trim, roof, path) = if is_desert {
        (
            blk("minecraft:sandstone"),
            blk("minecraft:cut_sandstone"),
            blk("minecraft:smooth_sandstone"),
            blk("minecraft:sandstone"),
        )
    } else {
        (
            blk("minecraft:oak_planks"),
            blk("minecraft:oak_log"),
            blk("minecraft:cobblestone"),
            blk("minecraft:grass_path"),
        )
    };
    let water = blk("minecraft:water");
    let glass = blk("minecraft:glass_pane");

    let center_y = surface_fn(ax, az).max(63);
    out.register_box(ax - 22, center_y - 4, az - 22, ax + 22, center_y + 10, az + 22);

    // 1. 中心村井 (5x5)
    out.fill_box(ax - 2, center_y - 4, az - 2, ax + 2, center_y, az + 2, roof);
    out.fill_box(ax - 1, center_y - 3, az - 1, ax + 1, center_y, az + 1, water);
    for (dx, dz) in [(-2, -2), (2, -2), (-2, 2), (2, 2)] {
        out.fill_box(ax + dx, center_y + 1, az + dz, ax + dx, center_y + 3, az + dz, trim);
    }
    out.fill_box(ax - 2, center_y + 4, az - 2, ax + 2, center_y + 4, az + 2, roof);

    // 2. 十字主干土径（沿地面起伏贴地放置）
    for d in -20i32..=20 {
        if d.abs() >= 3 {
            let py_x = surface_fn(ax + d, az);
            out.set(ax + d, py_x, az, path);
            out.set(ax + d, py_x, az + 1, path);
            let py_z = surface_fn(ax, az + d);
            out.set(ax, py_z, az + d, path);
            out.set(ax + 1, py_z, az + d, path);
        }
    }

    // 3. 四象限村舍
    let mut rng = ChunkRandom::new(start_seed, false);
    for (hx, hz) in [(ax + 10, az + 9), (ax - 11, az + 9), (ax + 10, az - 10), (ax - 11, az - 10)] {
        if rng.next_i32_bound(5) == 0 {
            continue;
        }
        let hy = surface_fn(hx, hz).max(63);
        out.fill_box(hx - 3, hy - 2, hz - 3, hx + 3, hy, hz + 3, roof);
        out.fill_box(hx - 3, hy + 1, hz - 3, hx + 3, hy + 4, hz + 3, wall);
        out.fill_box(hx - 2, hy + 1, hz - 2, hx + 2, hy + 3, hz + 2, air());
        out.fill_box(hx - 3, hy + 4, hz - 3, hx + 3, hy + 4, hz + 3, roof);
        for (px, pz) in [(hx - 3, hz - 3), (hx + 3, hz - 3), (hx - 3, hz + 3), (hx + 3, hz + 3)] {
            out.fill_box(px, hy + 1, pz, px, hy + 4, pz, trim);
        }
        out.set(hx, hy + 2, hz - 3, glass);
        out.set(hx, hy + 1, hz + 3, air());
        out.set(hx, hy + 2, hz + 3, air());
    }
}

/// 掠夺者前哨站（4 层深色橡木+圆石岗哨塔）。
pub fn build_pillager_outpost(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let cobble = blk("minecraft:cobblestone");
    let dark_log = blk("minecraft:dark_oak_log");
    let dark_planks = blk("minecraft:dark_oak_planks");
    let birch = blk("minecraft:birch_planks");
    let fence = blk("minecraft:dark_oak_fence");
    out.register_box(ax - 7, ay - 3, az - 7, ax + 7, ay + 20, az + 7);

    out.fill_box(ax - 5, ay - 3, az - 5, ax + 5, ay + 4, az + 5, cobble);
    out.fill_box(ax - 4, ay + 1, az - 4, ax + 4, ay + 4, az + 4, air());
    out.fill_box(ax - 4, ay + 5, az - 4, ax + 4, ay + 13, az + 4, dark_planks);
    out.fill_box(ax - 3, ay + 6, az - 3, ax + 3, ay + 12, az + 3, air());
    for (px, pz) in [(-4, -4), (4, -4), (-4, 4), (4, 4)] {
        out.fill_box(ax + px, ay + 1, az + pz, ax + px, ay + 16, az + pz, dark_log);
    }
    out.fill_box(ax - 6, ay + 14, az - 6, ax + 6, ay + 14, az + 6, dark_planks);
    out.fill_box(ax - 5, ay + 15, az - 5, ax + 5, ay + 15, az + 5, fence);
    out.fill_box(ax - 4, ay + 16, az - 4, ax + 4, ay + 19, az + 4, air());
    out.fill_box(ax - 5, ay + 19, az - 5, ax + 5, ay + 19, az + 5, birch);
}

/// 海底神殿（阶梯海晶石大殿 + 海晶灯）。
pub fn build_ocean_monument(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let prismarine = blk("minecraft:prismarine");
    let bricks = blk("minecraft:prismarine_bricks");
    let dark_prismarine = blk("minecraft:dark_prismarine");
    let lantern = blk("minecraft:sea_lantern");
    let gold = blk("minecraft:gold_block");

    let base_y = ay.clamp(36, 48);
    out.register_box(ax - 22, base_y, az - 22, ax + 22, base_y + 20, az + 22);
    out.fill_box(ax - 22, base_y, az - 22, ax + 22, base_y + 2, az + 22, prismarine);
    out.fill_box(ax - 16, base_y + 3, az - 16, ax + 16, base_y + 11, az + 16, bricks);
    out.fill_box(ax - 13, base_y + 4, az - 13, ax + 13, base_y + 10, az + 13, air());
    out.fill_box(ax - 8, base_y + 12, az - 8, ax + 8, base_y + 18, az + 8, dark_prismarine);
    out.fill_box(ax - 3, base_y + 5, az - 3, ax + 3, base_y + 9, az + 3, gold);
    out.set(ax, base_y + 19, az, lantern);
}

/// 林地府邸（3 层深色橡木与圆石大型宅邸主体）。
pub fn build_woodland_mansion(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let dark_planks = blk("minecraft:dark_oak_planks");
    let dark_log = blk("minecraft:dark_oak_log");
    let cobble = blk("minecraft:cobblestone");
    out.register_box(ax - 20, ay - 2, az - 20, ax + 20, ay + 24, az + 20);

    out.fill_box(ax - 20, ay - 2, az - 20, ax + 20, ay, az + 20, cobble);
    out.fill_box(ax - 18, ay + 1, az - 18, ax + 18, ay + 21, az + 18, dark_planks);
    for floor in [ay + 1, ay + 8, ay + 15] {
        out.fill_box(ax - 16, floor, az - 16, ax + 16, floor + 5, az + 16, air());
    }
    for (px, pz) in [(-18, -18), (18, -18), (-18, 18), (18, 18)] {
        out.fill_box(ax + px, ay, az + pz, ax + px, ay + 22, az + pz, dark_log);
    }
    out.fill_box(ax - 19, ay + 22, az - 19, ax + 19, ay + 22, az + 19, cobble);
}

/// 地下废弃矿井（支撑橡木框架 + 铁轨通道）。
pub fn build_mineshaft(out: &mut PieceCollector, ax: i32, ay: i32, az: i32, start_seed: i64) {
    let planks = blk("minecraft:oak_planks");
    let fence = blk("minecraft:oak_fence");
    let rail = blk("minecraft:rail");
    let torch = blk("minecraft:torch");
    out.register_box(ax - 18, ay, az - 18, ax + 18, ay + 6, az + 18);

    // 主通道 + 垂直岔道
    out.fill_box(ax - 16, ay, az - 1, ax + 16, ay + 3, az + 1, air());
    out.fill_box(ax - 16, ay - 1, az - 1, ax + 16, ay - 1, az + 1, planks);
    for wx in (ax - 16)..=(ax + 16) {
        out.set(wx, ay, az, rail);
        if wx.rem_euclid(4) == 0 {
            out.fill_box(wx, ay, az - 1, wx, ay + 2, az - 1, fence);
            out.fill_box(wx, ay, az + 1, wx, ay + 2, az + 1, fence);
            out.fill_box(wx, ay + 3, az - 1, wx, ay + 3, az + 1, planks);
            if wx.rem_euclid(8) == 0 {
                out.set(wx, ay + 2, az, torch);
            }
        }
    }
    let mut rng = ChunkRandom::new(start_seed, false);
    if rng.next_i32_bound(2) == 0 {
        out.fill_box(ax - 1, ay, az - 16, ax + 1, ay + 3, az + 16, air());
        out.fill_box(ax - 1, ay - 1, az - 16, ax + 1, ay - 1, az + 16, planks);
    }
}

/// 地下要塞（石砖走廊 + 铁栏 + 末地传送门房）。
pub fn build_stronghold(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let bricks = blk("minecraft:stone_bricks");
    let mossy = blk("minecraft:mossy_stone_bricks");
    let bars = blk("minecraft:iron_bars");
    let lava = blk("minecraft:lava");
    let frame = blk("minecraft:end_portal_frame");
    out.register_box(ax - 12, ay - 2, az - 12, ax + 12, ay + 8, az + 12);

    out.fill_box(ax - 6, ay - 1, az - 6, ax + 6, ay + 6, az + 6, bricks);
    out.fill_box(ax - 5, ay, az - 5, ax + 5, ay + 5, az + 5, air());
    out.fill_box(ax - 1, ay - 1, az - 1, ax + 1, ay - 1, az + 1, lava);
    for (dx, dz) in [
        (-2, -1), (-2, 0), (-2, 1),
        (2, -1), (2, 0), (2, 1),
        (-1, -2), (0, -2), (1, -2),
        (-1, 2), (0, 2), (1, 2),
    ] {
        out.set(ax + dx, ay + 1, az + dz, frame);
    }
    out.set(ax, ay + 1, az + 5, bars);
    out.set(ax + 5, ay, az + 5, mossy);
}

/// 古迹废墟（TrailRuins，泥砖/陶瓦地下遗址塔体）。
pub fn build_trail_ruins(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let mud_bricks = blk("minecraft:mud_bricks");
    let terracotta = blk("minecraft:terracotta");
    let gravel = blk("minecraft:suspicious_gravel");
    out.register_box(ax - 8, ay - 8, az - 8, ax + 8, ay + 4, az + 8);
    out.fill_box(ax - 5, ay - 6, az - 5, ax + 5, ay + 2, az + 5, mud_bricks);
    out.fill_box(ax - 3, ay - 5, az - 3, ax + 3, ay + 1, az + 3, terracotta);
    out.fill_box(ax - 2, ay - 4, az - 2, ax + 2, ay, az + 2, air());
    out.set(ax, ay - 4, az, gravel);
}

/// 远古城市（AncientCity，深板岩砖/幽匿块 + 中心强化深板岩传送门框架）。
pub fn build_ancient_city(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let ds_bricks = blk("minecraft:deepslate_bricks");
    let reinforced = blk("minecraft:reinforced_deepslate");
    let sculk = blk("minecraft:sculk");
    let soul_lantern = blk("minecraft:soul_lantern");
    out.register_box(ax - 20, ay - 2, az - 20, ax + 20, ay + 16, az + 20);

    out.fill_box(ax - 18, ay - 1, az - 18, ax + 18, ay, az + 18, ds_bricks);
    out.fill_box(ax - 16, ay + 1, az - 16, ax + 16, ay + 14, az + 16, air());
    out.fill_box(ax - 6, ay, az - 6, ax + 6, ay, az + 6, sculk);
    // 中心门架
    out.fill_box(ax - 8, ay + 1, az, ax + 8, ay + 9, az, reinforced);
    out.fill_box(ax - 6, ay + 2, az, ax + 6, ay + 7, az, air());
    out.set(ax - 7, ay + 1, az + 1, soul_lantern);
    out.set(ax + 7, ay + 1, az + 1, soul_lantern);
}

/// 试炼密室（TrialChambers，铜块/凝灰岩砖与灯柱大厅）。
pub fn build_trial_chambers(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let tuff_bricks = blk("minecraft:tuff_bricks");
    let copper_block = blk("minecraft:copper_block");
    let spawner = blk("minecraft:trial_spawner");
    let bulb = blk("minecraft:copper_bulb");
    out.register_box(ax - 14, ay - 2, az - 14, ax + 14, ay + 12, az + 14);

    out.fill_box(ax - 12, ay - 1, az - 12, ax + 12, ay + 10, az + 12, tuff_bricks);
    out.fill_box(ax - 10, ay + 1, az - 10, ax + 10, ay + 8, az + 10, air());
    out.fill_box(ax - 4, ay, az - 4, ax + 4, ay, az + 4, copper_block);
    out.set(ax, ay + 1, az, spawner);
    out.set(ax, ay + 8, az, bulb);
}

/// 下界要塞（NetherBricks 高架通道 + 烈焰人刷怪笼高台）。
pub fn build_nether_fortress(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let nbricks = blk("minecraft:nether_brick");
    let fence = blk("minecraft:nether_brick_fence");
    let spawner = blk("minecraft:mob_spawner");
    out.register_box(ax - 20, ay - 16, az - 20, ax + 20, ay + 12, az + 20);

    // 十字高架桥梁
    out.fill_box(ax - 18, ay, az - 2, ax + 18, ay, az + 2, nbricks);
    out.fill_box(ax - 2, ay, az - 18, ax + 2, ay, az + 18, nbricks);
    out.fill_box(ax - 4, ay, az - 4, ax + 4, ay + 1, az + 4, nbricks);
    out.fill_box(ax - 4, ay + 2, az - 4, ax + 4, ay + 2, az + 4, fence);
    out.fill_box(ax - 3, ay + 2, az - 3, ax + 3, ay + 2, az + 3, air());
    // 四角支撑桥墩向下延伸
    for (px, pz) in [(-4, -4), (4, -4), (-4, 4), (4, 4)] {
        out.fill_box(ax + px, ay - 16, az + pz, ax + px, ay - 1, az + pz, nbricks);
    }
    out.set(ax, ay + 2, az, spawner);
}

/// 猪灵堡垒遗迹（BastionRemnant，黑石砖/镶金黑石塔楼）。
pub fn build_bastion_remnant(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let bs_bricks = blk("minecraft:polished_blackstone_bricks");
    let gilded = blk("minecraft:gilded_blackstone");
    let gold = blk("minecraft:gold_block");
    out.register_box(ax - 14, ay - 4, az - 14, ax + 14, ay + 20, az + 14);

    out.fill_box(ax - 12, ay - 4, az - 12, ax + 12, ay + 16, az + 12, bs_bricks);
    out.fill_box(ax - 10, ay + 1, az - 10, ax + 10, ay + 15, az + 10, air());
    out.fill_box(ax - 3, ay, az - 3, ax + 3, ay + 2, az + 3, gilded);
    out.set(ax, ay + 3, az, gold);
}

/// 末地城（EndCity，紫珀块/末地石砖高塔）。
pub fn build_end_city(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let purpur = blk("minecraft:purpur_block");
    let end_bricks = blk("minecraft:end_bricks");
    let rod = blk("minecraft:end_rod");
    out.register_box(ax - 8, ay, az - 8, ax + 8, ay + 26, az + 8);

    out.fill_box(ax - 4, ay, az - 4, ax + 4, ay + 16, az + 4, purpur);
    out.fill_box(ax - 3, ay + 1, az - 3, ax + 3, ay + 15, az + 3, air());
    out.fill_box(ax - 5, ay + 16, az - 5, ax + 5, ay + 22, az + 5, end_bricks);
    out.fill_box(ax - 4, ay + 17, az - 4, ax + 4, ay + 21, az + 4, air());
    out.fill_box(ax - 5, ay + 23, az - 5, ax + 5, ay + 23, az + 5, purpur);
    out.set(ax, ay + 24, az, rod);
}
