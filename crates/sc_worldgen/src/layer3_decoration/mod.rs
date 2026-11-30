//! 第三层（`Decoration`）：有序 Pass、PlacementModifier、全量原版 Feature 与跨区块投影。
//!
//! 现代路径（`vanilla`）由版本包数据驱动；`pack_features` / `overworld_catalog` 等旧模块
//! 保留为数据缺失时的确定性回退。

pub mod access;
pub mod feature_order;
pub mod features;
pub mod overworld_catalog;
pub mod pack_features;
pub mod placement;
pub mod solver;
pub mod step;
pub mod vanilla;

pub use access::FeatureAccess;
pub use feature_order::{
    BiomeFeatureTable, END_BIOME_ORDER, FeatureOrderTable, NETHER_BIOME_ORDER, OVERWORLD_BIOME_ORDER,
};
pub use pack_features::{CompiledFeatureCatalog, FeatureAction, PlacedFeatureSpec};
pub use placement::{HeightDistribution, HeightmapKind, PlacementModifier};
pub use solver::{DecorationLayerSolver, DecorationOriginResult};
pub use step::DecorationStep;
pub use vanilla::{BlockTags, RunCtx, VanillaCatalog};

/// 装饰聚合范围。
///
/// - `Neighborhood`（默认）：求解目标区块及其 ±1 起源，回收跨区块碎片。保证区块内容与
///   生成顺序无关（乱序幂等），对应一个「已完整生成」的世界。
/// - `CenterOnly`：只求解目标区块自身的起源。与 PumpkinMC 单区块特征流程一致，
///   用于逐位对拍（邻居的装饰写入需要邻居自身生成时才会补上）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DecorationScope {
    #[default]
    Neighborhood,
    CenterOnly,
}
