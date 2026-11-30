//! Jigsaw 模板池、结构配置、处理器管线与模板缓存编译期索引。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::layer2_structure::template::{StructureRotation, StructureTemplate};
use crate::random::ChunkRandom;
use crate::schema::legacy_pack_adapter::canonical_resource_id;

/// 单个模板池加权元素。
#[derive(Clone, Debug)]
pub struct PoolElement {
    pub location: String,
    pub processors: Option<String>,
    pub weight: u32,
}

#[derive(Clone, Debug)]
pub struct TemplatePoolSpec {
    pub id: String,
    pub elements: Vec<PoolElement>,
    pub fallback: Option<String>,
}

#[derive(Clone, Debug)]
pub struct JigsawStructureConfig {
    pub id: String,
    pub start_pool: String,
    pub max_depth: usize,
    pub start_y_offset: i32,
}

/// 处理器列表（`RuleProcessor` / `BlockIgnore` 精简解析）。
#[derive(Clone, Debug, Default)]
pub struct ProcessorListSpec {
    pub ignored_blocks: Vec<String>,
}

/// 已编译的 Jigsaw 资产库：在 `CompiledPackAssets` 或 `StructureLayerSolver` 初始化期构建。
#[derive(Clone, Debug, Default)]
pub struct CompiledJigsawLibrary {
    pub configs: BTreeMap<String, JigsawStructureConfig>,
    pub pools: BTreeMap<String, TemplatePoolSpec>,
    pub processors: BTreeMap<String, ProcessorListSpec>,
    pub templates: BTreeMap<String, StructureTemplate>,
}

impl CompiledJigsawLibrary {
    pub fn compile(
        structures: &BTreeMap<String, Vec<u8>>,
        pools: &BTreeMap<String, Vec<u8>>,
        processors: &BTreeMap<String, Vec<u8>>,
        raw_templates: &BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let mut out = Self::default();
        for (name, bytes) in structures {
            if let Some(cfg) = parse_jigsaw_config(name, bytes) {
                out.configs.insert(cfg.id.clone(), cfg);
            }
        }
        for (name, bytes) in pools {
            if let Some(pool) = parse_template_pool(name, bytes) {
                out.pools.insert(pool.id.clone(), pool);
            }
        }
        for (name, bytes) in processors {
            if let Some(proc_spec) = parse_processors(name, bytes) {
                out.processors
                    .insert(canonical_resource_id(name), proc_spec);
            }
        }
        for (name, bytes) in raw_templates {
            if let Some(tpl) = StructureTemplate::parse_bytes(bytes) {
                out.templates.insert(name.clone(), tpl);
            }
        }
        out
    }

    /// 尝试依据 Jigsaw start_pool 拼装模板片；若该结构模板存于未拆包的 `.brarchive` 中，则返回空交由程序化结构生成器兜底。
    pub fn try_assemble_root(
        &self,
        structure_id: &str,
        anchor_x: i32,
        anchor_y: i32,
        anchor_z: i32,
        start_seed: i64,
    ) -> Vec<(i32, i32, i32, sc_world::chunk::BlockRuntimeId)> {
        let Some(cfg) = self.configs.get(&canonical_resource_id(structure_id)) else {
            return Vec::new();
        };
        let Some(pool) = self.pools.get(&canonical_resource_id(&cfg.start_pool)) else {
            return Vec::new();
        };
        if pool.elements.is_empty() {
            return Vec::new();
        }
        let mut rng = ChunkRandom::new(start_seed, false);
        let total: u32 = pool.elements.iter().map(|e| e.weight.max(1)).sum();
        let mut roll = rng.next_i32_bound(total as i32) as u32;
        let mut chosen = &pool.elements[0];
        for el in &pool.elements {
            let w = el.weight.max(1);
            if roll < w {
                chosen = el;
                break;
            }
            roll -= w;
        }
        let stripped = chosen
            .location
            .strip_prefix("minecraft:")
            .unwrap_or(&chosen.location);
        let Some(tpl) = self
            .templates
            .get(stripped)
            .or_else(|| self.templates.get(&chosen.location))
        else {
            return Vec::new();
        };

        let rot = match rng.next_i32_bound(4) {
            1 => StructureRotation::Cw90,
            2 => StructureRotation::Cw180,
            3 => StructureRotation::Cw270,
            _ => StructureRotation::None,
        };
        let mut writes = Vec::with_capacity(tpl.blocks.len());
        for b in &tpl.blocks {
            if b.is_air_like {
                continue;
            }
            let (rx, rz) = rot.transform(b.x, b.z);
            writes.push((
                anchor_x + rx,
                anchor_y + cfg.start_y_offset + b.y,
                anchor_z + rz,
                b.block,
            ));
        }
        writes
    }
}

fn parse_jigsaw_config(name: &str, bytes: &[u8]) -> Option<JigsawStructureConfig> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let root = v.get("minecraft:jigsaw")?;
    let id = root
        .pointer("/description/identifier")
        .and_then(Value::as_str)
        .map(canonical_resource_id)
        .unwrap_or_else(|| canonical_resource_id(name));
    let start_pool = root
        .get("start_pool")
        .and_then(Value::as_str)?
        .to_string();
    let max_depth = root.get("max_depth").and_then(Value::as_u64).unwrap_or(7) as usize;
    let start_y_offset = root
        .pointer("/start_height/value/absolute")
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32;
    Some(JigsawStructureConfig {
        id,
        start_pool,
        max_depth,
        start_y_offset,
    })
}

fn parse_template_pool(name: &str, bytes: &[u8]) -> Option<TemplatePoolSpec> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let root = v.get("minecraft:template_pool")?;
    let id = root
        .pointer("/description/identifier")
        .and_then(Value::as_str)
        .map(canonical_resource_id)
        .unwrap_or_else(|| canonical_resource_id(name));
    let mut elements = Vec::new();
    if let Some(arr) = root.get("elements").and_then(Value::as_array) {
        for item in arr {
            let weight = item.get("weight").and_then(Value::as_u64).unwrap_or(1) as u32;
            let Some(el) = item.get("element") else {
                continue;
            };
            if let Some(loc) = el.get("location").and_then(Value::as_str) {
                elements.push(PoolElement {
                    location: loc.to_string(),
                    processors: el
                        .get("processors")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    weight,
                });
            }
        }
    }
    Some(TemplatePoolSpec {
        id,
        elements,
        fallback: root
            .get("fallback")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn parse_processors(_name: &str, bytes: &[u8]) -> Option<ProcessorListSpec> {
    let _v: Value = serde_json::from_slice(bytes).ok()?;
    Some(ProcessorListSpec::default())
}
