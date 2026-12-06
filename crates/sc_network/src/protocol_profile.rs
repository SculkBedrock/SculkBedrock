//! 连接级协议视图（[`ProtocolProfile`]）与注册表（[`ProtocolProfileRegistry`]）。
//!
//! 职责边界（对齐 `AGENTS.md` 规则 6 / 规则 7 / 规则 9）：
//! - 全服仅主版本包驱动游戏逻辑（世界生成、方块状态、物品注册表、配方规则、存档与插件）；
//! - 每个已挂载且被玩家使用的协议版本对应一个只读的 `Arc<ProtocolProfile>`，持有该
//!   协议版本的版本包网络文件、独立登录包缓存、创造模式发放表，以及“主包权威 ID ↔
//!   客户端协议 ID”的双向稠密翻译器；
//! - 服务端允许接入的 `protocol_version` 集合完全由实际加载的版本包（及显式配置别名）
//!   动态决定，绝不在准入逻辑中硬编码协议白名单。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use base64::Engine;
use log::{debug, warn};
use sc_block::block_json::{
    extract_bundle_hash_summary, extract_palette_hash_summary, BlockHashSummary, BlockJsonRegistry,
    BlockJsonSnapshot,
};
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_nbt::NbtValue;
use sc_packloader::definitions::biome::component::{Climate, Tags};
use sc_packloader::definitions::biome::manager::MinecraftBiomeManager;
use sc_packloader::version_control::manager::{ProtocolPackView, VersionPackCatalog};
use sc_packloader::version_control::runtime::MinecraftRuntimeManager;
use sc_packloader::version_control::SCVersionPack;
use sc_world::block_dictionary::{air_runtime_id, BlockStateDictionary};

use crate::packet::raw_batch::packet_to_bytes;
use crate::protocol::client::transaction::{write_instance_item, ItemData};
use crate::protocol::server::creative::{CreativeContent, CreativeItem, CreativeItemGroup};
use crate::protocol::server::entity::AvailableEntityIdentifiers;
use crate::protocol::server::item::{ItemComponent, ItemComponentEntry};
use crate::protocol::server::misc::{potion_damage, CraftingData};
use crate::protocol::server::world::{BiomeDefinition, BiomeDefinitionList};
use crate::protocol::version::with_protocol_codec_context;

/// 物品出站翻译条目：客户端线格式 `runtime_id` 与默认 `block_runtime_id`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientItemMapping {
    pub runtime_id: u16,
    pub block_runtime_id: u32,
}

/// 物品 ID 双向稠密翻译器（主包权威 `ItemRegistry` ↔ 玩家协议 `runtime.json`）。
#[derive(Clone, Debug)]
pub struct ItemIdTranslator {
    is_identity: bool,
    fallback: ClientItemMapping,
    /// 以下标为权威 `runtime_id` 的稠密出站表。
    canonical_to_client: Vec<Option<ClientItemMapping>>,
    /// 入站客户端 `runtime_id` → 权威 `runtime_id`。
    client_to_canonical: HashMap<u16, u16>,
    missing_count: usize,
}

impl Default for ItemIdTranslator {
    fn default() -> Self {
        Self::identity()
    }
}

impl ItemIdTranslator {
    /// 构建零开销恒等映射（主版本包连接使用）。
    pub fn identity() -> Self {
        Self {
            is_identity: true,
            fallback: ClientItemMapping {
                runtime_id: 0,
                block_runtime_id: 0,
            },
            canonical_to_client: Vec::new(),
            client_to_canonical: HashMap::new(),
            missing_count: 0,
        }
    }

    /// 根据权威 `ItemRegistry` 与目标协议的 `MinecraftRuntimeManager` + 默认方块哈希构建双向表。
    pub fn build(
        canonical_items: &sc_item::ItemRegistry,
        client_runtime: &MinecraftRuntimeManager,
        client_block_defaults: &HashMap<Box<str>, u32>,
        is_primary: bool,
        pack_label: &str,
    ) -> Self {
        if is_primary {
            return Self::identity();
        }

        let canonical_defs = canonical_items.all_definitions();
        if canonical_defs.is_empty() {
            return Self::identity();
        }

        let max_id = canonical_defs
            .iter()
            .map(|d| d.runtime_id as usize)
            .max()
            .unwrap_or(0);
        let mut canonical_to_client = vec![None; max_id + 1];
        let mut client_to_canonical = HashMap::with_capacity(canonical_defs.len());
        let mut all_identity = true;
        let mut missing_names = Vec::new();

        for def in &canonical_defs {
            let canonical_id = def.runtime_id;
            let canonical_block = def.default_block_runtime_id.unwrap_or(0);
            if let Some(raw_client_id) = client_runtime.get_runtime_id(&def.name) {
                let client_id = raw_client_id as u16;
                if client_id == 0 {
                    continue;
                }
                let client_block = client_block_defaults
                    .get(def.name.as_ref())
                    .copied()
                    .unwrap_or(if client_block_defaults.is_empty() {
                        canonical_block
                    } else {
                        0
                    });
                if client_id != canonical_id || client_block != canonical_block {
                    all_identity = false;
                }
                canonical_to_client[canonical_id as usize] = Some(ClientItemMapping {
                    runtime_id: client_id,
                    block_runtime_id: client_block,
                });
                client_to_canonical.entry(client_id).or_insert(canonical_id);
            } else {
                all_identity = false;
                if missing_names.len() < 8 {
                    missing_names.push(def.name.to_string());
                }
            }
        }

        let missing_count = canonical_defs
            .iter()
            .filter(|def| canonical_to_client[def.runtime_id as usize].is_none())
            .count();

        if all_identity && missing_count == 0 {
            return Self::identity();
        }

        // 选择显式回退物品：优先 minecraft:info_update，否则取客户端包首个有效非零物品。
        let fallback = client_runtime
            .get_runtime_id("minecraft:info_update")
            .filter(|&id| id != 0)
            .map(|id| {
                let block = client_block_defaults
                    .get("minecraft:info_update")
                    .copied()
                    .unwrap_or(0);
                ClientItemMapping {
                    runtime_id: id as u16,
                    block_runtime_id: block,
                }
            })
            .or_else(|| {
                client_runtime
                    .runtime_entries()
                    .into_iter()
                    .find(|(_, id)| *id != 0)
                    .map(|(name, id)| ClientItemMapping {
                        runtime_id: id as u16,
                        block_runtime_id: client_block_defaults
                            .get(name.as_str())
                            .copied()
                            .unwrap_or(0),
                    })
            })
            .unwrap_or(ClientItemMapping {
                runtime_id: 0,
                block_runtime_id: 0,
            });

        if missing_count > 0 {
            warn!(
                "ProtocolProfile({pack_label}) >> {missing_count} canonical items absent from target runtime table (fallback_id={}, sample={missing_names:?})",
                fallback.runtime_id
            );
        }

        Self {
            is_identity: false,
            fallback,
            canonical_to_client,
            client_to_canonical,
            missing_count,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        self.is_identity
    }

    pub fn missing_count(&self) -> usize {
        self.missing_count
    }

    /// 主包权威 `runtime_id` → 客户端协议 `(runtime_id, default_block_runtime_id)`。
    #[inline]
    pub fn outbound_or_fallback(&self, canonical_runtime_id: u16) -> ClientItemMapping {
        if canonical_runtime_id == 0 {
            return ClientItemMapping {
                runtime_id: 0,
                block_runtime_id: 0,
            };
        }
        if self.is_identity {
            return ClientItemMapping {
                runtime_id: canonical_runtime_id,
                block_runtime_id: 0,
            };
        }
        self.canonical_to_client
            .get(canonical_runtime_id as usize)
            .copied()
            .flatten()
            .unwrap_or(self.fallback)
    }

    /// 就地把准备下发的 [`ItemData`] 翻译为客户端协议 ID。
    pub fn translate_item_data_outbound(&self, item: &mut ItemData, blocks: &BlockIdTranslator) {
        if item.is_empty() {
            return;
        }
        if !self.is_identity {
            let mapped = self.outbound_or_fallback(item.runtime_id);
            item.runtime_id = mapped.runtime_id;
            if item.block_runtime_id != 0 {
                let translated_block = blocks.outbound(item.block_runtime_id);
                item.block_runtime_id = if translated_block != 0 {
                    translated_block
                } else {
                    mapped.block_runtime_id
                };
            } else {
                item.block_runtime_id = mapped.block_runtime_id;
            }
        } else if item.block_runtime_id != 0 && !blocks.is_identity() {
            item.block_runtime_id = blocks.outbound(item.block_runtime_id);
        }
    }

    /// 客户端入站物品 ID → 主包权威 `runtime_id`（客户端传来的未知伪造 ID 返回 `None`）。
    #[inline]
    pub fn inbound_runtime_id(&self, client_runtime_id: u16) -> Option<u16> {
        if client_runtime_id == 0 {
            return Some(0);
        }
        if self.is_identity {
            return Some(client_runtime_id);
        }
        self.client_to_canonical.get(&client_runtime_id).copied()
    }
}

/// 方块状态哈希出站翻译器（同态 FNV1a 哈希跨版本天然一致，仅对缺失/差异状态做稀疏重映射）。
#[derive(Clone, Debug)]
pub struct BlockIdTranslator {
    is_identity: bool,
    fallback_hash: u32,
    remaps: HashMap<u32, u32>,
}

impl Default for BlockIdTranslator {
    fn default() -> Self {
        Self::identity()
    }
}

impl BlockIdTranslator {
    pub fn identity() -> Self {
        Self {
            is_identity: true,
            fallback_hash: air_runtime_id(),
            remaps: HashMap::new(),
        }
    }

