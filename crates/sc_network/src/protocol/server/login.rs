use crate::protocol::ProtocolInfo;
use log::debug;
use sc_binary::interfaces::{Reader, Writer};
use sc_binary::{BinaryIo, ByteReader, ByteWriter};
use sc_nbt::compound::CompoundNbt;
use sc_nbt::network::BedrockNetworkNbt;
use sc_nbt::NbtValue;
use sc_nbt::SCNBTByteWriter;
use sc_network_macros::MinecraftPacket;
use sc_utils::game::experiment::ExperimentData;
use sc_utils::game::gamerules::GameRules;
use sc_utils::game::structs::server_properties::ServerProperties;
use sc_utils::world::client_data::MinecraftClientData;
use sc_utils::world::data::MinecraftWorldData;
use std::io::Error;
use std::sync::Arc;
use uuid::Uuid;

/// 玩家眼睛高度。Bedrock 玩家位置为视线高度（脚底 + 1.62）；
/// StartGame 写玩家位置时会加上该偏移。
///
/// Player eye height. Bedrock player positions are eye level (feet +
/// 1.62); the StartGame player position adds this offset on write.
const PLAYER_EYE_HEIGHT: f32 = 1.62;
// Retained wire-protocol constant; V3 movement not yet gated in this build.
#[allow(dead_code)]
const SERVER_AUTHORITATIVE_V3_MOVEMENT: i32 = 3;

/// PlayStatusPacket：登录/出生阶段状态包。
///
/// PlayStatusPacket: login/spawn phase status packet.
///
/// 状态码见 [`PlayStatus`] 的关联常量。
#[derive(Clone, Debug, BinaryIo, MinecraftPacket)]
pub struct PlayStatus {
    /// 状态码，见 [`PlayStatus`] 的 LOGIN_*/PLAYER_SPAWN 常量。
    ///
    /// Status code, see the LOGIN_*/PLAYER_SPAWN constants on
    /// [`PlayStatus`].
    pub status: u32,
}

impl PlayStatus {
    /// 登录成功。
    ///
    /// Login succeeded.
    pub const LOGIN_SUCCESS: u32 = 0;
    /// 客户端侧登录失败。
    ///
    /// Login failed on the client side.
    pub const LOGIN_FAILED_CLIENT: u32 = 1;
    /// 服务端侧登录失败。
    ///
    /// Login failed on the server side.
    pub const LOGIN_FAILED_SERVER: u32 = 2;
    /// 玩家出生。
    ///
    /// Player spawn.
    pub const PLAYER_SPAWN: u32 = 3;
    /// 租户无效导致登录失败。
    ///
    /// Login failed due to an invalid tenant.
    pub const LOGIN_FAILED_INVALID_TENANT: u32 = 4;
    /// 教育版/原版不匹配导致登录失败。
    ///
    /// Login failed due to an Edu/Vanilla mismatch.
    pub const LOGIN_FAILED_VANILLA_EDU: u32 = 5;
    /// 原版/教育版不匹配导致登录失败。
    ///
    /// Login failed due to a Vanilla/Edu mismatch.
    pub const LOGIN_FAILED_EDU_VANILLA: u32 = 6;
    /// 服务器已满导致登录失败。
    ///
    /// Login failed because the server is full.
    pub const LOGIN_FAILED_SERVER_FULL: u32 = 7;
    /// 编辑器世界到原版客户端不匹配。
    ///
    /// Editor world to vanilla client mismatch.
    pub const LOGIN_FAILED_EDITOR_TO_VANILLA_MISMATCH: u32 = 8;
    /// 原版世界到编辑器客户端不匹配。
    ///
    /// Vanilla world to editor client mismatch.
    pub const LOGIN_FAILED_VANILLA_TO_EDITOR_MISMATCH: u32 = 9;

