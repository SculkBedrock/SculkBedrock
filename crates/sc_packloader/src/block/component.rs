//! 方块静态组件：ECS Component 结构体（遵循 `item::component`）。
//!
//! Block static components: ECS Component structs (follows `item::component`).
//!
//! 组件名在有原版对应时使用原版 `minecraft:*` 名；服务端专有概念保留
//! `sc:` 命名空间：
//!
//! Component names use vanilla `minecraft:*` names where they exist; server-only
//! concepts keep the `sc:` namespace:
//!
//! | 本组件 | 原版对应 | 说明 |
//! |---|---|---|
//! | `CollisionBoxes` | `minecraft:collision_box` | 单 box `{origin, size}`（1/16 单位）或 box 数组；无碰撞 = `enabled: false` |
//! | `LightEmission` | `minecraft:light_emission` | 整数 0..15 |
//! | `LightDampening` | `minecraft:light_dampening` | 整数 0..15 |
//! | `DestructibleByMining` | `minecraft:destructible_by_mining` | `{"value": 秒}`；不可破坏见 `sc:unbreakable` |
//! | `Replaceable` | `sc:replaceable` | 服务端标志：可替换布尔 |
//! | `Liquid` | `sc:liquid` | 服务端标志：不可自定义液体方块的液体种类 |
//! | `RandomTick` | `sc:random_tick` | 服务端标志：随机刻候选过滤 |
//! | `NeedsSupport` | `sc:needs_support` | 服务端标志：支撑条件数据引用 |
//! | `CanContainLiquid` | `sc:can_contain_liquid` | 服务端标志：是否允许液体层 |
//! | `FluidReaction` | `sc:fluid_reaction` | 服务端标志：流体接触动作（`block`/`destroy`）、流体白名单、是否掉落 |
//! | `Unbreakable` | `sc:unbreakable` | 服务端标志：与 mining 互斥 |
//! | `Mining` | `sc:mining` | 挖掘速度/收获/效率调整（`formula_version=1` 精确公式） |
//! | `Portal` | `sc:portal` | 服务端传送门定义：通道、充能时长、音效、实体准入策略 |
//!
//! Loot-related components (`minecraft:loot` path reference with its parsed
//! table content carried on the bundle, see [`crate::loot_tables`]) live in
//! the separate [`crate::loot_tables`] domain; they are registered in
//! the [`crate::block::BlockComponents`] `components_export!` list like every
//! other component.
//!
//! 战利品相关组件（`minecraft:loot` 路径引用及其解析后的表内容随 bundle
//! 携带，见 [`crate::loot_tables`]）位于独立的 [`crate::loot_tables`] 域；
//! 它们与其他组件一样注册在 [`crate::block::BlockComponents`] 的
//! `components_export!` 列表中。
//!
//! Client-side entries (`display_name`, `geometry`, `material_instances`, ...)
//! are not registered: at parse time they are recognized and dropped per
//! [`IGNORED_COMPONENTS`], never entering snapshots.
//!
//! 客户端侧条目（`display_name`、`geometry`、`material_instances` 等）
//! 不注册：解析时按 [`IGNORED_COMPONENTS`] 识别并丢弃，绝不进入快照。
//!
//! Each component is a standalone struct deriving [`sc_ecs::component::Component`]
//! + `Deserialize`; there is no load-time range/shape validation — malformed
//! values surface where they are consumed (compile or gameplay), keeping the
//! load path a direct load. Registered keys and typed reads come from the
//! `components_export!` enum ([`crate::block::BlockComponents`]).
//!
//! 每个组件都是独立结构体，derive [`sc_ecs::component::Component`] +
//! `Deserialize`；加载期不做范围/形状校验——非法值在消费处
//! （编译或游玩）暴露，保持加载路径为直接加载。注册键与类型化读取
//! 来自 `components_export!` 枚举（[`crate::block::BlockComponents`]）。

use sc_ecs::component::Component;
use serde::Deserialize;
use serde_json::Value;



/// 碰撞箱（origin + size，1/16 单位；`enabled: false` = 无碰撞）。
///
/// Collision box (16ths origin + size; `enabled: false` = no collision).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct CollisionBox {
    /// 是否启用碰撞。
    ///
    /// Whether collision is enabled.
    #[serde(default = "default_collision_enabled")]
    pub enabled: bool,
    /// 碰撞箱原点（1/16 单位）。
    ///
    /// Box origin (in 16ths).
    pub origin: [f32; 3],
    /// 碰撞箱尺寸（1/16 单位）。
    ///
    /// Box size (in 16ths).
    pub size: [f32; 3],
}

/// 碰撞启用缺省值。
///
/// Default value for collision enabled.
fn default_collision_enabled() -> bool {
    true
}

/// 两种原版 `minecraft:collision_box` 写法：单 box 对象或 box 数组。
///
/// The two vanilla `minecraft:collision_box` spellings: single box object, or box array.
///
/// 组件身份（`Component` + 注册条目）即本枚举；
/// [`collision_boxes_of`] 把两种写法展开为 box 列表。
///
/// Component identity (`Component` + registry entry) is this enum;
/// [`collision_boxes_of`] unwraps both spellings into a box list.
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(untagged)]
pub enum CollisionBoxes {
    One(CollisionBox),
    Many(Vec<CollisionBox>),
}

/// 两种原版写法 → box 列表（每盒保留 `enabled`）。
///
/// Both vanilla spellings to box list (`enabled` kept per box).
///
/// - `value`: 原始 JSON 值
///
/// # Errors
/// 形状非法时返回描述错误串。
pub fn collision_boxes_of(value: &Value) -> Result<Vec<CollisionBox>, String> {
    serde_json::from_value::<CollisionBoxes>(value.clone())
        .map(|b| match b {
            CollisionBoxes::One(b) => vec![b],
            CollisionBoxes::Many(v) => v,
        })
        .map_err(|e| format!("collision_box 形状非法：{e}"))
}

