//! Generic data-driven block placement on item use (`sc:use_place_block`), plus
//! shared slot cost / swap / durability wear / rollback helpers reused by `bucket`
//! and `portal`.

use super::placing::{resolve_placement_state, target_intersects_player};
use super::{
    block_snapshot, block_snapshot_layer, face_offset, in_reach, is_creative, runtime_id_of,
    BlockPlacementReservations, PlaceBlockRequest,
};
use crate::block::capabilities::BlockCapabilities;
use crate::block::update::fluid::{
    can_flow_into_l0, fluid_destroy_reaction, liquid_props_of, liquid_runtime_for_depth,
};
use crate::net::{
    IntentPublisher, NetworkOutbox, ParticleCue, PendingConnectionFaults,
    PendingInventoryResync, PlayParticle, PlaySound, ResyncInventory, SoundCue, SyncHeldItem,
    UpdateInventorySlot,
};
use sc_block::block_json::{BlockJsonRegistry, BlockJsonSnapshot};
use sc_block::item_wear::{wear_decision, WearCause, WearInput, WearOutcome};
use sc_block::mining_drops::SplitMix64;
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags, BlockStateId};
use sc_block::write::{
    update_flags, BlockBreakContext, BlockChange, BlockChangeCause, BlockChangeQueue,
    BlockExpectation, CompanionLayerChange,
};
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use sc_item::{DamageFacet, ItemRegistry, ItemStack, PlayerInventory};
use sc_packloader::item::{
    ItemComponentTable, UsePlaceBlock, UsePlaceCost, UsePlaceTargetMode, WearTable,
};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

