//! Java <-> Bedrock 生物群系名称映射与版本包 `biome_ids.json` 索引解析。
//!
//! Bidirectional mapping between Java datapack biome identifiers and Bedrock `biome_ids.json`.

use std::collections::HashMap;

/// Java Edition 原版生物群系名称到 Bedrock `biome_ids.json` 键名的标准化映射。
///
/// Maps canonical Java biome identifiers (as used in Java datapacks and `material_rule` JSONs)
/// to Bedrock `biome_ids.json` identifiers.
pub fn java_biome_to_bedrock(name: &str) -> &str {
    match name {
        "minecraft:badlands" => "minecraft:mesa",
        "minecraft:wooded_badlands" => "minecraft:mesa_plateau_stone",
        "minecraft:eroded_badlands" => "minecraft:mesa_bryce",
        "minecraft:snowy_plains" => "minecraft:ice_plains",
        "minecraft:ice_spikes" => "minecraft:ice_plains_spikes",
        "minecraft:snowy_taiga" => "minecraft:cold_taiga",
        "minecraft:snowy_beach" => "minecraft:cold_beach",
        "minecraft:stony_shore" => "minecraft:stone_beach",
        "minecraft:swamp" => "minecraft:swampland",
        "minecraft:dark_forest" => "minecraft:roofed_forest",
        "minecraft:dappled_forest" => "minecraft:forest",
        "minecraft:old_growth_birch_forest" => "minecraft:birch_forest_mutated",
        "minecraft:old_growth_pine_taiga" => "minecraft:mega_taiga",
        "minecraft:old_growth_spruce_taiga" => "minecraft:redwood_taiga_mutated",
        "minecraft:windswept_hills" => "minecraft:extreme_hills",
        "minecraft:windswept_gravelly_hills" => "minecraft:extreme_hills_mutated",
        "minecraft:windswept_forest" => "minecraft:extreme_hills_plus_trees",
        "minecraft:windswept_savanna" => "minecraft:savanna_mutated",
        "minecraft:sparse_jungle" => "minecraft:jungle_edge",
        "minecraft:mushroom_fields" => "minecraft:mushroom_island",
        "minecraft:mushroom_field_shore" => "minecraft:mushroom_island_shore",
        "minecraft:nether_wastes" => "minecraft:hell",
        "minecraft:soul_sand_valley" => "minecraft:soulsand_valley",
        "minecraft:end_highlands" | "minecraft:end_midlands" | "minecraft:small_end_islands"
        | "minecraft:end_barrens" => "minecraft:the_end",
        other => other,
    }
}

/// 与 `java_biome_to_bedrock` 相反：从 Bedrock 名称反推 Java 标准名（供规则匹配归一化）。
pub fn bedrock_biome_to_java(name: &str) -> &str {
    match name {
        "minecraft:mesa" => "minecraft:badlands",
        "minecraft:mesa_plateau_stone" => "minecraft:wooded_badlands",
        "minecraft:mesa_bryce" => "minecraft:eroded_badlands",
        "minecraft:ice_plains" => "minecraft:snowy_plains",
        "minecraft:ice_plains_spikes" => "minecraft:ice_spikes",
        "minecraft:cold_taiga" => "minecraft:snowy_taiga",
        "minecraft:cold_beach" => "minecraft:snowy_beach",
        "minecraft:stone_beach" => "minecraft:stony_shore",
        "minecraft:swampland" => "minecraft:swamp",
        "minecraft:roofed_forest" => "minecraft:dark_forest",
        "minecraft:birch_forest_mutated" => "minecraft:old_growth_birch_forest",
        "minecraft:mega_taiga" => "minecraft:old_growth_pine_taiga",
        "minecraft:redwood_taiga_mutated" => "minecraft:old_growth_spruce_taiga",
        "minecraft:extreme_hills" => "minecraft:windswept_hills",
        "minecraft:extreme_hills_mutated" => "minecraft:windswept_gravelly_hills",
        "minecraft:extreme_hills_plus_trees" => "minecraft:windswept_forest",
        "minecraft:savanna_mutated" => "minecraft:windswept_savanna",
        "minecraft:jungle_edge" => "minecraft:sparse_jungle",
        "minecraft:mushroom_island" => "minecraft:mushroom_fields",
        "minecraft:mushroom_island_shore" => "minecraft:mushroom_field_shore",
        "minecraft:hell" => "minecraft:nether_wastes",
        "minecraft:soulsand_valley" => "minecraft:soul_sand_valley",
        other => other,
    }
}

