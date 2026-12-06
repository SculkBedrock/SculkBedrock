//! Outbound intents -> protocol packets (network-domain mapping over `sc_game::NetworkOutbox`).
//!
//! Runs in `Last` (after PostUpdate), once the game domain has pushed this tick intents.
//! Two interception levels:
//! 1. **Intent level** (`sc_game::net::IntentSendHooks`): game-layer hooks, awaited one
//!    by one before translation; a veto means no translation (no packet);
//! 2. **Packet level** (`sc_network::packet_hooks::PacketSendHooks`): protocol-layer hooks,
//!    inside `send_packet` (see player_connection).
//! Recipient resolution: an intent carries a target entity (runtime id) -> the mapper looks
//! up its world -> sends to all InGame players in that world (the mover own MovePlayer is not sent to self).

use sc_ecs::async_manager::SCECSAsync;
use sc_ecs::entity::EntityId;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_entity::MinecraftEntityId;
use sc_game::net::{
    BlockBreakProgressCue, IntentSendHook, IntentSendHooks, NetworkIntent, NetworkOutbox,
    ParticleCue, PlayerMoveMode, SoundCue,
};
use sc_log::t_log;
use sc_world::manager::MinecraftWorldId;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::player_connection::{PacketSendOutcome, PlayerConnection, PlayerConnectionStatus};
use crate::protocol::client::container::ContainerClose;
use crate::protocol::client::transaction::ItemData;
use crate::protocol::server::block::{BlockEvent, UpdateBlock};
use crate::protocol::server::effects::{LevelEvent, LevelSoundEvent, PlaySound};
use crate::protocol::server::entity::{actor_event, EntityEvent};
use crate::protocol::server::entity_metadata::{EntityFlags, EntityKeys, EntityMetadataExt};
use crate::protocol::server::inventory::{
    ContainerOpen, ContainerSetData, InventoryContent, InventorySlot, MobEquipment,
};
use crate::protocol::server::entity::AddEntity;
use crate::protocol::server::game::SetPlayerGameType;
use crate::protocol::server::item_entity::{AddItemEntity, TakeItemEntity};
use crate::protocol::server::misc::{
    EntityMetadataEntry, Respawn, SetDifficulty, SetEntityData, SetSpawnPosition, SetTime,
};
use crate::protocol::server::movement::{
    MoveEntityAbsolute, MovePlayer, MovePlayerMode, RemoveEntity, SetEntityMotion,
};
use crate::protocol::server::world::ChangeDimension;
use sc_world::chunk::ChunkPosition;
use sc_world::chunk_view::ChunkView;
use sc_world::storage::ChunkKey;

/// 等待发送的数据包。
///
/// A packet waiting to be sent.
#[derive(Clone)]
enum OutPacket {
    ItemStackResponse(crate::protocol::server::crafting_response::ItemStackResponse),
    MovePlayer(MovePlayer),
    MoveEntityAbsolute(MoveEntityAbsolute),
    CorrectPlayerMovePrediction(
        crate::protocol::server::movement::CorrectPlayerMovePrediction,
    ),
    SetEntityMotion(SetEntityMotion),
    RemoveEntity(RemoveEntity),
    AddEntity(AddEntity),
    AddItemEntity(AddItemEntity),
    TakeItemEntity(TakeItemEntity),
    EntityEvent(EntityEvent),
    CompletedUsingItem(crate::protocol::server::item::CompletedUsingItem),
    Respawn(Respawn),
    UpdateAttributes(crate::protocol::server::entity::UpdateAttributes),
    LevelEvent(LevelEvent),
    LevelSoundEvent(LevelSoundEvent),
    /// 具名音效（0x56）：进食/打嗝走这条通道。
    ///
    /// Named sound (0x56): eating and burping use this channel.
    NamedSound(PlaySound),
    UpdateBlock(UpdateBlock, Option<BlockDeliveryTicket>),
    BlockEvent(BlockEvent),
    ContainerOpen(ContainerOpen),
    ContainerClose(ContainerClose),
    InventoryContent(InventoryContent),
    InventorySlot(InventorySlot),
    MobEquipment(MobEquipment),
    ContainerSetData(ContainerSetData),
    SetEntityData(SetEntityData),
    ChangeDimension(ChangeDimension),
    NetworkChunkPublisherUpdate(crate::protocol::server::chunk::NetworkChunkPublisherUpdate),
    ResumeChunkView,
    PlayStatus(crate::protocol::server::login::PlayStatus),
    PlayerAction(crate::protocol::client::action::PlayerAction),
    SetPlayerGameType(SetPlayerGameType),
    SetSpawnPosition(SetSpawnPosition),
    SetTime(SetTime),
    SetDifficulty(SetDifficulty),
}

#[derive(Clone)]
struct BlockDeliveryTicket {
    view: Arc<ChunkView>,
    world_id: MinecraftWorldId,
    key: ChunkKey,
    epoch: u64,
    incarnation: u128,
    generation: u64,
}

/// 一个有序出站批次：一次意图排空、钩子快照与 World 句柄。
///
/// One ordered outbound batch: a single drain of intents + hook snapshot + World handle.
struct OrderedOutboxBatch {
    intents: Vec<NetworkIntent>,
    intent_hooks: Vec<Arc<dyn IntentSendHook>>,
    world: World,
    _byte_permit: OutboxBytePermit,
}

/// Globally ordered outbound channel: a **single resident consumer** translates and sends batches FIFO.
///
/// Per-tick spawned tasks used to send concurrently with no cross-task ordering, so entity
/// lifecycle packets (AddItemEntity -> TakeItemEntity -> RemoveEntity, ...) could arrive
/// out of order (e.g. Remove before Move: the client moves an already-removed entity).
/// An mpsc queue plus a single serial consumer is used instead: in-batch intent push order,
/// cross-batch tick order, one awaited send per packet (matching docs/game_logic_schedule.md,
/// "same-source-to-same-target order is preserved", upgraded here to globally ordered).
const ORDERED_OUTBOX_QUEUE_CAPACITY: usize = 64;
const ORDERED_OUTBOX_MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;
/// Per-batch entry ceiling. Bounds fan-out working memory for one translation
/// step without shrinking the queue's durable capacity: intents beyond this
/// prefix stay queued and are translated by a later batch, never dropped.
const ORDERED_OUTBOX_MAX_BATCH_ENTRIES: usize = 2048;
/// Per-batch byte target. Kept well below the retained budget so a saturated
/// queue still admits smaller batches instead of livelocking on one oversized
/// prefix request.
const ORDERED_OUTBOX_MAX_BATCH_BYTES: usize = ORDERED_OUTBOX_MAX_RETAINED_BYTES / 8;

struct OrderedOutboxQueue {
    tx: tokio::sync::mpsc::Sender<OrderedOutboxBatch>,
    retained_bytes: Arc<AtomicUsize>,
}

struct OutboxBytePermit {
    retained_bytes: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for OutboxBytePermit {
    fn drop(&mut self) {
        self.retained_bytes.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Global ordered outbox: one resident consumer preserves per-batch ordering.
/// Its byte permit remains charged while hooks/sends are in flight, not only
/// while the batch occupies a channel slot.
static ORDERED_OUTBOX_TX: OnceLock<OrderedOutboxQueue> = OnceLock::new();

fn try_reserve_outbox_bytes(
    retained_bytes: &Arc<AtomicUsize>,
    requested: usize,
    limit: usize,
) -> Option<OutboxBytePermit> {
    let mut current = retained_bytes.load(Ordering::Acquire);
    loop {
        let next = current.checked_add(requested)?;
        if next > limit {
            return None;
        }
        match retained_bytes.compare_exchange_weak(
            current,
            next,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                return Some(OutboxBytePermit {
                    retained_bytes: Arc::clone(retained_bytes),
                    bytes: requested,
                });
            }
            Err(observed) => current = observed,
        }
    }
}

pub(crate) fn outbox_to_packets(world: World, mut outbox: ResMut<NetworkOutbox>) {
    if outbox.is_empty() {
        return;
    }
    // Intent hook snapshot (owned, never holds resource guards across await).
    let intent_hooks: Vec<Arc<dyn IntentSendHook>> = world
        .get_resource::<IntentSendHooks>()
        .map(|hooks| hooks.snapshot())
        .unwrap_or_default();

    let queue = ORDERED_OUTBOX_TX.get_or_init(|| {
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<OrderedOutboxBatch>(ORDERED_OUTBOX_QUEUE_CAPACITY);
        let retained_bytes = Arc::new(AtomicUsize::new(0));
        SCECSAsync::runtime().spawn(async move {
            while let Some(batch) = rx.recv().await {
                process_outbox_batch(batch).await;
            }
        });
        OrderedOutboxQueue { tx, retained_bytes }
    });

    // 1) Reserve a send slot before taking intents: without a slot the whole batch stays
    //    in the outbox for a retry next tick (drain-then-try_send would silently drop batches when full).
    let slot = match queue.tx.clone().try_reserve_owned() {
        Ok(slot) => slot,
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            log::debug!(
                "ordered outbox slots saturated ({}); {} intents stay queued",
                ORDERED_OUTBOX_QUEUE_CAPACITY,
                outbox.pending()
            );
            return;
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            report_outbox_consumer_gone(outbox.pending());
            return;
        }
    };

    // 2) Admit the affordable prefix within the batch budget; leftover intents stay in the outbox (order kept).
    let admitted = outbox.admitted_prefix_len(
        ORDERED_OUTBOX_MAX_BATCH_ENTRIES,
        ORDERED_OUTBOX_MAX_BATCH_BYTES,
    );
    if admitted == 0 {
        drop(slot);
        return;
    }
    let retained_bytes = outbox
        .prefix_estimated_bytes(admitted)
        .saturating_add(
            intent_hooks
                .capacity()
                .saturating_mul(std::mem::size_of::<Arc<dyn IntentSendHook>>()),
        )
        .saturating_add(std::mem::size_of::<World>())
        .saturating_add(std::mem::size_of::<OrderedOutboxBatch>());
    let Some(byte_permit) = try_reserve_outbox_bytes(
        &queue.retained_bytes,
        retained_bytes,
        ORDERED_OUTBOX_MAX_RETAINED_BYTES,
    ) else {
        log::debug!(
            "ordered outbox byte budget saturated ({} bytes); {} intents stay queued",
            ORDERED_OUTBOX_MAX_RETAINED_BYTES,
            outbox.pending()
        );
        drop(slot);
        return;
    };
    let intents = outbox.take_admitted_prefix(
        ORDERED_OUTBOX_MAX_BATCH_ENTRIES,
        ORDERED_OUTBOX_MAX_BATCH_BYTES,
    );
    debug_assert_eq!(intents.len(), admitted);
    let batch = OrderedOutboxBatch {
        intents,
        intent_hooks,
        world,
        _byte_permit: byte_permit,
    };
    // The reserved slot cannot be lost between admission and send.
    slot.send(batch);
}

/// Rate-limited diagnostic for columns whose block deltas skip content versions.
fn report_delta_gap(key: ChunkKey, tracked_columns: usize) {
    log::warn!(
        "{}",
        t_log!(
            "console.outbox.gapped_column",
            column = format!("{key:?}"),
            tracked = tracked_columns
        )
    );
}

/// The ordered consumer only disappears when its runtime is shutting down.
/// Report it as a terminal state instead of a per-tick warning flood: the
/// intents stay queued and become visible through outbox admission receipts.
fn report_outbox_consumer_gone(pending: usize) {
    static REPORTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seen = REPORTED.fetch_add(1, Ordering::Relaxed);
    if !seen.is_multiple_of(200) {
        return;
    }
    log::error!(
        "{}",
        t_log!(
            "console.outbox.consumer_gone",
            pending = pending,
            reports = seen + 1
        )
    );
}

static ATTRIBUTE_SYNC_FRAME: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);

