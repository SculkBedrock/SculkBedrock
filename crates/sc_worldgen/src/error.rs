//! 世界生成错误类型：明确区分资产解析、图闭包、依赖缺失、范围越界与背压。
//!
//! Worldgen error types distinguishing asset loading, graph compilation,
//! missing neighbor dependencies, extent violations, and scheduler backpressure.

use sc_world::chunk::ChunkPosition;
use sc_world::generation::error::GenerationContractError;
use thiserror::Error;

/// `sc_worldgen` 统一错误类型。
///
/// Unified error type for `sc_worldgen`.
#[derive(Debug, Error)]
pub enum WorldgenError {
    /// 缺少目标根节点或配置文件。
    #[error("missing worldgen root `{0}`")]
    InvalidRoot(String),

    /// JSON/NBT 资产反序列化或格式校验失败。
    #[error("failed to parse worldgen asset `{path}`: {message}")]
    AssetParse {
        /// 资产相对标识。
        path: String,
        /// 错误细节。
        message: String,
    },

    /// 密度函数或材质规则存在未解析的引用。
    #[error("unresolved reference `{reference}` required by `{from}`")]
    UnresolvedReference {
        /// 引用方节点路径。
        from: String,
        /// 被引用的缺失目标。
        reference: String,
    },

    /// 密度函数或规则图中检测到环路。
    #[error("cycle detected in worldgen graph at `{0}`")]
    CycleDetected(String),

    /// 未绑定的噪声采样器标识。
    #[error("unbound noise identifier `{0}`")]
    UnboundNoise(String),

    /// 多层协同期间缺少邻居 `BaseSnapshot` 或结构前提。
    #[error("missing dependency for stage `{stage}` at neighbor chunk ({chunk:?})")]
    MissingDependency {
        /// 请求方阶段名。
        stage: &'static str,
        /// 缺失的前置区块坐标。
        chunk: ChunkPosition,
    },

    /// 写入或读取超出 `ExtentRegistry` 注册范围。
    #[error("extent contract violation: {0}")]
    ExtentViolation(#[from] GenerationContractError),

    /// 内部并发队列或暂存池达到上限，触发背压。
    #[error("worldgen queue saturated: {0}")]
    Saturated(&'static str),
}
