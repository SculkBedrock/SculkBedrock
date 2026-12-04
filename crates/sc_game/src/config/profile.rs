//! 玩家档案持久化调参：缓存与读写队列容量。
//!
//! Player-profile persistence tuning: cache and read/write queue capacities.

pub const PROFILE_CACHE_CAPACITY: usize = 512;
pub const PROFILE_WRITE_QUEUE_CAPACITY: usize = 128;
pub const PROFILE_READ_QUEUE_CAPACITY: usize = 64;
