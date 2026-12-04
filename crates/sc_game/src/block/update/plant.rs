//! 数据驱动的植物组件（`sc:plant`）放置、破坏与邻格更新执行器。
//!
//! Data-driven executor for the `sc:plant` block component (placement validation,
//! double-part placement/integrity, columnar tip/stem state transitions, submerged
//! liquid handling, and non-recursive neighbor physics).
//!
//! 文件分区 / Layout:
//! 1. [`Palette`]        —— registry + snapshot 只读查询（标识符、属性、柱状动作）。
//! 2. [`PlantWrite`]     —— 原子写入项及其构造器。
//! 3. [`PlantEnv`]       —— 带世界视图的规则求值（介质、支撑、放置、邻格更新）。
//! 4. [`plan_plant_anchor_on_break`] —— 破坏路径（无需世界视图）。

use super::fluid::{
    liquid_props_of, liquid_runtime_for_depth, CachedCell, FluidWorldView, HORIZONTAL_OFFSETS,
};
use sc_block::block_json::{
    BlockJsonSnapshot, PlantColumnStateCompiled, PlantCompiled, PlantDoubleRole,
    PlantMediumCompiled, PlantStateActionCompiled, PlantSupportRuleCompiled,
};
use sc_block::mining_drops::SplitMix64;
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags};
use sc_block::write::{
    update_flags, BlockBreakContext, BlockChange, BlockChangeCause, BlockExpectation,
    CompanionLayerChange,
};
use sc_packloader::block::{PlantGrowthDirection, PlantMediumMode, PlantWaterMode, PropValue};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::MinecraftWorldId;

use crate::block::capabilities::BlockCapabilities;

// ─────────────────────────────────────────────────────────────────────────────
// 常量 / Constants
// ─────────────────────────────────────────────────────────────────────────────

/// 随机种子混合乘数（坐标 / tick 各一个，黄金比例系 splitmix 常量）。
const SEED_MUL_X: u64 = 0x9E37_79B9_7F4A_7C15;
const SEED_MUL_Y: u64 = 0xBF58_476D_1CE4_E5B9;
const SEED_MUL_Z: u64 = 0x94D0_49BB_1331_11EB;
const SEED_MUL_TICK: u64 = 0x517C_C1B7_2722_0A95;

/// 下落液体的深度标志位（`depth & FALLING_BIT != 0` 表示下落水）。
const FALLING_LIQUID_BIT: u8 = 0x8;

/// 植物所在的液体层（Layer 1）。
const LIQUID_LAYER: u8 = 1;

// ─────────────────────────────────────────────────────────────────────────────
// 方向 / 坐标辅助 / Direction helpers
// ─────────────────────────────────────────────────────────────────────────────

/// 生长方向对应的 Y 增量。
#[inline]
fn growth_dy(dir: PlantGrowthDirection) -> i32 {
    match dir {
        PlantGrowthDirection::Up => 1,
        PlantGrowthDirection::Down => -1,
    }
}

/// 沿生长方向（`+1`）或锚点方向（`-1`）偏移 `pos`。
#[inline]
fn grown(pos: BlockPosition, dir: PlantGrowthDirection) -> BlockPosition {
    BlockPosition::new(pos.x, pos.y + growth_dy(dir), pos.z)
}

#[inline]
fn anchored(pos: BlockPosition, dir: PlantGrowthDirection) -> BlockPosition {
    BlockPosition::new(pos.x, pos.y - growth_dy(dir), pos.z)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Palette：registry + snapshot 只读查询
// ─────────────────────────────────────────────────────────────────────────────

/// 读取 `BlockRuntimeId` 对应的方块标识符。
#[inline]
pub fn block_identifier<'a>(
    registry: &'a BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
    runtime_id: BlockRuntimeId,
) -> Option<&'a str> {
    Palette::new(registry, snapshot).identifier(runtime_id)
}

/// 读取 `BlockRuntimeId` 对应的编译期 `sc:plant` 组件。
#[inline]
pub fn plant_of<'a>(
    registry: &'a BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
    runtime_id: BlockRuntimeId,
) -> Option<&'a PlantCompiled> {
    Palette::new(registry, snapshot).plant(runtime_id)
}

/// 方块状态调色板：封装 `runtime id → dense id → snapshot` 的重复查表。
#[derive(Clone, Copy)]
pub struct Palette<'a> {
    registry: &'a BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
}

