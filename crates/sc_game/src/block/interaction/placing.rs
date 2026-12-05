//! Block placement: face offset, item mapping, spend, reserve and reconcile.
//!
//! Moved verbatim from `interaction.rs` (P4 split); shared types and helpers
//! live in [`super`] and are re-exported there so existing paths keep compiling.

use super::*;
use crate::block::capabilities::with_block_capabilities;
use log::{info, warn};
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::write::{
    update_flags, BlockChange, BlockChangeCause, BlockChangeQueue,
    BlockChangeResult,
};
use sc_ecs::entity::EntityId;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::{Res, ResMut};
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Transform};
use sc_item::{ItemRegistry, ItemStack, PlayerInventory};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use crate::net::NetworkOutbox;

fn target_is_replaceable(
    world: &World,
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    target: &BlockPosition,
) -> bool {
    let Some(state) = block_at(manager, world_id, target) else {
        return false;
    };
    if state.0 == sc_world::block_dictionary::air_runtime_id() {
        return true;
    }
    with_block_capabilities(world, |caps| caps.is_replaceable(state))
        .flatten()
        .unwrap_or(false)
}

fn clicked_block_is_replaceable_cover(
    world: &World,
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    pos: &BlockPosition,
) -> bool {
    let Some(state) = block_at(manager, world_id, pos) else {
        return false;
    };
    with_block_capabilities(world, |caps| caps.is_replaceable_non_liquid(state))
        .flatten()
        .unwrap_or(false)
}

/// 一次成功的堆叠合并：目标格与推进后的状态。
///
/// One successful stack merge: the target cell and the advanced state.
#[derive(Clone, Copy, Debug)]
pub(super) struct StackMerge {
    /// 被叠加的格子。
    ///
    /// The cell that receives the extra layer.
    pub position: BlockPosition,
    /// 推进一级后的状态。
    ///
    /// The state after advancing one level.
    pub state: BlockRuntimeId,
}

/// 探测能否把手持方块原地堆叠到已有点击格或相邻格。
///
/// Probes whether the held block can stack onto the clicked cell or its
/// face-offset neighbour.
///
/// 顺序：先被点击格；未命中且该格规则允许时才探测偏移相邻格。全部判定来自
/// `sc:stackable` 编译列，核心层不认识任何具体方块。
///
/// Order: clicked cell first, then the face-offset neighbour when the rule allows.
/// Every decision comes from the compiled `sc:stackable` column.
///
/// - `clicked`: 被点击的格子
/// - `offset`: 点击面偏移后的相邻格
/// - `held_block`: 手持物品对应的方块运行时 id
/// - `face`: 协议面 id（0=down … 5=east）
/// - `sneaking`: 玩家是否潜行
#[allow(clippy::too_many_arguments)]
pub(super) fn try_stack_merge(
    world: &World,
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    clicked: &BlockPosition,
    offset: &BlockPosition,
    held_block: u32,
    face: u8,
    sneaking: bool,
) -> Option<StackMerge> {
    let registry = world.get_resource::<BlockStateRegistry>()?;
    let json_registry = world.get_resource::<BlockJsonRegistry>()?;
    let snapshot = json_registry.get()?;
    let held_dense = registry.by_runtime_id(BlockRuntimeId(held_block))?;
    let held_type = snapshot.state(held_dense.0)?.type_id;

    let mut allow_adjacent = true;
    for candidate in [clicked, offset] {
        if !allow_adjacent {
            break;
        }
        let state = block_at(manager, world_id, candidate)?;
        let Some(dense) = registry.by_runtime_id(state) else {
            continue;
        };
        let Some(slot) = snapshot.stackable_of(dense.0) else {
            continue;
        };
        allow_adjacent = slot.rule.check_target_adjacent;
        if !slot.can_accept || !slot.rule.allows_face(face) {
            continue;
        }
        if sneaking && !slot.rule.allow_when_sneaking {
            continue;
        }
        let type_id = snapshot.state(dense.0)?.type_id;
        let matches = match slot.rule.item_match {
            sc_packloader::block::StackItemMatch::SameBlock => type_id == held_type,
            sc_packloader::block::StackItemMatch::BlockList => {
                let Some(block_type) = snapshot.block_type(type_id) else {
                    continue;
                };
                slot.rule
                    .match_blocks
                    .iter()
                    .any(|allowed| allowed.as_ref() == block_type.identifier.as_ref())
            }
        };
        if !matches {
            continue;
        }
        let Some(next) =
            sc_block::stackable::stackable_step(&registry, &snapshot, state, 1)
        else {
            continue;
        };
        return Some(StackMerge {
            position: *candidate,
            state: next,
        });
    }
    None
}

