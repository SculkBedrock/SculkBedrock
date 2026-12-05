//! Pure Layer 0 + Layer 1 fluid simulation algorithms and velocity queries.
//!
//! Stateless decision functions read cached chunk snapshots through a small
//! trait (`FluidWorldView`) without ever acquiring chunk write locks or causing
//! synchronous disk I/O. Every mutation is returned as a guarded intent value
//! for Branch A (`BlockChangeQueue` + `BlockExpectation`) or a cosmetic cue
//! for Branch B (`PlaySound` / `PlayParticle`).

use crate::net::{ParticleCue, SoundCue};
use sc_block::block_json::BlockJsonSnapshot;
use sc_block::fluid::{FluidCompiled, FluidReactionCompiled};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags, BlockStateId};
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockExpectation};
use sc_packloader::block::PropValue;
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::MinecraftWorldId;
use std::collections::{HashMap, VecDeque};

/// Horizontal cardinal offsets (`-Z, +Z, -X, +X`).
pub const HORIZONTAL_OFFSETS: [(i32, i32, i32); 4] = [
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];

/// Read-only cached cell snapshot returned by [`FluidWorldView`].
#[derive(Clone, Copy, Debug)]
pub struct CachedCell {
    pub layer0: BlockRuntimeId,
    pub layer1: BlockRuntimeId,
    pub incarnation: u128,
    pub generation: u64,
}

impl CachedCell {
    /// Guard expecting the cell's Layer 0 state to be unchanged when the write lands.
    #[inline]
    pub fn expect_layer0(&self) -> BlockExpectation {
        BlockExpectation {
            state: self.layer0,
            incarnation: self.incarnation,
            generation: self.generation,
        }
    }

    /// Guard expecting the cell's Layer 1 state to be unchanged when the write lands.
    #[inline]
    pub fn expect_layer1(&self) -> BlockExpectation {
        BlockExpectation {
            state: self.layer1,
            ..self.expect_layer0()
        }
    }
}

/// Abstract read-only view over cached chunks (unloaded cells return `None`).
pub trait FluidWorldView {
    /// World vertical inclusive `[min_y, max_y]` bounds.
    fn vertical_bounds(&self) -> (i32, i32);
    /// World dimension id (`0` Overworld, `1` Nether, `2` End).
    fn dimension(&self) -> i32;

    /// Data-driven capability flags for the dimension hosting this view.
    fn capabilities(&self) -> sc_world::dimension::DimensionCapabilities {
        let is_nether = self.dimension() == 1;
        sc_world::dimension::DimensionCapabilities {
            ultrawarm: is_nether,
            water_evaporates: is_nether,
            lava_fast_flow: is_nether,
            lava_flow_push_strength: if is_nether { 0.007 } else { 0.0023 },
            ..Default::default()
        }
    }
    /// Air runtime id sentinel for this world.
    fn air_runtime_id(&self) -> BlockRuntimeId;
    /// Reads already-cached cell at `pos`; returns `None` when out of bounds or unloaded.
    fn cached_cell(&self, pos: BlockPosition) -> Option<CachedCell>;

    /// 批量读一个长方体窗口（行主序：`x` 最慢、`z` 最快）。
    ///
    /// Batch-reads one box window (row-major: `x` slowest, `z` fastest).
    ///
    /// 默认实现逐格调用 [`Self::cached_cell`]；真实视图应覆盖它，把"每格一次列锁"
    /// 降为"每列一次列锁"（火焰一次步进要读约 5×8×5 格，逐格加锁是主要开销）。
    ///
    /// The default implementation calls [`Self::cached_cell`] per cell; real views
    /// should override it to pay one column lock per **column** instead of per cell.
    fn read_window(
        &self,
        min: BlockPosition,
        size: [usize; 3],
    ) -> Vec<Option<CachedCell>> {
        let mut out = Vec::with_capacity(size[0] * size[1] * size[2]);
        for ix in 0..size[0] {
            for iy in 0..size[1] {
                for iz in 0..size[2] {
                    out.push(self.cached_cell(BlockPosition::new(
                        min.x + ix as i32,
                        min.y + iy as i32,
                        min.z + iz as i32,
                    )));
                }
            }
        }
        out
    }
}

/// 一个已批量读入的方块窗口（火焰步进用）。
///
/// A batch-read block window (used by the fire step).
///
/// 构建时每个区块列只取一次读锁；之后 [`Self::get`] 是纯数组寻址。
///
/// Building takes one read lock per chunk column; [`Self::get`] is then a pure
/// array lookup.
pub struct CellWindow {
    min: BlockPosition,
    size: [usize; 3],
    cells: Vec<Option<CachedCell>>,
}

