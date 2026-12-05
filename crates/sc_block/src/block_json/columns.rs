//! 方块快照稠密列的声明宏：字段、构造、逐行压入与独立列编译的唯一来源。
//!
//! Declarative macro owning the dense column set of [`BlockJsonSnapshot`]: fields,
//! construction, row push, and independent-column compilation.
//!
//! 为什么需要宏：Rust 无法在结构体字段位置展开宏（`struct S { a: u32, m!() }` 不合法），
//! 因此列清单一旦要"只写一处"，宏就必须生成**整个** `BlockJsonSnapshot`（含顶部元信息
//! 字段）。这样新增一个方块组件只需在 [`define_block_columns!`] 里加一行，其余
//! （字段、预分配、`push_row`、长度断言、独立列解码、编译期穷尽校验）全部自动跟随。
//!
//! Why a macro: Rust cannot expand a macro in struct-field position, so keeping the
//! column list in one place means the macro generates the **whole** `BlockJsonSnapshot`
//! (metadata fields included). Adding a component then costs exactly one line here.

use std::collections::HashMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;

use sc_packloader::block::component::*;
use sc_packloader::block::BlockJsonError;
use sc_packloader::loot_tables::Loot;
use sc_packloader::macros::ComponentKey;

use super::{
    HazardCompiled, MovementModifierCompiled, PlantCompiled, PlantDoubleRole, PortalCompiled,
    SnapState, SnapType,
};
use crate::fire::{FireBaseCompiled, FireCompiled, FlammableCompiled};
use crate::fluid::{BlockTickCompiled, FluidCompiled, FluidReactionCompiled};
use crate::stackable::{compile_stackable, StackableCompiled};
use crate::mining_drops::{DropCompiled, MiningCompiled};
use crate::workstation::{ChestDecl, CraftingTableDecl, FurnaceDecl};

/// 标记"该组件的编译策略已在稠密列表宏中声明"。
///
/// Marks a component as having a declared compilation strategy in the dense column macro.
///
/// 由 [`define_block_columns!`] 为每个 `from T` 条目自动实现，派生列消费的组件
/// 用 [`mark_handled!`] 显式补上。`sc_packloader` 的组件清单新增条目后，若此处
/// 缺少实现，[`assert_all_components_compiled!`] 会直接编译失败
/// （`T: BlockColumnSpec` 不满足），从而杜绝"解析了但漏编译、静默掉进冷路径"。
///
/// Implemented by [`define_block_columns!`] for every `from T` entry, and explicitly
/// by [`mark_handled!`] for components consumed by derived columns. Adding a component
/// to `sc_packloader`'s list without a strategy here fails to compile.
pub trait BlockColumnSpec {}

/// 单状态编译的只读上下文（替代原先 11 个平铺参数）。
///
/// Read-only per-state compilation context (replaces the previous 11 flat parameters).
pub struct StateCompileCtx<'a> {
    /// 合并后的组件 JSON 映射。
    ///
    /// Merged component JSON map.
    pub merged: &'a std::collections::BTreeMap<String, serde_json::Value>,
    /// 包内战利品表。
    ///
    /// In-pack loot tables.
    pub loot_tables: &'a std::collections::BTreeMap<String, serde_json::Value>,
    /// 文件级属性定义。
    ///
    /// File-level property definitions.
    pub file_properties: &'a [sc_packloader::block::PropertyDef],
    /// 本状态的规范属性赋值。
    ///
    /// Canonical property assignments of this state.
    pub state_props: &'a [(String, sc_packloader::block::PropValue)],
    /// 包标识（错误定位用）。
    ///
    /// Pack id (for error locations).
    pub pack_id: &'a str,
    /// 文件路径（错误定位用）。
    ///
    /// File path (for error locations).
    pub file: &'a str,
    /// 规范状态键（错误定位用）。
    ///
    /// Canonical state key (for error locations).
    pub key: &'a str,
    /// bundle 预算。
    ///
    /// Bundle budgets.
    pub budgets: &'a sc_packloader::block::BlockBundleBudgets,
    /// 物品存在性判定。
    ///
    /// Item existence probe.
    pub item_exists: &'a dyn Fn(&str) -> bool,
}