/// 发光等级（0..15）。
///
/// Light emission (0..15).
#[derive(Clone, Component, Deserialize, Debug)]
pub struct LightEmission(pub u8);

/// 遮光等级（0..15）。
///
/// Light dampening (0..15).
#[derive(Clone, Component, Deserialize, Debug)]
pub struct LightDampening(pub u8);

/// 可挖掘秒数（用于破坏进度；不可破坏见 `sc:unbreakable`）。
///
/// Mineable seconds (for break progress; indestructible see `sc:unbreakable`).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct DestructibleByMining {
    /// 破坏耗时秒数。
    ///
    /// Seconds to break.
    pub value: f32,
}

/// 可替换标志（服务端专有概念）。
///
/// Replaceable boolean (server-only concept).
#[derive(Clone, Component, Deserialize, Debug)]
pub struct Replaceable(pub bool);

/// 液体种类（原版液体方块不可自定义）。
///
/// Liquid kind (vanilla liquid blocks are not customizable).
/// 下界维度的流体参数覆盖（如熔岩在下界流速更快、蔓延更远）。
///
/// Nether-dimension overrides for a liquid (e.g. faster, further lava flow).
#[derive(Clone, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LiquidNetherOverride {
    /// 下界流体更新间隔（tick，至少 1）。
    #[serde(default)]
    pub tick_rate: Option<u32>,
    /// 下界每扩散一格递增的 depth。
    #[serde(default)]
    pub decay_per_block: Option<u8>,
}

fn default_liquid_tick_rate() -> u32 {
    5
}

fn default_liquid_decay() -> u8 {
    1
}

/// 液体方块及其流变物理、混合与含水能力定义（`sc:liquid`）。
///
/// Liquid block definition carrying flow physics, mixing reactions and
/// waterlogging capability (`sc:liquid`).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Liquid {
    /// 流体家族标识（如 `"water"`、`"lava"`）。
    ///
    /// Liquid kind identifier.
    pub kind: String,
    /// 默认维度更新周期（tick）：水=5，主世界熔岩=30。
    #[serde(default = "default_liquid_tick_rate")]
    pub tick_rate: u32,
    /// 每水平扩散 1 格增加的 `liquid_depth`：水=1，主世界熔岩=2。
    #[serde(default = "default_liquid_decay")]
    pub decay_per_block: u8,
    /// 相邻至少 N 个同族水源（且底面稳固）时转化为新水源（水=2，熔岩=0）。
    #[serde(default)]
    pub source_neighbors: u8,
    /// 是否允许放入 `sc:can_contain_liquid` 方块的 Layer 1（水=true，熔岩=false）。
    #[serde(default)]
    pub can_waterlog: bool,
    /// 静止/源方块标识符（可选，如 `minecraft:water`）。
    #[serde(default)]
    pub still_block: Option<String>,
    /// 流动/扩散变体方块标识符（可选，如 `minecraft:flowing_water`）。
    #[serde(default)]
    pub flowing_block: Option<String>,
    /// 本流体处于**源头**（`depth == 0`）并与邻接其他流体接触时自身变成的方块标识（如 `water` -> `minecraft:obsidian`）。
    #[serde(default)]
    pub source_merges_with: std::collections::BTreeMap<String, String>,
    /// 本流体处于**流动**（`depth > 0`）并与邻接其他流体接触时自身变成的方块标识（如 `water` -> `minecraft:cobblestone`）。
    #[serde(default)]
    pub merges_with: std::collections::BTreeMap<String, String>,
    /// 本流体向下流入（`-Y`）其他流体时将下方目标方块替换成的方块标识（如 `water` -> `minecraft:stone`）。
    #[serde(default)]
    pub falling_merges_with: std::collections::BTreeMap<String, String>,
    /// 下界维度流速/衰减覆盖（可选）。
    #[serde(default)]
    pub nether: Option<LiquidNetherOverride>,
}

/// 非流体方块的固定延迟调度组件（`sc:block_tick`）。
///
/// Scheduled fixed-delay tick component for non-liquid blocks (`sc:block_tick`).
#[derive(Clone, Component, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BlockTick {
    /// 触发邻接或自身变化后的延迟 tick 数（至少 1）。
    pub delay: u32,
    /// 调度优先级（数值越小越先出队）。
    #[serde(default)]
    pub priority: i8,
}

/// 是否参与随机刻候选过滤（服务端专有概念）。
///
/// Whether it participates in random-tick candidate filtering (server-only concept).
#[derive(Clone, Component, Deserialize, Debug)]
pub struct RandomTick(pub bool);

/// 支撑条件的数据引用（服务端专有概念）。
///
/// Data reference for support conditions (server-only concept).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct NeedsSupport {
    /// 支撑条件表达式。
    ///
    /// Support condition expression.
    pub condition: String,
}

/// 是否允许液体层（服务端专有概念）。
///
/// Whether a liquid layer is allowed (server-only concept).
#[derive(Clone, Component, Deserialize, Debug)]
pub struct CanContainLiquid(pub bool);

/// 流体接触时的反应动作（`sc:fluid_reaction.action`）。
///
/// What happens when a fluid reaches this block (`sc:fluid_reaction.action`).
#[derive(Clone, Copy, Deserialize, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FluidReactionAction {
    /// 阻挡流体（默认；与未声明该组件等价）。
    ///
    /// Block the fluid (default; equivalent to not declaring the component).
    #[default]
    Block,
    /// 被流体冲毁，由流体占据该格。
    ///
    /// Destroyed by the fluid, which then occupies the cell.
    Destroy,
}

/// 缺省掉落策略：与"方块被破坏"一致，掉落表照常结算。
///
/// Default drop policy: same as a broken block, the loot table is settled.
fn default_fluid_reaction_drop_loot() -> bool {
    true
}

