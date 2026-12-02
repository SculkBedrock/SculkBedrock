//! Bucket placement & fluid pickup (Layer 0 + Layer 1 waterlogging).
//!
//! Handles both `CLICK_BLOCK` ([`use_bucket`]) and `CLICK_AIR` fluid-raycast
//! ([`try_scoop_in_air`]) for `"minecraft:bucket"`, `"minecraft:water_bucket"`,
//! and `"minecraft:lava_bucket"`. Inventory swaps are performed via
//! [`BlockPlacementReservations`] snapshots and roll back automatically if the
//! Branch A [`BlockChangeQueue`] commit is rejected by expectation checks.

use super::{
    block_snapshot, block_snapshot_layer, face_offset, in_reach, is_creative, runtime_id_of,
    BlockPlacementReservations, InventoryReservation, PlaceBlockRequest, ReservationKind,
};
use crate::block::update::fluid::{can_flow_into_l0, liquid_props_of, liquid_runtime_for_depth};
use crate::net::{
    IntentPublisher, NetworkOutbox, ParticleCue, PendingConnectionFaults,
    PendingInventoryResync, PlayParticle, PlaySound, ResyncInventory, SoundCue, SyncHeldItem,
    UpdateInventorySlot,
};
use sc_block::block_json::BlockJsonRegistry;
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags};
use sc_block::write::{
    update_flags, BlockChange, BlockChangeCause, BlockChangeQueue, BlockExpectation,
    CompanionLayerChange,
};
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Transform};
use sc_item::{ItemRegistry, ItemStack, PlayerInventory};
use sc_packloader::item::{Bucket, ItemComponentTable};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

fn empty_sound_for_kind(kind: &str) -> SoundCue {
    if kind == "lava" {
        SoundCue::BucketEmptyLava
    } else {
        SoundCue::BucketEmptyWater
    }
}

fn fill_sound_for_kind(kind: &str) -> SoundCue {
    if kind == "lava" {
        SoundCue::BucketFillLava
    } else {
        SoundCue::BucketFillWater
    }
}

/// Checks if a `PlaceBlockRequest` uses an item carrying `sc:bucket` and owns the action cleanly.
/// Returns `true` when the held item has `sc:bucket` regardless of whether placement succeeded.
pub(super) fn use_bucket(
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
    let Some(bucket) = components.get::<Bucket>(item_runtime_id) else {
        return false;
    };

    let creative = is_creative(world, &request.entity);
    let slot_opt = request.hotbar_slot.try_into().ok();
    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(outbox)
        .with_world(world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());

    if let Some(fluid_block_ident) = bucket.fluid.as_deref() {
        empty_bucket(
            world,
            request.entity,
            item_runtime_id,
            slot_opt,
            request.position,
            request.face,
            fluid_block_ident,
            &bucket,
            creative,
            item_registry,
            queue,
            &mut publisher,
            reservations,
        );
    } else {
        fill_bucket_from_click(
            world,
            request.entity,
            item_runtime_id,
            slot_opt,
            request.position,
            request.face,
            &bucket,
            creative,
            item_registry,
            queue,
            &mut publisher,
            reservations,
        );
    }
    true
}

