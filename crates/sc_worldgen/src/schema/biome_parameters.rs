//! 多噪声 6D 生物群系参数列表 Schema（对齐 Java `multi_noise_biome_source_parameter_list`）。
//!
//! Multi-noise biome source parameter list schema (canonical 6D/5D Java datapack format).

use serde::{Deserialize, Serialize};

/// 单轴气候区间（支持单个浮点数退化为 `[v, v]` 或 `[min, max]` 区间）。
///
/// Closed float parameter interval; accepts either scalar `v` or `[min, max]` in JSON.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ParameterInterval {
    pub min: f32,
    pub max: f32,
}

impl ParameterInterval {
    pub const fn point(v: f32) -> Self {
        Self { min: v, max: v }
    }

    pub const fn span(min: f32, max: f32) -> Self {
        Self { min, max }
    }

    /// Java 定点数归一化或连续空间中的区间距离平方贡献：若 `v` 在区间内为 0，否则为到最近端点的距离。
    #[inline]
    pub fn distance(self, v: f32) -> f32 {
        if v < self.min {
            self.min - v
        } else if v > self.max {
            v - self.max
        } else {
            0.0
        }
    }

    #[inline]
    pub fn hull(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

impl<'de> Deserialize<'de> for ParameterInterval {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawInterval {
            Scalar(f32),
            Span([f32; 2]),
        }
        match RawInterval::deserialize(deserializer)? {
            RawInterval::Scalar(v) => Ok(Self::point(v)),
            RawInterval::Span([min, max]) => Ok(Self::span(min, max)),
        }
    }
}

/// 6D 气候区间 + `offset` 权重惩罚。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClimateHyperCube {
    pub temperature: ParameterInterval,
    pub humidity: ParameterInterval,
    pub continentalness: ParameterInterval,
    pub erosion: ParameterInterval,
    pub weirdness: ParameterInterval,
    pub depth: ParameterInterval,
    #[serde(default)]
    pub offset: f32,
}

/// 单条 `MultiNoiseBiomeSourceParameterList` 记录。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BiomeParameterEntry {
    pub biome: String,
    pub parameters: ClimateHyperCube,
}

/// Java Datapack `multi_noise_biome_source_parameter_list` 文档。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MultiNoiseParameterListFile {
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub biomes: Vec<BiomeParameterEntry>,
}
