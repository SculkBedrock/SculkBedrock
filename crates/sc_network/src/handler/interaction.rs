//! 玩家交互数据包转换：挖掘/切换槽位在接收循环内进入每玩家的有界 FIFO，
//! 放置/容器操作则走边界事件。
//!
//! - `PlayerAction`（0x24）START_BREAK -> [`StartBreakRequest`]（记录 BreakingState）
//! - `PlayerAction`（0x24）STOP_BREAK -> [`BreakBlockRequest`]（require_breaking_state=true）
//! - `PlayerAction`（0x24）ABORT_BREAK -> [`AbortBreakRequest`]（清除 BreakingState）
//! - `PlayerAction`（0x24）CREATIVE_DESTROY -> [`BreakBlockRequest`]（require_breaking_state=false）
//! - `PlayerAction`（0x24）RESPAWN -> 游戏侧 `RespawnRequest`（死亡界面按钮）
//! - `Respawn`（0x2d）客户端请求 -> 游戏侧 `RespawnRequest`（当前客户端的死亡界面
//!   按钮：零坐标 + 出生进度 state）
//! - `InventoryTransaction`（0x1e）USE_ITEM ClickBlock -> [`PlaceBlockRequest`]
//! - `InventoryTransaction`（0x1e）USE_ITEM ClickAir -> [`StartItemUseRequest`]（手持物品持续使用）
//! - `InventoryTransaction`（0x1e）RELEASE_ITEM -> [`ReleaseItemUseRequest`]（吃完/提前松手）
//! - `MobEquipment`（0x1f）快捷栏切换 -> [`HeldSlotChanged`]
//!
//! 边界事件位于 sc_game::interaction（游戏域）；本处理器只负责解码；游戏域的
//! SCEventUpdate 系统（在本插件之后注册）通过 BlockChangeQueue 消费它们。
//!
//! Player interaction packet translation: digging/slot-switches enter a per-player
//! bounded FIFO inside the receive loop, while place/container ops stay boundary
//! events.
//!
//! - `PlayerAction` (0x24) START_BREAK -> [`StartBreakRequest`] (records BreakingState)
//! - `PlayerAction` (0x24) STOP_BREAK -> [`BreakBlockRequest`] (require_breaking_state=true)
//! - `PlayerAction` (0x24) ABORT_BREAK -> [`AbortBreakRequest`] (clears BreakingState)
//! - `PlayerAction` (0x24) CREATIVE_DESTROY -> [`BreakBlockRequest`] (require_breaking_state=false)
//! - `PlayerAction` (0x24) RESPAWN -> game `RespawnRequest` (death-screen button)
//! - `Respawn` (0x2d) client request -> game `RespawnRequest` (death-screen
//!   button on current clients: zero position + spawn-progress state)
//! - `InventoryTransaction` (0x1e) USE_ITEM ClickBlock -> [`PlaceBlockRequest`]
//! - `InventoryTransaction` (0x1e) USE_ITEM ClickAir -> [`StartItemUseRequest`] (sustained
//!   held-item use)
//! - `InventoryTransaction` (0x1e) RELEASE_ITEM -> [`ReleaseItemUseRequest`] (finished or
//!   released early)
//! - `MobEquipment` (0x1f) hotbar switch -> [`HeldSlotChanged`]
//!
//! Boundary events live in sc_game::interaction (game domain); this handler only decodes;
//! the game-domain SCEventUpdate system (registered after this plugin) consumes them via BlockChangeQueue.

use sc_block::position::BlockPosition;
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::async_manager::SCECSAsync;
use sc_ecs::params::event::EventReader;
use sc_ecs::world::World;
use sc_utils::schedule::SCEventUpdate;

use crate::player_connection::{DimensionAckStep, PlayerConnection};

use crate::protocol::client::container::ContainerClose;
use crate::protocol::client::interact::{Interact, InteractAction};
use crate::protocol::client::transaction::{
    InventoryTransaction, ItemUseAction, TransactionType,
};
use crate::protocol::server::entity::{actor_event, feed_item_id, EntityEvent};
use crate::protocol::recv::MinecraftPacketReceiver;

