//! 编译期堆叠配置（源自 `sc:stackable`）。
//!
//! Compiled stacking configuration derived from `sc:stackable`.
//!
//! 堆叠数量编码在方块自身的原版 `states` 里（`growth` / `candles` /
//! `turtle_egg_count` / `height` ...）。本模块只做三件事：
//! 1. 把声明编译成规则（面掩码、白名单、前置状态）；
//! 2. 逐状态算出"当前份数"与"能否继续叠加"；
//! 3. 提供"在保持其它属性不变的前提下推进/回退一级"的状态解析。
//!
//! 核心层不认识任何具体方块；层数、面、掉落语义全部来自数据。
//!
//! The layer count lives in the block's own vanilla `states`. This module only
//! compiles the rule, derives per-state counts, and resolves the next/previous
//! state while preserving every other property.

use std::sync::Arc;

use sc_packloader::block::{PropValue, StackBreakBehavior, StackItemMatch, StackValue, Stackable};

use crate::block_json::{BlockJsonSnapshot, StateCompileCtx};
use crate::registry::BlockStateRegistry;
use sc_packloader::block::BlockJsonError;
use sc_packloader::macros::ComponentKey;
use sc_world::chunk::BlockRuntimeId;

/// 六面全部允许（`allowed_faces` 为空时的缺省掩码）。
///
/// All six faces allowed (the default mask when `allowed_faces` is empty).
const ALL_FACES: u8 = 0b0011_1111;

/// 面名到掩码位（与 `FACE_OFFSETS` 的顺序一致：down/up/north/south/west/east）。
///
/// Face name to mask bit (same order as `FACE_OFFSETS`).
const FACE_NAMES: [(&str, u8); 6] = [
    ("down", 0),
    ("up", 1),
    ("north", 2),
    ("south", 3),
    ("west", 4),
    ("east", 5),
];

/// 一个方块类型的堆叠规则（同类型的全部状态共享一份）。
///
/// The stacking rule of one block type (shared by all of its states).
#[derive(Clone, Debug, PartialEq)]
pub struct StackableRule {
    /// 层数属性名。
    ///
    /// Layer-count property name.
    pub property: Box<str>,
    /// 有序层级值。
    ///
    /// Ordered level values.
    pub values: Vec<StackValue>,
    /// 手持匹配策略。
    ///
    /// Held-block matching strategy.
    pub item_match: StackItemMatch,
    /// `block_list` 模式的白名单。
    ///
    /// Whitelist for `block_list` mode.
    pub match_blocks: Vec<Box<str>>,
    /// 前置状态约束。
    ///
    /// Pre-condition state requirements.
    pub require_states: Vec<(Box<str>, StackValue)>,
    /// 允许触发的面掩码（bit0=down … bit5=east）。
    ///
    /// Allowed-face mask (bit0 = down … bit5 = east).
    pub face_mask: u8,
    /// 潜行时是否仍可堆叠。
    ///
    /// Whether sneaking still stacks.
    pub allow_when_sneaking: bool,
    /// 是否探测点击面偏移的相邻格。
    ///
    /// Whether the face-offset neighbour is probed.
    pub check_target_adjacent: bool,
    /// 满层溢出目标方块标识符。
    ///
    /// Overflow block identifier when past the maximum.
    pub overflow_block: Option<Box<str>>,
    /// 破坏策略。
    ///
    /// Break behaviour.
    pub break_behavior: StackBreakBehavior,
}