impl<'a> StateCompileCtx<'a> {
    /// 解码本状态声明的组件；未声明返回 `Ok(None)`，类型不匹配即报错。
    ///
    /// Decodes the component declared on this state; `Ok(None)` when undeclared,
    /// a type mismatch is an error.
    ///
    /// - `T`: 组件类型（必须已在 `sc_packloader` 注册）
    pub fn decode<T>(&self) -> Result<Option<T>, BlockJsonError>
    where
        T: ComponentKey + DeserializeOwned,
    {
        let Some(raw) = self.merged.get(T::NAME) else {
            return Ok(None);
        };
        serde_json::from_value::<T>(raw.clone())
            .map(Some)
            .map_err(|e| self.bad(T::NAME, format!("内部不一致：{e}")))
    }

    /// 本状态是否声明了该组件（仅判键存在，不做反序列化）。
    ///
    /// Whether this state declares the component (key presence only).
    pub fn has<T: ComponentKey>(&self) -> bool {
        self.merged.contains_key(T::NAME)
    }

    /// 构造带完整位置信息的组件级错误。
    ///
    /// Builds a component-scoped error carrying the full location.
    ///
    /// - `component`: 组件键
    /// - `detail`: 错误描述
    pub fn bad(&self, component: &str, detail: impl Into<String>) -> BlockJsonError {
        BlockJsonError::new(
            self.pack_id,
            self.file,
            format!(
                "$.minecraft:block.components.{component}（状态 {:?}）",
                self.key
            ),
            detail,
        )
    }
}

/// 编译 `minecraft:collision_box`（`enabled: false` 编译为空列表 = 无碰撞）。
///
/// Compiles `minecraft:collision_box` (`enabled: false` compiles to an empty list = no collision).
pub fn compile_collision(
    ctx: &StateCompileCtx<'_>,
) -> Result<Option<Vec<[f32; 6]>>, BlockJsonError> {
    let Some(raw) = ctx.merged.get(CollisionBoxes::NAME) else {
        return Ok(None);
    };
    let boxes = collision_boxes_of(raw)
        .map_err(|e| ctx.bad(CollisionBoxes::NAME, format!("内部不一致：{e}")))?;
    let mut out = Vec::new();
    for b in boxes {
        if !b.enabled {
            // 无碰撞以空列表表达。
            //
            // No collision is expressed as an empty list.
            out.clear();
            break;
        }
        out.push([
            b.origin[0],
            b.origin[1],
            b.origin[2],
            b.size[0],
            b.size[1],
            b.size[2],
        ]);
    }
    Ok(Some(out))
}

/// 编译 `minecraft:friction` 并校验值域 `[0.0, 0.99]`。
pub fn compile_friction(ctx: &StateCompileCtx<'_>) -> Result<Option<f32>, BlockJsonError> {
    let Some(f) = ctx.decode::<Friction>()? else {
        return Ok(None);
    };
    if !f.0.is_finite() || !(0.0..=0.99).contains(&f.0) {
        return Err(ctx.bad(
            Friction::NAME,
            format!("friction 必须在 0.0..=0.99 范围内，实际为 {}", f.0),
        ));
    }
    Ok(Some(f.0))
}

/// 编译 `sc:movement_modifier` 并校验数值范围。
pub fn compile_movement_modifier(
    ctx: &StateCompileCtx<'_>,
) -> Result<Option<MovementModifierCompiled>, BlockJsonError> {
    let Some(m) = ctx.decode::<MovementModifier>()? else {
        return Ok(None);
    };
    if !m.speed_multiplier.is_finite() || !(0.0..=2.0).contains(&m.speed_multiplier) {
        return Err(ctx.bad(
            MovementModifier::NAME,
            format!(
                "speed_multiplier 必须在 0.0..=2.0 范围内，实际为 {}",
                m.speed_multiplier
            ),
        ));
    }
    if !m.bounciness.is_finite() || !(0.0..=2.0).contains(&m.bounciness) {
        return Err(ctx.bad(
            MovementModifier::NAME,
            format!("bounciness 必须在 0.0..=2.0 范围内，实际为 {}", m.bounciness),
        ));
    }
    Ok(Some(MovementModifierCompiled {
        speed_multiplier: m.speed_multiplier,
        climbable: m.climbable,
        bounciness: m.bounciness,
        blocks_jump: m.blocks_jump,
    }))
}

