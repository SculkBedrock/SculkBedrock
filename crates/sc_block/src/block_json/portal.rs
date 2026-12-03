//! 编译后的传送门方块组件（`sc:portal`）。
//!
//! Compiled portal block component (`sc:portal`) stored in a dense snapshot column.

use std::collections::BTreeMap;
use std::sync::Arc;

use sc_packloader::block::{BlockJsonError, PortalArrivalStrategy, PortalDestinationMode};
use sc_packloader::macros::ComponentKey;

/// 编译期 `sc:portal` 目标维度解析方式。
///
/// Compiled `sc:portal` destination dimension resolution rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortalDestinationCompiled {
    DimensionLink {
        channel: Box<str>,
    },
    FixedDimension {
        dimension: Box<str>,
        world_group: Option<Box<str>>,
    },
}

/// 编译期 `sc:portal` 到达落点策略。
///
/// Compiled `sc:portal` arrival placement strategy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortalArrivalCompiled {
    LinkOrBuildPortal,
    PlatformOrRespawn,
    DimensionSpawn,
    FixedPosition { x: i32, y: i32, z: i32 },
}

/// 编译期 `LinkOrBuildPortal` 门框与搜索半径参数。
///
/// Compiled portal link-search and frame-building parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortalLinkBuildCompiled {
    pub frame_block: Box<str>,
    pub compressed_search_radius: i32,
    pub expanded_search_radius: i32,
    pub axis_property: Option<Box<str>>,
}

impl Default for PortalLinkBuildCompiled {
    fn default() -> Self {
        Self {
            frame_block: Box::from("minecraft:obsidian"),
            compressed_search_radius: 16,
            expanded_search_radius: 128,
            axis_property: Some(Box::from("portal_axis")),
        }
    }
}

/// 编译期 `sc:portal.entities` 准入与非玩家策略。
///
/// Compiled entity admission and non-player portal policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortalEntityPolicyCompiled {
    pub players: bool,
    pub mobs: bool,
    pub inanimate: bool,
    pub items: bool,
    pub allow_entities: Box<[Box<str>]>,
    pub deny_entities: Box<[Box<str>]>,
    pub non_player_can_create_structure: bool,
    pub charge_ticks_non_player: u16,
    pub non_player_cooldown_ticks: u16,
}

impl PortalEntityPolicyCompiled {
    /// 判断指定标识符的非玩家 ECS 实体是否满足准入规则。
    ///
    /// Returns whether a non-player ECS entity with `identifier` (`is_mob = true` for living
    /// mobs, `false` for inanimate entities) is permitted through this portal.
    pub fn permits_ecs_entity(&self, identifier: &str, is_mob: bool) -> bool {
        let category_allowed = if is_mob { self.mobs } else { self.inanimate };
        if !category_allowed {
            return false;
        }
        if self
            .deny_entities
            .iter()
            .any(|pattern| entity_id_matches(pattern, identifier))
        {
            return false;
        }
        if !self.allow_entities.is_empty()
            && !self
                .allow_entities
                .iter()
                .any(|pattern| entity_id_matches(pattern, identifier))
        {
            return false;
        }
        true
    }
}

fn strip_mc_namespace(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}

fn entity_id_matches(pattern: &str, identifier: &str) -> bool {
    pattern == identifier || strip_mc_namespace(pattern) == strip_mc_namespace(identifier)
}

/// 编译后的 `sc:portal` 方块能力描述。
///
/// Compiled `sc:portal` capability attached to a dense block state column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortalCompiled {
    pub kind: Box<str>,
    pub destination: PortalDestinationCompiled,
    pub arrival: PortalArrivalCompiled,
    pub charge_ticks_survival: u16,
    pub charge_ticks_creative: u16,
    pub exit_clearance_ticks: u16,
    pub cooldown_ticks: u16,
    pub priority: u8,
    pub trigger_sound: Option<Box<str>>,
    pub trigger_sound_interval: u16,
    pub travel_sound: Option<Box<str>>,
    pub link_spec: Option<PortalLinkBuildCompiled>,
    pub entities: PortalEntityPolicyCompiled,
}

