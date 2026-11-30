//! 数据驱动装饰特征引擎（PumpkinMC `feature` 子系统洁净室移植）。
//!
//! 子模块职责：
//! - [`ir`]：原版 JSON 的类型化中间表示（provider / 谓词 / provider 分布 / 修饰器）；
//! - [`placement`]：`generate_with_modifiers` 递归与 RNG 消费顺序；
//! - [`tree`]：树木 placer 与装饰器；
//! - [`features`]：其余 configured feature 算法族；
//! - [`catalog`]：把版本包 `placed_feature` / `feature` / `biome` 编译为按 step 全局排序的目录。
//!
//! 所有算法都只通过 [`FeatureAccess`] 读写方块，产出由上层投影为 Fragment，
//! 从而在不破坏 3-Layer 所有权边界的前提下复刻原版行为。

pub mod catalog;
pub mod features;
pub mod features_ext;
pub mod ir;
pub mod placement;
pub mod tree;

use std::collections::{HashMap, HashSet};

use crate::layer3_decoration::access::FeatureAccess;

pub use catalog::{CompiledFeature, VanillaCatalog};
pub use ir::{BlockTags, FeatureKind, Modifier, PlacedFeature, StateProvider};

/// 特征求值所需的只读上下文（维度常量与生物群系索引）。
pub struct RunCtx<'a> {
    pub tags: &'a BlockTags,
    /// 生物群系数字 id → Java 生物群系名。
    pub biome_names: &'a HashMap<u32, String>,
    /// Java 生物群系名 → 该群系所有 step 出现过的 placed feature 名集合。
    pub biome_feature_sets: &'a HashMap<String, HashSet<String>>,
    /// 寒冷/有降水的生物群系 id（`freeze_top_layer` 使用）。
    pub cold_biomes: &'a HashSet<u32>,
    pub min_y: i32,
    pub height: i32,
}

impl RunCtx<'_> {
    /// 某坐标的生物群系名（缺失返回空串，与原版「未知群系不匹配」等价）。
    pub fn biome_name_at(&self, access: &FeatureAccess<'_>, pos: (i32, i32, i32)) -> &str {
        let id = access.biome_id(pos.0, pos.1, pos.2);
        self.biome_names.get(&id).map(String::as_str).unwrap_or("")
    }

    /// 该群系是否在任意 step 包含某 placed feature（`biome` 修饰器语义）。
    pub fn biome_has_feature(&self, biome: &str, feature: &str) -> bool {
        self.biome_feature_sets
            .get(biome)
            .is_some_and(|s| s.contains(feature))
    }
}
