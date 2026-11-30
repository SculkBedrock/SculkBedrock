//! 数据驱动世界生成 JSON Schema 层（Java Datapack 为一等公民 + 过渡期版本包键名适配器）。
//!
//! Worldgen schema definitions with canonical Java Datapack JSON formats as first-class
//! types and a thin normalizing adapter for transitional version-pack payloads.

pub mod biome_parameters;
pub mod density_function;
pub mod java_to_bedrock_map;
pub mod legacy_pack_adapter;
pub mod noise;
pub mod noise_settings;
pub mod surface_rule;
pub mod vanilla_feature;
