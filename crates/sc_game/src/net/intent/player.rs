//! 玩家与实体移动 intent（游戏侧语义，不含协议 id）。
//!
//! Player and entity movement intents (game-side semantics, no protocol ids).

use crate::net::intent::{IntentPayload, IntentReliability};
use sc_game_macros::GameIntent;

/// 玩家移动模式（游戏侧语义）。
///
/// Player move mode (game-side semantics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerMoveMode {
    /// 常规移动同步。
    ///
    /// Regular movement sync.
    Normal,
    /// 权威服务端重置。
    ///
    /// Authoritative server reset.
    Reset,
    /// 传送。
    ///
    /// Teleport.
    Teleport,
}

/// 玩家位置/旋转同步（目标是其他玩家实体）。
///
/// Player position/rotation sync (targets other player entities).
#[derive(Clone, Debug)]
pub struct MovePlayer {
    pub entity_id: u64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    pub on_ground: bool,
    pub mode: PlayerMoveMode,
}

// Data-dependent reliability: Normal moves regenerate next tick while
// Reset/Teleport are lifecycle facts. Hand-written instead of the
// `GameIntent` derive as the canonical custom-payload example.
impl IntentPayload for MovePlayer {
    fn reliability(&self) -> IntentReliability {
        match self.mode {
            PlayerMoveMode::Normal => IntentReliability::OverwritableState,
            PlayerMoveMode::Reset | PlayerMoveMode::Teleport => IntentReliability::ReliableFact,
        }
    }

    fn entity_id(&self) -> Option<u64> {
        Some(self.entity_id)
    }

    fn into_intent(self) -> super::NetworkIntent {
        super::NetworkIntent::MovePlayer(self)
    }
}

/// 实体位置/旋转同步（字节编码由网络侧负责）。
///
/// Entity position/rotation sync (network side owns byte encoding).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct MoveEntityAbsolute {
    pub entity_id: u64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    pub on_ground: bool,
}

/// 设置实体速度。
///
/// Set entity velocity.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct SetEntityMotion {
    pub entity_id: u64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// 移除一个实体。
///
/// Remove an entity.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct RemoveEntity {
    pub entity_id: u64,
}

/// Rewind prediction correction target kind (game-side semantics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MovePredictionType {
    /// Player movement prediction correction.
    #[default]
    Player,
    /// Vehicle movement prediction correction.
    Vehicle,
}

/// Client movement prediction rewind correction (only sent to the predicting player).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct CorrectMovePrediction {
    pub entity_id: u64,
    pub prediction_type: MovePredictionType,
    /// Corrected eye-level X coordinate.
    pub x: f32,
    /// Corrected eye-level Y coordinate (`feet.y + physics.base_offset`).
    pub y: f32,
    /// Corrected eye-level Z coordinate.
    pub z: f32,
    /// Corrected velocity/delta X component.
    pub delta_x: f32,
    /// Corrected velocity/delta Y component.
    pub delta_y: f32,
    /// Corrected velocity/delta Z component.
    pub delta_z: f32,
    /// Player pitch (`Vec2.x`) or vehicle X rotation.
    pub rotation_x: f32,
    /// Player yaw (`Vec2.y`) or vehicle Z rotation.
    pub rotation_z: f32,
    pub on_ground: bool,
    /// Client input tick that triggered this rewind frame.
    pub tick: u64,
}

/// 关闭死亡界面并重载出生区域（可靠事实）。
///
/// Dismiss the death screen and reload the spawn area (reliable fact).
///
/// `sc_network` 将其映射为 `Respawn` 包；其中的位置复制权威传送，
/// 供那些在收到 `MovePlayer` 前先吸附的客户端使用。
/// `sc_network` maps it to the `Respawn` packet; the position duplicates
/// the authoritative teleport for clients that snap before `MovePlayer`.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct RespawnPlayer {
    pub entity_id: u64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// 同步玩家游泳状态给玩家本人及同世界观看者。
///
/// Sync player swimming state to the player and same-world viewers.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct SyncPlayerSwimming {
    pub entity_id: u64,
    pub is_swimming: bool,
}

/// 同步玩家氧气值与呼吸状态给玩家本人及同世界观看者。
///
/// Sync player air supply and breathing state to the player and same-world viewers.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct SyncAirSupply {
    pub entity_id: u64,
    pub air_supply: i16,
    pub max_air: i16,
    pub is_breathing: bool,
}

/// 同步实体着火状态（`EntityFlags::ONFIRE`）给玩家本人（若为玩家）及同世界可见者。
///
/// Sync entity fire state (`EntityFlags::ONFIRE`) to self (if a player) and visible same-world viewers.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct SyncOnFire {
    pub entity_id: u64,
    pub on_fire: bool,
}

/// 同步实体冰冻强度（`EntityKeys::FREEZING_EFFECT_STRENGTH`，`0.0..=1.0`）。
///
/// Sync entity freezing strength (`EntityKeys::FREEZING_EFFECT_STRENGTH`, `0.0..=1.0`).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct SyncFreezing {
    pub entity_id: u64,
    pub strength: f32,
}

/// 通知网络层发起客户端维度切换（发送 `ChangeDimension` 并挂起区块流直到 ACK）。
///
/// Instructs the network domain to issue Bedrock `ChangeDimension` (including
/// same-visual-dimension transit bounce when `needs_transit_bounce` is true) and
/// suspend chunk streaming until client acknowledgement.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct BeginDimensionTransition {
    pub entity_id: u64,
    pub operation_id: u64,
    pub from_wire_dimension: i32,
    pub to_wire_dimension: i32,
    pub target_x: f32,
    pub target_y: f32,
    pub target_z: f32,
    pub needs_transit_bounce: bool,
    pub respawn: bool,
}

/// 通知网络层中止未完成的维度切换屏障。
///
/// Clears an in-flight network dimension transition barrier on abort or timeout.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct AbortDimensionTransition {
    pub entity_id: u64,
    pub operation_id: u64,
}

/// 通知网络层目标维度首屏区块已下发，可结束客户端维度加载画面（`PlayStatus(PLAYER_SPAWN)`）。
///
/// Notifies the network domain that destination chunks are ready so the client
/// can dismiss the dimension-change loading screen (`PlayStatus(PLAYER_SPAWN)`).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct FinishDimensionTransition {
    pub entity_id: u64,
    pub operation_id: u64,
}

/// 跨世界组 Profile 切换或游戏模式变更时同步客户端游戏模式。
///
/// Synchronizes player gamemode on cross-domain profile swap.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct SyncGamemode {
    pub entity_id: u64,
    pub gamemode: i32,
}

/// 跨维度提交后同步出生点、时间与难度（不耦合协议字节细节）。
///
/// Synchronizes world spawn position, time, and difficulty after transfer commit.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct SyncSpawnAndTime {
    pub entity_id: u64,
    pub wire_dimension: i32,
    pub spawn_x: i32,
    pub spawn_y: i32,
    pub spawn_z: i32,
    pub time: i32,
    pub difficulty: i32,
}


