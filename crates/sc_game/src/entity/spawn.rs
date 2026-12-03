//! 生物实体生成的唯一挂点。
//!
//! The single spawn entry point for living entities.
//!
//! `/summon` 与刷怪蛋都只调用 [`spawn_entity`]：校验、组件装配、id 分配与网络
//! 事实发布各只有一份实现。**失败即闭合**——任何校验失败都不会创建实体、不会
//! 分配 id、不会发布 intent，因此调用方可以安全地把它当成一次原子操作。
//!
//! `/summon` and spawn eggs both call [`spawn_entity`] only: validation, component
//! assembly, id allocation and the network fact each have exactly one
//! implementation. **Fail-closed**: a failed validation creates no entity,
//! allocates no id and publishes no intent, so callers may treat it as one atomic
//! operation.
//!
//! 玩家/网络边界：本模块只发协议无关 intent（[`SpawnLivingEntity`]），从不构造
//! 数据包字段；接收者筛选与线格式都在 `sc_network`。
//!
//! Player/network boundary: this module publishes protocol-independent intents
//! ([`SpawnLivingEntity`]) and never builds packet fields; receiver selection and
//! the wire format live in `sc_network`.

use sc_ecs::entity::EntityId;
use sc_ecs::world::World;
use sc_entity::motion::{Aabb, PhysicsBody, Position, Rotation, Transform, Velocity};
use sc_entity::{EntityNameTag, SpawnEntity as _};
use sc_packloader::entity::component::{CollisionBox, Health, Nameable, Physics, Scale};
use sc_packloader::entity::MinecraftEntity;
use sc_packloader::version_control::runtime::MinecraftRuntimeManager;
use sc_utils::game::client::MinecraftClient;
use sc_world::chunk::ChunkPosition;
use sc_world::manager::{MinecraftWorldId, MinecraftWorldManager};
use sc_world::storage::ChunkKey;

use crate::net::{IntentPublisher, IntentReliability, SpawnLivingEntity};

/// 同一世界内允许存在的非玩家实体上限（规则 11：每个容器都要有上限）。
///
/// Upper bound of non-player entities per world (rule 11: every container needs a
/// limit).
///
/// 计数是低频人工操作上的 O(n) 扫描（见 [`living_entity_count`]），不引入需要
/// 失效维护的计数器缓存——那会在“移除路径尚未落地”时漂移。
///
/// Counting is an O(n) scan on a rare, human-triggered path (see
/// [`living_entity_count`]) instead of a cached counter that would drift while the
/// removal path does not exist yet.
pub const MAX_SPAWNED_ENTITIES_PER_WORLD: usize = 1024;

/// 未声明 `minecraft:health` 时使用的显示血量。
///
/// Display health used when `minecraft:health` is not declared.
const DEFAULT_SPAWN_HEALTH: i32 = 20;

/// 未声明 `minecraft:scale` 时使用的模型缩放。
///
/// Model scale used when `minecraft:scale` is not declared.
const DEFAULT_SPAWN_SCALE: f32 = 1.0;

/// 未声明 `minecraft:collision_box` 时使用的宽度（玩家宽度）。
///
/// Width used when `minecraft:collision_box` is not declared (player width).
const DEFAULT_COLLISION_WIDTH: f32 = 0.6;

/// 未声明 `minecraft:collision_box` 时使用的高度（玩家高度）。
///
/// Height used when `minecraft:collision_box` is not declared (player height).
const DEFAULT_COLLISION_HEIGHT: f32 = 1.8;

/// 眼睛相对身高的比例（与 `AddEntity` 元数据/相机无关，仅供 `PhysicsBody.base_offset`）。
///
/// Eye height relative to body height (for `PhysicsBody.base_offset` only).
const EYE_HEIGHT_RATIO: f32 = 0.9;

/// 默认重力加速度（格/tick²，与 [`PhysicsBody::default`] 一致）。
///
/// Default gravity (blocks/tick², matching [`PhysicsBody::default`]).
const GRAVITY_PER_TICK: f32 = 0.08;

/// 生成来源：只影响门禁与调用方反馈，不进入网络载荷。
///
/// Spawn source: gates and caller feedback only; never part of the wire payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnSource {
    /// `/summon`：要求实体的 `is_summonable == true`。
    ///
    /// `/summon`: requires the entity's `is_summonable == true`.
    Summon,
    /// 刷怪蛋放置：不校验 `is_summonable` / `is_spawnable`。
    ///
    /// Spawn-egg placement: checks neither `is_summonable` nor `is_spawnable`.
    SpawnEgg,
}

/// 一次生成请求（值对象：不持锁、不借引用）。
///
/// One spawn request (value object: holds no lock and borrows nothing).
#[derive(Clone, Debug)]
pub struct SpawnRequest {
    /// 目标世界（决定竖直边界、区块加载检查与接收者）。
    ///
    /// Target world (vertical bounds, chunk-loaded check and receivers).
    pub world_id: MinecraftWorldId,
    /// 实体标识符；无命名空间时按 `minecraft:` 补全。
    ///
    /// Entity identifier; a missing namespace is completed as `minecraft:`.
    pub identifier: String,
    /// 脚部坐标（与 `MoveEntityAbsolute` 同一基准）。
    ///
    /// Feet coordinates (the same basis as `MoveEntityAbsolute`).
    pub position: Position,
    /// 朝向（度）。
    ///
    /// Facing (degrees).
    pub rotation: Rotation,
    /// 初速度（m/s，tick 语义）。
    ///
    /// Initial velocity (m/s, tick semantics).
    pub velocity: Velocity,
    /// 显示名；`None` 表示不显示。
    ///
    /// Display name; `None` means no tag.
    pub name_tag: Option<String>,
    /// 生成来源。
    ///
    /// Spawn source.
    pub source: SpawnSource,
}

/// 生成成功后的实体句柄。
///
/// Handle of a successfully spawned entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnedEntity {
    /// ECS 实体。
    ///
    /// ECS entity.
    pub entity: EntityId,
    /// 网络唯一 id（`MinecraftEntityId`）。
    ///
    /// Network-unique id (`MinecraftEntityId`).
    pub runtime_id: u64,
    /// 实际使用的规范标识符（含命名空间）。
    ///
    /// Canonical identifier actually used (namespace included).
    pub identifier: std::sync::Arc<str>,
}

/// 生成失败原因（全部显式；调用方必须转成反馈或日志）。
///
/// Spawn failure reasons (all explicit; callers must turn them into feedback or
/// logs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// 标识符未在版本包注册。
    ///
    /// The identifier is not registered in the version pack.
    UnknownEntity(String),
    /// 实体声明了 `is_summonable == false`（仅 [`SpawnSource::Summon`]）。
    ///
    /// The entity declares `is_summonable == false` ([`SpawnSource::Summon`] only).
    NotSummonable(String),
    /// 目标世界未挂载。
    ///
    /// The target world is not mounted.
    WorldNotLoaded,
    /// Y 超出世界竖直范围。
    ///
    /// Y outside the world's vertical bounds.
    OutOfWorld,
    /// 目标区块未加载。
    ///
    /// The target chunk is not loaded.
    ChunkNotLoaded,
    /// 该世界的实体数量已达上限。
    ///
    /// This world's entity budget is exhausted.
    EntityBudgetExhausted { current: usize, limit: usize },
    /// 出站事实预算已满（此时**不会**创建实体，调用方应提示稍后重试）。
    ///
    /// The outbound fact budget is full (nothing is created; the caller should ask
    /// the user to retry later).
    OutboxBusy,
    /// 实体注册表资源缺失（服务端装配错误）。
    ///
    /// The entity registry resource is missing (server wiring error).
    RegistryUnavailable,
}

