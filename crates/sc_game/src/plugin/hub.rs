//! 多世界 tick 与跨世界投递：计数、ping、公告与传送请求。
//!
//! Multi-world tick and cross-world dispatch: counters, pings,
//! announcements and teleport requests.

use sc_ecs::params::resource::{Res, ResMut};
use sc_ecs::world::World;
use sc_log::t_log;
use sc_utils::game::client::MinecraftClient;

use crate::config::world::{
    DEMO_ANNOUNCE_INTERVAL_TICKS, DEMO_PING_INTERVAL_TICKS, DEMO_TELEPORT_INTERVAL_TICKS,
    GAME_WORLD_NETHER, GAME_WORLD_OVERWORLD,
};
use crate::plugin::DemoSystems;
use crate::world::{
    AnnouncementBus, CrossWorldPing, GameWorldId, PingBus, PingMailbox, TeleportBus,
    TeleportRequest, TickCounter, WorldAnnouncement, WorldHub,
};

/// Multi-world tick: advance per-instance `TickCounter`s, emit one
/// network intent per 40 ticks, ping main from other worlds per 100,
/// and demo a cross-world teleport per 500.
pub(super) fn hub_tick(
    world: World,
    mut hub: ResMut<WorldHub>,
    mut ping_bus: ResMut<PingBus>,
    mut teleport_bus: ResMut<TeleportBus>,
    mut announcement_bus: ResMut<AnnouncementBus>,
    demo: Res<DemoSystems>,
) {
    for child in hub.running_mut() {
        let mut ticks = 0u64;
        if let Some(mut counter) = child.world.get_resource_mut::<TickCounter>() {
            counter.ticks += 1;
            ticks = counter.ticks;
        }
        // Branch B: outbound intents (fire-and-forget bypass).
        if !demo.0 {
            continue;
        }
        // Cross-world example: ping main from this world.
        if ticks.is_multiple_of(DEMO_PING_INTERVAL_TICKS)
            && child.id != GameWorldId(GAME_WORLD_OVERWORLD)
        {
            ping_bus.send(
                child.id,
                GameWorldId(GAME_WORLD_OVERWORLD),
                CrossWorldPing {
                    origin: child.id,
                    from_tick: ticks,
                },
            );
        }
        // Every 400 ticks the nether announces to main.
        if ticks.is_multiple_of(DEMO_ANNOUNCE_INTERVAL_TICKS)
            && child.id == GameWorldId(GAME_WORLD_NETHER)
        {
            announcement_bus.send(
                child.id,
                GameWorldId(GAME_WORLD_OVERWORLD),
                WorldAnnouncement {
                    from: child.id,
                    message: format!("下界 tick {} 公告", ticks),
                },
            );
        }
        // Demo: every 500 ticks teleport the first online player to the nether.
        if ticks.is_multiple_of(DEMO_TELEPORT_INTERVAL_TICKS)
            && child.id == GameWorldId(GAME_WORLD_OVERWORLD)
        {
            if let Some(player) = world
                .entities_with_component::<MinecraftClient>()
                .first()
                .copied()
            {
                teleport_bus.send(
                    child.id,
                    GameWorldId(GAME_WORLD_NETHER),
                    TeleportRequest {
                        from: child.id,
                        to: GameWorldId(GAME_WORLD_NETHER),
                        entity: player,
                        x: 8.0,
                        y: 64.0,
                        z: 8.0,
                    },
                );
            }
        }
    }
}

/// Cross-world dispatch: deliver the bus outbox to target mailboxes.
pub(super) fn dispatch_ping_events(world: World, mut hub: ResMut<WorldHub>) {
    let Some(mut bus) = world.get_resource_mut::<PingBus>() else {
        return;
    };
    let events = bus.drain_outbox();
    if events.is_empty() {
        return;
    }
    for event in events {
        if let Some(child) = hub.get_mut(&event.to) {
            match child.world.get_resource_mut::<PingMailbox>() {
                Some(mut mailbox) => mailbox.push(event),
                None => {
                    let mut mailbox = PingMailbox::default();
                    mailbox.push(event);
                    child.world.insert_resource(mailbox);
                }
            }
        } else {
            log::debug!("cross-world event target {} missing, dropping", event.to.0);
        }
    }
}

/// Cross-world announcement consumption (placeholder: logs for now).
pub(super) fn process_announcements(_world: World, mut bus: ResMut<AnnouncementBus>) {
    let announcements = bus.drain_outbox();
    for event in announcements {
        log::info!(
            "{}",
            t_log!(
                "console.game.announce",
                from = event.from.0,
                to = event.payload.from.0,
                message = event.payload.message
            )
        );
    }
}
