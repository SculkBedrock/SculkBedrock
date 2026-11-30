//! 维度参数、数据驱动方言档案与生成器描述符构造。
//!
//! Dimension configuration, datapack schema dialect settings, and generator descriptor helpers.

use sc_world::generation::descriptor::{CellSettings, GeneratorDescriptor, DATA_VERSION};

/// 本次重构版三层世界生成器的稳定标识。
///
/// Stable generator identifier for the PumpkinMC-aligned three-layer generator.
pub const PUMPKIN_THREE_LAYER_GENERATOR_ID: &str = "pumpkin_three_layer_v1";

/// 算法语义版本号；每当确定性输出发生语义变化时递增。
///
/// Algorithmic version; bump whenever deterministic chunk output changes.
pub const PUMPKIN_THREE_LAYER_ALGORITHM_VERSION: u32 = 1;

/// 支持的维度类型。
///
/// Supported generator dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DimensionKind {
    Overworld,
    Nether,
    End,
}

impl DimensionKind {
    /// 根据 `noise_settings` 根标识推断所属维度。
    pub fn from_root_name(root: &str) -> Self {
        let lower = root.to_ascii_lowercase();
        if lower.contains("nether") {
            Self::Nether
        } else if lower.contains("end") {
            Self::End
        } else {
            Self::Overworld
        }
    }

    /// 对应的 `sc_world` 维度数值 ID。
    pub fn numeric_id(self) -> i32 {
        match self {
            Self::Overworld => 0,
            Self::Nether => 1,
            Self::End => 2,
        }
    }
}

/// JSON Schema 读取模式：优先支持标准 Java Datapack，并可兼容过渡期版本包键名。
///
/// JSON schema dialect preference for worldgen datapack loading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldgenSchemaMode {
    /// 优先解析标准 Java Datapack 格式，仅对未迁移的旧键做只读降维规范化。
    AutoPreferJavaDatapack,
    /// 严格要求标准 Java Datapack 格式，禁止旧键降维兼容。
    StrictJavaDatapack,
}

/// 单个维度编译后的基础地形尺寸与标志配置。
///
/// Compiled dimension shape and feature toggles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimensionConfig {
    pub dimension: DimensionKind,
    pub min_y: i32,
    pub height: i32,
    pub cell_size_xz: i32,
    pub cell_size_y: i32,
    pub sea_level: i32,
    pub aquifers_enabled: bool,
    pub ore_veins_enabled: bool,
    pub legacy_random_source: bool,
    pub default_block: String,
    pub default_fluid: String,
}

impl DimensionConfig {
    /// 构建主世界默认维度参数（当未提供覆盖时使用）。
    pub fn overworld_default() -> Self {
        Self {
            dimension: DimensionKind::Overworld,
            min_y: -64,
            height: 384,
            cell_size_xz: 4,
            cell_size_y: 8,
            sea_level: 63,
            aquifers_enabled: true,
            ore_veins_enabled: true,
            legacy_random_source: false,
            default_block: "minecraft:stone".to_string(),
            default_fluid: "minecraft:water".to_string(),
        }
    }

    /// 最大 Y 坐标（包含边界计算用 `min_y + height - 1`）。
    pub fn max_y_inclusive(&self) -> i32 {
        self.min_y + self.height - 1
    }

    /// 构造绑定存档兼容性的 [`GeneratorDescriptor`]。
    pub fn to_descriptor(
        &self,
        seed: i64,
        noise_settings_root: &str,
        data_closure_fingerprint: u64,
        registry_fingerprint: u64,
    ) -> GeneratorDescriptor {
        let mut desc = GeneratorDescriptor::new_builtin(
            seed,
            noise_settings_root,
            data_closure_fingerprint,
            registry_fingerprint,
            CellSettings {
                cell_size_xz: self.cell_size_xz.max(1) as u32,
                cell_height: self.cell_size_y.max(1) as u32,
                min_y: self.min_y,
                world_height: self.height.max(1) as u32,
            },
        );
        desc.generator_id = PUMPKIN_THREE_LAYER_GENERATOR_ID.to_string();
        desc.algorithm_version = PUMPKIN_THREE_LAYER_ALGORITHM_VERSION;
        desc.data_version = DATA_VERSION.to_string();
        desc
    }
}