#[inline]
fn next_attribute_sync_frame() -> i64 {
    ATTRIBUTE_SYNC_FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Hunger-only attribute subset for `SyncHunger` (hunger / saturation /
/// exhaustion entries; the client merges by name). `None` when any entry
/// is missing (fail-closed: no partial-bar sync).
fn hunger_attributes_packet(
    entity_id: u64,
    attributes: &sc_packloader::definitions::attribute::EntityAttributes,
) -> Option<crate::protocol::server::entity::UpdateAttributes> {
    use sc_packloader::definitions::attribute::EntityAttributes as Keys;
    let (Some(hunger), Some(saturation), Some(exhaustion)) = (
        attributes.get(Keys::MAX_HUNGER),
        attributes.get(Keys::SATURATION),
        attributes.get(Keys::EXHAUSTION),
    ) else {
        return None;
    };
    let subset = sc_packloader::definitions::attribute::EntityAttributes::new();
    subset.insert(Keys::MAX_HUNGER.to_string(), hunger);
    subset.insert(Keys::SATURATION.to_string(), saturation);
    subset.insert(Keys::EXHAUSTION.to_string(), exhaustion);
    Some(crate::protocol::server::entity::UpdateAttributes {
        entity_id: sc_entity::MinecraftEntityId(entity_id),
        attributes: subset,
        frame: next_attribute_sync_frame(),
    })
}

/// Consumes one intent batch in order (veto -> map -> send packet by packet).
async fn process_outbox_batch(batch: OrderedOutboxBatch) {
    let OrderedOutboxBatch {
        intents,
        intent_hooks,
        world,
        _byte_permit: byte_permit,
    } = batch;
    // 1) Intent-level veto (game-layer hooks, awaited one by one; vetoed means untranslated).
    let mut kept: Vec<NetworkIntent> = Vec::with_capacity(intents.len());
    for intent in intents {
        if !intent_hooks.is_empty()
            && sc_game::net::dispatch_intent_hooks(&intent_hooks, &intent).await
        {
            continue;
        }
        kept.push(intent);
    }
    if kept.is_empty() {
        return;
    }

    // 2) Map intents -> packets (recipient resolution runs inside the task, fully synchronous).
    let players: Vec<EntityId> = world.entities_with_component::<PlayerConnection>();
    let runtime_routes = build_runtime_routes(&world, &kept);
    let mut sends: Vec<(EntityId, OutPacket)> = Vec::new();

    for intent in kept {
        match intent {
            NetworkIntent::MovePlayer(sc_game::net::MovePlayer {
                entity_id,
                x,
                y,
                z,
                yaw,
                pitch,
                head_yaw,
                on_ground,
                mode,
            }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                let packet = MovePlayer {
                    entity_id,
                    x,
                    y,
                    z,
                    pitch,
                    yaw,
                    head_yaw,
                    mode: to_move_mode(mode),
                    on_ground,
                    riding_entity_id: 0,
                    tick: 0,
                };
                match mode {
                    // Correction/teleport packets (RESPAWN/TELEPORT) go to the **player itself**
                    // (revertClientMotion / teleport only target the corrected player).
                    PlayerMoveMode::Reset | PlayerMoveMode::Teleport => {
                        if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                            sends.push((player, OutPacket::MovePlayer(packet)));
                        }
                    }
                    // Normal: broadcast to same-world viewers (excluding self).
                    PlayerMoveMode::Normal => {
                        for player in players.iter() {
                            let is_self = world
                                .get_component::<MinecraftEntityId>(player)
                                .map(|id| id.0 == entity_id)
                                .unwrap_or(false);
                            if !is_self && same_world(&world, player, &world_id) {
                                sends.push((*player, OutPacket::MovePlayer(packet.clone())));
                            }
                        }
                    }
                }
            }
            NetworkIntent::CorrectMovePrediction(sc_game::net::CorrectMovePrediction {
                entity_id,
                prediction_type,
                x,
                y,
                z,
                delta_x,
                delta_y,
                delta_z,
                rotation_x,
                rotation_z,
                on_ground,
                tick,
            }) => {
                // Rewind prediction correction only targets the predicting player itself.
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    use crate::protocol::server::movement::{
                        CorrectPlayerMovePrediction, PredictionType,
                    };
                    let prediction_type = match prediction_type {
                        sc_game::net::MovePredictionType::Player => PredictionType::Player,
                        sc_game::net::MovePredictionType::Vehicle => PredictionType::Vehicle,
                    };
                    sends.push((
                        player,
                        OutPacket::CorrectPlayerMovePrediction(CorrectPlayerMovePrediction {
                            prediction_type,
                            x,
                            y,
                            z,
                            delta_x,
                            delta_y,
                            delta_z,
                            vehicle_rotation_x: rotation_x,
                            vehicle_rotation_z: rotation_z,
                            vehicle_angular_velocity: None,
                            on_ground,
                            tick,
                        }),
                    ));
                }
            }
            NetworkIntent::MoveEntityAbsolute(sc_game::net::MoveEntityAbsolute {
                entity_id,
                x,
                y,
                z,
                yaw,
                pitch,
                head_yaw,
                on_ground,
            }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    // 只发给看得见它的人：视野外的实体不需要持续收状态（规则 11 的带宽侧）。
                    // Only those who see it: off-view entities must not keep streaming
                    // state.
                    if !sees_entity(&world, &runtime_routes, entity_id, player) {
                        continue;
                    }
                    sends.push((
                        *player,
                        OutPacket::MoveEntityAbsolute(MoveEntityAbsolute {
                            entity_id,
                            x,
                            y,
                            z,
                            pitch,
                            head_yaw,
                            yaw,
                            on_ground,
                            teleport: false,
                            force_move_local_entity: false,
                            force_completion: false,
                        }),
                    ));
                }
            }
            NetworkIntent::SetEntityMotion(sc_game::net::SetEntityMotion {
                entity_id,
                x,
                y,
                z,
            }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((
                        *player,
                        OutPacket::SetEntityMotion(SetEntityMotion {
                            entity_id,
                            motion_x: x,
                            motion_y: y,
                            motion_z: z,
                            tick: 0,
                        }),
                    ));
                }
            }
            NetworkIntent::RemoveEntity(sc_game::net::RemoveEntity { entity_id }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    if !sees_entity(&world, &runtime_routes, entity_id, player) {
                        continue;
                    }
                    sends.push((*player, OutPacket::RemoveEntity(RemoveEntity { entity_id })));
                }
            }
            NetworkIntent::UpdateBlock(sc_game::net::UpdateBlock {
                world_id,
                dimension,
                incarnation,
                generation,
                x,
                y,
                z,
                runtime_id,
                flags,
                layer,
            }) => {
                let key = ChunkKey::new(dimension, ChunkPosition::from_world(x, z));
                for player in players
                    .iter()
                    .filter(|p| same_chunk_world(&world, p, &world_id))
                {
                    let ticket = if let Some(view) = world.get_component::<ChunkView>(player) {
                        let mut data = view.write();
                        if data.world_id != world_id || data.dimension != dimension {
                            continue;
                        }
                        let Some(baseline) = data.delivery_ledger.get(&key).copied() else {
                            // A later baseline must either include this
                            // fact or fail its final generation check.
                            continue;
                        };
                        if baseline.incarnation != incarnation {
                            data.request_refresh(key);
                            continue;
                        }
                        if generation <= baseline.generation {
                            continue;
                        }
                        // §10.3: a delta that skips content versions can only carry
                        // its own block, so an older edit of another position in the
                        // same column stays unapplied until the column is refreshed.
                        // Count it (bounded per connection) instead of assuming the
                        // case never happens; the counter is the trigger evidence a
                        // bounded delta journal would need.
                        if generation > baseline.generation + 1 && data.note_delta_gap(key) {
                            report_delta_gap(key, data.delta_gap_column_count());
                        }
                        let epoch = data.epoch;
                        drop(data);
                        Some(BlockDeliveryTicket {
                            view,
                            world_id: world_id.clone(),
                            key,
                            epoch,
                            incarnation,
                            generation,
                        })
                    } else if same_world(&world, player, &world_id) {
                        None
                    } else {
                        continue;
                    };
                    sends.push((
                        *player,
                        OutPacket::UpdateBlock(
                            UpdateBlock {
                                x,
                                y,
                                z,
                                block_runtime_id: runtime_id,
                                flags,
                                layer,
                            },
                            ticket,
                        ),
                    ));
                }
            }
            NetworkIntent::PlaySound(sc_game::net::PlaySound {
                world_id,
                cue,
                data,
                x,
                y,
                z,
            }) => {
                // 具名音效（进食/打嗝）走 0x56：客户端按 `sounds.json` 名字解析，
                // 而 0x7b 是"世界音效事件"通道，名字要命中事件表才发声。
                //
                // Named sounds (eating, burping) ride 0x56, where the client resolves
                // the `sounds.json` name; 0x7b is the level-sound-event channel whose
                // names must hit the event table to make any noise.
                if sound_is_named(&cue) {
                    let packet = PlaySound {
                        name: sound_name(&cue).to_owned(),
                        x,
                        y,
                        z,
                        volume: 1.0,
                        pitch: 1.0,
                    };
                    for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                        sends.push((*player, OutPacket::NamedSound(packet.clone())));
                    }
                    continue;
                }
                let packet = LevelSoundEvent {
                    sound: sound_name(&cue).to_owned(),
                    x,
                    y,
                    z,
                    // Place sound data = block runtime id.
                    extra_data: data,
                    // The default actor identifier is ":".
                    entity_type: ":".to_owned(),
                    is_baby_mob: false,
                    is_global: false,
                    entity_unique_id: -1,
                    fire_at_position: None,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::LevelSoundEvent(packet.clone())));
                }
            }
            NetworkIntent::PlayParticle(sc_game::net::PlayParticle {
                world_id,
                cue,
                data,
                x,
                y,
                z,
            }) => {
                let packet = LevelEvent {
                    event_id: particle_event_id(cue),
                    x,
                    y,
                    z,
                    data,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::LevelEvent(packet.clone())));
                }
            }
            NetworkIntent::BlockBreakProgress(sc_game::net::BlockBreakProgress {
                world_id,
                cue,
                data,
                x,
                y,
                z,
            }) => {
                let packet = LevelEvent {
                    event_id: block_break_event_id(cue),
                    x,
                    y,
                    z,
                    data,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::LevelEvent(packet.clone())));
                }
            }
            NetworkIntent::PlayBlockAnimation(sc_game::net::PlayBlockAnimation {
                world_id,
                cue,
                data,
                x,
                y,
                z,
            }) => {
                let packet = BlockEvent {
                    x,
                    y,
                    z,
                    event_type: match cue {
                        sc_game::net::BlockAnimationCue::ChestLid => {
                            BlockEvent::TYPE_CHANGE_CHEST_STATE
                        }
                    },
                    event_data: data,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::BlockEvent(packet.clone())));
                }
            }
            NetworkIntent::SpawnLivingEntity(sc_game::net::SpawnLivingEntity {
                world_id,
                runtime_id,
                identifier,
                x,
                y,
                z,
                motion_x,
                motion_y,
                motion_z,
                yaw,
                pitch,
                head_yaw,
                width,
                height,
                health,
                scale,
                has_gravity,
                name_tag,
                name_tag_always_visible,
                viewers,
            }) => {
                // Living entities use the raw feet y (like MoveEntityAbsolute);
                // the item actor's +0.125 is that actor's own render origin only.
                let mut metadata = mob_actor_metadata(
                    health,
                    scale,
                    has_gravity,
                    width,
                    height,
                    name_tag.as_deref(),
                    name_tag_always_visible,
                );
                if let Some(mob_entity) = runtime_entity(&runtime_routes, runtime_id) {
                    let on_fire = world
                        .get_component::<sc_game::damage::OnFire>(&mob_entity)
                        .is_some_and(|fire| fire.is_on_fire());
                    let fire_immune = world
                        .get_component::<sc_packloader::entity::component::FireImmune>(&mob_entity)
                        .is_some();
                    metadata.set_flag(EntityFlags::ONFIRE, on_fire);
                    metadata.set_flag(EntityFlags::FIRE_IMMUNE, fire_immune);
                    if let Some(freezing) =
                        world.get_component::<sc_game::damage::Freezing>(&mob_entity)
                    {
                        let strength = freezing.strength();
                        if strength > 0.0 {
                            metadata.set_float(EntityKeys::FREEZING_EFFECT_STRENGTH, strength);
                        }
                    }
                }
                let packet = AddEntity {
                    entity_unique_id: runtime_id as i64,
                    entity_runtime_id: runtime_id,
                    identifier: identifier.to_string(),
                    x,
                    y,
                    z,
                    motion_x,
                    motion_y,
                    motion_z,
                    pitch,
                    yaw,
                    head_yaw,
                    body_yaw: yaw,
                    metadata,
                };
                // 介绍事实是定向的：收件人来自游戏域算好的可见集，而不是本层的世界广播。
                // 这样“客户端还没这个区块就先收到实体”的情况不可能发生。
                // Intros are addressed by the game domain's viewer set, which makes
                // "an entity introduced into a chunk the client lacks" impossible.
                for player in resolved_viewers(&runtime_routes, &viewers) {
                    sends.push((player, OutPacket::AddEntity(packet.clone())));
                }
                let _ = world_id;
            }
            NetworkIntent::HideEntityFromViewers(sc_game::net::HideEntityFromViewers {
                runtime_id, viewers, ..
            }) => {
                // 撤销可见性：同一个 RemoveEntity 包，收件人是这批失去视野的玩家。
                // Revoking visibility: the same RemoveEntity packet, addressed to the
                // players who just lost it.
                let packet = RemoveEntity {
                    entity_id: runtime_id,
                };
                for player in resolved_viewers(&runtime_routes, &viewers) {
                    sends.push((player, OutPacket::RemoveEntity(packet.clone())));
                }
            }
            NetworkIntent::SpawnItemEntity(sc_game::net::SpawnItemEntity {
                world_id,
                runtime_id,
                x,
                y,
                z,
                motion_x,
                motion_y,
                motion_z,
                stack,
            }) => {
                let packet = AddItemEntity {
                    entity_unique_id: runtime_id as i64,
                    entity_runtime_id: runtime_id,
                    item: stack_to_item_data(stack),
                    x,
                    // Network y = entity y +
                    // baseOffset (EntityItem = 0.125, the item actor render origin).
                    y: y + ITEM_ACTOR_BASE_OFFSET,
                    z,
                    motion_x,
                    motion_y,
                    motion_z,
                    metadata: item_actor_metadata(),
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::AddItemEntity(packet.clone())));
                }
            }
            NetworkIntent::MoveItemEntity(sc_game::net::MoveItemEntity {
                world_id,
                runtime_id,
                x,
                y,
                z,
                on_ground,
            }) => {
                // Ordered existence check (game domain is authoritative): dropped items already
                // removed (picked up / expired / merged / lifetime) are skipped, so the client
                let exists = world
                    .get_resource::<sc_game::item_drop::ItemDropStore>()
                    .map(|store| store.contains(&world_id, runtime_id))
                    .unwrap_or(false);
                if !exists {
                    continue;
                }
                let packet = MoveEntityAbsolute {
                    entity_id: runtime_id,
                    x,
                    // Non-player entities carry baseOffset on network y
                    // (same y as AddItemActor).
                    y: y + ITEM_ACTOR_BASE_OFFSET,
                    z,
                    pitch: 0.0,
                    head_yaw: 0.0,
                    yaw: 0.0,
                    on_ground,
                    teleport: false,
                    force_move_local_entity: false,
                    force_completion: false,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::MoveEntityAbsolute(packet.clone())));
                }
            }
            NetworkIntent::DespawnItemEntity(sc_game::net::DespawnItemEntity {
                world_id,
                runtime_id,
            }) => {
                let packet = RemoveEntity {
                    entity_id: runtime_id,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::RemoveEntity(packet.clone())));
                }
            }
            NetworkIntent::UpdateItemStackSize(sc_game::net::UpdateItemStackSize {
                world_id,
                runtime_id,
                count,
            }) => {
                // Item merge: broadcast ActorEvent UPDATE_STACK_SIZE to sync
                // the new stack size of surviving drops (no entity respawn).
                let packet = EntityEvent {
                    entity_runtime_id: runtime_id,
                    event_type: actor_event::UPDATE_STACK_SIZE,
                    data: count as i32,
                    fire_at_position: None,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::EntityEvent(packet.clone())));
                }
            }
            NetworkIntent::TakeItemEntity(sc_game::net::TakeItemEntity {
                world_id,
                runtime_id,
                target_entity_id,
            }) => {
                let packet = TakeItemEntity {
                    item_entity_id: runtime_id,
                    target_entity_id,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::TakeItemEntity(packet.clone())));
                }
            }
            NetworkIntent::UpdateInventorySlot(sc_game::net::UpdateInventorySlot {
                entity_id,
                slot,
                stack,
            }) => {
                // Per-slot InventorySlotPacket, sent only to the backpack owner
                // (picked-up items show up immediately).
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                sends.push((
                    player,
                    OutPacket::InventorySlot(InventorySlot {
                        full_container_name_id: None,
                        full_container_dynamic_id: None,
                        container_id: InventoryContent::SPECIAL_INVENTORY,
                        slot,
                        item: stack_to_item_data(stack),
                    }),
                ));
            }
            NetworkIntent::SyncHeldItem(sc_game::net::SyncHeldItem {
                entity_id,
                slot,
                stack,
            }) => {
                // Authoritative held-item copy: refreshes the in-hand/hotbar item so
                // in-place state changes (durability) become visible.
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                sends.push((
                    player,
                    OutPacket::MobEquipment(MobEquipment {
                        runtime_entity_id: entity_id,
                        item: stack_to_item_data(stack),
                        hotbar_slot: slot,
                        inventory_slot: slot,
                        window_id: 0,
                    }),
                ));
            }
            NetworkIntent::ResyncInventory(sc_game::net::ResyncInventory { entity_id }) => {
                // Authoritative resync: resolve the player entity from the runtime id, read its
                // PlayerInventory -> encode a 36-slot InventoryContent back to itself (rolls back client prediction).
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                let Some(inventory) = world.get_component::<sc_item::PlayerInventory>(&player)
                else {
                    continue;
                };
                sends.push((player, full_inventory_content(&inventory)));
            }
            NetworkIntent::OpenPlayerInventory(sc_game::net::OpenPlayerInventory { entity_id }) => {
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                let Some(transform) = world.get_component::<sc_entity::motion::Transform>(&player)
                else {
                    continue;
                };
                let position = transform.read().position;
                sends.push((
                    player,
                    OutPacket::ContainerOpen(ContainerOpen::player_inventory(
                        position.x.floor() as i32,
                        position.y.floor() as i32,
                        position.z.floor() as i32,
                        entity_id,
                    )),
                ));
                let Some(inventory) = world.get_component::<sc_item::PlayerInventory>(&player)
                else {
                    continue;
                };
                sends.push((player, full_inventory_content(&inventory)));
            }
            NetworkIntent::ClosePlayerInventory(sc_game::net::ClosePlayerInventory {
                entity_id,
                window_id,
                container_type,
            }) => {
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                if let Some(conn) = world.get_component::<PlayerConnection>(&player) {
                    conn.clear_container_window(window_id);
                }
                sends.push((
                    player,
                    OutPacket::ContainerClose(ContainerClose {
                        window_id,
                        container_type,
                        // A client-confirmation close packet carries serverInitiated=false.
                        // serverInitiated=false.
                        was_server_initiated: false,
                    }),
                ));
            }
            NetworkIntent::OpenCraftingStation(sc_game::net::OpenCraftingStation {
                entity_id,
                station,
                window_id,
                container_type,
                x,
                y,
                z,
            }) => {
                // Window type resolved from the workstation decl by game at
                // open time; the network layer only encodes it.
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    if let Some(conn) = world.get_component::<PlayerConnection>(&player) {
                        conn.clear_container_window(window_id);
                    }
                    sends.push((
                        player,
                        OutPacket::ContainerOpen(ContainerOpen {
                            window_id,
                            container_type,
                            x,
                            y,
                            z,
                            // ContainerOpenPacket defaults targetActorID to -1;
                            // a block holder (e.g. workbench) leaves it unset, so -1 is sent as-is.
                            // Only the player-backpack packet carries the real runtime id.
                            entity_id: -1,
                        }),
                    ));
                    // Opening a crafting table sends containerId=window id with the 9 current
                    // grid slots (see the FCN note on `workbench_grid_content`). This path
                    // does not resend main inventory/armor/offhand.
                    if station == sc_recipe::StationKind::CraftingTable {
                        let slots: Vec<ItemData> =
                            sc_game::craft_inventory::grid_snapshot(&world, player)
                                .into_iter()
                                .map(|(_, stack)| stack_to_item_data(stack))
                                .collect();
                        sends.push((player, workbench_grid_content(window_id, slots)));
                    }
                }
            }
            NetworkIntent::OpenContainerWindow(sc_game::net::OpenContainerWindow {
                entity_id,
                window_id,
                container_type,
                x,
                y,
                z,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    if let Some(conn) = world.get_component::<PlayerConnection>(&player) {
                        conn.clear_container_window(window_id);
                    }
                    sends.push((
                        player,
                        OutPacket::ContainerOpen(ContainerOpen {
                            window_id,
                            container_type,
                            x,
                            y,
                            z,
                            entity_id: -1,
                        }),
                    ));
                }
            }
            NetworkIntent::SyncFurnaceProgress(sc_game::net::SyncFurnaceProgress {
                entity_id,
                window_id,
                cook_ticks,
                lit_ticks,
                lit_duration,
            }) => {
                // One progress value per furnace property (0 = cook count,
                // 1 = lit time, 2 = lit duration); the client drives the
                // arrow and flame icons from them.
                // Diff-based delivery: only send properties whose value actually changed.
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                let conn = world.get_component::<PlayerConnection>(&player);
                for (property, value) in [
                    (ContainerSetData::FURNACE_TICK_COUNT, cook_ticks as i32),
                    (ContainerSetData::FURNACE_LIT_TIME, lit_ticks as i32),
                    (ContainerSetData::FURNACE_LIT_DURATION, lit_duration as i32),
                ] {
                    let should_send = conn
                        .as_ref()
                        .map(|c| c.track_container_property(window_id, property, value))
                        .unwrap_or(true);
                    if should_send {
                        sends.push((
                            player,
                            OutPacket::ContainerSetData(ContainerSetData {
                                window_id,
                                property,
                                value,
                            }),
                        ));
                    }
                }
            }
            NetworkIntent::SyncFurnaceWindow(sc_game::net::SyncFurnaceWindow {
                entity_id,
                window_id,
                station: _,
                input,
                fuel,
                result,
            }) => {
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                let slots = [input, fuel, result].map(stack_to_item_data);
                sends.push((player, furnace_window_content(window_id, slots)));
            }
            NetworkIntent::SyncChestWindow(sc_game::net::SyncChestWindow {
                entity_id,
                window_id,
                slots,
            }) => {
                let Some(player) = runtime_entity(&runtime_routes, entity_id) else {
                    continue;
                };
                let item_data_slots = slots.into_iter().map(stack_to_item_data).collect();
                sends.push((player, chest_window_content(window_id, item_data_slots)));
            }
            NetworkIntent::CraftResponse(sc_game::net::CraftResponse {
                slots,
                entity_id,
                request_id,
                success,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((
                        player,
                        OutPacket::ItemStackResponse(
                            crate::protocol::server::crafting_response::ItemStackResponse {
                                slots: slots.clone(),
                                request_id,
                                success,
                            },
                        ),
                    ));
                    for slot in slots {
                        if success {
                            continue;
                        }
                        use sc_game::craft_inventory::CraftContainer as C;
                        let (container_id, full_container_name_id) = match slot.container {
                            C::Inventory | C::CombinedInventory | C::Hotbar => (0, 29),
                            C::Grid => (0x7c, 13),
                            C::Cursor => (0x7c, 59),
                            C::Output => (0x7c, 60),
                            // Furnace/Chest slots sync via SyncFurnaceWindow/SyncChestWindow, never through
                            // ItemStackResponse updates (see `updates()`).
                            C::Furnace | C::Chest => continue,
                        };
                        let mut item = stack_to_item_data(slot.stack);
                        item.has_net_id = slot.net_id != 0;
                        item.net_id = slot.net_id;
                        sends.push((
                            player,
                            OutPacket::InventorySlot(InventorySlot {
                                container_id,
                                slot: slot.slot,
                                item,
                                full_container_name_id: Some(full_container_name_id),
                                full_container_dynamic_id: slot.dynamic,
                            }),
                        ));
                    }
                }
            }
            NetworkIntent::CorrectBlockPrediction(sc_game::net::CorrectBlockPrediction {
                entity_id,
                x,
                y,
                z,
                runtime_id,
                flags,
                layer,
                ..
            }) => {
                // Only the predicting player itself: other viewers always see authoritative
                // state and need no rollback. Deliberately ticketless (a revert is current
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((
                        player,
                        OutPacket::UpdateBlock(
                            UpdateBlock {
                                x,
                                y,
                                z,
                                block_runtime_id: runtime_id,
                                flags,
                                layer,
                            },
                            None,
                        ),
                    ));
                }
            }
            NetworkIntent::SyncHealth(sc_game::net::SyncHealth { entity_id }) => {
                // Authoritative health bar: read the live `EntityAttributes` and
                // send the full table (same wire shape as login sync).
                let Some(route) = runtime_routes.get(&entity_id) else {
                    continue;
                };
                let Some(world_id) = route.world_id.clone() else {
                    continue;
                };
                let Some(attributes) = world
                    .get_component::<sc_packloader::definitions::attribute::EntityAttributes>(
                        &route.entity,
                    )
                else {
                    continue;
                };
                let packet = crate::protocol::server::entity::UpdateAttributes {
                    entity_id: sc_entity::MinecraftEntityId(entity_id),
                    attributes: (*attributes).clone(),
                    frame: next_attribute_sync_frame(),
                };
                // Self first (own health bar), then same-world viewers.
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((player, OutPacket::UpdateAttributes(packet.clone())));
                }
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    let is_self = world
                        .get_component::<MinecraftEntityId>(player)
                        .map(|id| id.0 == entity_id)
                        .unwrap_or(false);
                    if !is_self {
                        sends.push((*player, OutPacket::UpdateAttributes(packet.clone())));
                    }
                }
            }
            NetworkIntent::SyncHunger(sc_game::net::SyncHunger { entity_id }) => {
                // Hunger-only subset: same routing as health, smaller packet.
                let Some(route) = runtime_routes.get(&entity_id) else {
                    continue;
                };
                let Some(world_id) = route.world_id.clone() else {
                    continue;
                };
                let Some(attributes) = world
                    .get_component::<sc_packloader::definitions::attribute::EntityAttributes>(
                        &route.entity,
                    )
                else {
                    continue;
                };
                let Some(packet) = hunger_attributes_packet(entity_id, &attributes) else {
                    continue;
                };
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((player, OutPacket::UpdateAttributes(packet.clone())));
                }
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    let is_self = world
                        .get_component::<MinecraftEntityId>(player)
                        .map(|id| id.0 == entity_id)
                        .unwrap_or(false);
                    if !is_self {
                        sends.push((*player, OutPacket::UpdateAttributes(packet.clone())));
                    }
                }
            }
            NetworkIntent::HurtEntity(sc_game::net::HurtEntity { entity_id, fatal }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                let packet = EntityEvent {
                    entity_runtime_id: entity_id,
                    event_type: if fatal {
                        actor_event::DEATH
                    } else {
                        actor_event::HURT
                    },
                    data: 0,
                    fire_at_position: None,
                };
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    sends.push((*player, OutPacket::EntityEvent(packet.clone())));
                }
                // Self also needs the animation when it is a player viewer.
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    let already = players
                        .iter()
                        .any(|p| *p == player && same_world(&world, p, &world_id));
                    if !already {
                        sends.push((player, OutPacket::EntityEvent(packet)));
                    }
                }
            }
            NetworkIntent::RespawnPlayer(sc_game::net::RespawnPlayer { entity_id, x, y, z }) => {
                // Death-screen dismiss: only the respawning player reloads.
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((
                        player,
                        OutPacket::Respawn(Respawn {
                            x,
                            y,
                            z,
                            state: Respawn::STATE_READY_TO_SPAWN,
                            entity_id,
                        }),
                    ));
                }
            }
            NetworkIntent::SyncPlayerSwimming(sc_game::net::SyncPlayerSwimming {
                entity_id,
                is_swimming,
            }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                let mut metadata: Vec<EntityMetadataEntry> = Vec::new();
                // Preserve default player actor flags on SetEntityData.
                // Key 0 (FLAGS) replaces the entire 64-bit mask on the client:
                // zeroing flags clears GRAVITY (causing continuous upward flight/floating)
                // and clears BREATHING (causing false underwater bubble HUD).
                write_player_state_flags(&mut metadata, &world, &runtime_routes, entity_id, is_swimming);
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    if let Some(attrs) = world
                        .get_component::<sc_packloader::definitions::attribute::EntityAttributes>(
                        &player,
                    ) {
                        if let Some(air) =
                            attrs.get(sc_packloader::definitions::attribute::EntityAttributes::AIR)
                        {
                            metadata.set_short(EntityKeys::AIR, air.current_value as i16);
                            metadata.set_short(EntityKeys::MAX_AIR, air.max_value as i16);
                        }
                    }
                }
                let packet = SetEntityData {
                    entity_runtime_id: entity_id,
                    metadata,
                    frame: 0,
                };
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((player, OutPacket::SetEntityData(packet.clone())));
                }
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    let is_self = world
                        .get_component::<MinecraftEntityId>(player)
                        .map(|id| id.0 == entity_id)
                        .unwrap_or(false);
                    if !is_self {
                        sends.push((*player, OutPacket::SetEntityData(packet.clone())));
                    }
                }
            }
            NetworkIntent::SyncUsingItem(sc_game::net::SyncUsingItem { entity_id }) => {
                // 只翻 USING_ITEM 一位，但掩码必须整张重写，故与游泳通道共用构建器。
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                let is_swimming = runtime_entity(&runtime_routes, entity_id)
                    .and_then(|player| world.get_component::<sc_game::movement::Swimming>(&player))
                    .is_some_and(|swimming| swimming.is_swimming());
                let mut metadata: Vec<EntityMetadataEntry> = Vec::new();
                write_player_state_flags(&mut metadata, &world, &runtime_routes, entity_id, is_swimming);
                let packet = SetEntityData {
                    entity_runtime_id: entity_id,
                    metadata,
                    frame: 0,
                };
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((player, OutPacket::SetEntityData(packet.clone())));
                }
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    let is_self = world
                        .get_component::<MinecraftEntityId>(player)
                        .map(|id| id.0 == entity_id)
                        .unwrap_or(false);
                    if !is_self {
                        sends.push((*player, OutPacket::SetEntityData(packet.clone())));
                    }
                }
            }
            NetworkIntent::BroadcastEntityFeed(sc_game::net::BroadcastEntityFeed {
                world_id,
                entity_id,
                data,
            }) => {
                // 参照 PowerNukkitX `ActorEventHandler`：把校验后的 `EntityEvent(FEED)`
                // 回发给进食玩家本人并广播给同世界观察者，触发客户端咀嚼音效与食物碎屑粒子。
                let packet = EntityEvent {
                    entity_runtime_id: entity_id,
                    event_type: actor_event::FEED,
                    data,
                    fire_at_position: None,
                };
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((player, OutPacket::EntityEvent(packet.clone())));
                }
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    let is_self = world
                        .get_component::<MinecraftEntityId>(player)
                        .map(|id| id.0 == entity_id)
                        .unwrap_or(false);
                    if !is_self {
                        sends.push((*player, OutPacket::EntityEvent(packet.clone())));
                    }
                }
            }
            NetworkIntent::CompleteItemUse(sc_game::net::CompleteItemUse {
                entity_id,
                item_runtime_id,
                method,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    let item_use_method = match method {
                        sc_game::net::ItemUseMethodCue::Eat => {
                            crate::protocol::server::item::item_use_method::EAT
                        }
                    };
                    sends.push((
                        player,
                        OutPacket::CompletedUsingItem(
                            crate::protocol::server::item::CompletedUsingItem {
                                item_id: item_runtime_id,
                                item_use_method,
                            },
                        ),
                    ));
                }
            }
            NetworkIntent::SyncAirSupply(sc_game::net::SyncAirSupply {
                entity_id,
                air_supply,
                max_air,
                is_breathing,
            }) => {
                let Some(world_id) = runtime_world(&runtime_routes, entity_id) else {
                    continue;
                };
                let is_swimming = runtime_entity(&runtime_routes, entity_id)
                    .and_then(|player| world.get_component::<sc_game::movement::Swimming>(&player))
                    .map(|s| s.is_swimming())
                    .unwrap_or(false);

                let mut metadata: Vec<EntityMetadataEntry> = Vec::new();
                write_player_state_flags(
                    &mut metadata,
                    &world,
                    &runtime_routes,
                    entity_id,
                    is_swimming,
                );
                metadata.set_flag(EntityFlags::BREATHING, is_breathing);
                metadata.set_short(EntityKeys::AIR, air_supply);
                metadata.set_short(EntityKeys::MAX_AIR, max_air);

                let packet = SetEntityData {
                    entity_runtime_id: entity_id,
                    metadata,
                    frame: 0,
                };
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((player, OutPacket::SetEntityData(packet.clone())));
                }
                for player in players.iter().filter(|p| same_world(&world, p, &world_id)) {
                    let is_self = world
                        .get_component::<MinecraftEntityId>(player)
                        .map(|id| id.0 == entity_id)
                        .unwrap_or(false);
                    if !is_self {
                        sends.push((*player, OutPacket::SetEntityData(packet.clone())));
                    }
                }
            }
            NetworkIntent::SyncOnFire(sc_game::net::SyncOnFire { entity_id, on_fire }) => {
                emit_actor_state_metadata(
                    &world,
                    &runtime_routes,
                    &players,
                    entity_id,
                    Some(on_fire),
                    None,
                    &mut sends,
                );
            }
            NetworkIntent::SyncFreezing(sc_game::net::SyncFreezing {
                entity_id,
                strength,
            }) => {
                emit_actor_state_metadata(
                    &world,
                    &runtime_routes,
                    &players,
                    entity_id,
                    None,
                    Some(strength),
                    &mut sends,
                );
            }
            NetworkIntent::BeginDimensionTransition(sc_game::net::BeginDimensionTransition {
                entity_id,
                operation_id,
                to_wire_dimension,
                target_x,
                target_y,
                target_z,
                needs_transit_bounce,
                respawn,
                ..
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    if let Some(connection) = world.get_component::<PlayerConnection>(&player) {
                        let pkt = connection.begin_dimension_transition(
                            operation_id,
                            to_wire_dimension,
                            (target_x, target_y, target_z),
                            needs_transit_bounce,
                            respawn,
                        );
                        sends.push((player, OutPacket::ChangeDimension(pkt)));
                        if !needs_transit_bounce {
                            let radius = world
                                .get_component::<ChunkView>(&player)
                                .map(|v| ((v.read().radius.max(1) + 1) * 16) as u32)
                                .unwrap_or(176);
                            sends.push((
                                player,
                                OutPacket::NetworkChunkPublisherUpdate(
                                    crate::protocol::server::chunk::NetworkChunkPublisherUpdate {
                                        x: target_x.floor() as i32,
                                        y: target_y.floor() as i32,
                                        z: target_z.floor() as i32,
                                        radius,
                                        saved_chunks: Vec::new(),
                                    },
                                ),
                            ));
                            sends.push((player, OutPacket::ResumeChunkView));
                        }
                    }
                }
            }
            NetworkIntent::AbortDimensionTransition(sc_game::net::AbortDimensionTransition {
                entity_id,
                operation_id,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    if let Some(connection) = world.get_component::<PlayerConnection>(&player) {
                        connection.abort_dimension_transition(operation_id);
                    }
                }
            }
            NetworkIntent::FinishDimensionTransition(sc_game::net::FinishDimensionTransition {
                entity_id,
                operation_id,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    if let Some(connection) = world.get_component::<PlayerConnection>(&player) {
                        connection.abort_dimension_transition(operation_id);
                    }
                    if let Some(view) = world.get_component::<ChunkView>(&player) {
                        let (center, radius) = {
                            let data = view.read();
                            (data.center, ((data.radius.max(1) + 1) * 16) as u32)
                        };
                        let y = world
                            .get_component::<sc_entity::motion::Transform>(&player)
                            .map(|tf| tf.inner.read().position.y.floor() as i32)
                            .unwrap_or(64);
                        sends.push((
                            player,
                            OutPacket::NetworkChunkPublisherUpdate(
                                crate::protocol::server::chunk::NetworkChunkPublisherUpdate {
                                    x: center.x * 16 + 8,
                                    y,
                                    z: center.z * 16 + 8,
                                    radius,
                                    saved_chunks: Vec::new(),
                                },
                            ),
                        ));
                    }
                    sends.push((
                        player,
                        OutPacket::PlayStatus(crate::protocol::server::login::PlayStatus {
                            status: crate::protocol::server::login::PlayStatus::PLAYER_SPAWN,
                        }),
                    ));
                    // Bedrock 1.19.50+ locks player movement for up to 10s after ChangeDimension
                    // until the server sends PlayerAction(DIMENSION_CHANGE_ACK / SUCCESS = 14).
                    sends.push((
                        player,
                        OutPacket::PlayerAction(crate::protocol::client::action::PlayerAction {
                            runtime_entity_id: entity_id,
                            action:
                                crate::protocol::client::action::PlayerActionType::DIMENSION_CHANGE_ACK,
                            block_x: 0,
                            block_y: 0,
                            block_z: 0,
                            result_x: 0,
                            result_y: 0,
                            result_z: 0,
                            face: 0,
                        }),
                    ));
                }
            }
            NetworkIntent::SyncGamemode(sc_game::net::SyncGamemode {
                entity_id,
                gamemode,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((
                        player,
                        OutPacket::SetPlayerGameType(SetPlayerGameType { gamemode }),
                    ));
                }
            }
            NetworkIntent::SyncSpawnAndTime(sc_game::net::SyncSpawnAndTime {
                entity_id,
                wire_dimension,
                spawn_x,
                spawn_y,
                spawn_z,
                time,
                difficulty,
            }) => {
                if let Some(player) = runtime_entity(&runtime_routes, entity_id) {
                    sends.push((
                        player,
                        OutPacket::SetSpawnPosition(SetSpawnPosition {
                            spawn_type: SetSpawnPosition::TYPE_WORLD_SPAWN,
                            x: spawn_x,
                            y: spawn_y,
                            z: spawn_z,
                            dimension: wire_dimension,
                            spawn_block_position: None,
                        }),
                    ));
                    sends.push((player, OutPacket::SetTime(SetTime { time })));
                    sends.push((
                        player,
                        OutPacket::SetDifficulty(SetDifficulty {
                            difficulty: difficulty.max(0) as u32,
                        }),
                    ));
                }
            }
        }
    }

    if sends.is_empty() {
        return;
    }
    // 3) Send packets (packet-level hooks run inside send_packet).
    //
    // One failed connection only terminates that connection (admit_prepared already spent
    // the encryption counter and scheduled the close); never `break` the whole batch, or one
    let mut failed_targets = 0usize;
    for (target, mut packet) in sends {
        let Some(connection) = world.get_component::<PlayerConnection>(&target) else {
            continue;
        };
        if let Some(profile) = connection.protocol_profile() {
            translate_packet_for_profile(&mut packet, &profile);
        }
        let result = match packet {
            OutPacket::ItemStackResponse(p) => connection.send_packet(p, true).await,
            OutPacket::MovePlayer(p) => connection.send_packet(p, true).await,
            OutPacket::MoveEntityAbsolute(p) => connection.send_packet(p, true).await,
            OutPacket::CorrectPlayerMovePrediction(p) => connection.send_packet(p, true).await,
            OutPacket::SetEntityMotion(p) => connection.send_packet(p, true).await,
            OutPacket::RemoveEntity(p) => connection.send_packet(p, true).await,
            OutPacket::AddEntity(p) => connection.send_packet(p, true).await,
            OutPacket::AddItemEntity(p) => connection.send_packet(p, true).await,
            OutPacket::TakeItemEntity(p) => connection.send_packet(p, true).await,
            OutPacket::EntityEvent(p) => connection.send_packet(p, true).await,
            OutPacket::CompletedUsingItem(p) => connection.send_packet(p, true).await,
            OutPacket::Respawn(p) => connection.send_packet(p, true).await,
            OutPacket::UpdateAttributes(p) => connection.send_packet(p, true).await,
            OutPacket::LevelEvent(p) => connection.send_packet(p, true).await,
            OutPacket::LevelSoundEvent(p) => connection.send_packet(p, true).await,
            OutPacket::NamedSound(p) => connection.send_packet(p, true).await,
            OutPacket::UpdateBlock(p, Some(ticket)) => connection
                .send_packet_with_checked_outcome(p, true, |plain, permit, trace| {
                    let mut data = ticket.view.write();
                    if data.epoch != ticket.epoch
                        || data.world_id != ticket.world_id
                        || data.dimension != ticket.key.dimension
                    {
                        return Ok(PacketSendOutcome::StaleContext);
                    }
                    let Some(baseline) = data.delivery_ledger.get(&ticket.key).copied() else {
                        return Ok(PacketSendOutcome::StaleContent);
                    };
                    if baseline.incarnation != ticket.incarnation {
                        data.request_refresh(ticket.key);
                        return Ok(PacketSendOutcome::StaleContent);
                    }
                    if ticket.generation <= baseline.generation {
                        return Ok(PacketSendOutcome::StaleContent);
                    }
                    connection.admit_prepared(plain, true, permit, trace)?;
                    Ok(PacketSendOutcome::Queued)
                })
                .await
                .map(|_| ()),
            OutPacket::UpdateBlock(p, None) => connection.send_packet(p, true).await,
            OutPacket::BlockEvent(p) => connection.send_packet(p, true).await,
            OutPacket::ContainerOpen(p) => connection.send_packet(p, true).await,
            OutPacket::ContainerClose(p) => connection.send_packet(p, true).await,
            OutPacket::InventoryContent(p) => connection.send_packet(p, true).await,
            OutPacket::InventorySlot(p) => connection.send_packet(p, true).await,
            OutPacket::MobEquipment(p) => connection.send_packet(p, true).await,
            OutPacket::ContainerSetData(p) => connection.send_packet(p, true).await,
            OutPacket::SetEntityData(p) => connection.send_packet(p, true).await,
            OutPacket::ChangeDimension(p) => connection.send_packet(p, true).await,
            OutPacket::NetworkChunkPublisherUpdate(p) => connection.send_packet(p, true).await,
            OutPacket::ResumeChunkView => {
                if let Some(view) = world.get_component::<ChunkView>(&target) {
                    view.set_paused(false);
                }
                Ok(())
            }
            OutPacket::PlayStatus(p) => connection.send_packet(p, true).await,
            OutPacket::PlayerAction(p) => connection.send_packet(p, true).await,
            OutPacket::SetPlayerGameType(p) => connection.send_packet(p, true).await,
            OutPacket::SetSpawnPosition(p) => connection.send_packet(p, true).await,
            OutPacket::SetTime(p) => connection.send_packet(p, true).await,
            OutPacket::SetDifficulty(p) => connection.send_packet(p, true).await,
        };
        if let Err(error) = result {
            failed_targets += 1;
            log::debug!("[outbox] target {target} rejected packet: {error}");
        }
    }
    if failed_targets > 0 {
        log::debug!("[outbox] {failed_targets} target(s) did not accept this batch");
    }
    drop(byte_permit);
}
/// 按连接所属协议视图翻译出站数据包内的跨版本方块 / 物品数字 ID。
fn translate_packet_for_profile(
    packet: &mut OutPacket,
    profile: &crate::protocol_profile::ProtocolProfile,
) {
    if profile.is_primary {
        return;
    }
    match packet {
        OutPacket::AddItemEntity(p) => profile.translate_item_data_outbound(&mut p.item),
        OutPacket::InventoryContent(p) => {
            for item in &mut p.items {
                profile.translate_item_data_outbound(item);
            }
        }
        OutPacket::InventorySlot(p) => profile.translate_item_data_outbound(&mut p.item),
        OutPacket::MobEquipment(p) => profile.translate_item_data_outbound(&mut p.item),
        OutPacket::CompletedUsingItem(p) => {
            if !profile.item_translator.is_identity() && p.item_id != 0 {
                p.item_id = profile.item_translator.outbound_or_fallback(p.item_id).runtime_id;
            }
        }
        OutPacket::UpdateBlock(p, _) => {
            p.block_runtime_id = profile.block_translator.outbound(p.block_runtime_id);
        }
        OutPacket::LevelEvent(p) => {
            if p.event_id == 2_001 {
                p.data = profile.block_translator.outbound(p.data as u32) as i32;
            }
        }
        OutPacket::LevelSoundEvent(p) => {
            if (p.sound == "break" || p.sound == "place") && p.extra_data != -1 {
                p.extra_data = profile.block_translator.outbound(p.extra_data as u32) as i32;
            }
        }
        _ => {}
    }
}

