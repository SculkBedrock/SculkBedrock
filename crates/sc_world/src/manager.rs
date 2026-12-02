//! `MinecraftWorldId` 与 `MinecraftWorldManager`：世界注册表。
//!
//! 每个世界由 UUID 标识；支持按类型/名称查找、生成器接入与移除。
//! `MinecraftWorldId` 同时是玩家实体上的组件（标记其所在世界）。
//!
//! `MinecraftWorldId` and `MinecraftWorldManager`: the world registry.
//!
//! Each world is identified by UUID; supports lookup by type/name, generator
//! wiring, and removal. `MinecraftWorldId` is also a component on player
//! entities (marks which world they are in).

use crate::dimension::{
    DimensionDiskDescriptor, DimensionRegistrySnapshot, DimensionStorageMode, DimensionType,
    DimensionTypeId, ProfileDomainId, WorldGroupId,
};
use crate::storage::{EmptyWorldStorage, WorldChunkProvider, WorldGenerator};
use crate::world::MinecraftWorld;
use crate::world_loader::worlds::dir::DirectoryWorld;
use sc_ecs::component::Component;
use sc_ecs::resource::Resource;
use sc_utils::world::data::MinecraftWorldData;
use sc_utils::world::r#type::WorldType;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// 世界 id：UUID 包装，同时用作玩家实体上的所在世界组件。
///
/// World id: a UUID wrapper, also used as the component marking which world
/// a player entity is in.
#[derive(Component, Ord, PartialOrd, Eq, PartialEq, Hash, Debug, Clone)]
pub struct MinecraftWorldId {
    /// UUID 本体。
    ///
    /// The underlying UUID.
    pub world_id: Uuid,
}

impl MinecraftWorldId {
    /// 生成随机世界 id。
    ///
    /// Generates a random world id.
    pub fn random() -> Self {
        Self {
            world_id: Uuid::new_v4(),
        }
    }
}

/// 逻辑世界组策略（跨世界组背包 Profile 隔离域、启用维度白名单、出生维度、传送比例覆写）。
///
/// Per-`WorldGroup` policy controlling player inventory/state profile isolation
/// ([`ProfileDomainId`]), allowed dimensions, and portal scaling overrides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldGroupPolicy {
    pub profile_domain: ProfileDomainId,
    pub enabled_dimensions: Option<Vec<String>>,
    pub nether_scale_override: Option<f64>,
    pub default_spawn_dimension: String,
}

impl Default for WorldGroupPolicy {
    fn default() -> Self {
        Self {
            profile_domain: ProfileDomainId::default_domain(),
            enabled_dimensions: None,
            nether_scale_override: None,
            default_spawn_dimension: "minecraft:overworld".to_string(),
        }
    }
}

impl WorldGroupPolicy {
    pub fn allows_dimension(&self, identifier: &str) -> bool {
        match self.enabled_dimensions.as_ref() {
            None => true,
            Some(list) => list.iter().any(|entry| entry == identifier),
        }
    }

    /// 从 `<world_dir>/world_group.json` 读取策略；文件不存在返回默认值，文件损坏则返回错误（Fail-Closed）。
    pub fn load_from_group_dir(
        group_dir: &Path,
        default_profile_domain: ProfileDomainId,
    ) -> Result<Self, String> {
        let path = group_dir.join("world_group.json");
        if !path.exists() {
            return Ok(Self {
                profile_domain: default_profile_domain,
                ..Self::default()
            });
        }
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let policy: Self = serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid {}: {e}", path.display()))?;
        if policy.profile_domain.as_str().trim().is_empty() {
            return Err(format!("{}: profile_domain must not be empty", path.display()));
        }
        Ok(policy)
    }
}

/// 逻辑世界组：将主世界及其关联维度（下界/末地/自定义维度）与共享策略聚合为单一拓扑单元。
///
/// Logical world group owning related `DimensionSpace` instances and their shared
/// [`WorldGroupPolicy`].
#[derive(Clone, Debug)]
pub struct WorldGroup {
    pub id: WorldGroupId,
    pub name: String,
    pub root_path: PathBuf,
    pub is_primary: bool,
    pub policy: WorldGroupPolicy,
    pub spaces: HashMap<DimensionTypeId, MinecraftWorldId>,
    pub spaces_by_identifier: HashMap<String, MinecraftWorldId>,
}