impl CellWindow {
    /// 读入以 `min` 为最小角、`size` 为边长的窗口。
    ///
    /// Reads the window whose minimum corner is `min` and whose extents are `size`.
    ///
    /// - `view`: 世界只读视图
    /// - `min`: 最小角坐标（含）
    /// - `size`: `[x, y, z]` 边长（至少 1）
    pub fn build<V: FluidWorldView + ?Sized>(
        view: &V,
        min: BlockPosition,
        size: [usize; 3],
    ) -> Self {
        let size = [size[0].max(1), size[1].max(1), size[2].max(1)];
        Self {
            min,
            size,
            cells: view.read_window(min, size),
        }
    }

    /// 窗口内取一格；越界返回 `None`。
    ///
    /// Reads one cell inside the window; out-of-range positions return `None`.
    ///
    /// - `pos`: 世界坐标
    pub fn get(&self, pos: BlockPosition) -> Option<CachedCell> {
        let dx = pos.x - self.min.x;
        let dy = pos.y - self.min.y;
        let dz = pos.z - self.min.z;
        if dx < 0 || dy < 0 || dz < 0 {
            return None;
        }
        let (dx, dy, dz) = (dx as usize, dy as usize, dz as usize);
        if dx >= self.size[0] || dy >= self.size[1] || dz >= self.size[2] {
            return None;
        }
        let idx = (dx * self.size[1] + dy) * self.size[2] + dz;
        self.cells.get(idx).copied().flatten()
    }

    /// 窗口是否覆盖该坐标。
    ///
    /// Whether the window covers the position.
    #[inline]
    pub fn contains(&self, pos: BlockPosition) -> bool {
        let dx = pos.x - self.min.x;
        let dy = pos.y - self.min.y;
        let dz = pos.z - self.min.z;
        dx >= 0
            && dy >= 0
            && dz >= 0
            && (dx as usize) < self.size[0]
            && (dy as usize) < self.size[1]
            && (dz as usize) < self.size[2]
    }

    /// 逐格迭代（行主序），用于体积扫描。
    ///
    /// Iterates every cell (row-major), used by volume scans.
    pub fn iter(&self) -> impl Iterator<Item = (BlockPosition, Option<CachedCell>)> + '_ {
        let min = self.min;
        let size = self.size;
        self.cells.iter().enumerate().map(move |(idx, cell)| {
            let dz = idx % size[2];
            let rest = idx / size[2];
            let dy = rest % size[1];
            let dx = rest / size[1];
            (
                BlockPosition::new(
                    min.x + dx as i32,
                    min.y + dy as i32,
                    min.z + dz as i32,
                ),
                *cell,
            )
        })
    }
}

/// Resolved fluid presence (from Layer 0 or waterlogged Layer 1).
#[derive(Clone, Copy, Debug)]
pub struct EffectiveFluid<'a> {
    pub layer: u8,
    pub runtime_id: BlockRuntimeId,
    pub state_id: BlockStateId,
    pub fluid: &'a FluidCompiled,
    pub depth: u8,
    pub cell: CachedCell,
}

/// Guarded mutation generated by [`fluid_step_decision`].
#[derive(Clone, Debug)]
pub struct PlannedBlockWrite {
    pub change: BlockChange,
    pub expectation: BlockExpectation,
    /// 冲毁 `sc:fluid_reaction` 目标时的破坏上下文（`None` = 普通流体写入）。
    ///
    /// Break context when this write destroys an `sc:fluid_reaction` target
    /// (`None` = an ordinary fluid write).
    pub break_context: Option<sc_block::write::BlockBreakContext>,
}

/// Non-blocking cosmetic effect produced alongside world mutations (Branch B).
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedEffect {
    pub pos: BlockPosition,
    pub sound: Option<SoundCue>,
    pub particle: Option<ParticleCue>,
}

/// Result of advancing one scheduled fluid block step.
#[derive(Clone, Debug, Default)]
pub struct FluidStepPlan {
    pub writes: Vec<PlannedBlockWrite>,
    pub effects: Vec<PlannedEffect>,
}

/// Reads fluid metadata and `liquid_depth` for one `BlockRuntimeId`.
pub fn liquid_props_of<'a>(
    registry: &BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
    runtime_id: BlockRuntimeId,
) -> Option<(BlockStateId, &'a FluidCompiled, u8)> {
    let state_id = registry.by_runtime_id(runtime_id)?;
    let fluid = snapshot.fluid_of(state_id.0)?;
    let depth = snapshot
        .state(state_id.0)
        .and_then(|st| {
            st.props.iter().find_map(|(k, v)| {
                if k == "liquid_depth" {
                    match v {
                        PropValue::Int(d) => Some((*d).clamp(0, 15) as u8),
                        _ => None,
                    }
                } else {
                    None
                }
            })
        })
        .unwrap_or(0);
    Some((state_id, fluid, depth))
}