/// Handles `PlaceBlockRequest` when the held item declares `sc:use_place_block`.
/// Returns `true` when this component owns the interaction (even if validation
/// rejected the placement and resynced the client).
pub(super) fn use_place_block(
    world: &World,
    request: &PlaceBlockRequest,
    item_registry: &ItemRegistry,
    queue: &mut BlockChangeQueue,
    outbox: &mut NetworkOutbox,
    reservations: &mut BlockPlacementReservations,
) -> bool {
    let Ok(item_runtime_id) = u16::try_from(request.item_id) else {
        return false;
    };
    let Some(components) = world.get_resource::<ItemComponentTable>() else {
        return false;
    };
    let Some(spec) = components.get::<UsePlaceBlock>(item_runtime_id) else {
        return false;
    };

    let creative = is_creative(world, &request.entity);
    let slot_opt = usize::try_from(request.hotbar_slot).ok();
    let sound_cue = spec.sound.as_deref().map(SoundCue::from_spec);

    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(outbox)
        .with_world(world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());

    // Priority hook: any `sc:use_place_block` placing `"minecraft:fire"` inside an
    // intact obsidian Nether portal frame ignites the full portal rectangle.
    if spec.block == "minecraft:fire"
        && spec.states.is_empty()
        && crate::portal::try_ignite_nether_portal_with_spec(
            world,
            request,
            item_runtime_id,
            &spec,
            sound_cue.clone(),
            item_registry,
            queue,
            &mut publisher,
            reservations,
        )
    {
        return true;
    }

    let (
        Some(manager),
        Some(world_id),
        Some(block_registry),
        Some(json_reg),
        Some(flags_table),
    ) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&request.entity),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
    )
    else {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    };
    let Some(snapshot) = json_reg.get() else {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    };
    let Some(mc_world) = manager.get_world(&world_id) else {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    };

    // Route fluid blocks through liquid source placement / waterlogging / evaporation.
    if let Some((fluid, default_state)) = snapshot
        .type_by_identifier(&spec.block)
        .and_then(|t| snapshot.fluid_of(t.default_state).zip(Some(t.default_state)))
    {
        place_liquid_on_use(
            world,
            request,
            item_runtime_id,
            slot_opt,
            &spec,
            sound_cue,
            creative,
            &manager,
            &world_id,
            mc_world,
            &block_registry,
            &snapshot,
            &flags_table,
            fluid,
            BlockStateId(default_state),
            item_registry,
            queue,
            &mut publisher,
            reservations,
        );
        return true;
    }

    // Standard block placement path (fire, custom blocks, etc.).
    let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
    let (dx, dy, dz) = face_offset(request.face);
    let adjacent = BlockPosition::new(
        request.position.x + dx,
        request.position.y + dy,
        request.position.z + dz,
    );

    let caps = BlockCapabilities::new(&block_registry, &flags_table);
    let can_replace = |state: BlockRuntimeId| {
        if state == air {
            return true;
        }
        caps.can_replace_with_placement(state, spec.allow_replace_liquid)
            .unwrap_or(false)
    };

    let target_pos = match spec.target {
        UsePlaceTargetMode::Auto => {
            if block_snapshot(&manager, &world_id, &request.position)
                .is_some_and(|exp| can_replace(exp.state) && exp.state != air)
            {
                request.position
            } else {
                adjacent
            }
        }
        UsePlaceTargetMode::Adjacent => adjacent,
        UsePlaceTargetMode::Clicked => request.position,
    };

    let (min_y, max_y) = mc_world.vertical_bounds();
    if target_pos.y < min_y || target_pos.y > max_y || !in_reach(world, &request.entity, &target_pos)
    {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    }

    let Some(target_exp) = block_snapshot(&manager, &world_id, &target_pos) else {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    };
    if !can_replace(target_exp.state) {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    }

    if spec.require_solid_below {
        let below = BlockPosition::new(target_pos.x, target_pos.y - 1, target_pos.z);
        let below_solid = block_snapshot(&manager, &world_id, &below).is_some_and(|exp| {
            if exp.state == air {
                return false;
            }
            caps.is_solid_non_liquid(exp.state).unwrap_or(true)
        });
        if !below_solid {
            publish_resync(world, &mut publisher, &request.entity);
            return true;
        }
    }

    let Some(base_hash) = resolve_block_hash(&block_registry, &snapshot, &spec) else {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    };
    let final_hash = if spec.states.is_empty() {
        resolve_placement_state(
            world,
            &request.entity,
            base_hash,
            request.face,
            request.click_y,
            &target_pos,
        )
    } else {
        base_hash
    };
    let final_state = BlockRuntimeId(final_hash);

    // Collidable custom blocks may not overlap the placing player's AABB.
    let is_collidable = block_registry
        .by_runtime_id(final_state)
        .is_some_and(|dense| {
            !flags_table.is_empty()
                && flags_table.has(dense, flags::SOLID)
                && !flags_table.has(dense, flags::NO_COLLISION)
        });
    if is_collidable && target_intersects_player(world, &request.entity, &target_pos) {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    }

    let Ok(cost_result) = apply_use_place_cost(
        world,
        request.entity,
        slot_opt,
        item_runtime_id,
        &spec,
        &target_pos,
        &world_id,
        creative,
        item_registry,
        &mut publisher,
    ) else {
        publish_resync(world, &mut publisher, &request.entity);
        return true;
    };
    let (reservation_inv, broke) = match cost_result {
        Some((inv, slots, broke)) => (Some((inv, slots)), broke),
        None => (None, false),
    };

    // 组件声明了专属音效时只抑制默认放置音（内部位 `SILENT_PLACE`），
    // 客户端仍必须收到一次正常的图形更新，否则方块状态到位但模型不刷新。
    let flags_bits = if sound_cue.is_some() {
        update_flags::DEFAULT | update_flags::SILENT_PLACE
    } else {
        update_flags::DEFAULT
    };
    let change = BlockChange {
        world_id: world_id.as_ref().clone(),
        position: target_pos,
        layer: 0,
        state: final_state,
        cause: BlockChangeCause::Player(request.entity),
        flags: flags_bits,
    };
    let Some(request_id) = queue.try_push_with_expectation(change, target_exp) else {
        if let Some((inv, slots)) = reservation_inv {
            rollback_slot_snapshots(world, request.entity, &inv, slots, &mut publisher);
        } else {
            publish_resync(world, &mut publisher, &request.entity);
        }
        return true;
    };

    reservations.reserve_slot_snapshots(
        request_id,
        request.entity,
        reservation_inv,
        sound_cue.map(|cue| (world_id.as_ref().clone(), target_pos, cue, None)),
    );
    if broke {
        publish_item_break_sound(world_id.as_ref(), &target_pos, &mut publisher);
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn place_liquid_on_use(
    world: &World,
    request: &PlaceBlockRequest,
    item_runtime_id: u16,
    slot_opt: Option<usize>,
    spec: &UsePlaceBlock,
    sound_cue: Option<SoundCue>,
    creative: bool,
    manager: &MinecraftWorldManager,
    world_id: &MinecraftWorldId,
    mc_world: &sc_world::world::MinecraftWorld,
    block_registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    flags_table: &BlockComponentFlags,
    source_fluid: &sc_block::fluid::FluidCompiled,
    default_state: BlockStateId,
    item_registry: &ItemRegistry,
    queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
    reservations: &mut BlockPlacementReservations,
) {
    let Some(liquid_rt) =
        liquid_runtime_for_depth(block_registry, snapshot, default_state, source_fluid, 0)
    else {
        publish_resync(world, publisher, &request.entity);
        return;
    };

    let liquid_kind = source_fluid.kind.as_ref();
    let can_waterlog = source_fluid.can_waterlog;
    let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
    let (dx, dy, dz) = face_offset(request.face);
    let clicked = request.position;
    let adjacent = BlockPosition::new(clicked.x + dx, clicked.y + dy, clicked.z + dz);

    // Data-driven evaporation (e.g. water in Nether): no block change, settle cost + Fizz.
    if mc_world.capabilities().water_evaporates && liquid_kind == "water" {
        if !in_reach(world, &request.entity, &clicked) {
            publish_resync(world, publisher, &request.entity);
            return;
        }
        let fx_pos = adjacent;
        let Ok(cost_result) = apply_use_place_cost(
            world,
            request.entity,
            slot_opt,
            item_runtime_id,
            spec,
            &fx_pos,
            world_id,
            creative,
            item_registry,
            publisher,
        ) else {
            publish_resync(world, publisher, &request.entity);
            return;
        };
        let x = fx_pos.x as f32 + 0.5;
        let y = fx_pos.y as f32 + 0.5;
        let z = fx_pos.z as f32 + 0.5;
        publisher.publish(PlaySound {
            world_id: world_id.clone(),
            cue: SoundCue::Fizz,
            data: 0,
            x,
            y,
            z,
        });
        publisher.publish(PlayParticle {
            world_id: world_id.clone(),
            cue: ParticleCue::Fizz,
            data: 0,
            x,
            y,
            z,
        });
        if matches!(cost_result, Some((_, _, true))) {
            publish_item_break_sound(world_id, &fx_pos, publisher);
        }
        return;
    }

    // Decide target `(pos, layer)` and whether Layer 1 must be cleared on Layer 0 write.
    let mut chosen: Option<(BlockPosition, u8, BlockExpectation, Option<BlockExpectation>)> = None;
    let clicked_snap_l0 = block_snapshot(manager, world_id, &clicked);
    if spec.target != UsePlaceTargetMode::Adjacent && can_waterlog {
        if let Some(l0) = clicked_snap_l0 {
            if block_registry
                .by_runtime_id(l0.state)
                .is_some_and(|d| flags_table.has(d, flags::CAN_CONTAIN_LIQUID))
            {
                if let Some(l1) = block_snapshot_layer(manager, world_id, &clicked, 1) {
                    if l1.state == air {
                        chosen = Some((clicked, 1, l1, Some(l0)));
                    }
                }
            }
        }
    }

    if chosen.is_none() {
        let clicked_replaceable = clicked_snap_l0.is_some_and(|l0| {
            can_flow_into_l0(
                block_registry,
                snapshot,
                flags_table,
                air,
                l0.state,
                Some(liquid_kind),
            )
        });
        let candidate = match spec.target {
            UsePlaceTargetMode::Auto => {
                if clicked_replaceable {
                    clicked
                } else {
                    adjacent
                }
            }
            UsePlaceTargetMode::Adjacent => adjacent,
            UsePlaceTargetMode::Clicked => clicked,
        };
        if let Some(l0) = block_snapshot(manager, world_id, &candidate) {
            if can_waterlog
                && block_registry
                    .by_runtime_id(l0.state)
                    .is_some_and(|d| flags_table.has(d, flags::CAN_CONTAIN_LIQUID))
            {
                if let Some(l1) = block_snapshot_layer(manager, world_id, &candidate, 1) {
                    if l1.state == air {
                        chosen = Some((candidate, 1, l1, Some(l0)));
                    }
                }
            } else if can_flow_into_l0(
                block_registry,
                snapshot,
                flags_table,
                air,
                l0.state,
                Some(liquid_kind),
            ) {
                let already_same_source = liquid_props_of(block_registry, snapshot, l0.state)
                    .is_some_and(|(_, f, d)| f.kind.as_ref() == liquid_kind && d == 0);
                if !already_same_source {
                    let l1 = block_snapshot_layer(manager, world_id, &candidate, 1);
                    chosen = Some((candidate, 0, l0, l1));
                }
            }
        }
    }

    let Some((target_pos, target_layer, primary_exp, other_exp)) = chosen else {
        publish_resync(world, publisher, &request.entity);
        return;
    };

    let (min_y, max_y) = mc_world.vertical_bounds();
    if target_pos.y < min_y || target_pos.y > max_y || !in_reach(world, &request.entity, &target_pos)
    {
        publish_resync(world, publisher, &request.entity);
        return;
    }

    let Ok(cost_result) = apply_use_place_cost(
        world,
        request.entity,
        slot_opt,
        item_runtime_id,
        spec,
        &target_pos,
        world_id,
        creative,
        item_registry,
        publisher,
    ) else {
        publish_resync(world, publisher, &request.entity);
        return;
    };
    let (reservation_inv, broke) = match cost_result {
        Some((inv, slots, broke)) => (Some((inv, slots)), broke),
        None => (None, false),
    };

    let change = BlockChange {
        world_id: world_id.clone(),
        position: target_pos,
        layer: target_layer,
        state: liquid_rt,
        cause: BlockChangeCause::Player(request.entity),
        flags: update_flags::DEFAULT,
    };
    // 倒流体冲毁 `sc:fluid_reaction` 目标时，按声明的掉落策略补破坏上下文
    // （下界传送门 `drop_loot: false` → 保持 None，不结算掉落）。
    let break_context = if target_layer == 0 {
        fluid_destroy_reaction(
            block_registry,
            snapshot,
            flags_table,
            primary_exp.state,
            Some(liquid_kind),
        )
        .filter(|reaction| reaction.drop_loot)
        .map(|_| BlockBreakContext {
            hand: sc_block::mining_drops::HandSnapshot {
                item: None,
                efficiency_level: 0,
                fortune_level: 0,
            },
            creative: false,
            initial_damage: 0,
        })
    } else {
        None
    };
    let pushed_id = if target_layer == 0 {
        if let Some(l1) = other_exp.filter(|e| e.state != air) {
            queue.try_push_paired(
                change,
                primary_exp,
                CompanionLayerChange {
                    layer: 1,
                    state: air,
                    expected_state: Some(l1.state),
                    flags: update_flags::DEFAULT,
                },
                break_context,
            )
        } else if let Some(context) = break_context {
            queue.try_push_break(change, primary_exp, context)
        } else {
            queue.try_push_with_expectation(change, primary_exp)
        }
    } else {
        queue.try_push_with_expectation(change, primary_exp)
    };

    let Some(request_id) = pushed_id else {
        if let Some((inv, slots)) = reservation_inv {
            rollback_slot_snapshots(world, request.entity, &inv, slots, publisher);
        } else {
            publish_resync(world, publisher, &request.entity);
        }
        return;
    };

    reservations.reserve_slot_snapshots(
        request_id,
        request.entity,
        reservation_inv,
        sound_cue.map(|cue| (world_id.clone(), target_pos, cue, None)),
    );
    if broke {
        publish_item_break_sound(world_id, &target_pos, publisher);
    }
}

fn resolve_block_hash(
    block_registry: &BlockStateRegistry,
    snapshot: &BlockJsonSnapshot,
    spec: &UsePlaceBlock,
) -> Option<u32> {
    if !spec.states.is_empty() {
        let pairs: Vec<(&str, &str)> = spec
            .states
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        if let Some(hash) = snapshot.find_state_hash(&spec.block, &pairs) {
            return Some(hash);
        }
    }
    snapshot.default_hash(&spec.block).or_else(|| {
        block_registry
            .state_of(&spec.block, &[])
            .and_then(|id| block_registry.runtime_id(id))
            .map(|rt| rt.0)
    })
}

/// Applies the item cost policy declared by `UsePlaceBlock` (non-creative only).
/// Returns `Ok(Some((inventory, snapshots, broke)))` when inventory changed,
/// `Ok(None)` when free (creative / `cost == None` / no wear), or `Err(())` if
/// inventory could not satisfy the cost (caller must abort and resync).
#[allow(clippy::too_many_arguments, clippy::result_unit_err)]
pub(crate) fn apply_use_place_cost(
    world: &World,
    entity: EntityId,
    slot_opt: Option<usize>,
    expected_item_id: u16,
    spec: &UsePlaceBlock,
    pos: &BlockPosition,
    world_id: &MinecraftWorldId,
    creative: bool,
    item_registry: &ItemRegistry,
    publisher: &mut IntentPublisher<'_>,
) -> Result<Option<(PlayerInventory, Vec<(usize, ItemStack)>, bool)>, ()> {
    if creative {
        return Ok(None);
    }
    match spec.effective_cost() {
        UsePlaceCost::None => Ok(None),
        UsePlaceCost::Consume => {
            let (inv, slots) = apply_slot_swap_or_consume(
                world,
                entity,
                slot_opt,
                expected_item_id,
                None,
                item_registry,
                publisher,
            )
            .ok_or(())?;
            Ok(Some((inv, slots, false)))
        }
        UsePlaceCost::Replace => {
            let (inv, slots) = apply_slot_swap_or_consume(
                world,
                entity,
                slot_opt,
                expected_item_id,
                spec.replace_with.as_deref(),
                item_registry,
                publisher,
            )
            .ok_or(())?;
            Ok(Some((inv, slots, false)))
        }
        UsePlaceCost::Durability => apply_slot_durability_wear(
            world,
            entity,
            slot_opt,
            expected_item_id,
            pos,
            world_id,
            publisher,
        )
        .ok_or(()),
    }
}

/// Atomically consumes 1 held item or converts it to `result_item_name` (when `Some`),
/// returning exact pre-change `(slot, stack)` snapshots for rollback if `apply_block_changes` rejects.
pub(crate) fn apply_slot_swap_or_consume(
    world: &World,
    entity: EntityId,
    slot_opt: Option<usize>,
    expected_item_id: u16,
    result_item_name: Option<&str>,
    item_registry: &ItemRegistry,
    publisher: &mut IntentPublisher<'_>,
) -> Option<(PlayerInventory, Vec<(usize, ItemStack)>)> {
    let inventory = world.get_component::<PlayerInventory>(&entity)?;
    let slot = slot_opt.unwrap_or_else(|| inventory.selected_slot() as usize);
    let held = inventory.get(slot)?;
    if held.is_empty() || held.runtime_id != expected_item_id {
        return None;
    }

    let mut snapshots: Vec<(usize, ItemStack)> = Vec::new();
    let changed_slots: Vec<usize>;
    match result_item_name {
        None => {
            snapshots.push((slot, held));
            let _reserved = inventory.reserve_one(slot)?;
            changed_slots = vec![slot];
        }
        Some(target_name) => {
            let result_id = item_registry.runtime_id_by_name(target_name)?;
            let result_stack = item_registry.create_stack(result_id, 1);
            if held.count == 1 {
                snapshots.push((slot, held));
                inventory.set(slot, result_stack);
                changed_slots = vec![slot];
            } else {
                if !inventory.can_add(result_stack.clone(), item_registry) {
                    return None;
                }
                let pre_snapshot = inventory.snapshot();
                let _reserved = inventory.reserve_one(slot)?;
                let (leftover, mut added_slots) =
                    inventory.insert_tracked(result_stack, item_registry);
                if leftover > 0 {
                    inventory.set(slot, held);
                    return None;
                }
                snapshots.push((slot, held));
                for &idx in &added_slots {
                    if idx != slot {
                        if let Some(prev) = pre_snapshot.get(idx).cloned() {
                            snapshots.push((idx, prev));
                        }
                    }
                }
                if !added_slots.contains(&slot) {
                    added_slots.push(slot);
                }
                changed_slots = added_slots;
            }
        }
    }

    crate::inventory::crafting::bump_inventory_revision(world, &entity);
    if let Some(actor) = runtime_id_of(world, &entity) {
        for s in changed_slots {
            if let Some(cur) = inventory.get(s) {
                publisher.publish(UpdateInventorySlot {
                    entity_id: actor,
                    slot: s as u8,
                    stack: cur,
                });
            }
        }
        if let Some(cur_held) = inventory.get(inventory.selected_slot() as usize) {
            publisher.publish(SyncHeldItem {
                entity_id: actor,
                slot: inventory.selected_slot(),
                stack: cur_held,
            });
        }
    }
    Some(((*inventory).clone(), snapshots))
}

/// Applies one `WearCause::UseItem` durability step to the held item via `WearTable`,
/// returning `Some(None)` if the item is unbreakable/skipped or `Some(Some((inv, snapshots, broke)))`.
fn apply_slot_durability_wear(
    world: &World,
    entity: EntityId,
    slot_opt: Option<usize>,
    expected_item_id: u16,
    pos: &BlockPosition,
    world_id: &MinecraftWorldId,
    publisher: &mut IntentPublisher<'_>,
) -> Option<Option<(PlayerInventory, Vec<(usize, ItemStack)>, bool)>> {
    let inventory = world.get_component::<PlayerInventory>(&entity)?;
    let slot = slot_opt.unwrap_or_else(|| inventory.selected_slot() as usize);
    let held = inventory.get(slot)?;
    if held.is_empty() || held.runtime_id != expected_item_id {
        return None;
    }

    let Some(wear_table) = world.get_resource::<WearTable>() else {
        return Some(None);
    };
    let Some(profile) = wear_table.resolve(expected_item_id) else {
        return Some(None);
    };

    let snapshot = held.clone();
    let entity_seed = runtime_id_of(world, &entity).unwrap_or(0);
    let world_u128 = world_id.world_id.as_u128();
    let mut rng = SplitMix64::new(sc_block::mining_drops::drop_seed(
        (world_u128 & 0xFFFF_FFFF_FFFF_FFFF) as u64,
        ((world_u128 >> 64) & 0xFFFF_FFFF_FFFF_FFFF) as u64,
        pos.x,
        pos.y,
        pos.z,
        held.damage as u64,
        entity_seed,
        slot as u64,
        WearCause::UseItem.roll_kind(),
    ));
    let outcome = wear_decision(
        &WearInput {
            profile,
            cause: WearCause::UseItem,
            current_damage: held.damage,
        },
        &mut || rng.next_u64(),
    );

    let (next, broke) = match outcome {
        WearOutcome::Skip => return Some(None),
        WearOutcome::Wear { damage } => {
            if held.damage >= damage {
                return Some(None);
            }
            let mut updated = ItemStack { damage, ..held };
            if updated.tag.is_some() {
                updated.set_facet(&DamageFacet {
                    damage: damage as i32,
                });
            }
            (updated, false)
        }
        WearOutcome::Break { .. } => (ItemStack::EMPTY, true),
    };

    inventory.set(slot, next.clone());
    crate::inventory::crafting::bump_inventory_revision(world, &entity);
    if let Some(actor) = runtime_id_of(world, &entity) {
        if let Ok(slot_u8) = u8::try_from(slot) {
            publisher.publish(UpdateInventorySlot {
                entity_id: actor,
                slot: slot_u8,
                stack: next.clone(),
            });
            publisher.publish(SyncHeldItem {
                entity_id: actor,
                slot: slot_u8,
                stack: next,
            });
        }
    }
    Some(Some(((*inventory).clone(), vec![(slot, snapshot)], broke)))
}

pub(crate) fn publish_resync(
    world: &World,
    publisher: &mut IntentPublisher<'_>,
    entity: &EntityId,
) {
    if let Some(runtime_id) = runtime_id_of(world, entity) {
        publisher.publish(ResyncInventory {
            entity_id: runtime_id,
        });
    }
}

pub(crate) fn rollback_slot_snapshots(
    world: &World,
    entity: EntityId,
    inventory: &PlayerInventory,
    snapshots: Vec<(usize, ItemStack)>,
    publisher: &mut IntentPublisher<'_>,
) {
    if !snapshots.is_empty() {
        for (slot, stack) in snapshots {
            inventory.set(slot, stack);
        }
        crate::inventory::crafting::bump_inventory_revision(world, &entity);
    }
    publish_resync(world, publisher, &entity);
}

pub(crate) fn publish_item_break_sound(
    world_id: &MinecraftWorldId,
    pos: &BlockPosition,
    publisher: &mut IntentPublisher<'_>,
) {
    publisher.publish(PlaySound {
        world_id: world_id.clone(),
        cue: SoundCue::ItemBreak,
        data: 0,
        x: pos.x as f32 + 0.5,
        y: pos.y as f32 + 0.5,
        z: pos.z as f32 + 0.5,
    });
}
