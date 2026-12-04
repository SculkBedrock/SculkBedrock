//! 容器与合成调参：槽位布局、窗口 id 与请求上限。
//!
//! Container and crafting tuning: slot layout, window ids and request caps.

/// 玩家背包窗口 id（协议固定）。
///
/// Player inventory window id (protocol-fixed).
pub const PLAYER_INVENTORY_WINDOW_ID: u8 = 0;

// 熔炉槽位布局 / Furnace slot layout.
pub const FURNACE_INPUT_SLOT: u8 = 0;
pub const FURNACE_FUEL_SLOT: u8 = 1;
pub const FURNACE_RESULT_SLOT: u8 = 2;
pub const FURNACE_SLOT_COUNT: usize = 3;

/// 单 tick 合成的有界请求数。
///
/// Bounded crafting requests per tick.
pub const MAX_CRAFT_REQUESTS_PER_TICK: usize = 64;
