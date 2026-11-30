//! 标准 Java 数据包 DensityFunction AST（同时作为版本包兼容层降维后的统一 IR）。
//!
//! Canonical Java datapack `DensityFunction` AST serving as the unified IR for
//! both standard Java datapack JSONs and normalized version-pack schemas.

use serde::{Deserialize, Serialize};

/// 坐标轴枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoordinateAxis {
    X,
    Y,
    Z,
}

/// 距离度量（供 `distance_to_point` 使用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DistanceMetric {
    Euclidean,
    Manhattan,
    Chebyshev,
}

/// 缓存作用域类型，对齐 Java `DensityFunctions.Marker.Type`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CacheMarkerKind {
    Interpolated,
    FlatCache,
    Cache2d,
    CacheOnce,
    CacheAllInCell,
}

/// Java `weird_scaled_sampler` 稀有度映射类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RarityValueMapper {
    #[serde(rename = "type_1")]
    Type1,
    #[serde(rename = "type_2")]
    Type2,
}

/// 立方样条曲线嵌套值：既可以是标量常数值，也可以嵌套另一条样条曲线。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SplineValueSpec {
    Number(f64),
    Nested(Box<SplineSpec>),
}

/// 立方样条控制点。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplinePointSpec {
    pub location: f32,
    pub value: SplineValueSpec,
    pub derivative: f32,
}

/// 立方样条定义。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplineSpec {
    pub coordinate: Box<DensityNode>,
    pub points: Vec<SplinePointSpec>,
}

/// 统一密度函数抽象语法树节点（标准 Java Datapack 语义超集）。
///
/// Unified density function AST node supporting the full Java datapack specification
/// plus generalized piecewise/slice nodes normalized from pack sources.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DensityNode {
    /// 内联标量常数（`0.0`, `1.5` 等）。
    Constant(f64),
    /// 命名引用（`"minecraft:overworld/continents"`）。
    Reference(String),
    /// 结构化节点对象（先匹配标签，再经 `legacy_pack_adapter` 支持别名键）。
    Structured(Box<StructuredDensityNode>),
}

/// 带 `"type"` 标签的密度函数节点枚举。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StructuredDensityNode {
    Constant {
        argument: f64,
    },
    Abs {
        argument: DensityNode,
    },
    Square {
        argument: DensityNode,
    },
    Cube {
        argument: DensityNode,
    },
    HalfNegative {
        argument: DensityNode,
    },
    QuarterNegative {
        argument: DensityNode,
    },
    Squeeze {
        argument: DensityNode,
    },
    Negate {
        argument: DensityNode,
    },
    Invert {
        argument: DensityNode,
    },
    Add {
        argument1: DensityNode,
        argument2: DensityNode,
    },
    Sub {
        argument1: DensityNode,
        argument2: DensityNode,
    },
    Mul {
        argument1: DensityNode,
        argument2: DensityNode,
    },
    Div {
        argument1: DensityNode,
        argument2: DensityNode,
    },
    Min {
        argument1: DensityNode,
        argument2: DensityNode,
    },
    Max {
        argument1: DensityNode,
        argument2: DensityNode,
    },
    Lerp {
        alpha: DensityNode,
        first: DensityNode,
        second: DensityNode,
    },
    Clamp {
        input: DensityNode,
        min: f64,
        max: f64,
    },
    YClampedGradient {
        from_y: i32,
        to_y: i32,
        from_value: f64,
        to_value: f64,
    },
    AxisGradient {
        axis: CoordinateAxis,
        from_coordinate: i32,
        to_coordinate: i32,
        from_value: f64,
        to_value: f64,
    },
    Noise {
        noise: String,
        xz_scale: f64,
        y_scale: f64,
    },
    ShiftedNoise {
        noise: String,
        xz_scale: f64,
        y_scale: f64,
        shift_x: DensityNode,
        shift_y: DensityNode,
        shift_z: DensityNode,
    },
    ShiftA {
        argument: String,
    },
    ShiftB {
        argument: String,
    },
    Shift {
        argument: String,
    },
    OldBlendedNoise {
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    },
    WeirdScaledSampler {
        rarity_value_mapper: RarityValueMapper,
        noise: String,
        input: DensityNode,
    },
    IntervalSelect {
        input: DensityNode,
        thresholds: Vec<f64>,
        functions: Vec<DensityNode>,
    },
    Spline {
        spline: SplineSpec,
    },
    RangeChoice {
        input: DensityNode,
        min_inclusive: f64,
        max_exclusive: f64,
        when_in_range: DensityNode,
        when_out_of_range: DensityNode,
    },
    CacheMarker {
        kind: CacheMarkerKind,
        argument: DensityNode,
        cell_size_xz: Option<i32>,
        cell_size_y: Option<i32>,
    },
    BlendAlpha,
    BlendOffset,
    BlendDensity {
        argument: DensityNode,
    },
    Beardifier,
    EndIslands {
        include_main_island: bool,
    },
    Slice {
        axis: CoordinateAxis,
        coordinate: i32,
        input: DensityNode,
    },
    DistanceToPoint {
        metric: DistanceMetric,
        point: [f64; 3],
    },
    FindTopSurface {
        density: DensityNode,
        upper_bound: DensityNode,
        lower_bound: i32,
        cell_height: i32,
    },
}