/// 生成一个生物实体：校验 → 装配 → 分配 id → 发布网络事实。
///
/// Spawns a living entity: validate → assemble → allocate id → publish the fact.
///
/// 步骤（顺序固定，全部同步，不持锁跨 `await`）：
/// Steps (fixed order, all synchronous, no lock held across `await`):
/// 1. 标识符规范化并在实体注册表中解析；
///    normalize and resolve the identifier in the entity registry;
/// 2. `Summon` 门禁：`is_summonable`；
///    `Summon` gate: `is_summonable`;
/// 3. 世界已挂载、Y 在竖直范围内、目标区块已加载；
///    world mounted, Y within bounds, target chunk loaded;
/// 4. 同世界实体预算；
///    per-world entity budget;
/// 5. 出站事实预算（失败时不产生任何副作用）；
///    outbound fact budget (no side effect when it fails);
/// 6. 生成实体、按版本包组件派生 `PhysicsBody`、登记 id、发布 intent。
///    spawn the entity, derive `PhysicsBody` from pack components, register the
///    id and publish the intent.
///
/// - `world`: 根 World（生成发生在其所属世界，由 `MinecraftWorldId` 标记）
/// - `publisher`: intent 发布器（由调用方提供，便于与其它事实共享背压路径）
/// - `request`: 生成请求
pub fn spawn_entity(
    world: &World,
    publisher: &mut IntentPublisher<'_>,
    request: SpawnRequest,
) -> Result<SpawnedEntity, SpawnError> {
    let identifier = normalize_identifier(&request.identifier);
    let Some(runtime_manager) = world.get_resource::<MinecraftRuntimeManager>() else {
        log::error!("[entity-spawn] MinecraftRuntimeManager is not registered");
        return Err(SpawnError::RegistryUnavailable);
    };
    let Some(spawner) = runtime_manager.get_entity_spawner_by_ident(&identifier) else {
        return Err(SpawnError::UnknownEntity(identifier));
    };
    if request.source == SpawnSource::Summon
        && !spawner
            .description
            .as_ref()
            .is_some_and(|description| description.is_summonable)
    {
        return Err(SpawnError::NotSummonable(identifier));
    }

    let Some(world_manager) = world.get_resource::<MinecraftWorldManager>() else {
        log::error!("[entity-spawn] MinecraftWorldManager is not registered");
        return Err(SpawnError::WorldNotLoaded);
    };
    let Some(minecraft_world) = world_manager.get_world(&request.world_id) else {
        return Err(SpawnError::WorldNotLoaded);
    };
    let (min_y, max_y) = minecraft_world.vertical_bounds();
    let feet_y = request.position.y;
    if !(feet_y.is_finite() && feet_y >= min_y as f32 && feet_y <= max_y as f32) {
        return Err(SpawnError::OutOfWorld);
    }
    let dimension = minecraft_world.storage_dimension_id();
    let key = ChunkKey::new(
        dimension,
        ChunkPosition::from_world(
            request.position.x.floor() as i32,
            request.position.z.floor() as i32,
        ),
    );
    if minecraft_world.chunk_provider.cached_chunk(key).is_none() {
        return Err(SpawnError::ChunkNotLoaded);
    }

    let current = living_entity_count(world, &request.world_id);
    if current >= MAX_SPAWNED_ENTITIES_PER_WORLD {
        return Err(SpawnError::EntityBudgetExhausted {
            current,
            limit: MAX_SPAWNED_ENTITIES_PER_WORLD,
        });
    }

    // 可见性在变更之前算好：介绍事实是定向的，因此“要不要占出站预算”取决于有没有人看得见它。
    // Visibility is resolved before any mutation: the intro fact is addressed, so
    // whether it needs outbox budget depends on whether anyone can see the chunk.
    let chunk = crate::entity::visibility::chunk_of_world_position(
        dimension,
        request.position.x,
        request.position.z,
    );
    let players = crate::entity::visibility::player_views(world);
    let viewers =
        crate::entity::visibility::viewers_in_view(&request.world_id, chunk, &players);
    if !viewers.is_empty() && !publisher.admits(IntentReliability::ReliableFact) {
        return Err(SpawnError::OutboxBusy);
    }

    let transform = Transform::new(request.position, request.rotation);
    let Some(entity) = world.try_spawn_entity(&identifier, (transform, request.world_id.clone()))
    else {
        // `try_spawn_entity` resolves first, so nothing was created.
        return Err(SpawnError::UnknownEntity(identifier));
    };
    // Pack components are attached by the spawn call above: derive the physics body
    // and the authoritative health from them so behaviour stays data-driven.
    let physics = spawn_physics_body(world, &entity);
    world.add_component(&entity, physics);
    attach_living_attributes(world, &entity);
    let name_tag = request.name_tag.as_deref().map(str::trim).filter(|text| !text.is_empty());
    // 常驻显示与否由实体自己的 `minecraft:nameable.always_show` 决定，不是服务端写死。
    // Whether the tag stays visible comes from the entity's own
    // `minecraft:nameable.always_show`, not from a server-side constant.
    let always_visible = name_tag.is_some()
        && world
            .get_component::<Nameable>(&entity)
            .map(|nameable| nameable.always_show)
            .unwrap_or(false);
    if let Some(text) = name_tag {
        world.add_component(
            &entity,
            EntityNameTag {
                text: text.to_string(),
                always_visible,
            },
        );
    }
    let Some(runtime_id) = world
        .get_component::<sc_entity::MinecraftEntityId>(&entity)
        .map(|id| id.0)
    else {
        // Registration is the only id source; without it the entity cannot be
        // addressed on the wire. Roll the spawn back instead of leaving a ghost.
        log::error!("[entity-spawn] {identifier}: entity id allocation missing, spawn rolled back");
        world.despawn(&entity);
        return Err(SpawnError::RegistryUnavailable);
    };

    // Same tick, same answer: seed the sets so the network layer can filter every
    // later state fact by them, then publish the addressed intro.
    let mut index = world.get_resource_mut::<crate::entity::visibility::ChunkEntityIndex>();
    crate::entity::visibility::record_spawned_viewers(
        world,
        index.as_deref_mut(),
        &entity,
        chunk,
        &viewers,
    );
    if viewers.is_empty() {
        // 没人看得见：不发出站事实，实体照常存在，等 `viewer_sync` 在有人进视野时补介绍。
        // Nobody sees it: no fact goes out, the entity simply exists until someone
        // enters view and `viewer_sync` introduces it.
        log::debug!("[entity-spawn] {identifier} spawned out of every viewer's range");
        return Ok(SpawnedEntity {
            entity,
            runtime_id,
            identifier: identifier.as_str().into(),
        });
    }
    let Some(mut payload) = describe_living_entity(world, &entity) else {
        log::error!("[entity-spawn] {identifier}: cannot describe the spawned entity");
        crate::entity::despawn_now(world, &entity);
        return Err(SpawnError::RegistryUnavailable);
    };
    payload.viewers = viewers
        .iter()
        .map(|(_, runtime_id)| *runtime_id)
        .collect::<Vec<_>>()
        .into();
    publisher.publish(payload);

    log::debug!(
        "[entity-spawn] {identifier} runtime_id={runtime_id} at ({:.1}, {:.1}, {:.1}) for {} viewer(s)",
        request.position.x,
        request.position.y,
        request.position.z,
        viewers.len()
    );
    Ok(SpawnedEntity {
        entity,
        runtime_id,
        identifier: identifier.as_str().into(),
    })
}

