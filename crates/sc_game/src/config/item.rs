//! 物品域调参：掉落物物理、寿命、合并与持续使用计时。
//!
//! Item-domain tuning: drop physics, lifetime, merging and sustained-use
//! timing.

use std::time::Duration;

// ── 掉落物 / Item drops ─────────────────────────────────────────────────────

/// 掉落物空间哈希的单元格边长（格）。
///
/// Spatial-hash cell size for item drops (blocks).
pub const DROP_CELL_SIZE: f32 = 2.0;
pub const DROP_GRAVITY: f32 = 0.04;
pub const DROP_DRAG: f32 = 0.98;
pub const DROP_TERMINAL_VELOCITY: f32 = 0.4;
/// 掉落物存活 tick 数（6000 tick = 5 分钟）。
///
/// Drop lifetime in ticks (6000 ticks = 5 minutes).
pub const DROP_LIFETIME_TICKS: u32 = 6_000;
/// 生成后不可拾取的延迟（tick）。
///
/// Pickup delay after spawning (ticks).
pub const DROP_INITIAL_PICKUP_DELAY: u16 = 10;
/// 掉落物合并扫描间隔（tick）。
///
/// Drop merge scan interval (ticks).
pub const DROP_MERGE_INTERVAL_TICKS: u32 = 60;
/// 合并扫描的轴向距离（格）。
///
/// Axis range for merge scans (blocks).
pub const DROP_MERGE_AXIS_RANGE: f32 = 1.25;
/// 每个世界同时存在的掉落物上限。
///
/// Maximum concurrently active drops per world.
pub const MAX_ACTIVE_DROPS_PER_WORLD: usize = 4096;
/// 掉落物静止时相对支撑面的抬升量（格）。
///
/// Resting offset above the supporting surface (blocks).
pub const DROP_REST_OFFSET: f32 = 0.15;
/// 弹出时向上搜索空气的高度（格）。
///
/// Air-search height when ejecting a drop upward (blocks).
pub const DROP_EJECT_SCAN_HEIGHT: i32 = 3;

// ── 持续使用 / Sustained use ────────────────────────────────────────────────

/// 未声明 `minecraft:use_duration` 时的默认使用 tick 数。
///
/// Default use duration (ticks) when `minecraft:use_duration` is absent.
pub const DEFAULT_USE_TICKS: u32 = 32;
/// 一个 tick 的墙钟时长（50 ms）。
///
/// Wall-clock duration of one tick (50 ms).
pub const USE_TICK_INTERVAL: Duration = Duration::from_millis(50);
/// 释放早于服务端计时的容差。
///
/// Tolerance for releases earlier than server-side timing.
pub const USE_RELEASE_TOLERANCE: Duration = Duration::from_millis(250);
