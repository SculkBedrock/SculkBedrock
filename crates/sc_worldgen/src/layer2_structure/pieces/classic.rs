//! 小/中型经典结构程序化 Piece 生成器（DesertWell, DesertPyramid, SwampHut, JungleTemple, Igloo, RuinedPortal, Shipwreck, OceanRuin, BuriedTreasure, NetherFossil）。

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;

use super::PieceCollector;

#[inline]
fn blk(name: &str) -> BlockRuntimeId {
    BlockRuntimeId(resolve_or_register_default(name))
}

#[inline]
fn air() -> BlockRuntimeId {
    BlockRuntimeId(air_runtime_id())
}

/// 沙漠水井（5x5 底盘 + 十字水槽 + 沙石四柱顶盖）。
pub fn build_desert_well(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let sandstone = blk("minecraft:sandstone");
    let water = blk("minecraft:water");
    let slab = blk("minecraft:sandstone_slab");
    out.register_box(ax - 2, ay - 2, az - 2, ax + 2, ay + 4, az + 2);

    // 底座 (-2..=2, ay-2..=ay)
    out.fill_box(ax - 2, ay - 2, az - 2, ax + 2, ay, az + 2, sandstone);
    // 十字水槽与中心水源
    for (dx, dz) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)] {
        out.set(ax + dx, ay, az + dz, water);
        out.set(ax + dx, ay + 1, az + dz, air());
    }
    // 四角石柱与顶盖
    for (dx, dz) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
        for y in (ay + 1)..=(ay + 3) {
            out.set(ax + dx, y, az + dz, sandstone);
        }
    }
    out.fill_box(ax - 1, ay + 4, az - 1, ax + 1, ay + 4, az + 1, sandstone);
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            if dx.abs() == 2 || dz.abs() == 2 {
                out.set(ax + dx, ay + 1, az + dz, slab);
            }
        }
    }
}

/// 沙漠神殿（21x21 阶梯砂岩金字塔 + 地下秘室/压力板/TNT）。
pub fn build_desert_pyramid(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let sandstone = blk("minecraft:sandstone");
    let cut_sandstone = blk("minecraft:cut_sandstone");
    let orange_terracotta = blk("minecraft:orange_terracotta");
    let blue_terracotta = blk("minecraft:blue_terracotta");
    let tnt = blk("minecraft:tnt");

    out.register_box(ax - 10, ay - 12, az - 10, ax + 10, ay + 10, az + 10);
    out.fill_box(ax - 10, ay - 4, az - 10, ax + 10, ay, az + 10, sandstone);
    out.fill_box(ax - 9, ay + 1, az - 9, ax + 9, ay + 7, az + 9, air());

    // 阶梯锥顶
    for step in 0..9 {
        let r = 10 - step;
        out.fill_box(ax - r, ay + step, az - r, ax + r, ay + step, az + r, sandstone);
        if r > 2 {
            out.fill_box(
                ax - r + 1,
                ay + step,
                az - r + 1,
                ax + r - 1,
                ay + step,
                az + r - 1,
                air(),
            );
        }
    }
    // 两侧双塔与中心图案
    for sx in [-8, 8] {
        out.fill_box(ax + sx - 2, ay, az - 10, ax + sx + 2, ay + 9, az - 6, cut_sandstone);
        out.set(ax + sx, ay + 7, az - 10, orange_terracotta);
    }
    out.set(ax, ay + 1, az, blue_terracotta);
    // 地下秘室 + TNT 井
    out.fill_box(ax - 2, ay - 12, az - 2, ax + 2, ay - 1, az + 2, sandstone);
    out.fill_box(ax - 1, ay - 10, az - 1, ax + 1, ay - 1, az + 1, air());
    out.fill_box(ax - 1, ay - 11, az - 1, ax + 1, ay - 11, az + 1, tnt);
}

/// 沼泽女巫小屋（橡木桩 + 云杉木板屋 + 炼药锅/工作台）。
pub fn build_swamp_hut(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let spruce = blk("minecraft:spruce_planks");
    let oak_log = blk("minecraft:oak_log");
    let fence = blk("minecraft:oak_fence");
    let cauldron = blk("minecraft:cauldron");
    let crafting = blk("minecraft:crafting_table");

    out.register_box(ax - 3, ay - 3, az - 3, ax + 3, ay + 5, az + 4);
    for (dx, dz) in [(-3, -3), (3, -3), (-3, 4), (3, 4)] {
        out.fill_box(ax + dx, ay - 3, az + dz, ax + dx, ay + 3, az + dz, oak_log);
    }
    out.fill_box(ax - 3, ay, az - 3, ax + 3, ay, az + 4, spruce);
    out.fill_box(ax - 3, ay + 1, az - 3, ax + 3, ay + 3, az + 4, spruce);
    out.fill_box(ax - 2, ay + 1, az - 2, ax + 2, ay + 3, az + 3, air());
    out.fill_box(ax - 3, ay + 4, az - 3, ax + 3, ay + 4, az + 4, spruce);
    out.set(ax, ay + 1, az + 1, cauldron);
    out.set(ax + 1, ay + 1, az + 1, crafting);
    out.set(ax - 1, ay + 1, az - 3, fence);
}

