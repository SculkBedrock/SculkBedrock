//! JSON Schema 双轨解析器：优先以标准 Java Datapack 格式读取，并在允许时对版本包旧键做轻量化降维规范化。
//!
//! Schema dialect parser: parses canonical Java datapack JSON first, and when enabled,
//! normalizes legacy pack keys (`left`/`right`, `gradient`, `cache`, `aquifers`, `material_rule`)
//! into the unified IR without duplicating evaluator logic.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::{DimensionKind, WorldgenSchemaMode};
use crate::error::WorldgenError;
use crate::schema::biome_parameters::{ClimateHyperCube, ParameterInterval};
use crate::schema::density_function::{
    CacheMarkerKind, CoordinateAxis, DensityNode, DistanceMetric, RarityValueMapper,
    SplinePointSpec, SplineSpec, SplineValueSpec, StructuredDensityNode,
};
use crate::schema::noise_settings::{NoiseRouterSpec, NoiseSettingsSpec, NoiseShapeSpec};
use crate::schema::surface_rule::{
    CaveSurface, SurfaceConditionSpec, SurfaceRuleNode, VerticalAnchorSpec,
};

/// 将任意密度函数 JSON 解析为标准 [`DensityNode`] IR。
pub fn parse_density_function_bytes(
    path: &str,
    bytes: &[u8],
    mode: WorldgenSchemaMode,
) -> Result<DensityNode, WorldgenError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| WorldgenError::AssetParse {
        path: path.to_string(),
        message: e.to_string(),
    })?;
    parse_density_value(path, &value, mode)
}

pub fn parse_density_value(
    path: &str,
    value: &Value,
    mode: WorldgenSchemaMode,
) -> Result<DensityNode, WorldgenError> {
    match value {
        Value::Number(n) => {
            let v = n.as_f64().ok_or_else(|| WorldgenError::AssetParse {
                path: path.to_string(),
                message: "density number out of f64 range".to_string(),
            })?;
            Ok(DensityNode::Constant(v))
        }
        Value::String(s) => Ok(DensityNode::Reference(s.clone())),
        Value::Object(obj) => {
            let ty = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "density object missing string `type`".to_string(),
                })?;
            let node = parse_structured_density(path, ty, obj, mode)?;
            Ok(DensityNode::Structured(Box::new(node)))
        }
        _ => Err(WorldgenError::AssetParse {
            path: path.to_string(),
            message: "expected number, string reference, or typed object".to_string(),
        }),
    }
}

fn require_field<'a>(
    path: &str,
    obj: &'a serde_json::Map<String, Value>,
    primary: &str,
    legacy_alias: Option<&str>,
    mode: WorldgenSchemaMode,
) -> Result<&'a Value, WorldgenError> {
    if let Some(v) = obj.get(primary) {
        return Ok(v);
    }
    if mode == WorldgenSchemaMode::AutoPreferJavaDatapack {
        if let Some(alias) = legacy_alias {
            if let Some(v) = obj.get(alias) {
                return Ok(v);
            }
        }
    }
    Err(WorldgenError::AssetParse {
        path: path.to_string(),
        message: format!("missing field `{primary}`"),
    })
}

fn as_f64(path: &str, field: &str, v: &Value) -> Result<f64, WorldgenError> {
    v.as_f64().ok_or_else(|| WorldgenError::AssetParse {
        path: path.to_string(),
        message: format!("field `{field}` must be numeric"),
    })
}

fn as_i32(path: &str, field: &str, v: &Value) -> Result<i32, WorldgenError> {
    v.as_i64()
        .and_then(|i| i32::try_from(i).ok())
        .ok_or_else(|| WorldgenError::AssetParse {
            path: path.to_string(),
            message: format!("field `{field}` must be integer"),
        })
}

fn as_str<'a>(path: &str, field: &str, v: &'a Value) -> Result<&'a str, WorldgenError> {
    v.as_str().ok_or_else(|| WorldgenError::AssetParse {
        path: path.to_string(),
        message: format!("field `{field}` must be string"),
    })
}