/// 流体反应声明（`sc:fluid_reaction`）。
///
/// Fluid reaction declaration (`sc:fluid_reaction`).
///
/// 表达"**不可被普通方块覆盖，但可被流体冲毁**"这一类通用能力
/// （下界传送门、火把、红石粉、按钮、铁轨等）。它与 `sc:replaceable` 正交：
/// 后者允许玩家直接覆盖放置，本组件只影响流体接触。
///
/// Models the generic "not directly replaceable by a placed block, but destroyed by
/// fluid" capability (Nether portal, torches, redstone dust, buttons, rails, ...).
/// It is orthogonal to `sc:replaceable`: that one governs player placement, this one
/// only governs fluid contact.
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct FluidReaction {
    /// 反应动作（默认 `block`）。
    ///
    /// Reaction action (defaults to `block`).
    #[serde(default)]
    pub action: FluidReactionAction,
    /// 允许触发该反应的流体 `kind` 白名单（与 `sc:liquid.kind` 对齐）；
    /// 省略或为空表示匹配全部流体。
    ///
    /// Fluid `kind` whitelist (matching `sc:liquid.kind`); omitted or empty matches
    /// every fluid.
    #[serde(default)]
    pub fluids: Vec<String>,
    /// 冲毁后是否按掉落表结算掉落（下界传送门为 `false`）。
    ///
    /// Whether the destroy settles the loot table (Nether portal uses `false`).
    #[serde(default = "default_fluid_reaction_drop_loot")]
    pub drop_loot: bool,
}

/// 不可破坏（无原版自定义方块对应；与 mining 互斥，
/// 由 `sc_block` 在合并状态上检查）。
///
/// Unbreakable (no vanilla custom-block equivalent; mutually exclusive with mining,
/// checked by `sc_block` on the merged state).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Unbreakable {}

/// 工作台/熔炉槽位角色（服务端容器寻址）。`Extra` 预留给
/// 4 槽以上的处理（营火）；目前无声明使用它。
///
/// Workstation/furnace slot role (server container addressing). `Extra` is
/// reserved for 4+-slot processes (campfire); no shipped decl uses it yet.
#[derive(Clone, Deserialize, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum WorkstationSlotRole {
    Input,
    Fuel,
    Result,
    Extra,
}

/// 一个工作台槽位：游玩角色 + Bedrock 容器枚举字节
/// （客户端在 Take/Place 中使用的取值，如熔炉 25/24/26）。
///
/// One workstation slot: gameplay role plus Bedrock container enum byte
/// (the values the client uses in Take/Place, e.g. furnace 25/24/26).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct WorkstationSlot {
    /// 槽位角色。
    ///
    /// Slot role.
    pub role: WorkstationSlotRole,
    /// 容器枚举字节。
    ///
    /// Container enum byte.
    pub container: u8,
}

/// 箱子容器组件（`sc:chest`）。
///
/// Chest container component (`sc:chest`).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Chest {
    /// 槽位数。
    ///
    /// Slot count.
    #[serde(default = "default_chest_slots")]
    pub slots: u16,
    /// 容器类型枚举值。
    ///
    /// Container type enum value.
    #[serde(default = "default_chest_container_type")]
    pub container_type: i8,
    /// 是否可配对（大箱）。
    ///
    /// Whether pairable (double chest).
    #[serde(default = "default_true")]
    pub pairable: bool,
    /// 是否检查遮挡。
    ///
    /// Whether obstruction is checked.
    #[serde(default = "default_true")]
    pub check_obstruction: bool,
    /// 打开音效。
    ///
    /// Open sound.
    #[serde(default = "default_chest_open_sound")]
    pub open_sound: String,
    /// 关闭音效。
    ///
    /// Close sound.
    #[serde(default = "default_chest_close_sound")]
    pub close_sound: String,
}

/// 箱子槽位数缺省值。
///
/// Default chest slot count.
fn default_chest_slots() -> u16 {
    27
}

/// 箱子容器类型缺省值。
///
/// Default chest container type.
fn default_chest_container_type() -> i8 {
    0
}

/// 布尔真缺省值。
///
/// Default boolean true.
fn default_true() -> bool {
    true
}

/// 箱子打开音效缺省值。
///
/// Default chest open sound.
fn default_chest_open_sound() -> String {
    "random.chestopen".to_string()
}

/// 箱子关闭音效缺省值。
///
/// Default chest close sound.
fn default_chest_close_sound() -> String {
    "random.chestclosed".to_string()
}

/// 熔炉处理组件（`sc:furnace`）。
///
/// Furnace processing component (`sc:furnace`).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Furnace {
    /// 熔炉种类（furnace/blast_furnace/smoker）。
    ///
    /// Furnace kind (furnace/blast_furnace/smoker).
    #[serde(default = "default_furnace_kind")]
    pub kind: String,
    /// 烹饪耗时（刻）。
    ///
    /// Cook time (ticks).
    #[serde(default = "default_furnace_cook_ticks")]
    pub cook_ticks: u16,
    /// 是否为燃料处理方块。
    ///
    /// Whether this is a fuel-processing block.
    #[serde(default = "default_true")]
    pub fuel: bool,
    /// 是否点燃状态。
    ///
    /// Whether lit.
    #[serde(default)]
    pub lit: bool,
    /// 点燃变体标识。
    ///
    /// Lit variant identifier.
    #[serde(default)]
    pub lit_variant: Option<String>,
    /// 容器类型枚举值。
    ///
    /// Container type enum value.
    #[serde(default = "default_furnace_container_type")]
    pub container_type: i8,
    /// 槽位列表。
    ///
    /// Slot list.
    #[serde(default = "default_furnace_slots")]
    pub slots: Vec<WorkstationSlot>,
}