/// 从实体当前组件构造“介绍事实”载荷（`viewers` 由调用方填）。
///
/// Builds the intro-fact payload from the entity's live components; the caller fills
/// `viewers`.
///
/// 生成瞬间与视野补发**共用**它：补发时血量取 `EntityAttributes` 当前值（可能已受伤），
/// 速度取 `Velocity`，名字取 `EntityNameTag`，因此重连/进视野看到的与实时状态一致。
/// Shared by spawn time and by viewer back-fill: health then reads the authoritative
/// `EntityAttributes` (the entity may already be hurt), motion reads `Velocity` and
/// the name reads `EntityNameTag`, so a late viewer sees the current state.
///
/// - `world`: 根 World
/// - `entity`: 目标实体
pub fn describe_living_entity(
    world: &World,
    entity: &EntityId,
) -> Option<SpawnLivingEntity> {
    let identifier = world
        .get_component::<MinecraftEntity>(entity)?
        .description
        .as_ref()
        .map(|description| description.identifier.clone())?;
    let world_id = world
        .get_component::<MinecraftWorldId>(entity)?
        .as_ref()
        .clone();
    let runtime_id = world
        .get_component::<sc_entity::MinecraftEntityId>(entity)?
        .0;
    let transform = world.get_component::<Transform>(entity)?;
    let state = transform.read();
    let (position, rotation) = (state.position, state.rotation);
    drop(state);
    let velocity = world
        .get_component::<Velocity>(entity)
        .map(|velocity| *velocity)
        .unwrap_or_default();
    let name_tag = world.get_component::<EntityNameTag>(entity);
    Some(SpawnLivingEntity {
        world_id,
        runtime_id,
        identifier: std::sync::Arc::from(identifier.as_str()),
        x: position.x,
        y: position.y,
        z: position.z,
        motion_x: velocity.x,
        motion_y: velocity.y,
        motion_z: velocity.z,
        yaw: rotation.yaw,
        pitch: rotation.pitch,
        head_yaw: rotation.head_yaw,
        width: collision_width(world, entity),
        height: collision_height(world, entity),
        health: spawn_health(world, entity),
        scale: spawn_scale(world, entity),
        has_gravity: spawn_has_gravity(world, entity),
        name_tag: name_tag
            .as_ref()
            .map(|tag| std::sync::Arc::from(tag.text.as_str())),
        name_tag_always_visible: name_tag.is_some_and(|tag| tag.always_visible),
        viewers: Vec::new().into(),
    })
}

/// 由版本包数据装配生物属性（当前只有 `minecraft:health`）。
///
/// Assembles a creature's attributes from version-pack data (`minecraft:health` only
/// for now).
///
/// 三道门槛缺一不可：
/// 1. 必须是 `MinecraftMob`：非 mob（矿车、船、盔甲架、弹射物）不参与生命值/死亡/移除；
/// 2. 实体 JSON 必须声明 `minecraft:health`：没声明就不挂属性（原版“无血量实体”语义），
///    绝不猜一个值；
/// 3. 边界取自版本包 `definitions/attributes.json`（`DefaultEntityAttributes`），
///    数值取自实体 JSON —— 只借**单个**属性，不把整张默认表（含饥饿/饱和度/`sc:flight`
///    等玩家专属项）复制给生物。
///
/// All three gates are required: mob marker, a declared `minecraft:health`, and
/// bounds borrowed from the pack's default table (never the whole table, which holds
/// player-only attributes).
///
/// - `world`: 根 World
/// - `entity`: 刚生成的实体
fn attach_living_attributes(world: &World, entity: &EntityId) {
    use sc_packloader::definitions::attribute::{EntityAttribute, EntityAttributes};
    use sc_packloader::entity::MinecraftMob;

    if world.get_component::<MinecraftMob>(entity).is_none() {
        return;
    }
    let Some(declared) = world.get_component::<Health>(entity) else {
        return;
    };
    let Some(defaults) = world.get_resource::<sc_packloader::definitions::attribute::DefaultEntityAttributes>()
    else {
        log::error!("[entity-spawn] DefaultEntityAttributes is not registered; creatures stay undamageable");
        return;
    };
    let max = declared.max.max(0.0) as f32;
    // 出生即满血：`value` 缺失或为 0 时取 max（与原版一致，也是唯一的回退）。
    // Born at full health: a missing/zero value falls back to max (vanilla rule).
    let current = if declared.value > 0.0 {
        declared.value as f32
    } else {
        max
    };
    let bounds = defaults.get(EntityAttributes::MAX_HEALTH);
    let health = EntityAttribute {
        min_value: 0.0,
        max_value: max,
        current_value: current,
        default_min_value: 0.0,
        default_max_value: max,
        default_value: max,
        should_send: bounds.map(|attribute| attribute.should_send).unwrap_or(true),
    };
    let attributes = EntityAttributes::new();
    attributes.insert(EntityAttributes::MAX_HEALTH.to_string(), health);
    world.add_component(entity, attributes);
}

/// 面向目标点的 yaw（度）。
///
/// Yaw (degrees) facing the target point.
///
/// 与基岩一致：yaw 0 = +Z（南）、-90 = +X（东）、180 = -Z（北）、90 = -X（西）。
/// Matches Bedrock: yaw 0 = +Z (south), -90 = +X (east), 180 = -Z (north),
/// 90 = -X (west).
///
/// - `from`: 观察者脚部坐标
/// - `to`: 目标点
pub fn yaw_towards(from: Position, to: Position) -> f32 {
    let dx = to.x - from.x;
    let dz = to.z - from.z;
    if dx == 0.0 && dz == 0.0 {
        return 0.0;
    }
    let yaw = (-dx).atan2(dz).to_degrees();
    // `atan2(-0.0, -1)` yields -180 for due north; Bedrock reports it as +180
    // (PNX `BVector3.getYawFromVector` does the same), so normalize that edge.
    if yaw <= -180.0 {
        return yaw + 360.0;
    }
    yaw
}