/// Maps an intent move mode to the protocol move mode.
fn to_move_mode(mode: PlayerMoveMode) -> MovePlayerMode {
    match mode {
        PlayerMoveMode::Normal => MovePlayerMode::Normal,
        PlayerMoveMode::Reset => MovePlayerMode::Reset,
        PlayerMoveMode::Teleport => MovePlayerMode::Teleport,
    }
}

#[derive(Clone)]
struct RuntimeEntityRoute {
    entity: EntityId,
    world_id: Option<MinecraftWorldId>,
}

/// Snapshot only ECS routes referenced by this outbox batch. Query the component
/// index once, rather than allocating/scanning it for every target intent.
fn build_runtime_routes(
    world: &World,
    intents: &[NetworkIntent],
) -> HashMap<u64, RuntimeEntityRoute> {
    let mut requested = HashSet::new();
    for intent in intents {
        if let Some(runtime_id) = runtime_route_id(intent) {
            requested.insert(runtime_id);
        }
        // 定向事实的收件人也要走同一份快照：介绍/撤销是按玩家 runtime id 寻址的。
        // Addressed facts resolve their recipients through the same snapshot: intros
        // and outros are addressed by viewer runtime id.
        requested.extend(intent_viewer_ids(intent));
    }
    if requested.is_empty() {
        return HashMap::new();
    }

    let entities = world.entities_with_component::<MinecraftEntityId>();
    let mut routes = HashMap::with_capacity(requested.len());
    for entity in entities {
        let Some(runtime_id) = world.get_component::<MinecraftEntityId>(&entity) else {
            continue;
        };
        if !requested.contains(&runtime_id.0) {
            continue;
        }
        let route = RuntimeEntityRoute {
            entity,
            world_id: world
                .get_component::<MinecraftWorldId>(&entity)
                .map(|world_id| (*world_id).clone()),
        };
        // Preserve the existing lookup contract if a malformed world contains
        // duplicate runtime IDs: the first entity in the ECS query wins.
        routes.entry(runtime_id.0).or_insert(route);
        if routes.len() == requested.len() {
            break;
        }
    }
    routes
}

