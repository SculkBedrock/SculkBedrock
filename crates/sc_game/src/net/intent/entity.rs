//! 生物实体生命周期 intent（生成）。
//!
//! Living-entity lifecycle intents (spawn).
//!
//! 载荷只含游戏语义：标识符、姿态与外观输入。协议字段（`AddEntity` 的属性段、
//! 元数据键序等）全部由 `sc_network` 负责，游戏域从不构造。
//!
//! The payload carries game semantics only: the identifier, the pose and the
//! appearance inputs. Protocol fields (the `AddEntity` attribute section, metadata
//! key order, ...) belong to `sc_network`; the game domain never builds them.

use sc_game_macros::GameIntent;
use sc_world::manager::MinecraftWorldId;
use std::sync::Arc;

/// 生成一个非玩家实体（可靠事实）。
///
/// Spawns a non-player entity (reliable fact).
///
/// 与 `SpawnItemEntity` 同形：自带 `world_id`，由网络层按世界扇出，因此不依赖
/// 运行时 id 路由表（新实体在 intent 被翻译时可能还没有可路由的世界快照）。
///
/// Same shape as `SpawnItemEntity`: it carries its own `world_id` and the network
/// layer fans it out per world, so it never depends on the runtime-id route table
/// (a fresh entity may not have a routable world snapshot yet when the intent is
/// translated).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "runtime_id")]
pub struct SpawnLivingEntity {
    /// 所属世界（接收者筛选依据）。
    ///
    /// Owning world (receiver selection).
    pub world_id: MinecraftWorldId,
    /// 实体唯一 id（`MinecraftEntityId`）。
    ///
    /// Entity unique id (`MinecraftEntityId`).
    pub runtime_id: u64,
    /// 实体标识符（`minecraft:zombie`）。
    ///
    /// Entity identifier (`minecraft:zombie`).
    pub identifier: Arc<str>,
    /// 脚部坐标（与 `MoveEntityAbsolute` 同一基准，不加任何渲染偏移）。
    ///
    /// Feet coordinates (the same basis as `MoveEntityAbsolute`, no render offset).
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// 初速度（m/s，tick 语义）。
    ///
    /// Initial velocity (m/s, tick semantics).
    pub motion_x: f32,
    pub motion_y: f32,
    pub motion_z: f32,
    /// 朝向（度）。
    ///
    /// Facing (degrees).
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    /// 碰撞盒宽度（格，X/Z 全宽）→ 客户端 `BOUNDING_BOX_WIDTH`。
    ///
    /// Collision-box width (blocks, full X/Z extent) → client `BOUNDING_BOX_WIDTH`.
    pub width: f32,
    /// 碰撞盒高度（格）→ 客户端 `BOUNDING_BOX_HEIGHT`。
    ///
    /// Collision-box height (blocks) → client `BOUNDING_BOX_HEIGHT`.
    pub height: f32,
    /// 生命值 → 客户端 `HEALTH` 元数据。
    ///
    /// Health → the client `HEALTH` metadata entry.
    pub health: i32,
    /// 缩放 → 客户端 `SCALE` 元数据。
    ///
    /// Scale → the client `SCALE` metadata entry.
    pub scale: f32,
    /// 是否受重力（`minecraft:physics.has_gravity`）。
    ///
    /// Whether gravity applies (`minecraft:physics.has_gravity`).
    pub has_gravity: bool,
    /// 显示名；`None` 表示不显示。
    ///
    /// Display name; `None` means no tag.
    pub name_tag: Option<Arc<str>>,
    /// 显示名是否常驻可见。
    ///
    /// Whether the name tag stays visible.
    pub name_tag_always_visible: bool,
    /// 本条“介绍”事实的收件人：可见集成员的 runtime id。
    ///
    /// Recipients of this intro fact: viewer-set member runtime ids.
    ///
    /// 介绍事实**永远是定向的**（生成瞬间与视野补发都走这里），因此不存在“先发给你还没
    /// 看到的区块里的实体”这种情况；空列表由发布方直接跳过 publish，不会发出无人接收的事实。
    /// An intro fact is always addressed (both at spawn time and when a viewer
    /// regains sight of the entity); the publisher skips an empty list entirely.
    pub viewers: Arc<[u64]>,
}

/// 撤销若干玩家对一个实体的可见性（实体仍然存在）。
///
/// Revokes several players' visibility of an entity that still exists.
///
/// 与“实体在世界中不存在了”（`RemoveEntity`）是**两个不同事实**：本 intent 只发给列出的玩家，
/// 其余可见者不受影响；两者都落 `RemoveEntity`(0x0e)，但收件人集合不同。
/// Distinct from "the entity no longer exists" (`RemoveEntity`): this one is
/// addressed, so other viewers keep seeing the entity. Both map to
/// `RemoveEntity`(0x0e) with different recipient sets.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "runtime_id")]
pub struct HideEntityFromViewers {
    /// 所属世界。
    ///
    /// Owning world.
    pub world_id: MinecraftWorldId,
    /// 被撤销可见性的实体 runtime id。
    ///
    /// Runtime id of the entity being hidden.
    pub runtime_id: u64,
    /// 失去可见性的玩家 runtime id（非空）。
    ///
    /// Viewer runtime ids losing visibility (never empty).
    pub viewers: Arc<[u64]>,
}