    /// 状态码转可读名称；未知码返回 `"UNKNOWN"`。
    ///
    /// Maps a status code to a readable name; unknown codes return
    /// `"UNKNOWN"`.
    ///
    /// - `status`: 状态码
    pub fn get_string(status: u32) -> &'static str {
        match status {
            Self::LOGIN_SUCCESS => "LOGIN_SUCCESS",
            Self::LOGIN_FAILED_CLIENT => "LOGIN_FAILED_CLIENT",
            Self::LOGIN_FAILED_SERVER => "LOGIN_FAILED_SERVER",
            Self::PLAYER_SPAWN => "PLAYER_SPAWN",
            Self::LOGIN_FAILED_INVALID_TENANT => "LOGIN_FAILED_INVALID_TENANT",
            Self::LOGIN_FAILED_VANILLA_EDU => "LOGIN_FAILED_VANILLA_EDU",
            Self::LOGIN_FAILED_EDU_VANILLA => "LOGIN_FAILED_EDU_VANILLA",
            Self::LOGIN_FAILED_SERVER_FULL => "LOGIN_FAILED_SERVER_FULL",
            Self::LOGIN_FAILED_EDITOR_TO_VANILLA_MISMATCH => {
                "LOGIN_FAILED_EDITOR_TO_VANILLA_MISMATCH"
            }
            Self::LOGIN_FAILED_VANILLA_TO_EDITOR_MISMATCH => {
                "LOGIN_FAILED_VANILLA_TO_EDITOR_MISMATCH"
            }
            _ => "UNKNOWN",
        }
    }
}