/// Resolves the effective fluid at `pos`, checking Layer 0 first and waterlogged Layer 1 second.
pub fn effective_fluid_at<'a, V: FluidWorldView>(
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
) -> Option<EffectiveFluid<'a>> {
    let cell = view.cached_cell(pos)?;
    if let Some((state_id, fluid, depth)) = liquid_props_of(registry, snapshot, cell.layer0) {
        return Some(EffectiveFluid {
            layer: 0,
            runtime_id: cell.layer0,
            state_id,
            fluid,
            depth,
            cell,
        });
    }
    let l0_state = registry.by_runtime_id(cell.layer0)?;
    if flags_table.has(l0_state, flags::CAN_CONTAIN_LIQUID) {
        if let Some((state_id, fluid, depth)) = liquid_props_of(registry, snapshot, cell.layer1) {
            if fluid.can_waterlog {
                return Some(EffectiveFluid {
                    layer: 1,
                    runtime_id: cell.layer1,
                    state_id,
                    fluid,
                    depth,
                    cell,
                });
            }
        }
    }
    None
}

/// Resolves a liquid `BlockRuntimeId` at a specific `liquid_depth` (`0..=15`), choosing
/// `still_block` when `depth == 0` and `flowing_block` when `depth > 0` if configured.
pub fn liquid_runtime_for_depth(
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    current_state: BlockStateId,
    fluid: &FluidCompiled,
    depth: u8,
) -> Option<BlockRuntimeId> {
    let clamped = depth.min(15) as i32;
    let preferred_ident = if depth == 0 {
        fluid.still_block.as_deref()
    } else {
        fluid.flowing_block.as_deref()
    };
    if let Some(ident) = preferred_ident {
        if let Some(typ) = snapshot.type_by_identifier(ident) {
            if typ.default_state < snapshot.state_count() as u32 {
                if let Some(target_idx) = snapshot.with_property_typed(
                    typ.default_state,
                    "liquid_depth",
                    PropValue::Int(clamped),
                ) {
                    if let Some(state) = snapshot.state(target_idx) {
                        return Some(BlockRuntimeId(state.hash));
                    }
                }
            }
        }
    }
    let target_idx =
        snapshot.with_property_typed(current_state.0, "liquid_depth", PropValue::Int(clamped))?;
    snapshot
        .state(target_idx)
        .map(|s| BlockRuntimeId(s.hash))
        .or_else(|| registry.runtime_id(BlockStateId(target_idx)))
}

/// Whether fluid can displace a cell's Layer 0 block horizontally or vertically (air, replaceable
/// non-solid cover, same liquid, or a data-driven `sc:fluid_reaction: destroy` target; never
/// auto-waterlogs dry `can_contain_liquid` blocks).
///
/// `incoming_kind` is the entering fluid's `kind` (`None` = "any fluid", the convention already
/// used by the same-kind liquid check); it gates the `sc:fluid_reaction` whitelist.
#[inline]
pub fn can_flow_into_l0(
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    air: BlockRuntimeId,
    target_l0: BlockRuntimeId,
    incoming_kind: Option<&str>,
) -> bool {
    if target_l0 == air {
        return true;
    }
    let Some(state_id) = registry.by_runtime_id(target_l0) else {
        return false;
    };
    if flags_table.has(state_id, flags::IS_AIR) {
        return true;
    }
    if let Some(other_fluid) = snapshot.fluid_of(state_id.0) {
        return incoming_kind.is_none_or(|kind| other_fluid.kind.as_ref() == kind);
    }
    if flags_table.has(state_id, flags::CAN_CONTAIN_LIQUID) {
        return false;
    }
    if flags_table.has(state_id, flags::REPLACEABLE) {
        return true;
    }
    // 数据驱动的"可被流体冲毁"（下界传送门、火把等）：由方块 JSON 的
    // `sc:fluid_reaction` 声明，核心层不指名任何具体方块。
    fluid_destroy_reaction(registry, snapshot, flags_table, target_l0, incoming_kind).is_some()
}

/// 取 `target_l0` 上匹配 `incoming_kind` 的 `sc:fluid_reaction: destroy` 声明。
///
/// Returns the `sc:fluid_reaction: destroy` declaration matching `incoming_kind` on
/// `target_l0`, if any. Cheap: one dense flag probe for every non-declaring block.
#[inline]
pub fn fluid_destroy_reaction<'a>(
    registry: &BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    target_l0: BlockRuntimeId,
    incoming_kind: Option<&str>,
) -> Option<&'a FluidReactionCompiled> {
    let state_id = registry.by_runtime_id(target_l0)?;
    if !flags_table.has(state_id, flags::FLUID_BREAKABLE) {
        return None;
    }
    snapshot
        .fluid_reaction_of(state_id.0)
        .filter(|reaction| reaction.allows(incoming_kind))
}

/// Returns whether a cell contains a same-kind liquid at Layer 0 or Layer 1.
#[inline]
fn same_fluid_at<'a, V: FluidWorldView>(
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &'a BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
    kind: &str,
) -> Option<EffectiveFluid<'a>> {
    effective_fluid_at(view, registry, snapshot, flags_table, pos)
        .filter(|ef| ef.fluid.kind.as_ref() == kind)
}

