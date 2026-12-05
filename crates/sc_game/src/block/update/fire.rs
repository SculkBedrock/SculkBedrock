//! 火焰步进：读窗口、算计划、产出带期望的写入。
//!
//! Fire step: read one window, decide, and emit expectation-guarded writes.
//!
//! 设计约束（与流体/植物一致）：
//! - **读只读**：一次步进先把约 `5×8×5` 的窗口批量读入 [`CellWindow`]，之后不再拿列锁；
//! - **写只入队**：所有改动都是 [`FireWrite`]，带 `BlockExpectation`、`cause = Plugin`、
//!   `flags = DEFAULT`，由调用方投递；
//! - **确定性随机**：`SplitMix64(世界, 坐标, tick, 用途域)`，每类判定独占一个域，
//!   不使用线程随机源；
//! - **核心层不认识具体方块**：所有语义来自 `sc:flammable` / `sc:fire` / `sc:fire_base`。
//!
//! Design constraints mirror fluid/plant: read-only window reads, all mutations are
//! guarded writes pushed by the caller, deterministic per-purpose randomness, and no
//! concrete block names in the core layer.

use crate::net::{ParticleCue, SoundCue};
use sc_block::block_json::BlockJsonSnapshot;
use sc_block::fire::{FireBaseCompiled, FireCompiled, FlammableCompiled};
use sc_block::mining_drops::SplitMix64;
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags};
use sc_block::update::{BlockUpdateKind, NEIGHBOR_OFFSETS};
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockExpectation};
use sc_packloader::block::PropValue;
use sc_ecs::world::World;
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

use super::fluid::{CachedCell, CellWindow, FluidWorldView, PlannedEffect};

// ─────────────────────────────────────────────────────────────────────────────
// 确定性随机：每个判定用途一个独立域，避免不同判定共享同一条随机流
// ─────────────────────────────────────────────────────────────────────────────

const SEED_MUL_X: u64 = 0x9E37_79B9_7F4A_7C15;
const SEED_MUL_Y: u64 = 0xC2B2_AE3D_27D4_EB4F;
const SEED_MUL_Z: u64 = 0x1656_67B1_9E37_79F9;
const SEED_MUL_TICK: u64 = 0x27D4_EB2F_1656_67B1;
const SEED_MUL_DOMAIN: u64 = 0xD6E8_FEB8_6659_FD93;

/// 随机域：计划刻延迟抖动。
const ROLL_DELAY: u64 = 1;
/// 随机域：age 推进。
const ROLL_AGE: u64 = 2;
/// 随机域：六邻点燃判定。
const ROLL_BURN: u64 = 3;
/// 随机域：点燃后的"变火 / 烧毁"二次判定。
const ROLL_BURN_KIND: u64 = 4;
/// 随机域：体积蔓延判定。
const ROLL_SPREAD: u64 = 5;
/// 随机域：蔓延新火的 age。
const ROLL_SPREAD_AGE: u64 = 6;
/// 随机域：缺燃料熄火判定。
const ROLL_EXTINGUISH: u64 = 7;

// ─────────────────────────────────────────────────────────────────────────────
// 产出类型
// ─────────────────────────────────────────────────────────────────────────────

/// 一条火焰写入（带前置期望，调用方负责投递）。
///
/// One fire write (guarded by an expectation; the caller pushes it).
#[derive(Clone, Debug)]
pub struct FireWrite {
    /// 目标变更。
    ///
    /// The change to apply.
    pub change: BlockChange,
    /// 前置期望（读到的格子）。
    ///
    /// Expectation captured from the cell that was read.
    pub expectation: BlockExpectation,
}

/// 一次火焰步进的完整计划。
///
/// The full plan of one fire step.
#[derive(Clone, Debug, Default)]
pub struct FireStepPlan {
    /// 待投递的写入。
    ///
    /// Writes to push.
    pub writes: Vec<FireWrite>,
    /// 表现层提示（烟/声）。
    ///
    /// Cosmetic cues (smoke/sound).
    pub effects: Vec<PlannedEffect>,
    /// 自身重排延迟（tick）；`None` = 不再重排。
    ///
    /// Self-reschedule delay in ticks; `None` = do not reschedule.
    pub reschedule: Option<u64>,
    /// 被烧毁的方块（供玩法层消费，如 TNT 点燃）。
    ///
    /// Blocks burned away (consumed by gameplay, e.g. igniting TNT).
    pub burned: Vec<(BlockPosition, BlockRuntimeId)>,
}