/// 本条 intent 需要解析的玩家 runtime id（介绍/撤销事实的收件人列表）。
///
/// The player runtime ids this intent must resolve (recipients of an intro/outro fact).
///
/// - `intent`: 待翻译的 intent
fn intent_viewer_ids(intent: &NetworkIntent) -> Vec<u64> {
    match intent {
        NetworkIntent::SpawnLivingEntity(sc_game::net::SpawnLivingEntity { viewers, .. })
        | NetworkIntent::HideEntityFromViewers(sc_game::net::HideEntityFromViewers {
            viewers, ..
        }) => viewers.iter().copied().collect(),
        _ => Vec::new(),
    }
}

/// 定向收件人 → 玩家实体（解析不到的 id 直接丢弃，不猜测）。
///
/// Maps addressed recipients to player entities; unresolvable ids are dropped, never
/// guessed.
///
/// - `routes`: 本批 runtime id 路由快照
/// - `viewers`: intent 里携带的收件人 runtime id
fn resolved_viewers(routes: &HashMap<u64, RuntimeEntityRoute>, viewers: &[u64]) -> Vec<EntityId> {
    viewers
        .iter()
        .filter_map(|runtime_id| routes.get(runtime_id).map(|route| route.entity))
        .collect()
}

/// 该实体是否已纳入可见集管理，若是则返回它的可见者集合。
///
/// Whether an entity is viewer-managed, and its viewer set when it is.
///
/// `None` 表示未纳管（掉落物、方块实体、玩家、旧行为路径）：调用方必须保持
/// “同世界广播”的既有行为，绝不能因为查不到集合就不发——那会让实体凭空消失。
/// `None` means "not managed" (drops, block entities, players, legacy paths): callers
/// must keep the same-world broadcast, since dropping facts would make entities vanish.
fn viewers_of_entity(
    world: &World,
    routes: &HashMap<u64, RuntimeEntityRoute>,
    runtime_id: u64,
) -> Option<HashSet<EntityId>> {
    let route = routes.get(&runtime_id)?;
    world
        .get_component::<sc_entity::viewer::SpawnedFor>(&route.entity)
        .map(|set| set.players.clone())
}

