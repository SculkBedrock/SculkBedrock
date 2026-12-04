//! 实体域调参：生成默认值、死亡滞留、可见性预算与索引上限。
//!
//! Entity-domain tuning: spawn defaults, death linger, visibility budgets
//! and index caps.

/// 每个世界同时纳管的生成实体上限。
///
/// Maximum simultaneously managed spawned entities per world.
pub const MAX_SPAWNED_ENTITIES_PER_WORLD: usize = 1024;
pub const DEFAULT_SPAWN_HEALTH: i32 = 20;
pub const DEFAULT_SPAWN_SCALE: f32 = 1.0;
pub const DEFAULT_COLLISION_WIDTH: f32 = 0.6;
pub const DEFAULT_COLLISION_HEIGHT: f32 = 1.8;
/// 眼高相对碰撞箱高度的比例。
///
/// Eye height as a ratio of collision height.
pub const EYE_HEIGHT_RATIO: f32 = 0.9;
/// 非玩家实体每 tick 的重力增量。
///
/// Per-tick gravity increment for non-player entities.
pub const GRAVITY_PER_TICK: f32 = 0.08;

/// 死亡实体在移除前的滞留 tick 数。
///
/// Ticks a dead entity lingers before removal.
pub const DEATH_LINGER_TICKS: u8 = 20;

/// 每 tick 重同步的实体/玩家预算。
///
/// Per-tick resync budgets for entities and players.
pub const MAX_RESYNCED_ENTITIES_PER_TICK: usize = 256;
pub const MAX_RESYNCED_PLAYERS_PER_TICK: usize = 64;
/// 每个世界的可见性索引上限（有界且可重算）。
///
/// Visibility index cap per world (bounded and recomputable).
pub const MAX_INDEXED_ENTITIES_PER_WORLD: usize = 2048;

/// 方块实体身份索引的每世界上限。
///
/// Per-world cap for the block-entity identity index.
pub const MAX_BLOCK_ENTITIES_PER_WORLD: usize = 1024;
