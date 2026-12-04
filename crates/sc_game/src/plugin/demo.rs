//! 演示系统：`demo_systems=true` 时的跨世界实体迁移。
//!
//! Demo systems: cross-world entity migration when `demo_systems=true`.

use sc_ecs::params::local::Local;
use sc_ecs::params::resource::{Res, ResMut};
use sc_log::t_log;

use crate::config::world::{DEMO_TRANSFER_INTERVAL_TICKS, GAME_WORLD_NETHER, GAME_WORLD_OVERWORLD};
use crate::plugin::DemoSystems;
use crate::region::{EntityRegion, RegionId};
use crate::world::{GameWorldId, WorldHub};

/// Demo: every 300 ticks migrate the main world's first demo entity to
/// the nether world instance. Runs only with demo_systems=true.
pub(super) fn demo_cross_world_transfer(
    hub: ResMut<WorldHub>,
    mut tick: Local<u32>,
    demo: Res<DemoSystems>,
) {
    if !demo.0 {
        return;
    }
    *tick += 1;
    if !(*tick).is_multiple_of(DEMO_TRANSFER_INTERVAL_TICKS) {
        return;
    }
    let source = hub
        .get(&GameWorldId(GAME_WORLD_OVERWORLD))
        .map(|game| game.world.clone());
    let target = hub
        .get(&GameWorldId(GAME_WORLD_NETHER))
        .map(|game| game.world.clone());
    let (Some(source), Some(target)) = (source, target) else {
        return;
    };
    let Some(entity) = source
        .entities_with_component::<EntityRegion<RegionId>>()
        .first()
        .copied()
    else {
        return;
    };
    if let Some(new_entity) = source.transfer_entity(&target, &entity) {
        log::info!(
            "{}",
            t_log!(
                "console.game.demo_transfer",
                entity = format!("{new_entity:?}")
            )
        );
    }
}