fn parse_structured_density(
    path: &str,
    ty: &str,
    obj: &serde_json::Map<String, Value>,
    mode: WorldgenSchemaMode,
) -> Result<StructuredDensityNode, WorldgenError> {
    let allow_legacy = mode == WorldgenSchemaMode::AutoPreferJavaDatapack;
    let unary = |key: &str, alias: Option<&str>| -> Result<DensityNode, WorldgenError> {
        let v = require_field(path, obj, key, alias, mode)?;
        parse_density_value(path, v, mode)
    };
    let binary = || -> Result<(DensityNode, DensityNode), WorldgenError> {
        let a = require_field(path, obj, "argument1", Some("left"), mode)?;
        let b = require_field(path, obj, "argument2", Some("right"), mode)?;
        Ok((
            parse_density_value(path, a, mode)?,
            parse_density_value(path, b, mode)?,
        ))
    };

    match ty {
        "minecraft:constant" => {
            let v = require_field(path, obj, "argument", None, mode)?;
            Ok(StructuredDensityNode::Constant {
                argument: as_f64(path, "argument", v)?,
            })
        }
        "minecraft:abs" => Ok(StructuredDensityNode::Abs {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:square" => Ok(StructuredDensityNode::Square {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:cube" => Ok(StructuredDensityNode::Cube {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:half_negative" => Ok(StructuredDensityNode::HalfNegative {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:quarter_negative" => Ok(StructuredDensityNode::QuarterNegative {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:squeeze" => Ok(StructuredDensityNode::Squeeze {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:negate" if allow_legacy => Ok(StructuredDensityNode::Negate {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:invert" => Ok(StructuredDensityNode::Invert {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:add" => {
            let (argument1, argument2) = binary()?;
            Ok(StructuredDensityNode::Add {
                argument1,
                argument2,
            })
        }
        "minecraft:sub" if allow_legacy => {
            let (argument1, argument2) = binary()?;
            Ok(StructuredDensityNode::Sub {
                argument1,
                argument2,
            })
        }
        "minecraft:mul" => {
            let (argument1, argument2) = binary()?;
            Ok(StructuredDensityNode::Mul {
                argument1,
                argument2,
            })
        }
        "minecraft:div" if allow_legacy => {
            let (argument1, argument2) = binary()?;
            Ok(StructuredDensityNode::Div {
                argument1,
                argument2,
            })
        }
        "minecraft:min" => {
            let (argument1, argument2) = binary()?;
            Ok(StructuredDensityNode::Min {
                argument1,
                argument2,
            })
        }
        "minecraft:max" => {
            let (argument1, argument2) = binary()?;
            Ok(StructuredDensityNode::Max {
                argument1,
                argument2,
            })
        }
        "minecraft:lerp" if allow_legacy => {
            let alpha = parse_density_value(
                path,
                require_field(path, obj, "alpha", None, mode)?,
                mode,
            )?;
            let first = parse_density_value(
                path,
                require_field(path, obj, "first", None, mode)?,
                mode,
            )?;
            let second = parse_density_value(
                path,
                require_field(path, obj, "second", None, mode)?,
                mode,
            )?;
            Ok(StructuredDensityNode::Lerp {
                alpha,
                first,
                second,
            })
        }
        "minecraft:clamp" => Ok(StructuredDensityNode::Clamp {
            input: unary("input", Some("argument"))?,
            min: as_f64(path, "min", require_field(path, obj, "min", None, mode)?)?,
            max: as_f64(path, "max", require_field(path, obj, "max", None, mode)?)?,
        }),
        "minecraft:y_clamped_gradient" => Ok(StructuredDensityNode::YClampedGradient {
            from_y: as_i32(path, "from_y", require_field(path, obj, "from_y", None, mode)?)?,
            to_y: as_i32(path, "to_y", require_field(path, obj, "to_y", None, mode)?)?,
            from_value: as_f64(
                path,
                "from_value",
                require_field(path, obj, "from_value", None, mode)?,
            )?,
            to_value: as_f64(
                path,
                "to_value",
                require_field(path, obj, "to_value", None, mode)?,
            )?,
        }),
        "minecraft:gradient" if allow_legacy => {
            let axis_val = require_field(path, obj, "axis", None, mode)?;
            let axis: CoordinateAxis =
                serde_json::from_value(axis_val.clone()).map_err(|e| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: e.to_string(),
                })?;
            let from_c = as_i32(
                path,
                "from_coordinate",
                require_field(path, obj, "from_coordinate", None, mode)?,
            )?;
            let to_c = as_i32(
                path,
                "to_coordinate",
                require_field(path, obj, "to_coordinate", None, mode)?,
            )?;
            let from_value = as_f64(
                path,
                "from_value",
                require_field(path, obj, "from_value", None, mode)?,
            )?;
            let to_value = as_f64(
                path,
                "to_value",
                require_field(path, obj, "to_value", None, mode)?,
            )?;
            if axis == CoordinateAxis::Y {
                Ok(StructuredDensityNode::YClampedGradient {
                    from_y: from_c,
                    to_y: to_c,
                    from_value,
                    to_value,
                })
            } else {
                Ok(StructuredDensityNode::AxisGradient {
                    axis,
                    from_coordinate: from_c,
                    to_coordinate: to_c,
                    from_value,
                    to_value,
                })
            }
        }
        "minecraft:noise" => {
            let noise = as_str(path, "noise", require_field(path, obj, "noise", None, mode)?)?
                .to_string();
            let xz_scale = as_f64(
                path,
                "xz_scale",
                require_field(path, obj, "xz_scale", None, mode)?,
            )?;
            let y_scale = as_f64(
                path,
                "y_scale",
                require_field(path, obj, "y_scale", None, mode)?,
            )?;
            if allow_legacy && (obj.contains_key("shift_x") || obj.contains_key("shift_z")) {
                let shift_x = obj
                    .get("shift_x")
                    .map(|v| parse_density_value(path, v, mode))
                    .transpose()?
                    .unwrap_or(DensityNode::Constant(0.0));
                let shift_y = obj
                    .get("shift_y")
                    .map(|v| parse_density_value(path, v, mode))
                    .transpose()?
                    .unwrap_or(DensityNode::Constant(0.0));
                let shift_z = obj
                    .get("shift_z")
                    .map(|v| parse_density_value(path, v, mode))
                    .transpose()?
                    .unwrap_or(DensityNode::Constant(0.0));
                Ok(StructuredDensityNode::ShiftedNoise {
                    noise,
                    xz_scale,
                    y_scale,
                    shift_x,
                    shift_y,
                    shift_z,
                })
            } else {
                Ok(StructuredDensityNode::Noise {
                    noise,
                    xz_scale,
                    y_scale,
                })
            }
        }
        "minecraft:shifted_noise" => Ok(StructuredDensityNode::ShiftedNoise {
            noise: as_str(path, "noise", require_field(path, obj, "noise", None, mode)?)?
                .to_string(),
            xz_scale: as_f64(
                path,
                "xz_scale",
                require_field(path, obj, "xz_scale", None, mode)?,
            )?,
            y_scale: as_f64(
                path,
                "y_scale",
                require_field(path, obj, "y_scale", None, mode)?,
            )?,
            shift_x: parse_density_value(
                path,
                require_field(path, obj, "shift_x", None, mode)?,
                mode,
            )?,
            shift_y: parse_density_value(
                path,
                require_field(path, obj, "shift_y", None, mode)?,
                mode,
            )?,
            shift_z: parse_density_value(
                path,
                require_field(path, obj, "shift_z", None, mode)?,
                mode,
            )?,
        }),
        "minecraft:shift_a" => Ok(StructuredDensityNode::ShiftA {
            argument: as_str(
                path,
                "argument",
                require_field(path, obj, "argument", Some("noise"), mode)?,
            )?
            .to_string(),
        }),
        "minecraft:shift_b" => Ok(StructuredDensityNode::ShiftB {
            argument: as_str(
                path,
                "argument",
                require_field(path, obj, "argument", Some("noise"), mode)?,
            )?
            .to_string(),
        }),
        "minecraft:shift" => Ok(StructuredDensityNode::Shift {
            argument: as_str(
                path,
                "argument",
                require_field(path, obj, "argument", Some("noise"), mode)?,
            )?
            .to_string(),
        }),
        "minecraft:old_blended_noise" => Ok(StructuredDensityNode::OldBlendedNoise {
            xz_scale: as_f64(
                path,
                "xz_scale",
                require_field(path, obj, "xz_scale", None, mode)?,
            )?,
            y_scale: as_f64(
                path,
                "y_scale",
                require_field(path, obj, "y_scale", None, mode)?,
            )?,
            xz_factor: as_f64(
                path,
                "xz_factor",
                require_field(path, obj, "xz_factor", None, mode)?,
            )?,
            y_factor: as_f64(
                path,
                "y_factor",
                require_field(path, obj, "y_factor", None, mode)?,
            )?,
            smear_scale_multiplier: as_f64(
                path,
                "smear_scale_multiplier",
                require_field(path, obj, "smear_scale_multiplier", None, mode)?,
            )?,
        }),
        "minecraft:weird_scaled_sampler" => {
            let mapper_v = require_field(path, obj, "rarity_value_mapper", None, mode)?;
            let rarity_value_mapper: RarityValueMapper = serde_json::from_value(mapper_v.clone())
                .map_err(|e| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: e.to_string(),
                })?;
            Ok(StructuredDensityNode::WeirdScaledSampler {
                rarity_value_mapper,
                noise: as_str(path, "noise", require_field(path, obj, "noise", None, mode)?)?
                    .to_string(),
                input: unary("input", None)?,
            })
        }
        "minecraft:interval_select" if allow_legacy => {
            let input = unary("input", None)?;
            let thresholds_v = require_field(path, obj, "thresholds", None, mode)?
                .as_array()
                .ok_or_else(|| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "`thresholds` must be array".to_string(),
                })?;
            let mut thresholds = Vec::with_capacity(thresholds_v.len());
            for (idx, item) in thresholds_v.iter().enumerate() {
                thresholds.push(
                    item.as_f64().ok_or_else(|| WorldgenError::AssetParse {
                        path: path.to_string(),
                        message: format!("threshold[{idx}] must be numeric"),
                    })?,
                );
            }
            let funcs_v = require_field(path, obj, "functions", None, mode)?
                .as_array()
                .ok_or_else(|| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "`functions` must be array".to_string(),
                })?;
            let mut functions = Vec::with_capacity(funcs_v.len());
            for f in funcs_v {
                functions.push(parse_density_value(path, f, mode)?);
            }
            Ok(StructuredDensityNode::IntervalSelect {
                input,
                thresholds,
                functions,
            })
        }
        "minecraft:spline" => {
            let sp = require_field(path, obj, "spline", None, mode)?;
            Ok(StructuredDensityNode::Spline {
                spline: parse_spline_value(path, sp, mode)?,
            })
        }
        "minecraft:range_choice" => Ok(StructuredDensityNode::RangeChoice {
            input: unary("input", None)?,
            min_inclusive: as_f64(
                path,
                "min_inclusive",
                require_field(path, obj, "min_inclusive", None, mode)?,
            )?,
            max_exclusive: as_f64(
                path,
                "max_exclusive",
                require_field(path, obj, "max_exclusive", None, mode)?,
            )?,
            when_in_range: parse_density_value(
                path,
                require_field(path, obj, "when_in_range", None, mode)?,
                mode,
            )?,
            when_out_of_range: parse_density_value(
                path,
                require_field(path, obj, "when_out_of_range", None, mode)?,
                mode,
            )?,
        }),
        "minecraft:interpolated" => Ok(StructuredDensityNode::CacheMarker {
            kind: CacheMarkerKind::Interpolated,
            argument: unary("argument", Some("input"))?,
            cell_size_xz: obj.get("cell_size_xz").and_then(Value::as_i64).map(|v| v as i32),
            cell_size_y: obj.get("cell_size_y").and_then(Value::as_i64).map(|v| v as i32),
        }),
        "minecraft:flat_cache" => Ok(StructuredDensityNode::CacheMarker {
            kind: CacheMarkerKind::FlatCache,
            argument: unary("argument", Some("input"))?,
            cell_size_xz: None,
            cell_size_y: None,
        }),
        "minecraft:cache_2d" => Ok(StructuredDensityNode::CacheMarker {
            kind: CacheMarkerKind::Cache2d,
            argument: unary("argument", Some("input"))?,
            cell_size_xz: None,
            cell_size_y: None,
        }),
        "minecraft:cache_once" => Ok(StructuredDensityNode::CacheMarker {
            kind: CacheMarkerKind::CacheOnce,
            argument: unary("argument", Some("input"))?,
            cell_size_xz: None,
            cell_size_y: None,
        }),
        "minecraft:cache_all_in_cell" => Ok(StructuredDensityNode::CacheMarker {
            kind: CacheMarkerKind::CacheAllInCell,
            argument: unary("argument", Some("input"))?,
            cell_size_xz: None,
            cell_size_y: None,
        }),
        "minecraft:cache" if allow_legacy => Ok(StructuredDensityNode::CacheMarker {
            kind: CacheMarkerKind::CacheOnce,
            argument: unary("argument", Some("input"))?,
            cell_size_xz: None,
            cell_size_y: None,
        }),
        "minecraft:blend_alpha" => Ok(StructuredDensityNode::BlendAlpha),
        "minecraft:blend_offset" => Ok(StructuredDensityNode::BlendOffset),
        "minecraft:blend_density" => Ok(StructuredDensityNode::BlendDensity {
            argument: unary("argument", Some("input"))?,
        }),
        "minecraft:beardifier" => Ok(StructuredDensityNode::Beardifier),
        "minecraft:end_islands" => Ok(StructuredDensityNode::EndIslands {
            include_main_island: true,
        }),
        "minecraft:end_outer_islands" if allow_legacy => Ok(StructuredDensityNode::EndIslands {
            include_main_island: false,
        }),
        "minecraft:slice" if allow_legacy => {
            let axis: CoordinateAxis =
                serde_json::from_value(require_field(path, obj, "axis", None, mode)?.clone())
                    .map_err(|e| WorldgenError::AssetParse {
                        path: path.to_string(),
                        message: e.to_string(),
                    })?;
            Ok(StructuredDensityNode::Slice {
                axis,
                coordinate: as_i32(
                    path,
                    "coordinate",
                    require_field(path, obj, "coordinate", None, mode)?,
                )?,
                input: unary("input", None)?,
            })
        }
        "minecraft:distance_to_point" if allow_legacy => {
            let metric: DistanceMetric =
                serde_json::from_value(require_field(path, obj, "metric", None, mode)?.clone())
                    .map_err(|e| WorldgenError::AssetParse {
                        path: path.to_string(),
                        message: e.to_string(),
                    })?;
            let pts = require_field(path, obj, "point", None, mode)?
                .as_array()
                .ok_or_else(|| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "`point` must be 3-element array".to_string(),
                })?;
            if pts.len() != 3 {
                return Err(WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "`point` length must be 3".to_string(),
                });
            }
            Ok(StructuredDensityNode::DistanceToPoint {
                metric,
                point: [
                    as_f64(path, "point[0]", &pts[0])?,
                    as_f64(path, "point[1]", &pts[1])?,
                    as_f64(path, "point[2]", &pts[2])?,
                ],
            })
        }
        "minecraft:find_top_surface" => Ok(StructuredDensityNode::FindTopSurface {
            density: parse_density_value(
                path,
                require_field(path, obj, "density", None, mode)?,
                mode,
            )?,
            upper_bound: parse_density_value(
                path,
                require_field(path, obj, "upper_bound", None, mode)?,
                mode,
            )?,
            lower_bound: as_i32(
                path,
                "lower_bound",
                require_field(path, obj, "lower_bound", None, mode)?,
            )?,
            cell_height: as_i32(
                path,
                "cell_height",
                require_field(path, obj, "cell_height", None, mode)?,
            )?,
        }),
        other => Err(WorldgenError::AssetParse {
            path: path.to_string(),
            message: format!("unsupported density_function type `{other}`"),
        }),
    }
}

fn parse_spline_value(
    path: &str,
    value: &Value,
    mode: WorldgenSchemaMode,
) -> Result<SplineSpec, WorldgenError> {
    let obj = value.as_object().ok_or_else(|| WorldgenError::AssetParse {
        path: path.to_string(),
        message: "`spline` must be object".to_string(),
    })?;
    let coordinate = parse_density_value(
        path,
        require_field(path, obj, "coordinate", None, mode)?,
        mode,
    )?;
    let pts_arr = require_field(path, obj, "points", None, mode)?
        .as_array()
        .ok_or_else(|| WorldgenError::AssetParse {
            path: path.to_string(),
            message: "`spline.points` must be array".to_string(),
        })?;
    let mut points = Vec::with_capacity(pts_arr.len());
    for pt in pts_arr {
        let p_obj = pt.as_object().ok_or_else(|| WorldgenError::AssetParse {
            path: path.to_string(),
            message: "spline point must be object".to_string(),
        })?;
        let location = as_f64(path, "location", require_field(path, p_obj, "location", None, mode)?)? as f32;
        let derivative = as_f64(
            path,
            "derivative",
            require_field(path, p_obj, "derivative", None, mode)?,
        )? as f32;
        let val_v = require_field(path, p_obj, "value", None, mode)?;
        let value_spec = match val_v {
            Value::Number(n) => SplineValueSpec::Number(n.as_f64().unwrap_or(0.0)),
            Value::Object(_) => SplineValueSpec::Nested(Box::new(parse_spline_value(path, val_v, mode)?)),
            _ => {
                return Err(WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "spline point `value` must be number or nested spline".to_string(),
                });
            }
        };
        points.push(SplinePointSpec {
            location,
            value: value_spec,
            derivative,
        });
    }
    Ok(SplineSpec {
        coordinate: Box::new(coordinate),
        points,
    })
}

/// 将 Java Datapack 或版本包格式的 `noise_settings/*.json` 归一化为 [`NoiseSettingsSpec`]。
pub fn parse_noise_settings_bytes(
    root_name: &str,
    bytes: &[u8],
    mode: WorldgenSchemaMode,
) -> Result<NoiseSettingsSpec, WorldgenError> {
    let val: Value = serde_json::from_slice(bytes).map_err(|e| WorldgenError::AssetParse {
        path: root_name.to_string(),
        message: e.to_string(),
    })?;
    let obj = val.as_object().ok_or_else(|| WorldgenError::AssetParse {
        path: root_name.to_string(),
        message: "noise_settings must be JSON object".to_string(),
    })?;

    let noise_obj = obj
        .get("noise")
        .and_then(Value::as_object)
        .ok_or_else(|| WorldgenError::AssetParse {
            path: root_name.to_string(),
            message: "noise_settings missing `noise` block".to_string(),
        })?;
    let min_y = noise_obj.get("min_y").and_then(Value::as_i64).unwrap_or(-64) as i32;
    let height = noise_obj.get("height").and_then(Value::as_i64).unwrap_or(384) as i32;
    let size_horizontal = noise_obj
        .get("size_horizontal")
        .and_then(Value::as_i64)
        .unwrap_or(1) as i32;
    let size_vertical = noise_obj
        .get("size_vertical")
        .and_then(Value::as_i64)
        .unwrap_or(2) as i32;

    let dim = DimensionKind::from_root_name(root_name);
    let default_sea_level = match dim {
        DimensionKind::Overworld => 63,
        DimensionKind::Nether => 32,
        DimensionKind::End => 0,
    };

    let router_obj = obj
        .get("noise_router")
        .and_then(Value::as_object)
        .ok_or_else(|| WorldgenError::AssetParse {
            path: root_name.to_string(),
            message: "noise_settings missing `noise_router`".to_string(),
        })?;

    let mut router = NoiseRouterSpec::default();
    let parse_opt = |name: &str| -> Result<Option<DensityNode>, WorldgenError> {
        router_obj
            .get(name)
            .map(|v| parse_density_value(root_name, v, mode))
            .transpose()
    };

    if let Some(n) = parse_opt("barrier")? {
        router.barrier = n;
    }
    if let Some(n) = parse_opt("fluid_level_floodedness")? {
        router.fluid_level_floodedness = n;
    }
    if let Some(n) = parse_opt("fluid_level_spread")? {
        router.fluid_level_spread = n;
    }
    if let Some(n) = parse_opt("lava")? {
        router.lava = n;
    }
    if let Some(n) = parse_opt("temperature")? {
        router.temperature = n;
    }
    if let Some(n) = parse_opt("vegetation")? {
        router.vegetation = n;
    }
    if let Some(n) = parse_opt("continents")? {
        router.continents = n;
    }
    if let Some(n) = parse_opt("erosion")? {
        router.erosion = n;
    }
    if let Some(n) = parse_opt("depth")? {
        router.depth = n;
    }
    if let Some(n) = parse_opt("ridges")? {
        router.ridges = n;
    }
    if let Some(n) = parse_opt("initial_density_without_jaggedness")? {
        router.initial_density_without_jaggedness = n;
    }
    if let Some(n) = parse_opt("final_density")? {
        router.final_density = n;
    }
    if let Some(n) = parse_opt("vein_toggle")? {
        router.vein_toggle = n;
    }
    if let Some(n) = parse_opt("vein_ridged")? {
        router.vein_ridged = n;
    }
    if let Some(n) = parse_opt("vein_gap")? {
        router.vein_gap = n;
    }

    const STANDARD_KEYS: &[&str] = &[
        "barrier",
        "fluid_level_floodedness",
        "fluid_level_spread",
        "lava",
        "temperature",
        "vegetation",
        "continents",
        "erosion",
        "depth",
        "ridges",
        "initial_density_without_jaggedness",
        "final_density",
        "vein_toggle",
        "vein_ridged",
        "vein_gap",
    ];
    for (k, v) in router_obj {
        if !STANDARD_KEYS.contains(&k.as_str()) {
            router
                .extra
                .insert(k.clone(), parse_density_value(root_name, v, mode)?);
        }
    }

    // 兼容过渡版本包：若存在顶层 `aquifers` 块，合并进 router 对应槽或 extra
    let mut aquifers_enabled = obj
        .get("aquifers_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(dim == DimensionKind::Overworld);
    if mode == WorldgenSchemaMode::AutoPreferJavaDatapack {
        if let Some(aq) = obj.get("aquifers").and_then(Value::as_object) {
            aquifers_enabled = true;
            for (k, field_dst) in [
                ("barrier", &mut router.barrier),
                ("fluid_level_floodedness", &mut router.fluid_level_floodedness),
                ("fluid_level_spread", &mut router.fluid_level_spread),
                ("lava", &mut router.lava),
            ] {
                if let Some(v) = aq.get(k) {
                    *field_dst = parse_density_value(root_name, v, mode)?;
                }
            }
            for aux in ["exclusion", "surface_level"] {
                if let Some(v) = aq.get(aux) {
                    router
                        .extra
                        .insert(format!("aquifer_{aux}"), parse_density_value(root_name, v, mode)?);
                }
            }
        }
    }

    let explicit_cell_size = find_first_interpolated_cell_size(&router.final_density);
    let spawn_target = parse_spawn_target(obj.get("spawn_target"));

    // 解析 surface_rule / material_rule
    let mut surface_rule_ref = None;
    let mut surface_rule_inline = None;
    if let Some(sr) = obj.get("surface_rule").or_else(|| obj.get("material_rule")) {
        match sr {
            Value::String(s) => surface_rule_ref = Some(s.clone()),
            Value::Object(_) => {
                surface_rule_inline = Some(parse_surface_rule_value(root_name, sr)?);
            }
            _ => {}
        }
    }

    Ok(NoiseSettingsSpec {
        sea_level: obj
            .get("sea_level")
            .and_then(Value::as_i64)
            .unwrap_or(default_sea_level) as i32,
        disable_mob_generation: obj
            .get("disable_mob_generation")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        aquifers_enabled,
        ore_veins_enabled: obj
            .get("ore_veins_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(dim == DimensionKind::Overworld),
        legacy_random_source: obj
            .get("legacy_random_source")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        default_block: parse_block_ref(obj.get("default_block"), "minecraft:stone"),
        default_fluid: parse_block_ref(obj.get("default_fluid"), "minecraft:water"),
        noise: NoiseShapeSpec {
            min_y,
            height,
            size_horizontal,
            size_vertical,
        },
        noise_router: router,
        surface_rule_ref,
        surface_rule_inline,
        explicit_cell_size,
        spawn_target,
    })
}

fn parse_spawn_target_interval(v: Option<&Value>, fallback: ParameterInterval) -> ParameterInterval {
    match v {
        Some(Value::Number(n)) => n
            .as_f64()
            .map(|f| ParameterInterval::point(f as f32))
            .unwrap_or(fallback),
        Some(Value::Array(arr)) if arr.len() >= 2 => {
            match (arr[0].as_f64(), arr[1].as_f64()) {
                (Some(a), Some(b)) => ParameterInterval::span(a as f32, b as f32),
                _ => fallback,
            }
        }
        _ => fallback,
    }
}

fn parse_spawn_target(v: Option<&Value>) -> Vec<ClimateHyperCube> {
    let Some(items) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    let full = ParameterInterval::span(-1.0, 1.0);
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let get_any = |keys: &[&str]| keys.iter().find_map(|k| obj.get(*k));
        out.push(ClimateHyperCube {
            temperature: parse_spawn_target_interval(
                get_any(&["temperature", "minecraft:overworld/temperature"]),
                full,
            ),
            humidity: parse_spawn_target_interval(
                get_any(&["humidity", "vegetation", "minecraft:overworld/vegetation"]),
                full,
            ),
            continentalness: parse_spawn_target_interval(
                get_any(&["continentalness", "continents", "minecraft:overworld/continents"]),
                full,
            ),
            erosion: parse_spawn_target_interval(
                get_any(&["erosion", "minecraft:overworld/erosion"]),
                full,
            ),
            weirdness: parse_spawn_target_interval(
                get_any(&["weirdness", "ridges", "minecraft:overworld/ridges"]),
                full,
            ),
            depth: parse_spawn_target_interval(
                get_any(&["depth", "minecraft:overworld/depth"]),
                ParameterInterval::point(0.0),
            ),
            offset: obj.get("offset").and_then(Value::as_f64).unwrap_or(0.0) as f32,
        });
    }
    out
}

fn parse_block_ref(v: Option<&Value>, fallback: &str) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(obj)) => obj
            .get("Name")
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_string(),
        _ => fallback.to_string(),
    }
}