/// StartGamePacket (0x0b)：登录成功后向客户端下发世界初始化数据。
///
/// StartGamePacket (0x0b): sends world initialization data to the client
/// after a successful login.
///
/// 包体包含实体 id、位置、游戏规则、实验开关、世界设置等大量字段，
/// 布局随协议版本变化。
#[derive(Clone, Debug, MinecraftPacket)]
pub struct StartGame {
    /// 玩家实体 id（同时用作 entityUniqueId 与 entityRuntimeId）。
    ///
    /// Player entity id (used as both entityUniqueId and entityRuntimeId).
    pub entity_id: u64,
    /// 玩家偏航角。
    ///
    /// Player yaw.
    pub yaw: f32,
    /// 玩家俯仰角。
    ///
    /// Player pitch.
    pub pitch: f32,
    /// 是否为编辑器世界。
    ///
    /// Whether the world is an editor world.
    pub world_editor: bool,
    /// 游戏规则集合。
    ///
    /// Game rule set.
    pub gamerules: GameRules,
    /// 服务端属性（缺失时写包失败）。
    ///
    /// Server properties (a missing value fails the write).
    pub server_properties: Option<ServerProperties>,
    /// 客户端数据（位置、游戏模式等）。
    ///
    /// Client data (position, gamemode, etc.).
    pub client_data: MinecraftClientData,
    /// 世界数据（种子、生成器、难度等）。
    ///
    /// World data (seed, generator, difficulty, etc.).
    pub world_data: MinecraftWorldData,
    /// 物品调色板（序列化后的 ItemComponent 字节）。
    ///
    /// Item palette (serialized ItemComponent bytes).
    pub item_palette: Arc<Vec<u8>>,
    /// 连接所属版本包的在线网络版本字符串（可选，缺省回退全局 `ProtocolInfo`）。
    ///
    /// Online Minecraft network version string from this player's version pack
    /// (falls back to `ProtocolInfo::global` only when omitted in legacy tests).
    pub vanilla_version: Option<String>,
    /// 是否禁用 Persona。
    ///
    /// Whether personas are disabled.
    pub disabling_personas: bool,
    /// 是否禁用自定义皮肤。
    ///
    /// Whether custom skins are disabled.
    pub disabling_custom_skins: bool,
    /// 是否静默表情聊天。
    ///
    /// Whether emote chat is muted.
    pub emote_chat_muted: bool,
    /// 是否硬核模式。
    ///
    /// Whether hardcore mode is on.
    pub is_hardcore: bool,
    /// 是否为试玩世界。
    ///
    /// Whether this is a trial world.
    pub is_trial: bool,
    /// 聊天限制等级。
    ///
    /// Chat restriction level.
    pub chat_restriction_level: i8,
    /// 是否禁用玩家交互。
    ///
    /// Whether player interactions are disabled.
    pub disable_player_interactions: bool,
    /// 世界 id 字符串。
    ///
    /// World id string.
    pub level_id: String,
    /// 高级世界模板 id。
    ///
    /// Premium world template id.
    pub premium_world_template_id: String,
    /// 服务端权威移动模式（已从线上格式移除，保留字段）。
    ///
    /// Server-authoritative movement mode (removed from the wire format;
    /// field retained).
    pub server_authoritative_movement: Option<i32>,
    /// 客户端移动预测 Rewind 历史窗口大小（tick 数，写进 `StartGame.rewindHistorySize`）。
    ///
    /// Client movement-prediction rewind history window size (ticks, serialized into `StartGame`).
    pub rewind_history_size: i32,
    /// 移动是否服务端权威。
    ///
    /// Whether movement is server-authoritative.
    pub is_movement_server_authoritative: bool,
    /// 当前 tick。
    ///
    /// Current tick.
    pub current_tick: i64,
    /// 附随机种子。
    ///
    /// Enchantment seed.
    pub enchantment_seed: i32,
    /// 多人游戏关联 id。
    ///
    /// Multiplayer correlation id.
    pub multiplayer_correlation_id: String,
    /// 是否启用物品堆叠网络管理器。
    ///
    /// Whether the item stack net manager is enabled.
    pub enable_item_stack_net_manager: bool,
    /// 玩家属性 NBT 数据。
    ///
    /// Player property NBT data.
    pub player_property_data: CompoundNbt,
    /// 是否启用客户端侧生成。
    ///
    /// Whether client-side generation is enabled.
    pub client_side_generation_enabled: bool,
    /// 方块网络 id 是否使用哈希（FNV1a）。
    ///
    /// Whether block network ids are hashed (FNV1a).
    pub block_network_ids_hashed: bool,
    /// 声音是否服务端权威。
    ///
    /// Whether sounds are server-authoritative.
    pub is_sounds_server_authoritative: bool,
    /// 服务端编辑器连接策略。
    ///
    /// Server editor connection policy.
    pub server_editor_connection_policy: i32,
    /// 编辑器世界是否允许匿名掉落物。
    ///
    /// Whether anonymous block drops are allowed in editor worlds.
    pub allow_anonymous_block_drops_in_editor_worlds: bool,
    /// 是否记录聊天日志（仅 2168 前协议存在）。
    ///
    /// Whether chat is logged (present only before protocol 2168).
    pub logging_chat: bool,
}

impl StartGame {
    /// 写入自定义方块段（当前恒为空列表）。
    ///
    /// Writes the custom blocks section (currently always an empty list).
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// 写入缓冲区失败时返回 IO 错误。
    pub fn write_custom_blocks(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        buf.write_var_u32(0)
        // custom blocks are not serialized yet (version-pack vs resource-pack split pending)
    }