/// 按目标状态的**实际碰撞盒**判定是否与玩家相交。
///
/// Tests the player AABB against the target state's **actual collision boxes**.
///
/// - 未声明碰撞盒 → 按整格（保守，保持旧行为）
/// - 空列表（`enabled: false`）→ 不挡人
/// - 有子碰撞盒 → 逐个相交
///
/// Undeclared → full cube (conservative, previous behaviour); empty list → never
/// blocks; otherwise every sub-box is tested.
pub(super) fn target_intersects_player_shaped(
    world: &World,
    entity: &EntityId,
    target: &BlockPosition,
    state: BlockRuntimeId,
) -> bool {
    let Some(transform) = world.get_component::<Transform>(entity) else {
        return false;
    };
    let physics = world
        .get_component::<PhysicsBody>(entity)
        .map(|body| body.as_ref().clone())
        .unwrap_or_else(PhysicsBody::player);
    let pos = { transform.read().position };
    let player_aabb = physics.aabb.at(pos.x, pos.y, pos.z);

    let boxes = world
        .get_resource::<BlockStateRegistry>()
        .zip(world.get_resource::<BlockJsonRegistry>())
        .and_then(|(registry, json_registry)| {
            let snapshot = json_registry.get()?;
            let dense = registry.by_runtime_id(state)?;
            snapshot.collision_of(dense.0).map(|list| list.to_vec())
        });

    match boxes {
        Some(list) if list.is_empty() => false,
        Some(list) => list.iter().any(|b| {
            // 碰撞盒以 1/16 为单位、相对方块中心（x/z）与底面（y）。
            // Boxes are in 16ths, relative to the block centre in x/z and its base in y.
            let block_aabb = sc_entity::motion::Aabb {
                min_x: target.x as f32 + b[0] / 16.0,
                min_y: target.y as f32 + b[1] / 16.0,
                min_z: target.z as f32 + b[2] / 16.0,
                max_x: target.x as f32 + (b[0] + b[3]) / 16.0,
                max_y: target.y as f32 + (b[1] + b[4]) / 16.0,
                max_z: target.z as f32 + (b[2] + b[5]) / 16.0,
            };
            player_aabb.intersects(&block_aabb)
        }),
        None => target_intersects_player(world, entity, target),
    }
}

pub(super) fn target_intersects_player(world: &World, entity: &EntityId, target: &BlockPosition) -> bool {
    let Some(transform) = world.get_component::<Transform>(entity) else {
        return false;
    };
    let physics = world
        .get_component::<PhysicsBody>(entity)
        .map(|body| body.as_ref().clone())
        .unwrap_or_else(PhysicsBody::player);
    let pos = { transform.read().position };
    let player_aabb = physics.aabb.at(pos.x, pos.y, pos.z);
    let block_aabb = sc_entity::motion::Aabb {
        min_x: target.x as f32,
        min_y: target.y as f32,
        min_z: target.z as f32,
        max_x: target.x as f32 + 1.0,
        max_y: target.y as f32 + 1.0,
        max_z: target.z as f32 + 1.0,
    };
    player_aabb.intersects(&block_aabb)
}