/// 熔炉种类缺省值。
///
/// Default furnace kind.
fn default_furnace_kind() -> String {
    "furnace".to_string()
}

/// 熔炉烹饪耗时缺省值。
///
/// Default furnace cook ticks.
fn default_furnace_cook_ticks() -> u16 {
    200
}

/// 熔炉容器类型缺省值。
///
/// Default furnace container type.
fn default_furnace_container_type() -> i8 {
    2
}

/// 熔炉缺省槽位表（输入 25 / 燃料 24 / 产出 26）。
///
/// Default furnace slot table (input 25 / fuel 24 / result 26).
fn default_furnace_slots() -> Vec<WorkstationSlot> {
    vec![
        WorkstationSlot {
            role: WorkstationSlotRole::Input,
            container: 25,
        },
        WorkstationSlot {
            role: WorkstationSlotRole::Fuel,
            container: 24,
        },
        WorkstationSlot {
            role: WorkstationSlotRole::Result,
            container: 26,
        },
    ]
}

/// 工作台组件（`sc:crafting_table`）。
///
/// Crafting table component (`sc:crafting_table`).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct CraftingTable {
    /// 网格边长（2/3）。
    ///
    /// Grid side length (2/3).
    #[serde(default = "default_crafting_table_grid")]
    pub grid: u8,
    /// 工作站标识。
    ///
    /// Station identifier.
    #[serde(default = "default_crafting_table_station")]
    pub station: String,
    /// 容器类型枚举值。
    ///
    /// Container type enum value.
    #[serde(default = "default_crafting_table_container_type")]
    pub container_type: i8,
}

/// 工作台网格边长缺省值。
///
/// Default crafting table grid side.
fn default_crafting_table_grid() -> u8 {
    3
}

/// 工作站标识缺省值。
///
/// Default station identifier.
fn default_crafting_table_station() -> String {
    "crafting_table".to_string()
}

/// 工作台容器类型缺省值。
///
/// Default crafting table container type.
fn default_crafting_table_container_type() -> i8 {
    1
}

// ---------------------------------------------------------------------------
// sc:mining (mining speed / harvest / efficiency; formula_version=1 exact formula)
// ---------------------------------------------------------------------------

/// Allowed mining enchants (allowlist for `sc:mining.enchantments` keys).
pub const ALLOWED_MINING_ENCHANTS: &[&str] = &["minecraft:efficiency"];
/// Efficiency `max_level` range.
pub const EFFICIENCY_MAX_LEVEL_MIN: u32 = 1;
pub const EFFICIENCY_MAX_LEVEL_MAX: u32 = 255;
/// Default harvest penalty multiplier (unharvested-branch `hardness*5` factor).
pub const DEFAULT_HARVEST_PENALTY: f64 = 5.0;
/// Harvested-branch time factor (`hardness*1.5`; pairs with the penalty term).
pub const HARVESTED_BRANCH_FACTOR: f64 = 1.5;

/// sc:mining.default 或 tools 数组中的一条完整挖掘规则。
///
/// 规则描述是否可挖掘、是否需要采集工具以及速度倍率。
///
/// A complete mining rule for sc:mining.default or an entry of tools, describing whether mining is allowed, whether harvesting is required, and the speed multiplier.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MiningRule {
    pub can_mine: bool,
    pub harvest: bool,
    pub speed_multiplier: f64,
}

/// sc:mining.tools 数组的一项：适用物品列表与对应挖掘规则。
///
/// One entry of sc:mining.tools: the applicable item list and its mining rule.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MiningToolEntry {
    pub items: Vec<String>,
    pub can_mine: bool,
    pub harvest: bool,
    pub speed_multiplier: f64,
}

/// sc:mining.enchantments 中效率附魔的等级上限配置。
///
/// Efficiency enchantment level cap configuration within sc:mining.enchantments.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EfficiencyRule {
    pub max_level: u32,
}

/// sc:mining 组件的挖掘参数：默认规则、工具条目与效率配置。
///
/// Mining parameters of the sc:mining component: default rule, tool entries, and efficiency configuration.
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Mining {
    pub formula_version: u32,
    #[serde(default)]
    pub base_time_seconds: Option<f64>,
    /// Harvest penalty multiplier (rule time factor `base*penalty` for `harvest=false`; defaults to `5.0`).
    #[serde(default)]
    pub harvest_penalty_multiplier: Option<f64>,
    pub default: MiningRule,
    #[serde(default)]
    pub tools: Vec<MiningToolEntry>,
    #[serde(default)]
    pub enchantments: std::collections::BTreeMap<String, EfficiencyRule>,
}

/// 传送门目标维度解析方式（`sc:portal.destination`）。
///
/// Portal target dimension resolution mode (`sc:portal.destination`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PortalDestinationMode {
    /// 按源维度 `sc:dimension.portal` 中的通道映射解析目标维度。
    DimensionLink { channel: String },
    /// 直接指定目标维度与可选世界组名称。
    FixedDimension {
        dimension: String,
        #[serde(default)]
        world_group: Option<String>,
    },
}

/// 到达目标维度后的落点与结构策略（`sc:portal.arrival`）。
///
/// Destination placement strategy upon entering a portal (`sc:portal.arrival`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PortalArrivalStrategy {
    /// 按坐标缩放搜索同通道传送门；未命中则在安全位置新建传送门（地狱门）。
    #[default]
    LinkOrBuildPortal,
    /// 若目标维度配置出生平台则构建平台（如末地黑曜石平台），否则走玩家重生锚/安全出生点（末地门）。
    PlatformOrRespawn,
    /// 始终落地于目标维度安全出生点。
    DimensionSpawn,
    /// 始终落地于指定方块坐标（例如大厅/副本传点）。
    FixedPosition { x: i32, y: i32, z: i32 },
}