impl<'a> Palette<'a> {
    #[inline]
    pub fn new(registry: &'a BlockStateRegistry, snapshot: &'a BlockJsonSnapshot) -> Self {
        Self { registry, snapshot }
    }

    #[inline]
    fn identifier(&self, runtime_id: BlockRuntimeId) -> Option<&'a str> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        let state = self.snapshot.state(dense.0)?;
        Some(self.snapshot.block_type(state.type_id)?.identifier.as_ref())
    }

    #[inline]
    fn plant(&self, runtime_id: BlockRuntimeId) -> Option<&'a PlantCompiled> {
        self.snapshot.plant_of(self.registry.by_runtime_id(runtime_id)?.0)
    }

    /// 双格角色；未登记状态视为 `Single`。
    #[inline]
    fn double_role(&self, runtime_id: BlockRuntimeId) -> PlantDoubleRole {
        self.registry
            .by_runtime_id(runtime_id)
            .map_or(PlantDoubleRole::Single, |d| self.snapshot.plant_double_role_of(d.0))
    }

    /// `runtime_id` 是否为与 `ident` 同种方块（植物"同类"判定）。
    #[inline]
    fn is_same_block(&self, runtime_id: BlockRuntimeId, ident: &str) -> bool {
        self.identifier(runtime_id) == Some(ident)
    }

    /// `runtime_id` 是否为与 `ident` 同种且处于 `role` 的双格伙伴。
    #[inline]
    fn is_partner(&self, runtime_id: BlockRuntimeId, ident: &str, role: PlantDoubleRole) -> bool {
        self.is_same_block(runtime_id, ident) && self.double_role(runtime_id) == role
    }

    fn with_prop(
        &self,
        base: BlockRuntimeId,
        name: &str,
        value: PropValue,
    ) -> Option<BlockRuntimeId> {
        let dense = self.registry.by_runtime_id(base)?;
        let next = self.snapshot.with_property_typed(dense.0, name, value)?;
        self.snapshot.state(next).map(|s| BlockRuntimeId(s.hash))
    }

    fn prop_value(&self, runtime_id: BlockRuntimeId, name: &str) -> Option<PropValue> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        let state = self.snapshot.state(dense.0)?;
        state
            .props
            .iter()
            .find_map(|(k, v)| (k == name).then(|| v.clone()))
    }

    /// 依次把 `from` 上的 `names` 属性拷贝到 `to`；读取或写入失败的属性静默跳过。
    fn copy_props(
        &self,
        from: BlockRuntimeId,
        mut to: BlockRuntimeId,
        names: &[Box<str>],
    ) -> BlockRuntimeId {
        for name in names {
            if let Some(next) = self
                .prop_value(from, name)
                .and_then(|value| self.with_prop(to, name, value))
            {
                to = next;
            }
        }
        to
    }

    /// 对柱状植物执行一次茎/顶状态动作，返回新状态（无法执行时保持 `base`）。
    fn apply_column_action(
        &self,
        world_id: &MinecraftWorldId,
        column: &PlantColumnStateCompiled,
        action: &PlantStateActionCompiled,
        base: BlockRuntimeId,
        pos: BlockPosition,
        tick: u64,
    ) -> BlockRuntimeId {
        let value = match action {
            PlantStateActionCompiled::Keep => return base,
            PlantStateActionCompiled::RandomBelowMax => {
                let Some((_, max)) = column.int_bounds else {
                    return base;
                };
                PropValue::Int(random_below(world_id, pos, tick, max))
            }
            PlantStateActionCompiled::Max => {
                let Some((_, max)) = column.int_bounds else {
                    return base;
                };
                PropValue::Int(max)
            }
            PlantStateActionCompiled::Value(v) => v.clone(),
        };
        self.with_prop(base, &column.property, value).unwrap_or(base)
    }

    /// 校验单格内的液体是否匹配 `medium` 声明；匹配时返回应写入 Layer 1 的液体状态。
    fn match_medium_liquid(
        &self,
        medium: &PlantMediumCompiled,
        runtime_id: BlockRuntimeId,
    ) -> Option<BlockRuntimeId> {
        let (state_id, fluid, depth) = liquid_props_of(self.registry, self.snapshot, runtime_id)?;
        if fluid.kind.as_ref() != medium.liquid_kind.as_ref() || !fluid.can_waterlog {
            return None;
        }
        let depth_ok = match medium.water_mode {
            PlantWaterMode::Source => depth == 0,
            PlantWaterMode::SourceOrFalling => depth == 0 || (depth & FALLING_LIQUID_BIT) != 0,
        };
        if !depth_ok {
            return None;
        }
        if medium.promote_falling_to_source && depth != 0 {
            liquid_runtime_for_depth(self.registry, self.snapshot, state_id, fluid, 0)
        } else {
            Some(runtime_id)
        }
    }

    #[inline]
    fn is_liquid(&self, runtime_id: BlockRuntimeId) -> bool {
        liquid_props_of(self.registry, self.snapshot, runtime_id).is_some()
    }

    #[inline]
    fn is_liquid_of_kind(&self, runtime_id: BlockRuntimeId, kind: &str) -> bool {
        liquid_props_of(self.registry, self.snapshot, runtime_id)
            .is_some_and(|(_, f, _)| f.kind.as_ref() == kind)
    }
}