const MAX_CHARGE_TICKS: u16 = 6000;
const MAX_COOLDOWN_TICKS: u16 = 6000;
const MAX_CLEARANCE_TICKS: u16 = 600;
const MAX_COMPRESSED_RADIUS: i32 = 64;
const MAX_EXPANDED_RADIUS: i32 = 256;
const MAX_FILTER_ENTRIES: usize = 128;

fn compile_filter_list(
    list: &[String],
    field_name: &str,
    bad: &dyn Fn(String) -> BlockJsonError,
) -> Result<Box<[Box<str>]>, BlockJsonError> {
    if list.len() > MAX_FILTER_ENTRIES {
        return Err(bad(format!(
            "{field_name} 条目数 {} 超出上限 {MAX_FILTER_ENTRIES}",
            list.len()
        )));
    }
    let mut out = Vec::with_capacity(list.len());
    for entry in list {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err(bad(format!(
                "{field_name} 包含非法实体标识符 {entry:?}"
            )));
        }
        out.push(Box::from(trimmed));
    }
    Ok(out.into_boxed_slice())
}

/// 编译单个状态的 `sc:portal` 组件（`None` 表示未声明）。
///
/// Compiles a single state's `sc:portal` component (`None` if undeclared).
pub fn compile_portal(
    merged: &BTreeMap<String, serde_json::Value>,
    pack_id: &str,
    file: &str,
    key: &str,
) -> Result<Option<Arc<PortalCompiled>>, BlockJsonError> {
    use sc_packloader::block::component::Portal as Schema;

    let field = |name: &str| format!("$.minecraft:block.components.{name}（状态 {key:?}）");
    let bad = |detail: String| BlockJsonError::new(pack_id, file, field(Schema::NAME), detail);

    let Some(raw) = merged.get(Schema::NAME) else {
        return Ok(None);
    };
    let parsed: Schema = serde_json::from_value(raw.clone())
        .map_err(|e| bad(format!("内部不一致：{e}")))?;

    let kind_trimmed = parsed.kind.trim();
    if kind_trimmed.is_empty() || kind_trimmed.len() > 64 {
        return Err(bad(format!("kind {:?} 非法或过长（1..=64 字符）", parsed.kind)));
    }

    if !(1..=MAX_CHARGE_TICKS).contains(&parsed.charge_ticks_survival) {
        return Err(bad(format!(
            "charge_ticks_survival {} 超出合法范围 1..={MAX_CHARGE_TICKS}",
            parsed.charge_ticks_survival
        )));
    }
    if !(1..=MAX_CHARGE_TICKS).contains(&parsed.charge_ticks_creative) {
        return Err(bad(format!(
            "charge_ticks_creative {} 超出合法范围 1..={MAX_CHARGE_TICKS}",
            parsed.charge_ticks_creative
        )));
    }
    if parsed.exit_clearance_ticks > MAX_CLEARANCE_TICKS {
        return Err(bad(format!(
            "exit_clearance_ticks {} 超出合法范围 0..={MAX_CLEARANCE_TICKS}",
            parsed.exit_clearance_ticks
        )));
    }
    if parsed.cooldown_ticks > MAX_COOLDOWN_TICKS {
        return Err(bad(format!(
            "cooldown_ticks {} 超出合法范围 0..={MAX_COOLDOWN_TICKS}",
            parsed.cooldown_ticks
        )));
    }
    if parsed.trigger_sound.is_some()
        && !(1..=MAX_COOLDOWN_TICKS).contains(&parsed.trigger_sound_interval)
    {
        return Err(bad(format!(
            "启用 trigger_sound 时 trigger_sound_interval {} 必须在 1..={MAX_COOLDOWN_TICKS} 之间",
            parsed.trigger_sound_interval
        )));
    }

    let destination = match parsed.destination {
        PortalDestinationMode::DimensionLink { channel } => {
            let trimmed = channel.trim();
            if trimmed.is_empty() || trimmed.len() > 64 {
                return Err(bad(format!(
                    "destination.channel {:?} 非法或过长（1..=64 字符）",
                    channel
                )));
            }
            PortalDestinationCompiled::DimensionLink {
                channel: Box::from(trimmed),
            }
        }
        PortalDestinationMode::FixedDimension {
            dimension,
            world_group,
        } => {
            let dim_trimmed = dimension.trim();
            if dim_trimmed.is_empty() || dim_trimmed.len() > 128 {
                return Err(bad(format!(
                    "destination.dimension {:?} 非法或过长（1..=128 字符）",
                    dimension
                )));
            }
            let wg = match world_group {
                Some(group) => {
                    let trimmed = group.trim();
                    if trimmed.is_empty() || trimmed.len() > 128 {
                        return Err(bad(format!(
                            "destination.world_group {:?} 非法或过长",
                            group
                        )));
                    }
                    Some(Box::from(trimmed))
                }
                None => None,
            };
            PortalDestinationCompiled::FixedDimension {
                dimension: Box::from(dim_trimmed),
                world_group: wg,
            }
        }
    };

    let arrival = match parsed.arrival {
        PortalArrivalStrategy::LinkOrBuildPortal => PortalArrivalCompiled::LinkOrBuildPortal,
        PortalArrivalStrategy::PlatformOrRespawn => PortalArrivalCompiled::PlatformOrRespawn,
        PortalArrivalStrategy::DimensionSpawn => PortalArrivalCompiled::DimensionSpawn,
        PortalArrivalStrategy::FixedPosition { x, y, z } => {
            PortalArrivalCompiled::FixedPosition { x, y, z }
        }
    };

    let link_spec = match parsed.link_spec {
        Some(spec) => {
            let frame_trimmed = spec.frame_block.trim();
            if frame_trimmed.is_empty() || frame_trimmed.len() > 128 {
                return Err(bad(format!(
                    "link_spec.frame_block {:?} 非法",
                    spec.frame_block
                )));
            }
            if !(0..=MAX_COMPRESSED_RADIUS).contains(&spec.compressed_search_radius) {
                return Err(bad(format!(
                    "link_spec.compressed_search_radius {} 超出范围 0..={MAX_COMPRESSED_RADIUS}",
                    spec.compressed_search_radius
                )));
            }
            if !(0..=MAX_EXPANDED_RADIUS).contains(&spec.expanded_search_radius) {
                return Err(bad(format!(
                    "link_spec.expanded_search_radius {} 超出范围 0..={MAX_EXPANDED_RADIUS}",
                    spec.expanded_search_radius
                )));
            }
            let axis_property = match spec.axis_property {
                Some(prop) => {
                    let trimmed = prop.trim();
                    if trimmed.is_empty() || trimmed.len() > 64 {
                        return Err(bad(format!(
                            "link_spec.axis_property {:?} 非法",
                            prop
                        )));
                    }
                    Some(Box::from(trimmed))
                }
                None => None,
            };
            Some(PortalLinkBuildCompiled {
                frame_block: Box::from(frame_trimmed),
                compressed_search_radius: spec.compressed_search_radius,
                expanded_search_radius: spec.expanded_search_radius,
                axis_property,
            })
        }
        None => None,
    };

    if !(1..=MAX_CHARGE_TICKS).contains(&parsed.entities.charge_ticks_non_player) {
        return Err(bad(format!(
            "entities.charge_ticks_non_player {} 超出合法范围 1..={MAX_CHARGE_TICKS}",
            parsed.entities.charge_ticks_non_player
        )));
    }
    if parsed.entities.non_player_cooldown_ticks > MAX_COOLDOWN_TICKS {
        return Err(bad(format!(
            "entities.non_player_cooldown_ticks {} 超出合法范围 0..={MAX_COOLDOWN_TICKS}",
            parsed.entities.non_player_cooldown_ticks
        )));
    }
    let allow_entities = compile_filter_list(
        &parsed.entities.allow_entities,
        "entities.allow_entities",
        &bad,
    )?;
    let deny_entities = compile_filter_list(
        &parsed.entities.deny_entities,
        "entities.deny_entities",
        &bad,
    )?;

    let trigger_sound = match parsed.trigger_sound {
        Some(sound) => {
            let trimmed = sound.trim();
            if trimmed.is_empty() || trimmed.len() > 128 {
                return Err(bad(format!("trigger_sound {:?} 非法", sound)));
            }
            Some(Box::from(trimmed))
        }
        None => None,
    };
    let travel_sound = match parsed.travel_sound {
        Some(sound) => {
            let trimmed = sound.trim();
            if trimmed.is_empty() || trimmed.len() > 128 {
                return Err(bad(format!("travel_sound {:?} 非法", sound)));
            }
            Some(Box::from(trimmed))
        }
        None => None,
    };

    Ok(Some(Arc::new(PortalCompiled {
        kind: Box::from(kind_trimmed),
        destination,
        arrival,
        charge_ticks_survival: parsed.charge_ticks_survival,
        charge_ticks_creative: parsed.charge_ticks_creative,
        exit_clearance_ticks: parsed.exit_clearance_ticks,
        cooldown_ticks: parsed.cooldown_ticks,
        priority: parsed.priority,
        trigger_sound,
        trigger_sound_interval: parsed.trigger_sound_interval,
        travel_sound,
        link_spec,
        entities: PortalEntityPolicyCompiled {
            players: parsed.entities.players,
            mobs: parsed.entities.mobs,
            inanimate: parsed.entities.inanimate,
            items: parsed.entities.items,
            allow_entities,
            deny_entities,
            non_player_can_create_structure: parsed.entities.non_player_can_create_structure,
            charge_ticks_non_player: parsed.entities.charge_ticks_non_player,
            non_player_cooldown_ticks: parsed.entities.non_player_cooldown_ticks,
        },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compiles_portal_with_entity_policy_and_rejects_invalid_bounds() {
        let mut map = BTreeMap::new();
        map.insert(
            "sc:portal".to_string(),
            json!({
                "kind": "nether",
                "destination": {"mode": "dimension_link", "channel": "nether"},
                "arrival": "link_or_build_portal",
                "trigger_sound": "portal.trigger",
                "travel_sound": "portal.travel",
                "entities": {
                    "players": true,
                    "mobs": true,
                    "inanimate": false,
                    "items": true,
                    "deny_entities": ["minecraft:ender_dragon"]
                }
            }),
        );
        let compiled = compile_portal(&map, "p", "portal.json", "")
            .expect("valid sc:portal should compile")
            .expect("should produce PortalCompiled");
        assert_eq!(compiled.kind.as_ref(), "nether");
        assert!(compiled.entities.players);
        assert!(compiled.entities.mobs);
        assert!(!compiled.entities.inanimate);
        assert!(compiled.entities.items);
        assert!(compiled.entities.permits_ecs_entity("minecraft:pig", true));
        assert!(!compiled
            .entities
            .permits_ecs_entity("minecraft:ender_dragon", true));
        assert!(!compiled.entities.permits_ecs_entity("minecraft:boat", false));

        // Fail-closed on zero survival charge ticks
        let mut invalid = BTreeMap::new();
        invalid.insert(
            "sc:portal".to_string(),
            json!({
                "kind": "bad",
                "destination": {"mode": "dimension_link", "channel": "nether"},
                "charge_ticks_survival": 0
            }),
        );
        assert!(compile_portal(&invalid, "p", "bad.json", "").is_err());

        // Fail-closed on excessive compressed search radius
        let mut bad_radius = BTreeMap::new();
        bad_radius.insert(
            "sc:portal".to_string(),
            json!({
                "kind": "bad",
                "destination": {"mode": "dimension_link", "channel": "nether"},
                "link_spec": {"compressed_search_radius": 999}
            }),
        );
        assert!(compile_portal(&bad_radius, "p", "bad.json", "").is_err());
    }
}