/// 该玩家当前是否看得见这个实体（未纳管的实体一律视为看得见）。
///
/// Whether a player currently sees this entity (unmanaged entities always count as
/// visible, so nothing regresses for drops, block entities or players).
///
/// - `world`: 根 World
/// - `routes`: 本批路由快照
/// - `runtime_id`: 实体 runtime id
/// - `player`: 候选收件人
fn sees_entity(
    world: &World,
    routes: &HashMap<u64, RuntimeEntityRoute>,
    runtime_id: u64,
    player: &EntityId,
) -> bool {
    match viewers_of_entity(world, routes, runtime_id) {
        Some(viewers) => viewers.contains(player),
        None => true,
    }
}

fn runtime_route_id(intent: &NetworkIntent) -> Option<u64> {
    match intent {
        // 生物实体类事实的主体字段叫 runtime_id（与掉落物同形），不是 entity_id。
        // Living-entity facts name their subject `runtime_id` (like item actors), not
        // `entity_id`.
        NetworkIntent::SpawnLivingEntity(sc_game::net::SpawnLivingEntity { runtime_id, .. })
        | NetworkIntent::HideEntityFromViewers(sc_game::net::HideEntityFromViewers {
            runtime_id,
            ..
        }) => Some(*runtime_id),
        NetworkIntent::MovePlayer(sc_game::net::MovePlayer { entity_id, .. })
        | NetworkIntent::CorrectMovePrediction(sc_game::net::CorrectMovePrediction {
            entity_id,
            ..
        })
        | NetworkIntent::MoveEntityAbsolute(sc_game::net::MoveEntityAbsolute {
            entity_id, ..
        })
        | NetworkIntent::SetEntityMotion(sc_game::net::SetEntityMotion { entity_id, .. })
        | NetworkIntent::RemoveEntity(sc_game::net::RemoveEntity { entity_id })
        | NetworkIntent::UpdateInventorySlot(sc_game::net::UpdateInventorySlot {
            entity_id, ..
        })
        | NetworkIntent::ResyncInventory(sc_game::net::ResyncInventory { entity_id })
        | NetworkIntent::CraftResponse(sc_game::net::CraftResponse { entity_id, .. })
        | NetworkIntent::CorrectBlockPrediction(sc_game::net::CorrectBlockPrediction {
            entity_id,
            ..
        })
        | NetworkIntent::OpenCraftingStation(sc_game::net::OpenCraftingStation {
            entity_id, ..
        })
        | NetworkIntent::OpenPlayerInventory(sc_game::net::OpenPlayerInventory { entity_id })
        | NetworkIntent::SyncHealth(sc_game::net::SyncHealth { entity_id })
        | NetworkIntent::SyncHunger(sc_game::net::SyncHunger { entity_id })
        | NetworkIntent::RespawnPlayer(sc_game::net::RespawnPlayer { entity_id, .. })
        | NetworkIntent::HurtEntity(sc_game::net::HurtEntity { entity_id, .. })
        | NetworkIntent::OpenContainerWindow(sc_game::net::OpenContainerWindow {
            entity_id, ..
        })
        | NetworkIntent::SyncChestWindow(sc_game::net::SyncChestWindow { entity_id, .. })
        | NetworkIntent::SyncFurnaceWindow(sc_game::net::SyncFurnaceWindow { entity_id, .. })
        | NetworkIntent::SyncFurnaceProgress(sc_game::net::SyncFurnaceProgress {
            entity_id, ..
        })
        | NetworkIntent::SyncPlayerSwimming(sc_game::net::SyncPlayerSwimming {
            entity_id, ..
        })
        | NetworkIntent::SyncUsingItem(sc_game::net::SyncUsingItem { entity_id })
        | NetworkIntent::BroadcastEntityFeed(sc_game::net::BroadcastEntityFeed {
            entity_id, ..
        })
        | NetworkIntent::CompleteItemUse(sc_game::net::CompleteItemUse { entity_id, .. })
        | NetworkIntent::SyncAirSupply(sc_game::net::SyncAirSupply { entity_id, .. })
        | NetworkIntent::SyncOnFire(sc_game::net::SyncOnFire { entity_id, .. })
        | NetworkIntent::SyncFreezing(sc_game::net::SyncFreezing { entity_id, .. })
        | NetworkIntent::BeginDimensionTransition(sc_game::net::BeginDimensionTransition {
            entity_id,
            ..
        })
        | NetworkIntent::AbortDimensionTransition(sc_game::net::AbortDimensionTransition {
            entity_id,
            ..
        })
        | NetworkIntent::FinishDimensionTransition(sc_game::net::FinishDimensionTransition {
            entity_id,
            ..
        })
        | NetworkIntent::SyncGamemode(sc_game::net::SyncGamemode { entity_id, .. })
        | NetworkIntent::SyncSpawnAndTime(sc_game::net::SyncSpawnAndTime { entity_id, .. })
        | NetworkIntent::ClosePlayerInventory(sc_game::net::ClosePlayerInventory {
            entity_id,
            ..
        }) => Some(*entity_id),
        _ => None,
    }
}

