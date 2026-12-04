//! 编译后的危害方块组件（`sc:hazard`）。
//!
//! Compiled hazard block component (`sc:hazard`) stored in a dense snapshot column.

use std::collections::BTreeMap;
use std::sync::Arc;

use sc_packloader::block::{BlockJsonError, Hazard, HazardDamageCause, HazardTrigger};
use sc_packloader::macros::ComponentKey;

/// 编译期 `sc:hazard.damage` 接触伤害配置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HazardDamageCompiled {
    pub amount: f32,
    pub cause: HazardDamageCause,
    pub interval_ticks: u16,
    pub bypass_if_sneaking: bool,
}

/// 编译期 `sc:hazard.ignite` 点燃配置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HazardIgniteCompiled {
    pub ticks: u32,
    pub burn_damage: f32,
    pub burn_interval_ticks: u16,
}

/// 编译期 `sc:hazard.freeze` 冰冻配置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HazardFreezeCompiled {
    pub max_ticks: u16,
    pub accumulate_per_tick: u16,
    pub thaw_per_tick: u16,
    pub damage: f32,
    pub damage_interval_ticks: u16,
}

/// 编译后的 `sc:hazard` 方块能力描述。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HazardCompiled {
    pub trigger: HazardTrigger,
    pub aabb_inset: f32,
    pub damage: Option<HazardDamageCompiled>,
    pub ignite: Option<HazardIgniteCompiled>,
    pub freeze: Option<HazardFreezeCompiled>,
    pub extinguish_fire: bool,
    pub extinguish_destroys_block: bool,
    pub destroy_items: bool,
}

/// 从单状态合并后的组件映射编译 `sc:hazard`。
pub(crate) fn compile_hazard(
    merged: &BTreeMap<String, serde_json::Value>,
    pack_id: &str,
    file: &str,
    state_key: &str,
) -> Result<Option<Arc<HazardCompiled>>, BlockJsonError> {
    let Some(raw) = merged.get(Hazard::NAME) else {
        return Ok(None);
    };
    let field = |suffix: &str| {
        if suffix.is_empty() {
            format!("$.minecraft:block.components[{state_key}].{}", Hazard::NAME)
        } else {
            format!(
                "$.minecraft:block.components[{state_key}].{}.{suffix}",
                Hazard::NAME
            )
        }
    };
    let parsed: Hazard = serde_json::from_value(raw.clone())
        .map_err(|e| BlockJsonError::new(pack_id, file, field(""), format!("配置解析失败：{e}")))?;

    if !parsed.aabb_inset.is_finite() || parsed.aabb_inset < 0.0 || parsed.aabb_inset >= 0.5 {
        return Err(BlockJsonError::new(
            pack_id,
            file,
            field("aabb_inset"),
            format!("aabb_inset 必须在 [0.0, 0.5) 之间（当前 {}）", parsed.aabb_inset),
        ));
    }

    let damage = if let Some(d) = parsed.damage {
        if !d.amount.is_finite() || d.amount <= 0.0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("damage.amount"),
                format!("damage.amount 必须为有限正数（当前 {}）", d.amount),
            ));
        }
        if d.interval_ticks == 0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("damage.interval_ticks"),
                "damage.interval_ticks 必须 >= 1",
            ));
        }
        Some(HazardDamageCompiled {
            amount: d.amount,
            cause: d.cause,
            interval_ticks: d.interval_ticks,
            bypass_if_sneaking: d.bypass_if_sneaking,
        })
    } else {
        None
    };

    let ignite = if let Some(ig) = parsed.ignite {
        if ig.ticks == 0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("ignite.ticks"),
                "ignite.ticks 必须 >= 1",
            ));
        }
        if !ig.burn_damage.is_finite() || ig.burn_damage < 0.0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("ignite.burn_damage"),
                format!("ignite.burn_damage 必须 >= 0.0（当前 {}）", ig.burn_damage),
            ));
        }
        if ig.burn_interval_ticks == 0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("ignite.burn_interval_ticks"),
                "ignite.burn_interval_ticks 必须 >= 1",
            ));
        }
        Some(HazardIgniteCompiled {
            ticks: ig.ticks,
            burn_damage: ig.burn_damage,
            burn_interval_ticks: ig.burn_interval_ticks,
        })
    } else {
        None
    };

    let freeze = if let Some(fr) = parsed.freeze {
        if fr.max_ticks == 0 || fr.accumulate_per_tick == 0 || fr.thaw_per_tick == 0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("freeze"),
                "freeze.max_ticks / accumulate_per_tick / thaw_per_tick 均必须 >= 1",
            ));
        }
        if !fr.damage.is_finite() || fr.damage < 0.0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("freeze.damage"),
                format!("freeze.damage 必须 >= 0.0（当前 {}）", fr.damage),
            ));
        }
        if fr.damage_interval_ticks == 0 {
            return Err(BlockJsonError::new(
                pack_id,
                file,
                field("freeze.damage_interval_ticks"),
                "freeze.damage_interval_ticks 必须 >= 1",
            ));
        }
        Some(HazardFreezeCompiled {
            max_ticks: fr.max_ticks,
            accumulate_per_tick: fr.accumulate_per_tick,
            thaw_per_tick: fr.thaw_per_tick,
            damage: fr.damage,
            damage_interval_ticks: fr.damage_interval_ticks,
        })
    } else {
        None
    };

    if parsed.extinguish_destroys_block && !parsed.extinguish_fire {
        return Err(BlockJsonError::new(
            pack_id,
            file,
            field("extinguish_destroys_block"),
            "extinguish_destroys_block 为 true 时必须同时声明 extinguish_fire: true",
        ));
    }

    if damage.is_none()
        && ignite.is_none()
        && freeze.is_none()
        && !parsed.extinguish_fire
        && !parsed.destroy_items
    {
        return Err(BlockJsonError::new(
            pack_id,
            file,
            field(""),
            "sc:hazard 至少需要声明 damage / ignite / freeze / extinguish_fire / destroy_items 之一",
        ));
    }

    Ok(Some(Arc::new(HazardCompiled {
        trigger: parsed.trigger,
        aabb_inset: parsed.aabb_inset,
        damage,
        ignite,
        freeze,
        extinguish_fire: parsed.extinguish_fire,
        extinguish_destroys_block: parsed.extinguish_destroys_block,
        destroy_items: parsed.destroy_items,
    })))
}
