//! 运行时方块索引与常用方块快速解析表。
//!
//! Block runtime ID caching and fast lookup table aligned with `sc_world::block_dictionary`.

use std::collections::HashMap;

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;

/// 生成器热路径持有的常用原版方块运行时 ID 集合，避免区块循环内重复字符串查找。
///
/// Hot-path runtime IDs for frequently placed blocks, resolved once at worldgen construction.
#[derive(Clone, Copy, Debug)]
pub struct BuiltinBlockIds {
    pub air: BlockRuntimeId,
    pub cave_air: BlockRuntimeId,
    pub water: BlockRuntimeId,
    pub lava: BlockRuntimeId,
    pub bedrock: BlockRuntimeId,
    pub stone: BlockRuntimeId,
    pub deepslate: BlockRuntimeId,
    pub netherrack: BlockRuntimeId,
    pub end_stone: BlockRuntimeId,
    pub grass_block: BlockRuntimeId,
    pub mycelium: BlockRuntimeId,
    pub dirt: BlockRuntimeId,
    pub coarse_dirt: BlockRuntimeId,
    pub sand: BlockRuntimeId,
    pub red_sand: BlockRuntimeId,
    pub sandstone: BlockRuntimeId,
    pub red_sandstone: BlockRuntimeId,
    pub gravel: BlockRuntimeId,
    pub clay: BlockRuntimeId,
    pub terracotta: BlockRuntimeId,
    pub snow_block: BlockRuntimeId,
    pub snow_layer: BlockRuntimeId,
    pub ice: BlockRuntimeId,
    pub packed_ice: BlockRuntimeId,
    pub blue_ice: BlockRuntimeId,
    pub powder_snow: BlockRuntimeId,
    pub calcite: BlockRuntimeId,
    pub tuff: BlockRuntimeId,
    pub granite: BlockRuntimeId,
    pub copper_ore: BlockRuntimeId,
    pub deepslate_iron_ore: BlockRuntimeId,
    pub raw_copper_block: BlockRuntimeId,
    pub raw_iron_block: BlockRuntimeId,
    pub soul_sand: BlockRuntimeId,
    pub soul_soil: BlockRuntimeId,
    pub basalt: BlockRuntimeId,
    pub blackstone: BlockRuntimeId,
    pub crimson_nylium: BlockRuntimeId,
    pub warped_nylium: BlockRuntimeId,
    pub magma: BlockRuntimeId,
    pub obsidian: BlockRuntimeId,
    pub oak_log: BlockRuntimeId,
    pub oak_leaves: BlockRuntimeId,
    pub birch_log: BlockRuntimeId,
    pub birch_leaves: BlockRuntimeId,
    pub spruce_log: BlockRuntimeId,
    pub spruce_leaves: BlockRuntimeId,
}

