//! 表现层特效 intent（容忍偶发丢失，始终为可覆盖状态）。
//!
//! Cosmetic effect intents (tolerate one miss, always overwritable state).

use std::sync::Arc;

use sc_game_macros::GameIntent;
use sc_world::manager::MinecraftWorldId;

/// 语义声音提示（协议 id 保留在 `sc_network`）。
///
/// Semantic sound cue; protocol ids stay in `sc_network`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoundCue {
    /// 方块破坏。
    ///
    /// Block break.
    BlockBreak,
    /// 方块放置。
    ///
    /// Block place.
    BlockPlace,
    /// 物品拾取。
    ///
    /// Item pickup.
    ItemPickup,
    /// 箱子打开。
    ///
    /// Chest open.
    ChestOpen,
    /// 箱子关闭。
    ///
    /// Chest close.
    ChestClose,
    /// 物品破损（工具/武器耐久耗尽）。
    ///
    /// Item break (tool or weapon ran out of durability).
    ItemBreak,
    /// 咽下一件食物后的打嗝（`random.burp`）。
    ///
    /// The burp after one swallowed food item (`random.burp`).
    ///
    /// 咀嚼本身不在这里发：`USING_ITEM` 位让客户端自己演连续进食动作与循环音，
    /// 服务端再按口补 `random.eat` 只会和它打架。
    ///
    /// Chewing is not a cue here: the `USING_ITEM` bit makes the client perform the
    /// continuous eating action and its looped sound, so per-bite `random.eat` from the
    /// server would only fight it.
    Burp,
    /// 水与熔岩混合/下界水桶蒸发嘶嘶声。
    ///
    /// Water-lava mixing / nether bucket evaporation fizz sound.
    Fizz,
    /// 用空桶装水声。
    ///
    /// Filling a bucket with water.
    BucketFillWater,
    /// 倒出水桶声。
    ///
    /// Emptying a water bucket.
    BucketEmptyWater,
    /// 用空桶装熔岩声。
    ///
    /// Filling a bucket with lava.
    BucketFillLava,
    /// 倒出熔岩桶声。
    ///
    /// Emptying a lava bucket.
    BucketEmptyLava,
    /// 打火石点火/激活地狱传送门声（`fire.ignite`）。
    ///
    /// Flint-and-steel ignite sound (`fire.ignite`).
    FlintAndSteelUse,
    /// 将末影之眼放入末地传送门框架（`block.end_portal_frame.fill`）。
    ///
    /// Inserting an Eye of Ender into an end portal frame.
    EndPortalEyePlace,
    /// 末地传送门 3x3 激活声（`block.end_portal.spawn`）。
    ///
    /// End portal 3x3 ring ignition sound.
    EndPortalSpawn,
    /// 玩家站在传送门内蓄力时的环境/触发提示音（`portal.trigger`）。
    ///
    /// Ambient portal charging cue while standing inside a portal.
    PortalTrigger,
    /// 完成传送门跨维度传送时的音效（`portal.travel`）。
    ///
    /// Sound played upon completing a portal dimension travel.
    PortalTravel,
    /// 数据驱动组件（如 `sc:use_place_block`）声明的自定义具名音效。
    ///
    /// Custom named sound declared by data-driven item/block components.
    Custom(Arc<str>),
}

impl SoundCue {
    /// 将版本包组件字符串规范化为 [`SoundCue`]：已知核心音效复用强类型变体，
    /// 其余自定义键保留为 [`SoundCue::Custom`] 并走 Bedrock `PlaySound (0x56)`。
    pub fn from_spec(name: &str) -> Self {
        match name {
            "break" => Self::BlockBreak,
            "place" => Self::BlockPlace,
            "pickup" => Self::ItemPickup,
            "random.chestopen" => Self::ChestOpen,
            "random.chestclosed" => Self::ChestClose,
            "random.break" => Self::ItemBreak,
            "random.burp" => Self::Burp,
            "fizz" => Self::Fizz,
            "bucket.fill.water" => Self::BucketFillWater,
            "bucket.empty.water" => Self::BucketEmptyWater,
            "bucket.fill.lava" => Self::BucketFillLava,
            "bucket.empty.lava" => Self::BucketEmptyLava,
            "fire.ignite" => Self::FlintAndSteelUse,
            "block.end_portal_frame.fill" => Self::EndPortalEyePlace,
            "block.end_portal.spawn" => Self::EndPortalSpawn,
            "portal.trigger" => Self::PortalTrigger,
            "portal.travel" => Self::PortalTravel,
            other => Self::Custom(Arc::from(other)),
        }
    }
}