/// Returns horizontal neighbors feeding `pos` and how many true sources (`depth == 0`) exist.
fn horizontal_feeders<V: FluidWorldView>(
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
    kind: &str,
) -> (u8, u8) {
    let air = view.air_runtime_id();
    let mut min_decay = u8::MAX;
    let mut source_count = 0u8;

    for (dx, _, dz) in HORIZONTAL_OFFSETS {
        let npos = BlockPosition::new(pos.x + dx, pos.y, pos.z + dz);
        let Some(ef) = same_fluid_at(view, registry, snapshot, flags_table, npos, kind) else {
            continue;
        };
        if ef.depth == 0 {
            source_count = source_count.saturating_add(1);
            min_decay = 0;
        } else if (ef.depth & 0x8) != 0 {
            // Falling column only feeds horizontally once resting on something that resists free fall.
            let below = BlockPosition::new(npos.x, npos.y - 1, npos.z);
            let below_free_fall = view.cached_cell(below).is_some_and(|c| {
                can_flow_into_l0(registry, snapshot, flags_table, air, c.layer0, None)
            });
            if !below_free_fall {
                min_decay = 0;
            }
        } else {
            min_decay = min_decay.min(ef.depth);
        }
    }
    (min_decay, source_count)
}

/// Evaluates whether mixing occurs at `pos` or adjacent lava cells when water and lava meet.
fn try_mix_decision<V: FluidWorldView>(
    world_id: &MinecraftWorldId,
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
    ef: &EffectiveFluid<'_>,
    plan: &mut FluidStepPlan,
) -> bool {
    let mut hardened_self = false;

    // 1. Downward fall into an incompatible liquid (e.g. lava flowing onto Layer 0 water -> stone).
    let below = BlockPosition::new(pos.x, pos.y - 1, pos.z);
    if let Some(below_cell) = view.cached_cell(below) {
        if let Some((_, other_fluid, _)) = liquid_props_of(registry, snapshot, below_cell.layer0) {
            if other_fluid.kind.as_ref() != ef.fluid.kind.as_ref() {
                if let Some(target_ident) = ef.fluid.falling_merge_target(&other_fluid.kind) {
                    if let Some(target_rt) = snapshot.resolve_default_runtime_id(target_ident) {
                        plan.writes.push(PlannedBlockWrite {
                            change: BlockChange {
                                world_id: world_id.clone(),
                                position: below,
                                layer: 0,
                                state: BlockRuntimeId(target_rt),
                                cause: BlockChangeCause::Plugin,
                                flags: update_flags::DEFAULT,
                            },
                            expectation: BlockExpectation {
                                state: below_cell.layer0,
                                incarnation: below_cell.incarnation,
                                generation: below_cell.generation,
                            },
                        break_context: None,
                        });
                        plan.effects.push(PlannedEffect {
                            pos: below,
                            sound: Some(SoundCue::Fizz),
                            particle: Some(ParticleCue::Fizz),
                        });
                        return true;
                    }
                }
            }
        }
    }

    // 2. Self hardening (only mutates Layer 0 liquid; never overwrites a waterlogged slab on Layer 0).
    if ef.layer == 0 {
        let mut check_positions = Vec::with_capacity(5);
        check_positions.push(BlockPosition::new(pos.x, pos.y + 1, pos.z));
        for (dx, _, dz) in HORIZONTAL_OFFSETS {
            check_positions.push(BlockPosition::new(pos.x + dx, pos.y, pos.z + dz));
        }
        for npos in check_positions {
            let Some(other) = effective_fluid_at(view, registry, snapshot, flags_table, npos)
            else {
                continue;
            };
            if other.fluid.kind.as_ref() == ef.fluid.kind.as_ref() {
                continue;
            }
            let target_ident = if ef.depth == 0 {
                ef.fluid.source_merge_target(&other.fluid.kind)
            } else {
                ef.fluid.flowing_merge_target(&other.fluid.kind)
            };
            if let Some(ident) = target_ident {
                if let Some(target_rt) = snapshot.resolve_default_runtime_id(ident) {
                    plan.writes.push(PlannedBlockWrite {
                        change: BlockChange {
                            world_id: world_id.clone(),
                            position: pos,
                            layer: 0,
                            state: BlockRuntimeId(target_rt),
                            cause: BlockChangeCause::Plugin,
                            flags: update_flags::DEFAULT,
                        },
                        expectation: BlockExpectation {
                            state: ef.runtime_id,
                            incarnation: ef.cell.incarnation,
                            generation: ef.cell.generation,
                        },
                    break_context: None,
                    });
                    plan.effects.push(PlannedEffect {
                        pos,
                        sound: Some(SoundCue::Fizz),
                        particle: Some(ParticleCue::Fizz),
                    });
                    hardened_self = true;
                    break;
                }
            }
        }
    }

    // 3. Proactive trigger: when fast fluid (`water`, 5t) arrives horizontally beside or directly
    // above slower neighbor (`lava` on L0), harden `other` using `other`'s Step 2 rule instead of
    // waiting 30t. Never harden an upper `other` (`(0, 1, 0)`) whose downward fall onto `ef` uses
    // Step 1 (`falling_merge_target` -> stone).
    let mut neighbor_offsets = Vec::with_capacity(5);
    neighbor_offsets.push((0, -1, 0));
    neighbor_offsets.extend(HORIZONTAL_OFFSETS);
    for (dx, dy, dz) in neighbor_offsets {
        let npos = BlockPosition::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let Some(other) = effective_fluid_at(view, registry, snapshot, flags_table, npos) else {
            continue;
        };
        if other.layer != 0 || other.fluid.kind.as_ref() == ef.fluid.kind.as_ref() {
            continue;
        }
        // Only if falling lava -> stone wasn't already matched (when `pos` is above `other` and `water` touches lava).
        let target_ident = if other.depth == 0 {
            other.fluid.source_merge_target(&ef.fluid.kind)
        } else {
            other.fluid.flowing_merge_target(&ef.fluid.kind)
        };
        if let Some(ident) = target_ident {
            if let Some(target_rt) = snapshot.resolve_default_runtime_id(ident) {
                plan.writes.push(PlannedBlockWrite {
                    change: BlockChange {
                        world_id: world_id.clone(),
                        position: npos,
                        layer: 0,
                        state: BlockRuntimeId(target_rt),
                        cause: BlockChangeCause::Plugin,
                        flags: update_flags::DEFAULT,
                    },
                    expectation: BlockExpectation {
                        state: other.runtime_id,
                        incarnation: other.cell.incarnation,
                        generation: other.cell.generation,
                    },
                break_context: None,
                });
                plan.effects.push(PlannedEffect {
                    pos: npos,
                    sound: Some(SoundCue::Fizz),
                    particle: Some(ParticleCue::Fizz),
                });
            }
        }
    }

    hardened_self
}

