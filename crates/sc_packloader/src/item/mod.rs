//! 物品定义与生成：物品描述、组件容器、网络 NBT 转换与运行时组件表。
//!
//! Item definitions and spawning: item descriptions, the component container,
//! network NBT conversion, and the runtime component table.

pub mod component;
pub mod nbt;
pub mod spawn_egg;
pub mod wear;

use crate::components_export;
use crate::item::component::*;
use crate::version_control::runtime::MinecraftRuntimeManager;
use parking_lot::RwLock;
use sc_ecs::component::Component;
use sc_ecs::resource::Resource;
use sc_nbt::compound::CompoundNbt;
use sc_nbt::NbtValue;
use sc_utils::components::{DisplayName, RuntimeID};
use serde::Deserialize;
use serde_inline_default::serde_inline_default;
use serde_json::{Map, Value};
use std::sync::Arc;

pub use crate::item::component::{
    Bucket, DurabilityCosts, EndPortalEye, Sword, UsePlaceBlock, UsePlaceCost, UsePlaceTargetMode,
};
pub use spawn_egg::{SpawnEggProfile, SpawnEggTable};
pub use wear::{WearProfile, WearTable};

/// 物品创造模式分类信息。
///
/// Item creative-menu category information.
#[serde_inline_default]
#[derive(Deserialize, Debug, Clone, Default)]
pub struct MinecraftItemMenuCategory {
    /// 创造模式分组名。
    ///
    /// Creative-menu group name.
    #[serde(default)]
    pub group: String,
    /// 创造模式分类名（默认为 `items`）。
    ///
    /// Creative-menu category name (defaults to `items`).
    #[serde_inline_default("items".to_string())]
    pub category: String,
    /// 是否在命令中隐藏。
    ///
    /// Whether the item is hidden from commands.
    #[serde(default)]
    pub is_hidden_in_commands: bool,
}

/// 物品描述：标识符与创造模式分类。
///
/// Item description: the identifier and the creative-menu category.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct MinecraftItemDescription {
    /// 物品标识名（如 `minecraft:apple`）。
    ///
    /// Item identifier name (e.g. `minecraft:apple`).
    pub identifier: String,
    /// 创造模式分类信息。
    ///
    /// Creative-menu category information.
    #[serde(default)]
    pub menu_category: MinecraftItemMenuCategory,
}

/// 物品组件：物品的基础身份信息。
///
/// Item component: the basic identity information of an item.
#[derive(Component, Debug)]
pub struct MinecraftItem {
    /// 资源格式版本号。
    ///
    /// Resource format version.
    pub format_version: String,
    /// 物品描述。
    ///
    /// Item description.
    pub description: Option<MinecraftItemDescription>,
}

/// 物品生成器：描述文件中的物品定义及其组件集合。
///
/// Item spawner: the item definition in a description file together with its
/// component set.
#[derive(Deserialize, Clone, Debug)]
pub struct MinecraftItemSpawner {
    /// 资源格式版本号（反序列化时跳过，由上层回填）。
    ///
    /// Resource format version (skipped while deserializing; backfilled by
    /// the caller).
    #[serde(skip_deserializing)]
    pub format_version: String,
    /// 物品描述。
    ///
    /// Item description.
    pub description: Option<MinecraftItemDescription>,
    /// 物品组件集合。
    ///
    /// The item component set.
    pub components: Option<ItemComponents>,
    //pub default_nbt: Option<CompoundNbt>
}

components_export![
    ItemComponents,
    AllowOffHand = "minecraft:allow_off_hand",
    BlockPlacer = "minecraft:block_placer",
    CanDestroyInCreative = "minecraft:can_destroy_in_creative",
    Cooldown = "minecraft:cooldown",
    Damage = "minecraft:damage",
    Digger = "minecraft:digger",
    DisplayName = "minecraft:display_name",
    Durability = "minecraft:durability",
    Dyeable = "minecraft:dyeable",
    Enchantable = "minecraft:enchantable",
    EntityPlacer = "minecraft:entity_placer",
    Food = "minecraft:food",
    Fuel = "minecraft:fuel",
    Glint = "minecraft:glint",
    HandEquipped = "minecraft:hand_equipped",
    HoverTextColor = "minecraft:hover_text_color",
    Icon = "minecraft:icon",
    InteractButton = "minecraft:interact_button",
    LiquidClipped = "minecraft:liquid_clipped",
    MaxStackSize = "minecraft:max_stack_size",
    Projectile = "minecraft:projectile",
    Rarity = "minecraft:rarity",
    Record = "minecraft:record",
    Repairable = "minecraft:repairable",
    Shooter = "minecraft:shooter",
    ShouldDespawn = "minecraft:should_despawn",
    StackedByData = "minecraft:stacked_by_data",
    Tags = "minecraft:tags",
    Throwable = "minecraft:throwable",
    UseAnimation = "minecraft:use_animation",
    UseModifiers = "minecraft:use_modifiers",
    Wearable = "minecraft:wearable",
    //SC Components
    RuntimeID = "sc:runtime_id",
    Bucket = "sc:bucket",
    CanPlaceOn = "sc:can_place_on",
    CanDestroy = "sc:can_destroy",
    DurabilityCosts = "sc:durability_costs",
    EndPortalEye = "sc:end_portal_eye",
    SpawnEgg = "sc:spawn_egg",
    Sword = "sc:sword",
    UsePlaceBlock = "sc:use_place_block",
];

impl ItemComponents {
    /// 构建 Bedrock `ItemRegistry`/`ItemComponent` 数据包所使用的 NBT 载荷。
    ///
    /// Builds the NBT payload used by Bedrock's `ItemRegistry`/`ItemComponent`
    /// packet.
    ///
    /// 版本包以 JSON 形式存放物品组件，因为那是行为包的创作格式。网络层不应
    /// 硬编码数据包字节，因此该方法在包加载边界把语义化的组件 JSON 转换为
    /// Bedrock 网络 NBT。
    ///
    /// 仅服务端自有（SC）的辅助组件会被过滤掉，客户端仅可见 `minecraft:*` 键。
    pub fn to_network_component_tag(&self) -> CompoundNbt {
        self.to_network_component_tag_with_item(None)
    }

    /// 构建附带物品描述信息的网络组件 NBT。
    ///
    /// Builds the network component NBT together with the item description
    /// information.
    ///
    /// - `item`: 可选的物品生成器，提供描述信息用于数据驱动物品的属性
    pub fn to_network_component_tag_with_item(
        &self,
        item: Option<&MinecraftItemSpawner>,
    ) -> CompoundNbt {
        let mut tag = CompoundNbt::new(None);
        let components = self.to_network_components(item);

        if !components.is_empty() {
            tag.insert("components", NbtValue::Compound(components));
        }
        tag
    }

    /// 持续使用的时长（tick）：新旧两种书写法统一到这里。
    ///
    /// Sustained-use duration in ticks, unifying both authoring forms.
    ///
    /// 旧版把 tick 直接写在 `minecraft:use_duration`（食物常见 32，蜂蜜瓶 40、
    /// 干海带 16）；现代写法把它放进 `minecraft:use_modifiers.use_duration`
    /// 且单位是**秒**（苹果 1.6s = 32 tick）。同一个语义有两种形态，读取必须
    /// 合并——否则物品定义被较新版本包覆盖时时长会静默变成"缺失"。
    ///
    /// Legacy packs write ticks into `minecraft:use_duration` (foods commonly 32,
    /// honey bottle 40, dried kelp 16); modern packs move it to
    /// `minecraft:use_modifiers.use_duration` in **seconds** (apple 1.6s = 32
    /// ticks). One semantic, two forms, so reading must merge them; otherwise a
    /// definition overridden by a newer pack silently loses its duration.
    pub fn use_duration_ticks(&self) -> Option<u32> {
        match self {
            ItemComponents::Map(map) => {
                let ticks = component_use_duration_ticks(map);
                (ticks > 0).then_some(ticks as u32)
            }
        }
    }