pub struct SCInteractionHandlerPlugin;

impl Plugin for SCInteractionHandlerPlugin {
    fn build(&self, app: &App) {
        app.add_systems(
            SCEventUpdate,
            (
                handle_inventory_transaction,
                handle_entity_event,
                handle_interact,
                handle_container_close,
                handle_player_action_respawn,
                handle_player_action_dimension_change_ack,
                handle_player_action_swimming,
                handle_respawn_packet,
            ),
        );
    }
}

fn handle_interact(world: World, mut reader: EventReader<MinecraftPacketReceiver<Interact>>) {
    for event in reader.read() {
        if event.packet.action != InteractAction::OPEN_INVENTORY {
            continue;
        }
        world.send_event(sc_game::interaction::OpenInventoryRequest {
            entity: event.entity,
            target_entity_id: event.packet.target,
        });
    }
}

fn handle_container_close(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<ContainerClose>>,
) {
    for event in reader.read() {
        log::debug!(
            "[interaction] ContainerClose: window_id={} container_type={} was_server_initiated={}",
            event.packet.window_id,
            event.packet.container_type,
            event.packet.was_server_initiated
        );
        if let Some(conn) = world.get_component::<crate::player_connection::PlayerConnection>(&event.entity) {
            conn.clear_container_window(event.packet.window_id);
        }
        world.send_event(sc_game::interaction::CloseInventoryRequest {
            entity: event.entity,
            window_id: event.packet.window_id,
            container_type: event.packet.container_type,
            was_server_initiated: event.packet.was_server_initiated,
        });
    }
}

/// 每收到一个数据包调用一次，保持跨数据包与跨类型的顺序。
///
/// Called once per received packet, preserving cross-packet and cross-type order.
pub(crate) fn enqueue_ordered_mining(
    world: &World,
    entity: sc_ecs::entity::EntityId,
    packet: &crate::protocol::MinecraftPackets,
) -> bool {
    use crate::player_connection::{PlayerConnection, PlayerConnectionStatus};
    use crate::protocol::MinecraftPackets;
    use sc_game::interaction::{MiningInbox, OrderedMiningAction};
    if !matches!(packet, MinecraftPackets::PlayerAuthInput(input) if !input.block_actions.is_empty())
        && !matches!(
            packet,
            MinecraftPackets::PlayerAction(_)
                | MinecraftPackets::MobEquipment(_)
                | MinecraftPackets::InventoryTransaction(_)
        )
    {
        return true;
    }
    let Some(connection) = world.get_component::<PlayerConnection>(&entity) else {
        return true;
    };
    if !matches!(
        connection.get_status(),
        PlayerConnectionStatus::InGame | PlayerConnectionStatus::Spawned
    ) {
        return true;
    }
    let Some(world_id) = world.get_component::<sc_world::manager::MinecraftWorldId>(&entity) else {
        return true;
    };
    if world.get_component::<MiningInbox>(&entity).is_none() {
        world.add_component(&entity, MiningInbox::default());
    }
    let Some(inbox) = world.get_component::<MiningInbox>(&entity) else {
        return true;
    };
    let epoch = sc_game::interaction::mining_context_epoch(world, &entity);
    translate_mining_packet(packet, |action| {
        inbox.try_push(OrderedMiningAction {
            world_id: world_id.as_ref().clone(),
            context_epoch: epoch,
            action,
        })
    })
}