/// 规范化实体标识符：无命名空间时补 `minecraft:`。
///
/// Normalizes an entity identifier: a missing namespace becomes `minecraft:`.
///
/// - `identifier`: 用户/数据给出的标识符（允许前后空白）
fn normalize_identifier(identifier: &str) -> String {
    let trimmed = identifier.trim();
    if trimmed.contains(':') {
        trimmed.to_string()
    } else {
        format!("minecraft:{trimmed}")
    }
}

/// 同世界非玩家实体数量（跳过玩家实体）。
///
/// Number of non-player entities in one world (players are skipped).
///
/// 统计 `MinecraftEntity`（版本包实体标记，只有 `MinecraftEntitySpawner::insert`
/// 会挂载），并排除带 `MinecraftClient` 的玩家实体。方块实体用
/// `BlockEntityRef`，不会计入。
///
/// Counts `MinecraftEntity` (the pack-entity marker attached only by
/// `MinecraftEntitySpawner::insert`) and skips entities carrying
/// `MinecraftClient`. Block entities use `BlockEntityRef` and never match.
///
/// - `world`: 根 World
/// - `world_id`: 目标世界
pub(crate) fn living_entity_count(world: &World, world_id: &MinecraftWorldId) -> usize {
    world
        .entities_with_component::<MinecraftEntity>()
        .into_iter()
        .filter(|entity| world.get_component::<MinecraftClient>(entity).is_none())
        .filter(|entity| {
            world
                .get_component::<MinecraftWorldId>(entity)
                .is_some_and(|id| id.as_ref() == world_id)
        })
        .count()
}

/// 由版本包组件派生物理体：碰撞盒来自 `minecraft:collision_box`，重力来自
/// `minecraft:physics`。
///
/// Derives the physics body from pack components: the box comes from
/// `minecraft:collision_box`, gravity from `minecraft:physics`.
///
/// - `world`: 根 World
/// - `entity`: 刚生成的实体
fn spawn_physics_body(world: &World, entity: &EntityId) -> PhysicsBody {
    let width = collision_width(world, entity);
    let height = collision_height(world, entity);
    let has_gravity = spawn_has_gravity(world, entity);
    PhysicsBody {
        aabb: Aabb::from_size(width / 2.0, height),
        gravity: if has_gravity { GRAVITY_PER_TICK } else { 0.0 },
        base_offset: height * EYE_HEIGHT_RATIO,
        on_ground: false,
        ..PhysicsBody::default()
    }
}

/// 碰撞盒宽度；未声明时回退玩家宽度并记 debug。
///
/// Collision-box width; falls back to the player width with a debug log.
fn collision_width(world: &World, entity: &EntityId) -> f32 {
    match world.get_component::<CollisionBox>(entity) {
        Some(box_) if box_.width.is_finite() && box_.width > 0.0 => box_.width,
        _ => {
            log::debug!("[entity-spawn] no usable minecraft:collision_box, using default width");
            DEFAULT_COLLISION_WIDTH
        }
    }
}

/// 碰撞盒高度；未声明时回退玩家高度并记 debug。
///
/// Collision-box height; falls back to the player height with a debug log.
fn collision_height(world: &World, entity: &EntityId) -> f32 {
    match world.get_component::<CollisionBox>(entity) {
        Some(box_) if box_.height.is_finite() && box_.height > 0.0 => box_.height,
        _ => {
            log::debug!("[entity-spawn] no usable minecraft:collision_box, using default height");
            DEFAULT_COLLISION_HEIGHT
        }
    }
}

/// 显示血量：优先 `minecraft:health.value`，否则用默认值。
///
/// Display health: `minecraft:health.value` when declared, otherwise the default.
fn spawn_health(world: &World, entity: &EntityId) -> i32 {
    use sc_packloader::definitions::attribute::EntityAttributes;
    // 权威值优先：补介绍时生物可能已经受伤，必须发当前血量而不是出生血量。
    // Authoritative first: a re-introduced creature may already be hurt.
    if let Some(attributes) = world.get_component::<EntityAttributes>(entity) {
        if let Some(health) = attributes.get(EntityAttributes::MAX_HEALTH) {
            if health.current_value.is_finite() {
                return health.current_value.round() as i32;
            }
        }
    }
    world
        .get_component::<Health>(entity)
        .map(|health| health.value)
        .filter(|value| value.is_finite())
        .map(|value| value.round() as i32)
        .unwrap_or(DEFAULT_SPAWN_HEALTH)
}

/// 模型缩放：优先 `minecraft:scale.value`。
///
/// Model scale: `minecraft:scale.value` when declared.
fn spawn_scale(world: &World, entity: &EntityId) -> f32 {
    world
        .get_component::<Scale>(entity)
        .map(|scale| scale.value as f32)
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(DEFAULT_SPAWN_SCALE)
}

