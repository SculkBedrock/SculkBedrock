//! 世界/存储 crate：区块数据、LevelDB 列式存储、世界加载与脏区块写回。
//!
//! World/storage crate: chunk data, LevelDB columnar storage, world loading
//! and dirty-chunk writeback.

use crate::chunk_executor::WorldChunkExecutor;
use crate::chunk_view::{ChunkSendSettings, LevelChunkCache};
use crate::manager::{MinecraftWorldId, MinecraftWorldManager};
use crate::world_loader::dir_loader::WorldDirectoryLoader;
use crate::world_loader::worlds::dir::DirectoryWorld;
use crate::world_loader::WorldLoaderTrait;
use crate::writeback::ChunkWritebackExecutor;
use chrono::Local;
use log::{error, info, trace};
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::Res;
use sc_ecs::schedule::{Last, Update};
use sc_ecs::world::World;
use sc_log::t_log;
use sc_utils::event::{SCExit, SCExitReason, SCExitType};
use sc_utils::game::structs::server_properties::ServerProperties;
use sc_utils::schedule::SCPreLoad;
use sc_utils::world::r#type::WorldType;
use std::env;
use std::io::{Error, ErrorKind};
use std::time::Duration;

pub mod biome;
pub mod block_dictionary;
pub mod chunk;
pub mod chunk_executor;
pub mod chunk_view;
pub mod data_reader;
pub mod dimension;
pub mod leveldb;
pub mod manager;
pub mod storage;
pub mod world;
pub mod generation;
pub mod world_loader;
pub mod writeback;

/// 世界插件：向 App 注册世界加载、区块写回轮询与退出时落盘系统。
///
/// World plugin: registers world loading, chunk-writeback polling and
/// shutdown-flush systems on the App.
pub struct SCWorldPlugin;

impl Plugin for SCWorldPlugin {
    fn build(&self, app: &App) {
        app.add_systems(SCPreLoad, load_world)
            .add_systems(Update, process_chunk_writebacks)
            // Shutdown flush: stop the chunk executor, then write dirty chunks.
            // Registered at Last; this plugin registers before SCGamePlugin,
            // so this system runs before the exit system and flush completes.
            .add_systems(Last, on_exit_flush_chunks);
    }
}

/// 退出时落盘：收到 [`SCExit`] 后先停掉 [`WorldChunkExecutor`]，
/// 再把所有脏区块写回存储。
///
/// Shutdown flush: on [`SCExit`], stop the [`WorldChunkExecutor`] first, then
/// write all dirty chunks back to storage.
fn on_exit_flush_chunks(world: World, mut reader: EventReader<SCExit>) {
    if reader.read().next().is_none() {
        return;
    }
    // 1) Stop the chunk executor (idempotent).
    if let Some(executor) = world.get_resource::<WorldChunkExecutor>() {
        executor.shutdown();
        info!("{}", t_log!("console.world.executor_stopped"));
    }
    if let Some(writebacks) = world
        .get_resource::<ChunkWritebackExecutor>()
        .map(|resource| (*resource).clone())
    {
        // Bounded wait: never join forever on a wedged disk without reporting.
        let shutdown = writebacks.shutdown();
        let mut completed = 0usize;
        loop {
            let report = writebacks.poll_completed(usize::MAX);
            completed += report.completed;
            if report.completed == 0 {
                break;
            }
        }
        let unconfirmed = writebacks.in_flight_jobs();
        if shutdown.is_complete() && unconfirmed == 0 {
            info!(
                "{}",
                t_log!("console.world.writeback_stopped", completed = completed)
            );
        } else {
            // Report unconfirmed data explicitly instead of silently claiming safety.
            error!(
                "{}",
                t_log!(
                    "console.world.writeback_unconfirmed",
                    completed = completed,
                    timed_out = shutdown.timed_out,
                    unconfirmed = shutdown.unconfirmed_jobs,
                    unconfirmed_bytes = shutdown.unconfirmed_bytes,
                    at_timeout = shutdown.unconfirmed_jobs,
                    bytes = shutdown.unconfirmed_bytes
                )
            );
        }
    }
    // 2) Flush dirty chunks of all worlds; report success only when the dirty set drains.
    let providers = {
        let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
            error!("{}", t_log!("console.world.exit_flush_no_manager"));
            return;
        };
        manager
            .worlds()
            .map(|minecraft_world| minecraft_world.chunk_provider.clone())
            .collect::<Vec<_>>()
    };
    let mut attempted = 0usize;
    let mut saved = 0usize;
    let mut failed = 0usize;
    let mut changed_during_save = 0usize;
    let mut remaining_dirty = Some(0usize);
    let mut scan_failed = false;
    let mut key_samples_truncated = false;
    for provider in providers {
        provider.shutdown_generation();
        let report = provider.flush_dirty_report();
        attempted += report.attempted;
        saved += report.saved;
        failed += report.failed_count;
        changed_during_save += report.changed_during_save_count;
        scan_failed |= report.scan_failed;
        key_samples_truncated |= report.key_samples_truncated;
        remaining_dirty = match (remaining_dirty, report.remaining_dirty) {
            (Some(total), Some(world_dirty)) => Some(total.saturating_add(world_dirty)),
            _ => None,
        };
    }
    if failed == 0 && changed_during_save == 0 && remaining_dirty == Some(0) && !scan_failed {
        info!(
            "{}",
            t_log!(
                "console.world.exit_flush_done",
                saved = saved,
                attempted = attempted
            )
        );
    } else {
        error!(
            "{}",
            t_log!(
                "console.world.exit_flush_unconfirmed",
                attempted = attempted,
                saved = saved,
                failed = failed,
                changed = changed_during_save,
                remaining = format!("{remaining_dirty:?}"),
                scan = scan_failed,
                keys = key_samples_truncated
            )
        );
    }
}