/// 尝试与目标方块交互（如打开箱子、工作台、熔炉等容器/操作台）。
///
/// 若成功触发交互或条件不满足但已吞掉该事件，返回 `true`；
/// 若目标方块非可交互方块，返回 `false`。
///
/// Tries to interact with the target block (opening a chest, crafting table,
/// furnace or other container/workstation). Returns `true` when the
/// interaction fired or the event was consumed despite unmet conditions;
/// returns `false` when the block is not interactive.
pub fn try_interact_block(
    world: &World,
    entity: EntityId,
    position: BlockPosition,
    outbox: &mut NetworkOutbox,
) -> bool {
    if crate::inventory::chest::open_chest_container(
        world,
        entity,
        position,
        outbox,
    ) {
        return true;
    }
    if crate::inventory::crafting::open_crafting_station(
        world,
        entity,
        position,
        outbox,
    ) {
        return true;
    }
    false
}

// Placement systems.

/// Placement: face offset, item-to-block mapping (ItemRegistry), inventory spend, then enqueue (branch A).
///
/// Failure paths (item has no block / empty inventory) never enqueue;
/// inventory spend reserves one first, then enqueues; callers roll back when PostUpdate apply fails.
pub fn handle_place_block(
    world: World,
    mut reader: EventReader<PlaceBlockRequest>,
    mut queue: ResMut<BlockChangeQueue>,
    item_registry: Res<ItemRegistry>,
    mut outbox: ResMut<NetworkOutbox>,
    mut reservations: ResMut<BlockPlacementReservations>,
) {
    for request in reader.read() {
        info!(
            "[interaction] PlaceBlockRequest: click={} face={} hotbar={} item_id={}",
            request.position, request.face, request.hotbar_slot, request.item_id
        );
        // When sneaking, skip block interaction (chests/crafting tables/furnaces
        // are not opened) and place the held item against the block directly;
        // sneaking with an empty hand triggers nothing.
        let is_sneaking = crate::movement::is_player_sneaking(&world, &request.entity);
        if !is_sneaking
            && try_interact_block(&world, request.entity, request.position, &mut outbox) {
                continue;
            }
        // Empty hands cannot place (clients never predict empty-hand placement, no resync needed).
        if request.item_id == 0 {
            continue;
        }
        // Spawn eggs arrive through the same packet and the same request: the
        // item carried no block mapping, so the game domain (not the wire layer)
        // decides which semantics apply. Returns true when this branch owned the
        // request, success or not.
        if use_spawn_egg(&world, request, &mut outbox) {
            continue;
        }
        if super::use_place::use_place_block(
            &world,
            request,
            &item_registry,
            &mut queue,
            &mut outbox,
            &mut reservations,
        ) {
            continue;
        }
        if super::bucket::use_bucket(
            &world,
            request,
            &item_registry,
            &mut queue,
            &mut outbox,
            &mut reservations,
        ) {
            continue;
        }
        if crate::portal::try_use_portal_tool(
            &world,
            request,
            &item_registry,
            &mut queue,
            &mut outbox,
            &mut reservations,
        ) {
            continue;
        }
        // Item runtime id to block network runtime id (ItemRegistry version-pack driven).
        let Ok(item_runtime_id) = u16::try_from(request.item_id) else {
            warn!(
                "[interaction] invalid item runtime id {}, skipping place and resyncing",
                request.item_id
            );
            request_inventory_resync(&world, &mut outbox, &request.entity);
            continue;
        };
        let Some(block_runtime_id) = item_registry.block_runtime_id(item_runtime_id) else {
            // 非方块物品右键方块（食物/药水等）：客户端不会预测放置，回同步只会
            // 打断客户端的进食动画。交给持续使用路径（无对应使用组件时它自然忽略）。
            //
            // Non-block item clicked on a block (food, potions, ...): the client
            // predicts no placement, so a resync would only cancel its eating
            // animation. Hand it to the sustained-use path, which ignores items with
            // no use component.
            world.send_event(crate::item::StartItemUseRequest {
                entity: request.entity,
                slot: request.hotbar_slot.max(0) as u8,
                item_runtime_id,
            });
            debug!(
                "[interaction] 物品 {} 无对应方块，按持续使用处理",
                request.item_id
            );
            continue;
        };

        // Target cell = clicked replaceable cover (if clicked directly) else clicked block + face offset.
        let (dx, dy, dz) = face_offset(request.face);
        let offset_target = BlockPosition::new(
            request.position.x + dx,
            request.position.y + dy,
            request.position.z + dz,
        );
        let Some(world_id) = world.get_component::<MinecraftWorldId>(&request.entity) else {
            continue;
        };
        let Some(world_manager) = world.get_resource::<MinecraftWorldManager>() else {
            request_inventory_resync(&world, &mut outbox, &request.entity);
            continue;
        };
        // 堆叠合并探测：先被点击格，后点击面偏移的相邻格（`sc:stackable` 数据驱动）。
        // 命中时本次放置不再走"可替换/新放"路径，而是把已存在的同种方块推进一级。
        //
        // Stack-merge probe: clicked cell first, then its face-offset neighbour.
        // A hit advances the existing block one level instead of placing a new one.
        let stack_merge = try_stack_merge(
            &world,
            &world_manager,
            &world_id,
            &request.position,
            &offset_target,
            block_runtime_id,
            request.face,
            is_sneaking,
        );
        let target = match stack_merge {
            Some(merge) => merge.position,
            None => {
                if clicked_block_is_replaceable_cover(
                    &world,
                    &world_manager,
                    &world_id,
                    &request.position,
                ) {
                    request.position
                } else {
                    offset_target
                }
            }
        };

        // Distance check (target cell).
        if !in_reach(&world, &request.entity, &target) {
            warn!(
                "[interaction] PlaceBlockRequest 超出交互距离，忽略并回同步: target={}",
                target
            );
            request_inventory_resync(&world, &mut outbox, &request.entity);
            continue;
        }

        let is_stack_merge = stack_merge.is_some();
        let placed_state = match stack_merge {
            Some(merge) => merge.state,
            None => {
                if !target_is_replaceable(&world, &world_manager, &world_id, &target) {
                    warn!(
                        "[interaction] target block is not replaceable or not loaded; skipping place: target={}",
                        target
                    );
                    request_inventory_resync(&world, &mut outbox, &request.entity);
                    continue;
                }
                BlockRuntimeId(resolve_placement_state(
                    &world,
                    &request.entity,
                    block_runtime_id,
                    request.face,
                    request.click_y,
                    &target,
                ))
            }
        };
        let placed_has_no_collision = world
            .get_resource::<BlockStateRegistry>()
            .zip(world.get_resource::<sc_block::state::BlockComponentFlags>())
            .is_some_and(|(reg, flags_table)| {
                !flags_table.is_empty()
                    && reg.by_runtime_id(placed_state).is_some_and(|d| {
                        flags_table.has(d, sc_block::state::flags::NO_COLLISION)
                    })
            });
        // 用**实际碰撞盒**判定，而不是固定整格：蜡烛/雪层/海龟蛋这类子碰撞盒
        // 方块在玩家贴着站时不应被整格 AABB 误拦。
        //
        // Use the **actual collision boxes** instead of a fixed full cube so
        // sub-box blocks (candles, snow layers, turtle eggs) are not falsely
        // blocked when the player stands next to them.
        if !placed_has_no_collision
            && target_intersects_player_shaped(&world, &request.entity, &target, placed_state)
        {
            warn!(
                "[interaction] target block intersects player AABB; skipping place: target={}",
                target
            );
            request_inventory_resync(&world, &mut outbox, &request.entity);
            continue;
        }
        let Some(target_l0_exp) = block_snapshot(&world_manager, &world_id, &target) else {
            request_inventory_resync(&world, &mut outbox, &request.entity);
            continue;
        };
        let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
        let l1_exp = block_snapshot_layer(&world_manager, &world_id, &target, 1);

        let mut placed_state = placed_state;
        let mut plant_extra_writes: Vec<crate::block::update::plant::PlantWrite> = Vec::new();
        let mut plant_layer1_override: Option<Option<sc_block::write::CompanionLayerChange>> = None;
        let plant_ctx = (!is_stack_merge)
            .then(|| {
                world
                    .get_resource::<BlockStateRegistry>()
                    .zip(world.get_resource::<BlockJsonRegistry>())
            })
            .flatten()
            .and_then(|(reg, jreg)| {
                jreg.get().and_then(|snap| {
                    let has_plant =
                        crate::block::update::plant::plant_of(&reg, &snap, placed_state).is_some();
                    has_plant.then_some((reg, snap))
                })
            });
        if let Some((reg, snap)) = plant_ctx {
            let (Some(flags_table), Some(mc_world)) = (
                world.get_resource::<sc_block::state::BlockComponentFlags>(),
                world_manager.get_world(&world_id),
            ) else {
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            };
            let Some(plant) = crate::block::update::plant::plant_of(&reg, &snap, placed_state) else {
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            };
            let view = crate::block::update::CachedMinecraftWorldView::new(mc_world);
            let tick = world
                .get_resource::<sc_block::update::BlockTickClock>()
                .map(|c| c.tick)
                .unwrap_or(0);
            let env = crate::block::update::plant::PlantEnv::new(&world_id, &view, &reg, &snap, &flags_table, tick);
            let Ok(plan) = env.plan_placement(
                plant,
                placed_state,
                target,
                target_l0_exp.state,
                l1_exp.map(|e| e.state),
            ) else {
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            };
            if let Some((ext_pos, ext_state)) = plan.extra_occupied_pos {
                let ext_no_collision = !flags_table.is_empty()
                    && reg.by_runtime_id(ext_state).is_some_and(|d| {
                        flags_table.has(d, sc_block::state::flags::NO_COLLISION)
                    });
                if !ext_no_collision && target_intersects_player(&world, &request.entity, &ext_pos) {
                    request_inventory_resync(&world, &mut outbox, &request.entity);
                    continue;
                }
            }
            if target_l0_exp.state == plan.placed_state
                && plan.layer1_companion.is_none()
                && plan.extra_writes.is_empty()
            {
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            }
            placed_state = plan.placed_state;
            plant_layer1_override = Some(plan.layer1_companion);
            plant_extra_writes = plan.extra_writes;
        }

        let waterlog_companion = if let Some(override_comp) = plant_layer1_override {
            override_comp
        } else {
            let can_waterlog_placed = world
                .get_resource::<BlockStateRegistry>()
                .zip(world.get_resource::<sc_block::state::BlockComponentFlags>())
                .is_some_and(|(reg, flags_table)| {
                    !flags_table.is_empty()
                        && reg.by_runtime_id(placed_state).is_some_and(|d| {
                            flags_table.has(d, sc_block::state::flags::CAN_CONTAIN_LIQUID)
                        })
                });
            let is_waterloggable_source = |state: BlockRuntimeId| {
                world
                    .get_resource::<BlockStateRegistry>()
                    .zip(world.get_resource::<BlockJsonRegistry>())
                    .and_then(|(reg, jreg)| {
                        jreg.get().and_then(|snap| {
                            crate::block::update::fluid::liquid_props_of(&reg, &snap, state)
                                .map(|(_, f, d)| f.can_waterlog && d == 0)
                        })
                    })
                    .unwrap_or(false)
            };
            let l0_is_waterloggable_source = is_waterloggable_source(target_l0_exp.state);
            let l1_is_waterloggable_source =
                l1_exp.is_some_and(|e| is_waterloggable_source(e.state));
            if can_waterlog_placed && l0_is_waterloggable_source {
                Some(sc_block::write::CompanionLayerChange {
                    layer: 1,
                    state: target_l0_exp.state,
                    expected_state: l1_exp.map(|e| e.state),
                    flags: update_flags::DEFAULT,
                })
            } else if can_waterlog_placed && l1_is_waterloggable_source {
                None
            } else if l1_exp.is_some_and(|e| e.state != air) {
                Some(sc_block::write::CompanionLayerChange {
                    layer: 1,
                    state: air,
                    expected_state: l1_exp.map(|e| e.state),
                    flags: update_flags::DEFAULT,
                })
            } else {
                None
            }
        };

        let reservation = if is_creative(&world, &request.entity) {
            None
        } else {
            let Some(inventory) = world.get_component::<PlayerInventory>(&request.entity) else {
                warn!(
                    "[interaction] player has no inventory; skipping place: target={}",
                    target
                );
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            };
            let slot = inventory.selected_slot() as usize;
            let Some(held_item) = inventory.get(slot) else {
                warn!(
                    "[interaction] selected hotbar slot {} is invalid; skipping place: target={}",
                    slot, target
                );
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            };
            if held_item.runtime_id != item_runtime_id || held_item.is_empty() {
                warn!(
                    "[interaction] client item {} does not match server slot {} item {}; skipping place",
                    item_runtime_id,
                    slot,
                    held_item.runtime_id
                );
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            }
            let Some(reserved_item) = inventory.reserve_one(slot) else {
                warn!(
                    "[interaction] hotbar slot {} is empty; skipping place: target={}",
                    slot, target
                );
                request_inventory_resync(&world, &mut outbox, &request.entity);
                continue;
            };
            // Authoritative revision tracks inventory changes (craft transactions compare it at execution).
            crate::inventory::crafting::bump_inventory_revision(&world, &request.entity);
            Some(InventoryReservation {
                entity: request.entity,
                inventory: Some((*inventory).clone()),
                rollback: Some(ReservationKind::PlacedOne {
                    slot,
                    item: ItemStack {
                        count: 1,
                        ..reserved_item
                    },
                }),
                on_applied_effect: None,
            })
        };

        let primary_change = BlockChange {
            world_id: world_id.as_ref().clone(),
            position: target,
            layer: 0,
            state: placed_state,
            cause: BlockChangeCause::Player(request.entity),
            flags: update_flags::DEFAULT,
        };
        let pushed_id = if let Some(companion) = waterlog_companion {
            queue.try_push_paired(primary_change, target_l0_exp, companion, None)
        } else {
            queue.try_push_with_expectation(primary_change, target_l0_exp)
        };
        let Some(request_id) = pushed_id else {
            if let Some(mut res) = reservation {
                rollback_reservation(&world, &mut res, &mut outbox);
            } else {
                request_inventory_resync(&world, &mut outbox, &request.entity);
            }
            continue;
        };
        if let Some(reservation) = reservation {
            reservations.pending.insert(request_id, reservation);
        }
        for extra in plant_extra_writes {
            let _ = if let Some(companion) = extra.companion {
                queue.try_push_paired(
                    extra.change,
                    extra.expectation,
                    companion,
                    extra.break_context,
                )
            } else {
                queue.try_push_with_expectation(extra.change, extra.expectation)
            };
        }
    }
}