/// 声明并生成全部稠密列（字段 / 预分配 / 逐行压入 / 长度断言 / 独立列编译）。
///
/// Declares and generates every dense column (fields, capacity, row push, length
/// assertions, independent-column compilation).
///
/// 四组列：
/// - `simple`：解码自身组件后做纯映射（宏负责 `match get -> None/Some` 与错误包装）；
/// - `presence`：只判键存在（`bool`）；
/// - `contextual`：需要 [`StateCompileCtx`] 的独立编译函数（读取自身组件 + 定位信息）；
/// - `derived`：跨组件/派生列，只托管字段与压入，编译逻辑在 `compile_state_columns` 手写。
///
/// Four groups: `simple` (decode + map), `presence` (key presence), `contextual`
/// (own compiler taking the context), and `derived` (cross-component columns whose
/// compilation stays hand-written; the macro only owns field/push plumbing).
macro_rules! define_block_columns {
    (
        simple {
            $($s_col:ident : $s_ty:ty = $s_comp:ident => $s_map:expr,)*
        }
        presence {
            $($p_col:ident : $p_ty:ty = $p_comp:ident,)*
        }
        contextual {
            $($c_col:ident : $c_ty:ty = $c_comp:ident => $c_fn:expr,)*
        }
        derived {
            $($d_col:ident : $d_ty:ty,)*
        }
    ) => {
        /// 只依赖自身组件的列（`simple` / `presence` / `contextual`）。
        ///
        /// Columns depending only on the state's own components.
        #[derive(Clone, Debug)]
        pub struct IndependentColumns {
            $(
                /// 简单映射列。
                ///
                /// Simple mapping column.
                pub $s_col: $s_ty,
            )*
            $(
                /// 存在性列。
                ///
                /// Presence column.
                pub $p_col: $p_ty,
            )*
            $(
                /// 上下文编译列。
                ///
                /// Contextually compiled column.
                pub $c_col: $c_ty,
            )*
        }

        /// 单个状态的全部稠密列，[`BlockJsonSnapshot::push_row`] 的入参。
        ///
        /// Every dense column of one state; the input of [`BlockJsonSnapshot::push_row`].
        ///
        /// 构造本结构体时漏填任意一列都会直接编译失败。
        ///
        /// Omitting any column here is a compile error.
        #[derive(Clone, Debug)]
        pub struct StateCompiledRow {
            /// 独立列（只依赖自身组件）。
            ///
            /// Independent columns (own components only).
            pub indep: IndependentColumns,
            $(
                /// 派生列。
                ///
                /// Derived column.
                pub $d_col: $d_ty,
            )*
        }

        /// 私有构建器通过全部检查后原子发布的不可变快照。
        ///
        /// Immutable snapshot atomically published after the private builder passes all checks.
        ///
        /// 调用方共享 `Arc` 只读引用，无需按 Region 深拷贝；热路径只读本快照及由它
        /// 派生的稠密表。元信息字段手写在宏内，全部列由参数生成。
        ///
        /// Callers share an `Arc` read-only reference without per-Region deep copies;
        /// hot paths only read this snapshot and the dense tables derived from it.
        #[derive(Clone, Debug, Default)]
        pub struct BlockJsonSnapshot {
            /// schema 版本。
            ///
            /// Schema version.
            pub schema_version: u32,
            /// 网络 id 模式（`hashed` / `palette`）。
            ///
            /// Network id mode (`hashed` / `palette`).
            pub network_id_mode: String,
            /// 内容指纹（任何文件变化都会改变它）。
            ///
            /// Content fingerprint (changes with any file byte).
            pub fingerprint: u64,
            /// 方块类型（按标识符排序）。
            ///
            /// Block types (sorted by identifier).
            pub types: Vec<SnapType>,
            /// 有效状态（下标即稠密 `BlockStateId`）。
            ///
            /// Valid states (index = dense `BlockStateId`).
            pub states: Vec<SnapState>,
            /// 状态哈希到稠密下标。
            ///
            /// State hash to dense index.
            pub by_hash: HashMap<u32, u32>,
            /// 协议 network id 到稠密下标。
            ///
            /// Protocol network id to dense index.
            pub by_network_id: HashMap<u32, u32>,
            /// 类型化键到稠密下标。
            ///
            /// Typed key to dense index.
            pub by_typed: HashMap<(Box<str>, Box<str>), u32>,
            /// 标识符到默认状态下标。
            ///
            /// Identifier to default-state index.
            pub defaults: HashMap<Box<str>, u32>,
            $(
                /// 简单映射稠密列。
                ///
                /// Simple mapping dense column.
                pub $s_col: Vec<$s_ty>,
            )*
            $(
                /// 存在性稠密列。
                ///
                /// Presence dense column.
                pub $p_col: Vec<$p_ty>,
            )*
            $(
                /// 上下文编译稠密列。
                ///
                /// Contextually compiled dense column.
                pub $c_col: Vec<$c_ty>,
            )*
            $(
                /// 派生稠密列。
                ///
                /// Derived dense column.
                pub $d_col: Vec<$d_ty>,
            )*
        }

        impl BlockJsonSnapshot {
            /// 预分配元信息容器与全部稠密列。
            ///
            /// Preallocates the metadata containers and every dense column.
            ///
            /// - `total_states`: 状态总数（全部列的长度）
            /// - `total_types`: 方块类型总数
            pub fn with_capacity(total_states: usize, total_types: usize) -> Self {
                Self {
                    schema_version: 0,
                    network_id_mode: String::new(),
                    fingerprint: 0,
                    types: Vec::with_capacity(total_types),
                    states: Vec::with_capacity(total_states),
                    by_hash: HashMap::with_capacity(total_states),
                    by_network_id: HashMap::with_capacity(total_states),
                    by_typed: HashMap::with_capacity(total_states),
                    defaults: HashMap::with_capacity(total_types),
                    $(
                        $s_col: Vec::with_capacity(total_states),
                    )*
                    $(
                        $p_col: Vec::with_capacity(total_states),
                    )*
                    $(
                        $c_col: Vec::with_capacity(total_states),
                    )*
                    $(
                        $d_col: Vec::with_capacity(total_states),
                    )*
                }
            }

            /// 原子压入一行：全部列同时前进一格，杜绝列间错位。
            ///
            /// Pushes one row atomically: every column advances together, so columns can
            /// never drift out of step.
            ///
            /// - `row`: 单状态的全部列
            pub fn push_row(&mut self, row: StateCompiledRow) {
                $(
                    self.$s_col.push(row.indep.$s_col);
                )*
                $(
                    self.$p_col.push(row.indep.$p_col);
                )*
                $(
                    self.$c_col.push(row.indep.$c_col);
                )*
                $(
                    self.$d_col.push(row.$d_col);
                )*
            }

            /// 断言每列都与 `states` 等长（仅 debug 构建）。
            ///
            /// Asserts every column has the same length as `states` (debug builds only).
            pub fn debug_assert_column_lengths(&self) {
                let expected = self.states.len();
                $(
                    debug_assert_eq!(
                        self.$s_col.len(),
                        expected,
                        concat!("column length mismatch: ", stringify!($s_col))
                    );
                )*
                $(
                    debug_assert_eq!(
                        self.$p_col.len(),
                        expected,
                        concat!("column length mismatch: ", stringify!($p_col))
                    );
                )*
                $(
                    debug_assert_eq!(
                        self.$c_col.len(),
                        expected,
                        concat!("column length mismatch: ", stringify!($c_col))
                    );
                )*
                $(
                    debug_assert_eq!(
                        self.$d_col.len(),
                        expected,
                        concat!("column length mismatch: ", stringify!($d_col))
                    );
                )*
            }
        }

        $(
            impl BlockColumnSpec for $s_comp {}
        )*
        $(
            impl BlockColumnSpec for $p_comp {}
        )*
        $(
            impl BlockColumnSpec for $c_comp {}
        )*

        /// 编译全部只依赖自身组件的列（`simple` / `presence` / `contextual`）。
        ///
        /// Compiles every column that depends only on the state's own components.
        ///
        /// - `ctx`: 单状态编译上下文
        pub fn compile_independent_columns(
            ctx: &StateCompileCtx<'_>,
        ) -> Result<IndependentColumns, BlockJsonError> {
            Ok(IndependentColumns {
                $(
                    $s_col: match ctx.decode::<$s_comp>()? {
                        None => None,
                        Some(component) => ($s_map)(component),
                    },
                )*
                $(
                    $p_col: ctx.has::<$p_comp>(),
                )*
                $(
                    $c_col: ($c_fn)(ctx)?,
                )*
            })
        }
    };
}