fn find_first_interpolated_cell_size(node: &DensityNode) -> Option<(i32, i32)> {
    match node {
        DensityNode::Structured(inner) => match &**inner {
            StructuredDensityNode::CacheMarker {
                kind: CacheMarkerKind::Interpolated,
                cell_size_xz: Some(xz),
                cell_size_y: Some(y),
                ..
            } => Some((*xz, *y)),
            StructuredDensityNode::CacheMarker { argument, .. }
            | StructuredDensityNode::Squeeze { argument }
            | StructuredDensityNode::Abs { argument }
            | StructuredDensityNode::BlendDensity { argument } => {
                find_first_interpolated_cell_size(argument)
            }
            StructuredDensityNode::Add {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Mul {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Min {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Max {
                argument1,
                argument2,
            } => find_first_interpolated_cell_size(argument1)
                .or_else(|| find_first_interpolated_cell_size(argument2)),
            _ => None,
        },
        _ => None,
    }
}

/// 解析 `surface_rule` / `material_rule` JSON 为标准 [`SurfaceRuleNode`]。
pub fn parse_surface_rule_bytes(path: &str, bytes: &[u8]) -> Result<SurfaceRuleNode, WorldgenError> {
    let val: Value = serde_json::from_slice(bytes).map_err(|e| WorldgenError::AssetParse {
        path: path.to_string(),
        message: e.to_string(),
    })?;
    parse_surface_rule_value(path, &val)
}

pub fn parse_surface_rule_value(path: &str, val: &Value) -> Result<SurfaceRuleNode, WorldgenError> {
    match val {
        Value::String(s) => Ok(SurfaceRuleNode::Reference(s.clone())),
        Value::Object(obj) => {
            let ty = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "surface rule missing `type`".to_string(),
                })?;
            match ty {
                "minecraft:sequence" => {
                    let seq_arr = obj
                        .get("sequence")
                        .and_then(Value::as_array)
                        .ok_or_else(|| WorldgenError::AssetParse {
                            path: path.to_string(),
                            message: "sequence rule missing `sequence` array".to_string(),
                        })?;
                    let mut sequence = Vec::with_capacity(seq_arr.len());
                    for item in seq_arr {
                        sequence.push(parse_surface_rule_value(path, item)?);
                    }
                    Ok(SurfaceRuleNode::Sequence { sequence })
                }
                "minecraft:condition" => {
                    let cond = obj.get("if_true").ok_or_else(|| WorldgenError::AssetParse {
                        path: path.to_string(),
                        message: "condition rule missing `if_true`".to_string(),
                    })?;
                    let then = obj.get("then_run").ok_or_else(|| WorldgenError::AssetParse {
                        path: path.to_string(),
                        message: "condition rule missing `then_run`".to_string(),
                    })?;
                    Ok(SurfaceRuleNode::Condition {
                        if_true: parse_surface_condition(path, cond)?,
                        then_run: Box::new(parse_surface_rule_value(path, then)?),
                    })
                }
                "minecraft:block" => {
                    let state = parse_block_ref(obj.get("result_state"), "minecraft:stone");
                    Ok(SurfaceRuleNode::Block { result_state: state })
                }
                "minecraft:bandlands" => Ok(SurfaceRuleNode::Bandlands),
                "minecraft:ore_vein" => Ok(SurfaceRuleNode::OreVein {
                    density: obj
                        .get("density")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    filler_block: parse_block_ref(obj.get("filler_block"), "minecraft:stone"),
                    filler_gap: obj
                        .get("filler_gap")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    ore_block: parse_block_ref(obj.get("ore_block"), "minecraft:stone"),
                    raw_ore_block: parse_block_ref(obj.get("raw_ore_block"), "minecraft:stone"),
                    raw_ore_chance: obj
                        .get("raw_ore_chance")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.02),
                    richness: obj
                        .get("richness")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                }),
                other => Err(WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: format!("unsupported surface rule type `{other}`"),
                }),
            }
        }
        _ => Err(WorldgenError::AssetParse {
            path: path.to_string(),
            message: "expected string reference or object in surface rule".to_string(),
        }),
    }
}