    /// 写入实验列表（按服务端属性开关收集，长度为 LInt）。
    ///
    /// Writes the experiments list (collected from the server property
    /// toggles, length encoded as LInt).
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// 缺少服务端属性或写入失败时返回错误。
    pub fn write_experiments(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        let mut experiments = vec![];
        let Some(server_properties) = self.server_properties.as_ref() else {
            return Err(Error::new(
                std::io::ErrorKind::InvalidData,
                "StartGame is missing server properties",
            ));
        };

        if server_properties.experimental_data_driven_items {
            experiments.push(ExperimentData::DATA_DRIVEN_ITEMS.set_enabled(true));
        }
        if server_properties.experimental_data_driven_biomes {
            experiments.push(ExperimentData::DATA_DRIVEN_BIOMES.set_enabled(true));
        }
        if server_properties.experimental_upcoming_creator_features {
            experiments.push(ExperimentData::UPCOMING_CREATOR_FEATURES.set_enabled(true));
        }
        if server_properties.experimental_gametest {
            experiments.push(ExperimentData::GAMETEST.set_enabled(true));
        }
        if server_properties.experimental_molang_features {
            experiments.push(ExperimentData::EXPERIMENTAL_MOLOANG_FEATURE.set_enabled(true));
        }
        if server_properties.experimental_cameras {
            experiments.push(ExperimentData::CAMERAS.set_enabled(true));
        }
        // Experiments array length is LInt. A VarInt here shifts every
        // following StartGame field and disconnects the client.
        buf.write_i32_le(experiments.len() as i32)?;
        for experiment in &experiments {
            experiment.write(buf)?;
        }
        buf.write_bool(!experiments.is_empty()) // Were experiments previously toggled
    }
}