    /// 将已注册组件逐个转换为网络 NBT。
    ///
    /// Converts each registered component into network NBT.
    ///
    /// - `item`: 可选的物品生成器，提供描述信息用于数据驱动物品的属性
    fn to_network_components(&self, item: Option<&MinecraftItemSpawner>) -> CompoundNbt {
        let mut components = CompoundNbt::new(None);
        match self {
            ItemComponents::Map(map) => {
                let data_driven = is_data_driven_item(item, map);
                if data_driven {
                    let item_properties = build_item_properties(item, map);
                    if !item_properties.is_empty() {
                        components.insert("item_properties", NbtValue::Compound(item_properties));
                    }

                    if let Some(item_tags) = build_item_tags(map) {
                        components.insert("item_tags", item_tags);
                    }
                }

                for (key, value) in map {
                    if !key.starts_with("minecraft:") {
                        continue;
                    }
                    if component_is_item_property_only(key, data_driven) {
                        continue;
                    }
                    if let Some(value) = component_value_to_network_nbt(key, value, data_driven) {
                        components.insert(key, value);
                    }
                }
            }
        }
        components
    }
}

impl MinecraftItemSpawner {
    /// 从已加载的版本包物品 JSON 构建 Bedrock `ItemRegistry` 组件标签。
    ///
    /// Builds the Bedrock `ItemRegistry` component tag from the already-loaded
    /// version-pack item JSON.
    ///
    /// 部分构建会附带预编译的 `item_components.nbt`，但该文件只是物品组件
    /// 语义的编译形式。本项目以版本包为唯一事实来源，从 `items/*.json`
    /// 构造出同样的网络结构。
    pub fn to_network_component_tag(&self) -> CompoundNbt {
        self.components
            .as_ref()
            .map(|components| components.to_network_component_tag_with_item(Some(self)))
            .unwrap_or_else(|| CompoundNbt::new(None))
    }
}

/// 稠密物品组件表：按网络运行时 id 索引，供游戏逻辑查询。
///
/// Dense item-component table indexed by network runtime id for gameplay queries.
///
/// 数据来源为版本包 `items/*.json` 与行为包，加载时把组件编译为可查询的
/// 运行时资源：游戏系统可调用 `has::<Food>(runtime_id)` / `get::<Food>(runtime_id)`
/// 查询可食用性、耐久、燃料等语义，无需接触网络协议。
///
/// Sourced from version-pack `items/*.json` and behavior packs; components are
/// compiled into a queryable runtime resource: game systems call
/// `has::<Food>(runtime_id)` / `get::<Food>(runtime_id)` to read food,
/// durability, fuel and similar semantics without touching the network protocol.
#[derive(Resource, Clone, Debug, Default)]
pub struct ItemComponentTable {
    /// 按运行时 id 索引的组件表，槽位可能为空。
    ///
    /// Component table indexed by runtime id; slots may be empty.
    entries: Arc<RwLock<Vec<Option<ItemComponents>>>>,
}

impl ItemComponentTable {
    /// 创建一张空的组件表。
    ///
    /// Creates an empty component table.
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 [MinecraftRuntimeManager] 中的物品生成器编译稠密组件表。
    ///
    /// Compiles the dense table from the item spawners in
    /// [MinecraftRuntimeManager].
    ///
    /// 仅包含定义了组件的物品；运行时 id 即 `Vec` 下标（空气运行时 id 0 被排除）。
    /// 需在 SCLoad 阶段（运行时 id 载入管理器之后）调用一次。
    ///
    /// - `runtime_manager`: 运行时管理器，提供物品生成器与运行时 id
    pub fn build(&mut self, runtime_manager: &MinecraftRuntimeManager) {
        let mut entries = self.entries.write();
        entries.clear();
        for (_name, id) in runtime_manager.runtime_entries() {
            let runtime_id = id as u16;
            if runtime_id == 0 {
                continue;
            }
            let Some(spawner) = runtime_manager.get_item_spawner(id) else {
                continue;
            };
            let Some(components) = spawner.components.clone() else {
                continue;
            };
            if entries.len() <= runtime_id as usize {
                entries.resize(runtime_id as usize + 1, None);
            }
            entries[runtime_id as usize] = Some(components);
        }
    }

    /// 写入或覆盖某个运行时 id 的组件定义。
    ///
    /// Insert or replace the component definition of one runtime id.
    ///
    /// 版本包编译路径（[`Self::build`]）之外的第二个入口：插件注册自定义物品、
    /// 测试构造语义数据时使用；同样按网络运行时 id 直接索引。
    ///
    /// Second entry point besides compiling version packs ([`Self::build`]):
    /// plugins registering custom items and tests building semantic data; the
    /// table stays indexed directly by network runtime id.
    ///
    /// - `runtime_id`: 物品的网络运行时 id
    /// - `components`: 组件容器
    pub fn insert(&mut self, runtime_id: u16, components: ItemComponents) {
        let mut entries = self.entries.write();
        if entries.len() <= runtime_id as usize {
            entries.resize(runtime_id as usize + 1, None);
        }
        entries[runtime_id as usize] = Some(components);
    }

    /// 取出指定运行时 id 的组件副本；无定义时返回 `None`。
    ///
    /// Takes a copy of the components of the given runtime id; `None` when
    /// there is no definition.
    ///
    /// - `runtime_id`: 物品的网络运行时 id
    pub fn raw(&self, runtime_id: u16) -> Option<ItemComponents> {
        self.entries
            .read()
            .get(runtime_id as usize)
            .cloned()
            .flatten()
    }

    /// 判断该物品是否具有指定组件（如 `Food`、`Durability`、`Fuel`）。
    ///
    /// Whether the item has the given component (e.g. `Food`, `Durability`,
    /// `Fuel`).
    ///
    /// - `runtime_id`: 物品的网络运行时 id
    /// - `T`: 要查询的组件类型
    pub fn has<T>(&self, runtime_id: u16) -> bool
    where
        T: Component + serde::de::DeserializeOwned,
    {
        self.raw(runtime_id)
            .and_then(|components| components.get::<T>())
            .is_some()
    }

    /// 读取指定组件实例（如 `Food { nutrition, saturation_modifier, .. }`）。
    ///
    /// Reads the given component instance (e.g. `Food { nutrition,
    /// saturation_modifier, .. }`).
    ///
    /// - `runtime_id`: 物品的网络运行时 id
    /// - `T`: 要读取的组件类型
    pub fn get<T>(&self, runtime_id: u16) -> Option<T>
    where
        T: Component + serde::de::DeserializeOwned,
    {
        self.raw(runtime_id)?.get::<T>()
    }

    /// 持续使用的时长（tick）；物品未声明时返回 `None`。
    ///
    /// Sustained-use duration in ticks; `None` when the item declares none.
    ///
    /// - `runtime_id`: 物品的网络运行时 id
    pub fn use_duration_ticks(&self, runtime_id: u16) -> Option<u32> {
        self.raw(runtime_id)?.use_duration_ticks()
    }

    /// 表中槽位总数（含空洞）。
    ///
    /// Total number of slots in the table (including holes).
    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    /// 表中是否没有任何槽位。
    ///
    /// Whether the table has no slots at all.
    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }

    /// 检查物品是否声明了 `minecraft:fire_resistant`（布尔 `true` 或 `{ "value": true }`），
    /// 用于掉落物在岩浆/火焰中的防火免疫判定。
    pub fn is_fire_resistant(&self, runtime_id: u16) -> bool {
        let entries = self.entries.read();
        let Some(Some(ItemComponents::Map(map))) = entries.get(runtime_id as usize) else {
            return false;
        };
        let Some(val) = map.get("minecraft:fire_resistant") else {
            return false;
        };
        match val {
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::Object(obj) => obj
                .get("value")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            _ => false,
        }
    }

    /// 定义了组件的物品数量（跳过空洞下标）。
    ///
    /// Number of items with component definitions (skips hole indices).
    pub fn count(&self) -> usize {
        self.entries
            .read()
            .iter()
            .filter(|entry| entry.is_some())
            .count()
    }
}

