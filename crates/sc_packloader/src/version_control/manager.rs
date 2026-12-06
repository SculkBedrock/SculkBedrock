//! 版本包管理器与多版本目录：按名称/协议索引已加载的版本包，并解析选包方案。
//!
//! Version pack manager and multi-version catalog: indexes loaded version packs
//! and resolves primary / auxiliary pack selection plans without hardcoding protocol versions.

use crate::block::BlockJsonBundle;
use crate::definitions::biome::manager::MinecraftBiomeManager;
use crate::version_control::loader::DiscoveredVersionPack;
use crate::version_control::runtime::MinecraftRuntimeManager;
use crate::version_control::{SCVersionPack, SCVersionPackManifest};
use sc_ecs::resource::Resource;
use sc_utils::game::structs::server_properties::VersionPacksConfig;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// 版本包管理器：按名称索引已加载的版本包。
///
/// Version pack manager: indexes loaded version packs by name.
pub struct VersionPackManager {
    /// 名称到版本包的映射。
    ///
    /// Map from pack name to version pack.
    pub map: HashMap<String, SCVersionPack>,
}

/// 单个辅协议版本包的轻量网络视图（主包游戏逻辑不变，仅提供该协议的文件、网络表与映射）。
///
/// Lightweight network/protocol view of an auxiliary version pack.
#[derive(Clone)]
pub struct ProtocolPackView {
    /// 版本包来源标签（目录名/文件名）。
    pub pack_label: String,
    /// 该版本包的清单元数据。
    pub manifest: SCVersionPackManifest,
    /// 该协议对应的 runtime / item / entity / creative 注册表。
    pub runtime_manager: Arc<MinecraftRuntimeManager>,
    /// 该协议对应的生物群系定义与 id 表。
    pub biome_manager: Arc<MinecraftBiomeManager>,
    /// 启动编译期临时保留的方块数据包（供 `sc_network` 提取状态哈希构建翻译表，`SCPostLoad` 释放）。
    pub block_json_bundle: Option<BlockJsonBundle>,
    /// 启动编译期临时保留的旧版调色板字节（`SCPostLoad` 释放）。
    pub block_palette: Option<Vec<u8>>,
    /// 清单是否声明了 `block_data`。
    pub block_json_declared: bool,
}

impl ProtocolPackView {
    /// 释放已提取完毕的方块编译输入，减少常驻内存。
    pub fn release_block_bulk_data(&mut self) -> usize {
        let mut freed = 0usize;
        if let Some(bundle) = self.block_json_bundle.take() {
            freed = freed.saturating_add(bundle.files.len().saturating_mul(256));
        }
        if let Some(palette) = self.block_palette.take() {
            freed = freed.saturating_add(palette.len());
        }
        freed
    }
}

/// 多版本包全局目录（ECS 资源）：记录主版本包信息与全部辅协议版本包视图。
///
/// Global multi-version catalog (ECS resource): tracks the authoritative primary
/// pack and all loaded auxiliary protocol pack views.
#[derive(Resource, Clone, Default)]
pub struct VersionPackCatalog {
    /// 主版本包的基础协议号。
    pub primary_protocol: u32,
    /// 主版本包声明覆盖的全部协议号（含 `supported_protocols`）。
    pub primary_declared_protocols: Vec<u32>,
    /// 主版本包标签（目录名/文件名）。
    pub primary_pack_label: String,
    /// 主版本包的清单元数据。
    pub primary_manifest: Option<SCVersionPackManifest>,
    /// 对外 MOTD 展示的协议号（默认为 `primary_protocol`）。
    pub motd_protocol: u32,
    /// 已加载的辅协议版本包视图列表。
    pub auxiliary_packs: Vec<ProtocolPackView>,
    /// 显式协议别名映射（`alias_pv -> target_pv`）。
    pub protocol_aliases: BTreeMap<u32, u32>,
}

impl VersionPackCatalog {
    /// 释放所有辅包临时保留的方块编译原始数据。
    pub fn release_bulk_data(&mut self) -> usize {
        let mut freed = 0usize;
        for pack in &mut self.auxiliary_packs {
            freed = freed.saturating_add(pack.release_block_bulk_data());
        }
        freed
    }
}