fn parse_surface_condition(path: &str, val: &Value) -> Result<SurfaceConditionSpec, WorldgenError> {
    match val {
        Value::String(s) => match s.as_str() {
            "minecraft:on_floor" => Ok(SurfaceConditionSpec::StoneDepth {
                offset: 0,
                add_surface_depth: false,
                secondary_depth_range: 0,
                surface_type: CaveSurface::Floor,
            }),
            "minecraft:under_floor" => Ok(SurfaceConditionSpec::StoneDepth {
                offset: 0,
                add_surface_depth: true,
                secondary_depth_range: 0,
                surface_type: CaveSurface::Floor,
            }),
            "minecraft:deep_under_floor" => Ok(SurfaceConditionSpec::StoneDepth {
                offset: 0,
                add_surface_depth: true,
                secondary_depth_range: 6,
                surface_type: CaveSurface::Floor,
            }),
            "minecraft:very_deep_under_floor" => Ok(SurfaceConditionSpec::StoneDepth {
                offset: 0,
                add_surface_depth: true,
                secondary_depth_range: 30,
                surface_type: CaveSurface::Floor,
            }),
            "minecraft:on_ceiling" => Ok(SurfaceConditionSpec::StoneDepth {
                offset: 0,
                add_surface_depth: false,
                secondary_depth_range: 0,
                surface_type: CaveSurface::Ceiling,
            }),
            "minecraft:under_ceiling" => Ok(SurfaceConditionSpec::StoneDepth {
                offset: 0,
                add_surface_depth: true,
                secondary_depth_range: 0,
                surface_type: CaveSurface::Ceiling,
            }),
            "minecraft:not_underwater" => Ok(SurfaceConditionSpec::Water {
                offset: -1,
                surface_depth_multiplier: 0,
                add_stone_depth: false,
            }),
            "minecraft:not_under_deep_water" => Ok(SurfaceConditionSpec::Water {
                offset: -6,
                surface_depth_multiplier: -1,
                add_stone_depth: true,
            }),
            _ => Ok(SurfaceConditionSpec::Reference(s.clone())),
        },
        Value::Object(obj) => {
            let ty = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: "surface condition missing `type`".to_string(),
                })?;
            match ty {
                "minecraft:biome" => {
                    let biome_is = match obj.get("biome_is") {
                        Some(Value::String(s)) => vec![s.clone()],
                        Some(Value::Array(arr)) => arr
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                        _ => Vec::new(),
                    };
                    Ok(SurfaceConditionSpec::Biome { biome_is })
                }
                "minecraft:stone_depth" => {
                    let surface_type = match obj.get("surface_type").and_then(Value::as_str) {
                        Some("ceiling") => CaveSurface::Ceiling,
                        _ => CaveSurface::Floor,
                    };
                    Ok(SurfaceConditionSpec::StoneDepth {
                        offset: obj.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32,
                        add_surface_depth: obj
                            .get("add_surface_depth")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        secondary_depth_range: obj
                            .get("secondary_depth_range")
                            .and_then(Value::as_i64)
                            .unwrap_or(0) as i32,
                        surface_type,
                    })
                }
                "minecraft:water" => Ok(SurfaceConditionSpec::Water {
                    offset: obj.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32,
                    surface_depth_multiplier: obj
                        .get("surface_depth_multiplier")
                        .and_then(Value::as_i64)
                        .unwrap_or(0) as i32,
                    add_stone_depth: obj
                        .get("add_stone_depth")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }),
                "minecraft:y_above" => Ok(SurfaceConditionSpec::YAbove {
                    anchor: parse_anchor(path, obj.get("anchor"))?,
                    surface_depth_multiplier: obj
                        .get("surface_depth_multiplier")
                        .and_then(Value::as_i64)
                        .unwrap_or(0) as i32,
                    add_stone_depth: obj
                        .get("add_stone_depth")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }),
                "minecraft:noise_threshold" => Ok(SurfaceConditionSpec::NoiseThreshold {
                    noise: obj
                        .get("noise")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    min_threshold: obj
                        .get("min_threshold")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    max_threshold: obj
                        .get("max_threshold")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    is_3d: obj.get("is_3d").and_then(Value::as_bool).unwrap_or(false),
                }),
                "minecraft:vertical_gradient" => Ok(SurfaceConditionSpec::VerticalGradient {
                    random_name: obj
                        .get("random_name")
                        .and_then(Value::as_str)
                        .unwrap_or("minecraft:bedrock")
                        .to_string(),
                    true_at_and_below: parse_anchor(path, obj.get("true_at_and_below"))?,
                    false_at_and_above: parse_anchor(path, obj.get("false_at_and_above"))?,
                }),
                "minecraft:steep" => Ok(SurfaceConditionSpec::Steep),
                "minecraft:hole" => Ok(SurfaceConditionSpec::Hole),
                "minecraft:above_preliminary_surface" => {
                    Ok(SurfaceConditionSpec::AbovePreliminarySurface)
                }
                "minecraft:temperature" => Ok(SurfaceConditionSpec::Temperature),
                "minecraft:not" => Ok(SurfaceConditionSpec::Not {
                    invert: Box::new(parse_surface_condition(
                        path,
                        obj.get("invert").ok_or_else(|| WorldgenError::AssetParse {
                            path: path.to_string(),
                            message: "not condition missing `invert`".to_string(),
                        })?,
                    )?),
                }),
                other => Err(WorldgenError::AssetParse {
                    path: path.to_string(),
                    message: format!("unsupported surface condition `{other}`"),
                }),
            }
        }
        _ => Err(WorldgenError::AssetParse {
            path: path.to_string(),
            message: "expected condition string or object".to_string(),
        }),
    }
}