fn translate_mining_packet(
    packet: &crate::protocol::MinecraftPackets,
    mut admit: impl FnMut(sc_game::interaction::MiningAction) -> bool,
) -> bool {
    use crate::handler::movement::{translate_block_action, BlockActionIntent};
    use crate::protocol::MinecraftPackets;
    use sc_game::interaction::MiningAction;
    let translated = |intent| match intent {
        BlockActionIntent::Start { position, face } => MiningAction::Start { position, face },
        BlockActionIntent::Abort { position } => MiningAction::Abort { position },
        BlockActionIntent::Break {
            position,
            face,
            require_breaking_state,
        } => MiningAction::Break {
            position,
            face,
            require_breaking_state,
        },
    };
    match packet {
        MinecraftPackets::PlayerAuthInput(input) => {
            for action in &input.block_actions {
                if let Some(intent) = translate_block_action(action) {
                    if !admit(translated(intent)) {
                        return false;
                    }
                }
            }
        }
        MinecraftPackets::PlayerAction(action) => {
            let block_action = crate::protocol::client::movement::PlayerBlockAction {
                action_type: action.action,
                block_x: action.block_x,
                block_y: action.block_y,
                block_z: action.block_z,
                face: action.face,
            };
            if let Some(intent) = translate_block_action(&block_action) {
                return admit(translated(intent));
            }
        }
        MinecraftPackets::InventoryTransaction(transaction)
            if transaction.transaction_type == TransactionType::ITEM_USE
                && transaction.action_type == ItemUseAction::BREAK =>
        {
            return admit(MiningAction::Break {
                position: BlockPosition::new(
                    transaction.block_x,
                    transaction.block_y,
                    transaction.block_z,
                ),
                face: transaction.face,
                require_breaking_state: false,
            });
        }
        MinecraftPackets::MobEquipment(equipment) if equipment.window_id == 0 => {
            return admit(MiningAction::HeldSlot {
                slot: equipment.hotbar_slot,
            });
        }
        _ => {}
    }
    true
}

/// 死亡界面的重生按钮：`PlayerAction(RESPAWN)` 转换为与协议无关的游戏请求；
/// 游戏侧在执行前先校验 `Dead`，因此多余或重复的点击是无害的。
///
/// Death-screen respawn button: `PlayerAction(RESPAWN)` becomes a
/// protocol-independent game request; the game validates `Dead` before
/// acting, so stray/duplicate clicks are harmless.
fn handle_player_action_respawn(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<crate::protocol::client::action::PlayerAction>>,
) {
    use crate::protocol::client::action::PlayerActionType;
    for event in reader.read() {
        if event.packet.action != PlayerActionType::RESPAWN {
            continue;
        }
        log::debug!("[interaction] RespawnRequest from {:?}", event.entity);
        world.send_event(sc_game::respawn::RespawnRequest {
            entity: event.entity,
        });
    }
}

