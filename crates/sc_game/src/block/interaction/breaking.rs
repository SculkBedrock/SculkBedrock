//! Commit-break path (`STOP_BREAK` / creative destroy validation + enqueue).
//!
//! Moved verbatim from `interaction.rs` (P4 split); shared types and helpers
//! live in [`super`] and are re-exported there so existing paths keep compiling.

use super::*;
use log::{info, warn};
use sc_block::write::{
    update_flags, BlockBreakContext, BlockChange, BlockChangeCause, BlockChangeQueue,
};
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use std::time::Instant;
use crate::net::NetworkOutbox;

/// STOP_BREAK / CREATIVE_DESTROY: validate, then enqueue air (branch A).
///
/// Survival (`require_breaking_state=true`): beyond BreakingState position match, the
/// authoritative server timer must cover the block JSON mining duration. Clients always submit 1-3 ticks
/// early (network half-trip plus tick quantization): remaining time inside [`BREAK_EARLY_TOLERANCE_TICKS`]
/// counts as on time and lands directly (no rollback, or every break would flash once);
/// out-of-tolerance still rolls back and keeps timing (anti-instabreak).
/// Creative (`false`): break immediately, ignoring hardness (stock creative breaks bedrock).
pub fn handle_break_block(
    world: World,
    mut reader: EventReader<BreakBlockRequest>,
    mut queue: ResMut<BlockChangeQueue>,
    mut outbox: ResMut<NetworkOutbox>,
) {
    for request in reader.read() {
        break_block(&world, request, &mut queue, &mut outbox);
    }
}