impl FireStepPlan {
    /// 是否没有任何写入（调用方可用于快速跳过）。
    ///
    /// Whether the plan carries no writes at all.
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }
}

/// 方块被火焰烧毁的事件（玩法层消费：TNT、插件、统计）。
///
/// Emitted when fire burns a block away (consumed by gameplay: TNT, plugins, stats).
///
/// 核心层不认识任何具体方块：谁把"被烧"翻译成"点燃 TNT"由玩法层决定。
///
/// The core layer names no concrete block; translating "burned" into "ignite TNT"
/// is gameplay's job.
#[derive(sc_ecs::event::Event, Clone, Debug)]
pub struct BlockBurned {
    /// 所属世界。
    ///
    /// Owning world.
    pub world_id: MinecraftWorldId,
    /// 方块坐标。
    ///
    /// Block position.
    pub position: BlockPosition,
    /// 烧毁前的方块状态。
    ///
    /// Block state before it burned away.
    pub previous: BlockRuntimeId,
}

// ─────────────────────────────────────────────────────────────────────────────
// FireEnv
// ─────────────────────────────────────────────────────────────────────────────

/// 一次火焰步进的只读环境。
///
/// Read-only environment of one fire step.
pub struct FireEnv<'a, V: FluidWorldView> {
    /// 世界 id。
    ///
    /// World id.
    pub world_id: &'a MinecraftWorldId,
    /// 世界只读视图。
    ///
    /// Read-only world view.
    pub view: &'a V,
    /// 方块状态注册表。
    ///
    /// Block state registry.
    pub registry: &'a BlockStateRegistry,
    /// 方块快照（火焰/可燃/地基三列）。
    ///
    /// Block snapshot (fire/flammable/base columns).
    pub snapshot: &'a BlockJsonSnapshot,
    /// 能力位表。
    ///
    /// Capability flags.
    pub flags: &'a BlockComponentFlags,
    /// 当前 tick（随机种子的一部分）。
    ///
    /// Current tick (part of the random seed).
    pub tick: u64,
}