fn parse_anchor(path: &str, v: Option<&Value>) -> Result<VerticalAnchorSpec, WorldgenError> {
    let obj = v.and_then(Value::as_object).ok_or_else(|| {
        WorldgenError::AssetParse {
            path: path.to_string(),
            message: "missing vertical anchor object".to_string(),
        }
    })?;
    if let Some(y) = obj.get("absolute").and_then(Value::as_i64) {
        return Ok(VerticalAnchorSpec::Absolute(y as i32));
    }
    if let Some(y) = obj.get("above_bottom").and_then(Value::as_i64) {
        return Ok(VerticalAnchorSpec::AboveBottom(y as i32));
    }
    if let Some(y) = obj.get("below_top").and_then(Value::as_i64) {
        return Ok(VerticalAnchorSpec::BelowTop(y as i32));
    }
    Err(WorldgenError::AssetParse {
        path: path.to_string(),
        message: "anchor must specify absolute / above_bottom / below_top".to_string(),
    })
}

/// 标准化资源键名：将 `minecraft/overworld` 等路径统一规范为 `minecraft:overworld`。
pub fn canonical_resource_id(raw: &str) -> String {
    if raw.contains(':') {
        raw.to_string()
    } else if let Some(rest) = raw.strip_prefix("minecraft/") {
        format!("minecraft:{rest}")
    } else {
        format!("minecraft:{raw}")
    }
}