/// 轮询有界的 SaveAck，并按公平、有界的方式准入新的脏区块快照。
/// 本系统只在 ECS 资源锁下克隆 world/provider 句柄，存储工作由专职
/// 写回 worker 执行。
///
/// Poll bounded SaveAcks and admit a fair, bounded number of new dirty
/// snapshots. This system only clones world/provider handles under the ECS
/// resource guard; storage work runs on the dedicated writeback workers.
fn process_chunk_writebacks(world: World) {
    const MAX_COMPLETIONS_PER_TICK: usize = 32;
    const MAX_SUBMISSIONS_PER_TICK: usize = 8;

    let Some(writebacks) = world
        .get_resource::<ChunkWritebackExecutor>()
        .map(|resource| (*resource).clone())
    else {
        return;
    };
    let completed = writebacks.poll_completed(MAX_COMPLETIONS_PER_TICK);
    if completed.failed > 0 || completed.superseded > 0 {
        log::warn!(
            "{}",
            t_log!(
                "console.world.dirty_ack",
                saved = completed.saved,
                failed = completed.failed,
                superseded = completed.superseded
            )
        );
    }
    let aged = writebacks.overdue_report(Duration::from_secs(10), 8);
    if aged.newly_overdue > 0 {
        log::warn!(
            "{}",
            t_log!(
                "console.world.dirty_overdue",
                new = aged.newly_overdue,
                total = aged.overdue,
                oldest = format!("{:?}", aged.oldest_age),
                keys = format!("{:?}", aged.key_samples)
            )
        );
    }

    let worlds = {
        let Some(manager) = world.get_resource::<MinecraftWorldManager>() else {
            return;
        };
        manager
            .worlds()
            .map(|minecraft_world| {
                (
                    minecraft_world.world_id.clone(),
                    minecraft_world.chunk_provider.clone(),
                )
            })
            .collect::<Vec<(MinecraftWorldId, crate::storage::WorldChunkProvider)>>()
    };
    let submitted = writebacks.submit_worlds_round_robin(&worlds, MAX_SUBMISSIONS_PER_TICK);
    if submitted > 0 {
        trace!("world >> admitted {submitted} dirty chunk writeback(s)");
    }
}

/// 是否已有与主世界名匹配的世界（世界身份取各世界目录下
/// `levelname.txt` 内容，缺失时为 `SculkBedrock Level`）。
///
/// Returns whether any world name matches the overworld name (world identity
/// comes from each world directory's `levelname.txt`, defaulting to
/// `SculkBedrock Level` when absent).
///
/// - `worlds`: 待检查的世界切片
/// - `overworld_name`: 目标主世界名，严格大小写相等
fn has_overworld_name(worlds: &[crate::world::MinecraftWorld], overworld_name: &str) -> bool {
    worlds
        .iter()
        .any(|world| world.world_name == overworld_name)
}