/// 判断物品是否为数据驱动物品。
///
/// Whether the item is data driven.
///
/// - `item`: 可选的物品生成器，提供格式版本
/// - `map`: 物品组件映射
fn is_data_driven_item(item: Option<&MinecraftItemSpawner>, map: &Map<String, Value>) -> bool {
    map.contains_key("minecraft:icon")
        || item
            .map(|item| version_at_least(&item.format_version, 1, 20, 0))
            .unwrap_or(false)
}

/// 判断版本字符串是否不低于给定的主次修订版本。
///
/// Whether the version string is at least the given major/minor/patch
/// version.
///
/// - `version`: 版本字符串（如 `1.20.0`）
/// - `major`: 主版本号
/// - `minor`: 次版本号
/// - `patch`: 修订号
fn version_at_least(version: &str, major: u32, minor: u32, patch: u32) -> bool {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let actual = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    actual >= (major, minor, patch)
}

/// 判断该组件是否只应出现在 `item_properties` 中而不单独下发。
///
/// Whether the component should only appear in `item_properties` instead of
/// being sent on its own.
///
/// - `key`: 组件键
/// - `data_driven`: 物品是否为数据驱动
fn component_is_item_property_only(key: &str, data_driven: bool) -> bool {
    data_driven
        && matches!(
            key,
            "minecraft:allow_off_hand"
                | "minecraft:can_destroy_in_creative"
                | "minecraft:glint"
                | "minecraft:icon"
                | "minecraft:liquid_clipped"
                | "minecraft:should_despawn"
                | "minecraft:stacked_by_data"
                | "minecraft:use_duration"
        )
}

/// 构建数据驱动物品的 `item_properties` 复合标签。
///
/// Builds the `item_properties` compound tag for a data-driven item.
///
/// - `item`: 可选的物品生成器，提供描述信息
/// - `map`: 物品组件映射
fn build_item_properties(
    item: Option<&MinecraftItemSpawner>,
    map: &Map<String, Value>,
) -> CompoundNbt {
    let mut properties = CompoundNbt::new(None);

    properties.insert(
        "allow_off_hand",
        NbtValue::Byte(component_bool(map, "minecraft:allow_off_hand", false) as i8),
    );
    properties.insert(
        "can_destroy_in_creative",
        NbtValue::Byte(component_bool(map, "minecraft:can_destroy_in_creative", true) as i8),
    );
    properties.insert(
        "creative_category",
        NbtValue::Int(item.and_then(item_creative_category).unwrap_or(4)),
    );
    properties.insert(
        "creative_group",
        NbtValue::String(
            item.and_then(|item| item.description.as_ref())
                .map(|description| description.menu_category.group.clone())
                .unwrap_or_default(),
        ),
    );
    properties.insert(
        "damage",
        NbtValue::Int(component_i32(map, "minecraft:damage", 0)),
    );
    properties.insert(
        "enchantable_slot",
        NbtValue::String(component_string_nested(
            map,
            "minecraft:enchantable",
            "slot",
            "none",
        )),
    );
    properties.insert(
        "enchantable_value",
        NbtValue::Int(component_i32_nested(
            map,
            "minecraft:enchantable",
            "value",
            0,
        )),
    );
    properties.insert(
        "foil",
        NbtValue::Byte(component_bool(map, "minecraft:glint", false) as i8),
    );
    properties.insert("frame_count", NbtValue::Int(1));
    properties.insert(
        "hand_equipped",
        NbtValue::Byte(component_bool(map, "minecraft:hand_equipped", false) as i8),
    );
    properties.insert(
        "hidden_in_commands",
        NbtValue::Int(
            item.and_then(|item| item.description.as_ref())
                .map(|description| {
                    if description.menu_category.is_hidden_in_commands {
                        1
                    } else {
                        2
                    }
                })
                .unwrap_or(2),
        ),
    );
    properties.insert(
        "liquid_clipped",
        NbtValue::Byte(component_bool(map, "minecraft:liquid_clipped", false) as i8),
    );
    properties.insert(
        "max_stack_size",
        NbtValue::Int(component_i32(map, "minecraft:max_stack_size", 64)),
    );
    if let Some(icon) = map.get("minecraft:icon").and_then(json_value_to_nbt) {
        properties.insert("minecraft:icon", icon);
    }
    properties.insert("mining_speed", NbtValue::Float(1.0));
    properties.insert(
        "should_despawn",
        NbtValue::Byte(component_bool(map, "minecraft:should_despawn", true) as i8),
    );
    properties.insert(
        "stacked_by_data",
        NbtValue::Byte(component_bool(map, "minecraft:stacked_by_data", false) as i8),
    );
    properties.insert(
        "use_animation",
        NbtValue::Int(component_use_animation_id(map)),
    );
    properties.insert(
        "use_duration",
        NbtValue::Int(component_use_duration_ticks(map)),
    );

    properties
}

/// 将创造模式分类名映射为 Bedrock 的分类编号。
///
/// Maps a creative-menu category name to the Bedrock category id.
///
/// - `item`: 物品生成器，提供描述信息
fn item_creative_category(item: &MinecraftItemSpawner) -> Option<i32> {
    let category = item
        .description
        .as_ref()?
        .menu_category
        .category
        .to_ascii_lowercase();
    Some(match category.as_str() {
        "construction" => 1,
        "nature" => 2,
        "equipment" => 3,
        "items" => 4,
        "commands" | "item_command_only" => 5,
        "none" => 6,
        _ => 4,
    })
}

/// 提取 `minecraft:tags` 组件中的标签列表。
///
/// Extracts the tag list from the `minecraft:tags` component.
///
/// - `map`: 物品组件映射
fn build_item_tags(map: &Map<String, Value>) -> Option<NbtValue> {
    let tags = map
        .get("minecraft:tags")?
        .as_object()?
        .get("tags")?
        .as_array()?
        .iter()
        .filter_map(|value| value.as_str())
        .map(|value| NbtValue::String(value.to_string()))
        .collect::<Vec<_>>();
    Some(NbtValue::List(tags))
}

/// 将单个组件值转换为网络 NBT，并按组件类型做必要规范化。
///
/// Converts a single component value into network NBT, normalizing it as
/// required by the component type.
///
/// - `key`: 组件键
/// - `value`: 组件的 JSON 值
/// - `data_driven`: 物品是否为数据驱动
fn component_value_to_network_nbt(key: &str, value: &Value, data_driven: bool) -> Option<NbtValue> {
    let mut value = json_value_to_nbt(value)?;

    match key {
        "minecraft:cooldown" => {
            if let Some(compound) = value.as_compound_mut() {
                if !compound.contains_key("type") {
                    compound.insert("type", NbtValue::String("use".to_string()));
                }
            }
            Some(value)
        }
        "minecraft:damage"
        | "minecraft:hand_equipped"
        | "minecraft:max_stack_size"
        | "minecraft:use_animation"
            if data_driven =>
        {
            Some(wrap_scalar_value(value))
        }
        "minecraft:food" => {
            normalize_food(&mut value, data_driven);
            Some(value)
        }
        "minecraft:projectile" => {
            normalize_projectile(&mut value);
            Some(value)
        }
        "minecraft:kinetic_weapon" => Some(wrap_component_name(key, value)),
        "minecraft:repairable" | "minecraft:storage_item" => {
            normalize_item_reference_lists(&mut value);
            Some(value)
        }
        "minecraft:throwable" => {
            normalize_throwable(&mut value);
            Some(value)
        }
        "minecraft:use_modifiers" => {
            normalize_use_modifiers(&mut value);
            Some(value)
        }
        _ => Some(value),
    }
}