impl WorldGroup {
    pub fn space_id_of(&self, identifier: &str) -> Option<&MinecraftWorldId> {
        self.spaces_by_identifier.get(identifier)
    }

    pub fn space_id_of_type(&self, type_id: DimensionTypeId) -> Option<&MinecraftWorldId> {
        self.spaces.get(&type_id)
    }

    pub fn overworld_id(&self) -> Option<&MinecraftWorldId> {
        self.spaces_by_identifier
            .get("minecraft:overworld")
            .or_else(|| self.spaces.get(&DimensionTypeId::OVERWORLD))
    }
}

/// [`MinecraftWorldManager`] 的架构别名（多世界组 + 维度空间注册表）。
pub type WorldRegistry = MinecraftWorldManager;

/// 世界管理器 / WorldRegistry：管理多世界组（[`WorldGroup`]）与全部已挂载维度空间。
///
/// World registry (ECS resource): tracks [`WorldGroup`]s and mounted `MinecraftWorld` spaces.
#[derive(Resource, Clone)]
pub struct MinecraftWorldManager {
    /// 世界 id → 世界。
    ///
    /// World id to world.
    worlds: HashMap<MinecraftWorldId, MinecraftWorld>,
    /// 世界 id → 世界类型。
    ///
    /// World id to world type.
    worlds_type: HashMap<MinecraftWorldId, WorldType>,
    /// 世界 id → 世界名。
    ///
    /// World id to world name.
    worlds_name: HashMap<MinecraftWorldId, String>,
    /// 逻辑世界组注册表（WorldGroupId → WorldGroup）。
    groups: HashMap<WorldGroupId, WorldGroup>,
    /// 确定性组顺序（保证 `GameWorldId` 分配与启动期绑定可复现）。
    group_order: Vec<WorldGroupId>,
    /// 主世界组（默认玩家出生组）。
    primary_group: Option<WorldGroupId>,
}

impl Default for MinecraftWorldManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MinecraftWorldManager {
    /// 构造空管理器。
    ///
    /// Builds an empty manager.
    pub fn new() -> Self {
        Self {
            worlds: HashMap::new(),
            worlds_type: HashMap::new(),
            worlds_name: HashMap::new(),
            groups: HashMap::new(),
            group_order: Vec::new(),
            primary_group: None,
        }
    }

    /// 确保一个逻辑世界组存在（幂等创建或更新元数据）。
    pub fn ensure_group(
        &mut self,
        id: WorldGroupId,
        name: impl Into<String>,
        root_path: PathBuf,
        policy: WorldGroupPolicy,
        is_primary: bool,
    ) -> &WorldGroup {
        let name = name.into();
        if !self.groups.contains_key(&id) {
            self.group_order.push(id);
            self.groups.insert(
                id,
                WorldGroup {
                    id,
                    name,
                    root_path,
                    is_primary,
                    policy,
                    spaces: HashMap::new(),
                    spaces_by_identifier: HashMap::new(),
                },
            );
        } else if let Some(group) = self.groups.get_mut(&id) {
            group.is_primary |= is_primary;
        }
        if is_primary || self.primary_group.is_none() {
            self.primary_group = Some(id);
        }
        self.groups.get(&id).expect("group just inserted")
    }

    /// 注册一个世界到指定逻辑世界组中，返回分配的空间 ID。
    pub fn push_world_in_group(
        &mut self,
        group_id: WorldGroupId,
        world_type: WorldType,
        mut world: MinecraftWorld,
    ) -> MinecraftWorldId {
        let mut world_id = MinecraftWorldId::random();
        while self.worlds.contains_key(&world_id) {
            world_id = MinecraftWorldId::random();
        }
        world.world_id = world_id.clone();
        world.group_id = group_id;
        let dim_type_id = world.dimension_type.type_id;
        let dim_ident = world.dimension_type.identifier.clone();
        let world_name = world.world_name.clone();
        let root_path = world.world_path.clone();

        if !self.groups.contains_key(&group_id) {
            self.ensure_group(
                group_id,
                world_name.clone(),
                root_path,
                WorldGroupPolicy::default(),
                self.groups.is_empty(),
            );
        }
        if let Some(group) = self.groups.get_mut(&group_id) {
            group.spaces.insert(dim_type_id, world_id.clone());
            group
                .spaces_by_identifier
                .insert(dim_ident, world_id.clone());
        }

        self.worlds.insert(world_id.clone(), world);
        self.worlds_type.insert(world_id.clone(), world_type);
        self.worlds_name.insert(world_id.clone(), world_name);
        world_id
    }

