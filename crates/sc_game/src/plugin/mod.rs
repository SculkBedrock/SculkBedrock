//! `SCGamePlugin`: 游戏域调度装配。
//!
//! `SCGamePlugin`: game-domain schedule assembly.
//!
//! 本模块只做三件事：注册资源、声明事件、按顺序挂载系统；每个系统的实现
//! 位于职责对应的子模块：
//!
//! This module does exactly three things: register resources, declare events
//! and mount systems in order. Each system's implementation lives in the
//! submodule that owns its responsibility:
//!
//! - [`lifecycle`]：启动开关与退出收尾；
//!   startup switches and shutdown draining;
//! - [`mount`]：默认世界、演示区域与维度实例挂载；
//!   default world, demo regions and dimension instances;
//! - [`region_owner`]：玩家区域归属；
//!   player region ownership;
//! - [`teleport`]：跨世界传送请求与落地；
//!   cross-world teleport requests and landing;
//! - [`hub`]：多世界 tick、跨世界投递与公告；
//!   multi-world tick, cross-world dispatch and announcements;
//! - [`demo`]：`demo_systems=true` 时的演示迁移。
//!   demo migration when `demo_systems=true`.

use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::event::EnumEvents;

use crate::block::BlockPlacementReservations;
use crate::block::{block_changed_to_outbox, BreakSettlementReceipts};
use crate::block::{
    AbortBreakRequest, BreakBlockRequest, CloseInventoryRequest, HeldSlotChanged,
    OpenInventoryRequest, PlaceBlockRequest, StartBreakRequest,
};
use crate::inventory::crafting::CraftRequestEvent;
use crate::item::{ItemBiteEvent, ItemDropStore, ReleaseItemUseRequest, StartItemUseRequest};
use crate::movement::movement_broadcast;
use crate::net::{
    flush_pending_inventory_resync, IntentSendHooks, NetworkOutbox, PendingConnectionFaults,
    PendingInventoryResync,
};
use crate::region::{
    region_game_tick, region_reconcile_tick, BoundedRegionScheduler, RegionActivity,
    RegionBlockQueues, RegionBlockUpdates, RegionDriver, RegionHub, RegionId, RegionRuntimeConfig,
};
use crate::respawn::RespawnRequest;
use crate::transfer::{DimensionChangeAckEvent, TransferReceipt, TransferRequest};
use crate::world::{AnnouncementBus, GameWorldMap, PingBus, TeleportBus, WorldHub};
use sc_item::ItemRegistry;

mod demo;
mod hub;
mod lifecycle;
mod mount;
pub(crate) mod region_owner;
mod teleport;

use demo::demo_cross_world_transfer;
use hub::{dispatch_ping_events, hub_tick, process_announcements};
use lifecycle::{init_demo_flag, on_exit_shutdown_regions};
use mount::{spawn_default_world, spawn_demo_regions, spawn_dimensions};
use region_owner::region_ownership_sync;
use teleport::{complete_teleports, process_teleports};

/// 游戏域的全部事件定义。
///
/// 新增游戏事件时在此添加变体；变体名需与包装的事件类型名一致。
///
/// All game-domain event definitions.
///
/// Add new game events as variants here; each variant name must match its wrapped event type name.
#[derive(Clone, Debug, sc_ecs::event::EnumEvents)]
pub enum GameEvents {
    BreakBlockRequest(BreakBlockRequest),
    PlaceBlockRequest(PlaceBlockRequest),
    HeldSlotChanged(HeldSlotChanged),
    StartBreakRequest(StartBreakRequest),
    AbortBreakRequest(AbortBreakRequest),
    OpenInventoryRequest(OpenInventoryRequest),
    CloseInventoryRequest(CloseInventoryRequest),
    RespawnRequest(RespawnRequest),
    CraftRequestEvent(CraftRequestEvent),
    /// 开始持续使用手持物品（进食等）。
    ///
    /// Started a sustained held-item use (eating and friends).
    StartItemUseRequest(StartItemUseRequest),
    /// 停止使用手持物品。
    ///
    /// Stopped using the held item.
    ReleaseItemUseRequest(ReleaseItemUseRequest),
    /// 客户端宣告咽下一口（`minecraft:food` 的结算信号）。
    ///
    /// The client declared one swallowed bite (the `minecraft:food` settlement signal).
    ItemBiteEvent(ItemBiteEvent),
    /// 客户端在收到 `ChangeDimension` 后返回 `PlayerAction(DIMENSION_CHANGE_ACK)`。
    DimensionChangeAckEvent(DimensionChangeAckEvent),
    /// 请求在五阶段 `TransferCoordinator` 中跨世界/跨维度传送实体。
    TransferRequest(TransferRequest),
    /// 跨维度事务终态回执（成功或有因中止）。
    TransferReceipt(TransferReceipt),
}

