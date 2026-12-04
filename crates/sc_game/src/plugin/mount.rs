//! 世界实例挂载：默认世界、演示区域与维度空间。
//!
//! World-instance mounting: default world, demo regions and dimension spaces.

use std::sync::Arc;

use sc_ecs::params::resource::{Res, ResMut};
use sc_ecs::world::World;
use sc_entity::motion::{PhysicsBody, Position, Rotation, Transform};
use sc_log::t_log;
use sc_utils::world::r#type::WorldType;
use sc_world::manager::MinecraftWorldManager;

use crate::config::time::TICK_INTERVAL as GAME_TICK_INTERVAL;
use crate::config::world::{
    DIMENSION_END, DIMENSION_NETHER, DIMENSION_OVERWORLD, GAME_WORLD_CUSTOM_START, GAME_WORLD_END,
    GAME_WORLD_NETHER, GAME_WORLD_OVERWORLD,
};
use crate::plugin::DemoSystems;
use crate::region::{
    region_tick, EntityRegion, RegionCommands, RegionDriver, RegionHub, RegionId,
    RegionPhysicsCommand,
};
use crate::world::{GameWorldEntry, GameWorldId, GameWorldMap, RegionPingBus, WorldHub};

/// Mount the main world instance at startup (GameWorldId(0)).
pub(super) fn spawn_default_world(mut hub: ResMut<WorldHub>) {
    if !hub.contains(&GameWorldId(GAME_WORLD_OVERWORLD)) {
        hub.spawn_world(GameWorldId(GAME_WORLD_OVERWORLD));
        log::info!("{}", t_log!("console.game.world_mounted"));
    }
}

/// Region demo: split the main world into 2x2 regions with demo entities.
///
/// Tick interval (50ms = 20 TPS) and the `region_tick` function come from
/// this plugin; `RegionDriver` itself takes any game parameters.
pub(super) fn spawn_demo_regions(
    world: World,
    mut driver: ResMut<RegionDriver<RegionId>>,
    demo: Res<DemoSystems>,
) {
    // Take the main world's ECS World handle (shared with region threads).
    let child = {
        let Some(hub) = world.get_resource::<WorldHub>() else {
            return;
        };
        let Some(game) = hub.get(&GameWorldId(GAME_WORLD_OVERWORLD)) else {
            return;
        };
        game.world.clone()
    };

    // Region registry and event bus live on the main world.
    child.insert_resource(RegionHub::<RegionId>::default());
    child.insert_resource(RegionPingBus::default());
    // Shared world manager: region threads read chunk data through it.
    if let Some(manager) = world.get_resource::<MinecraftWorldManager>() {
        child.insert_resource((*manager).clone());
    }
    // Sync the demo switch into child worlds.
    child.insert_resource(*demo);

    // Production mode (demo_systems=false) starts no demo region threads
    // or entities; player region ownership and dimensions are unaffected.
    if !demo.0 {
        log::info!("{}", t_log!("console.game.demo_skipped"));
        return;
    }

    let mut regions = Vec::new();
    for x in 0..2 {
        for z in 0..2 {
            let region = RegionId::new(GameWorldId(GAME_WORLD_OVERWORLD), x, z);
            if let Some(mut hub) = child.get_resource_mut::<RegionHub<RegionId>>() {
                hub.spawn_region(region);
            }
            // Demo entities: 2 per region with Transform + PhysicsBody at
            // different heights so gravity is observable.
            for i in 0..2 {
                child.spawn((
                    EntityRegion(region),
                    Transform::new(
                        Position::new(x as f32 * 4.0, 80.0 + i as f32, z as f32 * 4.0),
                        Rotation::default(),
                    ),
                    PhysicsBody::default(),
                ));
            }
            regions.push(region);
        }
    }

    // Start one region thread per region sharing the child World.
    for region in regions {
        driver.start(&child, region, GAME_TICK_INTERVAL, region_tick);
    }
    log::info!(
        "{}",
        t_log!(
            "console.game.regions_started",
            count = driver.region_count(),
            ms = GAME_TICK_INTERVAL.as_millis()
        )
    );
}

/// Mount per-dimension GameWorld instances (Overworld=0 / Nether=1 /
/// End=2) and fill the `GameWorldMap`.
///
/// Startup: spawn a `GameWorld` + `RegionHub` for every mounted dimension space across all `WorldGroup`s.
/// Primary Overworld/Nether/End keep `GameWorldId(0/1/2)` for compatibility; custom dimensions and
/// secondary world groups receive deterministic sequential ids starting from `3`.
pub(super) fn spawn_dimensions(
    world: World,
    mut hub: ResMut<WorldHub>,
    mut map: ResMut<GameWorldMap>,
) {
    let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
        return;
    };

    let mut ordered_spaces: Vec<(GameWorldId, &sc_world::world::MinecraftWorld)> = Vec::new();
    let mut next_custom_id = GAME_WORLD_CUSTOM_START;

    for group in manager.groups() {
        let mut group_spaces: Vec<&sc_world::world::MinecraftWorld> = group
            .spaces
            .values()
            .filter_map(|id| manager.get_world(id))
            .collect();
        group_spaces.sort_by_key(|w| w.dimension_type.type_id);

        for mc_world in group_spaces {
            let assigned = if group.is_primary {
                match mc_world.dimension_type.identifier.as_str() {
                    DIMENSION_OVERWORLD => GameWorldId(GAME_WORLD_OVERWORLD),
                    DIMENSION_NETHER => GameWorldId(GAME_WORLD_NETHER),
                    DIMENSION_END => GameWorldId(GAME_WORLD_END),
                    _ => {
                        let id = GameWorldId(next_custom_id);
                        next_custom_id += 1;
                        id
                    }
                }
            } else {
                let id = GameWorldId(next_custom_id);
                next_custom_id += 1;
                id
            };
            ordered_spaces.push((assigned, mc_world));
        }
    }

    // Fallback for test harnesses constructing MinecraftWorldManager without explicit groups.
    if ordered_spaces.is_empty() {
        for (world_type, id) in [
            (WorldType::Overworld, GAME_WORLD_OVERWORLD),
            (WorldType::TheNether, GAME_WORLD_NETHER),
            (WorldType::TheEnd, GAME_WORLD_END),
        ] {
            if let Some(mc_world) = manager.get_worlds_by_type(&world_type).first().copied() {
                ordered_spaces.push((GameWorldId(id), mc_world));
            }
        }
    }

    for (game_world_id, minecraft_world) in ordered_spaces {
        if !hub.contains(&game_world_id) {
            hub.spawn_world(game_world_id);
        }
        if let Some(game_world) = hub.get(&game_world_id) {
            let child = game_world.world.clone();
            if child.get_resource::<MinecraftWorldManager>().is_none() {
                child.insert_resource((*manager).clone());
            }
            if child.get_resource::<RegionHub<RegionId>>().is_none() {
                child.insert_resource(RegionHub::<RegionId>::default());
            }
            if child.get_resource::<RegionPingBus>().is_none() {
                child.insert_resource(RegionPingBus::default());
            }
            if child.get_resource::<RegionCommands>().is_none() {
                let commands = RegionCommands::default();
                commands.register(Arc::new(RegionPhysicsCommand));
                child.insert_resource(commands);
            }
        }
        map.insert(game_world_id, GameWorldEntry::from_world(minecraft_world));
    }
    log::info!("{}", t_log!("console.game.dimensions", count = hub.count()));
}