impl BuiltinBlockIds {
    /// 通过 `sc_world::block_dictionary` 解析全部常用方块，保证 FNV-1a 运行时 ID 一致。
    pub fn resolve_default() -> Self {
        let r = |name: &str| BlockRuntimeId(resolve_or_register_default(name));
        Self {
            air: BlockRuntimeId(air_runtime_id()),
            cave_air: BlockRuntimeId(air_runtime_id()),
            water: r("minecraft:water"),
            lava: r("minecraft:lava"),
            bedrock: r("minecraft:bedrock"),
            stone: r("minecraft:stone"),
            deepslate: r("minecraft:deepslate"),
            netherrack: r("minecraft:netherrack"),
            end_stone: r("minecraft:end_stone"),
            grass_block: r("minecraft:grass_block"),
            mycelium: r("minecraft:mycelium"),
            dirt: r("minecraft:dirt"),
            coarse_dirt: r("minecraft:coarse_dirt"),
            sand: r("minecraft:sand"),
            red_sand: r("minecraft:red_sand"),
            sandstone: r("minecraft:sandstone"),
            red_sandstone: r("minecraft:red_sandstone"),
            gravel: r("minecraft:gravel"),
            clay: r("minecraft:clay"),
            terracotta: r("minecraft:terracotta"),
            snow_block: r("minecraft:snow"),
            snow_layer: r("minecraft:snow_layer"),
            ice: r("minecraft:ice"),
            packed_ice: r("minecraft:packed_ice"),
            blue_ice: r("minecraft:blue_ice"),
            powder_snow: r("minecraft:powder_snow"),
            calcite: r("minecraft:calcite"),
            tuff: r("minecraft:tuff"),
            granite: r("minecraft:granite"),
            copper_ore: r("minecraft:copper_ore"),
            deepslate_iron_ore: r("minecraft:deepslate_iron_ore"),
            raw_copper_block: r("minecraft:raw_copper_block"),
            raw_iron_block: r("minecraft:raw_iron_block"),
            soul_sand: r("minecraft:soul_sand"),
            soul_soil: r("minecraft:soul_soil"),
            basalt: r("minecraft:basalt"),
            blackstone: r("minecraft:blackstone"),
            crimson_nylium: r("minecraft:crimson_nylium"),
            warped_nylium: r("minecraft:warped_nylium"),
            magma: r("minecraft:magma"),
            obsidian: r("minecraft:obsidian"),
            oak_log: r("minecraft:oak_log"),
            oak_leaves: r("minecraft:oak_leaves"),
            birch_log: r("minecraft:birch_log"),
            birch_leaves: r("minecraft:birch_leaves"),
            spruce_log: r("minecraft:spruce_log"),
            spruce_leaves: r("minecraft:spruce_leaves"),
        }
    }
}

/// 面向数据驱动规则的密集方块解析表，启动/编译期填充。
///
/// Compile-time / startup block table mapping string identifiers to dense indices and runtime IDs.
#[derive(Clone, Debug)]
pub struct BlockRegistryMap {
    names: Vec<String>,
    runtime_ids: Vec<BlockRuntimeId>,
    by_name: HashMap<String, u16>,
    pub builtins: BuiltinBlockIds,
}

impl Default for BlockRegistryMap {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockRegistryMap {
    /// 创建并预填充内置常用方块表。
    pub fn new() -> Self {
        let mut map = Self {
            names: Vec::with_capacity(128),
            runtime_ids: Vec::with_capacity(128),
            by_name: HashMap::with_capacity(128),
            builtins: BuiltinBlockIds::resolve_default(),
        };
        map.intern("minecraft:air");
        map
    }

    /// 规范化原版方块名称并解析运行时 ID，返回密集下标 `u16`。
    pub fn intern(&mut self, raw_name: &str) -> u16 {
        let canonical = normalize_block_name(raw_name);
        if let Some(&idx) = self.by_name.get(canonical) {
            return idx;
        }
        let runtime_id = if canonical == "minecraft:air" || canonical == "minecraft:cave_air" {
            self.builtins.air
        } else {
            BlockRuntimeId(resolve_or_register_default(canonical))
        };
        let idx = self.names.len() as u16;
        self.names.push(canonical.to_string());
        self.runtime_ids.push(runtime_id);
        self.by_name.insert(canonical.to_string(), idx);
        idx
    }

    /// 以密集下标获取运行时 ID。
    #[inline]
    pub fn runtime_id(&self, idx: u16) -> BlockRuntimeId {
        self.runtime_ids
            .get(idx as usize)
            .copied()
            .unwrap_or(self.builtins.air)
    }

    /// 按方块名直接解析（不缓存未见过的新名，用于非热路径查询）。
    pub fn resolve_name(&self, raw_name: &str) -> BlockRuntimeId {
        let canonical = normalize_block_name(raw_name);
        if let Some(&idx) = self.by_name.get(canonical) {
            return self.runtime_ids[idx as usize];
        }
        if canonical == "minecraft:air" || canonical == "minecraft:cave_air" {
            self.builtins.air
        } else {
            BlockRuntimeId(resolve_or_register_default(canonical))
        }
    }
}

/// 统一 Java / Bedrock 方块命名别名（例如 `snow_block` -> `snow`）。
pub fn normalize_block_name(name: &str) -> &str {
    match name {
        "minecraft:snow_block" => "minecraft:snow",
        "minecraft:cave_air" | "minecraft:void_air" => "minecraft:air",
        other => other,
    }
}