/// Computes the shortest horizontal BFS path distance (up to 4 hops) to a vertical drop-off,
/// returning `(dx, dz)` directions tied for the smallest cost.
pub fn optimal_flow_directions<V: FluidWorldView>(
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
    fluid: &FluidCompiled,
) -> [(i32, i32); 4] {
    let air = view.air_runtime_id();
    let max_hops = 4u8;
    let mut costs = [u8::MAX; 4];
    let mut min_cost = u8::MAX;

    for (dir_idx, (dx, _, dz)) in HORIZONTAL_OFFSETS.iter().enumerate() {
        let start = BlockPosition::new(pos.x + dx, pos.y, pos.z + dz);
        let Some(start_cell) = view.cached_cell(start) else {
            continue;
        };
        if !can_flow_into_l0(
            registry,
            snapshot,
            flags_table,
            air,
            start_cell.layer0,
            Some(&fluid.kind),
        ) {
            continue;
        }
        // Check if step 1 immediately drops down.
        let start_below = BlockPosition::new(start.x, start.y - 1, start.z);
        if view.cached_cell(start_below).is_some_and(|b| {
            can_flow_into_l0(registry, snapshot, flags_table, air, b.layer0, Some(&fluid.kind))
                && !same_fluid_is_solid_support(registry, snapshot, b.layer0, &fluid.kind)
        }) {
            costs[dir_idx] = 0;
            min_cost = 0;
            continue;
        }

        // Bounded BFS up to `max_hops` horizontally.
        let mut queue = VecDeque::new();
        let mut visited: HashMap<(i32, i32), u8> = HashMap::new();
        visited.insert((pos.x, pos.z), 0);
        queue.push_back((start, 1u8));
        visited.insert((start.x, start.z), 1);

        while let Some((cur, cost)) = queue.pop_front() {
            if cost >= max_hops || cost >= min_cost {
                continue;
            }
            for (nx_off, _, nz_off) in HORIZONTAL_OFFSETS {
                let next = BlockPosition::new(cur.x + nx_off, cur.y, cur.z + nz_off);
                let next_cost = cost + 1;
                if visited.get(&(next.x, next.z)).is_some_and(|&c| c <= next_cost) {
                    continue;
                }
                let Some(next_cell) = view.cached_cell(next) else {
                    continue;
                };
                if !can_flow_into_l0(
                    registry,
                    snapshot,
                    flags_table,
                    air,
                    next_cell.layer0,
                    Some(&fluid.kind),
                ) {
                    continue;
                }
                visited.insert((next.x, next.z), next_cost);
                let below = BlockPosition::new(next.x, next.y - 1, next.z);
                if view.cached_cell(below).is_some_and(|b| {
                    can_flow_into_l0(registry, snapshot, flags_table, air, b.layer0, Some(&fluid.kind))
                        && !same_fluid_is_solid_support(registry, snapshot, b.layer0, &fluid.kind)
                }) {
                    costs[dir_idx] = costs[dir_idx].min(next_cost);
                    min_cost = min_cost.min(next_cost);
                    break;
                }
                queue.push_back((next, next_cost));
            }
        }
    }

    let mut out = [(0, 0); 4];
    for (dir_idx, &(dx, _, dz)) in HORIZONTAL_OFFSETS.iter().enumerate() {
        let start = BlockPosition::new(pos.x + dx, pos.y, pos.z + dz);
        let passable = view.cached_cell(start).is_some_and(|c| {
            can_flow_into_l0(registry, snapshot, flags_table, air, c.layer0, Some(&fluid.kind))
        });
        if passable && (min_cost == u8::MAX || costs[dir_idx] == min_cost) {
            out[dir_idx] = (dx, dz);
        }
    }
    out
}