/// 客户端确认维度切换屏幕（`PlayerAction(DIMENSION_CHANGE_ACK)`）：
/// 若处于同维双跳板阶段，先下发最终维度 `ChangeDimension`；否则向游戏域发送 `DimensionChangeAckEvent` 提交 Stage 4 切换。
fn handle_player_action_dimension_change_ack(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<crate::protocol::client::action::PlayerAction>>,
) {
    use crate::protocol::client::action::PlayerActionType;
    for event in reader.read() {
        if event.packet.action != PlayerActionType::DIMENSION_CHANGE_ACK {
            continue;
        }
        let Some(connection) = world.get_component::<PlayerConnection>(&event.entity) else {
            continue;
        };
        match connection.on_dimension_change_ack() {
            DimensionAckStep::Inactive => {
                // Direct cross-dimension transfers may finish streaming and clear the barrier
                // before the client's delayed DIMENSION_CHANGE_ACK arrives. Refresh the client's
                // chunk publisher center/radius (matching PowerNukkitX) so chunks always render.
                if let Some(view) = world.get_component::<sc_world::chunk_view::ChunkView>(&event.entity) {
                    let (center, radius) = {
                        let data = view.read();
                        (data.center, ((data.radius.max(1) + 1) * 16) as u32)
                    };
                    let y = world
                        .get_component::<sc_entity::motion::Transform>(&event.entity)
                        .map(|tf| tf.inner.read().position.y.floor() as i32)
                        .unwrap_or(64);
                    let world_clone = world.clone();
                    let entity = event.entity;
                    SCECSAsync::runtime().spawn(async move {
                        if let Some(conn) = world_clone.get_component::<PlayerConnection>(&entity) {
                            let _ = conn
                                .send_packet(
                                    crate::protocol::server::chunk::NetworkChunkPublisherUpdate {
                                        x: center.x * 16 + 8,
                                        y,
                                        z: center.z * 16 + 8,
                                        radius,
                                        saved_chunks: Vec::new(),
                                    },
                                    true,
                                )
                                .await;
                        }
                    });
                }
            }
            DimensionAckStep::SendFinal(packet) => {
                let world_clone = world.clone();
                let entity = event.entity;
                SCECSAsync::runtime().spawn(async move {
                    if let Some(conn) = world_clone.get_component::<PlayerConnection>(&entity) {
                        if let Err(err) = conn.send_packet(packet, true).await {
                            log::warn!(
                                "[interaction] Failed to send bounce final ChangeDimension to {entity:?}: {err}"
                            );
                        }
                    }
                });
            }
            DimensionAckStep::Complete {
                operation_id,
                confirmed_wire_dimension,
            } => {
                log::debug!(
                    "[interaction] DIMENSION_CHANGE_ACK completed op={operation_id} wire_dim={confirmed_wire_dimension} for {:?}",
                    event.entity
                );
                let pub_info = world
                    .get_component::<sc_world::chunk_view::ChunkView>(&event.entity)
                    .map(|view| {
                        let data = view.read();
                        let y = world
                            .get_component::<sc_entity::motion::Transform>(&event.entity)
                            .map(|tf| tf.inner.read().position.y.floor() as i32)
                            .unwrap_or(64);
                        (data.center.x * 16 + 8, y, data.center.z * 16 + 8, ((data.radius.max(1) + 1) * 16) as u32)
                    });
                let world_clone = world.clone();
                let entity = event.entity;
                SCECSAsync::runtime().spawn(async move {
                    if let Some(conn) = world_clone.get_component::<PlayerConnection>(&entity) {
                        if let Some((x, y, z, radius)) = pub_info {
                            let _ = conn
                                .send_packet(
                                    crate::protocol::server::chunk::NetworkChunkPublisherUpdate {
                                        x,
                                        y,
                                        z,
                                        radius,
                                        saved_chunks: Vec::new(),
                                    },
                                    true,
                                )
                                .await;
                        }
                        let _ = conn
                            .send_packet(
                                crate::protocol::server::login::PlayStatus {
                                    status:
                                        crate::protocol::server::login::PlayStatus::PLAYER_SPAWN,
                                },
                                true,
                            )
                            .await;
                    }
                });
                world.send_event(sc_game::DimensionChangeAckEvent {
                    entity: event.entity,
                    operation_id,
                    confirmed_wire_dimension: Some(confirmed_wire_dimension),
                });
            }
        }
    }
}

/// 回退/旧版游泳开关：`PlayerAction(START_SWIMMING / STOP_SWIMMING)` 转换为
/// 游戏侧的 `PlayerInput` 并入队，等待移动系统消费。
///
/// Fallback / legacy swimming toggle: `PlayerAction(START_SWIMMING / STOP_SWIMMING)`
/// translated into game-side `PlayerInput` and enqueued for movement drain.
fn handle_player_action_swimming(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<crate::protocol::client::action::PlayerAction>>,
) {
    use crate::protocol::client::action::PlayerActionType;
    use sc_entity::motion::{Position, Transform};
    use sc_game::movement::{PlayerMovement, MAX_PENDING_INPUT};
    use sc_game::net::PlayerInput;

    for event in reader.read() {
        let is_start = event.packet.action == PlayerActionType::START_SWIMMING;
        let is_stop = event.packet.action == PlayerActionType::STOP_SWIMMING;
        if !is_start && !is_stop {
            continue;
        }
        let Some(movement) = world.get_component::<PlayerMovement>(&event.entity) else {
            continue;
        };
        let (pos, rot) = if let Some(transform) = world.get_component::<Transform>(&event.entity) {
            let t = transform.read();
            (t.position, t.rotation)
        } else {
            let state = movement.state.read();
            (
                state.last_position.unwrap_or_else(|| Position::new(0.0, 0.0, 0.0)),
                state.last_rotation,
            )
        };
        let input = PlayerInput {
            feet_x: pos.x,
            feet_y: pos.y,
            feet_z: pos.z,
            yaw: rot.yaw,
            pitch: rot.pitch,
            head_yaw: rot.head_yaw,
            start_swimming: is_start,
            stop_swimming: is_stop,
            ..PlayerInput::default()
        };
        let mut state = movement.state.write();
        if state.input_buffer.len() < MAX_PENDING_INPUT {
            state.push_input(input, MAX_PENDING_INPUT);
        }
    }
}

