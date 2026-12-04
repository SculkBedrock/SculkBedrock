//! 跨维度传送事务调参：并发、准备与屏障等待上限。
//!
//! Cross-dimension transfer tuning: concurrency, prepare and barrier caps.

pub const MAX_CONCURRENT_TRANSFERS: usize = 256;
pub const MAX_PREPARE_TICKS: u32 = 400;
pub const MAX_STREAM_BARRIER_TICKS: u32 = 40;
pub const MAX_ACK_WAIT_TICKS: u32 = 200;
