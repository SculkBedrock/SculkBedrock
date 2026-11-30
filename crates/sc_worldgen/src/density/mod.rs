//! 密度函数 DAG 编译计划与 `ChunkNoiseSampler` 执行引擎。

pub mod compiler;
pub mod executor;
pub mod spline;
pub mod volume;

pub use compiler::{DensityOp, DensityPlan, NodeId, RouterSlot};
pub use executor::{BeardifierSampler, ChunkNoiseSampler, ZeroBeardifier};
pub use volume::DensityVolume;
