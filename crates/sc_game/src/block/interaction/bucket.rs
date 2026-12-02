//! Empty-bucket fluid pickup (`CLICK_BLOCK` + `CLICK_AIR` raycast) via `sc:bucket`.
//!
//! Block/liquid pouring (`water_bucket`, `lava_bucket`, etc.) is handled uniformly
//! by [`super::use_place`] (`sc:use_place_block`). Inventory swaps use
//! [`BlockPlacementReservations`] snapshots and roll back automatically if the
//! Branch A [`BlockChangeQueue`] commit is rejected by expectation checks.

use super::use_place::{apply_slot_swap_or_consume, publish_resync, rollback_slot_snapshots};
use super::{
    block_snapshot, block_snapshot_layer, face_offset, in_reach, is_creative,
    BlockPlacementReservations, PlaceBlockRequest,
};
use crate::block::update::fluid::{can_flow_into_l0, liquid_props_of};
use crate::net::{
    IntentPublisher, NetworkOutbox, PendingConnectionFaults, PendingInventoryResync, SoundCue,
};
use sc_block::block_json::BlockJsonRegistry;
use sc_block::position::BlockPosition;
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags};
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue};
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Transform};
use sc_item::ItemRegistry;
use sc_packloader::item::{Bucket, ItemComponentTable, UsePlaceBlock};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

fn fill_sound_for_kind(kind: &str) -> SoundCue {
    if kind == "lava" {
        SoundCue::BucketFillLava
    } else {
        SoundCue::BucketFillWater
    }
}

/// Checks if a `PlaceBlockRequest` uses an item carrying `sc:bucket` (for fluid pickup)
/// and owns the action cleanly. Returns `true` when `sc:bucket` handles the interaction.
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
    true
}

/// Called from `StartItemUseRequest` (`CLICK_AIR`) or fallback `fill_bucket_from_click`
/// when holding an empty `sc:bucket` so aiming directly at fluid sources scoops them.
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
    if components.has::<UsePlaceBlock>(item_runtime_id) {
        return false;
    }
    let Some(bucket) = components.get::<Bucket>(item_runtime_id) else {
        return false;
    };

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
        match apply_slot_swap_or_consume(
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

    reservations.reserve_slot_snapshots(
        request_id,
        entity,
        reservation_inv,
        Some((world_id.as_ref().clone(), target_pos, fill_sound, None)),
    );
}