    /// 注册一个世界并返回分配的世界 id（自动归属至 `world.group_id` 对应世界组）。
    ///
    /// Registers a world and returns its assigned world id (retries on UUID
    /// collision).
    ///
    /// - `world_type`: 世界类型（主世界/下界/末地/自定义）
    /// - `world`: 待注册的世界（其 `world_id` 会被改写为分配值）
    pub fn push_world(
        &mut self,
        world_type: WorldType,
        world: MinecraftWorld,
    ) -> MinecraftWorldId {
        let group_id = world.group_id;
        self.push_world_in_group(group_id, world_type, world)
    }

    /// 重新绑定已挂载空间的维度类型与所属组（通常在启动期维度注册表编译后执行）。
    pub fn rebind_world_dimension(
        &mut self,
        world_id: &MinecraftWorldId,
        group_id: WorldGroupId,
        dim_type: DimensionType,
    ) -> bool {
        let Some(world) = self.worlds.get_mut(world_id) else {
            return false;
        };
        let old_group = world.group_id;
        let old_type_id = world.dimension_type.type_id;
        let old_ident = world.dimension_type.identifier.clone();
        if let Some(g) = self.groups.get_mut(&old_group) {
            if g.spaces.get(&old_type_id) == Some(world_id) {
                g.spaces.remove(&old_type_id);
            }
            if g.spaces_by_identifier.get(&old_ident) == Some(world_id) {
                g.spaces_by_identifier.remove(&old_ident);
            }
        }
        world.group_id = group_id;
        world.dimension_type = dim_type.clone();
        if let Some(g) = self.groups.get_mut(&group_id) {
            g.spaces.insert(dim_type.type_id, world_id.clone());
            g.spaces_by_identifier
                .insert(dim_type.identifier, world_id.clone());
        }
        true
    }

