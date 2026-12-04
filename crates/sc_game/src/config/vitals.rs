//! 生命体征与生存调参：饥饿、氧气、摔落、冻结、受伤冷却与重生。
//!
//! Vitals and survival tuning: hunger, oxygen, fall damage, freezing, hurt
//! cooldown and respawn.

// ── 饥饿 / Hunger ───────────────────────────────────────────────────────────

pub const HUNGER_MAX: f32 = 20.0;
pub const SATURATION_MAX: f32 = 20.0;
/// 消耗度安全上限（Bedrock 单次上限为 20；级联逻辑通常把余量保持在 4 以下）。
///
/// Exhaustion safety ceiling (Bedrock single-moment cap is 20; the cascade
/// normally keeps the remainder under 4).
pub const EXHAUSTION_MAX: f32 = 20.0;
/// 消耗度阈值：越过一次扣 1 点饱和度（否则扣 1 点饥饿）。
///
/// Exhaustion threshold: crossing it drains 1 saturation (else 1 hunger).
pub const EXHAUSTION_THRESHOLD: f32 = 4.0;
/// 低于该位移视为未移动（抗抖动）。
///
/// Displacement below this counts as standing still (jitter guard).
pub const MOVE_THRESHOLD: f32 = 0.05;
pub const SPRINT_EXHAUSTION_PER_BLOCK: f32 = 0.1;
/// 连续离地第 3 tick 的起跳消耗（疾跑时为 0.2）。
///
/// Takeoff cost on the 3rd consecutive airborne tick (0.2 while sprinting).
pub const JUMP_EXHAUSTION: f32 = 0.05;
pub const SPRINT_JUMP_EXHAUSTION: f32 = 0.2;
pub const MINE_EXHAUSTION_PER_BLOCK: f32 = 0.005;
/// 饥饿低于该值时疾跑按走路计价（走路为 0）。
///
/// Sprinting costs walk price (zero) below this hunger level.
pub const SPRINT_FOOD_MIN: f32 = 6.0;
/// 起跳判定所需的连续离地 tick 数。
///
/// Consecutive airborne ticks required for a takeoff charge.
pub const JUMP_TAKEOFF_AIR_TICKS: u8 = 3;
/// 游泳每格消耗度（尚无水中信号时的首版规则）。
///
/// Exhaustion per block while swimming (first-pass rule without a water
/// signal).
pub const SWIM_EXHAUSTION_PER_BLOCK: f32 = 0.01;
/// 每点营养恢复的饱和度倍率。
///
/// Saturation gain per point of nutrition.
pub const SATURATION_PER_NUTRITION: f32 = 2.0;
/// 一次饥饿/饱和度扣减的点数。
///
/// Points removed by one hunger/saturation drain step.
pub const HUNGER_POINT_STEP: f32 = 1.0;
/// 饥饿/回血阶段间隔（tick；80 tick = 4s）。
///
/// Starvation/regen cadence in ticks (80 ticks = 4s).
pub const HUNGER_PHASE_INTERVAL: u8 = 80;
/// 和平难度回血间隔（tick）。
///
/// Peaceful healing interval in ticks.
pub const PEACEFUL_MEND_INTERVAL: u8 = 20;
/// 和平难度回食间隔（tick）。
///
/// Peaceful food refill interval in ticks.
pub const PEACEFUL_REFILL_INTERVAL: u8 = 10;
pub const REGEN_FOOD_MIN: f32 = 18.0;
pub const REGEN_EXHAUSTION_COST: f32 = 6.0;
/// 各难度饿死的生命下限（Hard 无下限：0 即死）。
///
/// Starvation HP floors by difficulty (Hard has none: floor 0 kills).
pub const STARVE_FLOOR_EASY: f32 = 10.0;
pub const STARVE_FLOOR_NORMAL: f32 = 1.0;

// ── 氧气 / Oxygen ───────────────────────────────────────────────────────────

pub const DEFAULT_MAX_AIR: f32 = 300.0;
pub const AIR_RECOVERY_PER_TICK: f32 = 5.0;
/// 氧气耗尽后的溺水伤害触发间隔（20 tick = 1s）。
///
/// Drowning damage interval after air runs out (20 ticks = 1s).
pub const DROWNING_INTERVAL_TICKS: u8 = 20;
/// 每次溺水伤害点数（2.0 = 1 颗心）。
///
/// Damage per drowning tick (2.0 = one heart).
pub const DROWNING_DAMAGE: f32 = 2.0;
/// 氧气同步限流窗口（tick）。
///
/// Air-sync throttling window in ticks.
pub const AIR_SYNC_THRESHOLD_TICKS: i16 = 20;
/// 玩家高度低于该值时按游泳/爬行姿态取眼高。
///
/// Below this height the player is treated as swimming/crawling for eye height.
pub const SWIMMING_HEIGHT_THRESHOLD: f32 = 1.0;
/// 游泳/爬行姿态的眼高比例。
///
/// Eye-height ratio while swimming/crawling.
pub const EYE_HEIGHT_SWIMMING_RATIO: f32 = 0.4;
/// 站立姿态的眼高比例。
///
/// Eye-height ratio while standing.
pub const EYE_HEIGHT_STANDING_RATIO: f32 = 0.85;

// ── 摔落 / Fall damage ──────────────────────────────────────────────────────

/// 摔落偏移：前 3.255 格内不受伤害。
///
/// Fall-damage offset: no damage within the first 3.255 blocks.
pub const FALL_DAMAGE_OFFSET: f32 = 3.255;
/// 低于该结算距离只产生方块副作用，绝不造成伤害。
///
/// Below this settled distance only block side effects apply, never damage.
pub const FALL_LANDING_THRESHOLD: f32 = 0.75;

// ── 受伤 / Hurt ─────────────────────────────────────────────────────────────

/// 默认受伤无敌帧长度（tick；Vanilla 为 10 tick = 0.5s）。
///
/// Default hurt invulnerability duration in ticks (10 ticks = 0.5s in Vanilla).
pub const DEFAULT_HURT_COOLDOWN_TICKS: u8 = 10;

// ── 冻结 / Freezing ─────────────────────────────────────────────────────────

pub const DEFAULT_MAX_FREEZE_TICKS: u16 = 140;
pub const DEFAULT_THAW_RATE: u16 = 2;
pub const FREEZE_SYNC_STEP: f32 = 0.05;

// ── 重生 / Respawn ──────────────────────────────────────────────────────────

pub const RESPAWN_SATURATION: f32 = 20.0;
