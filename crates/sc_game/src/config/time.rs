//! 时间基准：tick 频率与换算。
//!
//! Time base: tick rate and conversions.

use std::time::Duration;

/// Bedrock 固定 tick 频率（20 TPS）。
///
/// Bedrock's fixed tick rate (20 TPS).
pub const TICKS_PER_SECOND: f32 = 20.0;

/// 一个游戏 tick 的墙钟时长（50 ms）。
///
/// Wall-clock duration of one game tick (50 ms).
pub const TICK_INTERVAL: Duration = Duration::from_millis(50);

/// 默认玩家眼高（格），用于传送后向客户端回报的位置。
///
/// Default player eye height (blocks), used when reporting a teleported
/// position back to the client.
pub const DEFAULT_EYE_HEIGHT: f32 = 1.62;

/// 秒换算为 tick（向上取整，至少 1 tick），用于挖掘时长。
///
/// Converts seconds to ticks (rounded up, at least 1), used by mining
/// durations.
#[inline]
pub fn ticks_from_seconds_ceil(seconds: f32) -> i32 {
    ((seconds * TICKS_PER_SECOND).ceil() as i32).max(1)
}

/// 秒换算为 tick（四舍五入，非负），用于燃料等累计时长。
///
/// Converts seconds to ticks (rounded, non-negative), used by accumulated
/// durations such as fuel burn time.
#[inline]
pub fn ticks_from_seconds_round(seconds: f32) -> u32 {
    (seconds * TICKS_PER_SECOND).round().max(0.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceil_conversion_never_returns_zero_ticks() {
        assert_eq!(ticks_from_seconds_ceil(0.0), 1);
        assert_eq!(ticks_from_seconds_ceil(0.01), 1);
        assert_eq!(ticks_from_seconds_ceil(1.5), 30);
        assert_eq!(ticks_from_seconds_ceil(3.0), 60);
    }

    #[test]
    fn round_conversion_matches_fuel_scaling() {
        assert_eq!(ticks_from_seconds_round(0.0), 0);
        assert_eq!(ticks_from_seconds_round(1.5), 30);
        assert_eq!(ticks_from_seconds_round(10.0), 200);
        assert_eq!(ticks_from_seconds_round(f32::NAN), 0);
    }
}