    pub fn build(
        primary_snapshot: Option<&BlockJsonSnapshot>,
        dictionary: &BlockStateDictionary,
        client_blocks: Option<&BlockHashSummary>,
        is_primary: bool,
        pack_label: &str,
    ) -> Self {
        if is_primary {
            return Self::identity();
        }
        let Some(client_blocks) = client_blocks else {
            return Self::identity();
        };
        if client_blocks.valid_hashes.is_empty() {
            return Self::identity();
        }

        let air = air_runtime_id();
        let fallback_hash = client_blocks
            .default_hashes
            .get("minecraft:info_update")
            .copied()
            .or_else(|| client_blocks.default_hashes.get("minecraft:air").copied())
            .unwrap_or(air);

        let mut remaps = HashMap::new();
        let mut missing_sample = Vec::new();

        if let Some(snapshot) = primary_snapshot {
            for state in &snapshot.states {
                if state.hash == air || client_blocks.valid_hashes.contains(&state.hash) {
                    continue;
                }
                let ident = snapshot
                    .types
                    .get(state.type_id as usize)
                    .map(|ty| ty.identifier.as_ref())
                    .unwrap_or("");
                let target = client_blocks
                    .default_hashes
                    .get(ident)
                    .copied()
                    .unwrap_or(fallback_hash);
                if missing_sample.len() < 8 && !missing_sample.iter().any(|n: &String| n == ident)
                {
                    missing_sample.push(ident.to_string());
                }
                remaps.insert(state.hash, target);
            }
        } else {
            for (hash, entry) in dictionary.all_state_entries() {
                if hash == air || client_blocks.valid_hashes.contains(&hash) {
                    continue;
                }
                let target = client_blocks
                    .default_hashes
                    .get(entry.name.as_str())
                    .copied()
                    .unwrap_or(fallback_hash);
                if missing_sample.len() < 8
                    && !missing_sample.iter().any(|n: &String| n == &entry.name)
                {
                    missing_sample.push(entry.name.clone());
                }
                remaps.insert(hash, target);
            }
        }

        if remaps.is_empty() {
            return Self::identity();
        }

        warn!(
            "ProtocolProfile({pack_label}) >> {} block states absent from target block table (fallback_hash={fallback_hash:#x}, sample={missing_sample:?})",
            remaps.len()
        );

        Self {
            is_identity: false,
            fallback_hash,
            remaps,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        self.is_identity
    }

    pub fn fallback_hash(&self) -> u32 {
        self.fallback_hash
    }

    pub fn remap_count(&self) -> usize {
        self.remaps.len()
    }

    #[inline]
    pub fn outbound(&self, canonical_hash: u32) -> u32 {
        if self.is_identity {
            return canonical_hash;
        }
        self.remaps
            .get(&canonical_hash)
            .copied()
            .unwrap_or(canonical_hash)
    }
}

/// 生物群系网络 ID 出站翻译器（主包 `biome_id` → 玩家版本包 `biome_id`）。
#[derive(Clone, Debug)]
pub struct BiomeIdTranslator {
    is_identity: bool,
    fallback_biome_id: i16,
    /// `0..N` 稠密表，O(1) 索引。
    dense: Vec<Option<i16>>,
    overflow: HashMap<i16, i16>,
}

impl Default for BiomeIdTranslator {
    fn default() -> Self {
        Self::identity()
    }
}

impl BiomeIdTranslator {
    pub fn identity() -> Self {
        Self {
            is_identity: true,
            fallback_biome_id: 1,
            dense: Vec::new(),
            overflow: HashMap::new(),
        }
    }