/// 是否受重力：`minecraft:physics.has_gravity`，缺省 `true`（与组件默认一致）。
///
/// Whether gravity applies: `minecraft:physics.has_gravity`, defaulting to `true`
/// (matching the component default).
fn spawn_has_gravity(world: &World, entity: &EntityId) -> bool {
    world
        .get_component::<Physics>(entity)
        .map(|physics| physics.has_gravity)
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetworkIntent;
    use crate::net::NetworkOutbox;
    use sc_ecs::app::App;
    use sc_ecs::entity::EntityId;
    use sc_entity::manager::MinecraftEntitiesManager;
    use sc_packloader::entity::MinecraftEntitySpawner;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Arc;
    /// 注册一个实体定义（形状与行为包 JSON 一致）。
    ///
    /// Registers one entity definition (same shape as behavior-pack JSON).
    fn register_entity(
        runtime_manager: &mut MinecraftRuntimeManager,
        identifier: &str,
        summonable: bool,
        spawnable: bool,
        extra_components: serde_json::Value,
    ) {
        let json = json!({
            "description": {
                "identifier": identifier,
                "is_summonable": summonable,
                "is_spawnable": spawnable
            },
            "components": extra_components
        });
        let spawner: MinecraftEntitySpawner = serde_json::from_value(json).expect("entity spawner");
        let mut entities = HashMap::new();
        entities.insert(identifier.to_string(), spawner);
        runtime_manager.push_entity_map(entities);
    }

    /// 一个已挂载且目标区块已加载的世界。
    ///
    /// A mounted world whose target chunk is loaded.
    fn loaded_world() -> (MinecraftWorldId, MinecraftWorldManager) {
        use sc_world::chunk::ChunkPosition;
        use sc_world::storage::{ChunkKey, EmptyWorldStorage, WorldChunkProvider};
        let provider = WorldChunkProvider::new(Arc::new(EmptyWorldStorage));
        provider
            .insert_empty_chunk(ChunkKey::new(0, ChunkPosition::new(0, 0)), -64, 319)
            .expect("empty chunk inserted");
        let mut manager = MinecraftWorldManager::new();
        let world_id = manager.push_world(
            sc_utils::world::r#type::WorldType::Overworld,
            sc_world::world::MinecraftWorld::new(
                MinecraftWorldId::random(),
                "test".into(),
                std::path::PathBuf::new(),
                sc_utils::world::data::MinecraftWorldData {
                    world_type: Some(sc_utils::world::r#type::WorldType::Overworld),
                    ..Default::default()
                },
                provider,
            ),
        );
        (world_id, manager)
    }


    /// 组装根 World：实体注册表 + 世界管理器 + 实体定义。
    ///
    /// Builds the root World: entity registry, world manager and entity defs.
    fn app_world(zombie_summonable: bool) -> (World, NetworkOutbox, MinecraftWorldId) {
        let app = App::new();
        let world = app.world().clone();
        let mut runtime_manager = MinecraftRuntimeManager::new(Vec::new());
        register_entity(
            &mut runtime_manager,
            "minecraft:zombie",
            zombie_summonable,
            true,
            json!({
                "minecraft:type_family": { "family": ["mob", "zombie"] },
                "minecraft:nameable": { "always_show": true, "allow_name_tag_renaming": true },
                "minecraft:collision_box": { "width": 0.6, "height": 1.9 },
                "minecraft:health": { "max": 20, "value": 20 },
                "minecraft:physics": { "has_collision": true, "has_gravity": true }
            }),
        );
        register_entity(&mut runtime_manager, "minecraft:phantom", false, false, json!({}));
        register_entity(&mut runtime_manager, "minecraft:bare", true, true, json!({}));
        world.insert_resource(runtime_manager);
        world.insert_resource(MinecraftEntitiesManager::new());
        let (world_id, manager) = loaded_world();
        world.insert_resource(manager);
        world.insert_resource(crate::entity::visibility::ChunkEntityIndex::default());
        // 生物属性装配需要版本包默认表（边界来源），测试里给一份等价的最小表。
        // Creature attributes borrow bounds from the pack default table; provide an
        // equivalent minimal one here.
        world.insert_resource(default_attributes_table());
        (world, NetworkOutbox::default(), world_id)
    }

    /// 与 `definitions/attributes.json` 同形的最小默认表（只有 health 一项）。
    ///
    /// A minimal default table in the same shape as `definitions/attributes.json`
    /// (health only).
    fn default_attributes_table(
    ) -> sc_packloader::definitions::attribute::DefaultEntityAttributes {
        use std::collections::HashMap;
        let table: HashMap<String, sc_packloader::definitions::attribute::EntityAttribute> =
            serde_json::from_value(serde_json::json!({
            "minecraft:health": {
                "min_value": 0.0, "max_value": 20.0,
                "default_min_value": 0.0, "default_max_value": 20.0,
                "default_value": 20.0, "should_send": true
            }
        }))
        .expect("default attributes");
        sc_packloader::definitions::attribute::DefaultEntityAttributes::new(table)
    }

    /// 造一个“已经收到目标区块”的玩家观察者，返回其 runtime id。
    ///
    /// Builds a viewer player that already holds the target chunk and returns its
    /// runtime id.
    ///
    /// 可见性收窄后，没有任何观察者的生成**不会**产生出站事实，所以断言 intent 的用例
    /// 都必须先有观察者——这本身就是被测行为。
    /// With visibility narrowed, a spawn with no viewer publishes nothing, so every
    /// intent assertion needs a observer first - that is the behaviour under test.
    fn add_viewer(world: &World, world_id: &MinecraftWorldId, runtime_id: u64) -> EntityId {
        use sc_world::chunk::ChunkPosition;
        use sc_world::chunk_view::{AdmittedChunkBaseline, ChunkView};
        use sc_world::storage::ChunkKey;
        let view = ChunkView::new(
            world_id.clone(),
            0,
            2,
            ChunkPosition::new(0, 0),
        );
        view.write().delivery_ledger.insert(
            ChunkKey::new(0, ChunkPosition::new(0, 0)),
            AdmittedChunkBaseline {
                incarnation: 1,
                generation: 1,
            },
        );
        world.spawn((
            view,
            world_id.clone(),
            sc_entity::MinecraftEntityId(runtime_id),
        ))
    }

    fn request(world_id: MinecraftWorldId, identifier: &str, source: SpawnSource) -> SpawnRequest {
        SpawnRequest {
            world_id,
            identifier: identifier.to_string(),
            position: Position::new(0.5, 70.0, 0.5),
            rotation: Rotation::new(45.0, 0.0, 45.0),
            velocity: Velocity::default(),
            name_tag: None,
            source,
        }
    }

    fn first_spawn_intent(outbox: &mut NetworkOutbox) -> SpawnLivingEntity {
        let intents = outbox.drain();
        assert_eq!(intents.len(), 1, "exactly one fact is published");
        match intents[0].clone() {
            NetworkIntent::SpawnLivingEntity(payload) => payload,
            other => panic!("expected a spawn fact, got {other:?}"),
        }
    }

    #[test]
    fn yaw_points_at_the_target() {
        let from = Position::new(0.0, 0.0, 0.0);
        assert_eq!(yaw_towards(from, Position::new(0.0, 0.0, 10.0)), 0.0);
        assert_eq!(yaw_towards(from, Position::new(10.0, 0.0, 0.0)), -90.0);
        assert_eq!(yaw_towards(from, Position::new(0.0, 0.0, -10.0)), 180.0);
        assert_eq!(yaw_towards(from, Position::new(-10.0, 0.0, 0.0)), 90.0);
        // Degenerate: the same point keeps yaw 0 (never NaN).
        assert_eq!(yaw_towards(from, from), 0.0);
    }

    #[test]
    fn identifier_normalization_adds_the_minecraft_namespace() {
        assert_eq!(normalize_identifier("zombie"), "minecraft:zombie");
        assert_eq!(normalize_identifier(" custom:boss "), "custom:boss");
        assert_eq!(normalize_identifier("minecraft:cow"), "minecraft:cow");
    }

    #[test]
    fn summon_spawns_with_pack_derived_appearance() {
        let (world, mut outbox, world_id) = app_world(true);
        let viewer = add_viewer(&world, &world_id, 700);
        let spawned = spawn_entity(
            &world,
            &mut IntentPublisher::new(&mut outbox),
            request(world_id.clone(), "zombie", SpawnSource::Summon),
        )
        .expect("summon succeeds");

        let transform = world.get_component::<Transform>(&spawned.entity).expect("transform");
        assert_eq!(transform.read().position, Position::new(0.5, 70.0, 0.5));
        assert_eq!(transform.read().rotation.yaw, 45.0);
        let physics = world.get_component::<PhysicsBody>(&spawned.entity).expect("physics");
        // collision_box {0.6, 1.9} drives the AABB and the eye offset.
        assert_eq!(physics.aabb.max_x - physics.aabb.min_x, 0.6);
        assert_eq!(physics.aabb.max_y, 1.9);
        assert_eq!(physics.gravity, GRAVITY_PER_TICK);
        assert_eq!(physics.base_offset, 1.9 * EYE_HEIGHT_RATIO);
        assert!(world
            .get_component::<MinecraftWorldId>(&spawned.entity)
            .is_some_and(|id| id.as_ref() == &world_id));

        let payload = first_spawn_intent(&mut outbox);
        assert_eq!(payload.runtime_id, spawned.runtime_id);
        assert_eq!(&*payload.identifier, "minecraft:zombie");
        assert_eq!(payload.width, 0.6);
        assert_eq!(payload.height, 1.9);
        assert_eq!(payload.health, 20);
        assert_eq!(payload.scale, DEFAULT_SPAWN_SCALE);
        assert!(payload.has_gravity);
        assert_eq!(payload.name_tag, None);
        assert!(!payload.name_tag_always_visible);
        // 介绍事实是定向的：收件人就是当前看得见该区块的玩家。
        // Intros are addressed: the recipients are exactly the players seeing it.
        assert_eq!(payload.viewers.as_ref(), &[700u64]);
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&spawned.entity)
                .map(|set| set.players.len()),
            Some(1)
        );
        // 生物标记与权威生命值由版本包 tag + health 组件装配。
        // The mob marker and authoritative health come from pack tags plus the health
        // component.
        assert!(world
            .get_component::<sc_packloader::entity::MinecraftMob>(&spawned.entity)
            .is_some());
        let attributes = world
            .get_component::<sc_packloader::definitions::attribute::EntityAttributes>(&spawned.entity)
            .expect("creature attributes");
        assert_eq!(
            attributes
                .get(sc_packloader::definitions::attribute::EntityAttributes::MAX_HEALTH)
                .map(|health| health.max_value),
            Some(20.0)
        );
        assert_eq!(viewer, viewer);
    }

    #[test]
    fn summon_gate_rejects_non_summonable_entities() {
        let (world, mut outbox, world_id) = app_world(true);
        let error = spawn_entity(
            &world,
            &mut IntentPublisher::new(&mut outbox),
            request(world_id.clone(), "minecraft:phantom", SpawnSource::Summon),
        )
        .expect_err("is_summonable=false must block /summon");
        assert_eq!(error, SpawnError::NotSummonable("minecraft:phantom".into()));
        assert_eq!(living_entity_count(&world, &world_id), 0, "nothing was created");
        assert_eq!(outbox.pending(), 0, "no fact was published");
    }

    /// 刷怪蛋路径不受 `is_summonable` 影响（Q2 决策：不校验 flag）。
    ///
    /// The egg path ignores `is_summonable` (Q2: no flag gate).
    #[test]
    fn spawn_egg_source_ignores_the_summon_gate() {
        let (world, mut outbox, world_id) = app_world(true);
        add_viewer(&world, &world_id, 700);
        spawn_entity(
            &world,
            &mut IntentPublisher::new(&mut outbox),
            request(world_id, "minecraft:phantom", SpawnSource::SpawnEgg),
        )
        .expect("eggs are not gated by is_summonable");
        assert_eq!(outbox.pending(), 1);
    }

    #[test]
    fn unknown_identifier_creates_nothing() {
        let (world, mut outbox, world_id) = app_world(true);
        let error = spawn_entity(
            &world,
            &mut IntentPublisher::new(&mut outbox),
            request(world_id.clone(), "minecraft:nope", SpawnSource::Summon),
        )
        .expect_err("unregistered identifier fails");
        assert_eq!(error, SpawnError::UnknownEntity("minecraft:nope".into()));
        assert_eq!(living_entity_count(&world, &world_id), 0);
        assert_eq!(outbox.pending(), 0);
    }

    #[test]
    fn out_of_world_and_unloaded_chunk_are_refused() {
        let (world, mut outbox, world_id) = app_world(true);
        let mut too_high = request(world_id.clone(), "zombie", SpawnSource::Summon);
        too_high.position.y = 9_999.0;
        assert_eq!(
            spawn_entity(&world, &mut IntentPublisher::new(&mut outbox), too_high),
            Err(SpawnError::OutOfWorld)
        );

        let mut off_chunk = request(world_id.clone(), "zombie", SpawnSource::Summon);
        off_chunk.position.x = 500.0; // chunk (31, 0) was never loaded
        assert_eq!(
            spawn_entity(&world, &mut IntentPublisher::new(&mut outbox), off_chunk),
            Err(SpawnError::ChunkNotLoaded)
        );
        assert_eq!(living_entity_count(&world, &world_id), 0);
        assert_eq!(outbox.pending(), 0);
    }

    #[test]
    fn name_tag_becomes_a_component_and_a_payload_field() {
        let (world, mut outbox, world_id) = app_world(true);
        add_viewer(&world, &world_id, 700);
        let mut request = request(world_id, "zombie", SpawnSource::Summon);
        request.name_tag = Some("  Bob  ".to_string());
        let spawned = spawn_entity(&world, &mut IntentPublisher::new(&mut outbox), request)
            .expect("spawn with a name tag");
        let tag = world
            .get_component::<EntityNameTag>(&spawned.entity)
            .expect("name tag");
        assert_eq!(tag.text, "Bob");
        assert!(tag.always_visible);
        let payload = first_spawn_intent(&mut outbox);
        assert_eq!(payload.name_tag.as_deref(), Some("Bob"));
    }

    #[test]
    fn empty_name_tag_is_not_attached() {
        let (world, mut outbox, world_id) = app_world(true);
        add_viewer(&world, &world_id, 700);
        let mut request = request(world_id, "zombie", SpawnSource::Summon);
        request.name_tag = Some("   ".to_string());
        let spawned = spawn_entity(&world, &mut IntentPublisher::new(&mut outbox), request)
            .expect("blank tag is ignored");
        assert!(world
            .get_component::<EntityNameTag>(&spawned.entity)
            .is_none());
        assert_eq!(first_spawn_intent(&mut outbox).name_tag, None);
    }

    /// 无 `minecraft:collision_box` 的实体用缺省尺寸而不是塌成 0。
    ///
    /// An entity without `minecraft:collision_box` uses the default size, never a
    /// collapsed zero box.
    #[test]
    fn missing_collision_box_falls_back_to_defaults() {
        let (world, mut outbox, world_id) = app_world(true);
        add_viewer(&world, &world_id, 700);
        let spawned = spawn_entity(
            &world,
            &mut IntentPublisher::new(&mut outbox),
            request(world_id, "minecraft:bare", SpawnSource::Summon),
        )
        .expect("bare entity still spawns");
        let payload = first_spawn_intent(&mut outbox);
        assert_eq!(payload.width, DEFAULT_COLLISION_WIDTH);
        assert_eq!(payload.height, DEFAULT_COLLISION_HEIGHT);
        assert_eq!(payload.health, DEFAULT_SPAWN_HEALTH);
        assert_eq!(
            world
                .get_component::<PhysicsBody>(&spawned.entity)
                .expect("physics")
                .aabb
                .max_y,
            DEFAULT_COLLISION_HEIGHT
        );
    }

    #[test]
    fn entity_budget_is_enforced_without_side_effects() {
        let (world, mut outbox, world_id) = app_world(true);
        for _ in 0..MAX_SPAWNED_ENTITIES_PER_WORLD {
            world.spawn((
                MinecraftEntity {
                    format_version: String::new(),
                    description: None,
                },
                world_id.clone(),
            ));
        }
        let error = spawn_entity(
            &world,
            &mut IntentPublisher::new(&mut outbox),
            request(world_id.clone(), "zombie", SpawnSource::Summon),
        )
        .expect_err("budget must refuse");
        assert_eq!(
            error,
            SpawnError::EntityBudgetExhausted {
                current: MAX_SPAWNED_ENTITIES_PER_WORLD,
                limit: MAX_SPAWNED_ENTITIES_PER_WORLD
            }
        );
        // Players never count towards the mob budget.
        let player = world.spawn((
            MinecraftEntity {
                format_version: String::new(),
                description: None,
            },
            world_id.clone(),
        ));
        world.add_component(
            &player,
            MinecraftClient::new(player, world.clone(), Default::default()),
        );
        assert_eq!(living_entity_count(&world, &world_id), MAX_SPAWNED_ENTITIES_PER_WORLD);
    }

    /// 出站预算不足时整次生成被拒绝：不留“已存在但看不见”的实体。
    ///
    /// A full outbound budget refuses the whole spawn: no invisible entity is
    /// left behind.
    #[test]
    fn outbox_backpressure_refuses_before_any_mutation() {
        let (world, _unused, world_id) = app_world(true);
        add_viewer(&world, &world_id, 700);
        let mut outbox = NetworkOutbox::with_limits(1, 1, usize::MAX);
        let mut publisher = IntentPublisher::new(&mut outbox);
        spawn_entity(
            &world,
            &mut publisher,
            request(world_id.clone(), "zombie", SpawnSource::Summon),
        )
        .expect("the first fact fits");
        let error = spawn_entity(
            &world,
            &mut publisher,
            request(world_id.clone(), "zombie", SpawnSource::Summon),
        )
        .expect_err("the second fact must be refused, not queued and lost");
        assert_eq!(error, SpawnError::OutboxBusy);
        assert_eq!(living_entity_count(&world, &world_id), 1, "only the accepted spawn exists");
    }

    // ---- 可见集（可见性收窄后的投递面）----------------------------------------
    // ---- viewer sets: what the narrowed delivery surface guarantees ----------

    fn run_sync(world: &World, outbox: &mut NetworkOutbox) {
        let mut index = world
            .get_resource_mut::<crate::entity::visibility::ChunkEntityIndex>()
            .expect("chunk index");
        crate::entity::visibility::sync_viewers(world, outbox, &mut index);
    }

    /// 让玩家真正“收到”目标区块（模拟区块投递完成）。
    ///
    /// Marks the target chunk as actually delivered to the player.
    fn deliver(world: &World, player: &EntityId, chunk_x: i32, chunk_z: i32, on: bool) {
        use sc_world::chunk::ChunkPosition;
        use sc_world::chunk_view::AdmittedChunkBaseline;
        use sc_world::storage::ChunkKey;
        let view = world
            .get_component::<sc_world::chunk_view::ChunkView>(player)
            .expect("chunk view");
        let key = ChunkKey::new(0, ChunkPosition::new(chunk_x, chunk_z));
        if on {
            view.write().delivery_ledger.insert(
                key,
                AdmittedChunkBaseline {
                    incarnation: 1,
                    generation: 1,
                },
            );
        } else {
            view.write().delivery_ledger.remove(&key);
        }
    }

    fn spawn_with(world: &World, outbox: &mut NetworkOutbox, world_id: &MinecraftWorldId, x: f32, z: f32) -> SpawnedEntity {
        let mut publisher = IntentPublisher::new(outbox).with_world(world);
        let mut request = request(world_id.clone(), "zombie", SpawnSource::Summon);
        request.position = Position::new(x, 70.0, z);
        spawn_entity(world, &mut publisher, request).expect("spawn")
    }

    /// 视野内没人时生成：实体存在，但一条出站事实都不发。
    ///
    /// Spawning outside every view: the entity exists but nothing goes out.
    #[test]
    fn spawn_outside_every_view_publishes_nothing() {
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        deliver(&world, &player, 0, 0, false);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        assert_eq!(outbox.pending(), 0, "nobody sees that chunk");
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
                .map(|set| set.players.len()),
            Some(0),
            "an explicit empty set must exist so the network never falls back to broadcast"
        );
    }

    /// 区块送达 → 补介绍；再同步一次不会重复发。
    ///
    /// Chunk delivery introduces the entity once; a second pass must not repeat it.
    #[test]
    fn delivering_a_chunk_introduces_the_entity_exactly_once() {
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        deliver(&world, &player, 0, 0, false);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        assert_eq!(outbox.pending(), 0);

        deliver(&world, &player, 0, 0, true);
        run_sync(&world, &mut outbox);
        let facts = outbox.drain();
        assert_eq!(facts.len(), 1, "one intro fact");
        match &facts[0] {
            NetworkIntent::SpawnLivingEntity(payload) => {
                assert_eq!(payload.viewers.as_ref(), &[700u64]);
                assert_eq!(payload.runtime_id, mob.runtime_id);
            }
            other => panic!("expected an intro, got {other:?}"),
        }
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
                .map(|set| set.players.len()),
            Some(1)
        );
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::ViewersOf>(&player)
                .map(|mirror| mirror.entities.len()),
            Some(1)
        );
        // 幂等：视野没再变化时不得再发第二条介绍。
        // Idempotent: with no further view change there is no second intro.
        run_sync(&world, &mut outbox);
        assert_eq!(outbox.pending(), 0, "the same viewer must not be re-introduced");
    }

    /// 区块离开视野 → 只对失去视野的玩家发撤销；实体还在世界里。
    ///
    /// Losing the chunk revokes visibility for that player only; the entity survives.
    #[test]
    fn losing_a_chunk_revokes_visibility_but_keeps_the_entity() {
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        outbox.drain();

        deliver(&world, &player, 0, 0, false);
        run_sync(&world, &mut outbox);
        let facts = outbox.drain();
        assert_eq!(facts.len(), 1);
        match &facts[0] {
            NetworkIntent::HideEntityFromViewers(payload) => {
                assert_eq!(payload.runtime_id, mob.runtime_id);
                assert_eq!(payload.viewers.as_ref(), &[700u64]);
            }
            other => panic!("expected an outro, got {other:?}"),
        }
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
                .map(|set| set.players.len()),
            Some(0)
        );
        assert!(
            world.get_component::<Transform>(&mob.entity).is_some(),
            "revoking visibility must not delete the entity"
        );
    }

    /// 玩家断线：从所有实体的可见集里摘掉（否则广播目标里留着死人）。
    ///
    /// A disconnect drops the player from every viewer set.
    #[test]
    fn disconnect_clears_the_player_from_every_viewer_set() {
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        outbox.drain();
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
                .map(|set| set.players.len()),
            Some(1)
        );
        crate::entity::visibility::forget_player_visibility(&world, &player);
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
                .map(|set| set.players.len()),
            Some(0)
        );
        assert!(world
            .get_component::<sc_entity::viewer::ViewersOf>(&player)
            .is_some_and(|mirror| mirror.entities.is_empty()));
    }

    /// 出站预算不足时：事实与集合同时不变，下一趟还能补上。
    ///
    /// With a full fact budget neither the fact nor the sets change, and a later pass
    /// still succeeds.
    #[test]
    fn intro_needs_budget_before_it_changes_the_sets() {
        let (world, _local, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        deliver(&world, &player, 0, 0, false);
        let mob = spawn_with(&world, &mut NetworkOutbox::default(), &world_id, 0.5, 0.5);
        deliver(&world, &player, 0, 0, true);
        let mut tight = NetworkOutbox::with_limits(1, 1, usize::MAX);
        // 先塞满预算（用一条与可见性无关的事实）。
        // Fill the budget with an unrelated fact first.
        tight
            .push(NetworkIntent::RemoveEntity(crate::net::RemoveEntity {
                entity_id: 1,
            }))
            .expect("one entry fits");
        let before = world
            .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
            .map(|set| set.players.len());
        run_sync(&world, &mut tight);
        assert_eq!(
            world
                .get_component::<sc_entity::viewer::SpawnedFor>(&mob.entity)
                .map(|set| set.players.len()),
            before,
            "a deferred intro must leave the sets untouched"
        );
        let _ = tight.drain();
        run_sync(&world, &mut tight);
        assert_eq!(tight.pending(), 1, "the retry publishes the deferred intro");
    }

    /// 补介绍用的是**当前**状态：受伤后的生物被新玩家看见时血量必须是扣过的。
    ///
    /// A back-filled intro uses live state: a hurt creature must show its current
    /// health, never its spawn health.
    #[test]
    fn backfilled_intro_reports_current_health() {
        use sc_packloader::definitions::attribute::EntityAttributes;
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        outbox.drain();
        let attributes = world
            .get_component::<EntityAttributes>(&mob.entity)
            .expect("attributes");
        {
            let mut health = attributes
                .get_mut(EntityAttributes::MAX_HEALTH)
                .expect("health attribute");
            health.current_value = 7.0;
        }
        drop(attributes);
        let payload = describe_living_entity(&world, &mob.entity).expect("describe");
        assert_eq!(payload.health, 7, "the intro must carry the damaged value");
    }

    // ---- 死亡与移除（G4/G5/G7）----------------------------------------------
    // ---- death and removal ---------------------------------------------------

    /// 致命坠落：生物走“停留后移除”，绝不走玩家重生路径。
    ///
    /// Fatal fall damage: a creature lingers and is removed, never respawned.
    #[test]
    fn fatal_fall_damage_removes_the_mob_instead_of_respawning_it() {
        use crate::damage::apply_fall_damage;
        let (world, mut outbox, world_id) = app_world(true);
        add_viewer(&world, &world_id, 700);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        outbox.drain();
        {
            let mut publisher = IntentPublisher::new(&mut outbox).with_world(&world);
            apply_fall_damage(
                &world,
                &mob.entity,
                mob.runtime_id,
                999.0,
                &mut publisher,
            )
            .expect("mob has authoritative health, so damage applies");
        }
        assert!(world.get_component::<crate::damage::Dead>(&mob.entity).is_some());
        assert_eq!(
            world
                .get_component::<crate::entity::DespawnAfter>(&mob.entity)
                .map(|counter| counter.0),
            Some(crate::entity::DEATH_LINGER_TICKS),
            "a dead creature must schedule removal, not respawn"
        );
        let facts = outbox.drain();
        assert!(
            !facts.iter().any(|fact| matches!(fact, NetworkIntent::RespawnPlayer(_))),
            "G7: the respawn path is for players only"
        );
        assert!(facts.iter().any(|fact| matches!(
            fact,
            NetworkIntent::HurtEntity(crate::net::HurtEntity { fatal: true, .. })
        )));
    }

    /// 停留到期 → 唯一移除挂点：事实发给可见者、id 归还、实体消失。
    ///
    /// When the linger expires the single removal entry point runs: the fact goes to
    /// the viewers, the id is released and the entity disappears.
    #[test]
    fn expired_linger_removes_the_entity_and_releases_its_id() {
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        let mob = spawn_with(&world, &mut outbox, &world_id, 0.5, 0.5);
        outbox.drain();
        world.add_component(&mob.entity, crate::entity::DespawnAfter(0));

        crate::entity::despawn::tick_despawns(&world, &mut outbox);
        let facts = outbox.drain();
        assert_eq!(facts.len(), 1, "one removal fact");
        match &facts[0] {
            NetworkIntent::HideEntityFromViewers(payload) => {
                assert_eq!(payload.runtime_id, mob.runtime_id);
                assert_eq!(
                    payload.viewers.as_ref(),
                    &[700u64],
                    "a removal must reach exactly the clients holding the actor"
                );
            }
            other => panic!("expected an addressed removal, got {other:?}"),
        }
        assert!(
            world.get_component::<Transform>(&mob.entity).is_none(),
            "the entity must be gone"
        );
        assert!(
            world
                .get_component::<sc_entity::viewer::ViewersOf>(&player)
                .is_some_and(|mirror| mirror.entities.is_empty()),
            "the player's mirror must not keep a dangling reference"
        );
        let manager = world
            .get_resource::<sc_entity::manager::MinecraftEntitiesManager>()
            .expect("manager");
        assert_eq!(manager.get_id(mob.entity), None, "the runtime id is released");
    }

    /// 玩家永远不会被 `removal_tick` 移除（死亡由重生流程接管）。
    ///
    /// A player is never removed by `removal_tick`: respawn owns them.
    #[test]
    fn players_are_never_removed_by_the_linger_tick() {
        let (world, mut outbox, world_id) = app_world(true);
        let player = add_viewer(&world, &world_id, 700);
        // 只有带 `MinecraftClient` 的实体才是玩家（游戏域既有的判据）。
        // Only an entity with `MinecraftClient` is a player (the game domain's test).
        world.add_component(
            &player,
            sc_utils::game::client::MinecraftClient::new(
                player,
                world.clone(),
                sc_utils::world::client_data::MinecraftClientData::default(),
            ),
        );
        world.add_component(&player, crate::damage::Dead(true));
        world.add_component(&player, crate::entity::DespawnAfter(0));
        assert!(
            world.get_component::<sc_utils::game::client::MinecraftClient>(&player).is_some(),
            "the fixture must really be a player"
        );
        crate::entity::despawn::tick_despawns(&world, &mut outbox);
        // 玩家还在（组件仍在、id 未被回收），且一条事实都没发。
        // The player survives with its id intact, and nothing went out.
        assert!(
            world.get_component::<sc_entity::MinecraftEntityId>(&player).is_some(),
            "a dead player must never be removed by the linger tick"
        );
        assert!(world.get_component::<crate::damage::Dead>(&player).is_some());
        assert_eq!(outbox.pending(), 0);
    }
}