/// 由服务器属性控制的演示系统开关资源。
///
/// Resource holding demo-system switches controlled by server properties.
#[derive(sc_ecs::resource::Resource, Clone, Copy, Debug, Default)]
pub struct DemoSystems(pub bool);

pub struct SCGamePlugin;

impl Plugin for SCGamePlugin {
    fn build(&self, app: &App) {
        GameEvents::add_events(app);
        let runtime_config = RegionRuntimeConfig::default();
        app.insert_resource(WorldHub::default())
            .insert_resource(GameWorldMap::default())
            .insert_resource(PingBus::default())
            .insert_resource(TeleportBus::default())
            .insert_resource(AnnouncementBus::default())
            .insert_resource(NetworkOutbox::default())
            // Bounded fallback when outbound budget rejects reliable facts.
            .insert_resource(PendingInventoryResync::default())
            // Terminal states without resync paths register here for isolation.
            .insert_resource(PendingConnectionFaults::default())
            .insert_resource(BlockPlacementReservations::default())
            .insert_resource(ItemDropStore::default())
            // Block-entity identities ((world, pos) -> process entity).
            .insert_resource(crate::block_entity::BlockEntityIndex::default())
            // (world, chunk) -> 纳管实体：可见集索引，有界且可重算（丢了只导致一次重算）。
            // (world, chunk) -> managed entities: the bounded, recomputable visibility
            // index (losing it only costs a recompute).
            .insert_resource(crate::entity::visibility::ChunkEntityIndex::default())
            // Break drop idempotency receipts.
            .insert_resource(BreakSettlementReceipts::default())
            .insert_resource(IntentSendHooks::default())
            // ── 生产 Region 并行运行时资源 ───────────────────────────────
            .insert_resource(runtime_config.clone())
            .insert_resource(RegionHub::<RegionId>::default())
            .insert_resource(RegionBlockQueues::default())
            .insert_resource(RegionBlockUpdates::default())
            .insert_resource(RegionActivity::default())
            .insert_resource(RegionDriver::<RegionId>::default())
            .insert_resource(BoundedRegionScheduler::<RegionId>::new(
                app.world(),
                runtime_config.worker_count,
                region_game_tick,
            ))
            .insert_resource(crate::profile::PlayerProfileStore::default())
            .insert_resource(crate::transfer::TransferCoordinator::default())
            .insert_resource(crate::portal::PortalNeighborQueue::default())
            .insert_resource(crate::portal::PortalTransitCoordinator::default())
            // 移动权威模式（默认服务端权威：由输入向量推演，客户端位置仅作参考）。
            // Movement authority (server-authoritative by default).
            .insert_resource(crate::movement::MovementAuthorityConfig::default())
            // 火焰唤醒账本（区块重新可见时重扫，避免计划刻随卸载丢失后火焰冻住）。
            // Fire wake ledger (rescan when a chunk becomes visible again).
            .insert_resource(crate::block::update::fire::FireWakeLedger::default())
            // Item registry (item to block mapping; filled after version packs load).
            .insert_resource(ItemRegistry::default())
            // Recipe snapshot (compiled from behavior packs; empty when missing).
            .insert_resource(crate::inventory::crafting::SharedRecipeRegistry::default())
            .insert_resource(crate::inventory::crafting::SharedItemTags::default())
            // Demo systems default off, overridden from server properties.
            .insert_resource(DemoSystems(false))
            .add_systems(
                sc_utils::schedule::SCLoad,
                (
                    init_demo_flag,
                    spawn_default_world,
                    spawn_demo_regions,
                    spawn_dimensions,
                ),
            )
            // Game-side systems (per-player movement validation runs region-parallel inside region_game_tick).
            // Rejected inventory facts requeue here, ahead of this tick's producers.
            .add_systems(
                sc_utils::schedule::SCMovementInput,
                flush_pending_inventory_resync,
            )
            // 为新进入/未归属的玩家、生物与方块实体注入初始 EntityRegion 并激活对应区域。
            .add_systems(sc_utils::schedule::SCMovementInput, region_ownership_sync)
            // 可见集同步：消费上一 tick 末的已送达区块与实体位置，因此本 tick 的
            // intro/outro 一定早于同 tick 的状态广播（顺序是设计的一部分）。
            // Visibility sync: it consumes last tick's delivered chunks and entity
            // positions, so this tick's intro/outro precede its state broadcasts.
            .add_systems(
                sc_utils::schedule::SCMovementInput,
                crate::entity::viewer_sync,
            )
            // 火焰唤醒：玩家视野里新出现的区块若含火焰则重新排期（有界、每 tick 16 块）。
            // Fire wake: reschedule fire in chunks that just became visible (bounded).
            .add_systems(
                sc_utils::schedule::SCGameTick,
                crate::block::update::fire::wake_fire_near_players,
            )
            // ── Root control-plane (non-blocking; region gameplay runs asynchronously in BoundedRegionScheduler) ──
            .add_systems(
                sc_ecs::schedule::Update,
                (
                    hub_tick,
                    region_reconcile_tick,
                    crate::respawn::respawn_tick,
                    crate::portal::portal_cleanup_tick,
                    crate::portal::portal_transit_tick,
                    crate::transfer::transfer_tick,
                    demo_cross_world_transfer,
                ),
            )
            .add_systems(sc_utils::schedule::SCMovementBroadcast, movement_broadcast)
            .add_systems(sc_ecs::schedule::PostUpdate, crate::entity::removal_tick)
            .add_systems(sc_ecs::schedule::PostUpdate, block_changed_to_outbox)
            // (Game events register via `GameEvents::add_events` above.)
            .add_systems(
                sc_utils::schedule::SCEventUpdate,
                (
                    crate::block::drain_mining_actions,
                    crate::block::handle_start_break,
                    crate::block::handle_abort_break,
                    crate::block::handle_break_block,
                    crate::block::handle_place_block,
                    crate::block::handle_held_slot_changed,
                    // 持续使用（首版=食物）：先开始，再结束；同一 tick 内有序。
                    crate::item::handle_start_item_use,
                    crate::item::handle_release_item_use,
                    // 每咽下一口由 ActorEvent(FEED) 上报：真正的结算信号。
                    crate::item::handle_item_bite,
                    crate::block::resolve_block_placement_reservations,
                    crate::block::handle_open_inventory,
                    crate::block::handle_close_inventory,
                    crate::inventory::crafting::handle_craft_requests,
                ),
            )
            // Shutdown: stop region threads on SCExit (e.g. stop command).
            .add_systems(sc_ecs::schedule::Last, on_exit_shutdown_regions)
            .add_systems(
                sc_ecs::schedule::PostUpdate,
                (
                    dispatch_ping_events,
                    process_teleports,
                    complete_teleports,
                    process_announcements,
                ),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_ecs::event::Events;

    /// The `GameEvents` macro must register every game-domain event; a new
    /// event added as a variant is covered here, a hand-rolled `add_event`
    /// chain cannot silently drop one.
    #[test]
    fn game_events_macro_registers_all_domain_events() {
        let app = App::new();
        GameEvents::add_events(&app);
        assert!(app
            .world()
            .get_resource::<Events<BreakBlockRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<PlaceBlockRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<HeldSlotChanged>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<StartBreakRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<AbortBreakRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<OpenInventoryRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<CloseInventoryRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<crate::respawn::RespawnRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<CraftRequestEvent>>()
            .is_some());
        // 物品使用三件套：漏注册时 `world.send_event` 会静默返回 `None`，
        // 于是"包解出来了、玩法层什么也没发生"。这里同时验证发送路径。
        //
        // The three item-use events: when one is unregistered, `world.send_event`
        // silently returns `None` — packets decode while gameplay stays inert. Assert
        // the buffers and the send path together.
        assert!(app
            .world()
            .get_resource::<Events<StartItemUseRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<ReleaseItemUseRequest>>()
            .is_some());
        assert!(app
            .world()
            .get_resource::<Events<ItemBiteEvent>>()
            .is_some());
        let entity = app
            .world()
            .spawn(sc_utils::components::DisplayName("events".to_string()));
        assert!(app
            .world()
            .send_event(StartItemUseRequest {
                entity,
                slot: 0,
                item_runtime_id: 285,
            })
            .is_some());
        assert!(app
            .world()
            .send_event(ReleaseItemUseRequest {
                entity,
                slot: 0,
                item_runtime_id: 285,
            })
            .is_some());
        assert!(app
            .world()
            .send_event(ItemBiteEvent {
                entity,
                item_runtime_id: 285,
            })
            .is_some());
    }
}