/// 单个状态的堆叠槽（`BlockJsonSnapshot::stackables` 稠密列）。
///
/// Per-state stacking slot (`BlockJsonSnapshot::stackables`).
#[derive(Clone, Debug, PartialEq)]
pub struct StackableCompiled {
    /// 所属方块的规则。
    ///
    /// Rule of the owning block type.
    pub rule: Arc<StackableRule>,
    /// 当前份数（`1..=max_count`）。
    ///
    /// Current layer count (`1..=max_count`).
    pub count: u8,
    /// 最大份数。
    ///
    /// Maximum layer count.
    pub max_count: u8,
    /// 当前状态是否还能接受叠加（前置状态满足且未满，或满层但有溢出目标）。
    ///
    /// Whether this state can accept another layer (pre-conditions hold and it is
    /// below the maximum, or it is full but declares an overflow target).
    pub can_accept: bool,
}

impl StackableCompiled {
    /// 从组件与该状态的属性赋值构造；属性值不在 `values` 中时返回 `None`。
    ///
    /// Builds the slot from the component and the state's property assignments;
    /// returns `None` when the property value is not part of `values`.
    ///
    /// - `stackable`: 解析后的组件
    /// - `state_props`: 该状态的规范属性赋值
    pub fn from_component(
        stackable: &Stackable,
        state_props: &[(String, PropValue)],
    ) -> Option<Self> {
        let max_count = u8::try_from(stackable.values.len()).ok()?;
        let current = state_props
            .iter()
            .find(|(name, _)| name == &stackable.property)
            .map(|(_, value)| value.clone())?;
        let index = stackable
            .values
            .iter()
            .position(|value| value.to_prop_value() == current)?;
        let count = u8::try_from(index + 1).ok()?;

        let requires_met = stackable.require_states.iter().all(|(name, want)| {
            state_props
                .iter()
                .find(|(prop, _)| prop == name)
                .is_some_and(|(_, have)| have == &want.to_prop_value())
        });
        if !requires_met {
            return None;
        }

        let mut face_mask = ALL_FACES;
        if !stackable.allowed_faces.is_empty() {
            face_mask = 0;
            for name in &stackable.allowed_faces {
                if let Some((_, bit)) = FACE_NAMES.iter().find(|(n, _)| n == name) {
                    face_mask |= 1 << bit;
                }
            }
        }

        let can_accept = count < max_count || stackable.on_max_overflow_block.is_some();
        Some(Self {
            rule: Arc::new(StackableRule {
                property: Box::from(stackable.property.as_str()),
                values: stackable.values.clone(),
                item_match: stackable.item_match,
                match_blocks: stackable
                    .match_blocks
                    .iter()
                    .map(|b| Box::from(b.as_str()))
                    .collect(),
                require_states: stackable
                    .require_states
                    .iter()
                    .map(|(k, v)| (Box::from(k.as_str()), v.clone()))
                    .collect(),
                face_mask,
                allow_when_sneaking: stackable.allow_when_sneaking,
                check_target_adjacent: stackable.check_target_adjacent,
                overflow_block: stackable
                    .on_max_overflow_block
                    .as_deref()
                    .map(Box::from),
                break_behavior: stackable.break_behavior,
            }),
            count,
            max_count,
            can_accept,
        })
    }
}

impl StackableRule {
    /// 该面是否允许触发堆叠。
    ///
    /// Whether stacking may trigger from this face index (0=down … 5=east).
    ///
    /// - `face`: 协议面 id
    #[inline]
    pub fn allows_face(&self, face: u8) -> bool {
        face < 6 && (self.face_mask & (1 << face)) != 0
    }
}

