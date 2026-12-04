//! 编译期流体与定时方块更新配置（源自 `sc:liquid` / `sc:block_tick`）。
//!
//! Compiled fluid and scheduled-tick configuration derived from
//! `sc:liquid` and `sc:block_tick` block components.

use sc_packloader::block::{BlockTick, FluidReaction, Liquid};

/// 流体反应的编译视图（存储在 `BlockJsonSnapshot::fluid_reactions` 稠密列）。
///
/// Compiled fluid-reaction view stored in `BlockJsonSnapshot::fluid_reactions`.
///
/// 只有声明了 `sc:fluid_reaction` 且动作为 `destroy` 的状态才会占用一个 `Some`；
/// 其余状态为 `None`，热路径先看 [`crate::state::flags::FLUID_BREAKABLE`] 位再取本列。
///
/// Only states declaring `sc:fluid_reaction` with `action: destroy` occupy a `Some`;
/// the hot path checks [`crate::state::flags::FLUID_BREAKABLE`] before reading this column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FluidReactionCompiled {
    /// 触发反应的流体 `kind` 白名单（空 = 全部流体）。
    ///
    /// Fluid `kind` whitelist (empty = every fluid).
    pub fluids: Vec<Box<str>>,
    /// 冲毁后是否结算掉落表。
    ///
    /// Whether the destroy settles the loot table.
    pub drop_loot: bool,
}

impl FluidReactionCompiled {
    /// 从 `sc:fluid_reaction` 组件构造编译视图；`action: block` 返回 `None`
    /// （与未声明等价，不占位）。
    ///
    /// Builds the compiled view from `sc:fluid_reaction`; `action: block` returns `None`
    /// (equivalent to undeclared, occupying no slot).
    pub fn from_component(reaction: &FluidReaction) -> Option<Self> {
        if reaction.action != sc_packloader::block::FluidReactionAction::Destroy {
            return None;
        }
        Some(Self {
            fluids: reaction
                .fluids
                .iter()
                .map(|k| Box::from(k.as_str()))
                .collect(),
            drop_loot: reaction.drop_loot,
        })
    }

    /// 该反应是否由 `incoming_kind` 触发。
    ///
    /// Whether `incoming_kind` triggers this reaction.
    ///
    /// `None` 表示调用方只做"是否有流体能进入"的存在性判断（不知道具体种类）：
    /// 与 `sc:liquid` 的 `same_kind: None` 约定一致，按"任意流体"处理。
    /// 真正的写入路径总是传入具体 `kind`，因此白名单不会被静默放宽。
    ///
    /// `None` means the caller only asks "could any fluid enter" without knowing the
    /// kind; consistent with the `sc:liquid` `same_kind: None` convention it matches
    /// any fluid. Real write paths always pass a concrete `kind`, so the whitelist is
    /// never silently widened.
    #[inline]
    pub fn allows(&self, incoming_kind: Option<&str>) -> bool {
        if self.fluids.is_empty() {
            return true;
        }
        incoming_kind.is_none_or(|kind| self.fluids.iter().any(|f| f.as_ref() == kind))
    }
}


/// 流体在下界维度的覆盖参数（已编译期规约）。
///
/// Compiled Nether-dimension overrides for a liquid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidNetherCompiled {
    /// 下界 tick 间隔覆盖。
    pub tick_rate: Option<u32>,
    /// 下界每格深度递增覆盖。
    pub decay_per_block: Option<u8>,
}

/// 一条流体的只读编译配置文件（存储在 `BlockJsonSnapshot::fluids` 稠密列）。
///
/// Immutable compiled fluid profile stored per block state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FluidCompiled {
    /// 流体家族标识（如 `"water"`、`"lava"`）。
    pub kind: Box<str>,
    /// 默认维度推进间隔（ticks）。
    pub tick_rate: u32,
    /// 默认每格深度衰减步长（`liquid_depth` 增量）。
    pub decay_per_block: u8,
    /// 生成新水源所需水平直接相邻同族水源数（0 = 不自动生源）。
    pub source_neighbors: u8,
    /// 是否支持含水（允许写入 `sc:can_contain_liquid` 方块的 Layer 1）。
    pub can_waterlog: bool,
    /// 静止/源方块标识符。
    pub still_block: Option<Box<str>>,
    /// 流动变体标识符。
    pub flowing_block: Option<Box<str>>,
    /// 源头遇其他流体时自身转换产物 `(other_kind, target_block_ident)`。
    pub source_merges_with: Vec<(Box<str>, Box<str>)>,
    /// 非源流动液遇其他流体时自身转换产物 `(other_kind, target_block_ident)`。
    pub merges_with: Vec<(Box<str>, Box<str>)>,
    /// 向下流接触其他流体时目标位置转换产物 `(other_kind, target_block_ident)`。
    pub falling_merges_with: Vec<(Box<str>, Box<str>)>,
    /// 下界覆盖（如有）。
    pub nether: Option<FluidNetherCompiled>,
}

