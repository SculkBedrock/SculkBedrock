//! 编译后的植物方块组件（`sc:plant`）。
//!
//! Compiled plant block component (`sc:plant`) stored in a dense snapshot column.

use std::collections::BTreeMap;
use std::sync::Arc;

use sc_packloader::block::{
    BlockJsonError, Plant, PlantGrowthDirection, PlantMediumMode, PlantStateAction, PlantWaterMode,
    PropValue, PropertyDef,
};
use sc_packloader::macros::ComponentKey;

/// 编译期双格植物状态角色（按状态预解，热路径 O(1) 查表）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlantDoubleRole {
    #[default]
    Single,
    Lower,
    Upper,
}

/// 编译期 `sc:plant.medium` 液体环境要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlantMediumCompiled {
    pub mode: PlantMediumMode,
    pub liquid_kind: Box<str>,
    pub water_mode: PlantWaterMode,
    pub promote_falling_to_source: bool,
    pub allow_layer1_blocks: Box<[Box<str>]>,
}

/// 编译期锚点邻接液体要求（如甘蔗底座四邻需邻水/霜冰）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlantAdjacentLiquidCompiled {
    pub liquid_kind: Box<str>,
    pub allow_blocks: Box<[Box<str>]>,
}

/// 编译期单条支撑规则（多条规则之间按逻辑或匹配）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlantSupportRuleCompiled {
    pub when_in_liquid: Option<bool>,
    pub allow_self: bool,
    pub require_solid: bool,
    pub allow_blocks: Box<[Box<str>]>,
    pub deny_blocks: Box<[Box<str>]>,
    pub require_anchor_adjacent_liquid: Option<PlantAdjacentLiquidCompiled>,
    pub forbid_self_adjacent_solid: bool,
}

/// 编译期双格植物成对规则。
#[derive(Clone, Debug, PartialEq)]
pub struct PlantDoublePartCompiled {
    pub property: Box<str>,
    pub lower: PropValue,
    pub upper: PropValue,
    pub place_both: bool,
    pub copy_properties: Box<[Box<str>]>,
}

/// 编译期柱状植物状态动作。
#[derive(Clone, Debug, PartialEq)]
pub enum PlantStateActionCompiled {
    Keep,
    RandomBelowMax,
    Max,
    Value(PropValue),
}

/// 编译期柱状植物茎/顶状态联动规则。
#[derive(Clone, Debug, PartialEq)]
pub struct PlantColumnStateCompiled {
    pub property: Box<str>,
    pub int_bounds: Option<(i32, i32)>,
    pub tip_on_place: PlantStateActionCompiled,
    pub stem_on_stack: PlantStateActionCompiled,
    pub tip_on_break_neighbor: PlantStateActionCompiled,
    pub inherit_properties: Box<[Box<str>]>,
}

/// 编译后的 `sc:plant` 方块能力描述。
#[derive(Clone, Debug, PartialEq)]
pub struct PlantCompiled {
    pub growth_direction: PlantGrowthDirection,
    pub medium: Option<PlantMediumCompiled>,
    pub support_rules: Box<[PlantSupportRuleCompiled]>,
    pub double_part: Option<PlantDoublePartCompiled>,
    pub column_state: Option<PlantColumnStateCompiled>,
    pub place_properties: Box<[(Box<str>, PropValue)]>,
}

fn validate_non_empty_ids(
    ids: &[String],
    pack_id: &str,
    file: &str,
    field: &str,
) -> Result<Box<[Box<str>]>, BlockJsonError> {
    let mut out = Vec::with_capacity(ids.len());
    for (i, id) in ids.iter().enumerate() {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                format!("{field}[{i}]"),
                "方块标识符不能为空",
            ));
        }
        out.push(Box::from(trimmed));
    }
    Ok(out.into_boxed_slice())
}

fn compile_action(
    action: &PlantStateAction,
    prop: &PropertyDef,
    int_bounds: Option<(i32, i32)>,
    pack_id: &str,
    file: &str,
    field: &str,
) -> Result<PlantStateActionCompiled, BlockJsonError> {
    match action {
        PlantStateAction::Keep => Ok(PlantStateActionCompiled::Keep),
        PlantStateAction::RandomBelowMax => {
            let Some((_, max_v)) = int_bounds else {
                return Err(BlockJsonError::new(
                    pack_id,
                    file,
                    field,
                    format!(
                        "动作 \"random_below_max\" 要求属性 {:?} 为整型状态",
                        prop.name
                    ),
                ));
            };
            if max_v <= 0 {
                return Err(BlockJsonError::new(
                    pack_id,
                    file,
                    field,
                    format!(
                        "动作 \"random_below_max\" 要求属性 {:?} 最大值 > 0（当前 {max_v}）",
                        prop.name
                    ),
                ));
            }
            Ok(PlantStateActionCompiled::RandomBelowMax)
        }
        PlantStateAction::Max => {
            if int_bounds.is_none() {
                return Err(BlockJsonError::new(
                    pack_id,
                    file,
                    field,
                    format!("动作 \"max\" 要求属性 {:?} 为整型状态", prop.name),
                ));
            }
            Ok(PlantStateActionCompiled::Max)
        }
        PlantStateAction::Value(lit) => {
            let pv = lit.to_prop_value();
            if prop.value_index(&pv).is_none() {
                return Err(BlockJsonError::new(
                    pack_id,
                    file,
                    field,
                    format!(
                        "属性值 {:?} 不在状态属性 {:?} 的声明值域内",
                        pv, prop.name
                    ),
                ));
            }
            Ok(PlantStateActionCompiled::Value(pv))
        }
    }
}