impl Writer for StartGame {
    /// 写入 StartGame 包体（含调试日志；需要全局协议信息与服务端属性）。
    ///
    /// Writes the StartGame body (with debug logging; requires global
    /// protocol info and server properties).
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// 协议信息未初始化、缺少服务端属性或写入失败时返回错误。
    fn write(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        let server_properties = self.server_properties.as_ref().ok_or_else(|| {
            Error::new(
                std::io::ErrorKind::InvalidData,
                "StartGame is missing server properties",
            )
        })?;
        // Prefer connection-scoped vanilla_version from the player's ProtocolProfile;
        // fall back to ProtocolInfo only for unit/legacy callers.
        let network_version = self
            .vanilla_version
            .clone()
            .or_else(|| ProtocolInfo::global().map(|info| info.minecraft_network_version.clone()))
            .unwrap_or_else(|| "unknown".to_string());

        debug!(
            "StartGame >> BEGIN write | entity_id={} runtime_id={} gamemode={} network_version={}",
            self.entity_id,
            self.entity_id,
            self.client_data.gamemode.to_i32(),
            network_version
        );
        debug!(
            "StartGame >> pos=({},{},{}) yaw={} pitch={} seed_hidden={}",
            self.client_data.position.x,
            self.client_data.position.y,
            self.client_data.position.z,
            self.yaw,
            self.pitch,
            server_properties.hide_seed
        );

        // === Entity IDs ===
        buf.write_var_i64(self.entity_id as i64)?; // entityUniqueId (zigzag varlong)
        buf.write_var_u64(self.entity_id)?; // entityRuntimeId (unsigned varlong)
        buf.write_var_i32(self.client_data.gamemode.to_i32())?; // playerGamemode (zigzag varint)
        buf.write_f32_le(self.client_data.position.x)?; // pos.x (LFloat)
                                                        // Player positions use eye height (feet + 1.62):
                                                        // client_data.position stores feet, so add
                                                        // the eye offset on write.
        buf.write_f32_le(self.client_data.position.y + PLAYER_EYE_HEIGHT)?; // pos.y (LFloat)
        buf.write_f32_le(self.client_data.position.z)?; // pos.z (LFloat)
        buf.write_f32_le(self.yaw)?; // yaw (LFloat)
        buf.write_f32_le(self.pitch)?; // pitch (LFloat)

        // === Level settings start ===
        let seed = if server_properties.hide_seed {
            0
        } else {
            self.world_data.world_seed
        };
        // World spawn uses the player surface position, not sanitized_spawn:
        // a SpawnY=32767 sentinel clamps to the world top and spawns the
        // client in mid-air.
        let spawn = self.client_data.position;
        let spawn_x = spawn.x.floor() as i32;
        let spawn_y = spawn.y.floor() as i32;
        let spawn_z = spawn.z.floor() as i32;
        debug!("StartGame >> seed={} dim={} gen={} wgamemode={} hardcore={} difficulty={} spawn=({},{},{})",
            seed, self.world_data.get_dimension() & 0xff, self.world_data.generator,
            self.world_data.gamemode.to_i32(), self.is_hardcore, self.world_data.difficulty.to_i32(),
            spawn_x, spawn_y, spawn_z);

        buf.write_i64_le(seed)?; // seed (LLong)
        buf.write_i16_le(0)?; // SpawnBiomeType - Default (LShort)
        buf.write_string("plains")?; // UserDefinedBiomeName
        buf.write_var_i32(self.world_data.get_dimension() & 0xff)?; // dimension
        buf.write_var_i32(self.world_data.generator)?; // generator
        buf.write_var_i32(self.world_data.gamemode.to_i32())?; // worldGamemode
        buf.write_bool(self.is_hardcore)?; // hardcore
        buf.write_var_i32(self.world_data.difficulty.to_i32())?; // difficulty
                                                                 // spawn_position is BlockCoordinates (all zigzag varint32).
        buf.write_var_i32(spawn_x)?;
        buf.write_var_i32(spawn_y)?;
        buf.write_var_i32(spawn_z)?;
        buf.write_bool(server_properties.achievements_disable)?; // hasAchievementsDisabled
        buf.write_var_i32(if self.world_editor { 1 } else { 0 })?; // editorWorldType (always varint)
        buf.write_bool(self.world_data.is_created_in_editor)?;
        buf.write_bool(self.world_data.is_exported_from_editor)?;
        buf.write_var_i32(self.world_data.daylight_cycle)?; // dayCycleStopTime (-1 = not stopped)
        buf.write_var_u32(self.world_data.edu_offer as u32)?; // eduEditionOffer (putUnsignedVarInt)
        buf.write_bool(self.world_data.edu_features_enabled)?; // hasEduFeaturesEnabled
        buf.write_string("")?; // Education Edition Product ID
        buf.write_f32_le(self.world_data.rain_level)?; // rainLevel (LFloat)
        buf.write_f32_le(self.world_data.lightning_level)?; // lightningLevel (LFloat)
        buf.write_bool(self.world_data.confirmed_platform_locked_content)?; // hasConfirmedPlatformLockedContent
        buf.write_bool(self.world_data.multiplayer_game)?;
        buf.write_bool(self.world_data.lan_broadcast)?;
        buf.write_var_i32(self.world_data.xbl_broadcast_intent)?;
        buf.write_var_i32(self.world_data.platform_broadcast_intent)?;
        buf.write_bool(self.world_data.commands_enabled)?; // commandsEnabled
        buf.write_bool(self.world_data.texture_packs_required)?; // isTexturePacksRequired

        debug!("StartGame >> game_rules_count={}", self.gamerules.len());
        buf.write_game_rules(&self.gamerules)?; // gameRules (startGame=true, INTEGER uses zigzag varint)

        self.write_experiments(buf)?; // experiments

        buf.write_bool(self.world_data.bonus_chest_enabled)?; // bonusChest
        buf.write_bool(self.world_data.start_with_map_enabled)?; // hasStartWithMapEnabled
        buf.write_var_i32(1)?; // playerPermission (zigzag varint, Member)
        buf.write_i32_le(self.world_data.server_chunk_tick_range)?;
        buf.write_bool(self.world_data.has_locked_behavior_pack)?;
        buf.write_bool(self.world_data.has_locked_resource_pack)?;
        buf.write_bool(self.world_data.is_from_locked_template)?;
        buf.write_bool(self.world_data.use_msa_gamer_tags_only)?;
        buf.write_bool(self.world_data.is_from_world_template)?;
        buf.write_bool(self.world_data.is_world_template_option_locked)?;
        buf.write_bool(self.world_data.spawn_v1_villagers)?;
        buf.write_bool(self.disabling_personas)?; // isDisablingPersonas
        buf.write_bool(self.disabling_custom_skins)?; // isDisablingCustomSkins
        buf.write_bool(self.emote_chat_muted)?; // emoteChatMuted
                                                // LevelSettings.baseGameVersion sends "*".
        buf.write_string("*")?;
        buf.write_i32_le(16)?; // Limited world width (LInt)
        buf.write_i32_le(16)?; // Limited world height (LInt)
        buf.write_bool(false)?; // Nether type
                                // EduSharedUriResource
        buf.write_string("")?; // buttonName
        buf.write_string("")?; // linkUri
        buf.write_bool(false)?; // Experimental Gameplay
        buf.write_i8(self.chat_restriction_level)?; // chatRestrictionLevel (putByte)
        buf.write_bool(self.disable_player_interactions)?;
        buf.write_var_i32(self.server_editor_connection_policy)?; // ServerEditorConnectionPolicy
        buf.write_bool(self.allow_anonymous_block_drops_in_editor_worlds)?; // AllowAnonymousBlockDropsInEditorWorlds
                                                                            // === Level settings end ===

        debug!(
            "StartGame >> levelId={} worldName={} isTrial={}",
            self.level_id, self.world_data.world_name, self.is_trial
        );
        buf.write_string(self.level_id.as_str())?;
        buf.write_string(self.world_data.world_name.as_str())?;
        buf.write_string(self.premium_world_template_id.as_str())?;
        buf.write_bool(self.is_trial)?;
        // Movement settings: rewindHistorySize (varint) +
        // serverAuthoritativeBlockBreaking (bool). The movement mode field
        // is gone from the wire format (clients assume server-authoritative).
        buf.write_var_i32(self.rewind_history_size)?; // RewindHistorySize
        buf.write_bool(true)?; // isServerAuthoritativeBlockBreaking
        buf.write_i64_le(self.current_tick)?; // currentTick (LLong)
        buf.write_var_i32(self.enchantment_seed)?; // enchantmentSeed
        buf.write_var_u32(0)?; // No custom blocks (putUnsignedVarInt)
        buf.write_string(self.multiplayer_correlation_id.as_str())?;
        buf.write_bool(self.enable_item_stack_net_manager)?;
        buf.write_string("")?; // serverEngine (EMPTY STRING - NOT minecraft version!)

        debug!("StartGame >> writing playerPropertyData NBT (empty compound)");
        buf.write_nbt::<BedrockNetworkNbt>(&NbtValue::Compound(self.player_property_data.clone()))?; // playerPropertyData (raw NBT, no length prefix)
        buf.write_i64_le(0)?; // blockRegistryChecksum (LLong)
        buf.write_uuid(&Uuid::nil())?; // worldTemplateId (raw UUID, 16 bytes LE)
        buf.write_bool(self.client_side_generation_enabled)?;
        buf.write_bool(self.block_network_ids_hashed)?; // blockIdsAreHashed
        buf.write_bool(self.is_sounds_server_authoritative)?; // isServerAuthSounds (NetworkPermissions)
                                                              // LoggingChat exists only before 2168.
        let protocol_version = crate::protocol::version::current_protocol_version();
        if protocol_version < 2168 {
            buf.write_bool(self.logging_chat)?; // LoggingChat
        }
        buf.write_bool(false)?; // serverConfigurationJoinInfo (false = no join info)
                                // ServerTelemetryData (4 strings)
        buf.write_string("")?; // serverId
        buf.write_string("")?; // scenarioId
        buf.write_string("")?; // worldId
        buf.write_string("")?; // ownerId

        let total = buf.as_slice().len();
        debug!("StartGame >> END write, total bytes={}", total);
        Ok(())
    }
}