fn runtime_entity(routes: &HashMap<u64, RuntimeEntityRoute>, runtime_id: u64) -> Option<EntityId> {
    routes.get(&runtime_id).map(|route| route.entity)
}

fn runtime_world(
    routes: &HashMap<u64, RuntimeEntityRoute>,
    runtime_id: u64,
) -> Option<MinecraftWorldId> {
    routes.get(&runtime_id)?.world_id.clone()
}

/// Server-side item stack -> network item descriptor.
fn stack_to_item_data(stack: sc_item::ItemStack) -> ItemData {
    crate::protocol_profile::raw_stack_to_item_data(stack)
}

/// The authoritative full backpack = **one** 36-slot `InventoryContent` (containerId 0,
/// FullContainerName from `InventoryContent::FULL_CONTAINER_INVENTORY`).
///
/// Armor/offhand containers (ARMOR=120 / OFFHAND=119) are deliberately **excluded**:
/// the server has no player armor or offhand storage yet, so fixed 4+1 air slots would wipe
/// the equipped helmet/chest/legs/boots and shield to air on every rollback. Only actual
/// equipment changes send those containers; without that fact, they are not sent.
fn full_inventory_content(inventory: &sc_item::PlayerInventory) -> OutPacket {
    let items: Vec<ItemData> = inventory
        .snapshot()
        .into_iter()
        .map(stack_to_item_data)
        .collect();
    OutPacket::InventoryContent(InventoryContent::new(0, normalize_slots(items, 36)))
}

/// The 9 grid slots of an open workbench: containerId=window id with the 9 current slots;
/// FullContainerName uses `CRAFTING_INPUT(13) + dynamic=window id`
/// (matching the `ItemStackResponse` Grid container).
/// The protocol-library default `(ANVIL_INPUT=0, None)` was used here by mistake: the client
/// would route the content to an anvil instead of the crafting grid, leaving the grid empty.
/// Shares `normalize_slots` semantics with the backpack (pad air when short, truncate when long); only the slot count differs.
fn workbench_grid_content(window_id: u8, slots: Vec<ItemData>) -> OutPacket {
    OutPacket::InventoryContent(
        InventoryContent::new(window_id, normalize_slots(slots, 9))
            .with_full_container_name(InventoryContent::FULL_CONTAINER_CRAFTING_INPUT)
            .with_full_container_dynamic_id(Some(window_id as u32)),
    )
}

/// The 3 slots of an open furnace window: sent as a single `InventoryContent` packet.
/// Bedrock client expects `containerId = window_id`, with the 3 furnace slots
/// `[0 = input, 1 = fuel, 2 = result]`, and `full_container_name_id = 0`.
fn furnace_window_content(
    window_id: u8,
    slots: [crate::protocol::client::transaction::ItemData; 3],
) -> OutPacket {
    OutPacket::InventoryContent(
        InventoryContent::new(window_id, slots.to_vec())
            .with_full_container_name(0)
            .with_full_container_dynamic_id(None),
    )
}

/// The slots of an open chest window: sent as a single `InventoryContent` packet.
/// Bedrock client expects `containerId = window_id`, with the 27 or 54 chest slots,
/// and `full_container_name_id = 0`.
fn chest_window_content(
    window_id: u8,
    slots: Vec<crate::protocol::client::transaction::ItemData>,
) -> OutPacket {
    OutPacket::InventoryContent(
        InventoryContent::new(window_id, slots)
            .with_full_container_name(0)
            .with_full_container_dynamic_id(None),
    )
}

/// The 3 slots of an open furnace window: one slot packet per furnace
/// slot, addressed exactly as the client addresses them in Take/Place
/// (ingredient container varies by station, fuel=24, result=26; slot is the
/// window-local furnace slot 0=input / 1=fuel / 2=result, matching the
/// client's own request refs).
/// Mirrors `workbench_grid_content` (window id as container id).
#[cfg(test)]
fn furnace_window_slots(
    window_id: u8,
    containers: [u8; 3],
    slots: [crate::protocol::client::transaction::ItemData; 3],
) -> Vec<OutPacket> {
    [
        (containers[0], 0, slots[0].clone()),
        (containers[1], 1, slots[1].clone()),
        (containers[2], 2, slots[2].clone()),
    ]
    .into_iter()
    .map(|(container, slot, item)| {
        OutPacket::InventorySlot(InventorySlot {
            full_container_name_id: Some(container as u32),
            full_container_dynamic_id: None,
            container_id: window_id,
            slot,
            item,
        })
    })
    .collect()
}

fn normalize_slots(mut items: Vec<ItemData>, slot_count: usize) -> Vec<ItemData> {
    items.truncate(slot_count);
    items.resize(slot_count, ItemData::default());
    items
}

/// Item actor network-y offset.
const ITEM_ACTOR_BASE_OFFSET: f32 = 0.125;

/// Standard item-actor metadata (default entity data entries:
/// 0.25/0.25 size, Health 5, GRAVITY flag).
///
/// Empty metadata leaves the client entity state incomplete (no pickup animation/sound).
/// 生物实体的 `AddEntity` 元数据（尺寸与血量来自 intent，从不读组件或协议常量）。
///
/// `AddEntity` metadata for a living entity (size and health come from the intent;
/// nothing is read from components or hardcoded protocol layouts).
///
/// `LEAD_HOLDER_EID = -1` 与 `AIR/MAX_AIR = 300` 与 `item_actor_metadata`、玩家
/// `SetEntityData` 保持同一套键，避免同类 actor 在客户端出现两种“缺省姿态”。
///
/// - `health`: 显示血量（`HEALTH`）
/// - `scale`: 模型缩放（`SCALE`）
/// - `has_gravity`: 是否受重力（`GRAVITY` 标志）
/// - `width` / `height`: 碰撞盒（`BOUNDING_BOX_WIDTH/HEIGHT`）
/// - `name_tag`: 显示名（`NAMETAG`；`None` 发空串）
/// - `name_tag_always_visible`: 是否常驻显示（`ALWAYS_SHOW_NAMETAG`）
#[allow(clippy::too_many_arguments)]
fn mob_actor_metadata(
    health: i32,
    scale: f32,
    has_gravity: bool,
    width: f32,
    height: f32,
    name_tag: Option<&str>,
    name_tag_always_visible: bool,
) -> Vec<EntityMetadataEntry> {
    use crate::protocol::server::entity_metadata::{
        EntityFlags as F, EntityKeys as K, EntityMetadataExt as _,
    };
    let mut metadata: Vec<EntityMetadataEntry> = Vec::new();
    metadata.set_flag(F::CAN_SHOW_NAMETAG, true);
    metadata.set_flag(F::HAS_COLLISION, true);
    metadata.set_flag(F::GRAVITY, has_gravity);
    metadata.set_flag(F::BREATHING, true);
    metadata.set_flag(F::ALWAYS_SHOW_NAMETAG, name_tag_always_visible);
    metadata.set_int(K::HEALTH, health);
    metadata.set_string(K::NAMETAG, name_tag.unwrap_or_default().to_string());
    metadata.set_short(K::AIR, 300);
    metadata.set_short(K::MAX_AIR, 300);
    metadata.set_long(K::LEAD_HOLDER_EID, -1);
    metadata.set_float(K::SCALE, scale);
    metadata.set_float(K::BOUNDING_BOX_WIDTH, width);
    metadata.set_float(K::BOUNDING_BOX_HEIGHT, height);
    metadata
}

fn item_actor_metadata() -> Vec<EntityMetadataEntry> {
    use crate::protocol::server::entity_metadata::{
        EntityFlags as F, EntityKeys as K, EntityMetadataExt as _,
    };
    let mut metadata: Vec<EntityMetadataEntry> = Vec::new();
    metadata.set_flag(F::GRAVITY, true);
    metadata.set_int(K::HEALTH, 5);
    metadata.set_string(K::NAMETAG, String::new());
    metadata.set_short(K::AIR, 400);
    metadata.set_long(K::LEAD_HOLDER_EID, -1);
    metadata.set_float(K::SCALE, 1.0);
    metadata.set_short(K::MAX_AIR, 400);
    metadata.set_float(K::BOUNDING_BOX_WIDTH, 0.25);
    metadata.set_float(K::BOUNDING_BOX_HEIGHT, 0.25);
    metadata
}

/// 该提示是否应当走具名音效通道（0x56）而不是世界音效事件（0x7b）。
///
/// Whether a cue belongs to the named-sound channel (0x56) rather than the
/// level-sound-event channel (0x7b).
fn sound_is_named(cue: &SoundCue) -> bool {
    matches!(
        cue,
        SoundCue::Burp
            | SoundCue::FlintAndSteelUse
            | SoundCue::EndPortalEyePlace
            | SoundCue::EndPortalSpawn
            | SoundCue::PortalTrigger
            | SoundCue::PortalTravel
            | SoundCue::Custom(_)
    )
}

/// 写玩家"状态类" actor flags。key 0 是整张 64 位掩码：任何一次 `SetEntityData`
/// 都会整体覆盖客户端的 flag，所以每条 flags 通道都必须把默认位与所有状态位一次写全
/// （漏写 GRAVITY 会让玩家漂浮，漏写 USING_ITEM 会打断咀嚼循环）。
///
/// Write the player's state actor flags. Key 0 is the whole 64-bit mask, so every
/// `SetEntityData` replaces the client's flags wholesale: each flag channel must write
/// the defaults plus every state bit in one go (dropping GRAVITY makes players float,
/// dropping USING_ITEM cuts the chewing loop off).
fn write_player_state_flags(
    metadata: &mut Vec<EntityMetadataEntry>,
    world: &World,
    runtime_routes: &HashMap<u64, RuntimeEntityRoute>,
    entity_id: u64,
    is_swimming: bool,
) {
    metadata.set_flag(EntityFlags::CAN_SHOW_NAMETAG, true);
    metadata.set_flag(EntityFlags::CAN_CLIMB, true);
    metadata.set_flag(EntityFlags::HAS_COLLISION, true);
    metadata.set_flag(EntityFlags::GRAVITY, true);
    let player_opt = runtime_entity(runtime_routes, entity_id);
    let is_breathing = player_opt
        .and_then(|player| world.get_component::<sc_game::oxygen::OxygenClock>(&player))
        .map(|clock| clock.inner.read().is_breathing)
        .unwrap_or(!is_swimming);
    metadata.set_flag(EntityFlags::BREATHING, is_breathing);
    metadata.set_flag(EntityFlags::SWIMMING, is_swimming);
    metadata.set_flag(
        EntityFlags::USING_ITEM,
        player_opt
            .is_some_and(|player| world.get_component::<sc_game::item::UsingItemState>(&player).is_some()),
    );
    let on_fire = player_opt
        .and_then(|player| world.get_component::<sc_game::damage::OnFire>(&player))
        .is_some_and(|fire| fire.is_on_fire());
    let fire_immune = player_opt.is_some_and(|player| {
        world
            .get_component::<sc_packloader::entity::component::FireImmune>(&player)
            .is_some()
    });
    metadata.set_flag(EntityFlags::ONFIRE, on_fire);
    metadata.set_flag(EntityFlags::FIRE_IMMUNE, fire_immune);
    metadata.set_float(EntityKeys::BOUNDING_BOX_HEIGHT, if is_swimming { 0.6 } else { 1.8 });
}