/// 从单状态合并后的组件映射编译 `sc:plant` 与当前状态的双格角色。
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_plant(
    merged: &BTreeMap<String, serde_json::Value>,
    can_contain_liquid: Option<bool>,
    file_properties: &[PropertyDef],
    state_props: &[(String, PropValue)],
    pack_id: &str,
    file: &str,
    state_key: &str,
) -> Result<(Option<Arc<PlantCompiled>>, PlantDoubleRole), BlockJsonError> {
    let Some(raw) = merged.get(Plant::NAME) else {
        return Ok((None, PlantDoubleRole::Single));
    };
    let field = |suffix: &str| {
        if suffix.is_empty() {
            format!("$.minecraft:block.components[{state_key}].{}", Plant::NAME)
        } else {
            format!(
                "$.minecraft:block.components[{state_key}].{}.{suffix}",
                Plant::NAME
            )
        }
    };
    let parsed: Plant = serde_json::from_value(raw.clone())
        .map_err(|e| BlockJsonError::new(pack_id, file, field(""), format!("配置解析失败：{e}")))?;

    let medium = if let Some(m) = parsed.medium {
        if m.liquid_kind.trim().is_empty() {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("medium.liquid_kind"),
                "liquid_kind 不能为空",
            ));
        }
        if m.mode != PlantMediumMode::Forbidden && can_contain_liquid != Some(true) {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("medium.mode"),
                "sc:plant.medium.mode 为 required/optional 时，方块必须同时声明 \"sc:can_contain_liquid\": true",
            ));
        }
        let allow_layer1_blocks = validate_non_empty_ids(
            &m.allow_layer1_blocks,
            pack_id,
            file,
            &field("medium.allow_layer1_blocks"),
        )?;
        Some(PlantMediumCompiled {
            mode: m.mode,
            liquid_kind: Box::from(m.liquid_kind.trim()),
            water_mode: m.water_mode,
            promote_falling_to_source: m.promote_falling_to_source,
            allow_layer1_blocks,
        })
    } else {
        None
    };

    let mut support_rules = Vec::with_capacity(parsed.support_rules.len());
    for (idx, rule) in parsed.support_rules.iter().enumerate() {
        let prefix = format!("support_rules[{idx}]");
        let allow_blocks = validate_non_empty_ids(
            &rule.allow_blocks,
            pack_id,
            file,
            &field(&format!("{prefix}.allow_blocks")),
        )?;
        let deny_blocks = validate_non_empty_ids(
            &rule.deny_blocks,
            pack_id,
            file,
            &field(&format!("{prefix}.deny_blocks")),
        )?;
        let require_anchor_adjacent_liquid =
            if let Some(adj) = rule.require_anchor_adjacent_liquid.as_ref() {
                if adj.liquid_kind.trim().is_empty() {
                    return Err(BlockJsonError::new(
                        pack_id,
                        file,
                        field(&format!("{prefix}.require_anchor_adjacent_liquid.liquid_kind")),
                        "liquid_kind 不能为空",
                    ));
                }
                let adj_blocks = validate_non_empty_ids(
                    &adj.allow_blocks,
                    pack_id,
                    file,
                    &field(&format!("{prefix}.require_anchor_adjacent_liquid.allow_blocks")),
                )?;
                Some(PlantAdjacentLiquidCompiled {
                    liquid_kind: Box::from(adj.liquid_kind.trim()),
                    allow_blocks: adj_blocks,
                })
            } else {
                None
            };
        support_rules.push(PlantSupportRuleCompiled {
            when_in_liquid: rule.when_in_liquid,
            allow_self: rule.allow_self,
            require_solid: rule.require_solid,
            allow_blocks,
            deny_blocks,
            require_anchor_adjacent_liquid,
            forbid_self_adjacent_solid: rule.forbid_self_adjacent_solid,
        });
    }

    let mut double_role = PlantDoubleRole::Single;
    let double_part = if let Some(dp) = parsed.double_part {
        let Some(prop) = file_properties.iter().find(|p| p.name == dp.property) else {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("double_part.property"),
                format!("状态属性 {:?} 未在方块 states 中声明", dp.property),
            ));
        };
        let lower = dp.lower.to_prop_value();
        let upper = dp.upper.to_prop_value();
        if prop.value_index(&lower).is_none() {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("double_part.lower"),
                format!("lower 值 {:?} 不在属性 {:?} 的值域内", lower, dp.property),
            ));
        }
        if prop.value_index(&upper).is_none() {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("double_part.upper"),
                format!("upper 值 {:?} 不在属性 {:?} 的值域内", upper, dp.property),
            ));
        }
        if lower == upper {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("double_part.upper"),
                "double_part.lower 与 upper 不能相同",
            ));
        }
        let mut copy_properties = Vec::with_capacity(dp.copy_properties.len());
        for (i, name) in dp.copy_properties.iter().enumerate() {
            if !file_properties.iter().any(|p| p.name == *name) {
                return Err(BlockJsonError::new(
                    pack_id,
                    file,
                    field(&format!("double_part.copy_properties[{i}]")),
                    format!("待复制属性 {name:?} 未在方块 states 中声明"),
                ));
            }
            copy_properties.push(Box::from(name.as_str()));
        }
        if let Some((_, cur_val)) = state_props.iter().find(|(k, _)| k == &dp.property) {
            if *cur_val == lower {
                double_role = PlantDoubleRole::Lower;
            } else if *cur_val == upper {
                double_role = PlantDoubleRole::Upper;
            }
        }
        Some(PlantDoublePartCompiled {
            property: Box::from(dp.property.as_str()),
            lower,
            upper,
            place_both: dp.place_both,
            copy_properties: copy_properties.into_boxed_slice(),
        })
    } else {
        None
    };

    let column_state = if let Some(cs) = parsed.column_state {
        let Some(prop) = file_properties.iter().find(|p| p.name == cs.property) else {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("column_state.property"),
                format!("状态属性 {:?} 未在方块 states 中声明", cs.property),
            ));
        };
        let int_vals: Vec<i32> = prop
            .values
            .iter()
            .filter_map(|v| match v {
                PropValue::Int(i) => Some(*i),
                _ => None,
            })
            .collect();
        let int_bounds = if int_vals.len() == prop.values.len() && !int_vals.is_empty() {
            let min_v = *int_vals.iter().min().expect("non-empty");
            let max_v = *int_vals.iter().max().expect("non-empty");
            Some((min_v, max_v))
        } else {
            None
        };
        let tip_on_place = compile_action(
            &cs.tip_on_place,
            prop,
            int_bounds,
            pack_id,
            file,
            &field("column_state.tip_on_place"),
        )?;
        let stem_on_stack = compile_action(
            &cs.stem_on_stack,
            prop,
            int_bounds,
            pack_id,
            file,
            &field("column_state.stem_on_stack"),
        )?;
        let tip_on_break_neighbor = compile_action(
            &cs.tip_on_break_neighbor,
            prop,
            int_bounds,
            pack_id,
            file,
            &field("column_state.tip_on_break_neighbor"),
        )?;
        let mut inherit_properties = Vec::with_capacity(cs.inherit_properties.len());
        for (i, name) in cs.inherit_properties.iter().enumerate() {
            if !file_properties.iter().any(|p| p.name == *name) {
                return Err(BlockJsonError::new(
                    pack_id,
                    file,
                    field(&format!("column_state.inherit_properties[{i}]")),
                    format!("待继承属性 {name:?} 未在方块 states 中声明"),
                ));
            }
            inherit_properties.push(Box::from(name.as_str()));
        }
        Some(PlantColumnStateCompiled {
            property: Box::from(cs.property.as_str()),
            int_bounds,
            tip_on_place,
            stem_on_stack,
            tip_on_break_neighbor,
            inherit_properties: inherit_properties.into_boxed_slice(),
        })
    } else {
        None
    };

    let mut place_properties = Vec::with_capacity(parsed.place_properties.len());
    for (prop_name, lit) in parsed.place_properties {
        let Some(prop) = file_properties.iter().find(|p| p.name == prop_name) else {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field(&format!("place_properties.{prop_name}")),
                format!("状态属性 {prop_name:?} 未在方块 states 中声明"),
            ));
        };
        let pv = lit.to_prop_value();
        if prop.value_index(&pv).is_none() {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field(&format!("place_properties.{prop_name}")),
                format!("属性值 {pv:?} 不在属性 {prop_name:?} 的声明值域内"),
            ));
        }
        place_properties.push((Box::from(prop_name.as_str()), pv));
    }

    Ok((
        Some(Arc::new(PlantCompiled {
            growth_direction: parsed.growth_direction,
            medium,
            support_rules: support_rules.into_boxed_slice(),
            double_part,
            column_state,
            place_properties: place_properties.into_boxed_slice(),
        })),
        double_role,
    ))
}