pub fn collect_density_references(node: &DensityNode, out: &mut Vec<String>) {
    match node {
        DensityNode::Constant(_) => {}
        DensityNode::Reference(r) => out.push(canonical_resource_id(r)),
        DensityNode::Structured(s) => match &**s {
            StructuredDensityNode::Constant { .. }
            | StructuredDensityNode::ShiftA { .. }
            | StructuredDensityNode::ShiftB { .. }
            | StructuredDensityNode::Shift { .. }
            | StructuredDensityNode::Noise { .. }
            | StructuredDensityNode::OldBlendedNoise { .. }
            | StructuredDensityNode::YClampedGradient { .. }
            | StructuredDensityNode::AxisGradient { .. }
            | StructuredDensityNode::BlendAlpha
            | StructuredDensityNode::BlendOffset
            | StructuredDensityNode::Beardifier
            | StructuredDensityNode::EndIslands { .. }
            | StructuredDensityNode::DistanceToPoint { .. } => {}
            StructuredDensityNode::Abs { argument }
            | StructuredDensityNode::Square { argument }
            | StructuredDensityNode::Cube { argument }
            | StructuredDensityNode::HalfNegative { argument }
            | StructuredDensityNode::QuarterNegative { argument }
            | StructuredDensityNode::Squeeze { argument }
            | StructuredDensityNode::Negate { argument }
            | StructuredDensityNode::Invert { argument }
            | StructuredDensityNode::BlendDensity { argument }
            | StructuredDensityNode::CacheMarker { argument, .. } => {
                collect_density_references(argument, out);
            }
            StructuredDensityNode::Clamp { input, .. }
            | StructuredDensityNode::WeirdScaledSampler { input, .. }
            | StructuredDensityNode::Slice { input, .. } => {
                collect_density_references(input, out);
            }
            StructuredDensityNode::Add {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Sub {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Mul {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Div {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Min {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Max {
                argument1,
                argument2,
            } => {
                collect_density_references(argument1, out);
                collect_density_references(argument2, out);
            }
            StructuredDensityNode::Lerp {
                alpha,
                first,
                second,
            } => {
                collect_density_references(alpha, out);
                collect_density_references(first, out);
                collect_density_references(second, out);
            }
            StructuredDensityNode::ShiftedNoise {
                shift_x,
                shift_y,
                shift_z,
                ..
            } => {
                collect_density_references(shift_x, out);
                collect_density_references(shift_y, out);
                collect_density_references(shift_z, out);
            }
            StructuredDensityNode::IntervalSelect {
                input, functions, ..
            } => {
                collect_density_references(input, out);
                for f in functions {
                    collect_density_references(f, out);
                }
            }
            StructuredDensityNode::Spline { spline } => {
                collect_spline_references(spline, out);
            }
            StructuredDensityNode::RangeChoice {
                input,
                when_in_range,
                when_out_of_range,
                ..
            } => {
                collect_density_references(input, out);
                collect_density_references(when_in_range, out);
                collect_density_references(when_out_of_range, out);
            }
            StructuredDensityNode::FindTopSurface {
                density,
                upper_bound,
                ..
            } => {
                collect_density_references(density, out);
                collect_density_references(upper_bound, out);
            }
        },
    }
}

fn collect_spline_references(sp: &SplineSpec, out: &mut Vec<String>) {
    collect_density_references(&sp.coordinate, out);
    for pt in &sp.points {
        if let SplineValueSpec::Nested(nested) = &pt.value {
            collect_spline_references(nested, out);
        }
    }
}

/// 收集密度函数树引用的所有 `noise` 标识。
pub fn collect_noise_references(node: &DensityNode, out: &mut Vec<String>) {
    match node {
        DensityNode::Constant(_) | DensityNode::Reference(_) => {}
        DensityNode::Structured(s) => match &**s {
            StructuredDensityNode::Noise { noise, .. }
            | StructuredDensityNode::WeirdScaledSampler { noise, .. } => {
                out.push(canonical_resource_id(noise));
            }
            StructuredDensityNode::ShiftedNoise {
                noise,
                shift_x,
                shift_y,
                shift_z,
                ..
            } => {
                out.push(canonical_resource_id(noise));
                collect_noise_references(shift_x, out);
                collect_noise_references(shift_y, out);
                collect_noise_references(shift_z, out);
            }
            StructuredDensityNode::ShiftA { argument }
            | StructuredDensityNode::ShiftB { argument }
            | StructuredDensityNode::Shift { argument } => {
                out.push(canonical_resource_id(argument));
            }
            StructuredDensityNode::Abs { argument }
            | StructuredDensityNode::Square { argument }
            | StructuredDensityNode::Cube { argument }
            | StructuredDensityNode::HalfNegative { argument }
            | StructuredDensityNode::QuarterNegative { argument }
            | StructuredDensityNode::Squeeze { argument }
            | StructuredDensityNode::Negate { argument }
            | StructuredDensityNode::Invert { argument }
            | StructuredDensityNode::BlendDensity { argument }
            | StructuredDensityNode::CacheMarker { argument, .. } => {
                collect_noise_references(argument, out);
            }
            StructuredDensityNode::Clamp { input, .. }
            | StructuredDensityNode::Slice { input, .. } => collect_noise_references(input, out),
            StructuredDensityNode::Add {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Sub {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Mul {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Div {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Min {
                argument1,
                argument2,
            }
            | StructuredDensityNode::Max {
                argument1,
                argument2,
            } => {
                collect_noise_references(argument1, out);
                collect_noise_references(argument2, out);
            }
            StructuredDensityNode::Lerp {
                alpha,
                first,
                second,
            } => {
                collect_noise_references(alpha, out);
                collect_noise_references(first, out);
                collect_noise_references(second, out);
            }
            StructuredDensityNode::IntervalSelect {
                input, functions, ..
            } => {
                collect_noise_references(input, out);
                for f in functions {
                    collect_noise_references(f, out);
                }
            }
            StructuredDensityNode::Spline { spline } => collect_spline_noises(spline, out),
            StructuredDensityNode::RangeChoice {
                input,
                when_in_range,
                when_out_of_range,
                ..
            } => {
                collect_noise_references(input, out);
                collect_noise_references(when_in_range, out);
                collect_noise_references(when_out_of_range, out);
            }
            StructuredDensityNode::FindTopSurface {
                density,
                upper_bound,
                ..
            } => {
                collect_noise_references(density, out);
                collect_noise_references(upper_bound, out);
            }
            _ => {}
        },
    }
}

fn collect_spline_noises(sp: &SplineSpec, out: &mut Vec<String>) {
    collect_noise_references(&sp.coordinate, out);
    for pt in &sp.points {
        if let SplineValueSpec::Nested(nested) = &pt.value {
            collect_spline_noises(nested, out);
        }
    }
}

/// 保留用于版本包噪声参数解析转发，便于上层统一从 `schema::*` 调用。
pub fn collect_unique_sorted(items: BTreeMap<String, DensityNode>) -> BTreeMap<String, DensityNode> {
    items
}