pub(super) fn break_block(
    world: &World,
    request: &BreakBlockRequest,
    queue: &mut BlockChangeQueue,
    outbox: &mut NetworkOutbox,
) {
    info!(
        "[interaction] BreakBlockRequest: pos={} face={} require_state={}",
        request.position, request.face, request.require_breaking_state
    );

    let creative = is_creative(world, &request.entity);

    // Survival: validate the BreakingState match (reject forged STOP_BREAK).
    // Creative never uses BreakingState (START_BREAK breaks immediately).
    if request.require_breaking_state && !creative {
        let state = world
            .get_component::<BreakingState>(&request.entity)
            .map(|state| state.as_ref().clone());
        if state
            .as_ref()
            .map(|state| state.position == Some(request.position))
            != Some(true)
        {
            // Trailing STOPs after completion (state cleared, block already air) are normal packets;
            // let them through silently; only real mismatches roll back single blocks. Column refresh would flicker.
            let moved_on = world
                .get_resource::<MinecraftWorldManager>()
                .and_then(|manager| {
                    world
                        .get_component::<MinecraftWorldId>(&request.entity)
                        .and_then(|world_id| block_at(&manager, &world_id, &request.position))
                });
            if moved_on.is_some_and(|state| {
                state.0 != sc_world::block_dictionary::air_runtime_id()
            }) {
                warn!(
                    "[interaction] BreakBlockRequest BreakingState 不匹配，单块回滚: pos={}",
                    request.position
                );
                revert_single_block(world, outbox, &request.entity, request.position);
            }
            return;
        }
        if let Some(state) = state.as_ref() {
            if !state.complete_at(Instant::now()) {
                let now = Instant::now();
                if state.elapsed_at(now) + BREAK_EARLY_TOLERANCE_TICKS
                    >= state.required_ticks.max(1)
                {
                    // In-tolerance early submits (measured always 1-3 ticks early) count as on time;
                    // fall into the enqueue path below, no rollback (rollback flashes the client).
                    log::debug!(
                        "[interaction] early submit inside tolerance (need {} ticks, have {} ticks): pos={}",
                        state.required_ticks,
                        state.elapsed_at(now),
                        request.position
                    );
                } else {
                    // Genuinely early (cheating-level): keep timing, ghost air rolls back single-block.
                    // Log at debug (normal races are common); column refresh would flicker.
                    log::debug!(
                        "[interaction] 客户端提前提交破坏（需 {} tick，已 {} tick），继续计时: pos={}",
                        state.required_ticks,
                        state.elapsed_at(now),
                        request.position
                    );
                    revert_single_block(world, outbox, &request.entity, request.position);
                    return;
                }
            }
        }
        if let Some(position) = state.and_then(|state| state.position) {
            emit_break_progress(
                world,
                outbox,
                &request.entity,
                crate::net::BlockBreakProgressCue::Stop,
                position,
                0,
            );
        }
        // Clear BreakingState after commit.
        // Removed after the final target/tool validation below.
    }

    // Distance check.
    if !in_reach(world, &request.entity, &request.position) {
        warn!(
            "[interaction] BreakBlockRequest 超出交互距离，单块回滚: pos={}",
            request.position
        );
        revert_single_block(world, outbox, &request.entity, request.position);
        return;
    }

    let Some(world_id) = world.get_component::<MinecraftWorldId>(&request.entity) else {
        return;
    };
    let target = world
        .get_resource::<MinecraftWorldManager>()
        .and_then(|manager| block_snapshot(&manager, &world_id, &request.position));
    let Some(target) = target else {
        cancel_break(world, &request.entity, outbox);
        correct_predicted_break(world, &request.entity, request.position);
        return;
    };
    if target.state.0 == sc_world::block_dictionary::air_runtime_id() {
        if world.get_component::<BreakingState>(&request.entity).is_some() {
            cancel_break(world, &request.entity, outbox);
        }
        return;
    }
    let hand = hand_snapshot(world, &request.entity);
    if creative {
        if !can_destroy_in_creative(world, &request.entity) {
            revert_single_block(world, outbox, &request.entity, request.position);
            return;
        }
        if queue.has_pending_break_at(&world_id, request.position) {
            return;
        }
    }
    if request.require_breaking_state && !creative {
        let valid = world
            .get_component::<BreakingState>(&request.entity)
            .is_some_and(|state| {
                same_mining_target(
                    &state,
                    request.position,
                    &world_id,
                    mining_context_epoch(world, &request.entity),
                    target,
                    &hand,
                ) && state.creative == creative
            });
        if !valid {
            cancel_break(world, &request.entity, outbox);
            // Target/tool/epoch changed: roll back single-block to current authority (blind spots auto-upgrade to column).
            revert_single_block(world, outbox, &request.entity, request.position);
            return;
        }
    } else if !creative {
        // Creative wire actions never bypass survival timing.
        revert_single_block(world, outbox, &request.entity, request.position);
        return;
    }
    let initial_damage = world
        .get_component::<sc_item::PlayerInventory>(&request.entity)
        .and_then(|inv| inv.get(inv.selected_slot() as usize))
        .map(|s| s.damage)
        .unwrap_or(0);
    let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
    // 逐级破坏：`break_behavior = decrement_one`（海龟蛋）在非创造模式下只掉一级，
    // 最后一级才变空气。其它策略一律直接变空气。
    //
    // Per-layer breaking: `decrement_one` (turtle eggs) drops one layer per hit in
    // survival and only the last layer turns into air.
    let decremented = if creative {
        None
    } else {
        world
            .get_resource::<BlockStateRegistry>()
            .zip(world.get_resource::<BlockJsonRegistry>())
            .and_then(|(reg, jreg)| {
                let snapshot = jreg.get()?;
                let dense = reg.by_runtime_id(target.state)?;
                let slot = snapshot.stackable_of(dense.0)?;
                if slot.rule.break_behavior
                    != sc_packloader::block::StackBreakBehavior::DecrementOne
                {
                    return None;
                }
                sc_block::stackable::stackable_step(&reg, &snapshot, target.state, -1)
            })
    };
    let broken_result = decremented.unwrap_or(air);
    let l1_fluid = world
        .get_resource::<MinecraftWorldManager>()
        .and_then(|manager| block_snapshot_layer(&manager, &world_id, &request.position, 1))
        .filter(|l1| {
            l1.state != air
                && world
                    .get_resource::<BlockStateRegistry>()
                    .zip(world.get_resource::<BlockJsonRegistry>())
                    .is_some_and(|(reg, jreg)| {
                        jreg.get().is_some_and(|snap| {
                            crate::block::update::fluid::liquid_props_of(&reg, &snap, l1.state)
                                .is_some()
                        })
                    })
        });
    let break_ctx = BlockBreakContext {
        hand,
        creative,
        initial_damage,
    };
    let admitted = if let Some(l1) = l1_fluid {
        // Breaking a waterlogged block promotes Layer 1 fluid to Layer 0 and clears Layer 1 atomically.
        queue.try_push_paired(
            BlockChange {
                world_id: world_id.as_ref().clone(),
                position: request.position,
                layer: 0,
                state: l1.state,
                cause: BlockChangeCause::Player(request.entity),
                flags: update_flags::DEFAULT,
            },
            target,
            sc_block::write::CompanionLayerChange {
                layer: 1,
                state: air,
                expected_state: Some(l1.state),
                flags: update_flags::NETWORK,
            },
            Some(break_ctx),
        )
    } else {
        queue.try_push_break(
            BlockChange {
                world_id: world_id.as_ref().clone(),
                position: request.position,
                layer: 0,
                state: broken_result,
                cause: BlockChangeCause::Player(request.entity),
                flags: update_flags::DEFAULT,
            },
            target,
            break_ctx,
        )
    };
    world.remove_component::<BreakingState>(&request.entity);
    if admitted.is_none() {
        // Queue full: the break never landed but the client may show air; single-block rollback.
        revert_single_block(world, outbox, &request.entity, request.position);
        return;
    }

    // 破坏带 `sc:plant.column_state` 的柱状植物后，按组件配置恢复锚点同类方块状态（如海带新顶随机年龄、大垂滴叶恢复叶头）。
    if let (Some(manager), Some(reg), Some(jreg)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
    ) {
        if let Some(snap) = jreg.get() {
            let tick = world
                .get_resource::<sc_block::update::BlockTickClock>()
                .map(|c| c.tick)
                .unwrap_or(0);
            if let Some(anchor_write) = crate::block::update::plant::plan_plant_anchor_on_break(
                &world_id,
                &reg,
                &snap,
                request.position,
                target.state,
                |apos| block_snapshot(&manager, &world_id, &apos).map(|exp| (exp.state, exp)),
                tick,
            ) {
                let _ = queue.try_push_with_expectation(anchor_write.change, anchor_write.expectation);
            }
        }
    }
}
