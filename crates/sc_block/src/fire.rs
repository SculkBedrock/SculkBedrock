//! 编译期火焰配置（源自 `sc:flammable` / `sc:fire` / `sc:fire_base`）。
//!
//! Compiled fire configuration derived from `sc:flammable` / `sc:fire` /
//! `sc:fire_base`.
//!
//! 三个组件分别描述火焰族的一环：可燃方块（被点燃/烧毁的赔率）、火焰方块
//! （一张规则表）、火焰地基（能否长期承火、普通火是否转换）。
//! 核心层不认识任何具体方块名，热路径只读这里的编译列。
//!
//! The three components describe the three links of the fire family: flammable
//! blocks (odds of catching fire / burning away), fire blocks (one rule table),
//! and fire bases (sustaining fire, converting plain fire).

use sc_packloader::block::{Fire, FireBase, Flammable};

/// 可燃方块的编译视图（`BlockJsonSnapshot::flammables` 稠密列）。
///
/// Compiled view of a flammable block (`BlockJsonSnapshot::flammables`).
///
/// 只有"确实会参与火焰"的声明才占位：两个赔率都是 0 且没有替换物时编译为
/// `None`，与未声明等价（不置 `FLAMMABLE` 位）。
///
/// Only declarations that actually participate occupy a slot: zero odds with no
/// replacement compile to `None` (equivalent to undeclared, no `FLAMMABLE` bit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlammableCompiled {
    /// 鼓励邻格生火的权重（0 = 不鼓励蔓延）。
    ///
    /// Weight encouraging adjacent air to ignite (0 = never encourages spread).
    pub ignite_odds: u8,
    /// 自身被点燃/烧毁的权重（0 = 不可被点燃）。
    ///
    /// Weight of catching fire / burning away (0 = cannot be ignited).
    pub burn_odds: u8,
    /// 烧毁后替换成的方块标识符（`None` = 由执行器决定：空气或火）。
    ///
    /// Identifier it becomes after burning (`None` = executor decides: air or fire).
    pub replace_with: Option<Box<str>>,
}

impl FlammableCompiled {
    /// 从 `sc:flammable` 构造编译视图；语义惰性的声明返回 `None`。
    ///
    /// Builds the compiled view; semantically inert declarations return `None`.
    ///
    /// - `flammable`: 解析后的组件
    pub fn from_component(flammable: &Flammable) -> Option<Self> {
        if flammable.ignite_odds == 0
            && flammable.burn_odds == 0
            && flammable.on_burn.replace_with.is_none()
        {
            return None;
        }
        Some(Self {
            ignite_odds: flammable.ignite_odds,
            burn_odds: flammable.burn_odds,
            replace_with: flammable
                .on_burn
                .replace_with
                .as_deref()
                .map(Box::from),
        })
    }
}

/// 火焰方块的编译视图（`BlockJsonSnapshot::fires` 稠密列）。
///
/// Compiled view of a fire block (`BlockJsonSnapshot::fires`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FireCompiled {
    /// 计划刻基础延迟（tick，至少 1）。
    ///
    /// Base scheduled-tick delay in ticks (at least 1).
    pub tick_base: u32,
    /// 计划刻抖动上限（tick）。
    ///
    /// Scheduled-tick jitter bound in ticks.
    pub tick_jitter: u32,
    /// 邻格通知延迟（只做站位检查）。
    ///
    /// Neighbor-notification delay (standing check only).
    pub neighbor_delay: u32,
    /// age 上限。
    ///
    /// Maximum age.
    pub age_max: u8,
    /// 每次步进 age 的最大增量。
    ///
    /// Maximum age increment per step.
    pub age_step_max: u8,
    /// 是否主动蔓延。
    ///
    /// Whether it spreads.
    pub spreads: bool,
    /// 邻接可燃方块时是否保持不灭。
    ///
    /// Whether an adjacent flammable block keeps it alive.
    pub sustain_on_flammable_neighbor: bool,
    /// 水平六邻点燃判定分母。
    ///
    /// Denominator of the horizontal ignite roll.
    pub catch_horizontal: u32,
    /// 垂直六邻点燃判定分母。
    ///
    /// Denominator of the vertical ignite roll.
    pub catch_vertical: u32,
    /// 蔓延扫描水平半径。
    ///
    /// Horizontal radius of the spread scan.
    pub spread_radius: u8,
    /// 蔓延扫描最低 y 偏移。
    ///
    /// Lowest y offset of the spread scan.
    pub spread_y_min: i8,
    /// 蔓延扫描最高 y 偏移。
    ///
    /// Highest y offset of the spread scan.
    pub spread_y_max: i8,
    /// 每高一格额外增加的分母。
    ///
    /// Extra denominator per block above.
    pub vertical_penalty: u32,
    /// 蔓延公式分子常数。
    ///
    /// Numerator constant of the spread formula.
    pub chance_base_bonus: u32,
    /// 蔓延公式分母的 age 偏移。
    ///
    /// Age offset of the spread denominator.
    pub chance_age_offset: u32,
    /// 是否会被雨浇灭（预留）。
    ///
    /// Whether rain extinguishes it (reserved).
    pub rain_extinguish: bool,
}

impl FireCompiled {
    /// 从 `sc:fire` 构造编译视图。
    ///
    /// Builds the compiled view from `sc:fire`.
    ///
    /// - `fire`: 解析后的组件
    pub fn from_component(fire: &Fire) -> Self {
        Self {
            tick_base: fire.tick_delay.base,
            tick_jitter: fire.tick_delay.jitter,
            neighbor_delay: fire.neighbor_delay,
            age_max: fire.age_max,
            age_step_max: fire.age_step_max,
            spreads: fire.spreads,
            sustain_on_flammable_neighbor: fire.sustain_on_flammable_neighbor,
            catch_horizontal: fire.catch_bound.horizontal,
            catch_vertical: fire.catch_bound.vertical,
            spread_radius: fire.spread_volume.radius,
            spread_y_min: fire.spread_volume.y_min,
            spread_y_max: fire.spread_volume.y_max,
            vertical_penalty: fire.spread_volume.vertical_penalty,
            chance_base_bonus: fire.chance.base_bonus,
            chance_age_offset: fire.chance.age_offset,
            rain_extinguish: fire.rain_extinguish,
        }
    }
}

/// 火焰地基的编译视图（`BlockJsonSnapshot::fire_bases` 稠密列）。
///
/// Compiled view of a fire base (`BlockJsonSnapshot::fire_bases`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FireBaseCompiled {
    /// 火焰在其上永不因缺燃料而熄灭。
    ///
    /// Fire on top never dies from lack of fuel.
    pub eternal: bool,
    /// 普通火落上去时转换成的火焰标识符。
    ///
    /// Fire identifier plain fire converts into on this base.
    pub fire: Option<Box<str>>,
}

impl FireBaseCompiled {
    /// 从 `sc:fire_base` 构造编译视图；惰性声明返回 `None`。
    ///
    /// Builds the compiled view; inert declarations return `None`.
    ///
    /// - `base`: 解析后的组件
    pub fn from_component(base: &FireBase) -> Option<Self> {
        if !base.eternal && base.fire.is_none() {
            return None;
        }
        Some(Self {
            eternal: base.eternal,
            fire: base.fire.as_deref().map(Box::from),
        })
    }
}