/// 将标量值包装为带 `value` 键的复合标签。
///
/// Wraps a scalar value into a compound tag carrying a `value` key.
///
/// - `value`: 待包装的 NBT 值
fn wrap_scalar_value(value: NbtValue) -> NbtValue {
    match value {
        NbtValue::Compound(_) => value,
        value => {
            let mut compound = CompoundNbt::new(None);
            compound.insert("value", value);
            NbtValue::Compound(compound)
        }
    }
}

/// 将组件值包装为以组件名为键的复合标签。
///
/// Wraps a component value into a compound tag keyed by the component name.
///
/// - `key`: 组件键
/// - `value`: 待包装的 NBT 值
fn wrap_component_name(key: &str, value: NbtValue) -> NbtValue {
    match &value {
        NbtValue::Compound(compound) if compound.contains_key(key) => value,
        _ => {
            let mut compound = CompoundNbt::new(None);
            compound.insert(key, value);
            NbtValue::Compound(compound)
        }
    }
}

/// 规范化 `minecraft:food` 组件，补齐缺失的默认字段。
///
/// Normalizes the `minecraft:food` component, filling in missing default
/// fields.
///
/// - `value`: 待规范化的 NBT 值
/// - `data_driven`: 物品是否为数据驱动
fn normalize_food(value: &mut NbtValue, data_driven: bool) {
    let Some(compound) = value.as_compound_mut() else {
        return;
    };

    if !compound.contains_key("can_always_eat") {
        compound.insert("can_always_eat", NbtValue::Byte(0));
    }
    if let Some(NbtValue::String(modifier)) = compound.get("saturation_modifier").cloned() {
        compound.insert(
            "saturation_modifier",
            NbtValue::Float(saturation_modifier_value(&modifier)),
        );
    }
    if data_driven && !compound.contains_key("using_converts_to") {
        compound.insert(
            "using_converts_to",
            NbtValue::Compound(CompoundNbt::new(None)),
        );
    } else if !data_driven {
        if !compound.contains_key("cooldown_time") {
            compound.insert("cooldown_time", NbtValue::Int(0));
        }
        if !compound.contains_key("cooldown_type") {
            compound.insert("cooldown_type", NbtValue::String(String::new()));
        }
        if !compound.contains_key("on_use_action") {
            compound.insert("on_use_action", NbtValue::Int(-1));
        }
        if !compound.contains_key("on_use_range") {
            compound.insert(
                "on_use_range",
                NbtValue::List(vec![
                    NbtValue::Float(8.0),
                    NbtValue::Float(8.0),
                    NbtValue::Float(8.0),
                ]),
            );
        }
        if !compound.contains_key("using_converts_to") {
            compound.insert("using_converts_to", NbtValue::String(String::new()));
        }
    }
}

/// 规范化 `minecraft:projectile` 组件，补齐默认值并补全投射物标识。
///
/// Normalizes the `minecraft:projectile` component, filling in default values
/// and completing the projectile identifier.
///
/// - `value`: 待规范化的 NBT 值
fn normalize_projectile(value: &mut NbtValue) {
    let Some(compound) = value.as_compound_mut() else {
        return;
    };
    if !compound.contains_key("minimum_critical_power") {
        compound.insert("minimum_critical_power", NbtValue::Float(0.0));
    }
    if let Some(NbtValue::String(projectile)) = compound.get("projectile_entity").cloned() {
        let mut projectile = projectile;
        if !projectile.contains(':') {
            projectile = format!("minecraft:{projectile}");
        }
        if !projectile.ends_with("<>") {
            projectile.push_str("<>");
        }
        compound.insert("projectile_entity", NbtValue::String(projectile));
    }
}

/// 规范化 `minecraft:throwable` 组件，补齐抛掷相关默认值。
///
/// Normalizes the `minecraft:throwable` component, filling in the default
/// throw-related values.
///
/// - `value`: 待规范化的 NBT 值
fn normalize_throwable(value: &mut NbtValue) {
    let Some(compound) = value.as_compound_mut() else {
        return;
    };
    insert_default_byte(compound, "do_swing_animation", 0);
    insert_default_float(compound, "launch_power_scale", 1.0);
    insert_default_float(compound, "max_draw_duration", 0.0);
    insert_default_float(compound, "max_launch_power", 1.0);
    insert_default_float(compound, "min_draw_duration", 0.0);
    insert_default_byte(compound, "scale_power_by_draw_duration", 0);
}

/// 规范化 `minecraft:use_modifiers` 组件，补齐默认值。
///
/// Normalizes the `minecraft:use_modifiers` component, filling in default
/// values.
///
/// - `value`: 待规范化的 NBT 值
fn normalize_use_modifiers(value: &mut NbtValue) {
    let Some(compound) = value.as_compound_mut() else {
        return;
    };
    insert_default_byte(compound, "emit_vibrations", 1);
    insert_default_float(compound, "movement_modifier", 1.0);
    normalize_float_field(compound, "movement_modifier");
    normalize_float_field(compound, "use_duration");
    if !compound.contains_key("start_using") {
        compound.insert("start_using", NbtValue::String("always".to_string()));
    }
}

/// 规范化可修复/可存储物品组件中的物品引用列表。
///
/// Normalizes the item reference lists in repairable/storage-item components.
///
/// - `value`: 待规范化的 NBT 值
fn normalize_item_reference_lists(value: &mut NbtValue) {
    let Some(compound) = value.as_compound_mut() else {
        return;
    };
    for key in ["allowed_items", "banned_items"] {
        normalize_named_item_list(compound, key);
    }
    if let Some(NbtValue::List(repair_items)) = compound.get_mut("repair_items") {
        for repair_item in repair_items {
            let Some(repair_compound) = repair_item.as_compound_mut() else {
                continue;
            };
            normalize_named_item_list(repair_compound, "items");
        }
    }
}

/// 将命名物品列表中的字符串条目转换为 `{ "name": ... }` 结构。
///
/// Converts plain string entries of a named item list into
/// `{ "name": ... }` structures.
///
/// - `compound`: 所属复合标签
/// - `key`: 列表字段名
fn normalize_named_item_list(compound: &mut CompoundNbt, key: &str) {
    let Some(NbtValue::List(items)) = compound.get_mut(key) else {
        return;
    };
    for item in items {
        let NbtValue::String(name) = item else {
            continue;
        };
        let mut named = CompoundNbt::new(None);
        named.insert("name", NbtValue::String(name.clone()));
        *item = NbtValue::Compound(named);
    }
}

/// 在字段缺失时插入字节型默认值。
///
/// Inserts a byte default value when the field is missing.
///
/// - `compound`: 目标复合标签
/// - `key`: 字段名
/// - `value`: 默认值
fn insert_default_byte(compound: &mut CompoundNbt, key: &str, value: i8) {
    if !compound.contains_key(key) {
        compound.insert(key, NbtValue::Byte(value));
    }
}

/// 在字段缺失时插入浮点型默认值。
///
/// Inserts a float default value when the field is missing.
///
/// - `compound`: 目标复合标签
/// - `key`: 字段名
/// - `value`: 默认值
fn insert_default_float(compound: &mut CompoundNbt, key: &str, value: f32) {
    if !compound.contains_key(key) {
        compound.insert(key, NbtValue::Float(value));
    }
}

/// 将数值字段统一转换为浮点型。
///
/// Converts a numeric field to a float value.
///
/// - `compound`: 目标复合标签
/// - `key`: 字段名
fn normalize_float_field(compound: &mut CompoundNbt, key: &str) {
    let Some(value) = compound.get(key).cloned() else {
        return;
    };
    match value {
        NbtValue::Byte(value) => {
            compound.insert(key, NbtValue::Float(value as f32));
        }
        NbtValue::Short(value) => {
            compound.insert(key, NbtValue::Float(value as f32));
        }
        NbtValue::Int(value) => {
            compound.insert(key, NbtValue::Float(value as f32));
        }
        NbtValue::Long(value) => {
            compound.insert(key, NbtValue::Float(value as f32));
        }
        NbtValue::Double(value) => {
            compound.insert(key, NbtValue::Float(value as f32));
        }
        _ => {}
    }
}