/// 死亡界面的重生按钮（数据包形式）：客户端发送位置为零、并带上自身出生进度
/// state 的 `Respawn`。任意 state 都视为重生请求；游戏侧在执行前先校验 `Dead`。
///
/// Death-screen respawn button (packet form): the client sends `Respawn`
/// with a zero position and its spawn-progress state. Any state acts as the
/// request; the game validates `Dead` before acting.
fn handle_respawn_packet(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<crate::protocol::server::misc::Respawn>>,
) {
    for event in reader.read() {
        log::debug!(
            "[interaction] RespawnRequest packet state={} from {:?}",
            event.packet.state,
            event.entity
        );
        world.send_event(sc_game::respawn::RespawnRequest {
            entity: event.entity,
        });
    }
}

fn translate_client_item_id_for_profile(
    profile: Option<&crate::protocol_profile::ProtocolProfile>,
    client_runtime_id: u16,
) -> Option<u16> {
    if let Some(profile) = profile {
        profile
            .item_translator
            .inbound_runtime_id(client_runtime_id)
    } else {
        Some(client_runtime_id)
    }
}

fn translate_client_item_id(
    world: &World,
    entity: sc_ecs::entity::EntityId,
    client_runtime_id: u16,
) -> Option<u16> {
    if let Some(connection) = world.get_component::<PlayerConnection>(&entity) {
        let profile = connection.protocol_profile();
        translate_client_item_id_for_profile(profile.as_deref(), client_runtime_id)
    } else {
        Some(client_runtime_id)
    }
}

fn handle_inventory_transaction(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<InventoryTransaction>>,
) {
    for event in reader.read() {
        let packet = &event.packet;
        log::debug!(
            "[interaction] InventoryTransaction: type={} hasValue={} actionType={} pos=({},{},{}) face={} slot={} item={}",
            packet.transaction_type, packet.has_value, packet.action_type,
            packet.block_x, packet.block_y, packet.block_z, packet.face, packet.slot,
            packet.item.runtime_id
        );
        if packet.transaction_type == TransactionType::ITEM_USE {
            match packet.action_type {
                // 右键空气：手持物品的持续使用（首版=食物）由此开始。
                ItemUseAction::CLICK_AIR => {
                    let Some(item_runtime_id) =
                        translate_client_item_id(&world, event.entity, packet.item.runtime_id)
                    else {
                        log::debug!(
                            "[interaction] ignored CLICK_AIR with unknown client item_id={}",
                            packet.item.runtime_id
                        );
                        continue;
                    };
                    world.send_event(sc_game::item::StartItemUseRequest {
                        entity: event.entity,
                        slot: packet.slot.max(0) as u8,
                        item_runtime_id,
                    });
                }
                ItemUseAction::CLICK_BLOCK => {
                    let Some(item_runtime_id) =
                        translate_client_item_id(&world, event.entity, packet.item.runtime_id)
                    else {
                        log::debug!(
                            "[interaction] ignored CLICK_BLOCK with unknown client item_id={}",
                            packet.item.runtime_id
                        );
                        continue;
                    };
                    world.send_event(sc_game::interaction::PlaceBlockRequest {
                        entity: event.entity,
                        position: BlockPosition::new(
                            packet.block_x,
                            packet.block_y,
                            packet.block_z,
                        ),
                        face: packet.face,
                        hotbar_slot: packet.slot,
                        item_id: item_runtime_id as i32,
                        click_y: packet.click_y,
                    });
                }
                // BREAK is translated by the ordered receive path.
                _ => {}
            }
        }
        // 使用结束。客户端只发"停止使用"，不区分吃完/提前松手（PNX 同样只把它
        // 当作停止信号）：判定权交给游戏层按服务端计时裁决，这里只透传动作类型。
        if packet.transaction_type == TransactionType::ITEM_RELEASE {
            log::debug!("[interaction] ITEM_RELEASE: releaseAction={}", packet.release_action_type);
            let Some(item_runtime_id) =
                translate_client_item_id(&world, event.entity, packet.item.runtime_id)
            else {
                log::debug!(
                    "[interaction] ignored ITEM_RELEASE with unknown client item_id={}",
                    packet.item.runtime_id
                );
                continue;
            };
            world.send_event(sc_game::item::ReleaseItemUseRequest {
                entity: event.entity,
                slot: packet.slot.max(0) as u8,
                item_runtime_id,
            });
        }
    }
}