/// 轮询 `worlds/` 直到出现主世界；启动暂停在此处，不退出进程。
///
/// 返回 `Some` 时必含主世界；等待期间收到关闭信号返回 `None`
/// （调用方发 SCExit 走正常退出）。每 30s 重打一次提醒，
/// 提醒里带出已发现的世界名，方便用户对照改名。
///
/// Polls `worlds/` until the overworld appears; startup pauses here instead
/// of exiting the process.
///
/// A `Some` result always contains the overworld; returns `None` when a
/// shutdown signal arrives while waiting (the caller then sends SCExit for a
/// normal exit). Re-prints a reminder every 30s listing the discovered world
/// names so the user can rename accordingly.
///
/// - `loader`: 世界目录加载器
/// - `overworld_name`: 目标主世界名
fn wait_for_overworld(
    loader: &WorldDirectoryLoader,
    overworld_name: &str,
) -> Option<Vec<crate::world::MinecraftWorld>> {
    const POLL_INTERVAL: Duration = Duration::from_secs(1);
    const REMINDER_EVERY_SECS: u64 = 30;
    const MAX_LISTED_WORLDS: usize = 5;

    let prompt = |found: &[String]| {
        let mut listed = found.iter().take(MAX_LISTED_WORLDS).cloned().collect::<Vec<_>>();
        if found.len() > MAX_LISTED_WORLDS {
            listed.push("…".to_string());
        }
        log::warn!(
            "{}",
            t_log!(
                "console.world.waiting_for_world",
                dir = loader.dir().display(),
                name = overworld_name,
                found = if listed.is_empty() {
                    "-".to_string()
                } else {
                    listed.join(", ")
                }
            )
        );
    };
    prompt(&[]);
    let mut waited_secs = 0u64;
    loop {
        std::thread::sleep(POLL_INTERVAL);
        if sc_utils::event::shutdown_requested() {
            return None;
        }
        waited_secs += 1;
        // Cheap poll: directory names only, no `level.dat` parse and no
        // LevelDB open. The full load below (which opens every world's
        // database) runs only after the wanted name appears on disk, so a
        // permanently mismatched name no longer churns open/close cycles.
        let found = loader
            .peek_names()
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>();
        if !found.iter().any(|name| name == overworld_name) {
            if waited_secs.is_multiple_of(REMINDER_EVERY_SECS) {
                prompt(&found);
            }
            continue;
        }
        // Name present: single full load. A transient open failure (e.g. a
        // concurrent holder briefly locking the db, which `get_worlds`
        // skips with a warning) must not exit startup without an overworld,
        // so keep waiting instead of returning a world list without one.
        let worlds = loader.get_worlds();
        if has_overworld_name(&worlds, overworld_name) {
            return Some(worlds);
        }
        if waited_secs.is_multiple_of(REMINDER_EVERY_SECS) {
            let found = worlds
                .iter()
                .map(|world| world.world_name.clone())
                .collect::<Vec<_>>();
            prompt(&found);
        }
    }
}

/// 把 `[world] seed` 解析成世界种子。
///
/// Parses `[world] seed` into a world seed.
///
/// - 空或 `random`：取当前时间派生一个随机种子；
/// - 十进制整数：直接使用；
/// - 其他字符串：FNV-1a 哈希成确定性种子（与原版"文本种子"手感一致）。
///
/// - empty or `random`: derive a random seed from the clock;
/// - decimal integer: use it verbatim;
/// - anything else: FNV-1a hash into a deterministic seed.
fn parse_world_seed(raw: &str) -> i64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("random") {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        return ((nanos as u64) ^ ((nanos >> 64) as u64)) as i64;
    }
    if let Ok(value) = trimmed.parse::<i64>() {
        return value;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in trimmed.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash as i64
}