/// 读取组件中的布尔值，兼容标量与 `{ "value": ... }` 两种写法。
///
/// Reads a boolean value from a component, accepting both the scalar form and
/// the `{ "value": ... }` form.
///
/// - `map`: 物品组件映射
/// - `key`: 组件键
/// - `default`: 缺省值
fn component_bool(map: &Map<String, Value>, key: &str, default: bool) -> bool {
    map.get(key)
        .and_then(value_bool)
        .or_else(|| {
            map.get(key)
                .and_then(|value| value_nested_bool(value, "value"))
        })
        .unwrap_or(default)
}

/// 读取组件中的 32 位整数，兼容标量与 `{ "value": ... }` 两种写法。
///
/// Reads a 32-bit integer from a component, accepting both the scalar form and
/// the `{ "value": ... }` form.
///
/// - `map`: 物品组件映射
/// - `key`: 组件键
/// - `default`: 缺省值
fn component_i32(map: &Map<String, Value>, key: &str, default: i32) -> i32 {
    map.get(key)
        .and_then(value_i32)
        .or_else(|| {
            map.get(key)
                .and_then(|value| value_nested_i32(value, "value"))
        })
        .unwrap_or(default)
}

/// 读取组件嵌套字段中的 32 位整数。
///
/// Reads a 32-bit integer from a nested field of a component.
///
/// - `map`: 物品组件映射
/// - `component_key`: 组件键
/// - `nested_key`: 嵌套字段名
/// - `default`: 缺省值
fn component_i32_nested(
    map: &Map<String, Value>,
    component_key: &str,
    nested_key: &str,
    default: i32,
) -> i32 {
    map.get(component_key)
        .and_then(|value| value_nested_i32(value, nested_key))
        .unwrap_or(default)
}

/// 读取组件嵌套字段中的字符串。
///
/// Reads a string from a nested field of a component.
///
/// - `map`: 物品组件映射
/// - `component_key`: 组件键
/// - `nested_key`: 嵌套字段名
/// - `default`: 缺省值
fn component_string_nested(
    map: &Map<String, Value>,
    component_key: &str,
    nested_key: &str,
    default: &str,
) -> String {
    map.get(component_key)
        .and_then(|value| value.as_object())
        .and_then(|object| object.get(nested_key))
        .and_then(|value| value.as_str())
        .unwrap_or(default)
        .to_string()
}

/// 将 `minecraft:use_animation` 映射为 Bedrock 的动画编号。
///
/// Maps `minecraft:use_animation` to the Bedrock animation id.
///
/// - `map`: 物品组件映射
fn component_use_animation_id(map: &Map<String, Value>) -> i32 {
    let value = map
        .get("minecraft:use_animation")
        .and_then(value_string)
        .or_else(|| {
            map.get("minecraft:use_animation")
                .and_then(|value| value_nested_string(value, "value"))
        });
    match value.as_deref() {
        Some("eat") => 1,
        Some("drink") => 2,
        Some("bow") => 4,
        Some("block") => 5,
        Some("camera") => 6,
        Some("spear") => 7,
        Some("spyglass") => 8,
        Some("crossbow") => 9,
        Some("brush") => 10,
        _ => 0,
    }
}

/// 计算物品的使用时长（以 tick 为单位）。
///
/// Computes the item use duration in ticks.
///
/// - `map`: 物品组件映射
fn component_use_duration_ticks(map: &Map<String, Value>) -> i32 {
    if let Some(duration) = map.get("minecraft:use_duration").and_then(value_f64) {
        return duration.round() as i32;
    }
    if let Some(duration) = map
        .get("minecraft:use_modifiers")
        .and_then(|value| value_nested_f64(value, "use_duration"))
    {
        return (duration * 20.0).round() as i32;
    }
    0
}

/// 从 JSON 值中提取布尔值。
///
/// Extracts a boolean value from a JSON value.
///
/// - `value`: JSON 值
fn value_bool(value: &Value) -> Option<bool> {
    value.as_bool()
}

/// 从 JSON 值中提取 32 位整数。
///
/// Extracts a 32-bit integer from a JSON value.
///
/// - `value`: JSON 值
fn value_i32(value: &Value) -> Option<i32> {
    value.as_i64().and_then(|value| i32::try_from(value).ok())
}

/// 从 JSON 值中提取浮点数。
///
/// Extracts a floating-point number from a JSON value.
///
/// - `value`: JSON 值
fn value_f64(value: &Value) -> Option<f64> {
    value.as_f64()
}

/// 从 JSON 值中提取字符串。
///
/// Extracts a string from a JSON value.
///
/// - `value`: JSON 值
fn value_string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

/// 从 JSON 对象的嵌套字段中提取布尔值。
///
/// Extracts a boolean value from a nested field of a JSON object.
///
/// - `value`: JSON 值
/// - `key`: 字段名
fn value_nested_bool(value: &Value, key: &str) -> Option<bool> {
    value.as_object()?.get(key)?.as_bool()
}

/// 从 JSON 对象的嵌套字段中提取 32 位整数。
///
/// Extracts a 32-bit integer from a nested field of a JSON object.
///
/// - `value`: JSON 值
/// - `key`: 字段名
fn value_nested_i32(value: &Value, key: &str) -> Option<i32> {
    value
        .as_object()?
        .get(key)?
        .as_i64()
        .and_then(|value| i32::try_from(value).ok())
}

/// 从 JSON 对象的嵌套字段中提取浮点数。
///
/// Extracts a floating-point number from a nested field of a JSON object.
///
/// - `value`: JSON 值
/// - `key`: 字段名
fn value_nested_f64(value: &Value, key: &str) -> Option<f64> {
    value.as_object()?.get(key)?.as_f64()
}

/// 从 JSON 对象的嵌套字段中提取字符串。
///
/// Extracts a string from a nested field of a JSON object.
///
/// - `value`: JSON 值
/// - `key`: 字段名
fn value_nested_string(value: &Value, key: &str) -> Option<String> {
    value.as_object()?.get(key)?.as_str().map(str::to_string)
}

/// 将 JSON 值转换为 NBT 值；`null` 无对应 NBT 表示，返回 `None`。
///
/// Converts a JSON value into an NBT value; `null` has no NBT counterpart and
/// yields `None`.
///
/// - `value`: JSON 值
fn json_value_to_nbt(value: &Value) -> Option<NbtValue> {
    match value {
        Value::Null => None,
        Value::Bool(value) => Some(NbtValue::Byte(if *value { 1 } else { 0 })),
        Value::Number(value) => json_number_to_nbt(value),
        Value::String(value) => Some(NbtValue::String(value.clone())),
        Value::Array(values) => {
            let values = values
                .iter()
                .filter_map(json_value_to_nbt)
                .collect::<Vec<_>>();
            Some(NbtValue::List(values))
        }
        Value::Object(map) => {
            let mut compound = CompoundNbt::new(None);
            for (key, value) in map {
                if let Some(value) = json_value_to_nbt(value) {
                    compound.insert(key, value);
                }
            }
            Some(NbtValue::Compound(compound))
        }
    }
}