    pub fn build(
        canonical_biomes: &MinecraftBiomeManager,
        client_biomes: &MinecraftBiomeManager,
        is_primary: bool,
        pack_label: &str,
    ) -> Self {
        if is_primary {
            return Self::identity();
        }
        let entries = canonical_biomes.id_entries();
        if entries.is_empty() || client_biomes.id_entries().is_empty() {
            return Self::identity();
        }

        let fallback_biome_id = client_biomes
            .biome_id("minecraft:plains")
            .or_else(|| client_biomes.biome_id("plains"))
            .unwrap_or(1);

        let max_id = entries
            .iter()
            .filter_map(|(_, id)| usize::try_from(*id).ok())
            .max()
            .unwrap_or(0)
            .min(4096);
        let mut dense = vec![None; max_id + 1];
        let mut overflow = HashMap::new();
        let mut all_identity = true;
        let mut missing = Vec::new();

        for (ident, canonical_id) in entries {
            let mapped = if let Some(client_id) = client_biomes.biome_id(ident) {
                client_id
            } else {
                all_identity = false;
                if missing.len() < 8 {
                    missing.push(ident.to_string());
                }
                fallback_biome_id
            };
            if mapped != canonical_id {
                all_identity = false;
            }
            if canonical_id >= 0 && (canonical_id as usize) < dense.len() {
                dense[canonical_id as usize] = Some(mapped);
            } else {
                overflow.insert(canonical_id, mapped);
            }
        }

        if all_identity {
            return Self::identity();
        }
        if !missing.is_empty() {
            warn!(
                "ProtocolProfile({pack_label}) >> {} canonical biomes absent from target biome_ids (fallback={fallback_biome_id}, sample={missing:?})",
                missing.len()
            );
        }

        Self {
            is_identity: false,
            fallback_biome_id,
            dense,
            overflow,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        self.is_identity
    }

    #[inline]
    pub fn outbound(&self, canonical_biome_id: i16) -> i16 {
        if self.is_identity {
            return canonical_biome_id;
        }
        if canonical_biome_id >= 0 {
            if let Some(Some(id)) = self.dense.get(canonical_biome_id as usize).copied() {
                return id;
            }
        }
        self.overflow
            .get(&canonical_biome_id)
            .copied()
            .unwrap_or(self.fallback_biome_id)
    }
}

/// 单个协议版本的完整网络视图与缓存（`SCLoad` 构建完成后完全只读，跨连接零拷贝共享）。
pub struct ProtocolProfile {
    /// 客户端/版本包声明的协议号。
    pub protocol_version: u32,
    /// 该版本包用于线格式编解码的版本号（通常等于 `protocol_version`，可由清单 `codec_protocol_version` 覆盖）。
    pub codec_protocol_version: u32,
    /// 版本包声明的在线游戏版本字符串（用于 StartGame / MOTD）。
    pub minecraft_network_version: String,
    /// 来源版本包标签。
    pub pack_label: String,
    /// 是否为主版本包。
    pub is_primary: bool,
    /// 该版本包内 `minecraft:shield` 的运行时 ID（缺省 `u16::MAX`）。
    pub shield_runtime_id: u16,

    /// 该版本包对应的运行时表 / 创造表 / 实体标识。
    pub runtime_manager: Arc<MinecraftRuntimeManager>,
    /// 该版本包对应的生物群系管理器。
    pub biome_manager: Arc<MinecraftBiomeManager>,
    /// StartGame 使用的 `item_palette` 字节。
    pub item_palette: Arc<Vec<u8>>,
    /// `AvailableEntityIdentifiers` 原始 NBT。
    pub entity_nbt: Option<Arc<NbtValue>>,
    /// 该版本包各独立方块的默认状态 FNV1a 哈希（供创造/合成编码使用）。
    pub client_block_defaults: Arc<HashMap<Box<str>, u32>>,

    pub item_translator: ItemIdTranslator,
    pub block_translator: BlockIdTranslator,
    pub biome_translator: BiomeIdTranslator,

    cached_item_component: OnceLock<Arc<Vec<u8>>>,
    cached_entity_identifiers: OnceLock<Arc<Vec<u8>>>,
    cached_biome_definitions: OnceLock<Arc<Vec<u8>>>,
    cached_creative: OnceLock<(Arc<Vec<u8>>, Arc<sc_item::CreativeGrantTable>)>,
    cached_crafting_data: OnceLock<Arc<CraftingData>>,
}

impl ProtocolProfile {
    /// 在本协议的编解码上下文（`codec_protocol_version` + `shield_runtime_id`）内执行同步闭包。
    #[inline]
    pub fn with_codec<R>(&self, f: impl FnOnce() -> R) -> R {
        with_protocol_codec_context(
            self.codec_protocol_version,
            (self.shield_runtime_id != u16::MAX).then_some(self.shield_runtime_id),
            f,
        )
    }

    /// 获取或构建本协议对应的 `ItemComponent` 预序列化字节。
    pub fn item_component_bytes(&self) -> Arc<Vec<u8>> {
        self.cached_item_component
            .get_or_init(|| {
                let bytes = self.with_codec(|| {
                    packet_to_bytes(build_item_component(&self.runtime_manager))
                        .unwrap_or_default()
                });
                Arc::new(bytes)
            })
            .clone()
    }

    /// 获取或构建本协议对应的 `AvailableEntityIdentifiers` 预序列化字节。
    pub fn entity_identifiers_bytes(&self) -> Option<Arc<Vec<u8>>> {
        let nbt = self.entity_nbt.as_ref()?;
        Some(
            self.cached_entity_identifiers
                .get_or_init(|| {
                    let bytes = self.with_codec(|| {
                        packet_to_bytes(AvailableEntityIdentifiers { nbt: nbt.clone() })
                            .unwrap_or_default()
                    });
                    Arc::new(bytes)
                })
                .clone(),
        )
    }

    /// 获取或构建本协议对应的 `BiomeDefinitionList` 预序列化字节。
    pub fn biome_definition_bytes(&self) -> Arc<Vec<u8>> {
        self.cached_biome_definitions
            .get_or_init(|| {
                let bytes = self.with_codec(|| {
                    packet_to_bytes(build_biome_definition_list_from_manager(
                        &self.biome_manager,
                    ))
                    .unwrap_or_default()
                });
                Arc::new(bytes)
            })
            .clone()
    }

    /// 获取或构建本协议独立的 `(CreativeContent 预序列化字节, 权威物品发放表)`。
    pub fn creative_content_and_grants(
        &self,
        canonical_items: Option<&sc_item::ItemRegistry>,
    ) -> (Arc<Vec<u8>>, Arc<sc_item::CreativeGrantTable>) {
        self.cached_creative
            .get_or_init(|| {
                let (packet, grants) = self.with_codec(|| {
                    build_creative_content_for_profile(
                        canonical_items,
                        &self.runtime_manager,
                        &self.client_block_defaults,
                        self.is_primary,
                    )
                });
                let bytes = self
                    .with_codec(|| packet_to_bytes(packet).unwrap_or_default());
                (Arc::new(bytes), Arc::new(grants))
            })
            .clone()
    }

