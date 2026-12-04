//! 数据驱动的环境危险、火焰燃烧与细雪冰冻系统（`sc:hazard`）。
//!
//! Data-driven environmental hazard, fire-burn, and powder-snow freezing systems (`sc:hazard`).
//!
//! 本模块不硬编码任何方块或物品标识符，所有危险效果均由方块包里的 `sc:hazard`
//! 组件编译快照驱动，统一服务于玩家与生物（`MinecraftMob`）。
//! No block or item identifiers are hardcoded here; all hazard behaviors come from
//! compiled `sc:hazard` snapshots and uniformly affect both players and mobs.

use std::sync::Arc;

use parking_lot::RwLock;
use sc_block::block_json::{BlockJsonRegistry, BlockJsonSnapshot, HazardCompiled};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags};
use sc_block::write::{
    update_flags, BlockChange, BlockChangeCause, BlockChangeQueue, BlockExpectation,
};
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_entity::motion::{Aabb, PhysicsBody, Transform};
use sc_entity::MinecraftEntityId;
use sc_packloader::block::component::HazardTrigger;
use sc_packloader::entity::component::FireImmune;
use sc_packloader::entity::MinecraftMob;
use sc_utils::game::client::MinecraftClient;
use sc_world::block_dictionary::air_runtime_id;
use sc_world::chunk::{BlockRuntimeId, ChunkPosition};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::ChunkKey;
use sc_world::world::MinecraftWorld;

use crate::damage::apply::{apply_damage, DamageCause, Dead, HurtCooldown};
use crate::movement::is_player_sneaking;
use crate::net::{
    IntentPublisher, NetworkOutbox, PendingConnectionFaults, PlaySound, SoundCue, SyncFreezing,
    SyncOnFire,
};

// 冻结调参集中在 `crate::config::vitals`；原路径通过 `pub use` 保留。
// Freezing tuning lives in `crate::config::vitals`; the old paths are
// preserved through `pub use`.
pub use crate::config::vitals::{DEFAULT_MAX_FREEZE_TICKS, DEFAULT_THAW_RATE};
use crate::config::vitals::FREEZE_SYNC_STEP;

/// 实体持续着火状态（玩家与生物共用）。
///
/// Per-entity ongoing fire state (shared across players and living mobs).
#[derive(Component, Clone, Debug, Default)]
pub struct OnFire {
    pub inner: Arc<RwLock<OnFireData>>,
}