/// 丛林神庙（12x15 苔石/圆石二层密室）。
pub fn build_jungle_temple(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let moss = blk("minecraft:mossy_cobblestone");
    let cobble = blk("minecraft:cobblestone");
    out.register_box(ax - 6, ay - 3, az - 7, ax + 6, ay + 9, az + 7);
    out.fill_box(ax - 6, ay - 3, az - 7, ax + 6, ay + 8, az + 7, moss);
    out.fill_box(ax - 4, ay + 1, az - 5, ax + 4, ay + 6, az + 5, air());
    out.fill_box(ax - 5, ay, az - 6, ax + 5, ay, az + 6, cobble);
    out.fill_box(ax - 3, ay + 8, az - 4, ax + 3, ay + 9, az + 4, cobble);
    out.set(ax, ay + 1, az - 7, air());
    out.set(ax, ay + 2, az - 7, air());
}

/// 雪屋（雪块穹顶 + 红毯 + 熔炉工作台床）。
pub fn build_igloo(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let snow = blk("minecraft:snow");
    let ice = blk("minecraft:ice");
    let furnace = blk("minecraft:furnace");
    let carpet = blk("minecraft:red_carpet");
    out.register_box(ax - 4, ay - 1, az - 4, ax + 4, ay + 5, az + 4);

    for dx in -3..=3i32 {
        for dz in -3..=3i32 {
            for dy in 0..=4i32 {
                let r_sq = dx * dx + dz * dz + dy * dy;
                if (7..=12).contains(&r_sq) {
                    out.set(ax + dx, ay + dy, az + dz, snow);
                } else if r_sq < 7 && dy > 0 {
                    out.set(ax + dx, ay + dy, az + dz, air());
                }
            }
            out.set(ax + dx, ay, az + dz, snow);
        }
    }
    out.set(ax + 3, ay + 2, az, ice);
    out.set(ax - 3, ay + 2, az, ice);
    out.set(ax, ay + 1, az, carpet);
    out.set(ax - 2, ay + 1, az + 1, furnace);
    out.set(ax, ay + 1, az - 3, air());
    out.set(ax, ay + 2, az - 3, air());
}

/// 废弃下界传送门（黑曜石 + 哭泣黑曜石 + 地狱岩 + 金块顶）。
pub fn build_ruined_portal(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let obsidian = blk("minecraft:obsidian");
    let crying = blk("minecraft:crying_obsidian");
    let netherrack = blk("minecraft:netherrack");
    let gold = blk("minecraft:gold_block");
    let magma = blk("minecraft:magma");
    out.register_box(ax - 5, ay - 1, az - 5, ax + 5, ay + 8, az + 5);

    for dx in -4..=4 {
        for dz in -4..=4 {
            if dx * dx + dz * dz <= 18 {
                let blk_pick = if (dx + dz) % 3 == 0 { magma } else { netherrack };
                out.set(ax + dx, ay, az + dz, blk_pick);
            }
        }
    }
    for dx in -2..=2 {
        out.set(ax + dx, ay + 1, az, obsidian);
    }
    for dy in 2..=5 {
        out.set(ax - 2, ay + dy, az, if dy == 4 { crying } else { obsidian });
        if dy <= 4 {
            out.set(ax + 2, ay + dy, az, obsidian);
        }
    }
    out.set(ax - 1, ay + 5, az, obsidian);
    out.set(ax, ay + 6, az, gold);
}

/// 沉船、海底废墟、埋藏宝藏与下界化石。
pub fn build_shipwreck(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let oak = blk("minecraft:oak_planks");
    let dark_log = blk("minecraft:dark_oak_log");
    let chest = blk("minecraft:chest");
    out.register_box(ax - 4, ay - 2, az - 10, ax + 4, ay + 12, az + 10);
    out.fill_box(ax - 3, ay, az - 8, ax + 3, ay + 3, az + 8, oak);
    out.fill_box(ax - 2, ay + 1, az - 7, ax + 2, ay + 3, az + 7, air());
    out.fill_box(ax, ay, az, ax, ay + 11, az, dark_log);
    out.set(ax + 1, ay + 1, az - 3, chest);
}

pub fn build_ocean_ruin(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let stone_bricks = blk("minecraft:stone_bricks");
    let magma = blk("minecraft:magma");
    let lantern = blk("minecraft:sea_lantern");
    out.register_box(ax - 4, ay, az - 4, ax + 4, ay + 5, az + 4);
    out.fill_box(ax - 3, ay, az - 3, ax + 3, ay + 4, az + 3, stone_bricks);
    out.fill_box(ax - 2, ay + 1, az - 2, ax + 2, ay + 3, az + 2, air());
    out.set(ax, ay, az, magma);
    out.set(ax, ay + 4, az, lantern);
}

pub fn build_buried_treasure(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let chest = blk("minecraft:chest");
    out.register_box(ax - 1, ay - 1, az - 1, ax + 1, ay + 1, az + 1);
    out.set(ax, ay, az, chest);
}

pub fn build_nether_fossil(out: &mut PieceCollector, ax: i32, ay: i32, az: i32) {
    let bone = blk("minecraft:bone_block");
    out.register_box(ax - 3, ay, az - 4, ax + 3, ay + 5, az + 4);
    for dz in (-3..=3).step_by(2) {
        for dy in 0..=3 {
            out.set(ax - 2, ay + dy, az + dz, bone);
            out.set(ax + 2, ay + dy, az + dz, bone);
        }
        out.fill_box(ax - 1, ay + 4, az + dz, ax + 1, ay + 4, az + dz, bone);
    }
}
