//! PumpkinMC / 原版对齐的矿石特征生成（`OreFeature` 球囊脉 + `ScatteredOreFeature` 远古残骸 + `Emerald` 单点）。

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;
use sc_world::generation::view::GenerationView;

use crate::error::WorldgenError;
use crate::layer3_decoration::placement::view_block;
use crate::random::ChunkRandom;

#[derive(Clone, Debug)]
pub struct OreReplaceTarget {
    pub replace_targets: Vec<u32>,
    pub state: BlockRuntimeId,
}

#[derive(Clone, Debug)]
pub struct OreFeatureConfig {
    pub size: i32,
    pub discard_chance_on_air_exposure: f32,
    pub targets: Vec<OreReplaceTarget>,
}

/// 原版 `OreConfiguration` 球形/胶囊矿团生成器（严格通过 `GenerationView` 判断目标与暴露空气率）。
pub fn place_ore_vein(
    cfg: &OreFeatureConfig,
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    if cfg.size <= 1 {
        let cur = view_block(view, ax, ay, az)?;
        for t in &cfg.targets {
            if t.replace_targets.contains(&cur) {
                out.push((ax, ay, az, t.state));
                break;
            }
        }
        return Ok(());
    }

    let f = rng.next_f32() * std::f32::consts::PI;
    let d0 = f64::from(ax) + f64::from(f.sin()) * f64::from(cfg.size) / 8.0;
    let d1 = f64::from(ax) - f64::from(f.sin()) * f64::from(cfg.size) / 8.0;
    let d2 = f64::from(az) + f64::from(f.cos()) * f64::from(cfg.size) / 8.0;
    let d3 = f64::from(az) - f64::from(f.cos()) * f64::from(cfg.size) / 8.0;
    let d4 = f64::from(ay + rng.next_i32_bound(3) - 2);
    let d5 = f64::from(ay + rng.next_i32_bound(3) - 2);

    let size_f = f64::from(cfg.size);
    let air = air_runtime_id();

    for i in 0..cfg.size {
        let t = f64::from(i) / size_f;
        let cx = d0 + (d1 - d0) * t;
        let cy = d4 + (d5 - d4) * t;
        let cz = d2 + (d3 - d2) * t;
        let d9 = rng.next_f64() * size_f / 16.0;
        let r = (((t * std::f64::consts::PI).sin() + 1.0) * d9 + 1.0) / 2.0;

        let x0 = (cx - r).floor() as i32;
        let y0 = (cy - r).floor() as i32;
        let z0 = (cz - r).floor() as i32;
        let x1 = (cx + r).floor() as i32;
        let y1 = (cy + r).floor() as i32;
        let z1 = (cz + r).floor() as i32;

        for wx in x0..=x1 {
            let nx = (f64::from(wx) + 0.5 - cx) / r;
            if nx * nx >= 1.0 {
                continue;
            }
            for wy in y0..=y1 {
                let ny = (f64::from(wy) + 0.5 - cy) / r;
                if nx * nx + ny * ny >= 1.0 {
                    continue;
                }
                for wz in z0..=z1 {
                    let nz = (f64::from(wz) + 0.5 - cz) / r;
                    if nx * nx + ny * ny + nz * nz >= 1.0 {
                        continue;
                    }
                    let existing = view_block(view, wx, wy, wz)?;
                    let Some(target_block) = cfg
                        .targets
                        .iter()
                        .find(|tg| tg.replace_targets.contains(&existing))
                        .map(|tg| tg.state)
                    else {
                        continue;
                    };

                    if cfg.discard_chance_on_air_exposure > 0.0 {
                        let exposed = is_air_adjacent(view, wx, wy, wz, air)?;
                        if exposed
                            && (cfg.discard_chance_on_air_exposure >= 1.0
                                || rng.next_f32() < cfg.discard_chance_on_air_exposure)
                        {
                            continue;
                        }
                    }

                    out.push((wx, wy, wz, target_block));
                }
            }
        }
    }
    Ok(())
}

fn is_air_adjacent(
    view: &GenerationView,
    wx: i32,
    wy: i32,
    wz: i32,
    air: u32,
) -> Result<bool, WorldgenError> {
    for (dx, dy, dz) in [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)] {
        if view_block(view, wx + dx, wy + dy, wz + dz)? == air {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 解析常见石质替换目标 ID 列表（`stone`, `deepslate`, `netherrack`, `basalt`, `blackstone`）。
pub fn stone_ore_replaceables() -> Vec<u32> {
    vec![
        resolve_or_register_default("minecraft:stone"),
        resolve_or_register_default("minecraft:granite"),
        resolve_or_register_default("minecraft:diorite"),
        resolve_or_register_default("minecraft:andesite"),
    ]
}

pub fn deepslate_ore_replaceables() -> Vec<u32> {
    vec![
        resolve_or_register_default("minecraft:deepslate"),
        resolve_or_register_default("minecraft:tuff"),
    ]
}

pub fn netherrack_ore_replaceables() -> Vec<u32> {
    vec![resolve_or_register_default("minecraft:netherrack")]
}