/// 使用刷怪蛋：校验 → 预留 1 个 → 生成 → 提交或回滚。
///
/// 返回 `true` 表示本次请求属于刷怪蛋且已由本分支处理完毕（成功或已给出反馈/回滚）。
/// 生成语义本体在 [`crate::entity::spawn_entity`]，与 `/summon` 共用同一挂点。
///
/// 失败即闭合：生成失败时把预留的蛋放回槽位并触发权威背包重同步，绝不允许
/// “客户端扣了、服务端没生成” 的漂移；创造模式不预留、不扣。
///
/// Uses a spawn egg: validate → reserve one → spawn → commit or roll back.
///
/// Returns `true` when the request was an egg and this branch owned it (success or
/// handled failure). Spawn semantics live in [`crate::entity::spawn_entity`], the
/// same entry point `/summon` uses.
///
/// Fail-closed: a failed spawn restores the reserved egg and triggers the
/// authoritative inventory resync, so "client consumed it, server spawned nothing"
/// cannot happen; creative neither reserves nor consumes.
///
/// - `world`: 根 World
/// - `request`: 物品对方块使用的请求
/// - `outbox`: 出站 intent 队列
pub(super) fn use_spawn_egg(
    world: &World,
    request: &PlaceBlockRequest,
    outbox: &mut crate::net::NetworkOutbox,
) -> bool {
    use crate::entity::{spawn_entity, yaw_towards, SpawnRequest, SpawnSource};
    use sc_entity::motion::{Position, Rotation};
    use sc_packloader::item::SpawnEggTable;
    use sc_utils::game::gamemode::Gamemode;

    // Not an egg (or no egg table): fall through to block placement untouched.
    let Some(item_runtime_id) = u16::try_from(request.item_id).ok() else {
        return false;
    };
    let Some(entity_identifier) = world
        .get_resource::<SpawnEggTable>()
        .and_then(|table| table.resolve(item_runtime_id))
    else {
        return false;
    };

    // Adventure/spectator players cannot place entities (vanilla parity with the
    // block-placement gate: this item use is a place-like action).
    let gamemode = world
        .get_component::<MinecraftClient>(&request.entity)
        .map(|client| client.data.read().gamemode)
        .unwrap_or(Gamemode::Survival);
    if gamemode.is_adventure() || gamemode.is_spectator() {
        debug!(
            "[interaction] spawn egg refused for gamemode {:?}: entity={:?}",
            gamemode, request.entity
        );
        request_inventory_resync(world, outbox, &request.entity);
        return true;
    }

    // Target cell = clicked block plus face offset, same rule as block placement.
    let (dx, dy, dz) = face_offset(request.face);
    let target = BlockPosition::new(
        request.position.x + dx,
        request.position.y + dy,
        request.position.z + dz,
    );
    if !in_reach(world, &request.entity, &target) {
        warn!("[interaction] spawn egg out of reach, ignored: target={target}");
        request_inventory_resync(world, outbox, &request.entity);
        return true;
    }
    let Some(world_id) = world.get_component::<MinecraftWorldId>(&request.entity) else {
        return true;
    };
    let player_position = world
        .get_component::<Transform>(&request.entity)
        .map(|transform| transform.read().position);
    let spawn_position = Position::new(
        target.x as f32 + 0.5,
        target.y as f32,
        target.z as f32 + 0.5,
    );
    let yaw = player_position
        .map(|from| yaw_towards(from, spawn_position))
        .unwrap_or(0.0);

    // Held-item check then reserve one egg (survival only). The client already
    // decremented locally, so a mismatch must be corrected by a resync.
    let Some(inventory) = world.get_component::<PlayerInventory>(&request.entity) else {
        return true;
    };
    let slot = inventory.selected_slot() as usize;
    let Some(held) = inventory.get(slot) else {
        request_inventory_resync(world, outbox, &request.entity);
        return true;
    };
    if held.runtime_id != item_runtime_id || held.is_empty() {
        warn!(
            "[interaction] client egg {} does not match server slot {} item {}; skipping",
            item_runtime_id, slot, held.runtime_id
        );
        request_inventory_resync(world, outbox, &request.entity);
        return true;
    }
    let reserved = if gamemode.is_creative() {
        None
    } else {
        match inventory.reserve_one(slot) {
            Some(stack) => Some(ItemStack {
                count: 1,
                ..stack
            }),
            None => {
                request_inventory_resync(world, outbox, &request.entity);
                return true;
            }
        }
    };

    let mut publisher = crate::net::IntentPublisher::new(outbox).with_world(world);
    let outcome = spawn_entity(
        world,
        &mut publisher,
        SpawnRequest {
            world_id: world_id.as_ref().clone(),
            identifier: entity_identifier.to_string(),
            position: spawn_position,
            rotation: Rotation::new(yaw, 0.0, yaw),
            velocity: Default::default(),
            name_tag: None,
            source: SpawnSource::SpawnEgg,
        },
    );
    let Err(error) = outcome else {
        if reserved.is_some() {
            crate::inventory::crafting::bump_inventory_revision(world, &request.entity);
        }
        // Success: no slot sync on purpose - the client already predicted the
        // decrement, matching the block-placement commit path.
        return true;
    };
    // Roll the reservation back so server and client agree again.
    if let Some(item) = reserved.as_ref() {
        if !inventory.restore_one(slot, item) {
            warn!("[interaction] spawn egg rollback could not merge: slot={slot}");
        }
        crate::inventory::crafting::bump_inventory_revision(world, &request.entity);
    }
    request_inventory_resync(world, outbox, &request.entity);
    warn!("[interaction] spawn egg refused: {error:?}");
    true
}