impl FluidCompiled {
    /// 从 packloader 解析出的 `sc:liquid` 组件构造编译视图。
    pub fn from_component(liquid: &Liquid) -> Self {
        let to_pairs = |map: &std::collections::BTreeMap<String, String>| -> Vec<(Box<str>, Box<str>)> {
            map.iter()
                .map(|(k, v)| (Box::from(k.as_str()), Box::from(v.as_str())))
                .collect()
        };
        Self {
            kind: Box::from(liquid.kind.as_str()),
            tick_rate: liquid.tick_rate,
            decay_per_block: liquid.decay_per_block,
            source_neighbors: liquid.source_neighbors,
            can_waterlog: liquid.can_waterlog,
            still_block: liquid
                .still_block
                .as_deref()
                .map(Box::from),
            flowing_block: liquid
                .flowing_block
                .as_deref()
                .map(Box::from),
            source_merges_with: to_pairs(&liquid.source_merges_with),
            merges_with: to_pairs(&liquid.merges_with),
            falling_merges_with: to_pairs(&liquid.falling_merges_with),
            nether: liquid.nether.as_ref().map(|ov| FluidNetherCompiled {
                tick_rate: ov.tick_rate,
                decay_per_block: ov.decay_per_block,
            }),
        }
    }

    /// 返回按维度（`is_nether`）规约后的 `(tick_rate, decay_per_block)`。
    #[inline]
    pub fn effective_flow_params(&self, is_nether: bool) -> (u32, u8) {
        if is_nether {
            if let Some(ov) = self.nether {
                return (
                    ov.tick_rate.unwrap_or(self.tick_rate).max(1),
                    ov.decay_per_block.unwrap_or(self.decay_per_block).max(1),
                );
            }
        }
        (self.tick_rate.max(1), self.decay_per_block.max(1))
    }

    /// 查询源头态（`depth == 0`）遇到 `other_kind` 时自身转换成的方块标识。
    #[inline]
    pub fn source_merge_target(&self, other_kind: &str) -> Option<&str> {
        self.source_merges_with
            .iter()
            .find(|(k, _)| k.as_ref() == other_kind)
            .map(|(_, v)| v.as_ref())
    }

    /// 查询流动液（`depth > 0`）遇到 `other_kind` 时自身转换成的方块标识。
    #[inline]
    pub fn flowing_merge_target(&self, other_kind: &str) -> Option<&str> {
        self.merges_with
            .iter()
            .find(|(k, _)| k.as_ref() == other_kind)
            .map(|(_, v)| v.as_ref())
    }

    /// 查询向下流动遇到 `other_kind` 时目标方块转换成的方块标识。
    #[inline]
    pub fn falling_merge_target(&self, other_kind: &str) -> Option<&str> {
        self.falling_merges_with
            .iter()
            .find(|(k, _)| k.as_ref() == other_kind)
            .map(|(_, v)| v.as_ref())
    }
}

/// 一条固定延迟调度配置（源自 `sc:block_tick`）。
///
/// Compiled fixed-delay tick specification derived from `sc:block_tick`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockTickCompiled {
    /// 延迟 tick 数（校验确保 `>= 1`）。
    pub delay: u32,
    /// 同 tick 优先级（数值越小越先执行）。
    pub priority: i8,
}

impl BlockTickCompiled {
    /// 从 `sc:block_tick` 组件构造。
    #[inline]
    pub fn from_component(comp: &BlockTick) -> Self {
        Self {
            delay: comp.delay,
            priority: comp.priority,
        }
    }
}
