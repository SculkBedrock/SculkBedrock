//! Portal activation & End Portal Eye interactions (`try_ignite_nether_portal_with_spec`,
//! `try_use_portal_tool`).

use sc_block::position::BlockPosition;
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue};
use sc_ecs::world::World;
use sc_item::ItemRegistry;
use sc_packloader::item::{EndPortalEye, ItemComponentTable, UsePlaceBlock};
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};

use super::nether::detect_nether_portal_frame;
use super::palette::PortalPalette;
use crate::block::interaction::use_place::{
    apply_slot_swap_or_consume, apply_use_place_cost, publish_item_break_sound, publish_resync,
    rollback_slot_snapshots,
};
use crate::block::interaction::{
    block_at, block_snapshot, face_offset, is_creative, request_inventory_resync,
    BlockPlacementReservations, PlaceBlockRequest,
};
use crate::net::{
    IntentPublisher, NetworkOutbox, PendingConnectionFaults, PendingInventoryResync, SoundCue,
};

fn is_ender_eye(world: &World, item_registry: &ItemRegistry, item_runtime_id: u16) -> bool {
    if item_runtime_id == 0 {
        return false;
    }
    if let Some(table) = world.get_resource::<ItemComponentTable>() {
        if table.has::<EndPortalEye>(item_runtime_id) {
            return true;
        }
    }
    item_registry
        .get(item_runtime_id)
        .as_ref()
        .is_some_and(|def| def.name.as_ref() == "minecraft:ender_eye")
}

/// Attempts to light an enclosing obsidian Nether portal frame around `adjacent` or
/// `request.position` when invoked from `sc:use_place_block` (e.g. `flint_and_steel`
/// placing `"minecraft:fire"`). Returns `true` if a portal frame was found and owned.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_ignite_nether_portal_with_spec(
    world: &World,
    request: &PlaceBlockRequest,
    item_runtime_id: u16,
    spec: &UsePlaceBlock,
    sound_cue: Option<SoundCue>,
    item_registry: &ItemRegistry,
    queue: &mut BlockChangeQueue,
    publisher: &mut IntentPublisher<'_>,
    reservations: &mut BlockPlacementReservations,
) -> bool {
    let (Some(manager), Some(world_id)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&request.entity),
    ) else {
        return false;
    };
    let Some(mc_world) = manager.get_world(&world_id) else {
        return false;
    };
    let (min_y, max_y) = mc_world.vertical_bounds();
    let palette = PortalPalette::from_world(world);
    let (dx, dy, dz) = face_offset(request.face);
    let adjacent = BlockPosition::new(
        request.position.x + dx,
        request.position.y + dy,
        request.position.z + dz,
    );

    let read_fn = |pos: BlockPosition| block_at(&manager, &world_id, &pos);
    let mut detected_frame = None;
    for candidate in [adjacent, request.position] {
        if candidate.y < min_y || candidate.y > max_y {
            continue;
        }
        if let Some(frame) =
            detect_nether_portal_frame(&read_fn, min_y, max_y, candidate, &palette)
        {
            detected_frame = Some(frame);
            break;
        }
    }

    let Some(frame) = detected_frame else {
        return false;
    };

    let Some(portal_state) = frame.axis.portal_state(&palette) else {
        publish_resync(world, publisher, &request.entity);
        return true;
    };
    let mut pending = Vec::new();
    for pos in frame.interior_positions() {
        let Some(exp) = block_snapshot(&manager, &world_id, &pos) else {
            publish_resync(world, publisher, &request.entity);
            return true;
        };
        if exp.state != portal_state {
            pending.push((pos, exp));
        }
    }
    if pending.is_empty() {
        publish_resync(world, publisher, &request.entity);
        return true;
    }

    let creative = is_creative(world, &request.entity);
    let slot_opt = usize::try_from(request.hotbar_slot).ok();
    let sound_pos = pending[0].0;
    let Ok(cost_result) = apply_use_place_cost(
        world,
        request.entity,
        slot_opt,
        item_runtime_id,
        spec,
        &sound_pos,
        &world_id,
        creative,
        item_registry,
        publisher,
    ) else {
        publish_resync(world, publisher, &request.entity);
        return true;
    };
    let (reservation_inv, broke) = match cost_result {
        Some((inv, slots, broke)) => (Some((inv, slots)), broke),
        None => (None, false),
    };

    let mut first_req_id = None;
    for (pos, exp) in pending {
        let change = BlockChange {
            world_id: world_id.as_ref().clone(),
            position: pos,
            layer: 0,
            state: portal_state,
            cause: BlockChangeCause::Player(request.entity),
            // 点火音由 `sound_cue` 单独发布：只抑制默认放置音，绝不抑制客户端重绘。
            flags: update_flags::DEFAULT | update_flags::SILENT_PLACE,
        };
        let Some(req_id) = queue.try_push_with_expectation(change, exp) else {
            if first_req_id.is_none() {
                if let Some((inv, slots)) = reservation_inv {
                    rollback_slot_snapshots(world, request.entity, &inv, slots, publisher);
                } else {
                    publish_resync(world, publisher, &request.entity);
                }
                return true;
            }
            break;
        };
        if first_req_id.is_none() {
            first_req_id = Some(req_id);
        }
    }

    if let Some(req_id) = first_req_id {
        reservations.reserve_slot_snapshots(
            req_id,
            request.entity,
            reservation_inv,
            sound_cue.map(|cue| (world_id.as_ref().clone(), sound_pos, cue, None)),
        );
        if broke {
            publish_item_break_sound(world_id.as_ref(), &sound_pos, publisher);
        }
    }
    true
}