/// 启动期加载世界：扫描 `worlds/` 目录、分类主世界/下界/末地，
/// 创建区块执行器与写回执行器并注册为 ECS 资源；失败时发 SCExit。
///
/// Loads worlds at startup: scans the `worlds/` directory, classifies
/// overworld/nether/end, creates the chunk executor and writeback executor
/// and registers them as ECS resources; sends SCExit on failure.
fn load_world(world: World, server_properties: Res<ServerProperties>) {
    //world
    let start = Local::now().timestamp_millis();
    let mut current_dir = match env::current_dir() {
        Ok(current_dir) => current_dir,
        Err(error) => {
            error!("{}", t_log!("console.world.cwd_fail", error = error));
            world.send_event(SCExit::new(
                SCExitReason::Error(Box::new(error)),
                SCExitType::Shutdown,
            ));
            return;
        }
    };
    current_dir.push("worlds");
    let loader = WorldDirectoryLoader::new(current_dir);
    let overworld_name = server_properties.overworld_name.clone();
    let the_nether_name = server_properties.the_nether_name.clone();
    let the_end_name = server_properties.the_end_name.clone();
    let mut worlds = loader.get_worlds();
    // 没有主世界时先尝试**自动创建**（目录缺失，或目录里没有可解析的 level.dat）：
    // 首次部署不该卡在"等你放一个世界进来"，而应该直接开出一个可玩的默认世界。
    // 只有创建失败（磁盘只读、模板损坏等）才退回等待循环。
    //
    // When the overworld is absent, try to **create** it first (missing directory
    // or unparsable level.dat): a fresh deploy should produce a playable world
    // instead of waiting for one to appear. Only a failed creation (read-only
    // disk, corrupt template, ...) falls back to the wait loop.
    if !has_overworld_name(&worlds, &overworld_name) {
        let target_dir = loader.dir().join(&overworld_name);
        let level_dat = target_dir.join("level.dat");
        let needs_create =
            !level_dat.is_file() || crate::data_reader::WorldDataReader::new(level_dat).is_err();
        if needs_create {
            let seed = parse_world_seed(&server_properties.seed);
            match DirectoryWorld::create_default_world(target_dir, &overworld_name, seed) {
                Ok(_) => {
                    info!(
                        "{}",
                        t_log!(
                            "console.world.auto_created",
                            name = overworld_name,
                            seed = seed
                        )
                    );
                    worlds = loader.get_worlds();
                }
                Err(error) => {
                    log::warn!(
                        "{}",
                        t_log!(
                            "console.world.auto_create_fail",
                            name = overworld_name,
                            error = error
                        )
                    );
                }
            }
        }
    }
    // No overworld yet (fresh deploy): pause startup and wait instead of
    // exiting, so the user can add worlds without restarting the process.
    if !has_overworld_name(&worlds, &overworld_name) {
        let Some(waited) = wait_for_overworld(&loader, &overworld_name) else {
            // Shutdown signal received while waiting: send SCExit for the
            // normal exit path; Last systems run once after the main loop starts.
            world.send_event(SCExit::new(
                SCExitReason::Error(Box::new(Error::new(
                    ErrorKind::Interrupted,
                    "world wait interrupted",
                ))),
                SCExitType::Shutdown,
            ));
            return;
        };
        worlds = waited;
    }
    let mut world_manager = MinecraftWorldManager::new();
    let primary_group_id = dimension::WorldGroupId::from_group_name(&overworld_name);
    let mut has_overworld = false;

    for mut mc_world in worlds.clone() {
        let world_name = mc_world.world_name.clone();
        trace!("World Name(FILE) >> {}", mc_world.world_name);
        trace!("World Name(NBT) >> {}", world_name);
        let (group_id, group_name, is_primary, ty, dim_type, default_domain) =
            if world_name == overworld_name {
                has_overworld = true;
                (
                    primary_group_id,
                    overworld_name.clone(),
                    true,
                    WorldType::Overworld,
                    dimension::DimensionType::vanilla_overworld(),
                    dimension::ProfileDomainId::default_domain(),
                )
            } else if world_name == the_nether_name {
                (
                    primary_group_id,
                    overworld_name.clone(),
                    false,
                    WorldType::TheNether,
                    dimension::DimensionType::vanilla_the_nether(),
                    dimension::ProfileDomainId::default_domain(),
                )
            } else if world_name == the_end_name {
                (
                    primary_group_id,
                    overworld_name.clone(),
                    false,
                    WorldType::TheEnd,
                    dimension::DimensionType::vanilla_the_end(),
                    dimension::ProfileDomainId::default_domain(),
                )
            } else {
                (
                    dimension::WorldGroupId::from_group_name(&world_name),
                    world_name.clone(),
                    false,
                    WorldType::Overworld,
                    dimension::DimensionType::vanilla_overworld(),
                    dimension::ProfileDomainId::new(format!("group:{world_name}")),
                )
            };

        if ty == WorldType::Overworld {
            let policy = match manager::WorldGroupPolicy::load_from_group_dir(
                &mc_world.world_path,
                default_domain,
            ) {
                Ok(policy) => policy,
                Err(detail) => {
                    error!("world_group.json validation failed: {detail}");
                    world.send_event(SCExit::new(
                        SCExitReason::Error(Box::new(Error::other(detail))),
                        SCExitType::Shutdown,
                    ));
                    return;
                }
            };
            world_manager.ensure_group(
                group_id,
                group_name,
                mc_world.world_path.clone(),
                policy,
                is_primary,
            );
        } else if world_manager.get_group(&group_id).is_none() {
            world_manager.ensure_group(
                group_id,
                group_name,
                mc_world.world_path.clone(),
                manager::WorldGroupPolicy::default(),
                is_primary,
            );
        }

        mc_world.world_data.world_type = Some(ty.clone());
        let mc_world = mc_world.with_dimension_binding(group_id, dim_type);
        trace!("World Type: {:?}", ty);
        world_manager.push_world_in_group(group_id, ty, mc_world);
    }

    // Shut the server down when no overworld is found.
    // (Unreachable after the wait above, which only returns with an
    // overworld present; kept as a guard.)
    if !has_overworld {
        world.send_event(SCExit::new(
            SCExitReason::Error(Box::new(Error::new(
                ErrorKind::NotFound,
                "No overworld found",
            ))),
            SCExitType::Shutdown,
        ));
        return;
    }

    let executor = match WorldChunkExecutor::new(WorldChunkExecutor::default_worker_count()) {
        Ok(executor) => executor,
        Err(error) => {
            error!(
                "{}",
                t_log!("console.world.chunk_workers_fail", error = error)
            );
            world.send_event(SCExit::new(
                SCExitReason::Error(Box::new(error)),
                SCExitType::Shutdown,
            ));
            return;
        }
    };
    let writebacks =
        match ChunkWritebackExecutor::new(ChunkWritebackExecutor::default_worker_count()) {
            Ok(writebacks) => writebacks,
            Err(error) => {
                executor.shutdown();
                error!(
                    "{}",
                    t_log!("console.world.writeback_workers_fail", error = error)
                );
                world.send_event(SCExit::new(
                    SCExitReason::Error(Box::new(error)),
                    SCExitType::Shutdown,
                ));
                return;
            }
        };

    world.insert_resource(world_manager);
    // Chunk pipeline config ([chunk] section, falls back to defaults when absent).
    world.insert_resource(ChunkSendSettings::from_properties(
        server_properties.view_distance,
        server_properties.chunks_per_tick,
        server_properties.spawn_threshold,
    ));
    // Chunk payload cache (consumed by order_chunks/send_next_chunk).
    world.insert_resource(LevelChunkCache::default());
    // Chunk load/generate executor: LevelDB I/O + worldgen run off Tokio,
    // on a dedicated bounded worker pool with same-key dedup; send_chunks_batch only awaits receipts.
    world.insert_resource(executor);
    world.insert_resource(writebacks);
    let end = Local::now().timestamp_millis();

    info!(
        "{}",
        t_log!("console.level.load", count = worlds.len(), ms = end - start)
    );
}