/// `LinkOrBuildPortal` 模式的建门/搜索参数。
///
/// Link search and portal-frame build parameters for `LinkOrBuildPortal`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortalLinkBuildSpec {
    /// 门框方块标识符（默认 `"minecraft:obsidian"`）。
    #[serde(default = "default_portal_frame_block")]
    pub frame_block: String,
    /// 进入高缩放压缩维度（如 8.0 下界）的水平搜索半径（默认 16）。
    #[serde(default = "default_portal_compressed_radius")]
    pub compressed_search_radius: i32,
    /// 返回低缩放展开维度（如 1.0 主世界）的水平搜索半径（默认 128）。
    #[serde(default = "default_portal_expanded_radius")]
    pub expanded_search_radius: i32,
    /// 门片轴向状态属性名（例如 `"portal_axis"`）。
    #[serde(default)]
    pub axis_property: Option<String>,
}

/// 传送门准入与非玩家实体行为策略（`sc:portal.entities`）。
///
/// Per-entity admission and cooldown policy for `sc:portal`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortalEntityPolicy {
    /// 是否允许玩家进入（默认 `true`）。
    #[serde(default = "default_true")]
    pub players: bool,
    /// 是否允许生物进入（`MinecraftMob`，默认 `false`）。
    #[serde(default)]
    pub mobs: bool,
    /// 是否允许非生物版本的无生命 ECS 实体进入（矿车、船、盔甲架等，默认 `false`）。
    #[serde(default)]
    pub inanimate: bool,
    /// 是否允许地面物品掉落物 `ItemDrop` 进入（默认 `false`）。
    #[serde(default)]
    pub items: bool,
    /// 非空时仅允许白名单内的版本包实体标识符进入（不影响玩家与掉落物总开关）。
    #[serde(default)]
    pub allow_entities: Vec<String>,
    /// 禁止通行的实体标识符黑名单（如 Boss：`minecraft:ender_dragon` / `minecraft:wither`）。
    #[serde(default)]
    pub deny_entities: Vec<String>,
    /// 非玩家实体 / 掉落物是否允许在目标维度触发新建门结构或平台（默认 `false`）。
    #[serde(default)]
    pub non_player_can_create_structure: bool,
    /// 非玩家实体 / 掉落物充能时长 tick（默认 `1`）。
    #[serde(default = "default_portal_one_tick")]
    pub charge_ticks_non_player: u16,
    /// 非玩家实体 / 掉落物到达目标世界后的防回传冷却 tick（默认 `300`）。
    #[serde(default = "default_portal_non_player_cooldown")]
    pub non_player_cooldown_ticks: u16,
}

impl Default for PortalEntityPolicy {
    fn default() -> Self {
        Self {
            players: true,
            mobs: false,
            inanimate: false,
            items: false,
            allow_entities: Vec::new(),
            deny_entities: Vec::new(),
            non_player_can_create_structure: false,
            charge_ticks_non_player: default_portal_one_tick(),
            non_player_cooldown_ticks: default_portal_non_player_cooldown(),
        }
    }
}

/// 服务端传送门方块组件（`sc:portal`）。
///
/// Server-side portal block component (`sc:portal`).
#[derive(Clone, Component, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Portal {
    /// 传送门种类/通道名称（如 `"nether"`、`"end"`）。
    pub kind: String,
    /// 目标维度解析规则。
    pub destination: PortalDestinationMode,
    /// 到达目标维度后的落点策略（默认 `link_or_build_portal`）。
    #[serde(default)]
    pub arrival: PortalArrivalStrategy,
    /// 生存/冒险模式玩家站立充能 tick（默认 `80`）。
    #[serde(default = "default_portal_survival_charge")]
    pub charge_ticks_survival: u16,
    /// 创造模式玩家站立充能 tick（默认 `1`）。
    #[serde(default = "default_portal_one_tick")]
    pub charge_ticks_creative: u16,
    /// 玩家落地后需连续离开门体的 tick 数（默认 `5`）。
    #[serde(default = "default_portal_exit_clearance")]
    pub exit_clearance_ticks: u16,
    /// 玩家完成传送后的最小冷却 tick（默认 `10`）。
    #[serde(default = "default_portal_cooldown")]
    pub cooldown_ticks: u16,
    /// 同时接触多类传送门时的优先级（越大越优先，默认 `0`）。
    #[serde(default)]
    pub priority: u8,
    /// 充能期间播放的音效键（可选）。
    #[serde(default)]
    pub trigger_sound: Option<String>,
    /// 充能音效触发间隔 tick（默认 `20`）。
    #[serde(default = "default_portal_sound_interval")]
    pub trigger_sound_interval: u16,
    /// 完成传送时播放的音效键（可选）。
    #[serde(default)]
    pub travel_sound: Option<String>,
    /// `LinkOrBuildPortal` 模式门框与搜索半径规格（可选）。
    #[serde(default)]
    pub link_spec: Option<PortalLinkBuildSpec>,
    /// 实体准入与非玩家控制策略（缺省仅允许玩家）。
    #[serde(default)]
    pub entities: PortalEntityPolicy,
}

fn default_portal_frame_block() -> String {
    "minecraft:obsidian".to_string()
}

fn default_portal_compressed_radius() -> i32 {
    16
}

fn default_portal_expanded_radius() -> i32 {
    128
}

fn default_portal_survival_charge() -> u16 {
    80
}

fn default_portal_one_tick() -> u16 {
    1
}

fn default_portal_exit_clearance() -> u16 {
    5
}

fn default_portal_cooldown() -> u16 {
    10
}

fn default_portal_sound_interval() -> u16 {
    20
}

fn default_portal_non_player_cooldown() -> u16 {
    300
}