    /// 供 `CraftCreative` 入站翻译查表使用；若尚未构造则立即用 `canonical_items` 初始化。
    pub fn creative_grants(
        &self,
        canonical_items: Option<&sc_item::ItemRegistry>,
    ) -> Arc<sc_item::CreativeGrantTable> {
        self.creative_content_and_grants(canonical_items).1
    }

    /// 获取或构建从主包权威配方快照投影到本协议物品网络 ID 的 `CraftingData`。
    pub fn crafting_data_for_world(&self, world: &World) -> CraftingData {
        self.cached_crafting_data
            .get_or_init(|| Arc::new(build_crafting_data_for_profile(world, self)))
            .as_ref()
            .clone()
    }

    /// 翻译单个服务器权威 [`sc_item::ItemStack`] 为本协议线上 [`ItemData`]。
    pub fn stack_to_client_item_data(&self, stack: sc_item::ItemStack) -> ItemData {
        let mut data = raw_stack_to_item_data(stack);
        self.item_translator
            .translate_item_data_outbound(&mut data, &self.block_translator);
        data
    }

    /// 翻译一个已构造的权威 `ItemData` 为本协议线上 ID。
    pub fn translate_item_data_outbound(&self, item: &mut ItemData) {
        self.item_translator
            .translate_item_data_outbound(item, &self.block_translator);
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        protocol_version: u32,
        is_primary: bool,
        runtime_manager: Arc<MinecraftRuntimeManager>,
        client_block_defaults: HashMap<Box<str>, u32>,
        item_translator: ItemIdTranslator,
        block_translator: BlockIdTranslator,
    ) -> Self {
        Self {
            protocol_version,
            codec_protocol_version: protocol_version,
            minecraft_network_version: format!("test-{protocol_version}"),
            pack_label: format!("test-pack-{protocol_version}"),
            is_primary,
            shield_runtime_id: u16::MAX,
            runtime_manager,
            biome_manager: Arc::new(MinecraftBiomeManager::new()),
            item_palette: Arc::new(Vec::new()),
            entity_nbt: None,
            client_block_defaults: Arc::new(client_block_defaults),
            item_translator,
            block_translator,
            biome_translator: BiomeIdTranslator::identity(),
            cached_item_component: OnceLock::new(),
            cached_entity_identifiers: OnceLock::new(),
            cached_biome_definitions: OnceLock::new(),
            cached_creative: OnceLock::new(),
            cached_crafting_data: OnceLock::new(),
        }
    }
}

/// 进程级不可变协议档案注册表（ECS 资源）：按动态加载的版本包驱动，不硬编码协议版本列表。
#[derive(Resource, Clone)]
pub struct ProtocolProfileRegistry {
    profiles: Arc<HashMap<u32, Arc<ProtocolProfile>>>,
    aliases: Arc<BTreeMap<u32, u32>>,
    active_protocols: Arc<Vec<u32>>,
    primary_protocol: u32,
    motd_protocol: u32,
}

impl ProtocolProfileRegistry {
    /// 由已构建好的 profile 集合创建注册表（公开给集成测试与构建流程复用）。
    pub fn from_parts(
        profiles: HashMap<u32, Arc<ProtocolProfile>>,
        aliases: BTreeMap<u32, u32>,
        primary_protocol: u32,
        motd_protocol: u32,
    ) -> Self {
        let mut active: Vec<u32> = profiles.keys().copied().collect();
        for &alias_pv in aliases.keys() {
            if !active.contains(&alias_pv) {
                active.push(alias_pv);
            }
        }
        active.sort_unstable();
        active.dedup();
        Self {
            profiles: Arc::new(profiles),
            aliases: Arc::new(aliases),
            active_protocols: Arc::new(active),
            primary_protocol,
            motd_protocol,
        }
    }