    /// 为全部逻辑世界组挂载缺失的同组维度（`SingleDb` 共享存储句柄；`SplitDb` 独立 DB + 校验 `dimension.json`）。
    ///
    /// Mounts missing dimensions defined in [`DimensionRegistrySnapshot`] for every
    /// registered [`WorldGroup`].
    pub fn mount_sibling_dimensions(
        &mut self,
        registry: &DimensionRegistrySnapshot,
    ) -> Result<usize, String> {
        let mut mounted = 0usize;
        let group_ids = self.group_order.clone();
        for group_id in group_ids {
            let Some(group_snapshot) = self.groups.get(&group_id).cloned() else {
                continue;
            };
            if !group_snapshot.policy.allows_dimension("minecraft:overworld") {
                return Err(format!(
                    "world group '{}' policy excludes required 'minecraft:overworld'",
                    group_snapshot.name
                ));
            }

            // Rebind already-mounted legacy spaces by wire dimension first so
            // standalone legacy Nether/End directories keep their existing DBs.
            let existing_ids: Vec<MinecraftWorldId> =
                group_snapshot.spaces.values().cloned().collect();
            for space_id in existing_ids {
                if let Some(space) = self.worlds.get(&space_id).cloned() {
                    let wire = space
                        .world_data
                        .world_type
                        .as_ref()
                        .map(|t| t.get_dimension())
                        .or_else(|| self.worlds_type.get(&space_id).map(|t| t.get_dimension()))
                        .unwrap_or(0);
                    if let Some(reg_dim) = registry.by_wire_dimension_legacy(wire) {
                        self.rebind_world_dimension(&space_id, group_id, reg_dim.clone());
                    }
                }
            }

            let Some(base_space_id) = self
                .groups
                .get(&group_id)
                .and_then(|g| g.overworld_id().cloned())
            else {
                continue;
            };
            let Some(base_overworld) = self.worlds.get(&base_space_id).cloned() else {
                continue;
            };

            for dim in registry.iter() {
                if !group_snapshot.policy.allows_dimension(&dim.identifier) {
                    continue;
                }
                let already_present = self
                    .groups
                    .get(&group_id)
                    .is_some_and(|g| g.spaces_by_identifier.contains_key(&dim.identifier));
                if already_present {
                    continue;
                }

                let world_name = format!("{}:{}", group_snapshot.name, dim.identifier);
                let (provider, space_path): (WorldChunkProvider, PathBuf) = match dim.storage.mode {
                    DimensionStorageMode::SingleDb => (
                        WorldChunkProvider::new(base_overworld.chunk_provider.storage_arc()),
                        base_overworld.world_path.clone(),
                    ),
                    DimensionStorageMode::SplitDb => {
                        if base_overworld.world_path.as_os_str().is_empty()
                            || !base_overworld.world_path.exists()
                        {
                            (
                                WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
                                PathBuf::new(),
                            )
                        } else {
                            let dim_root = base_overworld
                                .world_path
                                .join(dim.split_db_relative_dir());
                            std::fs::create_dir_all(&dim_root).map_err(|e| {
                                format!(
                                    "failed to create SplitDb dir {}: {e}",
                                    dim_root.display()
                                )
                            })?;
                            verify_or_write_split_descriptor(
                                &dim_root,
                                dim,
                                base_overworld.world_data.world_seed,
                            )?;
                            let db_dir = dim_root.join("db");
                            let storage = DirectoryWorld::open_storage(
                                db_dir,
                                &world_name,
                                Some(dim.bounds()),
                            )
                            .map_err(|e| format!("failed to open SplitDb {world_name}: {e}"))?;
                            (WorldChunkProvider::new(storage), dim_root)
                        }
                    }
                };

                let world_data = sibling_world_data(
                    &base_overworld.world_data,
                    dim,
                    group_snapshot.policy.nether_scale_override,
                );
                let world_type = legacy_world_type_for(dim.wire_dimension_id);
                let sibling = MinecraftWorld::new(
                    MinecraftWorldId::random(),
                    world_name,
                    space_path,
                    world_data,
                    provider,
                )
                .with_dimension_binding(group_id, dim.clone());
                self.push_world_in_group(group_id, world_type, sibling);
                mounted += 1;
            }
        }
        Ok(mounted)
    }

    pub fn groups(&self) -> impl Iterator<Item = &WorldGroup> {
        self.group_order
            .iter()
            .filter_map(|id| self.groups.get(id))
    }

    pub fn get_group(&self, id: &WorldGroupId) -> Option<&WorldGroup> {
        self.groups.get(id)
    }

    pub fn get_group_by_name(&self, name: &str) -> Option<&WorldGroup> {
        self.groups()
            .find(|group| group.name.eq_ignore_ascii_case(name))
    }

    pub fn primary_group(&self) -> Option<&WorldGroup> {
        self.primary_group
            .as_ref()
            .and_then(|id| self.groups.get(id))
            .or_else(|| self.groups().next())
    }

    pub fn primary_overworld(&self) -> Option<&MinecraftWorld> {
        self.primary_group()
            .and_then(|g| g.overworld_id())
            .and_then(|id| self.worlds.get(id))
    }

    pub fn group_of_world(&self, world_id: &MinecraftWorldId) -> Option<&WorldGroup> {
        let world = self.worlds.get(world_id)?;
        self.groups.get(&world.group_id)
    }

    pub fn profile_domain_of(&self, world_id: &MinecraftWorldId) -> ProfileDomainId {
        self.group_of_world(world_id)
            .map(|g| g.policy.profile_domain.clone())
            .unwrap_or_default()
    }

    pub fn resolve_sibling(
        &self,
        from_world_id: &MinecraftWorldId,
        target_identifier: &str,
    ) -> Option<&MinecraftWorld> {
        let world = self.worlds.get(from_world_id)?;
        self.resolve_in_group(&world.group_id, target_identifier)
    }