impl Reader<StartGame> for StartGame {
    /// 不支持解码：服务端只发送 StartGame。
    ///
    /// Decoding is unsupported: the server only sends StartGame.
    ///
    /// # Errors
    /// 始终返回 [`std::io::ErrorKind::Unsupported`] 错误。
    fn read(_buf: &mut ByteReader) -> Result<StartGame, Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "StartGame decode is unsupported",
        ))
    }
}

impl Default for StartGame {
    /// 默认实现：`block_network_ids_hashed` 默认为 `true`（v2168 起广播
    /// 并使用 FNV1a 方块状态哈希，而非 version-pack 运行时 id）。
    ///
    /// Default implementation: `block_network_ids_hashed` defaults to
    /// `true` (v2168+ advertises and serializes hashed block-state IDs
    /// (FNV1a hashes), not version-pack runtime IDs).
    fn default() -> Self {
        Self {
            entity_id: 0,
            yaw: 0.0,
            pitch: 0.0,
            world_editor: false,
            gamerules: Default::default(),
            server_properties: None,
            client_data: Default::default(),
            world_data: Default::default(),
            item_palette: Arc::new(Vec::new()),
            vanilla_version: None,
            disabling_personas: false,
            disabling_custom_skins: false,
            emote_chat_muted: false,
            is_hardcore: false,
            is_trial: false,
            chat_restriction_level: 0,
            disable_player_interactions: false,
            level_id: "".to_string(),
            premium_world_template_id: "".to_string(),
            server_authoritative_movement: None,
            rewind_history_size: 40,
            is_movement_server_authoritative: false,
            current_tick: 0,
            enchantment_seed: 0,
            multiplayer_correlation_id: "".to_string(),
            enable_item_stack_net_manager: true,
            player_property_data: CompoundNbt::new(None),
            client_side_generation_enabled: false,
            // v2168 advertises and serializes hashed
            // block-state IDs (FNV1a hashes), not version-pack runtime IDs.
            block_network_ids_hashed: true,
            is_sounds_server_authoritative: false,
            server_editor_connection_policy: 0,
            allow_anonymous_block_drops_in_editor_worlds: false,
            logging_chat: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StartGame;
    use sc_binary::ByteWriter;
    use sc_utils::game::experiment::ExperimentData;
    use sc_utils::game::structs::server_properties::ServerProperties;

    #[test]
    fn experiments_use_little_endian_count() {
        let properties = ServerProperties {
            guid: 0,
            enable_snappy: false,
            xbox_auth: false,
            validate_encryption: false,
            force_gamemode: false,
            force_resource_packs: false,
            enable_version_pack_plugins: false,
            language: "zh-CN".to_string(),
            enable_hitokoto: false,
            log_file_name_format: String::new(),
            log_flush_interval_ms: 200,
            log_level: "debug".to_string(),
            server_name: String::new(),
            server_motd: String::new(),
            max_player: 0,
            game_mode: sc_utils::game::gamemode::Gamemode::Survival,
            ipv4_port: 0,
            ipv6_port: 0,
            demo_systems: false,
            experimental_data_driven_items: true,
            experimental_data_driven_biomes: false,
            experimental_upcoming_creator_features: false,
            experimental_gametest: false,
            experimental_molang_features: false,
            experimental_cameras: false,
            overworld_name: String::new(),
            the_nether_name: String::new(),
            the_end_name: String::new(),
            seed: String::new(),
            generator: String::new(),
            achievements_disable: false,
            hide_seed: false,
            view_distance: 10,
            chunks_per_tick: 128,
            spawn_threshold: 56,
            version_packs: Default::default(),
            debug_blocked_packets: Vec::new(),
        };
        let packet = StartGame {
            server_properties: Some(properties),
            ..Default::default()
        };
        let mut writer = ByteWriter::new();
        packet.write_experiments(&mut writer).unwrap();

        assert_eq!(
            writer.as_slice(),
            &[
                1,
                0,
                0,
                0,
                ExperimentData::DATA_DRIVEN_ITEMS.name.len() as u8,
                b'd',
                b'a',
                b't',
                b'a',
                b'_',
                b'd',
                b'r',
                b'i',
                b'v',
                b'e',
                b'n',
                b'_',
                b'i',
                b't',
                b'e',
                b'm',
                b's',
                1,
                1,
            ]
        );
    }

    #[test]
    fn start_game_defaults_rewind_history_size() {
        let packet = StartGame::default();
        assert_eq!(packet.rewind_history_size, 40);
    }
}