/// 以世界、坐标与 tick 为种子，在 `[0, max)` 内取确定性随机数（`max <= 0` 时为 `0`）。
fn random_below(world_id: &MinecraftWorldId, pos: BlockPosition, tick: u64, max: i32) -> i32 {
    if max <= 0 {
        return 0;
    }
    let world = world_id.world_id.as_u128();
    let seed = (world as u64)
        ^ (world >> 64) as u64
        ^ (pos.x as i64 as u64).wrapping_mul(SEED_MUL_X)
        ^ (pos.y as i64 as u64).wrapping_mul(SEED_MUL_Y)
        ^ (pos.z as i64 as u64).wrapping_mul(SEED_MUL_Z)
        ^ tick.wrapping_mul(SEED_MUL_TICK);
    (SplitMix64::new(seed).next_u64() % max as u64) as i32
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. PlantWrite：原子写入项
// ─────────────────────────────────────────────────────────────────────────────

/// 植物系统产出的原子写入项（供放置、破坏与邻格更新复用）。
pub struct PlantWrite {
    pub change: BlockChange,
    pub expectation: BlockExpectation,
    pub companion: Option<CompanionLayerChange>,
    pub break_context: Option<BlockBreakContext>,
}

impl PlantWrite {
    /// 构造一条由插件触发的单层写入。
    fn new(
        world_id: &MinecraftWorldId,
        position: BlockPosition,
        layer: u8,
        state: BlockRuntimeId,
        expectation: BlockExpectation,
    ) -> Self {
        Self {
            change: BlockChange {
                world_id: world_id.clone(),
                position,
                layer,
                state,
                cause: BlockChangeCause::Plugin,
                flags: update_flags::DEFAULT,
            },
            expectation,
            companion: None,
            break_context: None,
        }
    }

    fn with_companion(mut self, companion: Option<CompanionLayerChange>) -> Self {
        self.companion = companion;
        self
    }

    /// 标记为"破坏"写入：按空手、非创造模式结算掉落。
    fn with_natural_break(mut self) -> Self {
        self.break_context = Some(BlockBreakContext {
            hand: Default::default(),
            creative: false,
            initial_damage: 0,
        });
        self
    }
}

/// 生成把某格 Layer 1 设置为 `state` 的伴随写入。
#[inline]
fn layer1_companion(state: BlockRuntimeId, expected: Option<BlockRuntimeId>) -> CompanionLayerChange {
    CompanionLayerChange {
        layer: LIQUID_LAYER,
        state,
        expected_state: expected,
        flags: update_flags::DEFAULT,
    }
}

/// 让 Layer 1 与目标液体对齐：有目标且不同则写入；无目标而当前非空气则清空。
fn sync_layer1(
    current: Option<BlockRuntimeId>,
    desired_liquid: Option<BlockRuntimeId>,
    air: BlockRuntimeId,
) -> Option<CompanionLayerChange> {
    match desired_liquid {
        Some(src) if current != Some(src) => Some(layer1_companion(src, current)),
        None if current.is_some_and(|l1| l1 != air) => Some(layer1_companion(air, current)),
        _ => None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. PlantEnv：带世界视图的规则求值
// ─────────────────────────────────────────────────────────────────────────────

/// 放置被拒绝（介质、支撑或占位不满足）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacementRejected;

/// 放置期单格介质判定结果。
struct PlaceMedium {
    /// 是否位于液体中（决定 `when_in_liquid` 支撑规则）。
    in_liquid: bool,
    /// 应写入该格 Layer 1 的液体（`None` 表示应清空）。
    layer1_liquid: Option<BlockRuntimeId>,
}

impl PlaceMedium {
    const DRY: Self = Self { in_liquid: false, layer1_liquid: None };

    fn wet(liquid: BlockRuntimeId) -> Self {
        Self { in_liquid: true, layer1_liquid: Some(liquid) }
    }
}

/// 支撑规则查询的目标格信息。
#[derive(Clone, Copy)]
struct SupportQuery<'a> {
    self_ident: &'a str,
    pos: BlockPosition,
    anchor_pos: BlockPosition,
    anchor_l0: BlockRuntimeId,
    in_liquid: bool,
}

/// `sc:plant` 放置规划结果。
pub struct PlantPlacePlan {
    pub placed_state: BlockRuntimeId,
    pub layer1_companion: Option<CompanionLayerChange>,
    pub extra_writes: Vec<PlantWrite>,
    /// 当 `double_part.place_both == true` 时给出额外占据的延伸格坐标（用于玩家 AABB 冲突检查）。
    pub extra_occupied_pos: Option<(BlockPosition, BlockRuntimeId)>,
}

/// 植物规则求值环境：一次构造，贯穿放置与邻格更新。
pub struct PlantEnv<'a, V: FluidWorldView> {
    pub world_id: &'a MinecraftWorldId,
    pub view: &'a V,
    pub palette: Palette<'a>,
    pub flags: &'a BlockComponentFlags,
    pub tick: u64,
}

impl<'a, V: FluidWorldView> PlantEnv<'a, V> {
    pub fn new(
        world_id: &'a MinecraftWorldId,
        view: &'a V,
        registry: &'a BlockStateRegistry,
        snapshot: &'a BlockJsonSnapshot,
        flags: &'a BlockComponentFlags,
        tick: u64,
    ) -> Self {
        Self {
            world_id,
            view,
            palette: Palette::new(registry, snapshot),
            flags,
            tick,
        }
    }

    // ── 方块标志位 ──────────────────────────────────────────────────────────

    fn has_flag(&self, runtime_id: BlockRuntimeId, bit: u64) -> bool {
        BlockCapabilities::new(self.palette.registry, self.flags)
            .has(runtime_id, bit)
            .unwrap_or(false)
    }

    fn is_air(&self, runtime_id: BlockRuntimeId) -> bool {
        runtime_id == self.view.air_runtime_id()
    }

    fn is_solid(&self, runtime_id: BlockRuntimeId) -> bool {
        !self.is_air(runtime_id) && self.has_flag(runtime_id, flags::SOLID)
    }

    fn is_replaceable(&self, runtime_id: BlockRuntimeId) -> bool {
        self.is_air(runtime_id)
            || BlockCapabilities::new(self.palette.registry, self.flags)
                .is_replaceable(runtime_id)
                .unwrap_or(false)
    }

    // ── 介质 ────────────────────────────────────────────────────────────────

    /// 放置期校验单格的液体/空气环境。
    ///
    /// 无 `medium` 声明等价于 `Forbidden`：格内出现任何液体都拒绝放置。
    fn evaluate_place_medium(
        &self,
        medium: Option<&PlantMediumCompiled>,
        l0: BlockRuntimeId,
        l1: Option<BlockRuntimeId>,
    ) -> Result<PlaceMedium, PlacementRejected> {
        let mode = medium.map_or(PlantMediumMode::Forbidden, |m| m.mode);
        let has_any_liquid =
            self.palette.is_liquid(l0) || l1.is_some_and(|l1| self.palette.is_liquid(l1));
        let matched = medium
            .filter(|_| mode != PlantMediumMode::Forbidden)
            .and_then(|m| {
                self.palette
                    .match_medium_liquid(m, l0)
                    .or_else(|| l1.and_then(|l1| self.palette.match_medium_liquid(m, l1)))
            });
        match (mode, matched) {
            (_, Some(src)) => Ok(PlaceMedium::wet(src)),
            (PlantMediumMode::Required, None) => Err(PlacementRejected),
            _ if has_any_liquid => Err(PlacementRejected),
            _ => Ok(PlaceMedium::DRY),
        }
    }

    // ── 支撑规则 ────────────────────────────────────────────────────────────

    fn anchor_has_adjacent_liquid(
        &self,
        anchor_pos: BlockPosition,
        liquid_kind: &str,
        allow_blocks: &[Box<str>],
    ) -> bool {
        HORIZONTAL_OFFSETS.into_iter().any(|(dx, _, dz)| {
            let npos = BlockPosition::new(anchor_pos.x + dx, anchor_pos.y, anchor_pos.z + dz);
            self.view.cached_cell(npos).is_some_and(|cell| {
                self.palette.is_liquid_of_kind(cell.layer0, liquid_kind)
                    || self.palette.is_liquid_of_kind(cell.layer1, liquid_kind)
                    || self
                        .palette
                        .identifier(cell.layer0)
                        .is_some_and(|id| allow_blocks.iter().any(|b| b.as_ref() == id))
            })
        })
    }

    fn self_has_adjacent_solid(&self, pos: BlockPosition) -> bool {
        HORIZONTAL_OFFSETS.into_iter().any(|(dx, _, dz)| {
            let npos = BlockPosition::new(pos.x + dx, pos.y, pos.z + dz);
            self.view
                .cached_cell(npos)
                .is_some_and(|cell| self.is_solid(cell.layer0))
        })
    }

    fn support_rule_matches(&self, rule: &PlantSupportRuleCompiled, q: SupportQuery) -> bool {
        if rule.when_in_liquid.is_some_and(|req| req != q.in_liquid) {
            return false;
        }
        if rule.forbid_self_adjacent_solid && self.self_has_adjacent_solid(q.pos) {
            return false;
        }
        let Some(anchor_ident) = self.palette.identifier(q.anchor_l0) else {
            return false;
        };
        let adjacent_liquid_ok = || {
            rule.require_anchor_adjacent_liquid.as_ref().is_none_or(|adj| {
                self.anchor_has_adjacent_liquid(q.anchor_pos, &adj.liquid_kind, &adj.allow_blocks)
            })
        };
        if rule.allow_self && anchor_ident == q.self_ident {
            return adjacent_liquid_ok();
        }
        // 仅声明了 `allow_self: true` 的规则，不匹配非同类方块。
        if rule.allow_self && !rule.require_solid && rule.allow_blocks.is_empty() {
            return false;
        }
        if rule.deny_blocks.iter().any(|b| b.as_ref() == anchor_ident) {
            return false;
        }
        if !rule.allow_blocks.is_empty()
            && !rule.allow_blocks.iter().any(|b| b.as_ref() == anchor_ident)
        {
            return false;
        }
        if rule.require_solid && !self.is_solid(q.anchor_l0) {
            return false;
        }
        adjacent_liquid_ok()
    }

    /// 多条支撑规则按逻辑或匹配；未声明规则视为恒真。
    fn matches_any_support_rule(&self, plant: &PlantCompiled, q: SupportQuery) -> bool {
        plant.support_rules.is_empty()
            || plant
                .support_rules
                .iter()
                .any(|rule| self.support_rule_matches(rule, q))
    }

    // ── 写入构造 ────────────────────────────────────────────────────────────

    fn write_layer0(
        &self,
        pos: BlockPosition,
        state: BlockRuntimeId,
        cell: CachedCell,
    ) -> PlantWrite {
        PlantWrite::new(self.world_id, pos, 0, state, cell.expect_layer0())
    }

    // ── 放置 ────────────────────────────────────────────────────────────────

    /// 依据 `sc:plant` 编译元数据校验并规划本次玩家放置。
    pub fn plan_placement(
        &self,
        plant: &PlantCompiled,
        base_placed_state: BlockRuntimeId,
        target: BlockPosition,
        target_l0: BlockRuntimeId,
        target_l1: Option<BlockRuntimeId>,
    ) -> Result<PlantPlacePlan, PlacementRejected> {
        let pal = &self.palette;
        let reject = || PlacementRejected;
        let self_ident = pal.identifier(base_placed_state).ok_or_else(reject)?;
        let dir = plant.growth_direction;
        let anchor_pos = anchored(target, dir);
        let anchor = self.view.cached_cell(anchor_pos).ok_or_else(reject)?;
        let air = self.view.air_runtime_id();

        // 1. 液体/空气环境校验。
        let medium = self.evaluate_place_medium(plant.medium.as_ref(), target_l0, target_l1)?;

        // 2. 支撑规则校验。
        let query = SupportQuery {
            self_ident,
            pos: target,
            anchor_pos,
            anchor_l0: anchor.layer0,
            in_liquid: medium.in_liquid,
        };
        if !self.matches_any_support_rule(plant, query) {
            return Err(PlacementRejected);
        }

        // 3. 放置期固定初始属性（如 big_dripleaf_tilt = "none"）。
        let mut placed_state = base_placed_state;
        for (name, value) in plant.place_properties.iter() {
            if let Some(next) = pal.with_prop(placed_state, name, value.clone()) {
                placed_state = next;
            }
        }

        let mut extra_writes = Vec::new();
        let mut extra_occupied_pos = None;

        // 4. 柱状茎/顶状态联动（如 kelp_age / weeping_vines_age / big_dripleaf_head）。
        if let Some(col) = plant.column_state.as_ref() {
            if pal.is_same_block(anchor.layer0, self_ident) {
                placed_state = pal.copy_props(anchor.layer0, placed_state, &col.inherit_properties);
                let new_anchor = pal.apply_column_action(
                    self.world_id,
                    col,
                    &col.stem_on_stack,
                    anchor.layer0,
                    anchor_pos,
                    self.tick,
                );
                if new_anchor != anchor.layer0 {
                    extra_writes.push(self.write_layer0(anchor_pos, new_anchor, anchor));
                }
            }
            placed_state = pal.apply_column_action(
                self.world_id,
                col,
                &col.tip_on_place,
                placed_state,
                target,
                self.tick,
            );
        }

        // 5. 双格同步放置（如小垂滴叶 / 高草：`double_part.place_both == true`）。
        if let Some(dp) = plant.double_part.as_ref().filter(|dp| dp.place_both) {
            let ext_pos = grown(target, dir);
            let ext = self.view.cached_cell(ext_pos).ok_or_else(reject)?;
            if !self.is_replaceable(ext.layer0) {
                return Err(PlacementRejected);
            }
            let ext_medium =
                self.evaluate_place_medium(plant.medium.as_ref(), ext.layer0, Some(ext.layer1))?;
            let lower = pal
                .with_prop(placed_state, &dp.property, dp.lower.clone())
                .ok_or_else(reject)?;
            let upper = pal
                .with_prop(lower, &dp.property, dp.upper.clone())
                .ok_or_else(reject)?;
            let upper = pal.copy_props(lower, upper, &dp.copy_properties);

            placed_state = lower;
            let ext_companion = sync_layer1(Some(ext.layer1), ext_medium.layer1_liquid, air);
            extra_writes.push(self.write_layer0(ext_pos, upper, ext).with_companion(ext_companion));
            extra_occupied_pos = Some((ext_pos, upper));
        }

        Ok(PlantPlacePlan {
            placed_state,
            layer1_companion: sync_layer1(target_l1, medium.layer1_liquid, air),
            extra_writes,
            extra_occupied_pos,
        })
    }

    // ── 邻格更新 ────────────────────────────────────────────────────────────

    /// `block_tick` 邻格更新：校验含水环境、支撑规则、双格成对完整与下落水固化；
    /// 不满足时破坏并级联还原。
    pub fn step(&self, pos: BlockPosition, cell: CachedCell) -> Vec<PlantWrite> {
        let pal = &self.palette;
        let Some(plant) = pal.plant(cell.layer0) else {
            return Vec::new();
        };
        let Some(self_ident) = pal.identifier(cell.layer0) else {
            return Vec::new();
        };
        let air = self.view.air_runtime_id();

        // 1. 校验 Layer 1 液体/介质合法性。
        let (medium_ok, in_liquid, promote_l1_to) = match plant.medium.as_ref() {
            Some(m) => {
                let allowed_non_liquid = pal
                    .identifier(cell.layer1)
                    .is_some_and(|id| m.allow_layer1_blocks.iter().any(|b| b.as_ref() == id));
                let matched = pal.match_medium_liquid(m, cell.layer1);
                let wet = matched.is_some() || allowed_non_liquid;
                let ok = match m.mode {
                    PlantMediumMode::Required => wet,
                    PlantMediumMode::Optional => cell.layer1 == air || wet,
                    PlantMediumMode::Forbidden => cell.layer1 == air,
                };
                (ok, wet, matched.filter(|src| *src != cell.layer1))
            }
            None => (cell.layer1 == air, false, None),
        };

        // 2. 校验双格成对完整性 + 锚点支撑规则（未加载的邻格保守视为通过）。
        let dir = plant.growth_direction;
        let anchor_pos = anchored(pos, dir);
        let anchor = self.view.cached_cell(anchor_pos);
        let ext = self.view.cached_cell(grown(pos, dir));
        let ground_ok = || {
            anchor.is_none_or(|a| {
                self.matches_any_support_rule(
                    plant,
                    SupportQuery {
                        self_ident,
                        pos,
                        anchor_pos,
                        anchor_l0: a.layer0,
                        in_liquid,
                    },
                )
            })
        };
        let support_ok = match pal.double_role(cell.layer0) {
            // 上半格仅依赖下方同类的 Lower 半格。
            PlantDoubleRole::Upper => anchor
                .is_none_or(|a| pal.is_partner(a.layer0, self_ident, PlantDoubleRole::Lower)),
            PlantDoubleRole::Lower => {
                ext.is_none_or(|e| pal.is_partner(e.layer0, self_ident, PlantDoubleRole::Upper))
                    && ground_ok()
            }
            PlantDoubleRole::Single => ground_ok(),
        };

        if !medium_ok || !support_ok {
            return self.break_plant(pos, cell, air);
        }

        // 3. 下落水固化：把 Layer 1 提升为源液体。
        promote_l1_to
            .map(|new_l1| {
                PlantWrite::new(self.world_id, pos, LIQUID_LAYER, new_l1, cell.expect_layer1())
            })
            .into_iter()
            .collect()
    }

    /// 破坏 `pos` 处的植物：含水时还原为液体，并级联恢复锚点同类方块状态。
    fn break_plant(&self, pos: BlockPosition, cell: CachedCell, air: BlockRuntimeId) -> Vec<PlantWrite> {
        let l1_is_liquid = cell.layer1 != air && self.palette.is_liquid(cell.layer1);
        let (target_l0, companion) = if l1_is_liquid {
            (cell.layer1, Some(layer1_companion(air, Some(cell.layer1))))
        } else {
            (air, None)
        };
        let mut writes = vec![self
            .write_layer0(pos, target_l0, cell)
            .with_companion(companion)
            .with_natural_break()];
        writes.extend(plan_plant_anchor_on_break(
            self.world_id,
            self.palette.registry,
            self.palette.snapshot,
            pos,
            cell.layer0,
            |apos| {
                self.view
                    .cached_cell(apos)
                    .map(|c| (c.layer0, c.expect_layer0()))
            },
            self.tick,
        ));
        writes
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. 破坏路径
// ─────────────────────────────────────────────────────────────────────────────

/// 破坏带 `sc:plant.column_state` 的方块时，计算锚点同类方块的状态恢复
/// （如海带新顶随机年龄、大垂滴叶恢复叶头）。
pub fn plan_plant_anchor_on_break(
    world_id: &MinecraftWorldId,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    broken_pos: BlockPosition,
    broken_state: BlockRuntimeId,
    read_cell: impl FnOnce(BlockPosition) -> Option<(BlockRuntimeId, BlockExpectation)>,
    tick: u64,
) -> Option<PlantWrite> {
    let pal = Palette::new(registry, snapshot);
    let plant = pal.plant(broken_state)?;
    let col = plant.column_state.as_ref()?;
    if matches!(col.tip_on_break_neighbor, PlantStateActionCompiled::Keep) {
        return None;
    }
    let self_ident = pal.identifier(broken_state)?;
    let anchor_pos = anchored(broken_pos, plant.growth_direction);
    let (anchor_state, anchor_exp) = read_cell(anchor_pos)?;
    if !pal.is_same_block(anchor_state, self_ident) {
        return None;
    }
    let next_anchor = pal.apply_column_action(
        world_id,
        col,
        &col.tip_on_break_neighbor,
        anchor_state,
        anchor_pos,
        tick,
    );
    (next_anchor != anchor_state)
        .then(|| PlantWrite::new(world_id, anchor_pos, 0, next_anchor, anchor_exp))
}