/// `EntityEvent`（0x1b）FEED -> [`sc_game::item::ItemBiteEvent`]。
///
/// `EntityEvent` (0x1b) FEED -> [`sc_game::item::ItemBiteEvent`].
///
/// FEED 是客户端吃完一口的权威信号（`data = (物品数值 id << 16)`）。只接受
/// **目标即本人**的自喂事件：把 FEED 打进别人身上不该让自己长饱食度。
///
/// FEED is the client's authoritative "one bite swallowed" signal
/// (`data = (numeric item id << 16)`). Only self-feeding is accepted: a FEED aimed
/// at another entity must not restore the sender's hunger.
fn handle_entity_event(
    world: World,
    mut reader: EventReader<MinecraftPacketReceiver<EntityEvent>>,
) {
    for event in reader.read() {
        let packet = &event.packet;
        if packet.event_type != actor_event::FEED {
            continue;
        }
        let runtime_id = world
            .get_component::<sc_entity::MinecraftEntityId>(&event.entity)
            .map(|id| id.0);
        if runtime_id != Some(packet.entity_runtime_id) {
            log::debug!(
                "[interaction] FEED 目标与本玩家不符: target={} self={runtime_id:?}",
                packet.entity_runtime_id
            );
            continue;
        }
        let raw_item_id = feed_item_id(packet.data);
        let Some(item_runtime_id) = translate_client_item_id(&world, event.entity, raw_item_id)
        else {
            log::debug!("[interaction] FEED 未知物品 client id={raw_item_id}");
            continue;
        };
        if item_runtime_id == 0 {
            log::debug!("[interaction] FEED 缺少物品 id: data={}", packet.data);
            continue;
        }
        world.send_event(sc_game::item::ItemBiteEvent {
            entity: event.entity,
            item_runtime_id,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::client::action::{PlayerAction, PlayerActionType};
    use crate::protocol::client::movement::{PlayerAuthInput, PlayerBlockAction, PlayerInputMode};
    use crate::protocol::MinecraftPackets;
    use sc_game::interaction::MiningAction;

    fn input(actions: Vec<PlayerBlockAction>) -> MinecraftPackets {
        let zero = sc_utils::game::structs::position::MinecraftPosition::new(0.0, 0.0, 0.0);
        MinecraftPackets::PlayerAuthInput(PlayerAuthInput {
            item_stack_request: None,
            pitch: 0.0,
            yaw: 0.0,
            position: zero,
            move_vector_x: 0.0,
            move_vector_z: 0.0,
            head_yaw: 0.0,
            input_data: Default::default(),
            block_actions: actions,
            input_mode: PlayerInputMode::Mouse,
            play_mode: 0,
            interaction_model: 0,
            interact_rotation_x: 0.0,
            interact_rotation_z: 0.0,
            tick: 1,
            delta: zero,
            analog_move_x: 0.0,
            analog_move_y: 0.0,
            camera_orientation_x: 0.0,
            camera_orientation_y: 0.0,
            camera_orientation_z: 0.0,
            raw_move_x: 0.0,
            raw_move_y: 0.0,
        })
    }

    fn action(action_type: i32, x: i32) -> PlayerBlockAction {
        PlayerBlockAction {
            action_type,
            block_x: x,
            block_y: 64,
            block_z: 0,
            face: 1,
        }
    }

    #[test]
    fn auth_input_and_player_action_keep_wire_order_and_abort_position() {
        let first = input(vec![
            action(PlayerActionType::PREDICT_DESTROY_BLOCK, 0),
            action(PlayerActionType::START_BREAK, 1),
        ]);
        let second = MinecraftPackets::PlayerAction(PlayerAction {
            runtime_entity_id: 1,
            action: PlayerActionType::ABORT_BREAK,
            block_x: 1,
            block_y: 64,
            block_z: 0,
            result_x: 0,
            result_y: 0,
            result_z: 0,
            face: -1,
        });
        let mut actions = Vec::new();
        for packet in [&first, &second] {
            assert!(translate_mining_packet(packet, |action| {
                actions.push(action);
                true
            }));
        }
        assert_eq!(actions.len(), 3);
        assert!(
            matches!(actions[0], MiningAction::Break { position, require_breaking_state: true, .. } if position.x == 0)
        );
        assert!(matches!(actions[1], MiningAction::Start { position, .. } if position.x == 1));
        assert!(matches!(actions[2], MiningAction::Abort { position } if position.x == 1));
    }

    #[test]
    fn ordered_packet_admission_stops_at_first_overflow() {
        let packet = input(vec![
            action(PlayerActionType::START_BREAK, 0),
            action(PlayerActionType::ABORT_BREAK, 0),
            action(PlayerActionType::START_BREAK, 1),
        ]);
        let mut count = 0;
        assert!(!translate_mining_packet(&packet, |_| {
            count += 1;
            count < 2
        }));
        assert_eq!(count, 2);
    }

    #[test]
    fn inbound_item_translation_accepts_known_aux_item_and_rejects_forged() {
        use crate::protocol_profile::{BlockIdTranslator, ItemIdTranslator, ProtocolProfile};
        use sc_item::{ItemDefinition, ItemRegistry};
        use sc_packloader::version_control::runtime::{
            MinecraftRuntimeJson, MinecraftRuntimeManager,
        };
        use std::collections::HashMap;
        use std::sync::Arc;

        let canonical = ItemRegistry::new();
        canonical.upsert(ItemDefinition::new(10, "minecraft:apple"));

        let aux_rt = MinecraftRuntimeManager::new(vec![
            MinecraftRuntimeJson {
                name: "minecraft:info_update".to_string(),
                id: 248,
                version: 1,
                component_based: false,
            },
            MinecraftRuntimeJson {
                name: "minecraft:apple".to_string(),
                id: 260,
                version: 1,
                component_based: false,
            },
        ]);
        let item_tx =
            ItemIdTranslator::build(&canonical, &aux_rt, &HashMap::new(), false, "aux-interact");
        let profile = ProtocolProfile::for_test(
            2168,
            false,
            Arc::new(aux_rt),
            HashMap::new(),
            item_tx,
            BlockIdTranslator::identity(),
        );

        assert_eq!(translate_client_item_id_for_profile(Some(&profile), 260), Some(10));
        assert_eq!(translate_client_item_id_for_profile(Some(&profile), 0), Some(0));
        assert_eq!(translate_client_item_id_for_profile(Some(&profile), 9999), None);
        assert_eq!(translate_client_item_id_for_profile(None, 260), Some(260));
    }
}