/// 为派生列消费的组件补上编译策略标记。
///
/// Marks components consumed by derived columns as having a declared strategy.
macro_rules! mark_handled {
    ($($comp:ty),* $(,)?) => {
        $(
            impl BlockColumnSpec for $comp {}
        )*
    };
}

define_block_columns! {
    simple {
        mining_seconds: Option<f32> = DestructibleByMining => |d: DestructibleByMining| Some(d.value),
        light_emission: Option<u8> = LightEmission => |l: LightEmission| Some(l.0),
        light_dampening: Option<u8> = LightDampening => |l: LightDampening| Some(l.0),
        loot: Option<Box<str>> = Loot => |l: Loot| Some(l.0),
        replaceable: Option<bool> = Replaceable => |r: Replaceable| Some(r.0),
        random_tick: Option<bool> = RandomTick => |r: RandomTick| Some(r.0),
        needs_support: Option<Box<str>> = NeedsSupport => |n: NeedsSupport| Some(Box::from(n.condition.as_str())),
        can_contain_liquid: Option<bool> = CanContainLiquid => |c: CanContainLiquid| Some(c.0),
        fluid_reactions: Option<FluidReactionCompiled> = FluidReaction => |r: FluidReaction| FluidReactionCompiled::from_component(&r),
        flammables: Option<FlammableCompiled> = Flammable => |f: Flammable| FlammableCompiled::from_component(&f),
        fires: Option<FireCompiled> = Fire => |f: Fire| Some(FireCompiled::from_component(&f)),
        fire_bases: Option<FireBaseCompiled> = FireBase => |f: FireBase| FireBaseCompiled::from_component(&f),
    }

    presence {
        unbreakable: bool = Unbreakable,
    }

    contextual {
        collision: Option<Vec<[f32; 6]>> = CollisionBoxes => compile_collision,
        friction: Option<f32> = Friction => compile_friction,
        movement_modifiers: Option<MovementModifierCompiled> = MovementModifier => compile_movement_modifier,
        chests: Option<ChestDecl> = Chest => |ctx: &StateCompileCtx<'_>| {
            crate::workstation::compile_chest(
                ctx.merged,
                ctx.pack_id,
                ctx.file,
                ctx.key,
                ctx.budgets,
            )
        },
        furnaces: Option<FurnaceDecl> = Furnace => |ctx: &StateCompileCtx<'_>| {
            crate::workstation::compile_furnace(
                ctx.merged,
                ctx.pack_id,
                ctx.file,
                ctx.key,
                ctx.budgets,
            )
        },
        crafting_tables: Option<CraftingTableDecl> = CraftingTable => |ctx: &StateCompileCtx<'_>| {
            crate::workstation::compile_crafting_table(ctx.merged, ctx.pack_id, ctx.file, ctx.key)
        },
        portals: Option<Arc<PortalCompiled>> = Portal => |ctx: &StateCompileCtx<'_>| {
            crate::block_json::portal::compile_portal(ctx.merged, ctx.pack_id, ctx.file, ctx.key)
        },
        stackables: Option<StackableCompiled> = Stackable => |ctx: &StateCompileCtx<'_>| {
            compile_stackable(ctx)
        },
        hazards: Option<Arc<HazardCompiled>> = Hazard => |ctx: &StateCompileCtx<'_>| {
            crate::block_json::hazard::compile_hazard(ctx.merged, ctx.pack_id, ctx.file, ctx.key)
        },
    }

    derived {
        liquid: Option<Box<str>>,
        fluids: Option<FluidCompiled>,
        block_ticks: Option<BlockTickCompiled>,
        reacts_to_neighbor: bool,
        mining: Option<MiningCompiled>,
        drops: Option<DropCompiled>,
        plants: Option<Arc<PlantCompiled>>,
        plant_double_roles: PlantDoubleRole,
        plugin_components: Vec<(Box<str>, serde_json::Value)>,
    }
}

