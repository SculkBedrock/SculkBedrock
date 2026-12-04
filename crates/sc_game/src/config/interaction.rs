//! 方块交互调参：破坏时长、进度、交互距离与热栏。
//!
//! Block interaction tuning: break timing, progress, reach and hotbar.

/// 没有 `minecraft:destructible_by_mining` 的状态使用的**显式**回退时长
/// （tick）。
///
/// **Explicit** fallback duration (ticks) for states without
/// `minecraft:destructible_by_mining`.
///
/// 不是猜测：常量被显式命名，且启动时记录未声明状态的数量（参见
/// `sc_bootstrap::load_block_bundle`）；权威数据到达后回退即消失。
/// Not a guess: the constant is named explicitly and startup logs the
/// undeclared-state count (see `sc_bootstrap::load_block_bundle`); the
/// fallback vanishes once authoritative data arrives.
pub const FALLBACK_BREAK_TIME_TICKS: i32 = 20;

/// `BlockBreakProgress` 进度分母（协议固定 0..=65535）。
///
/// `BlockBreakProgress` progress denominator (protocol-fixed 0..=65535).
pub const BREAK_PROGRESS_MAX: i32 = 65_535;

/// 客户端预测与权威服务端计时的容差（tick；5 tick = 250ms）。
///
/// Tolerance between client prediction and authoritative server timing
/// (ticks; 5 ticks = 250ms).
///
/// 实测（2026-10-07 线上日志）：由于服务端 `started_at` 从 START 包到达的
/// tick 才开始，比客户端按下晚网络半程加 tick 量化，客户端总是比服务端
/// 早 1-3 tick 提交（`need 60 ticks, have 58 ticks` /
/// `need 350 ticks, have 347 ticks`）。容差内的完成直接落地（不回滚）；
/// 超出容差的仍按作弊级早提交回滚并保留计时。
/// Measured (2026-10-07 live logs): clients always submit 1-3 ticks earlier
/// than the server (`need 60 ticks, have 58 ticks` /
/// `need 350 ticks, have 347 ticks`) because server-side `started_at`
/// starts on the tick the START packet arrives, later than the client press
/// by network half-trip plus tick quantization. In-tolerance completions
/// land directly (no rollback); out-of-tolerance ones still roll back as
/// cheating-level early submits and keep timing.
pub const BREAK_EARLY_TOLERANCE_TICKS: i32 = 5;

/// 最大破坏/放置交互距离平方（格²），参照 PowerNukkitX `Player.java`：
/// - 生存/冒险模式：7 格（`7² = 49.0`）
/// - 创造模式：13 格（`13² = 169.0`）
///
/// Max break/place interaction distance squared (blocks²), matching PowerNukkitX:
/// - Survival/Adventure: 7 blocks (`7² = 49.0`)
/// - Creative: 13 blocks (`13² = 169.0`)
pub const SURVIVAL_BLOCK_REACH_SQ: f32 = 49.0;
pub const CREATIVE_BLOCK_REACH_SQ: f32 = 169.0;

/// 热栏槽位数（协议固定 9 格，索引 0..=8）。
///
/// Hotbar slot count (protocol-fixed 9 slots, indices 0..=8).
pub const HOTBAR_SLOTS: u8 = 9;
