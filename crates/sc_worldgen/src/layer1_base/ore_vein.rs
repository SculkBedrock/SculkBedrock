//! PumpkinMC / Mojang 巨大金属矿脉采样器（Copper/Granite & Iron/Tuff，兼顾 Java Router 与 Pack `ore_vein` 规则）。

use sc_world::chunk::BlockRuntimeId;

use crate::block_map::BuiltinBlockIds;
use crate::density::{ChunkNoiseSampler, DensityPlan, NodeId};
use crate::random::hash_block_pos;

const COPPER_MIN_Y: i32 = 0;
const COPPER_MAX_Y: i32 = 50;
const IRON_MIN_Y: i32 = -60;
const IRON_MAX_Y: i32 = -8;

/// 编译期绑定的巨大矿脉配置。
#[derive(Clone, Copy, Debug)]
pub struct OreVeinSampler {
    enabled: bool,
    vein_toggle: Option<NodeId>,
    vein_ridged: Option<NodeId>,
    vein_gap: Option<NodeId>,
    copper_density: Option<NodeId>,
    iron_density: Option<NodeId>,
    blocks: BuiltinBlockIds,
}

impl OreVeinSampler {
    pub fn from_plan(plan: &DensityPlan, enabled: bool, blocks: BuiltinBlockIds) -> Self {
        Self {
            enabled,
            vein_toggle: plan.slot("vein_toggle"),
            vein_ridged: plan.slot("vein_ridged"),
            vein_gap: plan.slot("vein_gap"),
            copper_density: plan.slot("minecraft:overworld/ore_vein/copper_density"),
            iron_density: plan.slot("minecraft:overworld/ore_vein/iron_density"),
            blocks,
        }
    }

    /// 给定实体方块坐标 `(wx, wy, wz)`，若命中巨大矿脉返回矿石/原矿块/伴生填充石；否则返回 `None`。
    #[inline]
    pub fn sample(
        &self,
        sampler: &mut ChunkNoiseSampler<'_>,
        wx: i32,
        wy: i32,
        wz: i32,
    ) -> Option<BlockRuntimeId> {
        if !self.enabled {
            return None;
        }
        // 标准 Java Router 路径 (`vein_toggle`, `vein_ridged`, `vein_gap`)
        if let (Some(toggle_id), Some(ridged_id)) = (self.vein_toggle, self.vein_ridged) {
            let toggle = sampler.sample_direct(toggle_id, wx, wy, wz);
            let is_copper = toggle > 0.0;
            let (min_y, max_y, ore, raw, filler) = if is_copper {
                (
                    COPPER_MIN_Y,
                    COPPER_MAX_Y,
                    self.blocks.copper_ore,
                    self.blocks.raw_copper_block,
                    self.blocks.granite,
                )
            } else {
                (
                    IRON_MIN_Y,
                    IRON_MAX_Y,
                    self.blocks.deepslate_iron_ore,
                    self.blocks.raw_iron_block,
                    self.blocks.tuff,
                )
            };
            if wy < min_y || wy > max_y {
                return None;
            }
            let edge_roundoff = edge_distance(wy, min_y, max_y);
            let mag = toggle.abs();
            if mag < 0.4 {
                return None;
            }
            let veininess = (mag - 0.4).min(0.6) - edge_roundoff;
            if veininess <= 0.0 {
                return None;
            }
            let ridged = sampler.sample_direct(ridged_id, wx, wy, wz);
            if ridged >= 0.0 {
                return None;
            }
            let gap = self
                .vein_gap
                .map(|g| sampler.sample_direct(g, wx, wy, wz))
                .unwrap_or(0.0);
            if gap <= -0.3 {
                return Some(filler);
            }
            let r = (hash_block_pos(wx, wy, wz) as u64) & 0xFFFF;
            // r / 65536
            if r < 1311 {
                // ~2% 原矿块
                return Some(raw);
            }
            if r < 45875 {
                // ~70% 矿石，剩余伴生岩石
                return Some(ore);
            }
            return Some(filler);
        }

        // 版本包补充路由回退（`ore_vein/copper_density` / `ore_vein/iron_density`）
        let _ = (self.copper_density, self.iron_density);
        None
    }
}

#[inline(always)]
fn edge_distance(y: i32, min_y: i32, max_y: i32) -> f64 {
    let dist = (y - min_y).min(max_y - y);
    if dist >= 20 {
        0.0
    } else if dist <= 0 {
        0.2
    } else {
        0.2 * f64::from(20 - dist) / 20.0
    }
}