/// 植物延伸/生长方向（`sc:plant.growth_direction`）。
///
/// Plant growth / extension direction (`sc:plant.growth_direction`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlantGrowthDirection {
    /// 向上延伸（锚点在下方 `y - 1`；海草、海带、甘蔗、垂滴叶、缠怨藤）。
    #[default]
    Up,
    /// 向下垂挂（锚点在上方 `y + 1`；垂泪藤、洞穴藤蔓）。
    Down,
}

/// 植物对液体环境的模式要求（`sc:plant.medium.mode`）。
///
/// Liquid medium policy for a plant (`sc:plant.medium.mode`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlantMediumMode {
    /// 必须处于目标液体中（海草、海带）。
    #[default]
    Required,
    /// 水陆两栖：在目标液体中自动含水，也可在空气中放置（小/大垂滴叶）。
    Optional,
    /// 禁止放置于液体中（甘蔗、普通陆生植物）。
    Forbidden,
}

/// 液体深度匹配模式（`sc:plant.medium.water_mode`）。
///
/// Liquid depth matching mode (`sc:plant.medium.water_mode`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlantWaterMode {
    /// 仅接受静水源（`liquid_depth == 0`）。
    Source,
    /// 接受静水源或竖直下落水（`liquid_depth == 0 || (liquid_depth & 0x8) != 0`）。
    #[default]
    SourceOrFalling,
}

/// 植物的液体/淹没环境配置（`sc:plant.medium`）。
///
/// Plant liquid / submerged medium specification (`sc:plant.medium`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlantMedium {
    #[serde(default)]
    pub mode: PlantMediumMode,
    #[serde(default = "default_plant_liquid_kind")]
    pub liquid_kind: String,
    #[serde(default)]
    pub water_mode: PlantWaterMode,
    #[serde(default)]
    pub promote_falling_to_source: bool,
    #[serde(default)]
    pub allow_layer1_blocks: Vec<String>,
}

fn default_plant_liquid_kind() -> String {
    "water".to_string()
}

/// 锚点水平邻接液体要求（如甘蔗底座四邻需邻水/霜冰）。
///
/// Requirement that at least one horizontal neighbor of the anchor carries a given liquid
/// (e.g. sugar cane next to water or frosted ice).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlantAdjacentLiquid {
    #[serde(default = "default_plant_liquid_kind")]
    pub liquid_kind: String,
    #[serde(default)]
    pub allow_blocks: Vec<String>,
}

/// 单条植物支撑规则（`sc:plant.support_rules[i]`，多条规则之间为逻辑或）。
///
/// One plant support rule (`sc:plant.support_rules[i]`; multiple rules are OR-combined).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlantSupportRule {
    /// 仅在指定液体环境（`Some(true)` = 含水、`Some(false)` = 陆地、`None` = 不限）下生效。
    #[serde(default)]
    pub when_in_liquid: Option<bool>,
    /// 锚点格为同类方块时是否满足本规则（命中时豁免 `require_solid` 与 `allow_blocks`）。
    #[serde(default)]
    pub allow_self: bool,
    /// 锚点格是否必须为实心方块（`flags::SOLID`）。
    #[serde(default)]
    pub require_solid: bool,
    /// 非空时锚点格标识符必须命中白名单。
    #[serde(default)]
    pub allow_blocks: Vec<String>,
    /// 锚点格标识符黑名单。
    #[serde(default)]
    pub deny_blocks: Vec<String>,
    /// 可选：要求锚点格 4 个水平邻格至少存在一格满足该液体条件（含 Layer 1 含水）。
    #[serde(default)]
    pub require_anchor_adjacent_liquid: Option<PlantAdjacentLiquid>,
    /// 可选：要求植物自身 4 个水平邻格均不可为实心方块（如仙人掌）。
    #[serde(default)]
    pub forbid_self_adjacent_solid: bool,
}

/// 方块状态属性字面量（支持 `bool` / `i32` / `String`）。
///
/// Typed block-state property literal (`bool` / `i32` / `String`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum PlantPropLiteral {
    Bool(bool),
    Int(i32),
    String(String),
}

impl PlantPropLiteral {
    /// 转为统一的 [`crate::block::parse::PropValue`]。
    pub fn to_prop_value(&self) -> crate::block::parse::PropValue {
        match self {
            Self::Bool(b) => crate::block::parse::PropValue::Byte(if *b { 1 } else { 0 }),
            Self::Int(i) => crate::block::parse::PropValue::Int(*i),
            Self::String(s) => crate::block::parse::PropValue::String(s.clone()),
        }
    }
}

/// 双格成对植物规则（`sc:plant.double_part`）。
///
/// Two-block paired plant rule (`sc:plant.double_part`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlantDoublePart {
    pub property: String,
    pub lower: PlantPropLiteral,
    pub upper: PlantPropLiteral,
    /// `true` 时手动放置自动写入 `lower` 与 `upper` 两格（小垂滴叶/高草）；
    /// `false` 时仅在更新期校验已成对态（高海草）。
    #[serde(default)]
    pub place_both: bool,
    /// 同步放置两格时，从下半格复制到上半格的状态属性列表（如朝向）。
    #[serde(default)]
    pub copy_properties: Vec<String>,
}

/// 柱状植物状态联动动作（`sc:plant.column_state`）。
///
/// State transition action for columnar plants (`sc:plant.column_state`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PlantStateAction {
    #[default]
    Keep,
    RandomBelowMax,
    Max,
    Value(PlantPropLiteral),
}

