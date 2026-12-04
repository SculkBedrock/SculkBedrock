//! 传送门域调参：框架尺寸、搜索半径、充能与作业预算。
//!
//! Portal-domain tuning: frame dimensions, search radii, charge timing and
//! job budgets.

// ── 下界门框架 / Nether portal frame ────────────────────────────────────────

pub const MIN_PORTAL_INNER_WIDTH: i32 = 2;
pub const MAX_PORTAL_INNER_WIDTH: i32 = 21;
pub const MIN_PORTAL_INNER_HEIGHT: i32 = 3;
pub const MAX_PORTAL_INNER_HEIGHT: i32 = 21;
/// 框架连通性 BFS 的节点上限。
///
/// Node cap for the frame-connectivity BFS.
pub const MAX_PORTAL_BFS: usize = 512;

// ── 落点搜索 / Destination search ───────────────────────────────────────────

pub const NETHER_ENTRY_SEARCH_RADIUS: i32 = 16;
pub const OVERWORLD_ENTRY_SEARCH_RADIUS: i32 = 128;
pub const NETHER_PRELOAD_CHUNK_RADIUS: i32 = 1;
pub const OVERWORLD_PRELOAD_CHUNK_RADIUS: i32 = 2;

// ── 末地平台 / End platform ─────────────────────────────────────────────────

pub const END_PLATFORM_CENTER_X: i32 = 100;
pub const END_PLATFORM_FLOOR_Y: i32 = 48;
pub const END_PLATFORM_CENTER_Z: i32 = 0;
/// 末地坑洞 BFS 的节点上限。
///
/// Node cap for the End pit BFS.
pub const MAX_END_PIT_BFS: usize = 64;

// ── 充能与冷却 / Charge and cooldown ────────────────────────────────────────

pub const PORTAL_CHARGE_TICKS_SURVIVAL: u16 = 80;
pub const PORTAL_CHARGE_TICKS_CREATIVE: u16 = 1;
pub const EXIT_CLEARANCE_TICKS: u16 = 5;
pub const PORTAL_POST_TRANSFER_COOLDOWN_TICKS: u16 = 10;

// ── 作业预算 / Job budgets ──────────────────────────────────────────────────

pub const MAX_PORTAL_NEIGHBOR_QUEUE: usize = 2048;
pub const MAX_PORTAL_CLEANUP_PER_TICK: usize = 256;
pub const MAX_CONCURRENT_PORTAL_JOBS: usize = 128;
pub const MAX_NON_PLAYER_PORTAL_JOBS: usize = 32;
pub const MAX_NON_PLAYER_PORTAL_SCANS_PER_TICK: usize = 128;
pub const MAX_CONCURRENT_PORTAL_WORKERS: usize = 16;
pub const MAX_PORTAL_PREP_TICKS: u32 = 400;