/// 将 JSON 数字转换为最合适的 NBT 数值类型。
///
/// Converts a JSON number into the most suitable NBT numeric type.
///
/// - `value`: JSON 数字
fn json_number_to_nbt(value: &serde_json::Number) -> Option<NbtValue> {
    if let Some(value) = value.as_i64() {
        if let Ok(value) = i32::try_from(value) {
            Some(NbtValue::Int(value))
        } else {
            Some(NbtValue::Long(value))
        }
    } else if let Some(value) = value.as_u64() {
        if let Ok(value) = i32::try_from(value) {
            Some(NbtValue::Int(value))
        } else if let Ok(value) = i64::try_from(value) {
            Some(NbtValue::Long(value))
        } else {
            Some(NbtValue::Double(value as f64))
        }
    } else {
        value.as_f64().map(|value| NbtValue::Float(value as f32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version_control::json_budget::BudgetReader;
    use crate::{MinecraftJson, MinecraftJsonDeserializer};

    fn parse_item(json: &str) -> MinecraftItemSpawner {
        match serde_json::from_reader::<_, MinecraftJsonDeserializer>(BudgetReader::new(
            json.as_bytes(),
        ))
        .unwrap()
        .get()
        {
            MinecraftJson::MinecraftItemSpawner(item) => item,
            _ => panic!("expected minecraft:item"),
        }
    }

    /// 原版工具补的 item JSON 下发的耐久载荷与数据驱动物品同形。
    ///
    /// Legacy tools ship the same durability payload shape as data-driven items.
    ///
    /// 原版工具不是数据驱动物品（无 `minecraft:icon`、`format_version` 低于 1.20），
    /// 因此 `item_properties` / `item_tags` 不会被注入；它只带自己声明的那一条
    /// `minecraft:durability`。这与仓库现有的 legacy 食物完全同类
    /// （`apple.json` 今天就在下发 `minecraft:food`）。
    ///
    /// Legacy tools are not data-driven (no `minecraft:icon`, `format_version`
    /// below 1.20), so `item_properties` / `item_tags` are never injected; they
    /// ship exactly the one `minecraft:durability` they declare. This is the same
    /// class as the existing legacy food items (`apple.json` already ships
    /// `minecraft:food` today).
    /// 随包食物 JSON 必须真正解析出语义组件（回归：`apple.json` 缺
    /// `can_always_eat`、蜂蜜瓶写数值型 `saturation_modifier` 时，整条
    /// `minecraft:food` 会静默解析失败，物品变成"不可吃"）。
    ///
    /// Shipped food JSON must actually yield semantic components (regression:
    /// `apple.json` omits `can_always_eat` and the honey bottle writes a numeric
    /// `saturation_modifier`; either made the whole `minecraft:food` component
    /// fail silently, turning the item inedible).
    #[test]
    fn shipped_food_json_yields_food_and_use_duration() {
        let apple = parse_item(
            r#"{
              "format_version": "1.26.30",
              "minecraft:item": {
                "description": {
                  "identifier": "minecraft:apple",
                  "menu_category": { "category": "items" }
                },
                "components": {
                  "minecraft:display_name": { "value": "item.apple.name" },
                  "minecraft:food": {
                    "nutrition": 4,
                    "saturation_modifier": 0.3
                  },
                  "minecraft:icon": { "textures": { "default": "apple" } },
                  "minecraft:tags": { "tags": ["minecraft:is_food"] },
                  "minecraft:use_animation": { "value": "eat" },
                  "minecraft:use_modifiers": {
                    "start_using": "always",
                    "use_duration": 1.6,
                    "movement_modifier": 0.35
                  }
                }
              }
            }"#,
        );
        let components = apple.components.as_ref().expect("apple components");
        let food = components.get::<Food>().expect("apple food parses");
        assert_eq!(food.nutrition, 4);
        assert!(!food.can_always_eat);
        // "low" => 0.3
        assert!((food.saturation_modifier.ratio() - 0.3).abs() < 1e-6);
        assert_eq!(components.use_duration_ticks(), Some(32));

        let honey = parse_item(
            r#"{
              "format_version": "1.14",
              "minecraft:item": {
                "description": { "identifier": "minecraft:honey_bottle" },
                "components": {
                  "minecraft:use_duration": 40,
                  "minecraft:max_stack_size": 16,
                  "minecraft:food": {
                    "nutrition": 6,
                    "saturation_modifier": "poor",
                    "can_always_eat": true,
                    "using_converts_to": "glass_bottle",
                    "remove_effects": ["poison"]
                  }
                }
              }
            }"#,
        );
        let components = honey.components.as_ref().expect("honey components");
        let food = components.get::<Food>().expect("honey food parses");
        assert!(food.can_always_eat);
        assert_eq!(food.nutrition, 6);
        // "poor" => 0.1
        assert!((food.saturation_modifier.ratio() - 0.1).abs() < 1e-6);
        assert_eq!(
            food.using_converts_to
                .as_ref()
                .map(|ident| match ident {
                    crate::ident::item_ident::MinecraftItemIdent::ItemName(name) => name.clone(),
                }),
            Some("glass_bottle".to_string())
        );
        assert_eq!(components.use_duration_ticks(), Some(40));
    }

    #[test]
    fn legacy_tool_ships_durability_like_data_driven_items() {
        let tool = parse_item(
            r#"{
              "format_version": "1.10.0",
              "minecraft:item": {
                "description": { "identifier": "minecraft:wooden_pickaxe" },
                "components": {
                  "minecraft:durability": { "max_durability": 60 }
                }
              }
            }"#,
        );
        let tag = tool.to_network_component_tag();
        let components = tag
            .get("components")
            .and_then(|value| value.as_compound())
            .expect("components compound");
        assert!(
            components.contains_key("minecraft:durability"),
            "legacy tool ships the official component: {components:?}"
        );
        let durability = compound(components.get("minecraft:durability").unwrap());
        assert!(
            matches!(durability.get("max_durability"), Some(NbtValue::Int(60))),
            "max_durability: {:?}",
            durability.get("max_durability")
        );
        // Tools omit `damage_chance`; the payload therefore carries only the cap.
        assert!(
            durability.get("damage_chance").is_none(),
            "tools rely on the 100% default: {:?}",
            durability.get("damage_chance")
        );
        // No data-driven extras leak in.
        assert!(!components.contains_key("item_properties"));
        assert!(!components.contains_key("item_tags"));
    }

    /// 数据驱动物品（带 `minecraft:icon`）仍照常下发 `minecraft:durability`。
    ///
    /// Data-driven items (with `minecraft:icon`) still ship `minecraft:durability`.
    #[test]
    fn data_driven_item_still_ships_durability() {
        // Shipped JSON may be JSONC; strip comments exactly like the pack loader does.
        let raw = r#"{
          "format_version": "1.21.100",
          "minecraft:item": {
            "description": { "identifier": "minecraft:diamond_spear" },
            "components": {
              "minecraft:icon": { "textures": { "default": "diamond_spear" } },
              // JSONC comment should be stripped by StripComments
              "minecraft:durability": {
                "max_durability": 1560,
                "damage_chance": { "min": 0, "max": 100 }
              }
            }
          }
        }"#;
        let item = match serde_json::from_reader::<_, MinecraftJsonDeserializer>(
            json_comments::StripComments::new(raw.as_bytes()),
        )
        .unwrap()
        .get()
        {
            MinecraftJson::MinecraftItemSpawner(item) => item,
            _ => panic!("expected minecraft:item"),
        };
        let tag = item.to_network_component_tag();
        let components = tag
            .get("components")
            .and_then(|value| value.as_compound())
            .expect("components compound");
        assert!(
            components.contains_key("minecraft:durability"),
            "data-driven items keep the official component"
        );
    }



    fn compound(value: &NbtValue) -> &CompoundNbt {
        value.as_compound().expect("expected compound")
    }

    #[test]
    fn modern_item_json_builds_shaped_component_tag() {
        let item = parse_item(
            r#"{
              "format_version": "1.26.30",
              "minecraft:item": {
                "description": {
                  "identifier": "minecraft:apple",
                  "menu_category": { "category": "items" }
                },
                "components": {
                  "minecraft:display_name": { "value": "item.apple.name" },
                  "minecraft:food": {
                    "nutrition": 4,
                    "saturation_modifier": 0.3
                  },
                  "minecraft:icon": {
                    "textures": { "default": "apple" }
                  },
                  "minecraft:tags": {
                    "tags": [ "minecraft:is_food" ]
                  },
                  "minecraft:use_animation": { "value": "eat" },
                  "minecraft:use_modifiers": {
                    "start_using": "always",
                    "use_duration": 1.6,
                    "movement_modifier": 0.35
                  }
                }
              }
            }"#,
        );

        let tag = item.to_network_component_tag();
        let components = compound(tag.get("components").unwrap());
        let item_properties = compound(components.get("item_properties").unwrap());
        assert!(item_properties.contains_key("minecraft:icon"));
        assert_eq!(
            item_properties
                .get("use_animation")
                .and_then(NbtValue::as_i32),
            Some(1)
        );
        assert_eq!(
            item_properties
                .get("use_duration")
                .and_then(NbtValue::as_i32),
            Some(32)
        );

        let item_tags = components
            .get("item_tags")
            .and_then(NbtValue::as_list)
            .unwrap();
        assert_eq!(item_tags.len(), 1);
        assert_eq!(
            item_tags[0].as_string().map(String::as_str),
            Some("minecraft:is_food")
        );

        let food = compound(components.get("minecraft:food").unwrap());
        assert!(matches!(
            food.get("using_converts_to"),
            Some(NbtValue::Compound(value)) if value.is_empty()
        ));
    }

    #[test]
    fn legacy_item_json_keeps_legacy_component_shape() {
        let item = parse_item(
            r#"{
              "format_version": "1.10",
              "minecraft:item": {
                "description": {
                  "identifier": "minecraft:beetroot_soup"
                },
                "components": {
                  "minecraft:use_duration": 32,
                  "minecraft:max_stack_size": 1,
                  "minecraft:food": {
                    "nutrition": 6,
                    "saturation_modifier": "normal",
                    "using_converts_to": "bowl"
                  }
                }
              }
            }"#,
        );

        let tag = item.to_network_component_tag();
        let components = compound(tag.get("components").unwrap());
        assert!(!components.contains_key("item_properties"));
        assert_eq!(
            components
                .get("minecraft:max_stack_size")
                .and_then(NbtValue::as_i32),
            Some(1)
        );

        let food = compound(components.get("minecraft:food").unwrap());
        assert_eq!(
            food.get("cooldown_time").and_then(NbtValue::as_i32),
            Some(0)
        );
        assert_eq!(
            food.get("cooldown_type")
                .and_then(NbtValue::as_string)
                .map(String::as_str),
            Some("")
        );
        assert_eq!(
            food.get("on_use_action").and_then(NbtValue::as_i32),
            Some(-1)
        );
        assert_eq!(
            food.get("using_converts_to")
                .and_then(NbtValue::as_string)
                .map(String::as_str),
            Some("bowl")
        );
    }

    #[test]
    fn item_component_table_builds_dense_table_from_spawners() {
        use crate::item::component::Food;
        use crate::version_control::runtime::MinecraftRuntimeJson;
        use std::collections::HashMap;

        let spawner = parse_item(
            r#"{
              "format_version": "1.26.30",
              "minecraft:item": {
                "description": { "identifier": "minecraft:apple" },
                "components": {
                  "minecraft:food": {
                    "nutrition": 4,
                    "saturation_modifier": "normal",
                    "can_always_eat": false
                  }
                }
              }
            }"#,
        );
        let mut manager = MinecraftRuntimeManager::new(vec![MinecraftRuntimeJson {
            name: "minecraft:apple".to_string(),
            id: 257,
            version: 1,
            component_based: true,
        }]);
        let mut map = HashMap::new();
        map.insert("minecraft:apple".to_string(), spawner);
        manager.push_item_map(map);

        let mut table = ItemComponentTable::new();
        table.build(&manager);

        // Dense runtime_id index: slot 257 has components with queryable Food semantics.
        assert!(table.has::<Food>(257));
        let food = table.get::<Food>(257).expect("apple should be food");
        assert_eq!(food.nutrition, 4);
        // Hole indices without defined components return None instead of panicking.
        assert!(!table.has::<Food>(999));
        assert_eq!(table.count(), 1);
    }

    #[test]
    fn fuel_component_parses_duration_seconds() {
        let spawner: MinecraftItemSpawner = serde_json::from_value(serde_json::json!({
            "description": { "identifier": "minecraft:coal" },
            "components": { "minecraft:fuel": { "duration": 80.0 } }
        }))
        .expect("fuel spawner");
        let fuel = spawner
            .components
            .as_ref()
            .and_then(|components| components.get::<component::Fuel>())
            .expect("coal should be fuel");
        assert_eq!(fuel.duration, 80.0);
    }

    /// 端到端测试：通过 `VersionPackLoader` 加载自建临时版本包并按**网络运行时 id**
    /// 查到食物、桶、燃料与剑组件。
    ///
    /// End-to-end test: loads a self-built temporary version pack via
    /// `VersionPackLoader` and resolves food, bucket, fuel, and sword components
    /// by **network runtime id**.
    #[test]
    fn real_version_pack_compiles_food_components() {
        use crate::version_control::loader::VersionPackLoader;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempRoot(std::path::PathBuf);
        impl Drop for TempRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "sc_item_comp_pack_test_{}_{seq}",
            std::process::id()
        ));
        let _guard = TempRoot(root.clone());
        let _ = std::fs::remove_dir_all(&root);
        let pack_dir = root.join("test_pack");
        let bp_items = pack_dir.join("behavior_packs/vanilla/items");
        std::fs::create_dir_all(pack_dir.join("definitions")).unwrap();
        std::fs::create_dir_all(&bp_items).unwrap();
        std::fs::write(
            pack_dir.join("manifest.json"),
            r#"{"name":"TestPack","description":"test","authors":[],"minecraft_version":"1.26.40","protocol_version":2168}"#,
        )
        .unwrap();
        std::fs::write(
            pack_dir.join("definitions/runtime.json"),
            r#"[
                {"name":"minecraft:apple","id":285,"version":2,"componentBased":true},
                {"name":"minecraft:bucket","id":360,"version":2,"componentBased":false},
                {"name":"minecraft:water_bucket","id":361,"version":2,"componentBased":false},
                {"name":"minecraft:lava_bucket","id":362,"version":2,"componentBased":false},
                {"name":"minecraft:flint_and_steel","id":299,"version":2,"componentBased":false},
                {"name":"minecraft:wooden_sword","id":308,"version":2,"componentBased":false},
                {"name":"minecraft:netherite_sword","id":604,"version":2,"componentBased":false}
            ]"#,
        )
        .unwrap();
        std::fs::write(pack_dir.join("definitions/attributes.json"), b"{}").unwrap();
        std::fs::write(pack_dir.join("definitions/entity_identifiers.nbt"), b"\x00").unwrap();
        std::fs::write(
            pack_dir.join("behavior_packs/vanilla/manifest.json"),
            r#"{"format_version":2,"header":{"name":"vanilla","uuid":"00000000-0000-0000-0000-000000000010","version":[1,0,0]}}"#,
        )
        .unwrap();
        let items: [(&str, &str); 7] = [
            (
                "apple.json",
                r#"{"format_version":"1.26.30","minecraft:item":{"description":{"identifier":"minecraft:apple"},"components":{"minecraft:food":{"nutrition":4,"saturation_modifier":0.3},"minecraft:use_modifiers":{"start_using":"always","use_duration":1.6}}}}"#,
            ),
            (
                "bucket.json",
                r#"{"format_version":"1.21.100","minecraft:item":{"description":{"identifier":"minecraft:bucket"},"components":{"sc:bucket":{"infinite":false,"fills":{"water":"minecraft:water_bucket","lava":"minecraft:lava_bucket"}}}}}"#,
            ),
            (
                "water_bucket.json",
                r#"{"format_version":"1.21.100","minecraft:item":{"description":{"identifier":"minecraft:water_bucket"},"components":{"sc:use_place_block":{"block":"minecraft:water","sound":"bucket.empty.water","cost":"replace","replace_with":"minecraft:bucket"}}}}"#,
            ),
            (
                "lava_bucket.json",
                r#"{"format_version":"1.21.100","minecraft:item":{"description":{"identifier":"minecraft:lava_bucket"},"components":{"minecraft:fuel":{"duration":1000.0},"sc:use_place_block":{"block":"minecraft:lava","sound":"bucket.empty.lava","cost":"replace","replace_with":"minecraft:bucket"}}}}"#,
            ),
            (
                "flint_and_steel.json",
                r#"{"format_version":"1.21.100","minecraft:item":{"description":{"identifier":"minecraft:flint_and_steel"},"components":{"sc:use_place_block":{"block":"minecraft:fire","sound":"fire.ignite","cost":"durability","require_solid_below":true}}}}"#,
            ),
            (
                "wooden_sword.json",
                r#"{"format_version":"1.10.0","minecraft:item":{"description":{"identifier":"minecraft:wooden_sword"},"components":{"sc:sword":true}}}"#,
            ),
            (
                "netherite_sword.json",
                r#"{"format_version":"1.10.0","minecraft:item":{"description":{"identifier":"minecraft:netherite_sword"},"components":{"sc:sword":true}}}"#,
            ),
        ];
        for (file, body) in items {
            std::fs::write(bp_items.join(file), body).unwrap();
        }

        let versions = VersionPackLoader::new(&root).get_versions();
        let mut selected = versions
            .into_iter()
            .max_by_key(|version| version.manifest.protocol_version)
            .expect("version pack");
        let mut manager = MinecraftRuntimeManager::new(selected.take_runtime_id());
        let mut packs = selected.take_behavior_packs();
        packs.sort_by_key(|(left, _)| *left);
        for (_, pack) in packs {
            manager.push_item_map(pack.items);
        }

        let mut table = ItemComponentTable::new();
        table.build(&manager);
        let apple = manager
            .get_runtime_id("minecraft:apple")
            .expect("apple runtime id") as u16;
        let food = table
            .get::<crate::item::component::Food>(apple)
            .expect("apple food by network runtime id");
        assert_eq!(food.nutrition, 4);
        assert!((food.saturation_modifier.ratio() - 0.3).abs() < 1e-6);
        assert_eq!(table.use_duration_ticks(apple), Some(32));
        assert_eq!(apple, 285, "apple is item id 285 on the wire");

        let empty_bucket_id = manager
            .get_runtime_id("minecraft:bucket")
            .expect("bucket runtime id") as u16;
        let empty_bucket = table
            .get::<crate::item::component::Bucket>(empty_bucket_id)
            .expect("empty bucket sc:bucket");
        assert!(!empty_bucket.infinite);
        assert_eq!(
            empty_bucket.fills.get("water").map(String::as_str),
            Some("minecraft:water_bucket")
        );
        assert_eq!(
            empty_bucket.fills.get("lava").map(String::as_str),
            Some("minecraft:lava_bucket")
        );

        let water_bucket_id = manager
            .get_runtime_id("minecraft:water_bucket")
            .expect("water_bucket runtime id") as u16;
        let water_bucket = table
            .get::<crate::item::component::UsePlaceBlock>(water_bucket_id)
            .expect("water_bucket sc:use_place_block");
        assert_eq!(water_bucket.block, "minecraft:water");
        assert_eq!(water_bucket.sound.as_deref(), Some("bucket.empty.water"));
        assert_eq!(water_bucket.effective_cost(), UsePlaceCost::Replace);
        assert_eq!(
            water_bucket.replace_with.as_deref(),
            Some("minecraft:bucket")
        );

        let lava_bucket_id = manager
            .get_runtime_id("minecraft:lava_bucket")
            .expect("lava_bucket runtime id") as u16;
        let lava_bucket = table
            .get::<crate::item::component::UsePlaceBlock>(lava_bucket_id)
            .expect("lava_bucket sc:use_place_block");
        assert_eq!(lava_bucket.block, "minecraft:lava");
        assert_eq!(lava_bucket.sound.as_deref(), Some("bucket.empty.lava"));
        assert_eq!(lava_bucket.effective_cost(), UsePlaceCost::Replace);
        assert_eq!(lava_bucket.replace_with.as_deref(), Some("minecraft:bucket"));
        assert!(table.has::<crate::item::component::Fuel>(lava_bucket_id));

        let flint_id = manager
            .get_runtime_id("minecraft:flint_and_steel")
            .expect("flint_and_steel runtime id") as u16;
        let flint = table
            .get::<crate::item::component::UsePlaceBlock>(flint_id)
            .expect("flint_and_steel sc:use_place_block");
        assert_eq!(flint.block, "minecraft:fire");
        assert_eq!(flint.sound.as_deref(), Some("fire.ignite"));
        assert_eq!(flint.effective_cost(), UsePlaceCost::Durability);
        assert!(flint.require_solid_below);

        for sword_name in ["minecraft:wooden_sword", "minecraft:netherite_sword"] {
            let sid = manager
                .get_runtime_id(sword_name)
                .unwrap_or_else(|| panic!("{sword_name} runtime id")) as u16;
            assert_eq!(
                table.get::<crate::item::component::Sword>(sid),
                Some(crate::item::component::Sword(true)),
                "{sword_name} must declare sc:sword"
            );
        }
    }

    #[test]
    fn sc_bucket_and_sword_parse_and_never_leak_to_network_nbt() {
        let empty = parse_item(
            r#"{
                "format_version": "1.21.100",
                "minecraft:item": {
                    "description": { "identifier": "test:custom_bucket" },
                    "components": {
                        "sc:bucket": {
                            "infinite": false,
                            "fills": { "water": "test:custom_water_bucket" }
                        }
                    }
                }
            }"#,
        );
        let comps = empty.components.as_ref().unwrap();
        let b = comps.get::<Bucket>().expect("sc:bucket parses");
        assert!(!b.infinite);
        assert_eq!(b.fills.get("water").map(String::as_str), Some("test:custom_water_bucket"));
        let empty_net = empty.to_network_component_tag();
        if let Some(NbtValue::Compound(net_comps)) = empty_net.get("components") {
            assert!(!net_comps.contains_key("sc:bucket"));
        }

        let inf_lava = parse_item(
            r#"{
                "format_version": "1.21.100",
                "minecraft:item": {
                    "description": { "identifier": "test:inf_lava_bucket" },
                    "components": {
                        "minecraft:fuel": { "duration": 1000.0 },
                        "sc:use_place_block": {
                            "block": "minecraft:lava",
                            "sound": "bucket.empty.lava",
                            "cost": "none"
                        }
                    }
                }
            }"#,
        );
        let ic = inf_lava.components.as_ref().unwrap();
        let ib = ic.get::<UsePlaceBlock>().expect("sc:use_place_block parses");
        assert_eq!(ib.block, "minecraft:lava");
        assert_eq!(ib.sound.as_deref(), Some("bucket.empty.lava"));
        assert_eq!(ib.effective_cost(), UsePlaceCost::None);
        assert_eq!(ib.replace_with, None);
        let net_comps = inf_lava
            .to_network_component_tag()
            .get("components")
            .unwrap()
            .as_compound()
            .unwrap()
            .clone();
        assert!(!net_comps.contains_key("sc:use_place_block"));

        let sword_bool = parse_item(
            r#"{
                "format_version": "1.10.0",
                "minecraft:item": {
                    "description": { "identifier": "test:blade" },
                    "components": { "sc:sword": true }
                }
            }"#,
        );
        assert_eq!(
            sword_bool.components.as_ref().unwrap().get::<Sword>(),
            Some(Sword(true))
        );
        let sword_obj = parse_item(
            r#"{
                "format_version": "1.10.0",
                "minecraft:item": {
                    "description": { "identifier": "test:hilt" },
                    "components": { "sc:sword": {} }
                }
            }"#,
        );
        assert_eq!(
            sword_obj.components.as_ref().unwrap().get::<Sword>(),
            Some(Sword(true))
        );
        assert!(sword_bool
            .to_network_component_tag()
            .get("components")
            .is_none());
    }
}