/// Whether `runtime_id` behaves as vertical support (blocks falling or counts as source support).
#[inline]
fn same_fluid_is_solid_support(
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    runtime_id: BlockRuntimeId,
    kind: &str,
) -> bool {
    liquid_props_of(registry, snapshot, runtime_id)
        .is_some_and(|(_, f, d)| f.kind.as_ref() == kind && d == 0)
}

/// Pure single-step decision for a fluid block at `(pos, target_layer)`.
/// Never recurses and never takes chunk write locks.
pub fn fluid_step_decision<V: FluidWorldView>(
    world_id: &MinecraftWorldId,
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
    target_layer: u8,
) -> FluidStepPlan {
    let mut plan = fluid_step_decision_impl(
        world_id,
        view,
        registry,
        snapshot,
        flags_table,
        pos,
        target_layer,
    );
    attach_fluid_destroy_break_contexts(&mut plan, registry, snapshot, flags_table);
    plan
}

/// 给"冲毁 `sc:fluid_reaction` 目标"的写入补上破坏上下文。
///
/// Attaches a break context to writes that destroy an `sc:fluid_reaction` target.
///
/// 破坏上下文决定 `facts.rs` 是否把这次写入当成"方块被破坏"来结算：
/// - `drop_loot: false`（下界传送门）：保持 `None`，不结算掉落、不出破坏粒子；
/// - `drop_loot: true`（火把等）：补一个空手、非创造的上下文，掉落表照常结算。
///
/// The break context decides whether `facts.rs` settles this write as a block break:
/// - `drop_loot: false` (Nether portal): stays `None`, no loot and no break particle;
/// - `drop_loot: true` (torches, ...): an empty-hand non-creative context settles the
///   loot table as usual.
///
/// 统一在这里补，而不是在每个 `plan.writes.push` 点重复判断：写入的"前态"就是
/// `expectation.state`，与流体种类无关地覆盖所有扩散路径（向下、水平、混合）。
///
/// Doing it once here instead of at every `plan.writes.push` site covers every spread
/// path (downward, horizontal, mixing) uniformly: a write's previous state is exactly
/// `expectation.state`.
fn attach_fluid_destroy_break_contexts(
    plan: &mut FluidStepPlan,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
) {
    for write in &mut plan.writes {
        if write.change.layer != 0 || write.break_context.is_some() {
            continue;
        }
        let incoming_kind = registry
            .by_runtime_id(write.change.state)
            .and_then(|id| snapshot.fluid_of(id.0))
            .map(|fluid| fluid.kind.as_ref());
        // 只有"写入的确实是流体"才算冲毁；非流体写入（如混流固化成石头）
        // 不携带破坏上下文，避免误结算掉落。
        let Some(incoming_kind) = incoming_kind else {
            continue;
        };
        let Some(reaction) = fluid_destroy_reaction(
            registry,
            snapshot,
            flags_table,
            write.expectation.state,
            Some(incoming_kind),
        ) else {
            continue;
        };
        if reaction.drop_loot {
            write.break_context = Some(sc_block::write::BlockBreakContext {
                hand: sc_block::mining_drops::HandSnapshot {
                    item: None,
                    efficiency_level: 0,
                    fortune_level: 0,
                },
                creative: false,
                initial_damage: 0,
            });
        }
    }
}