    /// 从 World 中主版本包 + `VersionPackCatalog` + 权威编译注册表构建全部 `ProtocolProfile`。
    pub fn build_from_world(world: &World) -> Option<Self> {
        let version_pack = world.get_resource::<SCVersionPack>()?;
        let catalog = world.get_resource::<VersionPackCatalog>();
        let primary_runtime = world
            .get_resource::<MinecraftRuntimeManager>()
            .map(|r| Arc::new((*r).clone()))
            .unwrap_or_else(|| Arc::new(MinecraftRuntimeManager::new(Vec::new())));
        let primary_biomes = world
            .get_resource::<MinecraftBiomeManager>()
            .map(|b| Arc::new((*b).clone()))
            .unwrap_or_else(|| Arc::new(MinecraftBiomeManager::new()));
        let canonical_items = world.get_resource::<sc_item::ItemRegistry>().map(|r| (*r).clone());
        let primary_snapshot = world
            .get_resource::<BlockJsonRegistry>()
            .and_then(|reg| reg.get());
        let dictionary = BlockStateDictionary::global();

        let primary_manifest = &version_pack.manifest;
        let primary_protocol = primary_manifest.protocol_version;
        let primary_label = catalog
            .as_ref()
            .map(|c| c.primary_pack_label.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| primary_manifest.name.clone());

        let mut primary_block_defaults: HashMap<Box<str>, u32> = HashMap::new();
        if let Some(items) = canonical_items.as_ref() {
            for def in items.all_definitions() {
                if let Some(bh) = def.default_block_runtime_id {
                    primary_block_defaults.insert(Box::from(def.name.as_ref()), bh);
                }
            }
        }
        let primary_block_defaults = Arc::new(primary_block_defaults);
        let primary_shield = primary_runtime
            .get_runtime_id("minecraft:shield")
            .filter(|&id| id != 0)
            .map(|id| id as u16)
            .unwrap_or(u16::MAX);
        let primary_palette = primary_runtime
            .get_palette()
            .unwrap_or_else(|| Arc::new(Vec::new()));
        let primary_entity_nbt = primary_runtime.get_entity_network_nbt();

        let primary_declared = catalog
            .as_ref()
            .map(|c| c.primary_declared_protocols.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| primary_manifest.declared_protocols());

        let mut profiles: HashMap<u32, Arc<ProtocolProfile>> = HashMap::new();
        let primary_profile = Arc::new(ProtocolProfile {
            protocol_version: primary_protocol,
            codec_protocol_version: primary_manifest.codec_protocol(),
            minecraft_network_version: primary_manifest.network_version().to_string(),
            pack_label: primary_label.clone(),
            is_primary: true,
            shield_runtime_id: primary_shield,
            runtime_manager: Arc::clone(&primary_runtime),
            biome_manager: Arc::clone(&primary_biomes),
            item_palette: Arc::clone(&primary_palette),
            entity_nbt: primary_entity_nbt.clone(),
            client_block_defaults: Arc::clone(&primary_block_defaults),
            item_translator: ItemIdTranslator::identity(),
            block_translator: BlockIdTranslator::identity(),
            biome_translator: BiomeIdTranslator::identity(),
            cached_item_component: OnceLock::new(),
            cached_entity_identifiers: OnceLock::new(),
            cached_biome_definitions: OnceLock::new(),
            cached_creative: OnceLock::new(),
            cached_crafting_data: OnceLock::new(),
        });
        profiles.insert(primary_protocol, Arc::clone(&primary_profile));
        for pv in primary_declared {
            profiles.entry(pv).or_insert_with(|| Arc::clone(&primary_profile));
        }

        if let Some(catalog) = catalog.as_ref() {
            for aux in &catalog.auxiliary_packs {
                let aux_pv = aux.manifest.protocol_version;
                let aux_block_summary = Self::extract_aux_block_summary(aux);
                let aux_block_defaults = Arc::new(
                    aux_block_summary
                        .as_ref()
                        .map(|s| s.default_hashes.clone())
                        .unwrap_or_default(),
                );
                let item_translator = canonical_items
                    .as_ref()
                    .map(|canon| {
                        ItemIdTranslator::build(
                            canon,
                            &aux.runtime_manager,
                            &aux_block_defaults,
                            false,
                            &aux.pack_label,
                        )
                    })
                    .unwrap_or_else(ItemIdTranslator::identity);
                let block_translator = BlockIdTranslator::build(
                    primary_snapshot.as_deref(),
                    dictionary,
                    aux_block_summary.as_ref(),
                    false,
                    &aux.pack_label,
                );
                let biome_translator = BiomeIdTranslator::build(
                    &primary_biomes,
                    &aux.biome_manager,
                    false,
                    &aux.pack_label,
                );
                let shield_id = aux
                    .runtime_manager
                    .get_runtime_id("minecraft:shield")
                    .filter(|&id| id != 0)
                    .map(|id| id as u16)
                    .unwrap_or(u16::MAX);
                let aux_palette = aux
                    .runtime_manager
                    .get_palette()
                    .unwrap_or_else(|| Arc::new(Vec::new()));
                let aux_entity_nbt = aux.runtime_manager.get_entity_network_nbt();

                let aux_profile = Arc::new(ProtocolProfile {
                    protocol_version: aux_pv,
                    codec_protocol_version: aux.manifest.codec_protocol(),
                    minecraft_network_version: aux.manifest.network_version().to_string(),
                    pack_label: aux.pack_label.clone(),
                    is_primary: false,
                    shield_runtime_id: shield_id,
                    runtime_manager: Arc::clone(&aux.runtime_manager),
                    biome_manager: Arc::clone(&aux.biome_manager),
                    item_palette: aux_palette,
                    entity_nbt: aux_entity_nbt,
                    client_block_defaults: aux_block_defaults,
                    item_translator,
                    block_translator,
                    biome_translator,
                    cached_item_component: OnceLock::new(),
                    cached_entity_identifiers: OnceLock::new(),
                    cached_biome_definitions: OnceLock::new(),
                    cached_creative: OnceLock::new(),
                    cached_crafting_data: OnceLock::new(),
                });

                for pv in aux.manifest.declared_protocols() {
                    profiles.insert(pv, Arc::clone(&aux_profile));
                }
            }
        }

        let aliases = catalog
            .as_ref()
            .map(|c| c.protocol_aliases.clone())
            .unwrap_or_default();
        let motd_protocol = catalog
            .as_ref()
            .map(|c| c.motd_protocol)
            .filter(|&pv| pv > 0)
            .unwrap_or(primary_protocol);

        Some(Self::from_parts(
            profiles,
            aliases,
            primary_protocol,
            motd_protocol,
        ))
    }

    fn extract_aux_block_summary(aux: &ProtocolPackView) -> Option<BlockHashSummary> {
        if let Some(bundle) = aux.block_json_bundle.as_ref() {
            return Some(extract_bundle_hash_summary(bundle));
        }
        if !aux.block_json_declared {
            if let Some(bytes) = aux.block_palette.as_deref() {
                match extract_palette_hash_summary(bytes) {
                    Ok(summary) => return Some(summary),
                    Err(err) => warn!(
                        "ProtocolProfile({}) >> failed to parse legacy block_palette.nbt: {err}",
                        aux.pack_label
                    ),
                }
            }
        }
        None
    }

    /// 查找客户端 `protocol_version` 对应的 [`ProtocolProfile`]（先精确匹配，再查显式别名）。
    pub fn resolve(&self, client_protocol: u32) -> Option<Arc<ProtocolProfile>> {
        if let Some(direct) = self.profiles.get(&client_protocol) {
            return Some(Arc::clone(direct));
        }
        let target = self.aliases.get(&client_protocol).copied()?;
        self.profiles.get(&target).cloned()
    }

    #[inline]
    pub fn get(&self, client_protocol: u32) -> Option<Arc<ProtocolProfile>> {
        self.resolve(client_protocol)
    }

    pub fn active_protocols(&self) -> &[u32] {
        &self.active_protocols
    }

    pub fn min_active_protocol(&self) -> Option<u32> {
        self.active_protocols.first().copied()
    }

    pub fn max_active_protocol(&self) -> Option<u32> {
        self.active_protocols.last().copied()
    }

    pub fn primary_protocol(&self) -> u32 {
        self.primary_protocol
    }

    pub fn primary_profile(&self) -> Option<Arc<ProtocolProfile>> {
        self.profiles.get(&self.primary_protocol).cloned()
    }

    pub fn motd_protocol(&self) -> u32 {
        self.motd_protocol
    }