impl<'de> serde::Deserialize<'de> for PlantStateAction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ValueObj {
            value: PlantPropLiteral,
        }

        let raw = serde_json::Value::deserialize(deserializer)?;
        match raw {
            serde_json::Value::String(s) => match s.as_str() {
                "keep" => Ok(Self::Keep),
                "random_below_max" => Ok(Self::RandomBelowMax),
                "max" => Ok(Self::Max),
                other => Err(serde::de::Error::custom(format!(
                    "未知的 PlantStateAction 动作 {other:?}（允许 \"keep\" / \"random_below_max\" / \"max\" 或 {{\"value\": ...}}）"
                ))),
            },
            serde_json::Value::Object(_) => {
                let obj: ValueObj =
                    serde_json::from_value(raw).map_err(serde::de::Error::custom)?;
                Ok(Self::Value(obj.value))
            }
            _ => Err(serde::de::Error::custom(
                "PlantStateAction 必须是字符串动作名或 {\"value\": ...} 对象",
            )),
        }
    }
}

/// 柱状植物茎/顶状态联动规则（`sc:plant.column_state`）。
///
/// Columnar plant tip/stem state linkage (`sc:plant.column_state`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlantColumnState {
    pub property: String,
    #[serde(default)]
    pub tip_on_place: PlantStateAction,
    #[serde(default)]
    pub stem_on_stack: PlantStateAction,
    #[serde(default)]
    pub tip_on_break_neighbor: PlantStateAction,
    /// 向上/向下堆叠在同类方块上时，从锚点继承的状态属性列表（如大垂滴叶朝向）。
    #[serde(default)]
    pub inherit_properties: Vec<String>,
}

/// 危害/环境效果触发方式（`sc:hazard.trigger`）。
///
/// Trigger geometry for block hazards (`sc:hazard.trigger`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HazardTrigger {
    /// 实体碰撞盒与方块内部区域（向内收缩 `aabb_inset`）相交（岩浆、火、水、细雪）。
    #[default]
    Inside,
    /// 实体站立在方块顶面（岩浆块）。
    StandOn,
    /// 实体碰撞盒外扩 `aabb_inset` 后与方块相交（仙人掌）。
    Touch,
}

/// 危害伤害来源分类（`sc:hazard.damage.cause`）。
///
/// Damage cause classification for block hazards (`sc:hazard.damage.cause`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HazardDamageCause {
    #[default]
    Contact,
    Lava,
    Fire,
    Magma,
}

/// 接触危害的直接伤害配置（`sc:hazard.damage`）。
///
/// Direct contact damage specification (`sc:hazard.damage`).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HazardDamage {
    pub amount: f32,
    #[serde(default)]
    pub cause: HazardDamageCause,
    #[serde(default = "default_hazard_interval_ticks")]
    pub interval_ticks: u16,
    #[serde(default)]
    pub bypass_if_sneaking: bool,
}

fn default_hazard_interval_ticks() -> u16 {
    10
}

/// 接触危害的点燃配置（`sc:hazard.ignite`）。
///
/// Ignition configuration (`sc:hazard.ignite`).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HazardIgnite {
    pub ticks: u32,
    #[serde(default = "default_burn_damage")]
    pub burn_damage: f32,
    #[serde(default = "default_burn_interval_ticks")]
    pub burn_interval_ticks: u16,
}

fn default_burn_damage() -> f32 {
    1.0
}

fn default_burn_interval_ticks() -> u16 {
    20
}

/// 接触危害的冰冻配置（`sc:hazard.freeze`）。
///
/// Freezing accumulation & damage specification (`sc:hazard.freeze`).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HazardFreeze {
    #[serde(default = "default_freeze_max_ticks")]
    pub max_ticks: u16,
    #[serde(default = "default_freeze_accumulate")]
    pub accumulate_per_tick: u16,
    #[serde(default = "default_freeze_thaw")]
    pub thaw_per_tick: u16,
    #[serde(default = "default_burn_damage")]
    pub damage: f32,
    #[serde(default = "default_freeze_damage_interval")]
    pub damage_interval_ticks: u16,
}

fn default_freeze_max_ticks() -> u16 {
    140
}

fn default_freeze_accumulate() -> u16 {
    1
}

fn default_freeze_thaw() -> u16 {
    2
}

fn default_freeze_damage_interval() -> u16 {
    40
}

fn default_hazard_inset() -> f32 {
    0.001
}

/// 数据驱动的方块危害/灭火/冰冻组件（`sc:hazard`）。
///
/// Data-driven block hazard, extinguish and freeze component (`sc:hazard`).
#[derive(Clone, Component, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Hazard {
    #[serde(default)]
    pub trigger: HazardTrigger,
    #[serde(default = "default_hazard_inset")]
    pub aabb_inset: f32,
    #[serde(default)]
    pub damage: Option<HazardDamage>,
    #[serde(default)]
    pub ignite: Option<HazardIgnite>,
    #[serde(default)]
    pub freeze: Option<HazardFreeze>,
    #[serde(default)]
    pub extinguish_fire: bool,
    #[serde(default)]
    pub extinguish_destroys_block: bool,
    #[serde(default)]
    pub destroy_items: bool,
}

/// 数据驱动的植物行为组件（`sc:plant`）。
///
/// Data-driven plant behavior component (`sc:plant`).
#[derive(Clone, Component, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Plant {
    #[serde(default)]
    pub growth_direction: PlantGrowthDirection,
    #[serde(default)]
    pub medium: Option<PlantMedium>,
    #[serde(default)]
    pub support_rules: Vec<PlantSupportRule>,
    #[serde(default)]
    pub double_part: Option<PlantDoublePart>,
    #[serde(default)]
    pub column_state: Option<PlantColumnState>,
    /// 手动放置时强制写入的初始状态属性（例如 `big_dripleaf_tilt: "none"`）。
    #[serde(default)]
    pub place_properties: std::collections::BTreeMap<String, PlantPropLiteral>,
}

