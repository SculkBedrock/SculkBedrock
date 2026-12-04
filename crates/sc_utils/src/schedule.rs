use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::schedule::{PreStartup, ScheduleLabel, Update};

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCPreStartup;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCStartup;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCPreLoad;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCLoad;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCPostLoad;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCPluginConnectionUpdate;
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCConnectionUpdate;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCPluginEventUpdate;
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCEventUpdate;

// ---- Movement systems ----
/// 消费玩家输入缓冲（PlayerAuthInput），只发出校验事件、不应用位移。
///
/// Consumes the player input buffer (PlayerAuthInput) and emits validation events without applying movement.
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCMovementInput;
/// 区域本地的玩法 tick 阶段：实体/掉落物/方块刻/传送门/维度事务。
///
/// Region-local gameplay tick: entities, item drops, block ticks, portals and
/// dimension transfers.
///
/// 归属：这些系统按实体/区块所有者分区，**不是**全服控制任务。当前根 runner
/// 仍单线程执行一次；`RegionScheduler` 接管后应改为按 region 并行执行
/// （统一架构 §5.2）。全服控制任务（连接生命周期、WorldHub 路由、公告投递）
/// 留在根 `Update`，不要注册到这里。
///
/// Ownership: these systems are partitioned by entity/chunk owner and are
/// **not** server-wide control tasks. The root runner still executes this
/// stage once, single-threaded; once `RegionScheduler` takes over it must run
/// per region in parallel (unified architecture §5.2). Server-wide control
/// tasks (connection lifecycle, WorldHub routing, announcements) stay in the
/// root `Update` and must not be registered here.
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCGameTick;
/// 按阈值去重地广播 MovePlayer / MoveEntityAbsolute / SetEntityMotion，并做可见集同步。
///
/// Threshold-dedup broadcast of MovePlayer / MoveEntityAbsolute / SetEntityMotion plus viewer sync.
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCMovementBroadcast;

// ---- Chunk pipeline ----
/// 每玩家的 chunk 重排（螺旋遍历 load_queue / NetworkChunkPublisherUpdate / 卸载调度）。
///
/// Per-player chunk reorder (spiral load_queue walk / NetworkChunkPublisherUpdate / unload scheduling).
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCChunkReorder;
/// 每 tick 按预算发送 load_queue（异步加载 + LevelChunkCache 编码 + PLAYER_SPAWN 阈值）。
///
/// Budgeted per-tick load_queue send (async load + LevelChunkCache encode + PLAYER_SPAWN threshold).
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SCChunkSend;

pub struct SCSchedulePlugin;

impl Plugin for SCSchedulePlugin {
    fn build(&self, app: &App) {
        app.insert_startup_schedule_after(PreStartup, SCPreStartup)
            .insert_startup_schedule_after(SCPreStartup, SCStartup)
            .insert_startup_schedule_after(SCStartup, SCPreLoad)
            .insert_startup_schedule_after(SCPreLoad, SCLoad)
            .insert_startup_schedule_after(SCLoad, SCPostLoad)
            .insert_schedule_before(Update, SCMovementInput)
            .insert_schedule_after(Update, SCMovementBroadcast)
            // 玩法 tick 位于根 Update 之后、广播之前：顺序与原先 Update 内一致，
            // 但归属独立阶段，供 RegionScheduler 按 region 驱动。
            // Gameplay tick sits after root Update and before broadcast: the
            // order matches the former in-Update sequence while giving
            // RegionScheduler a separate, region-drivable stage.
            .insert_schedule_before(SCMovementBroadcast, SCGameTick)
            .insert_schedule_after(SCMovementBroadcast, SCChunkReorder)
            .insert_schedule_after(SCChunkReorder, SCChunkSend)
            .insert_schedule_after(SCChunkSend, SCPluginConnectionUpdate)
            .insert_schedule_after(SCPluginConnectionUpdate, SCConnectionUpdate)
            .insert_schedule_after(SCConnectionUpdate, SCPluginEventUpdate)
            .insert_schedule_after(SCPluginEventUpdate, SCEventUpdate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_ecs::params::resource::ResMut;
    use sc_ecs::resource::Resource;
    use std::sync::{Arc, Mutex};

    #[derive(Resource, Clone, Default)]
    struct Order(Arc<Mutex<Vec<&'static str>>>);

    fn root_system(order: ResMut<Order>) {
        order.0.lock().unwrap().push("update");
    }

    fn gameplay_system(order: ResMut<Order>) {
        order.0.lock().unwrap().push("game");
    }

    fn broadcast_system(order: ResMut<Order>) {
        order.0.lock().unwrap().push("broadcast");
    }

    /// 玩法阶段必须位于根 `Update` 之后、广播之前：这是迁移前 `Update` 内
    /// 顺序的等价落点，也是 RegionScheduler 接管的阶段边界。
    ///
    /// The gameplay stage must run after root `Update` and before broadcast:
    /// the equivalent of the pre-migration in-Update order and the stage
    /// boundary RegionScheduler will take over.
    #[test]
    fn game_tick_runs_between_update_and_broadcast() {
        let app = App::new();
        app.add_plugins(SCSchedulePlugin);
        app.insert_resource(Order::default());
        app.add_systems(Update, root_system);
        app.add_systems(SCGameTick, gameplay_system);
        app.add_systems(SCMovementBroadcast, broadcast_system);

        // First update runs startup labels; the second runs the main loop.
        app.update();
        app.world()
            .get_resource::<Order>()
            .unwrap()
            .0
            .lock()
            .unwrap()
            .clear();
        app.update();

        let order = app.world().get_resource::<Order>().unwrap();
        assert_eq!(
            *order.0.lock().unwrap(),
            vec!["update", "game", "broadcast"]
        );
    }
}
