//! 世界域调参：维度标识、区域划分、传送完成等待与演示节奏。
//!
//! World-domain tuning: dimension ids, region partitioning, teleport
//! completion and demo cadence.

/// 主世界维度的数据标识。
///
/// Data identifier of the Overworld dimension.
pub const DIMENSION_OVERWORLD: &str = "minecraft:overworld";
/// 下界维度的数据标识。
///
/// Data identifier of the Nether dimension.
pub const DIMENSION_NETHER: &str = "minecraft:the_nether";
/// 末地维度的数据标识。
///
/// Data identifier of the End dimension.
pub const DIMENSION_END: &str = "minecraft:the_end";

/// 主世界/下界/末地固定的 GameWorldId。
///
/// Fixed GameWorldIds for Overworld/Nether/End.
pub const GAME_WORLD_OVERWORLD: u32 = 0;
pub const GAME_WORLD_NETHER: u32 = 1;
pub const GAME_WORLD_END: u32 = 2;
/// 自定义维度与次级世界组从该 id 开始顺序分配。
///
/// Custom dimensions and secondary world groups get sequential ids from here.
pub const GAME_WORLD_CUSTOM_START: u32 = 3;

/// 区域网格边长（区块）。
///
/// Region grid edge length (chunks).
pub const REGION_SIZE_CHUNKS: u32 = 8;

/// 传送后等待区块订阅完成的超时（tick）。
///
/// Timeout for chunk subscription after a teleport (ticks).
pub const TELEPORT_COMPLETE_TIMEOUT_TICKS: u32 = 100;

// ── 演示系统节奏（demo_systems=true 时生效） / Demo cadence ─────────────────

/// 演示：跨世界迁移实体的间隔（tick）。
///
/// Demo: interval between cross-world entity migrations (ticks).
pub const DEMO_TRANSFER_INTERVAL_TICKS: u32 = 300;
/// 演示：跨世界 ping 间隔（tick）。
///
/// Demo: cross-world ping interval (ticks).
pub const DEMO_PING_INTERVAL_TICKS: u64 = 100;
/// 演示：下界公告间隔（tick）。
///
/// Demo: Nether announcement interval (ticks).
pub const DEMO_ANNOUNCE_INTERVAL_TICKS: u64 = 400;
/// 演示：把玩家传送到下界的间隔（tick）。
///
/// Demo: interval for teleporting a player to the Nether (ticks).
pub const DEMO_TELEPORT_INTERVAL_TICKS: u64 = 500;
