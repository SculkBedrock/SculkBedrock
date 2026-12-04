//! 启动开关与退出收尾系统。
//!
//! Startup switches and shutdown-draining systems.

use std::time::Duration;

use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_log::t_log;
use sc_utils::event::SCExit;

use crate::plugin::DemoSystems;
use crate::region::{BoundedRegionScheduler, RegionDriver, RegionId};

/// Load the demo switch from server properties (default off).
pub(super) fn init_demo_flag(world: World, mut demo: ResMut<DemoSystems>) {
    if let Some(properties) =
        world.get_resource::<sc_utils::game::structs::server_properties::ServerProperties>()
    {
        demo.0 = properties.demo_systems;
    }
    if demo.0 {
        log::info!("{}", t_log!("console.game.demo_on"));
    } else {
        log::info!("{}", t_log!("console.game.demo_off"));
    }
}

/// Stop all region threads and flush player profile writebacks on SCExit (e.g. stop command).
pub(super) fn on_exit_shutdown_regions(
    world: World,
    mut driver: ResMut<RegionDriver<RegionId>>,
    mut reader: EventReader<SCExit>,
) {
    if reader.read().next().is_some() {
        if let Some(mut scheduler) =
            world.get_resource_mut::<BoundedRegionScheduler<RegionId>>()
        {
            scheduler.shutdown();
        }
        driver.shutdown();
        if let Some(profiles) = world.get_resource::<crate::profile::PlayerProfileStore>() {
            let remaining = profiles.flush_and_shutdown(Duration::from_secs(3));
            if remaining > 0 {
                log::warn!("player profile shutdown flush ended with {remaining} dirty entry(ies)");
            }
        }
        log::info!("{}", t_log!("console.game.regions_stopped"));
        log::info!("{}", t_log!("console.game.exit_done"));
        // Flush order: the last log line enters the sink before the log thread closes.
        sc_log::file::shutdown();
        if sc_utils::host_mode::is_hosted() {
            // Hosted mode (GUI/mobile embedding): only set the stopped flag;
            // the host runner polls it and returns normally.
            sc_utils::host_mode::notify_server_stopped();
        } else {
            // Graceful exit: stop command, Ctrl+C, and terminal close converge here.
            std::process::exit(0);
        }
    }
}
