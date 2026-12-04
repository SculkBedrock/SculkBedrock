//! 网络边界调参：出站队列、背压、故障隔离与输入缓冲上限。
//!
//! Network-boundary tuning: outbox, backpressure, fault isolation and input
//! buffer caps.

/// 出站队列默认可容纳的意图条数。
///
/// Default number of intents the outbox may hold.
pub const OUTBOX_MAX_ENTRIES: usize = 8192;
/// 可靠事实的独立配额（不得被状态覆盖挤占）。
///
/// Separate quota for reliable facts (never evicted by state overwrites).
pub const OUTBOX_MAX_FACT_ENTRIES: usize = 16384;
/// 出站队列保留的字节上限（8 MiB）。
///
/// Retained-byte cap for the outbox (8 MiB).
pub const OUTBOX_MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;

/// 背压队列默认待处理上限。
///
/// Default pending cap for the backpressure queue.
pub const BACKPRESSURE_MAX_PENDING: usize = 4096;
/// 不可恢复错误的日志节流间隔。
///
/// Log throttle interval for unrecoverable errors.
pub const BACKPRESSURE_LOG_INTERVAL: u64 = 100;

/// 连接故障隔离的默认待处理上限。
///
/// Default pending cap for connection-fault isolation.
pub const CONNECTION_FAULTS_MAX_PENDING: usize = 1024;

/// 每玩家移动输入缓冲上限。
///
/// Per-player movement input buffer cap.
pub const MAX_PENDING_MOVEMENT_INPUT: usize = 64;