impl<'a, V: FluidWorldView> FireEnv<'a, V> {
    /// 构造环境。
    ///
    /// Builds the environment.
    #[allow(clippy::too_many_arguments)]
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
            registry,
            snapshot,
            flags,
            tick,
        }
    }

    // ── 列查询 ──────────────────────────────────────────────────────────────

    /// 取火焰声明。
    ///
    /// Looks up the fire declaration.
    #[inline]
    pub fn fire_of(&self, runtime_id: BlockRuntimeId) -> Option<&'a FireCompiled> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        self.snapshot.fires.get(dense.0 as usize)?.as_ref()
    }

    /// 取可燃声明。
    ///
    /// Looks up the flammability declaration.
    #[inline]
    fn flammable_of(&self, runtime_id: BlockRuntimeId) -> Option<&'a FlammableCompiled> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        self.snapshot.flammables.get(dense.0 as usize)?.as_ref()
    }

    /// 取火焰地基声明。
    ///
    /// Looks up the fire-base declaration.
    #[inline]
    fn fire_base_of(&self, runtime_id: BlockRuntimeId) -> Option<&'a FireBaseCompiled> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        self.snapshot.fire_bases.get(dense.0 as usize)?.as_ref()
    }

    /// 该状态是否为火焰方块（能力位）。
    ///
    /// Whether the state is a fire block (capability bit).
    #[inline]
    pub fn is_fire(&self, runtime_id: BlockRuntimeId) -> bool {
        self.registry
            .by_runtime_id(runtime_id)
            .is_some_and(|dense| self.flags.has(dense, flags::FIRE))
    }

    /// 该状态是否可燃（能力位）。
    ///
    /// Whether the state is flammable (capability bit).
    #[inline]
    fn is_flammable(&self, runtime_id: BlockRuntimeId) -> bool {
        self.registry
            .by_runtime_id(runtime_id)
            .is_some_and(|dense| self.flags.has(dense, flags::FLAMMABLE))
    }

    #[inline]
    fn is_air(&self, runtime_id: BlockRuntimeId) -> bool {
        runtime_id == self.view.air_runtime_id()
    }

    /// 读取状态的 `age` 属性（缺失或非整型返回 `None`）。
    ///
    /// Reads the `age` property (missing or non-integer returns `None`).
    pub fn age_of(&self, runtime_id: BlockRuntimeId) -> Option<u8> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        let state = self.snapshot.state(dense.0)?;
        let (_, value) = state.props.iter().find(|(name, _)| name == "age")?;
        match value {
            PropValue::Int(v) => u8::try_from(*v).ok(),
            PropValue::Byte(v) => u8::try_from(*v).ok(),
            PropValue::String(_) => None,
        }
    }

    /// 用同一方块的另一个 `age` 解析运行时状态。
    ///
    /// Resolves another runtime state of the same block with a different `age`.
    fn state_with_age(&self, runtime_id: BlockRuntimeId, age: u8) -> Option<BlockRuntimeId> {
        let dense = self.registry.by_runtime_id(runtime_id)?;
        let idx = self.snapshot.with_property_typed(
            dense.0,
            "age",
            PropValue::Int(i32::from(age)),
        )?;
        self.snapshot.state(idx).map(|st| BlockRuntimeId(st.hash))
    }

    /// 标识符的默认状态运行时 id。
    ///
    /// Default runtime id of an identifier.
    fn default_state_of(&self, identifier: &str) -> Option<u32> {
        self.snapshot.default_hash(identifier)
    }

    // ── 确定性随机 ──────────────────────────────────────────────────────────

    /// 在 `[0, max)` 内取确定性随机数（`max == 0` 时为 `0`）。
    ///
    /// Deterministic value in `[0, max)` (`0` when `max == 0`).
    ///
    /// - `domain`: 用途域（不同判定互不共享随机流）
    /// - `pos`: 参与混合的坐标
    /// - `max`: 上界（不含）
    fn roll(&self, domain: u64, pos: BlockPosition, max: u32) -> u32 {
        if max == 0 {
            return 0;
        }
        let world = self.world_id.world_id.as_u128();
        let seed = (world as u64)
            ^ (world >> 64) as u64
            ^ (pos.x as i64 as u64).wrapping_mul(SEED_MUL_X)
            ^ (pos.y as i64 as u64).wrapping_mul(SEED_MUL_Y)
            ^ (pos.z as i64 as u64).wrapping_mul(SEED_MUL_Z)
            ^ self.tick.wrapping_mul(SEED_MUL_TICK)
            ^ domain.wrapping_mul(SEED_MUL_DOMAIN);
        (SplitMix64::new(seed).next_u64() % u64::from(max)) as u32
    }

    // ── 计划构造 ────────────────────────────────────────────────────────────

    /// 构造一条由插件触发的单层写入。
    ///
    /// Builds one plugin-caused Layer 0 write.
    fn write(
        &self,
        pos: BlockPosition,
        state: BlockRuntimeId,
        cell: CachedCell,
    ) -> FireWrite {
        FireWrite {
            change: BlockChange {
                world_id: self.world_id.clone(),
                position: pos,
                layer: 0,
                state,
                cause: BlockChangeCause::Plugin,
                flags: update_flags::DEFAULT,
            },
            expectation: BlockExpectation {
                state: cell.layer0,
                incarnation: cell.incarnation,
                generation: cell.generation,
            },
        }
    }

    /// 下一次计划刻延迟：`base + rand(0..=jitter)`。
    ///
    /// Next scheduled delay: `base + rand(0..=jitter)`.
    fn next_delay(&self, pos: BlockPosition, fire: &FireCompiled) -> u64 {
        let jitter = self.roll(ROLL_DELAY, pos, fire.tick_jitter.saturating_add(1));
        u64::from(fire.tick_base).saturating_add(u64::from(jitter))
    }

    /// 六邻里是否有可燃方块（决定火焰能否不灭）。
    ///
    /// Whether any of the six neighbours is flammable (keeps the fire alive).
    fn has_flammable_neighbor(&self, window: &CellWindow, pos: BlockPosition) -> bool {
        NEIGHBOR_OFFSETS.iter().any(|(dx, dy, dz)| {
            let npos = BlockPosition::new(pos.x + dx, pos.y + dy, pos.z + dz);
            window
                .get(npos)
                .is_some_and(|cell| self.is_flammable(cell.layer0))
        })
    }

    /// 该格六邻中最大的 `ignite_odds`。
    ///
    /// Largest `ignite_odds` among the six neighbours.
    fn max_ignite_odds(&self, window: &CellWindow, pos: BlockPosition) -> u32 {
        let mut odds = 0u32;
        for (dx, dy, dz) in NEIGHBOR_OFFSETS {
            let npos = BlockPosition::new(pos.x + dx, pos.y + dy, pos.z + dz);
            if let Some(cell) = window.get(npos) {
                if let Some(flam) = self.flammable_of(cell.layer0) {
                    odds = odds.max(u32::from(flam.ignite_odds));
                }
            }
        }
        odds
    }

    // ── 主步进 ──────────────────────────────────────────────────────────────

    /// 计算一次火焰步进。
    ///
    /// Computes one fire step.
    ///
    /// - `pos`: 火焰坐标
    /// - `cell`: 该格读到的缓存单元（`layer0` 必须是火焰）
    /// - `kind`: 触发种类；`Neighbor` 只做站位检查
    pub fn step(
        &self,
        pos: BlockPosition,
        cell: CachedCell,
        kind: BlockUpdateKind,
    ) -> FireStepPlan {
        let mut plan = FireStepPlan::default();
        let Some(fire) = self.fire_of(cell.layer0) else {
            return plan;
        };
        let Some(age) = self.age_of(cell.layer0) else {
            return plan;
        };

        // 窗口：蔓延扫描体 ∪ 六邻（半径至少 1，y 至少覆盖 -1..=1）。
        let radius = i32::from(fire.spread_radius.max(1));
        let y_min = i32::from(fire.spread_y_min.min(-1));
        let y_max = i32::from(fire.spread_y_max.max(1));
        let window = CellWindow::build(
            self.view,
            BlockPosition::new(pos.x - radius, pos.y + y_min, pos.z - radius),
            [
                (radius * 2 + 1) as usize,
                (y_max - y_min + 1) as usize,
                (radius * 2 + 1) as usize,
            ],
        );

        // 1. 地基：普通火落在"灵魂火地基"上时转换成该种火（保留 age）。
        let base = window
            .get(BlockPosition::new(pos.x, pos.y - 1, pos.z))
            .and_then(|below| self.fire_base_of(below.layer0));
        if let Some(base) = base {
            if let Some(target) = base.fire.as_deref() {
                if let Some(target_hash) = self.default_state_of(target) {
                    if target_hash != cell.layer0.0 {
                        if let Some(converted) = self.state_with_age(BlockRuntimeId(target_hash), age)
                        {
                            plan.writes.push(self.write(pos, converted, cell));
                            plan.reschedule = Some(self.next_delay(pos, fire));
                            return plan;
                        }
                    }
                }
            }
        }

        // 2. 立足点：永燃地基、维度的永燃能力，或（允许时）邻接可燃方块。
        let sustained = base.is_some_and(|b| b.eternal)
            || self.view.capabilities().eternal_fire
            || (fire.sustain_on_flammable_neighbor
                && self.has_flammable_neighbor(&window, pos));

        // 3. 邻格通知：只做站位检查，不推进 age、不蔓延、不重排。
        if kind == BlockUpdateKind::Neighbor {
            if !sustained {
                plan.writes.push(self.write(pos, self.view.air_runtime_id(), cell));
            }
            return plan;
        }

        // 4. 缺燃料熄火：age 到顶且无立足点时 1/4 概率熄灭。
        if age >= fire.age_max && !sustained && self.roll(ROLL_EXTINGUISH, pos, 4) == 0 {
            plan.writes.push(self.write(pos, self.view.air_runtime_id(), cell));
            plan.effects.push(PlannedEffect {
                pos,
                sound: Some(SoundCue::Fizz),
                particle: Some(ParticleCue::Smoke),
            });
            return plan;
        }

        // 5. age 推进：只在值变化时写，避免无意义事实。
        let step_max = u32::from(fire.age_step_max);
        let advance = self.roll(ROLL_AGE, pos, step_max.saturating_add(1));
        let new_age = (u32::from(age) + advance).min(u32::from(fire.age_max)) as u8;
        if new_age != age {
            if let Some(next) = self.state_with_age(cell.layer0, new_age) {
                plan.writes.push(self.write(pos, next, cell));
            }
        }

        // 6. 先重排自己（调用方会在其它条目之前投递，避免被队列上限挤掉）。
        plan.reschedule = Some(self.next_delay(pos, fire));

        if !fire.spreads {
            return plan;
        }

        // 7. 烧六邻：`rand(bound) < burn_odds` 命中后，再由 `rand(age+10) < 5`
        //    决定"变火"还是"烧成空气/替换物"。
        for (dx, dy, dz) in NEIGHBOR_OFFSETS {
            let npos = BlockPosition::new(pos.x + dx, pos.y + dy, pos.z + dz);
            let Some(ncell) = window.get(npos) else {
                continue;
            };
            if self.is_air(ncell.layer0) {
                continue;
            }
            let Some(flam) = self.flammable_of(ncell.layer0) else {
                continue;
            };
            if flam.burn_odds == 0 {
                continue;
            }
            let bound = if dy == 0 {
                fire.catch_horizontal
            } else {
                fire.catch_vertical
            };
            if self.roll(ROLL_BURN, npos, bound) >= u32::from(flam.burn_odds) {
                continue;
            }
            if self.roll(ROLL_BURN_KIND, npos, u32::from(age) + 10) < 5 {
                if let Some(ignited) = self.state_with_age(cell.layer0, new_age) {
                    plan.writes.push(self.write(npos, ignited, ncell));
                }
            } else {
                let target = flam
                    .replace_with
                    .as_deref()
                    .and_then(|ident| self.default_state_of(ident))
                    .map(BlockRuntimeId)
                    .unwrap_or_else(|| self.view.air_runtime_id());
                plan.writes.push(self.write(npos, target, ncell));
                plan.burned.push((npos, ncell.layer0));
                plan.effects.push(PlannedEffect {
                    pos: npos,
                    sound: None,
                    particle: Some(ParticleCue::Smoke),
                });
            }
        }

        // 8. 体积蔓延：扫描体里的空气格按 `(odds + base_bonus) / (age + age_offset
        //    + vertical_penalty·above)` 判定；新火 age = min(age_max, age + rand(5)/4)。
        for (cpos, ccell) in window.iter() {
            let Some(ccell) = ccell else {
                continue;
            };
            if cpos == pos || !self.is_air(ccell.layer0) {
                continue;
            }
            let odds = self.max_ignite_odds(&window, cpos);
            if odds == 0 {
                continue;
            }
            let above = (cpos.y - pos.y).max(0) as u32;
            let denominator = u32::from(age)
                .saturating_add(fire.chance_age_offset)
                .saturating_add(above.saturating_mul(fire.vertical_penalty));
            if denominator == 0 {
                continue;
            }
            let chance = (odds.saturating_add(fire.chance_base_bonus) / denominator).min(100);
            if chance == 0 || self.roll(ROLL_SPREAD, cpos, 100) >= chance {
                continue;
            }
            let born_age = (u32::from(age) + self.roll(ROLL_SPREAD_AGE, cpos, 5) / 4)
                .min(u32::from(fire.age_max)) as u8;
            if let Some(ignited) = self.state_with_age(cell.layer0, born_age) {
                plan.writes.push(self.write(cpos, ignited, ccell));
            }
        }

        plan
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 区块加载唤醒
// ─────────────────────────────────────────────────────────────────────────────

/// 单 tick 最多唤醒的区块数（防止进服时一次性扫描整个视距）。
///
/// Upper bound of chunks woken per tick (avoids scanning the whole view on join).
const MAX_WAKE_CHUNKS_PER_TICK: usize = 16;

/// 唤醒账本容量上限（超出整体清空，只导致一次重扫）。
///
/// Capacity cap of the wake ledger (clearing only costs one rescan).
const WAKE_LEDGER_LIMIT: usize = 8_192;

/// 已唤醒过的区块（按列 incarnation 失效）。
///
/// Chunks already woken (invalidated by column incarnation).
///
/// 区块卸载/重启后队列里的计划刻会丢失；玩家再次看到该区块时按此账本判断是否需要
/// 重新扫描并排期，避免火焰"冻住"。
///
/// Scheduled ticks are lost when a chunk unloads or the server restarts; this ledger
/// lets the wake pass rescan a chunk the player sees again, so fire never freezes.
#[derive(sc_ecs::resource::Resource, Default)]
pub struct FireWakeLedger {
    seen: std::collections::HashMap<(MinecraftWorldId, sc_world::storage::ChunkKey), u128>,
}

impl FireWakeLedger {
    fn record(&mut self, world_id: MinecraftWorldId, key: sc_world::storage::ChunkKey, incarnation: u128) {
        if self.seen.len() >= WAKE_LEDGER_LIMIT {
            self.seen.clear();
        }
        self.seen.insert((world_id, key), incarnation);
    }
}

/// 玩家视野里新出现的区块：若子区块调色板含火焰状态，逐格扫描并排期。
///
/// For every chunk newly visible to a player: if a subchunk palette contains a fire
/// state, scan that section and schedule the fire found there.
///
/// 调色板检查是 O(调色板) 的，绝大多数区块不会命中，因此开销可以忽略。
///
/// The palette check is O(palette); the vast majority of chunks miss it entirely.
pub fn wake_fire_near_players(
    world: World,
    mut ledger: sc_ecs::params::resource::ResMut<FireWakeLedger>,
) {
    let players = crate::entity::visibility::player_views(&world);
    if players.is_empty() {
        return;
    }
    let (Some(manager), Some(registry), Some(json_reg), Some(flags_table)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<sc_block::block_json::BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
    ) else {
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        return;
    };
    let tick = world
        .get_resource::<sc_block::update::BlockTickClock>()
        .map(|clock| clock.tick)
        .unwrap_or(0);
    let (Some(mut queue), Some(mut stats)) = (
        world.get_resource_mut::<sc_block::update::BlockUpdateQueue>(),
        world.get_resource_mut::<sc_block::update::BlockUpdateStats>(),
    ) else {
        return;
    };

    let mut budget = MAX_WAKE_CHUNKS_PER_TICK;
    for view in &players {
        if budget == 0 {
            break;
        }
        let Some(mc_world) = manager.get_world(&view.world_id) else {
            continue;
        };
        for key in &view.delivered {
            if budget == 0 {
                break;
            }
            let Some(column) = mc_world.chunk_provider.cached_chunk(*key) else {
                continue;
            };
            let incarnation = column.incarnation();
            if ledger.seen.get(&(view.world_id.clone(), *key)) == Some(&incarnation) {
                continue;
            }
            ledger.record(view.world_id.clone(), *key, incarnation);
            budget -= 1;
            wake_fire_in_column(
                &view.world_id,
                &column,
                &registry,
                snapshot.as_ref(),
                &flags_table,
                tick,
                &mut queue,
                &mut stats,
            );
        }
    }
}

/// 扫描一列里的火焰并排期（每个命中状态按其 `sc:fire.tick_delay.base` 入队）。
///
/// Scans one column for fire and schedules each hit with its `sc:fire.tick_delay.base`.
#[allow(clippy::too_many_arguments)]
fn wake_fire_in_column(
    world_id: &MinecraftWorldId,
    column: &std::sync::Arc<sc_world::storage::ChunkColumn>,
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    tick: u64,
    queue: &mut sc_block::update::BlockUpdateQueue,
    stats: &mut sc_block::update::BlockUpdateStats,
) {
    let chunk = column.read();
    let base = key_origin(&chunk);
    for section in &chunk.subchunks {
        let Some(layer0) = section.layers.first() else {
            continue;
        };
        // 调色板快速过滤：整段没有火焰状态就整段跳过。
        let may_contain_fire = match layer0 {
            sc_world::chunk::PalettedBlockStorage::Single(id) => fire_delay_of(
                registry, snapshot, flags_table, *id,
            )
            .is_some(),
            sc_world::chunk::PalettedBlockStorage::Paletted { palette, .. } => palette.iter().any(|id| {
                fire_delay_of(registry, snapshot, flags_table, *id).is_some()
            }),
        };
        if !may_contain_fire {
            continue;
        }
        let y_base = i32::from(section.index.y) * 16;
        for ly in 0..16u8 {
            for lx in 0..16u8 {
                for lz in 0..16u8 {
                    let Some(state) = chunk.block_at_layer(0, lx, y_base + i32::from(ly), lz) else {
                        continue;
                    };
                    let Some(delay) =
                        fire_delay_of(registry, snapshot, flags_table, state)
                    else {
                        continue;
                    };
                    queue.enqueue_delay(
                        world_id.clone(),
                        BlockPosition::new(
                            base.0 + i32::from(lx),
                            y_base + i32::from(ly),
                            base.1 + i32::from(lz),
                        ),
                        0,
                        delay,
                        BlockUpdateKind::Scheduled,
                        0,
                        tick,
                        stats,
                    );
                }
            }
        }
    }
}

/// 该状态是火焰时的计划刻基础延迟。
///
/// Scheduled-tick base delay when the state is fire.
fn fire_delay_of(
    registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    runtime_id: BlockRuntimeId,
) -> Option<u64> {
    let dense = registry.by_runtime_id(runtime_id)?;
    if !flags_table.has(dense, flags::FIRE) {
        return None;
    }
    snapshot
        .fires
        .get(dense.0 as usize)
        .and_then(Option::as_ref)
        .map(|fire| u64::from(fire.tick_base.max(1)))
}

/// 列在世界中的最小 x/z（区块原点）。
///
/// World-space minimum x/z of the column (chunk origin).
fn key_origin(chunk: &sc_world::chunk::Chunk) -> (i32, i32) {
    (
        chunk.position.x * 16,
        chunk.position.z * 16,
    )
}
