//! 生物实体域（生成、可见集、移除）。
//!
//! Living-entity domain (spawning, visibility, removal).
//!
//! 与 `block/`、`item/`、`inventory/` 平级：每个游戏域一个目录。本域的三条主线：
//! three things live here:
//!
//! - [`spawn`]：唯一生成挂点（校验 → 装配 → id → 播种可见集 → 发布介绍事实）；
//!   the single spawn entry point;
//! - [`visibility`]：谁看见哪个实体（游戏域权威状态，网络层只读）；
//!   who sees which entity (game-domain state the network only reads);
//! - [`despawn`]：唯一移除挂点（死亡停留与显式移除都走它）。
//!   the single removal entry point (death linger and explicit removal alike).
//!
//! 自然刷怪、AI、掉落与经验落地时在本目录内扩展，不改调用方形状。
//! Natural spawning, AI, drops and XP extend this folder in place without changing
//! the shape callers use.

pub mod despawn;
pub mod spawn;
pub mod visibility;

pub use despawn::{
    despawn_now, removal_tick, DespawnAfter, RemovalError, RemovalReason,
    DEATH_LINGER_TICKS,
};
pub use spawn::{
    describe_living_entity, spawn_entity, yaw_towards, SpawnError, SpawnRequest, SpawnSource,
    SpawnedEntity, MAX_SPAWNED_ENTITIES_PER_WORLD,
};
pub use visibility::{
    chunk_of_world_position, forget_entity_visibility, forget_player_visibility,
    is_visibility_managed, viewer_sync, ChunkEntityIndex, EntityChunkKey, ViewedChunks,
};