    pub fn motd_profile(&self) -> Option<Arc<ProtocolProfile>> {
        self.resolve(self.motd_protocol)
            .or_else(|| self.primary_profile())
    }
}

/// 原始服务端 `ItemStack` 转默认 `ItemData`（未经协议映射，供主包或随后出站翻译使用）。
pub(crate) fn raw_stack_to_item_data(stack: sc_item::ItemStack) -> ItemData {
    let user_data = if let Some(tag) = stack.tag.as_ref() {
        Some(crate::protocol::client::transaction::build_compound_user_data(tag, stack.damage))
    } else if stack.damage > 0 {
        Some(crate::protocol::client::transaction::build_damage_user_data(stack.damage))
    } else {
        None
    };
    ItemData {
        runtime_id: stack.runtime_id,
        count: stack.count,
        damage: stack.damage,
        has_net_id: false,
        net_id: 0,
        block_runtime_id: stack.block_runtime_id,
        user_data,
    }
}

/// 由指定版本的 [`MinecraftRuntimeManager`] 构造 Bedrock `ItemComponent` 包。
pub(crate) fn build_item_component(runtime_manager: &MinecraftRuntimeManager) -> ItemComponent {
    let entries = runtime_manager
        .runtime_entries()
        .into_iter()
        .map(|(name, runtime_id)| {
            let data = runtime_manager
                .get_item_spawner_by_ident(&name)
                .map(|item| item.to_network_component_tag())
                .unwrap_or_else(|| sc_nbt::compound::CompoundNbt::new(None));
            let is_component_based = !data.is_empty();

            ItemComponentEntry {
                version: runtime_manager.get_item_version(&name).unwrap_or(0),
                name,
                runtime_id: runtime_id as u16,
                is_component_based,
                data,
            }
        })
        .collect();

    let mut packet = ItemComponent::new();
    packet.set_entries(entries);
    packet
}

/// 由指定版本的 [`MinecraftBiomeManager`] 构造 `BiomeDefinitionList` 包。
pub(crate) fn build_biome_definition_list_from_manager(
    manager: &MinecraftBiomeManager,
) -> BiomeDefinitionList {
    let biome_nbt = manager.get_nbt().and_then(NbtValue::as_compound);
    let mut biomes = manager.iter().collect::<Vec<_>>();
    biomes.sort_by(|a, b| {
        let a_id = manager
            .biome_id(&a.description.identifier)
            .unwrap_or(i16::MAX);
        let b_id = manager
            .biome_id(&b.description.identifier)
            .unwrap_or(i16::MAX);
        a_id.cmp(&b_id)
            .then_with(|| a.description.identifier.cmp(&b.description.identifier))
    });

    let mut definitions = Vec::with_capacity(biomes.len());
    let mut unmapped = 0usize;
    for biome in biomes {
        let mut temperature = 0.5f32;
        let mut downfall = 0.5f32;
        let mut foliage_snow = 0.0f32;
        let mut tags = Vec::new();

        if let Some(components) = biome.components.as_ref() {
            if let Some(climate) = components.get::<Climate>() {
                temperature = climate.temperature.unwrap_or(0.5);
                downfall = climate.downfall.unwrap_or(0.5);
                foliage_snow = climate
                    .snow_accumulation
                    .as_ref()
                    .and_then(|values| values.iter().copied().reduce(f32::max))
                    .unwrap_or(0.0);
            }
            if let Some(component_tags) = components.get::<Tags>() {
                tags.extend(component_tags.tags.iter().cloned());
            }
        }

        let biome_id = manager
            .biome_id(&biome.description.identifier)
            .unwrap_or(-1);
        if biome_id < 0 {
            unmapped += 1;
        }
        definitions.push(BiomeDefinition {
            name: biome.description.identifier.clone(),
            name_index: None,
            id: biome_id,
            temperature,
            downfall,
            foliage_snow,
            depth: 0.0,
            scale: 0.0,
            map_water_color: 0xff3f76e4u32 as i32,
            is_rain: downfall > 0.0,
            tag_indices: Vec::new(),
            tags,
            chunk_gen_data: biome_nbt
                .and_then(|all| all.get(&biome.description.identifier))
                .and_then(NbtValue::as_compound)
                .cloned(),
        });
    }
    if unmapped > 0 {
        debug!(
            "BiomeDefinitionList: {} / {} biomes unmapped in biome_ids",
            unmapped,
            definitions.len()
        );
    }

    BiomeDefinitionList::from_definitions(definitions)
}

/// 按玩家所属 [`ProtocolProfile`] 构建 `CreativeContent` 包与指向主包权威 `ItemStack` 的 `CreativeGrantTable`。
///
/// - 分组名称、类别、排列顺序与客户端线格式 `runtime_id` / `block_runtime_id` 取自目标版本包；
/// - 若提供了主包权威 `canonical_items`，仅保留主包玩法认可的物品，并在 `grants` 中写入
///   主包权威的 `ItemStack` 模板（多协议并存时不同版本玩家不会串台或互相覆盖）。
pub(crate) fn build_creative_content_for_profile(
    canonical_items: Option<&sc_item::ItemRegistry>,
    client_runtime: &MinecraftRuntimeManager,
    client_block_defaults: &HashMap<Box<str>, u32>,
    is_primary: bool,
) -> (CreativeContent, sc_item::CreativeGrantTable) {
    let empty = || (CreativeContent::empty(), sc_item::CreativeGrantTable::default());
    let Some(data) = client_runtime.creative_items() else {
        return empty();
    };
    let Some(canonical_items) = canonical_items else {
        return empty();
    };

    // 同时解析客户端线格式定义与主包权威发放模板：只有双方都认可的物品才会进入创造清单，
    // 确保 `creative_net_id` 与 `grants` 下标 1:1 严格对齐。
    struct ResolvedCreativeEntry {
        client_runtime_id: u16,
        client_block_runtime_id: u32,
        canonical_runtime_id: u16,
        canonical_block_runtime_id: u32,
    }

    let resolve_entry = |name: &str| -> Option<ResolvedCreativeEntry> {
        let canonical_id = canonical_items.runtime_id_by_name(name)?;
        let canonical_def = canonical_items.get(canonical_id)?;
        let canonical_block = canonical_def.default_block_runtime_id.unwrap_or(0);

        let (client_runtime_id, client_block_runtime_id) = if is_primary {
            (canonical_def.runtime_id, canonical_block)
        } else {
            let raw_client = client_runtime.get_runtime_id(name)?;
            let client_id = raw_client as u16;
            if client_id == 0 {
                return None;
            }
            let client_block = client_block_defaults
                .get(name)
                .copied()
                .unwrap_or(0);
            (client_id, client_block)
        };

        Some(ResolvedCreativeEntry {
            client_runtime_id,
            client_block_runtime_id,
            canonical_runtime_id: canonical_def.runtime_id,
            canonical_block_runtime_id: canonical_block,
        })
    };

    // 组图标允许在客户端包内部解析（缺省或新物品仅用作 icon 时不影响后端发放）。
    let resolve_icon = |name: &str| -> Option<(u16, u32)> {
        if let Some(entry) = resolve_entry(name) {
            return Some((entry.client_runtime_id, entry.client_block_runtime_id));
        }
        let client_id = client_runtime.get_runtime_id(name)? as u16;
        if client_id == 0 {
            return None;
        }
        let block = client_block_defaults.get(name).copied().unwrap_or(0);
        Some((client_id, block))
    };

    let slot_bytes = |runtime_id: u16,
                      block_runtime_id: u32,
                      damage: u32,
                      nbt_b64: Option<&str>|
     -> Option<Vec<u8>> {
        let user_data = nbt_b64
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .filter(|raw| !raw.is_empty())
            .map(|raw| {
                let mut ud = Vec::with_capacity(3 + raw.len() + 8);
                ud.extend_from_slice(&(-1i16).to_le_bytes());
                ud.push(1);
                ud.extend_from_slice(&raw);
                ud.extend_from_slice(&0i32.to_le_bytes());
                ud.extend_from_slice(&0i32.to_le_bytes());
                ud
            });
        let item_data = ItemData {
            runtime_id,
            count: 1,
            damage,
            has_net_id: false,
            net_id: 0,
            block_runtime_id,
            user_data,
        };
        let mut writer = sc_binary::ByteWriter::new();
        write_instance_item(&mut writer, &item_data).ok()?;
        Some(writer.into())
    };

    let air_slot = resolve_icon("minecraft:air")
        .and_then(|(id, blk)| slot_bytes(id, blk, 0, None))
        .unwrap_or_default();
    let mut groups: Vec<CreativeItemGroup> = Vec::with_capacity(data.groups.len());
    for group in &data.groups {
        let icon_slot = group
            .icon
            .as_ref()
            .and_then(|icon| resolve_icon(&icon.id))
            .and_then(|(id, blk)| slot_bytes(id, blk, 0, None))
            .or_else(|| {
                data.items
                    .iter()
                    .find(|entry| entry.group_index as usize == groups.len())
                    .and_then(|entry| resolve_icon(&entry.id))
                    .and_then(|(id, blk)| slot_bytes(id, blk, 0, None))
            })
            .unwrap_or_else(|| air_slot.clone());
        groups.push(CreativeItemGroup {
            category: group.creative_category,
            name: group.name.clone(),
            icon_data: icon_slot,
        });
    }

    let mut items: Vec<CreativeItem> = Vec::with_capacity(data.items.len());
    let mut grants = sc_item::CreativeGrantTable::default();
    for entry in &data.items {
        let group_id = entry.group_index;
        if group_id < 0 || group_id as usize >= groups.len() {
            continue;
        }
        let Some(resolved) = resolve_entry(&entry.id) else {
            continue;
        };
        let Some(slot) = slot_bytes(
            resolved.client_runtime_id,
            resolved.client_block_runtime_id,
            entry.damage as u32,
            entry.nbt_b64.as_deref(),
        ) else {
            continue;
        };
        items.push(CreativeItem {
            creative_net_id: (items.len() + 1) as u32,
            slot_data: slot,
            group_id: group_id as u32,
        });
        let grant_id = grants.push(sc_item::ItemStack {
            runtime_id: resolved.canonical_runtime_id,
            count: 1,
            damage: entry.damage as u32,
            block_runtime_id: resolved.canonical_block_runtime_id,
            tag: None,
        });
        debug_assert_eq!(
            grant_id,
            items.last().map(|item| item.creative_net_id).unwrap_or(0),
            "grant table must mirror CreativeContent ids",
        );
    }
    (CreativeContent { groups, items }, grants)
}

/// 将主包权威配方快照投影为指定协议版本的 `CraftingData`（物品网络 ID 使用客户端版本包）。
pub(crate) fn build_crafting_data_for_profile(
    world: &World,
    profile: &ProtocolProfile,
) -> CraftingData {
    let (Some(registry), Some(canonical_items)) = (
        world.get_resource::<sc_game::SharedRecipeRegistry>(),
        world.get_resource::<sc_item::ItemRegistry>(),
    ) else {
        return CraftingData::empty();
    };
    let snapshot = registry.snapshot();
    if snapshot.is_empty() {
        return CraftingData::empty();
    }
    let tags = world
        .get_resource::<sc_game::SharedItemTags>()
        .map(|shared| shared.resolver());

    let resolve_canonical_name = |id: &str| -> Option<String> {
        if canonical_items.runtime_id_by_name(id).is_some() {
            return Some(id.to_string());
        }
        tags.as_ref().and_then(|tags| {
            sc_recipe::rename_alias(tags, id).filter(|alias| {
                canonical_items.runtime_id_by_name(alias).is_some()
            })
        })
    };

    let item_runtime = |id: &str| -> Option<(u16, u32)> {
        let name = resolve_canonical_name(id)?;
        if profile.is_primary {
            let runtime = canonical_items.runtime_id_by_name(&name)?;
            let def = canonical_items.get(runtime)?;
            return Some((runtime, def.default_block_runtime_id.unwrap_or(0)));
        }
        let client_id = profile.runtime_manager.get_runtime_id(&name)? as u16;
        if client_id == 0 {
            return None;
        }
        let client_block = profile
            .client_block_defaults
            .get(name.as_str())
            .copied()
            .unwrap_or(0);
        Some((client_id, client_block))
    };

    let brewing_id = |id: &str| -> Option<(i32, i32)> {
        if let Some(rest) = id.strip_prefix("minecraft:potion_type:") {
            let damage = potion_damage(&rest.to_lowercase())?;
            let (potion_runtime, _) = item_runtime("minecraft:potion")?;
            return Some((potion_runtime as i32, damage));
        }
        let (runtime, _) = item_runtime(id)?;
        Some((runtime as i32, 0))
    };

    let (data, disabled) = CraftingData::from_snapshot(&snapshot, &item_runtime, &brewing_id);
    if !disabled.is_empty() {
        debug!(
            "CraftingData({}): {} recipes sent, {} disabled (first: {:?})",
            profile.pack_label,
            data.shaped.len() + data.shapeless.len() + data.smithing_transform.len(),
            disabled.len(),
            disabled.first()
        );
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_item::{ItemDefinition, ItemRegistry, ItemStack};
    use sc_packloader::version_control::runtime::MinecraftRuntimeJson;

    fn rt(name: &str, id: i16) -> MinecraftRuntimeJson {
        MinecraftRuntimeJson {
            name: name.to_string(),
            id,
            version: 1,
            component_based: false,
        }
    }

    #[test]
    fn item_translator_maps_outbound_and_inbound_across_shifted_runtime_ids() {
        let canonical = ItemRegistry::new();
        canonical.upsert(ItemDefinition::new(10, "minecraft:stone").block(111));
        canonical.upsert(ItemDefinition::new(20, "minecraft:apple"));
        canonical.upsert(ItemDefinition::new(30, "minecraft:primary_only"));

        let aux_rt = MinecraftRuntimeManager::new(vec![
            rt("minecraft:info_update", 248),
            rt("minecraft:stone", 105),
            rt("minecraft:apple", 260),
        ]);
        let mut aux_blocks = HashMap::new();
        aux_blocks.insert(Box::from("minecraft:stone"), 222);

        let translator = ItemIdTranslator::build(
            &canonical,
            &aux_rt,
            &aux_blocks,
            false,
            "aux-test",
        );
        assert!(!translator.is_identity());
        assert_eq!(translator.missing_count(), 1);

        let block_tx = BlockIdTranslator::identity();
        let mut stack_data = raw_stack_to_item_data(ItemStack::with_block(10, 111, 2));
        translator.translate_item_data_outbound(&mut stack_data, &block_tx);
        assert_eq!(stack_data.runtime_id, 105);
        assert_eq!(stack_data.block_runtime_id, 111);

        let mut missing_data = raw_stack_to_item_data(ItemStack::new(30, 1));
        translator.translate_item_data_outbound(&mut missing_data, &block_tx);
        assert_eq!(missing_data.runtime_id, 248);

        assert_eq!(translator.inbound_runtime_id(105), Some(10));
        assert_eq!(translator.inbound_runtime_id(260), Some(20));
        assert_eq!(translator.inbound_runtime_id(9999), None);
        assert_eq!(translator.inbound_runtime_id(0), Some(0));
    }

    #[test]
    fn creative_content_for_aux_pack_uses_aux_wire_ids_and_primary_grants() {
        let canonical = ItemRegistry::new();
        canonical.upsert(ItemDefinition::new(10, "minecraft:stone").block(111));
        canonical.upsert(ItemDefinition::new(20, "minecraft:apple"));

        let mut aux_rt = MinecraftRuntimeManager::new(vec![
            rt("minecraft:air", -158),
            rt("minecraft:stone", 301),
            rt("minecraft:only_in_client", 400),
        ]);
        let creative_json = br#"{
            "groups": [{"creative_category": 1, "name": "build", "icon": {"id": "minecraft:stone"}}],
            "items": [
                {"id": "minecraft:stone", "group_index": 0, "damage": 0},
                {"id": "minecraft:only_in_client", "group_index": 0, "damage": 0}
            ]
        }"#;
        assert!(aux_rt.load_creative_items(creative_json.to_vec()));

        let mut aux_blocks = HashMap::new();
        aux_blocks.insert(Box::from("minecraft:stone"), 777);

        let (packet, grants) =
            build_creative_content_for_profile(Some(&canonical), &aux_rt, &aux_blocks, false);
        assert_eq!(packet.groups.len(), 1);
        assert_eq!(packet.items.len(), 1);
        assert_eq!(packet.items[0].creative_net_id, 1);

        let mut expected_slot = sc_binary::ByteWriter::new();
        write_instance_item(
            &mut expected_slot,
            &ItemData {
                runtime_id: 301,
                count: 1,
                damage: 0,
                has_net_id: false,
                net_id: 0,
                block_runtime_id: 777,
                user_data: None,
            },
        )
        .unwrap();
        assert_eq!(packet.items[0].slot_data, Vec::<u8>::from(expected_slot));

        let grant = grants.get(1).expect("grant 1 exists");
        assert_eq!(grant.runtime_id, 10);
        assert_eq!(grant.block_runtime_id, 111);
        assert!(grants.get(2).is_none());
    }

    #[test]
    fn block_and_biome_translators_map_missing_entries_safely() {
        let mut client_blocks = BlockHashSummary::default();
        client_blocks.valid_hashes.insert(89_100);
        client_blocks
            .default_hashes
            .insert(Box::from("minecraft:stone"), 89_100);
        client_blocks
            .default_hashes
            .insert(Box::from("minecraft:info_update"), 89_999);

        let dict = BlockStateDictionary::global();
        dict.record_with(89_100, || sc_world::block_dictionary::BlockStateEntry {
            name: "minecraft:stone".to_string(),
            states: None,
        });
        dict.record_with(89_200, || sc_world::block_dictionary::BlockStateEntry {
            name: "minecraft:stone".to_string(),
            states: None,
        }); // variant missing on client
        dict.record_with(89_300, || sc_world::block_dictionary::BlockStateEntry {
            name: "minecraft:new_primary_block".to_string(),
            states: None,
        }); // completely missing on client

        let block_tx = BlockIdTranslator::build(None, dict, Some(&client_blocks), false, "aux");
        assert!(!block_tx.is_identity());
        assert_eq!(block_tx.outbound(89_100), 89_100);
        assert_eq!(block_tx.outbound(89_200), 89_100); // variant -> client default stone
        assert_eq!(block_tx.outbound(89_300), 89_999); // unknown block -> client info_update fallback

        let mut primary_biomes = MinecraftBiomeManager::new();
        primary_biomes.set_biome_ids(HashMap::from([
            ("minecraft:plains".to_string(), 1),
            ("minecraft:custom_biome".to_string(), 88),
        ]));
        let mut client_biomes = MinecraftBiomeManager::new();
        client_biomes.set_biome_ids(HashMap::from([("minecraft:plains".to_string(), 4)]));

        let biome_tx = BiomeIdTranslator::build(&primary_biomes, &client_biomes, false, "aux");
        assert!(!biome_tx.is_identity());
        assert_eq!(biome_tx.outbound(1), 4);
        assert_eq!(biome_tx.outbound(88), 4);
    }

    #[test]
    fn registry_resolves_direct_and_aliased_protocols_dynamically() {
        let make_profile = |pv: u32, is_primary: bool| {
            Arc::new(ProtocolProfile {
                protocol_version: pv,
                codec_protocol_version: pv,
                minecraft_network_version: format!("1.26.{pv}"),
                pack_label: format!("pack-{pv}"),
                is_primary,
                shield_runtime_id: u16::MAX,
                runtime_manager: Arc::new(MinecraftRuntimeManager::new(vec![])),
                biome_manager: Arc::new(MinecraftBiomeManager::new()),
                item_palette: Arc::new(Vec::new()),
                entity_nbt: None,
                client_block_defaults: Arc::new(HashMap::new()),
                item_translator: ItemIdTranslator::identity(),
                block_translator: BlockIdTranslator::identity(),
                biome_translator: BiomeIdTranslator::identity(),
                cached_item_component: OnceLock::new(),
                cached_entity_identifiers: OnceLock::new(),
                cached_biome_definitions: OnceLock::new(),
                cached_creative: OnceLock::new(),
                cached_crafting_data: OnceLock::new(),
            })
        };

        let mut map = HashMap::new();
        map.insert(2168, make_profile(2168, true));
        map.insert(2250, make_profile(2250, false));
        let aliases = BTreeMap::from([(2251, 2250)]);

        let reg = ProtocolProfileRegistry::from_parts(map, aliases, 2168, 2250);
        assert_eq!(reg.active_protocols(), &[2168, 2250, 2251]);
        assert!(reg.resolve(2168).unwrap().is_primary);
        assert_eq!(reg.resolve(2251).unwrap().protocol_version, 2250);
        assert!(reg.resolve(2193).is_none(), "protocol hole must not match");
        assert_eq!(reg.motd_profile().unwrap().protocol_version, 2250);
    }
}
