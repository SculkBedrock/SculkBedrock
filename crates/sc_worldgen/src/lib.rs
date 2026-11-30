//! `sc_worldgen`：符合 SculkBedrock 3-Layer + Region 所有权架构的世界生成 crate。
//!
//! 算法体系以 PumpkinMC（`pumpkin-world`）原版 Java 数据驱动生成机制为准，严格洁净室实现，
//! 零参考任何反编译产物，并与 `sc_world::generation` 契约无缝协同。

pub mod biome;
pub mod block_map;
pub mod config;
pub mod density;
pub mod error;
pub mod layer1_base;
pub mod layer2_structure;
pub mod layer3_decoration;
pub mod noise;
pub mod pack;
pub mod pipeline;
pub mod random;
pub mod schema;

pub use config::{
    DimensionConfig, DimensionKind, WorldgenSchemaMode, PUMPKIN_THREE_LAYER_ALGORITHM_VERSION,
    PUMPKIN_THREE_LAYER_GENERATOR_ID,
};
pub use density::DensityPlan;
pub use error::WorldgenError;
pub use pack::{
    ClosureNode, CompiledNoiseSettings, CompiledPackAssets, CompiledWorldgen, PreparedWorldgen,
    WorldgenPackSources, WorldgenSources,
};
pub use pipeline::{BuiltinWorldGenerator, ThreeLayerLocalOrchestrator, ThreeLayerTargetBundle};