/// 版本包解析计划：由磁盘扫描结果 + `[version_packs]` 配置推导出的确定性装载清单。
///
/// Resolved pack selection plan derived purely from discovered manifests and `[version_packs]` config.
#[derive(Clone, Debug)]
pub struct ResolvedPackPlan<'a> {
    /// 权威主版本包（全量加载，提供全服游戏逻辑）。
    pub primary: &'a DiscoveredVersionPack,
    /// 辅协议版本包列表（按协议视图轻量加载）。
    pub auxiliary: Vec<&'a DiscoveredVersionPack>,
    /// 验证后的显式协议别名映射。
    pub protocol_aliases: BTreeMap<u32, u32>,
    /// MOTD 对外展示协议号。
    pub motd_protocol: u32,
    /// 解析阶段产生的可恢复告警（如跳过同协议未被显式选中的冗余包）。
    pub warnings: Vec<String>,
}

fn match_selector<'a>(
    discovered: &'a [DiscoveredVersionPack],
    selector: &str,
) -> Result<&'a DiscoveredVersionPack, String> {
    let matches: Vec<&DiscoveredVersionPack> = discovered
        .iter()
        .filter(|pack| pack.matches_selector(selector))
        .collect();
    match matches.len() {
        0 => {
            let available: Vec<String> = discovered
                .iter()
                .map(|p| format!("{} (pv={})", p.label, p.manifest.protocol_version))
                .collect();
            Err(format!(
                "configured version pack `{selector}` was not found (available: [{}])",
                available.join(", ")
            ))
        }
        1 => Ok(matches[0]),
        _ => {
            let matched: Vec<&str> = matches.iter().map(|p| p.label.as_str()).collect();
            Err(format!(
                "version pack selector `{selector}` is ambiguous; matched: [{}]",
                matched.join(", ")
            ))
        }
    }
}

fn best_pack<'a>(packs: &[&'a DiscoveredVersionPack]) -> Option<&'a DiscoveredVersionPack> {
    packs
        .iter()
        .copied()
        .max_by(|left, right| {
            left.manifest
                .protocol_version
                .cmp(&right.manifest.protocol_version)
                .then_with(|| left.manifest.minecraft_version.cmp(&right.manifest.minecraft_version))
                .then_with(|| right.path.cmp(&left.path))
        })
}