    pub fn resolve_in_group(
        &self,
        group_id: &WorldGroupId,
        target_identifier: &str,
    ) -> Option<&MinecraftWorld> {
        let group = self.groups.get(group_id)?;
        let space_id = group.space_id_of(target_identifier)?;
        self.worlds.get(space_id)
    }

    /// 按 id 取世界；不存在返回 `None`。
    ///
    /// Looks up a world by id; returns `None` when absent.
    pub fn get_world(&self, world_id: &MinecraftWorldId) -> Option<&MinecraftWorld> {
        self.worlds.get(world_id)
    }

    /// 全部已加载世界的迭代器（关闭时需要逐个落盘脏区块）。
    ///
    /// All loaded worlds (used when shutdown needs to flush dirty chunks of every world).
    pub fn worlds(&self) -> impl Iterator<Item = &MinecraftWorld> {
        self.worlds.values()
    }

    /// 按类型取全部匹配世界。
    ///
    /// Returns all worlds matching the given type.
    ///
    /// - `world_type`: 目标世界类型
    pub fn get_worlds_by_type(&self, world_type: &WorldType) -> Vec<&MinecraftWorld> {
        let mut worlds = Vec::new();
        for (world_id, ty) in self.worlds_type.iter() {
            if ty == world_type {
                if let Some(world) = self.worlds.get(world_id) {
                    worlds.push(world);
                }
            }
        }
        worlds
    }

    /// 按名称取全部匹配世界。
    ///
    /// Returns all worlds matching the given name.
    ///
    /// - `name`: 世界名
    pub fn get_worlds_by_name(&self, name: &String) -> Vec<&MinecraftWorld> {
        let mut worlds = Vec::new();
        for (world_id, nm) in self.worlds_name.iter() {
            if nm == name {
                if let Some(world) = self.worlds.get(world_id) {
                    worlds.push(world);
                }
            }
        }
        worlds
    }

    /// 按 id 取世界类型；不存在返回 `None`。
    ///
    /// Looks up a world type by id; returns `None` when absent.
    pub fn get_world_type(&self, world_id: &MinecraftWorldId) -> Option<&WorldType> {
        self.worlds_type.get(world_id)
    }

    /// 按 id 取可变世界引用；不存在返回 `None`。
    ///
    /// Looks up a mutable world reference by id; returns `None` when absent.
    pub fn get_world_mut(&mut self, world_id: &MinecraftWorldId) -> Option<&mut MinecraftWorld> {
        self.worlds.get_mut(world_id)
    }

    /// 安装插件持有的生成器，不向网络 crate 暴露存储内部。
    ///
    /// Installs a plugin-owned generator without exposing storage internals to
    /// the network crate.
    ///
    /// 世界不存在时返回 `false`。
    ///
    /// Returns `false` when the world does not exist.
    pub fn set_world_generator(
        &mut self,
        world_id: &MinecraftWorldId,
        generator: Arc<dyn WorldGenerator>,
    ) -> bool {
        let Some(world) = self.worlds.get_mut(world_id) else {
            return false;
        };
        world.chunk_provider = world.chunk_provider.clone().with_generator(generator);
        true
    }

    /// 安装带描述符校验的世界生成器。
    ///
    /// Installs a world generator with descriptor verification.
    ///
    /// - `world_id`: 目标世界 id
    /// - `generator`: 生成器 trait 对象
    /// - `descriptor`: 生成器描述符（维度/高度等须匹配）
    /// - `dimension`: 目标维度 id
    ///
    /// 世界不存在返回 `Ok(false)`；描述符校验失败返回存储错误。
    ///
    /// Returns `Ok(false)` when the world does not exist; a storage error when
    /// descriptor verification fails.
    pub fn set_world_generator_with_descriptor(
        &mut self,
        world_id: &MinecraftWorldId,
        generator: Arc<dyn WorldGenerator>,
        descriptor: crate::generation::descriptor::GeneratorDescriptor,
        dimension: i32,
    ) -> Result<bool, crate::storage::WorldStorageError> {
        let Some(world) = self.worlds.get_mut(world_id) else {
            return Ok(false);
        };
        world.chunk_provider = world
            .chunk_provider
            .clone()
            .with_generator_and_descriptor(generator, descriptor, dimension)?;
        Ok(true)
    }