/// Called from `StartItemUseRequest` (`CLICK_AIR`) or fallback `fill_bucket_from_click`
/// when holding an empty `sc:bucket` (`fluid: None`) so aiming directly at fluid sources scoops them.
pub fn try_scoop_in_air(
    world: &World,
    entity: EntityId,
    slot: u8,
    item_runtime_id: u16,
    queue: &mut BlockChangeQueue,
    reservations: &mut BlockPlacementReservations,
    publisher: &mut IntentPublisher<'_>,
) -> bool {
    let (Some(item_registry), Some(components)) = (
        world.get_resource::<ItemRegistry>(),
        world.get_resource::<ItemComponentTable>(),
    ) else {
        return false;
    };
    let Some(bucket) = components.get::<Bucket>(item_runtime_id) else {
        return false;
    };
    if bucket.fluid.is_some() {
        return false;
    }

    let (
        Some(manager),
        Some(world_id),
        Some(block_registry),
        Some(json_reg),
        Some(flags_table),
        Some(transform),
    ) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&entity),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
        world.get_component::<Transform>(&entity),
    )
    else {
        return true;
    };
    let Some(snapshot) = json_reg.get() else {
        return true;
    };

    let tf = transform.read();
    let eye_height = world
        .get_component::<PhysicsBody>(&entity)
        .map(|b| b.base_offset)
        .unwrap_or(1.62);
    let (yaw_rad, pitch_rad) = (tf.rotation.yaw.to_radians(), tf.rotation.pitch.to_radians());
    let dir_x = -yaw_rad.sin() * pitch_rad.cos();
    let dir_y = -pitch_rad.sin();
    let dir_z = yaw_rad.cos() * pitch_rad.cos();
    let eye_x = tf.position.x;
    let eye_y = tf.position.y + eye_height;
    let eye_z = tf.position.z;
    drop(tf);

    let mut hit: Option<(BlockPosition, u8)> = None;
    let mut last_pos = None;
    let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
    for step in 1..=100 {
        let dist = step as f32 * 0.05;
        let pos = BlockPosition::from_float(
            eye_x + dir_x * dist,
            eye_y + dir_y * dist,
            eye_z + dir_z * dist,
        );
        if last_pos == Some(pos) {
            continue;
        }
        last_pos = Some(pos);
        let Some(l0) = block_snapshot(&manager, &world_id, &pos) else {
            break;
        };
        if let Some((_, _, depth)) = liquid_props_of(&block_registry, &snapshot, l0.state) {
            if depth == 0 {
                hit = Some((pos, 0));
                break;
            }
            continue;
        }
        if let Some(dense) = block_registry.by_runtime_id(l0.state) {
            if flags_table.has(dense, flags::CAN_CONTAIN_LIQUID) {
                if let Some(l1) = block_snapshot_layer(&manager, &world_id, &pos, 1) {
                    if let Some((_, _, depth)) =
                        liquid_props_of(&block_registry, &snapshot, l1.state)
                    {
                        if depth == 0 {
                            hit = Some((pos, 1));
                            break;
                        }
                    }
                }
            }
        }
        if !can_flow_into_l0(&block_registry, &snapshot, &flags_table, air, l0.state, None) {
            // Solid non-fluid block hit stops the ray.
            break;
        }
    }

    let Some((target_pos, target_layer)) = hit else {
        publish_resync(world, publisher, &entity);
        return true;
    };

    let creative = is_creative(world, &entity);
    scoop_target(
        world,
        entity,
        item_runtime_id,
        Some(slot as usize),
        target_pos,
        target_layer,
        &bucket,
        creative,
        &item_registry,
        queue,
        publisher,
        reservations,
    );
    true
}

