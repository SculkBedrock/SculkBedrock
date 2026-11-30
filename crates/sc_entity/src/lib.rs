//! 实体身份与生成入口。
//!
//! Entity identity and spawn entry points.
//!
//! - [`MinecraftEntityId`]：进程内唯一实体 id（网络运行时 id 的来源）；
//!   the process-unique entity id (source of the network runtime id);
//! - [`SpawnEntity`]：按标识符把版本包实体定义装配到 ECS 实体上；
//!   assembles a version-pack entity definition onto an ECS entity;
//! - [`EntityNameTag`]：实体显示名（数据组件）。
//!   the entity display name (data component).

use crate::manager::MinecraftEntitiesManager;
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::bundle::Bundle;
use sc_ecs::component::Component;
use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use sc_packloader::entity::MinecraftEntitySpawner;
use sc_packloader::version_control::runtime::MinecraftRuntimeManager;

mod effect;
pub mod manager;
pub mod motion;
pub mod name_tag;
pub mod player;
pub mod viewer;

pub use name_tag::EntityNameTag;

/// 进程内实体唯一 id。
///
/// Process-unique entity id.
#[derive(Component, Clone, Copy, Debug)]
pub struct MinecraftEntityId(pub u64);

pub struct SCEntityPlugin;

impl Plugin for SCEntityPlugin {
    fn build(&self, app: &App) {
        app.insert_resource(MinecraftEntitiesManager::new());
    }
}

pub trait SpawnEntity {
    /// 生成实体并装配其版本包定义；**失败即闭合**。
    ///
    /// Spawns an entity and attaches its version-pack definition; **fail-closed**.
    ///
    /// 先解析标识符再创建实体：未注册（或运行时管理器缺失）时返回 `None`，且
    /// **不会**留下半个实体、不分配 id。诊断由调用方负责（生成服务会把它转成
    /// 明确的失败原因），因此这里不打印。
    ///
    /// The identifier is resolved before any entity exists: an unregistered one
    /// (or a missing runtime manager) yields `None` with **no** half-created
    /// entity and no id allocation. Diagnostics belong to the caller (the spawn
    /// service turns it into an explicit failure reason), so nothing is printed.
    fn try_spawn_entity<B: Bundle>(&self, identifier: &str, bundle: B) -> Option<EntityId>;

    /// 生成实体并装配其版本包定义（宽松版本：未知标识符只记诊断，仍返回句柄）。
    ///
    /// Spawns an entity and attaches its version-pack definition (permissive:
    /// an unknown identifier is only diagnosed and the handle is still returned).
    ///
    /// 供既有调用方（玩家登录）使用；新代码应优先 [`Self::try_spawn_entity`]。
    /// Kept for existing callers (player login); new code prefers
    /// [`Self::try_spawn_entity`].
    fn spawn_entity<B: Bundle>(&self, identifier: &str, bundle: B) -> EntityId;

    /// 把版本包实体定义装配到**已存在**的实体上（玩家登录等）。
    ///
    /// Attaches a version-pack entity definition to an **existing** entity
    /// (player login and similar).
    fn insert_entity(&self, entity_id: &EntityId, identifier: &str);

    /// 同 [`Self::insert_entity`]，额外附加一束组件。
    ///
    /// Same as [`Self::insert_entity`], plus one component bundle.
    fn insert_entity_with<B: Bundle>(&self, entity_id: &EntityId, identifier: &str, bundle: B);
}

impl SpawnEntity for World {
    fn try_spawn_entity<B: Bundle>(&self, identifier: &str, bundle: B) -> Option<EntityId> {
        let spawner = entity_spawner(self, identifier)?;
        let entity_id = self.spawn(bundle);
        spawner.insert(self, &entity_id);
        register_entity(self, &entity_id);
        Some(entity_id)
    }

    fn spawn_entity<B: Bundle>(&self, identifier: &str, bundle: B) -> EntityId {
        let entity_id = self.spawn(bundle);
        let Some(spawner) = entity_spawner(self, identifier) else {
            eprintln!("entity spawn skipped: unknown entity identifier `{identifier}`");
            return entity_id;
        };
        spawner.insert(self, &entity_id);
        register_entity(self, &entity_id);
        entity_id
    }

    fn insert_entity(&self, entity_id: &EntityId, identifier: &str) {
        let Some(spawner) = entity_spawner(self, identifier) else {
            eprintln!("entity insert skipped: unknown entity identifier `{identifier}`");
            return;
        };
        spawner.insert(self, entity_id);
        register_entity(self, entity_id);
    }

    fn insert_entity_with<B: Bundle>(&self, entity_id: &EntityId, identifier: &str, bundle: B) {
        let Some(spawner) = entity_spawner(self, identifier) else {
            eprintln!("entity insert skipped: unknown entity identifier `{identifier}`");
            return;
        };
        spawner.insert(self, entity_id);
        self.add_component(entity_id, bundle);
        register_entity(self, entity_id);
    }
}

/// 解析实体的版本包定义；运行时管理器缺失或标识符未注册时返回 `None`。
///
/// Resolves the version-pack definition of an identifier; `None` when the runtime
/// manager is missing or the identifier is unregistered.
///
/// - `world`: ECS 世界
/// - `identifier`: 实体标识符（须带命名空间，如 `minecraft:zombie`）
fn entity_spawner(world: &World, identifier: &str) -> Option<MinecraftEntitySpawner> {
    let Some(runtime_manager) = world.get_resource::<MinecraftRuntimeManager>() else {
        eprintln!("entity spawn skipped: MinecraftRuntimeManager is not registered");
        return None;
    };
    runtime_manager
        .get_entity_spawner_by_ident(identifier)
        .cloned()
}

/// 把实体登记进 [`MinecraftEntitiesManager`] 并分配 `MinecraftEntityId`。
///
/// Registers the entity in [`MinecraftEntitiesManager`] and allocates its
/// `MinecraftEntityId`.
///
/// - `world`: ECS 世界
/// - `entity_id`: 目标实体
fn register_entity(world: &World, entity_id: &EntityId) {
    let Some(mut entity_manager) = world.get_resource_mut::<MinecraftEntitiesManager>() else {
        eprintln!("entity spawn skipped: MinecraftEntitiesManager is not registered");
        return;
    };
    entity_manager.push_entity(world, entity_id);
}