    /// 移除一个世界，返回被移除的世界；不存在返回 `None`。
    ///
    /// Removes a world and returns it; returns `None` when absent.
    pub fn remove_world(&mut self, world_id: &MinecraftWorldId) -> Option<MinecraftWorld> {
        self.worlds_type.remove(world_id)?;
        self.worlds_name.remove(world_id);
        let removed = self.worlds.remove(world_id)?;
        if let Some(group) = self.groups.get_mut(&removed.group_id) {
            if group.spaces.get(&removed.dimension_type.type_id) == Some(world_id) {
                group.spaces.remove(&removed.dimension_type.type_id);
            }
            if group
                .spaces_by_identifier
                .get(&removed.dimension_type.identifier)
                == Some(world_id)
            {
                group
                    .spaces_by_identifier
                    .remove(&removed.dimension_type.identifier);
            }
        }
        Some(removed)
    }
}

fn legacy_world_type_for(wire_dim: i32) -> WorldType {
    match wire_dim {
        1 => WorldType::TheNether,
        2 => WorldType::TheEnd,
        _ => WorldType::Overworld,
    }
}

fn sibling_world_data(
    base: &MinecraftWorldData,
    dim: &DimensionType,
    scale_override: Option<f64>,
) -> MinecraftWorldData {
    let mut data = base.clone();
    data.world_type = Some(legacy_world_type_for(dim.wire_dimension_id));
    data.nether_scale = scale_override
        .unwrap_or(dim.coordinate_scale)
        .round()
        .clamp(1.0, 1024.0) as i32;
    let out_of_bounds =
        data.spawn_y == 32_767 || data.spawn_y < dim.min_y || data.spawn_y > dim.max_y;
    if out_of_bounds {
        if dim.identifier == "minecraft:the_end" {
            data.spawn_x = 100;
            data.spawn_y = 50;
            data.spawn_z = 0;
        } else {
            data.spawn_x = 0;
            data.spawn_y = (dim.min_y + 64).clamp(dim.min_y + 2, dim.max_y - 2);
            data.spawn_z = 0;
        }
    }
    data
}