/// Intercepts `PlaceBlockRequest` when the player uses `ender_eye` (`sc:end_portal_eye`)
/// on an `end_portal_frame` block.
pub fn try_use_portal_tool(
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
    if !is_ender_eye(world, item_registry, item_runtime_id) {
        return false;
    }

    let (Some(manager), Some(world_id)) = (
        world.get_resource::<MinecraftWorldManager>(),
        world.get_component::<MinecraftWorldId>(&request.entity),
    ) else {
        return false;
    };
    let palette = PortalPalette::from_world(world);
    let Some(exp) = block_snapshot(&manager, &world_id, &request.position) else {
        return false;
    };
    let Some(frame_state) = palette.end_portal_frame_state(exp.state) else {
        return false;
    };

    if frame_state.eye_bit {
        request_inventory_resync(world, outbox, &request.entity);
        return true;
    }

    let Some(filled_id) = palette.end_portal_frame_id(true, frame_state.facing) else {
        request_inventory_resync(world, outbox, &request.entity);
        return true;
    };

    let creative = is_creative(world, &request.entity);
    let slot_opt = usize::try_from(request.hotbar_slot).ok();
    let mut pending_resync = world.get_resource_mut::<PendingInventoryResync>();
    let mut faults = world.get_resource_mut::<PendingConnectionFaults>();
    let mut publisher = IntentPublisher::new(outbox)
        .with_world(world)
        .maybe_with_pending_resync(pending_resync.as_deref_mut())
        .maybe_with_faults(faults.as_deref_mut());

    let reservation_inv = if creative {
        None
    } else {
        match apply_slot_swap_or_consume(
            world,
            request.entity,
            slot_opt,
            item_runtime_id,
            None,
            item_registry,
            &mut publisher,
        ) {
            Some(res) => Some(res),
            None => {
                publish_resync(world, &mut publisher, &request.entity);
                return true;
            }
        }
    };

    let change = BlockChange {
        world_id: world_id.as_ref().clone(),
        position: request.position,
        layer: 0,
        state: filled_id,
        cause: BlockChangeCause::Player(request.entity),
        // 末地之眼音效由 `SoundCue::EndPortalEyePlace` 单独发布，这里只需抑制默认
        // `BlockPlace` 音。**不能**带 `NO_GRAPHIC`：那会让客户端跳过方块重绘，
        // 框架虽已在服务端变成 `end_portal_eye_bit=true`，客户端却仍渲染成空框架。
        flags: update_flags::DEFAULT | update_flags::SILENT_PLACE,
    };

    let Some(request_id) = queue.try_push_with_expectation(change, exp) else {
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
        Some((
            world_id.as_ref().clone(),
            request.position,
            SoundCue::EndPortalEyePlace,
            None,
        )),
    );
    true
}
