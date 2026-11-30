//! 编译期世界生成数据加载、闭包分析与持久化资源封装。
//!
//! Startup worldgen bundle loading, dependency closure analysis, and compiled artifacts.

pub mod loader;

pub use loader::{
    ClosureNode, CompiledNoiseSettings, CompiledPackAssets, CompiledWorldgen, PreparedWorldgen,
    WorldgenPackSources, WorldgenSources,
};