/// Client-side/future ignore list: legal vanilla file content the server currently does not consume.
/// Dropped at parse time (shapes vary: string/object/array), never enters snapshots.
pub const IGNORED_COMPONENTS: &[&str] = &[
    "minecraft:selection_box",
    "minecraft:geometry",
    "minecraft:material_instances",
    "minecraft:display_name",
    "minecraft:menu_category",
    "minecraft:transformation",
    "minecraft:crafting_table",
    "minecraft:placement_filter",
    "minecraft:custom_components",
    "minecraft:tick_queue",
];

/// Whether the name is an accepted-but-ignored client-side/future component.
pub fn is_ignored_component(name: &str) -> bool {
    IGNORED_COMPONENTS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macros::ComponentKey;
    use crate::block::BlockComponents;
    use serde_json::json;

    #[test]
    fn registry_covers_exactly_the_fixed_set() {
        let mut names = BlockComponents::NAMES.to_vec();
        names.sort_unstable();
        assert_eq!(
            names,
            vec![
                "minecraft:collision_box",
                "minecraft:destructible_by_mining",
                "minecraft:light_dampening",
                "minecraft:light_emission",
                "minecraft:loot",
                "sc:block_tick",
                "sc:can_contain_liquid",
                "sc:chest",
                "sc:crafting_table",
                "sc:fluid_reaction",
                "sc:furnace",
                "sc:hazard",
                "sc:liquid",
                "sc:mining",
                "sc:needs_support",
                "sc:plant",
                "sc:portal",
                "sc:random_tick",
                "sc:replaceable",
                "sc:unbreakable",
            ]
        );
        for name in BlockComponents::NAMES {
            assert!(BlockComponents::is_known(name));
        }
        assert!(!BlockComponents::is_known("minecraft:fly"));
        assert!(is_ignored_component("minecraft:geometry"));
        assert!(is_ignored_component("minecraft:menu_category"));
        assert!(!is_ignored_component("minecraft:collision_box"));
        // Listed component types carry their registered key as an inherent const.
        assert_eq!(LightEmission::NAME, "minecraft:light_emission");
        assert_eq!(Chest::NAME, "sc:chest");
        assert_eq!(Furnace::NAME, "sc:furnace");
        assert_eq!(CraftingTable::NAME, "sc:crafting_table");
        assert_eq!(Portal::NAME, "sc:portal");
    }

    #[test]
    fn sc_portal_parses_defaults_and_non_player_policy() {
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            Portal::NAME.to_string(),
            json!({
                "kind": "nether",
                "destination": { "mode": "dimension_link", "channel": "nether" },
                "entities": {
                    "players": true,
                    "mobs": true,
                    "items": true,
                    "deny_entities": ["minecraft:ender_dragon"]
                }
            }),
        );
        let portal: Portal = BlockComponents::get_from(&map).expect("sc:portal 应解析");
        assert_eq!(portal.kind, "nether");
        assert_eq!(portal.arrival, PortalArrivalStrategy::LinkOrBuildPortal);
        assert_eq!(portal.charge_ticks_survival, 80);
        assert!(portal.entities.players);
        assert!(portal.entities.mobs);
        assert!(!portal.entities.inanimate);
        assert!(portal.entities.items);
        assert_eq!(portal.entities.charge_ticks_non_player, 1);
        assert_eq!(portal.entities.non_player_cooldown_ticks, 300);
        assert_eq!(portal.entities.deny_entities, vec!["minecraft:ender_dragon"]);
    }

    #[test]
    fn typed_getter_reads_raw_maps() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("minecraft:light_emission".to_string(), json!(3));
        let light: Option<LightEmission> = BlockComponents::get_from(&map);
        assert_eq!(light.map(|l| l.0), Some(3));
        let missing: Option<DestructibleByMining> = BlockComponents::get_from(&map);
        assert!(missing.is_none());
    }

    #[test]
    fn collision_boxes_unwraps_both_spellings() {
        let single = collision_boxes_of(&json!({"origin": [-8, 0, -8], "size": [16, 16, 16]}))
            .expect("单 box 应合法");
        assert_eq!(single.len(), 1);
        let many = collision_boxes_of(&json!([
            {"origin": [-8, 0, -8], "size": [16, 4, 16]},
            {"origin": [-8, 4, -8], "size": [16, 4, 16]}
        ]))
        .expect("box 数组应合法");
        assert_eq!(many.len(), 2);
        assert!(collision_boxes_of(&json!({"origin": [-8, 0, -8]})).is_err());
    }

    #[test]
    fn domain_components_shapes() {
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            Chest::NAME.to_string(),
            json!({
                "slots": 27,
                "pairable": true,
                "check_obstruction": true,
            }),
        );
        map.insert(
            Furnace::NAME.to_string(),
            json!({
                "kind": "blast_furnace",
                "cook_ticks": 100,
                "fuel": true,
                "lit_variant": "minecraft:lit_blast_furnace"
            }),
        );
        map.insert(
            CraftingTable::NAME.to_string(),
            json!({
                "grid": 3,
                "station": "crafting_table"
            }),
        );

        let chest: Chest = BlockComponents::get_from(&map).expect("Chest 应读出");
        assert_eq!(chest.slots, 27);
        assert_eq!(chest.container_type, 0);
        assert!(chest.pairable);
        assert!(chest.check_obstruction);
        assert_eq!(chest.open_sound, "random.chestopen");

        let furnace: Furnace = BlockComponents::get_from(&map).expect("Furnace 应读出");
        assert_eq!(furnace.kind, "blast_furnace");
        assert_eq!(furnace.cook_ticks, 100);
        assert!(furnace.fuel);
        assert_eq!(furnace.lit_variant.as_deref(), Some("minecraft:lit_blast_furnace"));
        assert_eq!(furnace.slots.len(), 3);

        let table: CraftingTable = BlockComponents::get_from(&map).expect("CraftingTable 应读出");
        assert_eq!(table.grid, 3);
        assert_eq!(table.station, "crafting_table");
        assert_eq!(table.container_type, 1);
    }
}