fn fluid_step_decision_impl<V: FluidWorldView>(
    world_id: &MinecraftWorldId,
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
    target_layer: u8,
) -> FluidStepPlan {
    let mut plan = FluidStepPlan::default();
    let Some(ef) = effective_fluid_at(view, registry, snapshot, flags_table, pos) else {
        return plan;
    };
    if ef.layer != target_layer {
        return plan;
    }

    let (min_y, max_y) = view.vertical_bounds();
    if pos.y < min_y || pos.y > max_y {
        return plan;
    }

    // Check fluid mixing first; if self hardened, stop further spread from this cell.
    if try_mix_decision(world_id, view, registry, snapshot, flags_table, pos, &ef, &mut plan) {
        return plan;
    }

    let fast_lava = view.capabilities().lava_fast_flow;
    let (_, step_decay) = ef.fluid.effective_flow_params(fast_lava);
    let air = view.air_runtime_id();

    let mut active_depth = ef.depth;
    let active_runtime = ef.runtime_id;
    let mut active_state_id = ef.state_id;
    let active_fluid = ef.fluid;

    // Recompute non-source depth on Layer 0. (Layer 1 waterlogging is always an explicit source
    // placed by bucket/worldgen/placement and never spontaneously decays.)
    if ef.layer == 0 && active_depth > 0 {
        let above = BlockPosition::new(pos.x, pos.y + 1, pos.z);
        let has_above_same =
            same_fluid_at(view, registry, snapshot, flags_table, above, &active_fluid.kind)
                .is_some();

        let (min_neighbor, source_count) = horizontal_feeders(
            view,
            registry,
            snapshot,
            flags_table,
            pos,
            &active_fluid.kind,
        );

        let below_pos = BlockPosition::new(pos.x, pos.y - 1, pos.z);
        let below_supports_source = view.cached_cell(below_pos).is_some_and(|below_cell| {
            !can_flow_into_l0(
                registry,
                snapshot,
                flags_table,
                air,
                below_cell.layer0,
                None,
            ) || effective_fluid_at(view, registry, snapshot, flags_table, below_pos).is_some_and(
                |below_ef| {
                    below_ef.fluid.kind.as_ref() == active_fluid.kind.as_ref()
                        && below_ef.depth == 0
                },
            )
        });

        let target_depth: Option<u8> = if active_fluid.source_neighbors > 0
            && source_count >= active_fluid.source_neighbors
            && below_supports_source
        {
            Some(0)
        } else if has_above_same {
            Some(8)
        } else {
            let ideal = if min_neighbor == u8::MAX {
                None
            } else {
                let d = min_neighbor.saturating_add(step_decay);
                (d <= 7).then_some(d)
            };

            if (active_depth & 0x8) != 0 {
                // Falling fluid whose top source disappeared clears top-down cleanly, or adopts
                // horizontal supply if present.
                ideal
            } else {
                match ideal {
                    Some(d) if d <= active_depth => Some(d),
                    _ => {
                        // Monotonic gradual recede (`+step_decay` per tick_rate until > 7 -> air).
                        let next_d = active_depth.saturating_add(step_decay);
                        (next_d <= 7).then_some(next_d)
                    }
                }
            }
        };

        match target_depth {
            None => {
                plan.writes.push(PlannedBlockWrite {
                    change: BlockChange {
                        world_id: world_id.clone(),
                        position: pos,
                        layer: 0,
                        state: air,
                        cause: BlockChangeCause::Plugin,
                        flags: update_flags::DEFAULT,
                    },
                    expectation: BlockExpectation {
                        state: ef.runtime_id,
                        incarnation: ef.cell.incarnation,
                        generation: ef.cell.generation,
                    },
                break_context: None,
                });
                return plan;
            }
            Some(new_d) if new_d != active_depth => {
                if let Some(new_rt) = liquid_runtime_for_depth(
                    registry,
                    snapshot,
                    active_state_id,
                    active_fluid,
                    new_d,
                ) {
                    if new_rt != active_runtime {
                        plan.writes.push(PlannedBlockWrite {
                            change: BlockChange {
                                world_id: world_id.clone(),
                                position: pos,
                                layer: 0,
                                state: new_rt,
                                cause: BlockChangeCause::Plugin,
                                flags: update_flags::DEFAULT,
                            },
                            expectation: BlockExpectation {
                                state: ef.runtime_id,
                                incarnation: ef.cell.incarnation,
                                generation: ef.cell.generation,
                            },
                        break_context: None,
                        });
                        // Defer outward propagation from this cell until the depth change commits on the next step
                        // (Wait: if drying `new_d > active_depth`, don't push water into new neighbors!).
                        if new_d > active_depth && new_d != 8 {
                            return plan;
                        }
                        active_depth = new_d;
                        if let Some(st) = registry.by_runtime_id(new_rt) {
                            active_state_id = st;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Spread downward first (`-Y`).
    let below = BlockPosition::new(pos.x, pos.y - 1, pos.z);
    let mut blocked_below = true;
    if below.y >= min_y {
        if let Some(below_cell) = view.cached_cell(below) {
            let can_enter_below = can_flow_into_l0(
                registry,
                snapshot,
                flags_table,
                air,
                below_cell.layer0,
                Some(&active_fluid.kind),
            );
            if can_enter_below {
                let already_same_fluid =
                    liquid_props_of(registry, snapshot, below_cell.layer0)
                        .filter(|(_, f, _)| f.kind.as_ref() == active_fluid.kind.as_ref());
                match already_same_fluid {
                    Some((_, _, below_d)) if below_d == 0 => {
                        // Flowing into a true source lake/pool: does not overwrite source,
                        // and treats the lake surface as a floor to spread outward on top.
                        blocked_below = true;
                    }
                    Some((_, _, below_d)) if (below_d & 0x8) != 0 => {
                        blocked_below = false;
                    }
                    _ => {
                        if let Some(fall_rt) = liquid_runtime_for_depth(
                            registry,
                            snapshot,
                            active_state_id,
                            active_fluid,
                            8,
                        ) {
                            if below_cell.layer0 != fall_rt {
                                plan.writes.push(PlannedBlockWrite {
                                    change: BlockChange {
                                        world_id: world_id.clone(),
                                        position: below,
                                        layer: 0,
                                        state: fall_rt,
                                        cause: BlockChangeCause::Plugin,
                                        flags: update_flags::DEFAULT,
                                    },
                                    expectation: BlockExpectation {
                                        state: below_cell.layer0,
                                        incarnation: below_cell.incarnation,
                                        generation: below_cell.generation,
                                    },
                                break_context: None,
                                });
                            }
                        }
                        blocked_below = false;
                    }
                }
            }
        }
    }

    // Spread horizontally only when resting on solid/source below (not falling through air).
    if !blocked_below {
        return plan;
    }

    let eff_decay = if (active_depth & 0x8) != 0 {
        0
    } else {
        active_depth
    };
    let out_depth = eff_decay.saturating_add(step_decay);
    if out_depth > 7 {
        return plan;
    }

    let dirs = optimal_flow_directions(view, registry, snapshot, flags_table, pos, active_fluid);
    for (dx, dz) in dirs {
        if dx == 0 && dz == 0 {
            continue;
        }
        let npos = BlockPosition::new(pos.x + dx, pos.y, pos.z + dz);
        let Some(ncell) = view.cached_cell(npos) else {
            continue;
        };
        if !can_flow_into_l0(
            registry,
            snapshot,
            flags_table,
            air,
            ncell.layer0,
            Some(&active_fluid.kind),
        ) {
            continue;
        }
        if let Some((_, same_f, cur_d)) = liquid_props_of(registry, snapshot, ncell.layer0) {
            if same_f.kind.as_ref() == active_fluid.kind.as_ref()
                && (cur_d == 0 || (cur_d & 0x8) != 0 || cur_d <= out_depth)
            {
                continue;
            }
        }
        let Some(flow_rt) = liquid_runtime_for_depth(
            registry,
            snapshot,
            active_state_id,
            active_fluid,
            out_depth,
        ) else {
            continue;
        };
        if flow_rt != ncell.layer0 {
            plan.writes.push(PlannedBlockWrite {
                change: BlockChange {
                    world_id: world_id.clone(),
                    position: npos,
                    layer: 0,
                    state: flow_rt,
                    cause: BlockChangeCause::Plugin,
                    flags: update_flags::DEFAULT,
                },
                expectation: BlockExpectation {
                    state: ncell.layer0,
                    incarnation: ncell.incarnation,
                    generation: ncell.generation,
                },
            break_context: None,
            });
        }
    }

    plan
}

/// Computes normalized horizontal current velocity vector `[vx, vy, vz]` acting on an entity/drop
/// immersed at `pos` (checking both Layer 0 and waterlogged Layer 1 fluids).
pub fn flow_velocity_at<V: FluidWorldView>(
    view: &V,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    pos: BlockPosition,
) -> [f32; 3] {
    let Some(center) = effective_fluid_at(view, registry, snapshot, flags_table, pos) else {
        return [0.0, 0.0, 0.0];
    };
    let center_height = fluid_fill_height(center.depth);
    let kind = center.fluid.kind.as_ref();
    let air = view.air_runtime_id();

    let mut vx = 0.0f32;
    let mut vy = 0.0f32;
    let mut vz = 0.0f32;

    for (dx, _, dz) in HORIZONTAL_OFFSETS {
        let npos = BlockPosition::new(pos.x + dx, pos.y, pos.z + dz);
        if let Some(nb) = same_fluid_at(view, registry, snapshot, flags_table, npos, kind) {
            let nb_height = fluid_fill_height(nb.depth);
            let diff = nb_height - center_height;
            vx += dx as f32 * (-diff);
            vz += dz as f32 * (-diff);
        } else if view.cached_cell(npos).is_some_and(|c| {
            can_flow_into_l0(registry, snapshot, flags_table, air, c.layer0, Some(kind))
        }) {
            let nbelow = BlockPosition::new(npos.x, npos.y - 1, npos.z);
            if let Some(nb) = same_fluid_at(view, registry, snapshot, flags_table, nbelow, kind) {
                let nb_height = fluid_fill_height(nb.depth);
                let diff = (nb_height - 1.0) - center_height;
                vx += dx as f32 * (-diff);
                vz += dz as f32 * (-diff);
            }
        }
    }

    if (center.depth & 0x8) != 0 {
        vy -= 0.03;
    }

    let horiz_len_sq = vx * vx + vz * vz;
    if horiz_len_sq > 1e-6 {
        let inv = 1.0 / horiz_len_sq.sqrt();
        let speed = if kind == "lava" {
            view.capabilities().lava_flow_push_strength
        } else {
            0.014
        };
        vx *= inv * speed;
        vz *= inv * speed;
    }

    [vx, vy, vz]
}

#[inline]
fn fluid_fill_height(depth: u8) -> f32 {
    let eff = if (depth & 0x8) != 0 { 0 } else { depth.min(7) };
    (8.0 - eff as f32) / 9.0
}
