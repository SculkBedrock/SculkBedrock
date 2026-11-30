//! 标准表面材质规则（`surface_rule` / `material_rule`）抽象语法树。
//!
//! Canonical `SurfaceRule` AST supporting both standard Java datapack JSONs and
//! Bedrock-pack `material_rule` reference files.

use serde::{Deserialize, Serialize};

/// 垂直高度锚点定义（`absolute` / `above_bottom` / `below_top`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerticalAnchorSpec {
    Absolute(i32),
    AboveBottom(i32),
    BelowTop(i32),
}

impl VerticalAnchorSpec {
    /// 将锚点解析为世界绝对 Y 坐标。
    pub const fn resolve_y(self, min_y: i32, height: i32) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(offset) => min_y + offset,
            Self::BelowTop(offset) => min_y + height - 1 - offset,
        }
    }
}

/// 表面深度方向（地面上方或洞穴顶面下方）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaveSurface {
    Floor,
    Ceiling,
}

/// 表面规则条件谓词。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SurfaceConditionSpec {
    Reference(String),
    Biome {
        biome_is: Vec<String>,
    },
    StoneDepth {
        offset: i32,
        add_surface_depth: bool,
        secondary_depth_range: i32,
        surface_type: CaveSurface,
    },
    Water {
        offset: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    YAbove {
        anchor: VerticalAnchorSpec,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    NoiseThreshold {
        noise: String,
        min_threshold: f64,
        max_threshold: f64,
        is_3d: bool,
    },
    VerticalGradient {
        random_name: String,
        true_at_and_below: VerticalAnchorSpec,
        false_at_and_above: VerticalAnchorSpec,
    },
    Steep,
    Hole,
    AbovePreliminarySurface,
    Temperature,
    Not {
        invert: Box<SurfaceConditionSpec>,
    },
}

/// 表面规则动作节点（含命名子规则引用与可选矿脉节点）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SurfaceRuleNode {
    Reference(String),
    Sequence {
        sequence: Vec<SurfaceRuleNode>,
    },
    Condition {
        if_true: SurfaceConditionSpec,
        then_run: Box<SurfaceRuleNode>,
    },
    Block {
        result_state: String,
    },
    Bandlands,
    OreVein {
        density: String,
        filler_block: String,
        filler_gap: String,
        ore_block: String,
        raw_ore_block: String,
        raw_ore_chance: f64,
        richness: String,
    },
}