/// Placement orientation: data-driven facing from the player transform
/// (see [`crate::block::facing`]). Any missing input (no transform/registry)
/// keeps the item-mapped default state, so orientation never blocks a
/// place that used to succeed.
pub(super) fn resolve_placement_state(
    world: &World,
    entity: &EntityId,
    base_hash: u32,
    face: u8,
    click_y: f32,
    target: &BlockPosition,
) -> u32 {
    let Some(transform) = world.get_component::<Transform>(entity) else {
        return base_hash;
    };
    let data = transform.read();
    let eye_height = world
        .get_component::<PhysicsBody>(entity)
        .map(|body| body.base_offset)
        .unwrap_or(1.62);
    let Some(registry) = world.get_resource::<BlockStateRegistry>() else {
        return base_hash;
    };
    let click_frac = if click_y.is_finite() {
        Some(click_y - click_y.floor())
    } else {
        None
    };
    let clicked_face = crate::block::facing::BlockFace::from_index(face)
        .unwrap_or(crate::block::facing::BlockFace::Up);
    let ctx = crate::block::facing::PlacementContext::new(
        clicked_face,
        data.position,
        *target,
        eye_height,
        data.rotation.yaw,
        click_frac,
    );
    crate::block::facing::orient_state(&registry, base_hash, &ctx)
}

