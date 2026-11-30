//! 有序装饰阶段（对齐 Vanilla `GenerationStep.Decoration` 与 Bedrock `placement_pass`）。

use sc_world::generation::identity::FeatureType;

/// 标准原版 11 个有序装饰 Pass（严格按从小到大顺序执行并仲裁碎片全序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum DecorationStep {
    RawGeneration = 0,
    Lakes = 1,
    LocalModifications = 2,
    UndergroundStructures = 3,
    SurfaceStructures = 4,
    Strongholds = 5,
    UndergroundOres = 6,
    UndergroundDecoration = 7,
    FluidSprings = 8,
    VegetalDecoration = 9,
    TopLayerModification = 10,
}

impl DecorationStep {
    pub const ALL: [Self; 11] = [
        Self::RawGeneration,
        Self::Lakes,
        Self::LocalModifications,
        Self::UndergroundStructures,
        Self::SurfaceStructures,
        Self::Strongholds,
        Self::UndergroundOres,
        Self::UndergroundDecoration,
        Self::FluidSprings,
        Self::VegetalDecoration,
        Self::TopLayerModification,
    ];

    /// 将 Bedrock `placement_pass` 名称映射为有序 [`DecorationStep`]。
    pub fn from_bedrock_pass(pass: &str) -> Self {
        match pass {
            "first_pass" => Self::RawGeneration,
            "before_underground_pass" => Self::Lakes,
            "underground_pass" => Self::UndergroundOres,
            "after_underground_pass" => Self::UndergroundDecoration,
            "before_surface_pass" => Self::LocalModifications,
            "surface_pass" => Self::VegetalDecoration,
            "after_surface_pass" => Self::VegetalDecoration,
            "before_sky_pass" | "sky_pass" | "after_sky_pass" | "final_pass" => {
                Self::TopLayerModification
            }
            _ => Self::VegetalDecoration,
        }
    }

    /// 映射到 `sc_world::generation::identity::FeatureType`。
    pub const fn to_feature_type(self) -> FeatureType {
        match self {
            Self::UndergroundOres => FeatureType::Ore,
            Self::UndergroundDecoration
            | Self::FluidSprings
            | Self::Lakes
            | Self::SurfaceStructures => FeatureType::UndergroundFeature,
            Self::VegetalDecoration => FeatureType::Tree,
            _ => FeatureType::GroundDecoration,
        }
    }
}
