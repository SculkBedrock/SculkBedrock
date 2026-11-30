//! 原版 Java Datapack `worldgen/feature` 与 `worldgen/placed_feature` 的强类型 IR。
//!
//! 数据来源：Minecraft 26.3 官方 server.jar 内 `data/minecraft/worldgen/`，由
//! PumpkinMC 同一份权威 datapack 驱动。只建模世界生成求值所需字段，未知字段被忽略，
//! 以便未来版本新增修饰器时仍能安全加载（响亮拒绝只发生在语义关键点）。

use std::collections::BTreeMap;

use serde::Deserialize;

/// `worldgen/feature/*.json` 顶层配置。
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type")]
pub enum FeatureConfig {
    #[serde(rename = "minecraft:tree")]
    Tree(TreeFeatureConfig),
    /// 尚未移植的特征类型：保留原始 JSON，避免加载期失败。
    #[serde(other)]
    Unsupported,
}

/// `minecraft:tree` 配置：trunk/foliage placer + 带状态的方块 provider + 最小尺寸。
#[derive(Clone, Debug, Deserialize)]
pub struct TreeFeatureConfig {
    #[serde(default)]
    pub trunk_placer: TrunkPlacer,
    #[serde(default)]
    pub foliage_placer: FoliagePlacer,
    #[serde(default = "default_tree_state_provider")]
    pub trunk_provider: BlockStateProvider,
    #[serde(default = "default_tree_state_provider")]
    pub foliage_provider: BlockStateProvider,
    #[serde(default = "default_tree_state_provider")]
    pub below_trunk_provider: BlockStateProvider,
    #[serde(default)]
    pub ignore_vines: bool,
    #[serde(default)]
    pub minimum_size: FeatureSize,
}

fn default_tree_state_provider() -> BlockStateProvider {
    BlockStateProvider::Simple {
        id: "minecraft:air".to_string(),
        properties: BTreeMap::new(),
    }
}

/// 方块状态 provider：vanilla 允许 `{ id, properties }` 对象，也允许字符串形式的
/// 预定义 provider（如 `"minecraft:soil_beneath_tree"`）；后者按名称解析，属性为空。
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum BlockStateProvider {
    Simple {
        id: String,
        #[serde(default)]
        properties: BTreeMap<String, String>,
    },
    Named(String),
}

impl BlockStateProvider {
    /// 方块标识符（Named 形式即 provider 名本身）。
    pub fn id(&self) -> &str {
        match self {
            Self::Simple { id, .. } => id,
            Self::Named(name) => name,
        }
    }

    /// 属性按 key 排序，保证查找与哈希顺序确定。
    pub fn sorted_pairs(&self) -> Vec<(&str, &str)> {
        let mut pairs: Vec<_> = match self {
            Self::Simple { properties, .. } => properties
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect(),
            Self::Named(_) => Vec::new(),
        };
        pairs.sort_unstable_by_key(|p| p.0);
        pairs
    }
}

/// Trunk placer：字段因类型而异，统一收进 `params` 由 placer 自己按类型读取。
#[derive(Clone, Debug, Default, Deserialize)]
pub struct TrunkPlacer {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub params: serde_json::Map<String, serde_json::Value>,
}

impl TrunkPlacer {
    pub fn base_height(&self) -> i32 {
        self.params
            .get("base_height")
            .and_then(|v| v.as_i64())
            .unwrap_or(4) as i32
    }
    pub fn height_rand_a(&self) -> i32 {
        self.params
            .get("height_rand_a")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32
    }
    pub fn height_rand_b(&self) -> i32 {
        self.params
            .get("height_rand_b")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32
    }
}

/// Foliage placer：同理按 `type` 分派。
#[derive(Clone, Debug, Default, Deserialize)]
pub struct FoliagePlacer {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub params: serde_json::Map<String, serde_json::Value>,
}

/// 最小树尺寸规则（clipped height 阈值）。
#[derive(Clone, Debug, Deserialize)]
pub struct FeatureSize {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub limit: i32,
    #[serde(default)]
    pub upper_size: i32,
    #[serde(default)]
    pub lower_size: i32,
    #[serde(default)]
    pub min_clipped_height: Option<i32>,
}

impl Default for FeatureSize {
    fn default() -> Self {
        Self {
            kind: "minecraft:two_layers_feature_size".to_string(),
            limit: 1,
            upper_size: 1,
            lower_size: 0,
            min_clipped_height: None,
        }
    }
}

/// `worldgen/placed_feature/*.json`：`feature` 引用 + 有序 modifier 列表。
#[derive(Clone, Debug, Deserialize)]
pub struct PlacedFeatureDef {
    /// 可能是字符串引用，也可能是内联 placed feature（如 random_selector 的 default）。
    #[serde(rename = "feature")]
    pub feature: serde_json::Value,
    #[serde(default)]
    pub placement: Vec<PlacementModifierDef>,
}

/// 单个 placement modifier：`{ type, ... }`。
#[derive(Clone, Debug, Deserialize)]
pub struct PlacementModifierDef {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub params: serde_json::Map<String, serde_json::Value>,
}

/// `worldgen/biome/*.json` 中的 11 个 feature step 列表。
#[derive(Clone, Debug, Deserialize)]
pub struct BiomeFeatures {
    #[serde(default)]
    pub features: Vec<Vec<String>>,
}