fn write_mob_state_flags(
    metadata: &mut Vec<EntityMetadataEntry>,
    world: &World,
    mob: &EntityId,
    on_fire_override: Option<bool>,
) {
    let has_gravity = world
        .get_component::<sc_entity::motion::PhysicsBody>(mob)
        .map(|body| body.gravity > 0.0)
        .unwrap_or(true);
    let name_tag_always = world
        .get_component::<sc_entity::name_tag::EntityNameTag>(mob)
        .is_some_and(|tag| tag.always_visible);
    let on_fire = on_fire_override.unwrap_or_else(|| {
        world
            .get_component::<sc_game::damage::OnFire>(mob)
            .is_some_and(|f| f.is_on_fire())
    });
    let fire_immune = world
        .get_component::<sc_packloader::entity::component::FireImmune>(mob)
        .is_some();
    metadata.set_flag(EntityFlags::CAN_SHOW_NAMETAG, true);
    metadata.set_flag(EntityFlags::HAS_COLLISION, true);
    metadata.set_flag(EntityFlags::GRAVITY, has_gravity);
    metadata.set_flag(EntityFlags::BREATHING, true);
    metadata.set_flag(EntityFlags::ALWAYS_SHOW_NAMETAG, name_tag_always);
    metadata.set_flag(EntityFlags::ONFIRE, on_fire);
    metadata.set_flag(EntityFlags::FIRE_IMMUNE, fire_immune);
}

fn emit_actor_state_metadata(
    world: &World,
    runtime_routes: &HashMap<u64, RuntimeEntityRoute>,
    players: &[EntityId],
    entity_id: u64,
    on_fire_override: Option<bool>,
    freezing_strength: Option<f32>,
    sends: &mut Vec<(EntityId, OutPacket)>,
) {
    let Some(world_id) = runtime_world(runtime_routes, entity_id) else {
        return;
    };
    let Some(target) = runtime_entity(runtime_routes, entity_id) else {
        return;
    };
    let is_player = world.get_component::<PlayerConnection>(&target).is_some()
        || world
            .get_component::<sc_utils::game::client::MinecraftClient>(&target)
            .is_some()
        || players.contains(&target);

    let mut metadata: Vec<EntityMetadataEntry> = Vec::new();
    if is_player {
        let is_swimming = world
            .get_component::<sc_game::movement::Swimming>(&target)
            .is_some_and(|s| s.is_swimming());
        write_player_state_flags(&mut metadata, world, runtime_routes, entity_id, is_swimming);
        if let Some(on_fire) = on_fire_override {
            metadata.set_flag(EntityFlags::ONFIRE, on_fire);
        }
    } else {
        write_mob_state_flags(&mut metadata, world, &target, on_fire_override);
    }

    if let Some(strength) = freezing_strength {
        metadata.set_float(
            EntityKeys::FREEZING_EFFECT_STRENGTH,
            strength.clamp(0.0, 1.0),
        );
    }

    let packet = SetEntityData {
        entity_runtime_id: entity_id,
        metadata,
        frame: 0,
    };

    if is_player {
        sends.push((target, OutPacket::SetEntityData(packet.clone())));
        for player in players.iter().filter(|p| same_world(world, p, &world_id)) {
            let is_self = world
                .get_component::<MinecraftEntityId>(player)
                .map(|id| id.0 == entity_id)
                .unwrap_or(false);
            if !is_self {
                sends.push((*player, OutPacket::SetEntityData(packet.clone())));
            }
        }
    } else {
        for player in players.iter().filter(|p| same_world(world, p, &world_id)) {
            if sees_entity(world, runtime_routes, entity_id, player) {
                sends.push((*player, OutPacket::SetEntityData(packet.clone())));
            }
        }
    }
}

fn sound_name(cue: &SoundCue) -> &str {
    match cue {
        SoundCue::BlockBreak => "break",
        SoundCue::BlockPlace => "place",
        SoundCue::ItemPickup => "pickup",
        SoundCue::ChestOpen => "random.chestopen",
        SoundCue::ChestClose => "random.chestclosed",
        SoundCue::ItemBreak => "random.break",
        SoundCue::Burp => "random.burp",
        SoundCue::Fizz => "fizz",
        SoundCue::BucketFillWater => "bucket.fill.water",
        SoundCue::BucketEmptyWater => "bucket.empty.water",
        SoundCue::BucketFillLava => "bucket.fill.lava",
        SoundCue::BucketEmptyLava => "bucket.empty.lava",
        SoundCue::FlintAndSteelUse => "fire.ignite",
        SoundCue::EndPortalEyePlace => "block.end_portal_frame.fill",
        SoundCue::EndPortalSpawn => "block.end_portal.spawn",
        SoundCue::PortalTrigger => "portal.trigger",
        SoundCue::PortalTravel => "portal.travel",
        SoundCue::Custom(name) => name.as_ref(),
    }
}

fn particle_event_id(cue: ParticleCue) -> u32 {
    match cue {
        ParticleCue::BlockBreak => 2_001,
        ParticleCue::Fizz => 2_029,
        // 火焰烧毁用的烟：复用蒸发烟（2_029）的通用烟柱资源，避免猜未验证的粒子 id。
        // Smoke for burning: reuse the generic evaporation smoke id instead of
        // guessing an unverified particle id.
        ParticleCue::Smoke => 2_029,
    }
}

fn block_break_event_id(cue: BlockBreakProgressCue) -> u32 {
    match cue {
        BlockBreakProgressCue::Start => 3_600,
        BlockBreakProgressCue::Stop => 3_601,
        BlockBreakProgressCue::Update => 3_602,
    }
}

/// Whether the player is in the target world and InGame.
fn same_world(world: &World, player: &EntityId, world_id: &MinecraftWorldId) -> bool {
    let Some(connection) = world.get_component::<PlayerConnection>(player) else {
        return false;
    };
    if !matches!(
        connection.get_status(),
        PlayerConnectionStatus::InGame | PlayerConnectionStatus::Spawned,
    ) {
        return false;
    }
    world
        .get_component::<MinecraftWorldId>(player)
        .map(|id| id.as_ref() == world_id)
        .unwrap_or(false)
}