// 派生列直接消费的组件（`liquid`/`fluids` 来自 `sc:liquid`，`block_ticks` 来自
// `sc:block_tick`，`mining` 来自 `sc:mining`，`plants` 来自 `sc:plant`）。
//
// Components consumed directly by derived columns.
mark_handled!(
    sc_packloader::block::component::Liquid,
    sc_packloader::block::component::BlockTick,
    sc_packloader::block::component::Mining,
    sc_packloader::block::component::Plant,
);

/// 编译期穷尽校验：`sc_packloader` 注册的每个方块组件都必须在上面声明编译策略。
///
/// Compile-time exhaustiveness: every registered block component must declare a strategy above.
///
/// 由 `components_export!` 生成的 X-Macro 提供组件清单，因此清单与注册表永不漂移；
/// 缺少 `BlockColumnSpec` 实现时这里是 `trait bound not satisfied` 编译错误。
///
/// The X-macro generated by `components_export!` supplies the list, so it can never
/// drift from the registry; a missing `BlockColumnSpec` impl fails to compile here.
macro_rules! assert_all_components_compiled {
    ($($name:ident = $alias:expr,)*) => {
        $(
            const _: () = {
                fn assert_spec<T: BlockColumnSpec>() {}
                let _ = assert_spec::<$name>;
            };
        )*
    };
}

sc_packloader::for_each_block_component!(assert_all_components_compiled);