impl OnFire {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_on_fire(&self) -> bool {
        self.inner.read().was_on_fire
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OnFireData {
    pub fire_ticks: u32,
    pub was_on_fire: bool,
    pub burn_damage: f32,
    pub burn_interval_ticks: u16,
    pub burn_elapsed_ticks: u16,
}

impl Default for OnFireData {
    fn default() -> Self {
        Self {
            fire_ticks: 0,
            was_on_fire: false,
            burn_damage: 1.0,
            burn_interval_ticks: 20,
            burn_elapsed_ticks: 0,
        }
    }
}

/// 实体细雪冰冻状态（玩家与生物共用）。
///
/// Per-entity powder-snow freezing state (shared across players and living mobs).
#[derive(Component, Clone, Debug)]
pub struct Freezing {
    pub inner: Arc<RwLock<FreezingData>>,
}

impl Default for Freezing {
    fn default() -> Self {
        Self {
            inner: Arc::new(RwLock::new(FreezingData::default())),
        }
    }
}

impl Freezing {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn strength(&self) -> f32 {
        let data = self.inner.read();
        let max = data.max_ticks.max(1) as f32;
        (data.freeze_ticks as f32 / max).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FreezingData {
    pub freeze_ticks: u16,
    pub damage_ticks: u16,
    pub thaw_rate: u16,
    pub max_ticks: u16,
    pub last_synced_strength: f32,
}

impl Default for FreezingData {
    fn default() -> Self {
        Self {
            freeze_ticks: 0,
            damage_ticks: 0,
            thaw_rate: DEFAULT_THAW_RATE,
            max_ticks: DEFAULT_MAX_FREEZE_TICKS,
            last_synced_strength: 0.0,
        }
    }
}

/// 实体一次碰撞扫描命中到的危险方块快照与写回预期。
#[derive(Clone, Debug)]
pub(crate) struct HazardContact {
    pub pos: BlockPosition,
    pub layer: u8,
    pub expectation: BlockExpectation,
    pub hazard: HazardCompiled,
}

#[inline]
fn interval_overlaps(a0: f32, a1: f32, b0: f32, b1: f32) -> bool {
    if a0 < a1 {
        a0 < b1 && a1 > b0
    } else {
        a0 >= b0 && a0 < b1
    }
}

#[inline]
fn inset_range(min: f32, max: f32, inset: f32) -> (f32, f32) {
    let lo = min + inset;
    let hi = max - inset;
    if lo < hi {
        (lo, hi)
    } else {
        let c = 0.5 * (min + max);
        (c, c)
    }
}

/// 判断实体世界坐标 AABB 是否与单位方块 `(bx, by, bz)` 的触发模式相交。
pub(crate) fn trigger_matches_entity(
    trigger: HazardTrigger,
    aabb_inset: f32,
    entity_aabb: &Aabb,
    bx: i32,
    by: i32,
    bz: i32,
) -> bool {
    let x0 = bx as f32;
    let x1 = x0 + 1.0;
    let y0 = by as f32;
    let y1 = y0 + 1.0;
    let z0 = bz as f32;
    let z1 = z0 + 1.0;

    match trigger {
        HazardTrigger::Inside => {
            let (ax0, ax1) = inset_range(entity_aabb.min_x, entity_aabb.max_x, aabb_inset);
            let (ay0, ay1) = inset_range(entity_aabb.min_y, entity_aabb.max_y, aabb_inset);
            let (az0, az1) = inset_range(entity_aabb.min_z, entity_aabb.max_z, aabb_inset);
            interval_overlaps(ax0, ax1, x0, x1)
                && interval_overlaps(ay0, ay1, y0, y1)
                && interval_overlaps(az0, az1, z0, z1)
        }
        HazardTrigger::Touch => {
            let ax0 = entity_aabb.min_x - aabb_inset;
            let ax1 = entity_aabb.max_x + aabb_inset;
            let ay0 = entity_aabb.min_y - aabb_inset;
            let ay1 = entity_aabb.max_y + aabb_inset;
            let az0 = entity_aabb.min_z - aabb_inset;
            let az1 = entity_aabb.max_z + aabb_inset;
            interval_overlaps(ax0, ax1, x0, x1)
                && interval_overlaps(ay0, ay1, y0, y1)
                && interval_overlaps(az0, az1, z0, z1)
        }
        HazardTrigger::StandOn => {
            let xz_inset = aabb_inset.max(0.001);
            let (ax0, ax1) = inset_range(entity_aabb.min_x, entity_aabb.max_x, xz_inset);
            let (az0, az1) = inset_range(entity_aabb.min_z, entity_aabb.max_z, xz_inset);
            entity_aabb.min_y >= y1 - 0.1
                && entity_aabb.min_y <= y1 + 0.05
                && interval_overlaps(ax0, ax1, x0, x1)
                && interval_overlaps(az0, az1, z0, z1)
        }
    }
}

/// 在只读缓存区块上扫描 AABB 接触到的所有带 `flags::HAZARD` 标记的方块（含 Layer 0 与 Layer 1）。
///
/// Scans cached chunks for all `flags::HAZARD` blocks matching `entity_aabb` (both Layer 0 and Layer 1).
/// Releases every chunk read lock before returning.
pub(crate) fn scan_hazard_contacts(
    mc_world: &MinecraftWorld,
    state_registry: &BlockStateRegistry,
    flags_table: &BlockComponentFlags,
    snapshot: &BlockJsonSnapshot,
    entity_aabb: &Aabb,
) -> Vec<HazardContact> {
    let mut contacts = Vec::new();
    if flags_table.is_empty() {
        return contacts;
    }

    let min_bx = (entity_aabb.min_x - 0.5).floor() as i32;
    let max_bx = (entity_aabb.max_x + 0.5).floor() as i32;
    let min_by = (entity_aabb.min_y - 0.5).floor() as i32;
    let max_by = (entity_aabb.max_y + 0.5).floor() as i32;
    let min_bz = (entity_aabb.min_z - 0.5).floor() as i32;
    let max_bz = (entity_aabb.max_z + 0.5).floor() as i32;

    let min_cx = min_bx.div_euclid(16);
    let max_cx = max_bx.div_euclid(16);
    let min_cz = min_bz.div_euclid(16);
    let max_cz = max_bz.div_euclid(16);

    let dimension = mc_world.storage_dimension_id();
    let air = air_runtime_id();

    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            let key = ChunkKey::new(dimension, ChunkPosition::new(cx, cz));
            let Some(column) = mc_world.chunk_provider.cached_chunk(key) else {
                continue;
            };
            let incarnation = column.incarnation();
            let generation = column.generation();
            let chunk = column.read();

            let x_start = min_bx.max(cx * 16);
            let x_end = max_bx.min(cx * 16 + 15);
            let z_start = min_bz.max(cz * 16);
            let z_end = max_bz.min(cz * 16 + 15);

            for bx in x_start..=x_end {
                let lx = bx.rem_euclid(16) as u8;
                for bz in z_start..=z_end {
                    let lz = bz.rem_euclid(16) as u8;
                    for by in min_by..=max_by {
                        for layer in 0u8..=1 {
                            let Some(runtime_id) = chunk.block_at_layer(layer as usize, lx, by, lz)
                            else {
                                continue;
                            };
                            if runtime_id.0 == air {
                                continue;
                            }
                            let Some(dense) = state_registry.by_runtime_id(runtime_id) else {
                                continue;
                            };
                            if !flags_table.has(dense, flags::HAZARD) {
                                continue;
                            }
                            let Some(hazard) = snapshot.hazard_of(dense.0) else {
                                continue;
                            };
                            if trigger_matches_entity(
                                hazard.trigger,
                                hazard.aabb_inset,
                                entity_aabb,
                                bx,
                                by,
                                bz,
                            ) {
                                contacts.push(HazardContact {
                                    pos: BlockPosition::new(bx, by, bz),
                                    layer,
                                    expectation: BlockExpectation {
                                        state: runtime_id,
                                        incarnation,
                                        generation,
                                    },
                                    hazard: hazard.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    contacts
}

/// 清除实体身上的着火与冰冻状态并同步至客户端（死亡或重生时调用）。
///
/// Clears on-fire and freezing state on an entity and emits network resets when active.
pub fn clear_fire_and_freeze(
    world: &World,
    entity: &EntityId,
    runtime_id: u64,
    publisher: &mut IntentPublisher<'_>,
) {
    if let Some(fire) = world.get_component::<OnFire>(entity) {
        let mut data = fire.inner.write();
        let was = data.was_on_fire;
        data.fire_ticks = 0;
        data.was_on_fire = false;
        data.burn_elapsed_ticks = 0;
        drop(data);
        if was {
            publisher.publish(SyncOnFire {
                entity_id: runtime_id,
                on_fire: false,
            });
        }
    }
    if let Some(freeze) = world.get_component::<Freezing>(entity) {
        let mut data = freeze.inner.write();
        let was_synced = data.last_synced_strength != 0.0;
        data.freeze_ticks = 0;
        data.damage_ticks = 0;
        data.last_synced_strength = 0.0;
        drop(data);
        if was_synced {
            publisher.publish(SyncFreezing {
                entity_id: runtime_id,
                strength: 0.0,
            });
        }
    }
}

fn sync_freezing_if_needed(
    data: &mut FreezingData,
    runtime_id: u64,
    publisher: &mut IntentPublisher<'_>,
) {
    let max = data.max_ticks.max(1) as f32;
    let strength = (data.freeze_ticks as f32 / max).clamp(0.0, 1.0);
    let started = data.last_synced_strength == 0.0 && strength > 0.0;
    let stopped = data.last_synced_strength > 0.0 && strength == 0.0;
    let reached_full = data.last_synced_strength < 1.0 && strength >= 1.0;
    let stepped = (strength - data.last_synced_strength).abs() >= FREEZE_SYNC_STEP;

    if started || stopped || reached_full || stepped {
        data.last_synced_strength = strength;
        publisher.publish(SyncFreezing {
            entity_id: runtime_id,
            strength,
        });
    }
}

/// 对单个活体实体（玩家或 `MinecraftMob`）执行一 tick 危险方块、燃烧与冰冻推进。
pub(crate) fn tick_entity_hazard(
    world: &World,
    entity: &EntityId,
    runtime_id: u64,
    world_manager: Option<&MinecraftWorldManager>,
    state_registry: Option<&BlockStateRegistry>,
    flags_table: Option<&BlockComponentFlags>,
    snapshot: Option<&BlockJsonSnapshot>,
    publisher: &mut IntentPublisher<'_>,
    pending_block_writes: &mut Vec<(BlockChange, BlockExpectation)>,
) {
    if let Some(cooldown) = world.get_component::<HurtCooldown>(entity) {
        cooldown.tick_down();
    }

    if world.get_component::<Dead>(entity).is_some_and(|d| d.0) {
        clear_fire_and_freeze(world, entity, runtime_id, publisher);
        return;
    }

    let (is_creative, is_spectator) = world
        .get_component::<MinecraftClient>(entity)
        .map(|client| {
            let data = client.data.read();
            (data.gamemode.is_creative(), data.gamemode.is_spectator())
        })
        .unwrap_or((false, false));
    if is_spectator {
        clear_fire_and_freeze(world, entity, runtime_id, publisher);
        return;
    }
    let is_fire_immune = world.get_component::<FireImmune>(entity).is_some();
    let is_sneaking = is_player_sneaking(world, entity);

    let (world_id, pos, entity_aabb) = match (
        world.get_component::<MinecraftWorldId>(entity),
        world.get_component::<Transform>(entity),
        world.get_component::<PhysicsBody>(entity),
    ) {
        (Some(wid), Some(tf), Some(body)) => {
            let p = tf.inner.read().position;
            let aabb = body.aabb.at(p.x, p.y, p.z);
            ((*wid).clone(), p, aabb)
        }
        _ => return,
    };

    let contacts = match (world_manager, state_registry, flags_table, snapshot) {
        (Some(mgr), Some(reg), Some(ft), Some(snap)) => {
            if let Some(mc_world) = mgr.get_world(&world_id) {
                scan_hazard_contacts(&mc_world, reg, ft, snap, &entity_aabb)
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    };

    let has_extinguish = contacts.iter().any(|c| c.hazard.extinguish_fire);
    let mut extinguished_this_tick = false;
    if has_extinguish {
        if let Some(fire) = world.get_component::<OnFire>(entity) {
            let mut data = fire.inner.write();
            if data.fire_ticks > 0 || data.was_on_fire {
                let notify = data.was_on_fire;
                data.fire_ticks = 0;
                data.was_on_fire = false;
                data.burn_elapsed_ticks = 0;
                drop(data);
                extinguished_this_tick = true;
                if notify {
                    publisher.publish(SyncOnFire {
                        entity_id: runtime_id,
                        on_fire: false,
                    });
                }
                if !is_creative {
                    publisher.publish(PlaySound {
                        world_id: world_id.clone(),
                        cue: SoundCue::Fizz,
                        data: 0,
                        x: pos.x,
                        y: pos.y,
                        z: pos.z,
                    });
                    let air = BlockRuntimeId(air_runtime_id());
                    for c in &contacts {
                        if c.hazard.extinguish_fire && c.hazard.extinguish_destroys_block {
                            pending_block_writes.push((
                                BlockChange {
                                    world_id: world_id.clone(),
                                    position: c.pos,
                                    layer: c.layer,
                                    state: air,
                                    cause: BlockChangeCause::Plugin,
                                    flags: update_flags::DEFAULT,
                                },
                                c.expectation,
                            ));
                        }
                    }
                }
            }
        }
    }

    // 1. Existing burning countdown & periodic FireTick burn damage (non-creative, non-fire-immune).
    let mut fire_damage_this_tick: Option<(f32, bool)> = None;
    if !extinguished_this_tick && !is_creative {
        if let Some(fire) = world.get_component::<OnFire>(entity) {
            let mut data = fire.inner.write();
            if is_fire_immune {
                let notify = data.was_on_fire;
                data.fire_ticks = 0;
                data.was_on_fire = false;
                data.burn_elapsed_ticks = 0;
                drop(data);
                if notify {
                    publisher.publish(SyncOnFire {
                        entity_id: runtime_id,
                        on_fire: false,
                    });
                }
            } else if data.fire_ticks > 0 {
                data.fire_ticks -= 1;
                data.burn_elapsed_ticks += 1;
                if data.burn_elapsed_ticks >= data.burn_interval_ticks.max(1) {
                    data.burn_elapsed_ticks = 0;
                    fire_damage_this_tick = Some((data.burn_damage, data.fire_ticks == 0));
                }
                let expired = data.fire_ticks == 0;
                drop(data);
                if let Some((burn_dmg, _)) = fire_damage_this_tick {
                    if let Some(settled) = apply_damage(
                        world,
                        entity,
                        runtime_id,
                        burn_dmg,
                        DamageCause::FireTick,
                        publisher,
                    ) {
                        if settled.fatal {
                            clear_fire_and_freeze(world, entity, runtime_id, publisher);
                            return;
                        }
                    }
                }
                if expired {
                    // Only clear visual flag if no fresh ignite overrides it immediately below.
                    if let Some(fire) = world.get_component::<OnFire>(entity) {
                        let mut d = fire.inner.write();
                        if d.fire_ticks == 0 && d.was_on_fire {
                            d.was_on_fire = false;
                            drop(d);
                            publisher.publish(SyncOnFire {
                                entity_id: runtime_id,
                                on_fire: false,
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Apply fresh ignition from any overlapping ignite hazard.
    //    Creative displays on-fire animation while inside ignite hazards, and clears immediately upon exit.
    let best_ignite = if !extinguished_this_tick && !is_fire_immune {
        contacts
            .iter()
            .filter_map(|c| c.hazard.ignite)
            .max_by_key(|ign| ign.ticks)
    } else {
        None
    };

    let mut ignited_this_tick = false;
    if let Some(ign) = best_ignite {
        ignited_this_tick = true;
        let target_ticks = if is_creative { 1 } else { ign.ticks };
        if let Some(fire) = world.get_component::<OnFire>(entity) {
            let mut data = fire.inner.write();
            data.fire_ticks = if is_creative {
                target_ticks
            } else {
                data.fire_ticks.max(target_ticks)
            };
            data.burn_damage = ign.burn_damage;
            data.burn_interval_ticks = ign.burn_interval_ticks.max(1);
            let notify = !data.was_on_fire && data.fire_ticks > 0;
            if notify {
                data.was_on_fire = true;
                data.burn_elapsed_ticks = 0;
            }
            drop(data);
            if notify {
                publisher.publish(SyncOnFire {
                    entity_id: runtime_id,
                    on_fire: true,
                });
            }
        } else {
            let fire = OnFire {
                inner: Arc::new(RwLock::new(OnFireData {
                    fire_ticks: target_ticks,
                    was_on_fire: target_ticks > 0,
                    burn_damage: ign.burn_damage,
                    burn_interval_ticks: ign.burn_interval_ticks.max(1),
                    burn_elapsed_ticks: 0,
                })),
            };
            world.add_component(entity, fire);
            if target_ticks > 0 {
                publisher.publish(SyncOnFire {
                    entity_id: runtime_id,
                    on_fire: true,
                });
            }
        }
    } else if is_creative && !extinguished_this_tick {
        if let Some(fire) = world.get_component::<OnFire>(entity) {
            let mut data = fire.inner.write();
            if data.fire_ticks > 0 || data.was_on_fire {
                let notify = data.was_on_fire;
                data.fire_ticks = 0;
                data.was_on_fire = false;
                data.burn_elapsed_ticks = 0;
                drop(data);
                if notify {
                    publisher.publish(SyncOnFire {
                        entity_id: runtime_id,
                        on_fire: false,
                    });
                }
            }
        }
    }

    // 3. Apply highest contact damage (lava / fire / magma / etc.).
    let best_damage = contacts
        .iter()
        .filter_map(|c| c.hazard.damage)
        .filter(|dmg| !(dmg.bypass_if_sneaking && is_sneaking))
        .max_by(|a, b| {
            a.amount
                .partial_cmp(&b.amount)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    if let Some(dmg) = best_damage {
        if let Some(settled) = apply_damage(
            world,
            entity,
            runtime_id,
            dmg.amount,
            dmg.cause.into(),
            publisher,
        ) {
            if settled.fatal {
                clear_fire_and_freeze(world, entity, runtime_id, publisher);
                return;
            }
        }
    }

    // 4. Powder-snow freezing accumulation / thaw / freeze damage.
    //    Creative accumulates freezing overlay while inside and clears immediately upon exit (no damage).
    let still_on_fire = world
        .get_component::<OnFire>(entity)
        .is_some_and(|f| f.inner.read().fire_ticks > 0);
    let freeze_cfg = if !extinguished_this_tick && !ignited_this_tick && !still_on_fire {
        contacts
            .iter()
            .filter_map(|c| c.hazard.freeze)
            .max_by_key(|f| f.accumulate_per_tick)
    } else {
        None
    };

    if ignited_this_tick || still_on_fire {
        if let Some(freeze) = world.get_component::<Freezing>(entity) {
            let mut data = freeze.inner.write();
            if data.freeze_ticks > 0 || data.last_synced_strength != 0.0 {
                data.freeze_ticks = 0;
                data.damage_ticks = 0;
                sync_freezing_if_needed(&mut data, runtime_id, publisher);
            }
        }
    } else if let Some(cfg) = freeze_cfg {
        let mut freeze_dmg: Option<f32> = None;
        if let Some(freeze) = world.get_component::<Freezing>(entity) {
            let mut data = freeze.inner.write();
            data.max_ticks = cfg.max_ticks.max(1);
            data.thaw_rate = cfg.thaw_per_tick.max(1);
            data.freeze_ticks = data
                .freeze_ticks
                .saturating_add(cfg.accumulate_per_tick)
                .min(data.max_ticks);
            if !is_creative && data.freeze_ticks >= data.max_ticks {
                data.damage_ticks = data.damage_ticks.saturating_add(1);
                if data.damage_ticks >= cfg.damage_interval_ticks.max(1) {
                    data.damage_ticks = 0;
                    freeze_dmg = Some(cfg.damage);
                }
            } else {
                data.damage_ticks = 0;
            }
            sync_freezing_if_needed(&mut data, runtime_id, publisher);
        } else {
            let max_ticks = cfg.max_ticks.max(1);
            let mut data = FreezingData {
                freeze_ticks: cfg.accumulate_per_tick.min(max_ticks),
                damage_ticks: 0,
                thaw_rate: cfg.thaw_per_tick.max(1),
                max_ticks,
                last_synced_strength: 0.0,
            };
            sync_freezing_if_needed(&mut data, runtime_id, publisher);
            world.add_component(
                entity,
                Freezing {
                    inner: Arc::new(RwLock::new(data)),
                },
            );
        }
        if let Some(amount) = freeze_dmg {
            if let Some(settled) = apply_damage(
                world,
                entity,
                runtime_id,
                amount,
                DamageCause::Freeze,
                publisher,
            ) {
                if settled.fatal {
                    clear_fire_and_freeze(world, entity, runtime_id, publisher);
                    return;
                }
            }
        }
    } else if let Some(freeze) = world.get_component::<Freezing>(entity) {
        let mut data = freeze.inner.write();
        if data.freeze_ticks > 0 || data.last_synced_strength != 0.0 {
            if is_creative {
                data.freeze_ticks = 0;
            } else {
                let thaw = data.thaw_rate.max(1);
                data.freeze_ticks = data.freeze_ticks.saturating_sub(thaw);
            }
            data.damage_ticks = 0;
            sync_freezing_if_needed(&mut data, runtime_id, publisher);
        }
    }
}

/// 每 tick 环境危险、着火与冰冻系统（运行于 `Update`，服务所有玩家与 `MinecraftMob`）。
///
/// Per-tick hazard, fire burn, and freezing system running in `Update` for both players and mobs.
pub fn hazard_and_fire_tick(world: World, mut outbox: ResMut<NetworkOutbox>) {
    let mut local_changes = BlockChangeQueue::default();
    {
        let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
        let mut publisher = IntentPublisher::new(&mut outbox)
            .with_world(&world)
            .maybe_with_faults(faults.as_deref_mut());
        hazard_and_fire_tick_in_region(&world, None, &mut local_changes, &mut publisher);
    }
    if !local_changes.is_empty() {
        let pending = local_changes.drain();
        if let Some(mut queue) = world.get_resource_mut::<BlockChangeQueue>() {
            for entry in pending {
                queue.push_pending(entry);
            }
        }
    }
}

/// 供 `BoundedRegionScheduler` 与兼容模式复用的区域过滤版危险、着火与冰冻系统。
pub fn hazard_and_fire_tick_in_region(
    world: &World,
    region: Option<crate::region::RegionId>,
    changes: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
) {
    let world_manager = world.get_resource::<MinecraftWorldManager>();
    let state_registry = world.get_resource::<BlockStateRegistry>();
    let json_registry = world.get_resource::<BlockJsonRegistry>();
    let flags_table = world.get_resource::<BlockComponentFlags>();
    let snapshot_arc = json_registry.as_ref().and_then(|r| r.get());

    let entities = crate::region::entities_in_region::<MinecraftEntityId>(world, region);
    let mut pending_block_writes: Vec<(BlockChange, BlockExpectation)> = Vec::new();

    for entity in entities {
        let is_player = world.get_component::<MinecraftClient>(&entity).is_some();
        let is_mob = world.get_component::<MinecraftMob>(&entity).is_some();
        if !is_player && !is_mob {
            continue;
        }
        let Some(actor) = world.get_component::<MinecraftEntityId>(&entity) else {
            continue;
        };
        tick_entity_hazard(
            world,
            &entity,
            actor.0,
            world_manager.as_deref(),
            state_registry.as_deref(),
            flags_table.as_deref(),
            snapshot_arc.as_deref(),
            publisher,
            &mut pending_block_writes,
        );
    }

    for (change, expectation) in pending_block_writes {
        let _ = changes.try_push_with_expectation(change, expectation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movement::PlayerActionState;
    use crate::net::NetworkIntent;
    use sc_block::block_json::compile_bundle;
    use sc_ecs::system::{IntoSystem, System};
    use sc_entity::motion::{Position, Rotation};
    use sc_item::PlayerInventory;
    use sc_packloader::block::{
        fingerprint_bundle, parse_block_file, BlockBundleBudgets, BlockJsonBundle,
    };
    use sc_packloader::definitions::attribute::{EntityAttribute, EntityAttributes};
    use sc_utils::game::difficulty::Difficulty;
    use sc_utils::game::gamerules::{GameRule, GameRuleType, GameRuleValue};
    use sc_utils::world::client_data::MinecraftClientData;
    use sc_utils::world::data::MinecraftWorldData;
    use sc_utils::world::r#type::WorldType;
    use sc_world::chunk::ChunkPosition;
    use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
    use std::collections::{BTreeMap, HashMap};

    fn health_attrs(hp: f32) -> EntityAttributes {
        let mut map = HashMap::new();
        map.insert(
            EntityAttributes::MAX_HEALTH.to_string(),
            EntityAttribute {
                min_value: 0.0,
                max_value: 20.0,
                default_min_value: 0.0,
                default_max_value: 20.0,
                default_value: 20.0,
                current_value: hp,
                should_send: true,
            },
        );
        EntityAttributes::from_map(map)
    }

    fn hazard_test_world() -> (World, MinecraftWorldId, Arc<BlockJsonSnapshot>) {
        let air = (
            "blocks/minecraft/air.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:air", "states": {}},
                    "components": {
                        "sc:replaceable": true,
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]}
                    },
                    "sc:protocol_runtime_ids": [0]
                }
            }"#,
        );
        let stone = (
            "blocks/minecraft/stone.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:stone", "states": {}},
                    "components": {
                        "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]}
                    },
                    "sc:protocol_runtime_ids": [1]
                }
            }"#,
        );
        let lava = (
            "blocks/minecraft/lava.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:lava", "states": {}},
                    "components": {
                        "sc:replaceable": true,
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:hazard": {
                            "trigger": "inside",
                            "aabb_inset": 0.001,
                            "damage": {"amount": 4.0, "cause": "lava", "interval_ticks": 10},
                            "ignite": {"ticks": 300, "burn_damage": 1.0, "burn_interval_ticks": 20},
                            "destroy_items": true
                        }
                    },
                    "sc:protocol_runtime_ids": [2]
                }
            }"#,
        );
        let fire = (
            "blocks/minecraft/fire.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:fire", "states": {}},
                    "components": {
                        "sc:replaceable": true,
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:hazard": {
                            "trigger": "inside",
                            "aabb_inset": 0.001,
                            "damage": {"amount": 1.0, "cause": "fire", "interval_ticks": 10},
                            "ignite": {"ticks": 160, "burn_damage": 1.0, "burn_interval_ticks": 20},
                            "destroy_items": true
                        }
                    },
                    "sc:protocol_runtime_ids": [3]
                }
            }"#,
        );
        let soul_fire = (
            "blocks/minecraft/soul_fire.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:soul_fire", "states": {}},
                    "components": {
                        "sc:replaceable": true,
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:hazard": {
                            "trigger": "inside",
                            "aabb_inset": 0.001,
                            "damage": {"amount": 2.0, "cause": "fire", "interval_ticks": 10},
                            "ignite": {"ticks": 160, "burn_damage": 1.0, "burn_interval_ticks": 20},
                            "destroy_items": true
                        }
                    },
                    "sc:protocol_runtime_ids": [4]
                }
            }"#,
        );
        let water = (
            "blocks/minecraft/water.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:water", "states": {}},
                    "components": {
                        "sc:replaceable": true,
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:hazard": {"trigger": "inside", "aabb_inset": 0.001, "extinguish_fire": true}
                    },
                    "sc:protocol_runtime_ids": [5]
                }
            }"#,
        );
        let powder_snow = (
            "blocks/minecraft/powder_snow.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:powder_snow", "states": {}},
                    "components": {
                        "minecraft:collision_box": {"enabled": false, "origin": [0, 0, 0], "size": [0, 0, 0]},
                        "sc:hazard": {
                            "trigger": "inside",
                            "aabb_inset": 0.001,
                            "freeze": {
                                "max_ticks": 140,
                                "accumulate_per_tick": 1,
                                "thaw_per_tick": 2,
                                "damage": 1.0,
                                "damage_interval_ticks": 40
                            },
                            "extinguish_fire": true,
                            "extinguish_destroys_block": true
                        }
                    },
                    "sc:protocol_runtime_ids": [6]
                }
            }"#,
        );
        let magma = (
            "blocks/minecraft/magma.json",
            r#"{
                "format_version": "1.10.0",
                "minecraft:block": {
                    "description": {"identifier": "minecraft:magma", "states": {}},
                    "components": {
                        "minecraft:collision_box": {"origin": [-8, 0, -8], "size": [16, 16, 16]},
                        "sc:hazard": {
                            "trigger": "stand_on",
                            "aabb_inset": 0.001,
                            "damage": {
                                "amount": 1.0,
                                "cause": "magma",
                                "interval_ticks": 10,
                                "bypass_if_sneaking": true
                            }
                        }
                    },
                    "sc:protocol_runtime_ids": [7]
                }
            }"#,
        );

        let raws = [
            air,
            stone,
            lava,
            fire,
            soul_fire,
            water,
            powder_snow,
            magma,
        ];
        let mut refs: Vec<(&str, &[u8])> = raws.iter().map(|(p, b)| (*p, b.as_bytes())).collect();
        refs.sort_by(|a, b| a.0.cmp(b.0));
        let files = refs
            .iter()
            .map(|(p, b)| parse_block_file("test", p, b).expect("valid block"))
            .collect();
        let bundle = BlockJsonBundle {
            schema_version: 1,
            network_id_mode: "hashed".to_string(),
            fingerprint: fingerprint_bundle(&refs, "hashed"),
            files,
            loot_tables: BTreeMap::new(),
        };
        let (snapshot, _) =
            compile_bundle(&bundle, "test", &BlockBundleBudgets::default(), &|_| None, &|_| true)
                .expect("compile hazard fixture");
        let snapshot_arc = Arc::new(snapshot);
        let state_registry = BlockStateRegistry::from_block_snapshot(&snapshot_arc);
        let mut flags_table = BlockComponentFlags::default();
        flags_table.build_from_snapshot(&snapshot_arc);
        let json_registry = BlockJsonRegistry::new();
        json_registry.publish(snapshot_arc.clone());

        let world = World::new();
        world.insert_resource(state_registry);
        world.insert_resource(flags_table);
        world.insert_resource(json_registry);
        world.insert_resource(NetworkOutbox::default());
        world.insert_resource(PendingConnectionFaults::default());
        world.insert_resource(BlockChangeQueue::default());

        let mut manager = MinecraftWorldManager::new();
        let mut data = MinecraftWorldData::default();
        data.world_type = Some(WorldType::Overworld);
        data.difficulty = Difficulty::Normal;
        let provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
        let world_id = manager.push_world(
            WorldType::Overworld,
            MinecraftWorld::new(
                MinecraftWorldId::random(),
                "hazard-test".into(),
                std::path::PathBuf::new(),
                data,
                provider,
            ),
        );
        let mc_world = manager.get_world(&world_id).unwrap();
        let _ = mc_world
            .chunk_provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319);
        world.insert_resource(manager);
        (world, world_id, snapshot_arc)
    }

    fn state_hash(snap: &BlockJsonSnapshot, name: &str) -> BlockRuntimeId {
        let def = snap
            .type_by_identifier(name)
            .expect("block identifier registered");
        BlockRuntimeId(snap.state(def.default_state).expect("state").hash)
    }

    fn spawn_player(
        world: &World,
        world_id: &MinecraftWorldId,
        runtime_id: u64,
        pos: Position,
    ) -> EntityId {
        let entity = world.spawn(sc_utils::components::DisplayName("player".to_string()));
        world.add_component(&entity, MinecraftEntityId(runtime_id));
        world.add_component(&entity, world_id.clone());
        world.add_component(&entity, health_attrs(20.0));
        world.add_component(&entity, PlayerInventory::new(36));
        world.add_component(&entity, Transform::new(pos, Rotation::default()));
        world.add_component(&entity, PhysicsBody::player());
        let client = MinecraftClient::new(entity, world.clone(), MinecraftClientData::default());
        world.add_component(&entity, client);
        entity
    }

    fn spawn_mob(
        world: &World,
        world_id: &MinecraftWorldId,
        runtime_id: u64,
        pos: Position,
        fire_immune: bool,
    ) -> EntityId {
        let entity = world.spawn(sc_utils::components::DisplayName("mob".to_string()));
        world.add_component(&entity, MinecraftEntityId(runtime_id));
        world.add_component(&entity, world_id.clone());
        world.add_component(&entity, health_attrs(20.0));
        world.add_component(&entity, Transform::new(pos, Rotation::default()));
        world.add_component(&entity, PhysicsBody::default());
        world.add_component(&entity, MinecraftMob);
        if fire_immune {
            world.add_component(&entity, FireImmune {});
        }
        entity
    }

    fn run_hazard_tick(world: &World) -> Vec<NetworkIntent> {
        let mut sys = IntoSystem::into_system(hazard_and_fire_tick);
        sys.run(world);
        world
            .get_resource_mut::<NetworkOutbox>()
            .unwrap()
            .drain()
    }

    fn set_block(
        world: &World,
        world_id: &MinecraftWorldId,
        bx: i32,
        by: i32,
        bz: i32,
        layer: usize,
        id: BlockRuntimeId,
    ) {
        let mgr = world.get_resource::<MinecraftWorldManager>().unwrap();
        let mc_world = mgr.get_world(world_id).unwrap();
        let key = ChunkKey::new(0, ChunkPosition::from_world(bx, bz));
        let col = mc_world.chunk_provider.cached_chunk(key).unwrap();
        col.write()
            .set_block_at(layer, bx.rem_euclid(16) as u8, by, bz.rem_euclid(16) as u8, id);
    }

    fn hp(world: &World, e: &EntityId) -> f32 {
        world
            .get_component::<EntityAttributes>(e)
            .unwrap()
            .get(EntityAttributes::MAX_HEALTH)
            .unwrap()
            .current_value
    }

    #[test]
    fn lava_damages_ignites_and_respects_hurt_cooldown_and_water_extinguish() {
        let (world, world_id, reg) = hazard_test_world();
        let lava = state_hash(&reg, "minecraft:lava");
        let air = state_hash(&reg, "minecraft:air");
        let water = state_hash(&reg, "minecraft:water");
        set_block(&world, &world_id, 2, 64, 2, 0, lava);

        let player = spawn_player(&world, &world_id, 10, Position::new(2.5, 64.0, 2.5));
        let intents = run_hazard_tick(&world);
        assert_eq!(hp(&world, &player), 16.0, "lava deals 4.0 first tick");
        assert!(world.get_component::<OnFire>(&player).unwrap().is_on_fire());
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::SyncOnFire(SyncOnFire {
                entity_id: 10,
                on_fire: true
            })
        )));

        // Within 10-tick HurtCooldown, no additional 4.0 hit applies.
        for _ in 0..9 {
            let _ = run_hazard_tick(&world);
            assert_eq!(hp(&world, &player), 16.0);
        }
        // 11th tick (cooldown reached 0) deals another 4.0.
        let _ = run_hazard_tick(&world);
        assert_eq!(hp(&world, &player), 12.0);

        // Move into waterlogged stone (layer 1 water): must extinguish and play Fizz.
        set_block(&world, &world_id, 2, 64, 2, 0, air);
        set_block(&world, &world_id, 2, 64, 2, 1, water);
        let intents = run_hazard_tick(&world);
        assert!(!world.get_component::<OnFire>(&player).unwrap().is_on_fire());
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::SyncOnFire(SyncOnFire {
                entity_id: 10,
                on_fire: false
            })
        )));
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::PlaySound(PlaySound {
                cue: SoundCue::Fizz,
                ..
            })
        )));
    }

    #[test]
    fn soul_fire_vs_fire_and_continuous_burn_ticks() {
        let (world, world_id, reg) = hazard_test_world();
        let soul_fire = state_hash(&reg, "minecraft:soul_fire");
        let air = state_hash(&reg, "minecraft:air");
        set_block(&world, &world_id, 1, 64, 1, 0, soul_fire);

        let player = spawn_player(&world, &world_id, 11, Position::new(1.5, 64.0, 1.5));
        let _ = run_hazard_tick(&world);
        assert_eq!(hp(&world, &player), 18.0, "soul fire deals 2.0");
        assert!(world.get_component::<OnFire>(&player).unwrap().is_on_fire());

        // Step out of soul fire; burn continues cleanly for 160 ticks dealing 1.0 every 20 ticks.
        set_block(&world, &world_id, 1, 64, 1, 0, air);
        for _ in 0..20 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(hp(&world, &player), 17.0, "first FireTick damage at tick 20");
    }

    #[test]
    fn mobs_respect_fire_immune_and_die_cleanly_in_lava() {
        let (world, world_id, reg) = hazard_test_world();
        let lava = state_hash(&reg, "minecraft:lava");
        set_block(&world, &world_id, 3, 64, 3, 0, lava);

        let blaze = spawn_mob(&world, &world_id, 21, Position::new(3.5, 64.0, 3.5), true);
        let zombie = spawn_mob(&world, &world_id, 22, Position::new(3.5, 64.0, 3.5), false);

        for tick in 0..50 {
            let _ = run_hazard_tick(&world);
            assert_eq!(hp(&world, &blaze), 20.0, "fire immune mob never hurt at tick {tick}");
            assert!(
                !world
                    .get_component::<OnFire>(&blaze)
                    .is_some_and(|f| f.is_on_fire()),
                "fire immune mob never catches fire"
            );
        }
        assert!(world.get_component::<Dead>(&zombie).is_some_and(|d| d.0));
        assert!(world
            .get_component::<crate::entity::DespawnAfter>(&zombie)
            .is_some());
        assert!(!world.get_component::<OnFire>(&zombie).unwrap().is_on_fire());
    }

    #[test]
    fn creative_and_gamerule_gates_block_damage() {
        let (world, world_id, reg) = hazard_test_world();
        let lava = state_hash(&reg, "minecraft:lava");
        set_block(&world, &world_id, 4, 64, 4, 0, lava);

        // Gamerule FireDamage = false blocks lava damage.
        {
            let mut mgr = world.get_resource_mut::<MinecraftWorldManager>().unwrap();
            let mc_world = mgr.get_world_mut(&world_id).unwrap();
            mc_world.world_data.gamerules.change(
                GameRule::FireDamage,
                GameRuleValue::new(GameRuleType::Bool(false)),
            );
        }
        let mob = spawn_mob(&world, &world_id, 31, Position::new(4.5, 64.0, 4.5), false);
        let _ = run_hazard_tick(&world);
        assert_eq!(hp(&world, &mob), 20.0);

        // Creative player takes no damage, shows on-fire while inside lava, and clears immediately on exit.
        let air = state_hash(&reg, "minecraft:air");
        let creative = spawn_player(&world, &world_id, 32, Position::new(4.5, 64.0, 4.5));
        world
            .get_component::<MinecraftClient>(&creative)
            .unwrap()
            .data
            .write()
            .gamemode = sc_utils::game::gamemode::Gamemode::Creative;
        let intents = run_hazard_tick(&world);
        assert_eq!(hp(&world, &creative), 20.0);
        assert!(
            world.get_component::<OnFire>(&creative).unwrap().is_on_fire(),
            "creative player shows fire animation inside lava"
        );
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::SyncOnFire(SyncOnFire {
                entity_id: 32,
                on_fire: true
            })
        )));

        // Exiting lava clears Creative on-fire animation immediately (on the very next tick).
        set_block(&world, &world_id, 4, 64, 4, 0, air);
        let intents = run_hazard_tick(&world);
        assert!(
            !world.get_component::<OnFire>(&creative).unwrap().is_on_fire(),
            "creative fire clears immediately on leaving lava"
        );
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::SyncOnFire(SyncOnFire {
                entity_id: 32,
                on_fire: false
            })
        )));
    }

    #[test]
    fn creative_powder_snow_shows_freezing_inside_and_clears_immediately_on_exit() {
        let (world, world_id, reg) = hazard_test_world();
        let snow = state_hash(&reg, "minecraft:powder_snow");
        let air = state_hash(&reg, "minecraft:air");
        set_block(&world, &world_id, 5, 64, 5, 0, snow);

        let creative = spawn_player(&world, &world_id, 42, Position::new(5.5, 64.0, 5.5));
        world
            .get_component::<MinecraftClient>(&creative)
            .unwrap()
            .data
            .write()
            .gamemode = sc_utils::game::gamemode::Gamemode::Creative;

        for _ in 0..140 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(hp(&world, &creative), 20.0, "creative takes no freeze damage");
        assert_eq!(
            world.get_component::<Freezing>(&creative).unwrap().strength(),
            1.0,
            "creative shows freezing inside powder snow"
        );
        // Even after reaching max_ticks, 40+ more ticks deal zero damage.
        for _ in 0..45 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(hp(&world, &creative), 20.0);

        // Exiting powder snow clears freezing immediately in 1 tick (not 2x slow thaw).
        set_block(&world, &world_id, 5, 64, 5, 0, air);
        let intents = run_hazard_tick(&world);
        assert_eq!(
            world.get_component::<Freezing>(&creative).unwrap().strength(),
            0.0,
            "creative freeze clears immediately on exit"
        );
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::SyncFreezing(SyncFreezing {
                entity_id: 42,
                strength
            }) if *strength == 0.0
        )));
        // Block was not melted by Creative exit.
        assert!(world.get_resource::<BlockChangeQueue>().unwrap().is_empty());
    }

    #[test]
    fn powder_snow_freezes_damages_thaws_and_melts_on_burning_player() {
        let (world, world_id, reg) = hazard_test_world();
        let snow = state_hash(&reg, "minecraft:powder_snow");
        let air = state_hash(&reg, "minecraft:air");
        let fire = state_hash(&reg, "minecraft:fire");
        set_block(&world, &world_id, 5, 64, 5, 0, snow);

        let player = spawn_player(&world, &world_id, 41, Position::new(5.5, 64.0, 5.5));
        for _ in 0..140 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(
            world.get_component::<Freezing>(&player).unwrap().strength(),
            1.0
        );
        assert_eq!(hp(&world, &player), 20.0);

        // Next 40 ticks at full freeze trigger 1.0 Freeze damage.
        for _ in 0..40 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(hp(&world, &player), 19.0);

        // Stepping out thaws at 2 ticks/tick -> 70 ticks back to 0.0.
        set_block(&world, &world_id, 5, 64, 5, 0, air);
        for _ in 0..70 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(
            world.get_component::<Freezing>(&player).unwrap().strength(),
            0.0
        );

        // Burning player enters powder snow: extinguishes with Fizz and queues air write!
        set_block(&world, &world_id, 5, 64, 5, 0, fire);
        let _ = run_hazard_tick(&world);
        assert!(world.get_component::<OnFire>(&player).unwrap().is_on_fire());

        set_block(&world, &world_id, 5, 64, 5, 0, snow);
        let intents = run_hazard_tick(&world);
        assert!(!world.get_component::<OnFire>(&player).unwrap().is_on_fire());
        assert!(intents.iter().any(|i| matches!(
            i,
            NetworkIntent::PlaySound(PlaySound {
                cue: SoundCue::Fizz,
                ..
            })
        )));
        let queue = world.get_resource::<BlockChangeQueue>().unwrap();
        assert_eq!(queue.len(), 1, "melted powder snow pushed to BlockChangeQueue");
    }

    #[test]
    fn magma_stand_on_damages_and_sneaking_bypasses() {
        let (world, world_id, reg) = hazard_test_world();
        let magma = state_hash(&reg, "minecraft:magma");
        set_block(&world, &world_id, 6, 63, 6, 0, magma);

        let player = spawn_player(&world, &world_id, 51, Position::new(6.5, 64.0, 6.5));
        let _ = run_hazard_tick(&world);
        assert_eq!(hp(&world, &player), 19.0, "standing on magma deals 1.0");

        // Wait out HurtCooldown, then crouch -> no damage!
        world.add_component(&player, PlayerActionState::default());
        {
            let state = world.get_component::<PlayerActionState>(&player).unwrap();
            state.inner.write().sneaking = true;
        }
        for _ in 0..15 {
            let _ = run_hazard_tick(&world);
        }
        assert_eq!(hp(&world, &player), 19.0, "sneaking bypasses magma damage");
    }
}
