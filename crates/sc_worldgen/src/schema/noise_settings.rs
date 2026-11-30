//! 标准 Java 数据包 NoiseSettings Schema（含 15 槽 NoiseRouter 与过渡期扩展槽）。
//!
//! Canonical Java datapack `NoiseSettings` schema covering all 15 standard `NoiseRouter`
//! channels, shape configuration, surface rule, and optional auxiliary channels.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::schema::biome_parameters::ClimateHyperCube;
use crate::schema::density_function::DensityNode;
use crate::schema::surface_rule::SurfaceRuleNode;

/// `noise_settings.noise` 维度地形形状定义。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoiseShapeSpec {
    pub min_y: i32,
    pub height: i32,
    #[serde(default = "default_size_horizontal", alias = "cell_size_xz")]
    pub size_horizontal: i32,
    #[serde(default = "default_size_vertical", alias = "cell_size_y")]
    pub size_vertical: i32,
}

const fn default_size_horizontal() -> i32 {
    1
}

const fn default_size_vertical() -> i32 {
    2
}

impl NoiseShapeSpec {
    /// 将 Java `size_horizontal`（1 -> 4 blocks）映射为块内步长；若本身源于带 `cell_size` 标记则规范化。
    pub fn cell_width_blocks(&self) -> i32 {
        (self.size_horizontal.max(1)) * 4
    }

    pub fn cell_height_blocks(&self) -> i32 {
        (self.size_vertical.max(1)) * 4
    }
}

/// 标准 Java Datapack 15 槽 NoiseRouter，叠加版本包辅助槽位。
///
/// Canonical 15-channel Java `NoiseRouter`, plus optional pack auxiliary slots.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseRouterSpec {
    pub barrier: DensityNode,
    pub fluid_level_floodedness: DensityNode,
    pub fluid_level_spread: DensityNode,
    pub lava: DensityNode,
    pub temperature: DensityNode,
    pub vegetation: DensityNode,
    pub continents: DensityNode,
    pub erosion: DensityNode,
    pub depth: DensityNode,
    pub ridges: DensityNode,
    pub initial_density_without_jaggedness: DensityNode,
    pub final_density: DensityNode,
    pub vein_toggle: DensityNode,
    pub vein_ridged: DensityNode,
    pub vein_gap: DensityNode,
    /// 可选版本包辅助路由（如 `chunk_surface_level` / `preliminary_surface_level` 等）。
    #[serde(default)]
    pub extra: BTreeMap<String, DensityNode>,
}

impl Default for NoiseRouterSpec {
    fn default() -> Self {
        let zero = || DensityNode::Constant(0.0);
        Self {
            barrier: zero(),
            fluid_level_floodedness: zero(),
            fluid_level_spread: zero(),
            lava: zero(),
            temperature: zero(),
            vegetation: zero(),
            continents: zero(),
            erosion: zero(),
            depth: zero(),
            ridges: zero(),
            initial_density_without_jaggedness: zero(),
            final_density: zero(),
            vein_toggle: zero(),
            vein_ridged: zero(),
            vein_gap: zero(),
            extra: BTreeMap::new(),
        }
    }
}

impl NoiseRouterSpec {
    /// 迭代全部有名字的路由槽，便于图编译器统一收集引用闭包。
    pub fn iter_named(&self) -> Vec<(&str, &DensityNode)> {
        let mut out = vec![
            ("barrier", &self.barrier),
            ("fluid_level_floodedness", &self.fluid_level_floodedness),
            ("fluid_level_spread", &self.fluid_level_spread),
            ("lava", &self.lava),
            ("temperature", &self.temperature),
            ("vegetation", &self.vegetation),
            ("continents", &self.continents),
            ("erosion", &self.erosion),
            ("depth", &self.depth),
            ("ridges", &self.ridges),
            (
                "initial_density_without_jaggedness",
                &self.initial_density_without_jaggedness,
            ),
            ("final_density", &self.final_density),
            ("vein_toggle", &self.vein_toggle),
            ("vein_ridged", &self.vein_ridged),
            ("vein_gap", &self.vein_gap),
        ];
        for (name, node) in &self.extra {
            out.push((name.as_str(), node));
        }
        out
    }
}

/// 归一化后的维度 NoiseSettings 完整规格。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseSettingsSpec {
    pub sea_level: i32,
    pub disable_mob_generation: bool,
    pub aquifers_enabled: bool,
    pub ore_veins_enabled: bool,
    pub legacy_random_source: bool,
    pub default_block: String,
    pub default_fluid: String,
    pub noise: NoiseShapeSpec,
    pub noise_router: NoiseRouterSpec,
    /// 可引用的命名表面规则（如 `"minecraft:overworld"`）或内联表面规则树。
    pub surface_rule_ref: Option<String>,
    pub surface_rule_inline: Option<SurfaceRuleNode>,
    /// 直接从过渡版 `interpolated` 提取的 XZ/Y 格点尺寸覆盖（若 JSON 使用 `cell_size_xz`）。
    pub explicit_cell_size: Option<(i32, i32)>,
    /// 原版出生点气候目标区间（`SpawnFinder` 使用，Overworld 含双区间）。
    #[serde(default)]
    pub spawn_target: Vec<ClimateHyperCube>,
}