fn same_chunk_world(world: &World, player: &EntityId, world_id: &MinecraftWorldId) -> bool {
    world
        .get_component::<PlayerConnection>(player)
        .is_some_and(|connection| connection.get_status().can_send_chunks())
        && world
            .get_component::<MinecraftWorldId>(player)
            .is_some_and(|id| id.as_ref() == world_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbox_byte_permit_is_bounded_and_released_on_drop() {
        let retained = Arc::new(AtomicUsize::new(0));
        let first = try_reserve_outbox_bytes(&retained, 60, 100).expect("first reservation");
        assert_eq!(retained.load(Ordering::Acquire), 60);
        assert!(try_reserve_outbox_bytes(&retained, 41, 100).is_none());
        assert_eq!(retained.load(Ordering::Acquire), 60);
        let second = try_reserve_outbox_bytes(&retained, 40, 100).expect("remaining budget");
        assert_eq!(retained.load(Ordering::Acquire), 100);
        drop(first);
        assert_eq!(retained.load(Ordering::Acquire), 40);
        drop(second);
        assert_eq!(retained.load(Ordering::Acquire), 0);
    }

    #[test]
    fn concurrent_outbox_byte_reservations_do_not_exceed_limit() {
        let retained = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for _ in 0..8 {
            let retained = Arc::clone(&retained);
            workers.push(std::thread::spawn(move || {
                (0..32)
                    .filter_map(|_| try_reserve_outbox_bytes(&retained, 32, 1024))
                    .collect::<Vec<_>>()
            }));
        }
        let permits = workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("reservation worker"))
            .collect::<Vec<_>>();
        assert!(retained.load(Ordering::Acquire) <= 1024);
        drop(permits);
        assert_eq!(retained.load(Ordering::Acquire), 0);
    }

    #[test]
    fn runtime_route_snapshot_resolves_only_requested_ids_and_keeps_first_duplicate() {
        let world = World::new();
        world.spawn((MinecraftEntityId(42), MinecraftWorldId::random()));
        world.spawn((MinecraftEntityId(42), MinecraftWorldId::random()));
        world.spawn(MinecraftEntityId(99));
        let expected_first = world
            .entities_with_component::<MinecraftEntityId>()
            .into_iter()
            .find(|entity| {
                world
                    .get_component::<MinecraftEntityId>(entity)
                    .is_some_and(|id| id.0 == 42)
            })
            .expect("first matching entity from ECS query");
        let routes = build_runtime_routes(
            &world,
            &[NetworkIntent::ResyncInventory(
                sc_game::net::ResyncInventory { entity_id: 42 },
            )],
        );

        let route = routes.get(&42).expect("runtime id route");
        assert_eq!(route.entity, expected_first);
        assert!(route.world_id.is_some());
        assert!(
            !routes.contains_key(&99),
            "unrequested runtime IDs stay out of the snapshot"
        );
        assert!(runtime_entity(&routes, 100).is_none());
        assert!(runtime_world(&routes, 42).is_some());
    }

    /// The authoritative full backpack must be **one** 36-slot `InventoryContent`.
    ///
    /// Armor/offhand containers used to be fixed 4+1 air slots, wiping the equipped
    /// helmet/chest/legs/boots and shield to air on every rollback; those three packets
    /// also landed in the same flush as `ContainerOpen` (opening a station only sends
    #[test]
    fn full_inventory_content_is_a_single_36_slot_packet_without_armor_or_offhand() {
        let inventory = sc_item::PlayerInventory::new(36);
        inventory.set(0, sc_item::ItemStack::new(7, 3));
        let packet = full_inventory_content(&inventory);
        let OutPacket::InventoryContent(content) = packet else {
            panic!("resync must be a single InventoryContent");
        };
        assert_eq!(content.container_id, 0);
        assert_eq!(content.items.len(), 36);
        assert_eq!(content.full_container_name_id, 28);
        assert_eq!(content.items[0].runtime_id, 7);
        assert_eq!(content.items[0].count, 3);
    }

    /// Workbench grid content: containerId=window id, 9 slots, FCN=`CRAFTING_INPUT(13)` +
    /// dynamic=window id (matching the `ItemStackResponse` Grid container).
    #[test]
    fn workbench_grid_content_uses_window_id_nine_slots_and_default_name() {
        let slots = vec![ItemData::default(); 9];
        let packet = workbench_grid_content(5, slots);
        let OutPacket::InventoryContent(content) = packet else {
            panic!("grid must be a single InventoryContent");
        };
        assert_eq!(content.container_id, 5);
        assert_eq!(content.items.len(), 9);
        assert_eq!(
            content.full_container_name_id,
            InventoryContent::FULL_CONTAINER_CRAFTING_INPUT
        );
        assert_eq!(content.full_container_dynamic_id, Some(5));
    }

    /// Furnace window slots: containerId=window id, 3 slot packets addressed
    /// as the client addresses them (decl containers in input/fuel/result
    /// order, window-local slots 0/1/2, no dynamic id).
    #[test]
    fn furnace_window_slots_use_decl_containers() {
        let slots = [
            ItemData::default(),
            ItemData::default(),
            ItemData::default(),
        ];
        let packets = furnace_window_slots(5, [45, 24, 26], slots);
        assert_eq!(packets.len(), 3);
        let addressed: Vec<(u32, u8)> = packets
            .iter()
            .map(|packet| {
                let OutPacket::InventorySlot(slot) = packet else {
                    panic!("furnace slots must be InventorySlot packets");
                };
                assert_eq!(slot.container_id, 5);
                assert_eq!(slot.full_container_dynamic_id, None);
                (
                    slot.full_container_name_id.expect("container enum"),
                    slot.slot,
                )
            })
            .collect();
        assert_eq!(addressed, vec![(45, 0), (24, 1), (26, 2)]);
    }

    #[test]
    fn furnace_window_content_uses_window_id_and_three_slots() {
        let slots = [
            ItemData::default(),
            ItemData::default(),
            ItemData::default(),
        ];
        let packet = furnace_window_content(5, slots);
        let OutPacket::InventoryContent(content) = packet else {
            panic!("furnace window content must be InventoryContent");
        };
        assert_eq!(content.container_id, 5);
        assert_eq!(content.items.len(), 3);
        assert_eq!(content.full_container_name_id, 0);
        assert_eq!(content.full_container_dynamic_id, None);
    }

    #[test]
    fn block_break_progress_uses_level_event_ids() {
        assert_eq!(block_break_event_id(BlockBreakProgressCue::Start), 3_600);
        assert_eq!(block_break_event_id(BlockBreakProgressCue::Stop), 3_601);
        assert_eq!(block_break_event_id(BlockBreakProgressCue::Update), 3_602);
    }

    #[test]
    fn container_set_data_diff_filtering_skips_unchanged_properties() {
        let tracker = crate::player_connection::ContainerPropertyTracker::new();

        // Initial send: all 3 furnace properties are new, all return true
        assert!(tracker.track(3, ContainerSetData::FURNACE_TICK_COUNT, 0));
        assert!(tracker.track(3, ContainerSetData::FURNACE_LIT_TIME, 1600));
        assert!(tracker.track(3, ContainerSetData::FURNACE_LIT_DURATION, 1600));

        // Next tick: only lit_time decrements from 1600 to 1599; cook (0) and duration (1600) do not change
        assert!(
            !tracker.track(3, ContainerSetData::FURNACE_TICK_COUNT, 0),
            "cook 0 unchanged"
        );
        assert!(
            tracker.track(3, ContainerSetData::FURNACE_LIT_TIME, 1599),
            "lit 1599 changed"
        );
        assert!(
            !tracker.track(3, ContainerSetData::FURNACE_LIT_DURATION, 1600),
            "duration 1600 unchanged"
        );

        // Window close / reopen resets tracking for window 3
        tracker.clear_window(3);
        assert!(
            tracker.track(3, ContainerSetData::FURNACE_LIT_DURATION, 1600),
            "after clear, duration sends again"
        );
    }

    #[test]
    fn player_and_mob_state_flags_preserve_onfire_fire_immune_gravity_and_freezing() {
        use crate::protocol::server::misc::EntityMetadataValue;

        let world = World::new();
        let player = world.spawn(sc_utils::components::DisplayName("flag-player".to_string()));
        world.add_component(&player, MinecraftEntityId(77));
        let on_fire = sc_game::damage::OnFire::new();
        {
            let mut d = on_fire.inner.write();
            d.fire_ticks = 100;
            d.was_on_fire = true;
        }
        world.add_component(&player, on_fire);
        world.add_component(
            &player,
            sc_packloader::entity::component::FireImmune {},
        );
        let clock = sc_game::oxygen::OxygenClock::new();
        clock.inner.write().is_breathing = true;
        world.add_component(&player, clock);

        let mut routes = HashMap::new();
        routes.insert(
            77u64,
            RuntimeEntityRoute {
                entity: player,
                world_id: None,
            },
        );

        let mut player_meta = Vec::new();
        write_player_state_flags(&mut player_meta, &world, &routes, 77, false);
        let flags_long = player_meta
            .iter()
            .find(|e| e.key == EntityKeys::FLAGS)
            .and_then(|e| match e.value {
                EntityMetadataValue::Long(v) => Some(v),
                _ => None,
            })
            .expect("FLAGS entry must exist");
        assert_ne!(flags_long & (1i64 << EntityFlags::GRAVITY), 0, "GRAVITY set");
        assert_ne!(flags_long & (1i64 << EntityFlags::BREATHING), 0, "BREATHING set");
        assert_ne!(flags_long & (1i64 << EntityFlags::ONFIRE), 0, "ONFIRE preserved");
        assert_ne!(
            flags_long & (1i64 << EntityFlags::FIRE_IMMUNE),
            0,
            "FIRE_IMMUNE preserved"
        );

        let mob = world.spawn(sc_utils::components::DisplayName("flag-mob".to_string()));
        world.add_component(&mob, MinecraftEntityId(88));
        world.add_component(&mob, sc_entity::motion::PhysicsBody::default());
        let mut mob_meta = Vec::new();
        write_mob_state_flags(&mut mob_meta, &world, &mob, Some(true));
        mob_meta.set_float(EntityKeys::FREEZING_EFFECT_STRENGTH, 0.75);
        let mob_flags = mob_meta
            .iter()
            .find(|e| e.key == EntityKeys::FLAGS)
            .and_then(|e| match e.value {
                EntityMetadataValue::Long(v) => Some(v),
                _ => None,
            })
            .expect("mob FLAGS entry");
        assert_ne!(mob_flags & (1i64 << EntityFlags::GRAVITY), 0);
        assert_ne!(mob_flags & (1i64 << EntityFlags::ONFIRE), 0);
        let freeze_val = mob_meta
            .iter()
            .find(|e| e.key == EntityKeys::FREEZING_EFFECT_STRENGTH)
            .and_then(|e| match e.value {
                EntityMetadataValue::Float(v) => Some(v),
                _ => None,
            });
        assert_eq!(freeze_val, Some(0.75));
        assert_eq!(EntityKeys::FREEZING_EFFECT_STRENGTH, 120);
    }

    #[test]
    fn correct_move_prediction_routes_solely_to_predicting_player() {
        let world = World::new();
        let predictor = world.spawn(sc_utils::components::DisplayName("predictor".to_string()));
        let observer = world.spawn(sc_utils::components::DisplayName("observer".to_string()));
        let mut routes = HashMap::new();
        routes.insert(
            55u64,
            RuntimeEntityRoute {
                entity: predictor,
                world_id: None,
            },
        );
        routes.insert(
            66u64,
            RuntimeEntityRoute {
                entity: observer,
                world_id: None,
            },
        );
        let intent = NetworkIntent::CorrectMovePrediction(sc_game::net::CorrectMovePrediction {
            entity_id: 55,
            prediction_type: sc_game::net::MovePredictionType::Player,
            x: 1.0,
            y: 65.62,
            z: 2.0,
            delta_x: 0.0,
            delta_y: -0.08,
            delta_z: 0.0,
            rotation_x: -10.0,
            rotation_z: 45.0,
            on_ground: false,
            tick: 12,
        });
        assert_eq!(runtime_route_id(&intent), Some(55));
        assert_eq!(runtime_entity(&routes, 55), Some(predictor));
        assert_ne!(runtime_entity(&routes, 55), Some(observer));
    }

    #[test]
    fn outbound_packet_translation_remaps_items_blocks_events_for_aux_profile() {
        use crate::protocol_profile::{BlockIdTranslator, ItemIdTranslator, ProtocolProfile};
        use sc_block::block_json::BlockHashSummary;
        use sc_item::{ItemDefinition, ItemRegistry, ItemStack};
        use sc_packloader::version_control::runtime::{
            MinecraftRuntimeJson, MinecraftRuntimeManager,
        };
        use sc_world::block_dictionary::BlockStateDictionary;

        let canonical = ItemRegistry::new();
        canonical.upsert(ItemDefinition::new(10, "minecraft:stone").block(88_200));
        canonical.upsert(ItemDefinition::new(20, "minecraft:apple"));
        canonical.upsert(ItemDefinition::new(30, "minecraft:primary_only"));

        let aux_rt = MinecraftRuntimeManager::new(vec![
            MinecraftRuntimeJson {
                name: "minecraft:info_update".to_string(),
                id: 248,
                version: 1,
                component_based: false,
            },
            MinecraftRuntimeJson {
                name: "minecraft:stone".to_string(),
                id: 105,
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
        let mut aux_block_defaults = HashMap::new();
        aux_block_defaults.insert(Box::from("minecraft:stone"), 88_100);

        let mut aux_block_summary = BlockHashSummary::default();
        aux_block_summary.valid_hashes.insert(88_100);
        aux_block_summary
            .default_hashes
            .insert(Box::from("minecraft:stone"), 88_100);
        aux_block_summary
            .default_hashes
            .insert(Box::from("minecraft:info_update"), 88_999);

        let dict = BlockStateDictionary::global();
        dict.record_with(88_100, || sc_world::block_dictionary::BlockStateEntry {
            name: "minecraft:stone".to_string(),
            states: None,
        });
        dict.record_with(88_200, || sc_world::block_dictionary::BlockStateEntry {
            name: "minecraft:stone".to_string(),
            states: None,
        });
        dict.record_with(88_300, || sc_world::block_dictionary::BlockStateEntry {
            name: "minecraft:new_primary_block".to_string(),
            states: None,
        });

        let item_tx = ItemIdTranslator::build(
            &canonical,
            &aux_rt,
            &aux_block_defaults,
            false,
            "aux-outbox",
        );
        let block_tx =
            BlockIdTranslator::build(None, dict, Some(&aux_block_summary), false, "aux-outbox");
        let aux_profile = ProtocolProfile::for_test(
            2168,
            false,
            Arc::new(aux_rt),
            aux_block_defaults,
            item_tx,
            block_tx,
        );

        let mut update = OutPacket::UpdateBlock(
            UpdateBlock {
                x: 1,
                y: 64,
                z: 2,
                block_runtime_id: 88_200,
                flags: 3,
                layer: 0,
            },
            None,
        );
        translate_packet_for_profile(&mut update, &aux_profile);
        assert!(matches!(
            update,
            OutPacket::UpdateBlock(p, None) if p.block_runtime_id == 88_100
        ));

        let mut slot = OutPacket::InventorySlot(InventorySlot {
            full_container_name_id: None,
            full_container_dynamic_id: None,
            container_id: InventoryContent::SPECIAL_INVENTORY,
            slot: 0,
            item: stack_to_item_data(ItemStack::with_block(10, 88_200, 2)),
        });
        translate_packet_for_profile(&mut slot, &aux_profile);
        assert!(matches!(
            slot,
            OutPacket::InventorySlot(p) if p.item.runtime_id == 105 && p.item.block_runtime_id == 88_100
        ));

        let mut content = OutPacket::InventoryContent(InventoryContent::new(
            0,
            vec![
                stack_to_item_data(ItemStack::with_block(10, 88_200, 1)),
                stack_to_item_data(ItemStack::new(30, 1)),
            ],
        ));
        translate_packet_for_profile(&mut content, &aux_profile);
        if let OutPacket::InventoryContent(p) = content {
            assert_eq!(p.items[0].runtime_id, 105);
            assert_eq!(p.items[1].runtime_id, 248);
        } else {
            panic!("expected InventoryContent");
        }

        let mut equip = OutPacket::MobEquipment(MobEquipment {
            runtime_entity_id: 7,
            item: stack_to_item_data(ItemStack::new(20, 1)),
            hotbar_slot: 0,
            inventory_slot: 0,
            window_id: 0,
        });
        translate_packet_for_profile(&mut equip, &aux_profile);
        assert!(matches!(
            equip,
            OutPacket::MobEquipment(p) if p.item.runtime_id == 260
        ));

        let mut item_entity = OutPacket::AddItemEntity(AddItemEntity {
            entity_unique_id: 9,
            entity_runtime_id: 9,
            item: stack_to_item_data(ItemStack::new(20, 3)),
            x: 0.0,
            y: 64.0,
            z: 0.0,
            motion_x: 0.0,
            motion_y: 0.0,
            motion_z: 0.0,
            metadata: Vec::new(),
        });
        translate_packet_for_profile(&mut item_entity, &aux_profile);
        assert!(matches!(
            item_entity,
            OutPacket::AddItemEntity(p) if p.item.runtime_id == 260
        ));

        let mut finished = OutPacket::CompletedUsingItem(
            crate::protocol::server::item::CompletedUsingItem {
                item_id: 20,
                item_use_method: 0,
            },
        );
        translate_packet_for_profile(&mut finished, &aux_profile);
        assert!(matches!(
            finished,
            OutPacket::CompletedUsingItem(p) if p.item_id == 260
        ));

        let mut break_particle = OutPacket::LevelEvent(LevelEvent {
            event_id: 2_001,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            data: 88_300,
        });
        translate_packet_for_profile(&mut break_particle, &aux_profile);
        assert!(matches!(
            break_particle,
            OutPacket::LevelEvent(p) if p.data == 88_999
        ));

        let mut fizz = OutPacket::LevelEvent(LevelEvent {
            event_id: 2_029,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            data: 88_300,
        });
        translate_packet_for_profile(&mut fizz, &aux_profile);
        assert!(matches!(
            fizz,
            OutPacket::LevelEvent(p) if p.data == 88_300
        ));

        let mut place_sound = OutPacket::LevelSoundEvent(LevelSoundEvent {
            sound: "place".to_string(),
            x: 0.0,
            y: 64.0,
            z: 0.0,
            extra_data: 88_300,
            entity_type: ":".to_string(),
            is_baby_mob: false,
            is_global: false,
            entity_unique_id: -1,
            fire_at_position: None,
        });
        translate_packet_for_profile(&mut place_sound, &aux_profile);
        assert!(matches!(
            place_sound,
            OutPacket::LevelSoundEvent(p) if p.extra_data == 88_999
        ));

        let primary_profile = ProtocolProfile::for_test(
            2225,
            true,
            Arc::new(MinecraftRuntimeManager::new(Vec::new())),
            HashMap::new(),
            ItemIdTranslator::identity(),
            BlockIdTranslator::identity(),
        );
        let mut primary_update = OutPacket::UpdateBlock(
            UpdateBlock {
                x: 1,
                y: 64,
                z: 2,
                block_runtime_id: 88_300,
                flags: 3,
                layer: 0,
            },
            None,
        );
        translate_packet_for_profile(&mut primary_update, &primary_profile);
        assert!(matches!(
            primary_update,
            OutPacket::UpdateBlock(p, None) if p.block_runtime_id == 88_300
        ));
    }
}