/// 编译单个状态的 `sc:stackable` 列（`None` = 不可堆叠）。
///
/// Compiles one state's `sc:stackable` column (`None` = not stackable).
///
/// 校验（失败即拒绝整包）：
/// - `property` 非空且在 `description.states` 中声明；
/// - `values` 至少 2 个、无重复、且每个值都在该属性的值域内；
/// - `allowed_faces` 只含六个合法面名；
/// - `item_match = block_list` 时 `match_blocks` 非空。
///
/// Validation (a failure rejects the whole pack): the property is declared, the
/// values are distinct and inside its domain, the faces are legal, and
/// `block_list` mode carries a non-empty whitelist.
pub fn compile_stackable(
    ctx: &StateCompileCtx<'_>,
) -> Result<Option<StackableCompiled>, BlockJsonError> {
    use sc_packloader::block::component::Stackable as Schema;

    let Some(raw) = ctx.merged.get(Schema::NAME) else {
        return Ok(None);
    };
    let parsed: Schema = serde_json::from_value(raw.clone())
        .map_err(|e| ctx.bad(Schema::NAME, format!("内部不一致：{e}")))?;

    if parsed.property.trim().is_empty() {
        return Err(ctx.bad(Schema::NAME, "property 不能为空"));
    }
    if parsed.values.len() < 2 {
        return Err(ctx.bad(Schema::NAME, "values 至少需要 2 个层级"));
    }
    for (i, value) in parsed.values.iter().enumerate() {
        if parsed.values[..i].contains(value) {
            return Err(ctx.bad(
                Schema::NAME,
                format!("values 含重复层级 {:?}", value),
            ));
        }
    }
    let Some(property) = ctx
        .file_properties
        .iter()
        .find(|p| p.name == parsed.property)
    else {
        return Err(ctx.bad(
            Schema::NAME,
            format!(
                "property {:?} 未在 description.states 中声明",
                parsed.property
            ),
        ));
    };
    for value in &parsed.values {
        if !property.values.contains(&value.to_prop_value()) {
            return Err(ctx.bad(
                Schema::NAME,
                format!(
                    "层级值 {:?} 不在属性 {} 的值域内",
                    value, parsed.property
                ),
            ));
        }
    }
    for name in &parsed.allowed_faces {
        if !FACE_NAMES.iter().any(|(n, _)| n == name) {
            return Err(ctx.bad(
                Schema::NAME,
                format!("allowed_faces 含非法面名 {name:?}"),
            ));
        }
    }
    if parsed.item_match == StackItemMatch::BlockList && parsed.match_blocks.is_empty() {
        return Err(ctx.bad(
            Schema::NAME,
            "item_match = block_list 时 match_blocks 不能为空",
        ));
    }
    // 前置约束的属性必须真实存在，否则该声明永远不会生效（静默失效比报错更糟）。
    for (name, _) in &parsed.require_states {
        if !ctx.file_properties.iter().any(|p| &p.name == name) {
            return Err(ctx.bad(
                Schema::NAME,
                format!("require_states 引用了未声明的属性 {name:?}"),
            ));
        }
    }

    Ok(StackableCompiled::from_component(&parsed, ctx.state_props))
}

/// 在保持其它属性不变的前提下推进（`delta > 0`）或回退（`delta < 0`）堆叠层级。
///
/// Advances (`delta > 0`) or recedes (`delta < 0`) the stack level while keeping
/// every other property unchanged.
///
/// - `registry`: 状态注册表
/// - `snapshot`: 方块快照
/// - `state`: 当前运行时状态
/// - `delta`: 层级增量
///
/// 越界时：正向且声明了 `on_max_overflow_block` 则解析该方块的默认态，否则 `None`。
/// Out of range: forward with an overflow block resolves its default state, else `None`.
pub fn stackable_step(
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    state: BlockRuntimeId,
    delta: i32,
) -> Option<BlockRuntimeId> {
    let dense = registry.by_runtime_id(state)?;
    let slot = snapshot.stackable_of(dense.0)?;
    let target = i32::from(slot.count) - 1 + delta;
    let max = i32::from(slot.max_count);

    if target >= max {
        let overflow = slot.rule.overflow_block.as_deref()?;
        return snapshot.default_hash(overflow).map(BlockRuntimeId);
    }
    if target < 0 {
        return None;
    }
    let value = slot.rule.values.get(target as usize)?.to_prop_value();
    let index = snapshot.with_property_typed(dense.0, &slot.rule.property, value)?;
    snapshot.state(index).map(|st| BlockRuntimeId(st.hash))
}