/// 根据扫描到的版本包清单与 `[version_packs]` 配置生成装载计划；不硬编码任何协议白名单。
///
/// Resolves which version pack is primary and which auxiliary packs coexist, driven
/// purely by discovered `manifest.json` declarations and `[version_packs]` config.
pub fn resolve_pack_plan<'a>(
    discovered: &'a [DiscoveredVersionPack],
    config: &VersionPacksConfig,
) -> Result<ResolvedPackPlan<'a>, String> {
    if discovered.is_empty() {
        return Err("no valid version packs discovered".to_string());
    }
    for pack in discovered {
        if pack.manifest.protocol_version == 0 {
            return Err(format!(
                "version pack `{}` declares invalid protocol_version=0",
                pack.label
            ));
        }
    }

    // 1. 先解析显式声明的 `protocol_packs`
    let mut explicit_packs: Vec<&'a DiscoveredVersionPack> = Vec::new();
    let mut seen_paths: HashMap<&PathBuf, &'a str> = HashMap::new();
    for selector in &config.protocol_packs {
        let pack = match_selector(discovered, selector)?;
        if seen_paths.insert(&pack.path, pack.label.as_str()).is_none() {
            explicit_packs.push(pack);
        }
    }

    // 2. 确定权威主版本包 `primary`
    let (primary, primary_was_explicit) = match config.primary.as_deref() {
        Some(selector) => (match_selector(discovered, selector)?, true),
        None => {
            let candidates: Vec<&DiscoveredVersionPack> = if !explicit_packs.is_empty() {
                explicit_packs.clone()
            } else {
                discovered.iter().collect()
            };
            let picked = best_pack(&candidates)
                .ok_or_else(|| "no valid primary version pack candidate".to_string())?;
            (picked, false)
        }
    };

    if 1 + explicit_packs
        .iter()
        .filter(|p| p.path != primary.path)
        .count()
        > config.max_active_packs
    {
        return Err(format!(
            "explicitly configured version packs exceed `version_packs.max_active_packs` ({})",
            config.max_active_packs
        ));
    }

    // 3. 建立协议号占用表：(占用包标签, 是否显式选中)
    let mut claimed_protocols: HashMap<u32, (&'a str, bool)> = HashMap::new();
    for pv in primary.manifest.declared_protocols() {
        claimed_protocols.insert(pv, (primary.label.as_str(), primary_was_explicit));
    }

    let mut auxiliary: Vec<&'a DiscoveredVersionPack> = Vec::new();
    let mut selected_paths: HashMap<&PathBuf, ()> = HashMap::new();
    selected_paths.insert(&primary.path, ());

    for pack in explicit_packs {
        if selected_paths.contains_key(&pack.path) {
            continue;
        }
        for pv in pack.manifest.declared_protocols() {
            if let Some((owner_label, _)) = claimed_protocols.get(&pv) {
                return Err(format!(
                    "explicit version packs conflict on protocol {pv}: `{owner_label}` and `{}`",
                    pack.label
                ));
            }
        }
        for pv in pack.manifest.declared_protocols() {
            claimed_protocols.insert(pv, (pack.label.as_str(), true));
        }
        selected_paths.insert(&pack.path, ());
        auxiliary.push(pack);
    }

    // 4. 自动发现并合并其余协议版本包
    let mut warnings = Vec::new();
    if config.auto_discover {
        // 按 (protocol_version 升序, path 字典序) 确定性顺序扫描剩余包
        let mut remaining: Vec<&'a DiscoveredVersionPack> = discovered
            .iter()
            .filter(|pack| !selected_paths.contains_key(&pack.path))
            .collect();
        remaining.sort_by(|a, b| {
            a.manifest
                .protocol_version
                .cmp(&b.manifest.protocol_version)
                .then_with(|| a.path.cmp(&b.path))
        });

        for pack in remaining {
            let pvs = pack.manifest.declared_protocols();
            let mut collision: Option<(u32, &str, bool)> = None;
            for pv in &pvs {
                if let Some(&(owner_label, owner_explicit)) = claimed_protocols.get(pv) {
                    collision = Some((*pv, owner_label, owner_explicit));
                    break;
                }
            }
            if let Some((pv, owner_label, owner_explicit)) = collision {
                if owner_explicit {
                    warnings.push(format!(
                        "skipping auto-discovered version pack `{}` (protocol {pv} already claimed by explicit pack `{owner_label}`)",
                        pack.label
                    ));
                    continue;
                }
                return Err(format!(
                    "multiple version packs claim protocol {pv}: `{owner_label}` and `{}`; set `[version_packs].primary` / `protocol_packs` or `auto_discover = false`",
                    pack.label
                ));
            }

            if 1 + auxiliary.len() >= config.max_active_packs {
                warnings.push(format!(
                    "reached `version_packs.max_active_packs` ({}); skipping remaining pack `{}` (pv={})",
                    config.max_active_packs, pack.label, pack.manifest.protocol_version
                ));
                continue;
            }

            for pv in pvs {
                claimed_protocols.insert(pv, (pack.label.as_str(), false));
            }
            selected_paths.insert(&pack.path, ());
            auxiliary.push(pack);
        }
    }

    // 5. 校验显式协议别名
    for (&alias_pv, &target_pv) in &config.protocol_aliases {
        if let Some((owner, _)) = claimed_protocols.get(&alias_pv) {
            return Err(format!(
                "protocol alias {alias_pv} -> {target_pv} conflicts with loaded pack `{owner}` serving protocol {alias_pv}"
            ));
        }
        if !claimed_protocols.contains_key(&target_pv) {
            return Err(format!(
                "protocol alias {alias_pv} -> {target_pv} targets protocol {target_pv}, which has no active version pack"
            ));
        }
    }

    // 6. 确定 MOTD 展示协议
    let motd_protocol = match config.motd_protocol {
        Some(mpv) => {
            if !claimed_protocols.contains_key(&mpv) && !config.protocol_aliases.contains_key(&mpv)
            {
                return Err(format!(
                    "`version_packs.motd_protocol` ({mpv}) has no active version pack or alias"
                ));
            }
            mpv
        }
        None => primary.manifest.protocol_version,
    };

    Ok(ResolvedPackPlan {
        primary,
        auxiliary,
        protocol_aliases: config.protocol_aliases.clone(),
        motd_protocol,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version_control::SCVersionPackManifest;

    fn discovered(label: &str, name: &str, mc: &str, pv: u32) -> DiscoveredVersionPack {
        let mut aliases = vec![
            label.to_string(),
            name.to_string(),
            format!("{name}@{mc}"),
            format!("{name}-{mc}"),
            format!("pv:{pv}"),
        ];
        aliases.sort();
        aliases.dedup();
        DiscoveredVersionPack {
            path: PathBuf::from(format!("/packs/{label}")),
            is_dir: true,
            label: label.to_string(),
            aliases,
            manifest: SCVersionPackManifest {
                name: name.to_string(),
                description: "test".to_string(),
                authors: vec![],
                minecraft_version: mc.to_string(),
                minecraft_network_version: Some(mc.to_string()),
                protocol_version: pv,
                supported_protocols: vec![],
                codec_protocol_version: None,
                block_data: None,
            },
        }
    }

    #[test]
    fn resolves_arbitrary_non_hardcoded_protocol_versions_with_auto_discover() {
        let packs = vec![
            discovered("Vanilla-1.26.40", "Vanilla", "1.26.40", 2168),
            discovered("Vanilla-1.26.50", "Vanilla", "1.26.50", 2193),
            discovered("Vanilla-Future-2300", "Future", "1.27.10", 2300),
        ];
        let config = VersionPacksConfig {
            primary: Some("Vanilla-1.26.40".to_string()),
            auto_discover: true,
            ..Default::default()
        };
        let plan = resolve_pack_plan(&packs, &config).expect("arbitrary pv=2300 must be accepted");
        assert_eq!(plan.primary.label, "Vanilla-1.26.40");
        assert_eq!(plan.motd_protocol, 2168);
        let aux_pvs: Vec<u32> = plan
            .auxiliary
            .iter()
            .map(|p| p.manifest.protocol_version)
            .collect();
        assert_eq!(aux_pvs, vec![2193, 2300]);
    }

    #[test]
    fn single_pack_mode_disables_auto_discover() {
        let packs = vec![
            discovered("Vanilla-1.26.40", "Vanilla", "1.26.40", 2168),
            discovered("Vanilla-1.26.50", "Vanilla", "1.26.50", 2193),
        ];
        let config = VersionPacksConfig {
            primary: Some("Vanilla-1.26.40".to_string()),
            auto_discover: false,
            ..Default::default()
        };
        let plan = resolve_pack_plan(&packs, &config).unwrap();
        assert_eq!(plan.primary.label, "Vanilla-1.26.40");
        assert!(plan.auxiliary.is_empty());
    }

    #[test]
    fn duplicate_unselected_protocol_fails_closed_unless_primary_disambiguates() {
        let packs = vec![
            discovered("PackA-1.26.40", "PackA", "1.26.40", 2168),
            discovered("PackB-1.26.40", "PackB", "1.26.40", 2168),
        ];
        let err = resolve_pack_plan(&packs, &VersionPacksConfig::default()).unwrap_err();
        assert!(err.contains("2168"), "actual: {err}");

        let disambiguated = VersionPacksConfig {
            primary: Some("PackB-1.26.40".to_string()),
            auto_discover: true,
            ..Default::default()
        };
        let plan = resolve_pack_plan(&packs, &disambiguated).unwrap();
        assert_eq!(plan.primary.label, "PackB-1.26.40");
        assert!(plan.auxiliary.is_empty());
        assert_eq!(plan.warnings.len(), 1);
    }

    #[test]
    fn validates_protocol_aliases_and_motd_protocol() {
        let packs = vec![discovered("Vanilla-1.26.50", "Vanilla", "1.26.50", 2193)];
        let mut config = VersionPacksConfig::default();
        config.protocol_aliases.insert(2194, 2193);
        config.motd_protocol = Some(2194);
        let plan = resolve_pack_plan(&packs, &config).unwrap();
        assert_eq!(plan.motd_protocol, 2194);

        let mut bad = VersionPacksConfig::default();
        bad.protocol_aliases.insert(2194, 9999);
        assert!(resolve_pack_plan(&packs, &bad).is_err());
    }
}