#[cfg(test)]
mod tests {
    use super::has_overworld_name;
    use crate::manager::MinecraftWorldId;
    use crate::storage::{EmptyWorldStorage, WorldChunkProvider};
    use crate::world::MinecraftWorld;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn test_world(name: &str) -> MinecraftWorld {
        MinecraftWorld::new(
            MinecraftWorldId::random(),
            name.to_string(),
            PathBuf::from(name),
            sc_utils::world::data::MinecraftWorldData::default(),
            WorldChunkProvider::new_testing(Arc::new(EmptyWorldStorage)),
        )
    }

    /// 等待恢复条件：主世界名匹配即继续，空目录/名字对不上就一直等。
    ///
    /// Wait-recovery condition: continue once the overworld name matches; keep
    /// waiting on an empty directory or mismatched names.
    #[test]
    fn overworld_match_resumes_but_empty_or_mismatched_names_keep_waiting() {
        assert!(!has_overworld_name(&[], "OverWorld"));
        assert!(has_overworld_name(&[test_world("OverWorld")], "OverWorld"));
        assert!(!has_overworld_name(&[test_world("SculkBedrock Level")], "OverWorld"));
        assert!(has_overworld_name(
            &[test_world("SculkBedrock Level"), test_world("OverWorld")],
            "OverWorld"
        ));
        // Case and surrounding whitespace must match exactly, same as the
        // startup classification logic.
        assert!(!has_overworld_name(&[test_world("overworld")], "OverWorld"));
    }
}
