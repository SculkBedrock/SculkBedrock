//! 游戏域集中配置：调参值、上限、预算与标识常量。
//!
//! Central game-domain configuration: tuning values, limits, budgets and
//! identifier constants.
//!
//! # 归属规则 / Ownership rules
//!
//! - 本模块只承载**可调参数**（玩法平衡、时序、距离、容量、预算）与
//!   **跨模块共享的标识**（维度 id、窗口 id 等）。
//!   This module only holds **tunable parameters** (gameplay balance, timing,
//!   distances, capacities, budgets) and **identifiers shared across modules**
//!   (dimension ids, window ids, ...).
//! - 线格式/存档格式常量（schema 版本、位编码、种子乘数）留在其格式所有者
//!   模块内：它们是兼容性契约，不是调参项。
//!   Wire/storage-format constants (schema versions, bit encodings, seed
//!   multipliers) stay with their format owner: they are compatibility
//!   contracts, not tuning knobs.
//! - 几何/映射表（面偏移、传送门环槽位）留在对应算法模块内，避免配置模块
//!   反向依赖领域类型。
//!   Geometry/mapping tables (face offsets, portal ring slots) stay with their
//!   algorithm module so this module never depends on domain types.
//!
//! 原模块继续通过 `pub use` 重导出这里的常量，既有导入路径保持不变。
//! Origin modules re-export these constants with `pub use`, so existing import
//! paths keep working.

pub mod block_names;
pub mod entity;
pub mod interaction;
pub mod inventory;
pub mod item;
pub mod net;
pub mod portal;
pub mod profile;
pub mod time;
pub mod transfer;
pub mod vitals;
pub mod world;