/// 版本包生物群系数字 ID 映射表。
///
/// Resolved biome identifier table built from `definitions/biome_ids.json`.
#[derive(Clone, Debug, Default)]
pub struct BiomeIdRegistry {
    by_name: HashMap<String, u32>,
    by_id: HashMap<u32, String>,
}

impl BiomeIdRegistry {
    /// 从 `definitions/biome_ids.json` 原始字节解析；若缺失则返回内建安全兜底映射。
    pub fn from_json_bytes(bytes: Option<&[u8]>) -> (Self, Vec<String>) {
        let mut reg = Self::default();
        let mut warnings = Vec::new();
        if let Some(raw) = bytes {
            match serde_json::from_slice::<HashMap<String, i32>>(raw) {
                Ok(parsed) => {
                    for (name, id) in parsed {
                        if id >= 0 {
                            let id_u32 = id as u32;
                            reg.by_name.insert(name.clone(), id_u32);
                            reg.by_id.entry(id_u32).or_insert(name);
                        }
                    }
                }
                Err(err) => {
                    warnings.push(format!("failed to parse biome_ids.json: {err}"));
                }
            }
        }
        if reg.by_name.is_empty() {
            reg.insert_fallback_defaults();
            if bytes.is_none() {
                warnings.push("biome_ids.json missing; using minimal fallback IDs".to_string());
            }
        }
        (reg, warnings)
    }

    /// 传入 Java 或 Bedrock 生物群系名，解析为对应数字 Biome ID（默认回退 Plains=1 或首个已注册）。
    pub fn resolve_id(&self, name: &str) -> u32 {
        if let Some(&id) = self.by_name.get(name) {
            return id;
        }
        let bedrock = java_biome_to_bedrock(name);
        if let Some(&id) = self.by_name.get(bedrock) {
            return id;
        }
        let java = bedrock_biome_to_java(name);
        if let Some(&id) = self.by_name.get(java) {
            return id;
        }
        self.by_name.get("minecraft:plains").copied().unwrap_or(1)
    }

    pub fn name_of(&self, id: u32) -> Option<&str> {
        self.by_id.get(&id).map(String::as_str)
    }

    /// 精确解析（Java 名 → Bedrock 别名 → 反向别名），不做 `plains` 兜底。
    pub fn try_resolve_id(&self, name: &str) -> Option<u32> {
        if let Some(&id) = self.by_name.get(name) {
            return Some(id);
        }
        let bedrock = java_biome_to_bedrock(name);
        if let Some(&id) = self.by_name.get(bedrock) {
            return Some(id);
        }
        let java = bedrock_biome_to_java(name);
        self.by_name.get(java).copied()
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    fn insert_fallback_defaults(&mut self) {
        const DEFAULTS: &[(&str, u32)] = &[
            ("minecraft:ocean", 0),
            ("minecraft:plains", 1),
            ("minecraft:desert", 2),
            ("minecraft:extreme_hills", 3),
            ("minecraft:forest", 4),
            ("minecraft:taiga", 5),
            ("minecraft:swampland", 6),
            ("minecraft:river", 7),
            ("minecraft:hell", 8),
            ("minecraft:the_end", 9),
        ];
        for &(name, id) in DEFAULTS {
            self.by_name.insert(name.to_string(), id);
            self.by_id.insert(id, name.to_string());
        }
    }
}