#[allow(clippy::too_many_arguments)]
fn empty_bucket(
    world: &World,
    entity: EntityId,
    item_runtime_id: u16,
    slot_opt: Option<usize>,
    clicked: BlockPosition,
    face: u8,
    default_block_ident: &str,
    bucket: &Bucket,
    creative: bool,
    item_registry: &ItemRegistry,
    queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
    reservations: &mut BlockPlacementReservations,
) {
    let (
        Some(manager),
        Some(world_id),
        Some(block_registry),
        Some(json_reg),
        Some(flags_table),
    ) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&entity),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
    )
    else {
        publish_resync(world, publisher, &entity);
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        publish_resync(world, publisher, &entity);
        return;
    };
    let Some(mc_world) = manager.get_world(&world_id) else {
        publish_resync(world, publisher, &entity);
        return;
    };

    let Some(fluid_source_rt) = snapshot
        .type_by_identifier(default_block_ident)
        .and_then(|t| snapshot.fluid_of(t.default_state).zip(Some(t.default_state)))
        .and_then(|(fluid, st)| {
            liquid_runtime_for_depth(
                &block_registry,
                &snapshot,
                sc_block::state::BlockStateId(st),
                fluid,
                0,
            )
            .map(|rt| (fluid, rt))
        })
    else {
        publish_resync(world, publisher, &entity);
        return;
    };
    let (source_fluid, liquid_rt) = fluid_source_rt;
    let liquid_kind = source_fluid.kind.as_ref();
    let empty_sound = empty_sound_for_kind(liquid_kind);
    let can_waterlog = source_fluid.can_waterlog;
    let consume_inventory = !creative && !bucket.infinite;
    let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
    let (dx, dy, dz) = face_offset(face);
    let adjacent = BlockPosition::new(clicked.x + dx, clicked.y + dy, clicked.z + dz);

    // Nether evaporation for water buckets: no block change, convert per sc:bucket + fizz.
    if mc_world.world_data.get_dimension() == 1 && liquid_kind == "water" {
        if !in_reach(world, &entity, &clicked) {
            publish_resync(world, publisher, &entity);
            return;
        }
        let fx_pos = adjacent;
        if consume_inventory
            && consume_or_swap_bucket(
                world,
                entity,
                slot_opt,
                item_runtime_id,
                bucket.empty_bucket.as_deref(),
                item_registry,
                publisher,
            )
            .is_none()
        {
            publish_resync(world, publisher, &entity);
            return;
        }
        let x = fx_pos.x as f32 + 0.5;
        let y = fx_pos.y as f32 + 0.5;
        let z = fx_pos.z as f32 + 0.5;
        publisher.publish(PlaySound {
            world_id: world_id.as_ref().clone(),
            cue: SoundCue::Fizz,
            data: 0,
            x,
            y,
            z,
        });
        publisher.publish(PlayParticle {
            world_id: world_id.as_ref().clone(),
            cue: ParticleCue::Fizz,
            data: 0,
            x,
            y,
            z,
        });
        return;
    }

    // Decide target `(pos, layer)` and whether L1 must be cleared on L0 write.
    let mut chosen: Option<(BlockPosition, u8, BlockExpectation, Option<BlockExpectation>)> = None;

    let clicked_snap_l0 = block_snapshot(&manager, &world_id, &clicked);
    if can_waterlog {
        if let Some(l0) = clicked_snap_l0 {
            if block_registry
                .by_runtime_id(l0.state)
                .is_some_and(|d| flags_table.has(d, flags::CAN_CONTAIN_LIQUID))
            {
                if let Some(l1) = block_snapshot_layer(&manager, &world_id, &clicked, 1) {
                    if l1.state == air {
                        chosen = Some((clicked, 1, l1, Some(l0)));
                    }
                }
            }
        }
    }

    if chosen.is_none() {
        let clicked_replaceable = clicked_snap_l0.is_some_and(|l0| {
            can_flow_into_l0(&block_registry, &snapshot, &flags_table, air, l0.state, None)
        });
        let candidate = if clicked_replaceable { clicked } else { adjacent };
        if let Some(l0) = block_snapshot(&manager, &world_id, &candidate) {
            if can_waterlog
                && block_registry
                    .by_runtime_id(l0.state)
                    .is_some_and(|d| flags_table.has(d, flags::CAN_CONTAIN_LIQUID))
            {
                if let Some(l1) = block_snapshot_layer(&manager, &world_id, &candidate, 1) {
                    if l1.state == air {
                        chosen = Some((candidate, 1, l1, Some(l0)));
                    }
                }
            } else if can_flow_into_l0(&block_registry, &snapshot, &flags_table, air, l0.state, None)
            {
                // Avoid wasting a survival water bucket on an already-source cell of same liquid.
                let already_same_source =
                    liquid_props_of(&block_registry, &snapshot, l0.state).is_some_and(
                        |(_, f, d)| f.kind.as_ref() == liquid_kind && d == 0,
                    );
                if !already_same_source {
                    let l1 = block_snapshot_layer(&manager, &world_id, &candidate, 1);
                    chosen = Some((candidate, 0, l0, l1));
                }
            }
        }
    }

    let Some((target_pos, target_layer, primary_exp, other_exp)) = chosen else {
        publish_resync(world, publisher, &entity);
        return;
    };

    let (min_y, max_y) = mc_world.vertical_bounds();
    if target_pos.y < min_y || target_pos.y > max_y || !in_reach(world, &entity, &target_pos) {
        publish_resync(world, publisher, &entity);
        return;
    }

    let reservation_inv = if !consume_inventory {
        None
    } else {
        match consume_or_swap_bucket(
            world,
            entity,
            slot_opt,
            item_runtime_id,
            bucket.empty_bucket.as_deref(),
            item_registry,
            publisher,
        ) {
            Some((inv, slots)) => Some((inv, slots)),
            None => {
                publish_resync(world, publisher, &entity);
                return;
            }
        }
    };

    let change = BlockChange {
        world_id: world_id.as_ref().clone(),
        position: target_pos,
        layer: target_layer,
        state: liquid_rt,
        cause: BlockChangeCause::Player(entity),
        flags: update_flags::DEFAULT,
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
                None,
            )
        } else {
            queue.try_push_with_expectation(change, primary_exp)
        }
    } else {
        queue.try_push_with_expectation(change, primary_exp)
    };

    let Some(request_id) = pushed_id else {
        if let Some((inv, slots)) = reservation_inv {
            rollback_slot_snapshots(world, entity, &inv, slots, publisher);
        } else {
            publish_resync(world, publisher, &entity);
        }
        return;
    };

    let (inventory, rollback) = match reservation_inv {
        Some((inv, slots)) => (Some(inv), Some(ReservationKind::SlotSnapshots(slots))),
        None => (None, None),
    };
    reservations.pending.insert(
        request_id,
        InventoryReservation {
            entity,
            inventory,
            rollback,
            on_applied_effect: Some((world_id.as_ref().clone(), target_pos, empty_sound, None)),
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn fill_bucket_from_click(
    world: &World,
    entity: EntityId,
    item_runtime_id: u16,
    slot_opt: Option<usize>,
    clicked: BlockPosition,
    face: u8,
    bucket: &Bucket,
    creative: bool,
    item_registry: &ItemRegistry,
    queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
    reservations: &mut BlockPlacementReservations,
) {
    let (
        Some(manager),
        Some(world_id),
        Some(block_registry),
        Some(json_reg),
        Some(flags_table),
    ) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&entity),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
        world.get_resource::<BlockComponentFlags>(),
    )
    else {
        publish_resync(world, publisher, &entity);
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        publish_resync(world, publisher, &entity);
        return;
    };

    let (dx, dy, dz) = face_offset(face);
    let adjacent = BlockPosition::new(clicked.x + dx, clicked.y + dy, clicked.z + dz);
    let candidates = [clicked, adjacent];

    let mut found: Option<(BlockPosition, u8)> = None;
    for pos in candidates {
        if let Some(l0) = block_snapshot(&manager, &world_id, &pos) {
            if let Some((_, _, depth)) = liquid_props_of(&block_registry, &snapshot, l0.state) {
                if depth == 0 {
                    found = Some((pos, 0));
                    break;
                }
            }
            if let Some(dense) = block_registry.by_runtime_id(l0.state) {
                if flags_table.has(dense, flags::CAN_CONTAIN_LIQUID) {
                    if let Some(l1) = block_snapshot_layer(&manager, &world_id, &pos, 1) {
                        if let Some((_, _, depth)) =
                            liquid_props_of(&block_registry, &snapshot, l1.state)
                        {
                            if depth == 0 {
                                found = Some((pos, 1));
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let Some((target_pos, target_layer)) = found else {
        // Fallback: client clicked a distant block behind water or missed surface -> raycast.
        if !try_scoop_in_air(
            world,
            entity,
            slot_opt.unwrap_or(0) as u8,
            item_runtime_id,
            queue,
            reservations,
            publisher,
        ) {
            publish_resync(world, publisher, &entity);
        }
        return;
    };

    scoop_target(
        world,
        entity,
        item_runtime_id,
        slot_opt,
        target_pos,
        target_layer,
        bucket,
        creative,
        item_registry,
        queue,
        publisher,
        reservations,
    );
}

#[allow(clippy::too_many_arguments)]
fn scoop_target(
    world: &World,
    entity: EntityId,
    item_runtime_id: u16,
    slot_opt: Option<usize>,
    target_pos: BlockPosition,
    target_layer: u8,
    bucket: &Bucket,
    creative: bool,
    item_registry: &ItemRegistry,
    queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
    reservations: &mut BlockPlacementReservations,
) {
    let (Some(manager), Some(world_id), Some(block_registry), Some(json_reg)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&entity),
        world.get_resource::<BlockStateRegistry>(),
        world.get_resource::<BlockJsonRegistry>(),
    ) else {
        publish_resync(world, publisher, &entity);
        return;
    };
    let Some(snapshot) = json_reg.get() else {
        publish_resync(world, publisher, &entity);
        return;
    };
    if !in_reach(world, &entity, &target_pos) {
        publish_resync(world, publisher, &entity);
        return;
    }
    let Some(exp) = block_snapshot_layer(&manager, &world_id, &target_pos, target_layer) else {
        publish_resync(world, publisher, &entity);
        return;
    };
    let Some((dense, fluid, depth)) = liquid_props_of(&block_registry, &snapshot, exp.state) else {
        publish_resync(world, publisher, &entity);
        return;
    };
    if depth != 0 {
        publish_resync(world, publisher, &entity);
        return;
    }

    let fill_sound = fill_sound_for_kind(fluid.kind.as_ref());
    let state_ident = block_registry.state(dense).map(|s| s.name);
    let consume_inventory = !creative && !bucket.infinite;
    let reservation_inv = if !consume_inventory {
        None
    } else {
        let Some(filled_item_name) = bucket
            .fills
            .get(fluid.kind.as_ref())
            .or_else(|| state_ident.as_deref().and_then(|id| bucket.fills.get(id)))
        else {
            publish_resync(world, publisher, &entity);
            return;
        };
        match consume_or_swap_bucket(
            world,
            entity,
            slot_opt,
            item_runtime_id,
            Some(filled_item_name),
            item_registry,
            publisher,
        ) {
            Some(res) => Some(res),
            None => {
                publish_resync(world, publisher, &entity);
                return;
            }
        }
    };

    let air = BlockRuntimeId(sc_world::block_dictionary::air_runtime_id());
    let Some(request_id) = queue.try_push_with_expectation(
        BlockChange {
            world_id: world_id.as_ref().clone(),
            position: target_pos,
            layer: target_layer,
            state: air,
            cause: BlockChangeCause::Player(entity),
            flags: update_flags::DEFAULT,
        },
        exp,
    ) else {
        if let Some((inv, slots)) = reservation_inv {
            rollback_slot_snapshots(world, entity, &inv, slots, publisher);
        } else {
            publish_resync(world, publisher, &entity);
        }
        return;
    };

    let (inventory, rollback) = match reservation_inv {
        Some((inv, slots)) => (Some(inv), Some(ReservationKind::SlotSnapshots(slots))),
        None => (None, None),
    };
    reservations.pending.insert(
        request_id,
        InventoryReservation {
            entity,
            inventory,
            rollback,
            on_applied_effect: Some((world_id.as_ref().clone(), target_pos, fill_sound, None)),
        },
    );
}

/// Atomically consumes 1 held bucket item or converts it to `result_item_name` (when `Some`),
/// returning exact pre-change `(slot, stack)` snapshots for rollback if `apply_block_changes` rejects.
fn consume_or_swap_bucket(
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
            snapshots.push((slot, held.clone()));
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

fn publish_resync(world: &World, publisher: &mut IntentPublisher<'_>, entity: &EntityId) {
    if let Some(runtime_id) = runtime_id_of(world, entity) {
        publisher.publish(ResyncInventory {
            entity_id: runtime_id,
        });
    }
}

fn rollback_slot_snapshots(
    world: &World,
    entity: EntityId,
    inventory: &PlayerInventory,
    snapshots: Vec<(usize, ItemStack)>,
    publisher: &mut IntentPublisher<'_>,
) {
    for (slot, stack) in snapshots {
        inventory.set(slot, stack);
    }
    crate::inventory::crafting::bump_inventory_revision(world, &entity);
    publish_resync(world, publisher, &entity);
}