fn rollback_reservation(
    world: &World,
    reservation: &mut InventoryReservation,
    outbox: &mut NetworkOutbox,
) {
    if let (Some(inventory), Some(rollback)) = (&reservation.inventory, reservation.rollback.take()) {
        match rollback {
            ReservationKind::PlacedOne { slot, item } => {
                if !inventory.restore_one(slot, &item) {
                    warn!(
                        "[interaction] failed to merge inventory rollback: entity={:?}",
                        reservation.entity
                    );
                }
            }
            ReservationKind::SlotSnapshots(slots) => {
                for (slot, stack) in slots {
                    inventory.set(slot, stack);
                }
            }
        }
        crate::inventory::crafting::bump_inventory_revision(world, &reservation.entity);
    }
    request_inventory_resync(world, outbox, &reservation.entity);
}

/// Consume authoritative block-write results and roll back only rejected
/// inventory reservations.
pub fn resolve_block_placement_reservations(
    world: World,
    mut reader: EventReader<BlockChangeResult>,
    mut reservations: ResMut<BlockPlacementReservations>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    for result in reader.read() {
        let Some(mut reservation) = reservations.pending.remove(&result.request_id) else {
            continue;
        };
        if result.applied {
            if let Some((world_id, pos, cue, particle)) = reservation.on_applied_effect {
                let mut publisher = crate::net::IntentPublisher::new(&mut outbox).with_world(&world);
                let x = pos.x as f32 + 0.5;
                let y = pos.y as f32 + 0.5;
                let z = pos.z as f32 + 0.5;
                publisher.publish(crate::net::PlaySound {
                    world_id: world_id.clone(),
                    cue,
                    data: 0,
                    x,
                    y,
                    z,
                });
                if let Some(pcue) = particle {
                    publisher.publish(crate::net::PlayParticle {
                        world_id,
                        cue: pcue,
                        data: 0,
                        x,
                        y,
                        z,
                    });
                }
            }
            continue;
        }
        rollback_reservation(&world, &mut reservation, &mut outbox);
    }
}