/// 语义粒子提示。
///
/// Semantic particle cue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticleCue {
    /// 方块破坏粒子。
    ///
    /// Block-break particles.
    BlockBreak,
    /// 水火混合嘶嘶白烟粒子。
    ///
    /// Fizz smoke particles when lava meets water or water evaporates in Nether.
    Fizz,
    /// 方块被火焰烧毁时的烟（复用蒸发烟的资源 id）。
    ///
    /// Smoke when fire burns a block away (reuses the evaporation smoke id).
    Smoke,
}

/// 方块破坏进度提示阶段。
///
/// Block-break progress cue stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockBreakProgressCue {
    /// 开始破坏。
    ///
    /// Break started.
    Start,
    /// 进度更新。
    ///
    /// Progress update.
    Update,
    /// 破坏停止。
    ///
    /// Break stopped.
    Stop,
}

/// 语义声音提示；协议 id 保留在 `sc_network`。附带世界音效事件的附加数据。
///
/// Semantic sound cue; protocol ids stay in `sc_network`.
/// Extra data for level sound events.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "none")]
pub struct PlaySound {
    pub world_id: MinecraftWorldId,
    pub cue: SoundCue,
    pub data: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// 同步"正在使用物品"actor flag（`ActorFlags.USING_ITEM`）。
///
/// Sync the "using item" actor flag (`ActorFlags.USING_ITEM`).
///
/// 客户端靠这一位自己播放举食动作与**连续**咀嚼循环音（PNX 的 `setLastUseTick` /
/// `removeLastUseTick` 正是开关这一位）。因此服务端不需要按口伪造 `random.eat`。
///
/// The client renders the held-to-mouth pose and a *continuous* chewing loop from this
/// bit (PNX toggles exactly this flag in `setLastUseTick`/`removeLastUseTick`), so the
/// server must not fake per-bite `random.eat` cues.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct SyncUsingItem {
    pub entity_id: u64,
}

/// 广播一次进食咀嚼反馈（`EntityEvent::FEED`：咀嚼音效 + 食物碎屑粒子）。
///
/// Broadcasts one eating-bite feedback event (`EntityEvent::FEED`: chewing sound
/// plus food-crumb particles), matching PowerNukkitX `ActorEventHandler`.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "entity_id")]
pub struct BroadcastEntityFeed {
    pub world_id: MinecraftWorldId,
    pub entity_id: u64,
    pub data: i32,
}

/// 物品使用完成方式（协议无关枚举，网络层映射为 `CompletedUsingItemPacket` 的 `ItemUseMethod`）。
///
/// Protocol-independent item-use completion method, mapped by `sc_network` to
/// `CompletedUsingItemPacket`'s `ItemUseMethod`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemUseMethodCue {
    /// 食用/饮用完成（Bedrock `ItemUseMethod::EAT = 1`）。
    Eat,
}

/// 通知客户端本次物品持续使用已完成（`CompletedUsingItemPacket` 0x8e），
/// 参照 PowerNukkitX `Player::completeUsingItem` 结束客户端使用状态循环。
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "fact", entity = "entity_id")]
pub struct CompleteItemUse {
    pub entity_id: u64,
    pub item_runtime_id: u16,
    pub method: ItemUseMethodCue,
}


/// 播放粒子特效。
///
/// Plays a particle effect.
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "none")]
pub struct PlayParticle {
    pub world_id: MinecraftWorldId,
    pub cue: ParticleCue,
    pub data: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// 方块破坏进度提示（开始/更新/停止）。
///
/// Block-break progress cue (start/update/stop).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "none")]
pub struct BlockBreakProgress {
    pub world_id: MinecraftWorldId,
    pub cue: BlockBreakProgressCue,
    pub data: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// 方块动画动作类型（如箱子盖子开闭）。
///
/// Block animation cue (e.g. chest lid open/close).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockAnimationCue {
    /// 箱子盖子状态变更（data: 0 为关闭，1 为开启）。
    ///
    /// Chest lid state change (data: 0 for close, 1 for open).
    ChestLid,
}

/// 播放方块动作动画（例如箱子开闭盖子动画）。
///
/// Plays a block action animation (e.g. chest lid open/close).
#[derive(Clone, Debug, GameIntent)]
#[intent(reliability = "state", entity = "none")]
pub struct PlayBlockAnimation {
    pub world_id: MinecraftWorldId,
    pub cue: BlockAnimationCue,
    /// 动画数据（如箱子：0 = 关闭，1 = 打开）。
    /// Animation data (chest: 0 = closed, 1 = open).
    pub data: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