fn verify_or_write_split_descriptor(
    dim_root: &Path,
    dim: &DimensionType,
    seed: i64,
) -> Result<(), String> {
    let path = dim_root.join("dimension.json");
    if path.exists() {
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let existing: DimensionDiskDescriptor = serde_json::from_slice(&bytes)
            .map_err(|e| format!("corrupt {}: {e}", path.display()))?;
        if existing.identifier != dim.identifier
            || existing.min_y != dim.min_y
            || existing.max_y != dim.max_y
        {
            return Err(format!(
                "{}: descriptor mismatch (disk: {} [{}, {}], registry: {} [{}, {}])",
                path.display(),
                existing.identifier,
                existing.min_y,
                existing.max_y,
                dim.identifier,
                dim.min_y,
                dim.max_y
            ));
        }
        return Ok(());
    }
    let desc = DimensionDiskDescriptor {
        schema_version: 1,
        identifier: dim.identifier.clone(),
        min_y: dim.min_y,
        max_y: dim.max_y,
        seed,
        noise_settings: dim.worldgen.noise_settings.clone(),
    };
    let encoded = serde_json::to_vec_pretty(&desc)
        .map_err(|e| format!("failed to serialize {}: {e}", path.display()))?;
    std::fs::write(&path, encoded)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{BlockRuntimeId, Chunk, ChunkPosition};
    use crate::dimension::{DimensionCapabilities, DimensionWorldgenKind, DimensionWorldgenSpec, PortalLinkSpec};
    use crate::leveldb::LevelDbWorldStorage;
    use crate::storage::{ChunkKey, WorldStorage};

    #[test]
    fn single_db_mounts_all_vanilla_siblings_without_key_collision() {
        let tmp = std::env::temp_dir().join(format!("sc-world-singledb-{}", Uuid::new_v4()));
        let db_path = tmp.join("db");
        std::fs::create_dir_all(&db_path).unwrap();
        let storage: Arc<dyn WorldStorage> = Arc::new(
            LevelDbWorldStorage::open_or_create(db_path).expect("open LevelDB"),
        );

        let group_id = WorldGroupId::from_group_name("OverWorld");
        let ow_world = MinecraftWorld::new(
            MinecraftWorldId::random(),
            "OverWorld".to_string(),
            tmp.clone(),
            MinecraftWorldData {
                world_type: Some(WorldType::Overworld),
                world_seed: 42,
                ..Default::default()
            },
            WorldChunkProvider::new(storage),
        );

        let mut registry = MinecraftWorldManager::new();
        registry.ensure_group(
            group_id,
            "OverWorld",
            tmp.clone(),
            WorldGroupPolicy::default(),
            true,
        );
        let ow_id = registry.push_world_in_group(group_id, WorldType::Overworld, ow_world);

        let mounted = registry
            .mount_sibling_dimensions(&DimensionRegistrySnapshot::vanilla_builtin())
            .expect("mount siblings");
        assert_eq!(mounted, 2, "must mount the_nether and the_end siblings");

        let nether_id = registry
            .resolve_sibling(&ow_id, "minecraft:the_nether")
            .unwrap()
            .world_id
            .clone();
        let end_id = registry
            .resolve_sibling(&ow_id, "minecraft:the_end")
            .unwrap()
            .world_id
            .clone();

        // Write distinct blocks at identical (0, 64, 0) coordinates in Overworld and Nether.
        let pos = ChunkPosition::new(0, 0);
        let ow = registry.get_world(&ow_id).unwrap();
        let nether = registry.get_world(&nether_id).unwrap();
        let end = registry.get_world(&end_id).unwrap();
        assert_eq!(ow.storage_dimension_id(), 0);
        assert_eq!(nether.storage_dimension_id(), 1);
        assert_eq!(end.storage_dimension_id(), 2);

        let stone = crate::leveldb::block_hash::block_state_hash("minecraft:stone", None);
        let netherrack = crate::leveldb::block_hash::block_state_hash("minecraft:netherrack", None);
        crate::block_dictionary::BlockStateDictionary::global().record_with(stone, || {
            crate::block_dictionary::BlockStateEntry {
                name: "minecraft:stone".into(),
                states: None,
            }
        });
        crate::block_dictionary::BlockStateDictionary::global().record_with(netherrack, || {
            crate::block_dictionary::BlockStateEntry {
                name: "minecraft:netherrack".into(),
                states: None,
            }
        });

        let mut c0 = Chunk::empty(pos, 0, -64, 319);
        assert!(c0.set_block_at(0, 0, 64, 0, BlockRuntimeId(stone)).is_some());
        ow.chunk_provider
            .storage_arc()
            .save_chunk(ChunkKey::new(0, pos), &c0)
            .unwrap();

        let mut c1 = Chunk::empty(pos, 1, 0, 127);
        assert!(c1.set_block_at(0, 0, 64, 0, BlockRuntimeId(netherrack)).is_some());
        nether
            .chunk_provider
            .storage_arc()
            .save_chunk(ChunkKey::new(1, pos), &c1)
            .unwrap();

        assert_eq!(
            ow.load_chunk(pos).unwrap().unwrap().read().block_at(0, 64, 0),
            Some(BlockRuntimeId(stone))
        );
        assert_eq!(
            nether.load_chunk(pos).unwrap().unwrap().read().block_at(0, 64, 0),
            Some(BlockRuntimeId(netherrack))
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn split_db_creates_isolated_storage_and_rejects_mismatched_bounds_on_reopen() {
        let tmp = std::env::temp_dir().join(format!("sc-world-splitdb-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let custom_json = br#"{
          "format_version": "1.26.40",
          "sc:dimension": {
            "description": { "identifier": "custom:void_isle", "wire_dimension_id": 2, "visual_kind": "the_end" },
            "bounds": { "min_y": 0, "max_y": 255, "logical_height": 256 },
            "storage": { "mode": "split_db" },
            "worldgen": { "generator_kind": "noise" }
          }
        }"#;
        let ow_json = br#"{
          "format_version": "1.26.40",
          "sc:dimension": {
            "description": { "identifier": "minecraft:overworld", "wire_dimension_id": 0 },
            "bounds": { "min_y": -64, "max_y": 319 },
            "storage": { "mode": "single_db", "leveldb_dimension_id": 0 }
          }
        }"#;
        let snap1 = DimensionRegistrySnapshot::compile(
            &[
                crate::dimension::DimensionCompileInput {
                    relative_key: "overworld".into(),
                    source_path: "overworld.json".into(),
                    pack_name: "p".into(),
                    layer_order: 0,
                    raw_bytes: ow_json.to_vec(),
                },
                crate::dimension::DimensionCompileInput {
                    relative_key: "void_isle".into(),
                    source_path: "void_isle.json".into(),
                    pack_name: "p".into(),
                    layer_order: 0,
                    raw_bytes: custom_json.to_vec(),
                },
            ],
            &[],
        )
        .unwrap();

        let group_id = WorldGroupId::from_group_name("TestGroup");
        {
            let mut reg = MinecraftWorldManager::new();
            reg.ensure_group(group_id, "TestGroup", tmp.clone(), WorldGroupPolicy::default(), true);
            reg.push_world_in_group(
                group_id,
                WorldType::Overworld,
                MinecraftWorld::new(
                    MinecraftWorldId::random(),
                    "TestGroup".into(),
                    tmp.clone(),
                    MinecraftWorldData {
                        world_type: Some(WorldType::Overworld),
                        ..Default::default()
                    },
                    WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
                ),
            );
            reg.mount_sibling_dimensions(&snap1).unwrap();
            let isle = reg
                .resolve_in_group(&group_id, "custom:void_isle")
                .unwrap();
            assert_eq!(isle.storage_dimension_id(), 0);
            assert_eq!(isle.wire_dimension_id(), 2);
            assert!(tmp.join("dimensions/custom/void_isle/dimension.json").is_file());
        }

        // Reopen with mismatched bounds for custom:void_isle must fail closed!
        let changed_bounds = br#"{
          "format_version": "1.26.40",
          "sc:dimension": {
            "description": { "identifier": "custom:void_isle", "wire_dimension_id": 2, "visual_kind": "the_end" },
            "bounds": { "min_y": -64, "max_y": 319, "logical_height": 384 },
            "storage": { "mode": "split_db" },
            "worldgen": { "generator_kind": "noise" }
          }
        }"#;
        let snap2 = DimensionRegistrySnapshot::compile(
            &[
                crate::dimension::DimensionCompileInput {
                    relative_key: "overworld".into(),
                    source_path: "overworld.json".into(),
                    pack_name: "p".into(),
                    layer_order: 0,
                    raw_bytes: ow_json.to_vec(),
                },
                crate::dimension::DimensionCompileInput {
                    relative_key: "void_isle".into(),
                    source_path: "void_isle.json".into(),
                    pack_name: "p".into(),
                    layer_order: 0,
                    raw_bytes: changed_bounds.to_vec(),
                },
            ],
            &[],
        )
        .unwrap();
        let mut reg2 = MinecraftWorldManager::new();
        reg2.ensure_group(group_id, "TestGroup", tmp.clone(), WorldGroupPolicy::default(), true);
        reg2.push_world_in_group(
            group_id,
            WorldType::Overworld,
            MinecraftWorld::new(
                MinecraftWorldId::random(),
                "TestGroup".into(),
                tmp.clone(),
                MinecraftWorldData {
                    world_type: Some(WorldType::Overworld),
                    ..Default::default()
                },
                WorldChunkProvider::new(Arc::new(EmptyWorldStorage)),
            ),
        );
        let err = reg2.mount_sibling_dimensions(&snap2).unwrap_err();
        assert!(err.contains("descriptor mismatch"), "{err}");
        let _ = (DimensionCapabilities::default(), DimensionWorldgenKind::Noise, DimensionWorldgenSpec { generator_kind: DimensionWorldgenKind::Noise, noise_settings: None, fixed_biome: None }, PortalLinkSpec::default());
        std::fs::remove_dir_all(&tmp).ok();
    }
}
