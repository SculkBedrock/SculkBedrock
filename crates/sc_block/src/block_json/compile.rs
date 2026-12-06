//! 解析后的方块 bundle 到快照的语义编译。
//!
//! Semantic compilation of parsed block bundles into snapshots.
//!
//! 由 [`super`] 再导出，既有引用路径保持不变。
//!
//! Re-exported from [`super`] so existing paths keep compiling.

use super::*;
use std::collections::{BTreeMap, HashMap};
use sc_packloader::block::{
    canonical_state_key, canonical_state_props, BlockBundleBudgets, BlockJsonBundle,
    BlockJsonError, ParsedBlockFile, PropValue,
};
use sc_packloader::block::BlockComponents;
use sc_packloader::macros::ComponentKey;
use crate::mining_drops::{compile_drops_from_loot, compile_mining};
use super::plant::compile_plant;

/// 把合并后的组件映射编译为固定列（逐状态）。
///
/// Compiles the merged component map into fixed columns (per state).
///
/// 输入在 packloader 解析期已逐项校验；本步骤检查合并后语义
/// （互斥、继承、存在性）并稠密编译，失败即拒绝整个包
/// （无部分快照、无回退）。
///
/// Inputs were validated per item at packloader parse time; this step checks post-merge semantics
/// (exclusion, inheritance, existence) and compiles densely, rejecting the whole pack on failure
/// (no partial snapshot, no fallback).
///
/// - `snapshot`: 目标快照（整行追加写入）
/// - `ctx`: 单状态只读编译上下文（合并组件、战利品表、定位信息、预算、物品探测）
/// - `warnings`: 告警收集器
fn compile_state_columns(
    snapshot: &mut BlockJsonSnapshot,
    ctx: &StateCompileCtx<'_>,
    warnings: &mut Vec<String>,
) -> Result<(), BlockJsonError> {
    use sc_packloader::block::component::*;

    let merged = ctx.merged;
    let key = ctx.key;
    let field = |name: &str| format!("$.minecraft:block.components.{name}（状态 {key:?}）");

    // ---- 跨组件语义检查（手写：互斥关系不是"列"，塞进列宏只会更难读）----
    // Post-merge semantic checks (cross-layer conflicts; single layers already rejected in packloader).
    if merged.contains_key(DestructibleByMining::NAME) && merged.contains_key(Unbreakable::NAME) {
        return Err(BlockJsonError::new(
            ctx.pack_id,
            ctx.file,
            field("minecraft:destructible_by_mining"),
            format!(
                "状态 {key:?} 同时存在 minecraft:destructible_by_mining 与 sc:unbreakable（互斥）"
            ),
        ));
    }
    if merged.contains_key(Unbreakable::NAME) && merged.contains_key(Mining::NAME) {
        return Err(BlockJsonError::new(
            ctx.pack_id,
            ctx.file,
            field("sc:mining"),
            format!("状态 {key:?} 同时存在 sc:unbreakable 与 sc:mining（互斥）"),
        ));
    }

    // ---- 只依赖自身组件的列（字段/解码/错误包装由 `define_block_columns!` 生成）----
    let indep = compile_independent_columns(ctx)?;

    // ---- 派生列（跨组件或一拆多，编译逻辑保持手写）----
    let (liquid, fluids): (Option<Box<str>>, Option<crate::fluid::FluidCompiled>) =
        match ctx.decode::<Liquid>()? {
            None => (None, None),
            Some(l) => (
                Some(Box::from(l.kind.as_str())),
                Some(crate::fluid::FluidCompiled::from_component(&l)),
            ),
        };
    let block_tick: Option<crate::fluid::BlockTickCompiled> = match ctx.decode::<BlockTick>()? {
        None => None,
        Some(bt) => Some(crate::fluid::BlockTickCompiled::from_component(&bt)),
    };
    // mining / drops 编译（继承、存在性、预算；告警只收集不拒绝）。
    let mining = compile_mining(
        merged,
        indep.mining_seconds,
        ctx.pack_id,
        ctx.file,
        key,
        ctx.budgets,
        ctx.item_exists,
        warnings,
    )?;
    let drops = compile_drops_from_loot(
        indep.loot.as_deref(),
        ctx.loot_tables,
        ctx.pack_id,
        ctx.file,
        key,
        ctx.budgets,
        ctx.item_exists,
    )?;
    let (plant, plant_double_role) = compile_plant(
        merged,
        indep.can_contain_liquid,
        ctx.file_properties,
        ctx.state_props,
        ctx.pack_id,
        ctx.file,
        key,
    )?;
    // 声明了 sc:plant 但未显式写 sc:block_tick 时，默认按 delay=1 参与邻格检查。
    let block_tick = block_tick.or_else(|| {
        plant.as_ref().map(|_| crate::fluid::BlockTickCompiled {
            delay: 1,
            priority: 0,
        })
    });

    let mut plugin = Vec::new();
    for (name, value) in merged.iter() {
        if !BlockComponents::is_known(name) {
            plugin.push((Box::from(name.as_str()), value.clone()));
        }
    }
    let reacts = fluids.is_some() || block_tick.is_some();

    // 一次压入整行：漏填任何一列都是编译错误，列间也不可能错位。
    snapshot.push_row(StateCompiledRow {
        indep,
        liquid,
        fluids,
        block_ticks: block_tick,
        reacts_to_neighbor: reacts,
        mining,
        drops,
        plants: plant,
        plant_double_roles: plant_double_role,
        plugin_components: plugin,
    });
    Ok(())
}

/// 辅协议版本包方块的轻量哈希摘要（仅保留默认态哈希与全部状态哈希集合）。
///
/// Lightweight block hash summary for auxiliary protocol packs (default-state
/// hashes and valid state-hash set only; no gameplay columns compiled).
#[derive(Clone, Debug, Default)]
pub struct BlockHashSummary {
    pub default_hashes: HashMap<Box<str>, u32>,
    pub valid_hashes: std::collections::HashSet<u32>,
}

/// 从 `BlockJsonBundle` 提取全量方块状态哈希与默认态哈希。
///
/// Extracts all valid block-state FNV1a hashes and default-state hashes from a `BlockJsonBundle`.
pub fn extract_bundle_hash_summary(bundle: &BlockJsonBundle) -> BlockHashSummary {
    let mut default_hashes = HashMap::with_capacity(bundle.files.len());
    let total_states: usize = bundle.files.iter().map(|f| f.state_count()).sum();
    let mut valid_hashes = std::collections::HashSet::with_capacity(total_states);
    for file in &bundle.files {
        for index in 0..file.state_count() {
            let props = canonical_state_props(&file.properties, index);
            let states_nbt = states_nbt_of(&props);
            let hash = sc_world::leveldb::block_hash::block_state_hash(
                &file.identifier,
                Some(&states_nbt),
            );
            valid_hashes.insert(hash);
            if index == 0 {
                default_hashes.insert(Box::from(file.identifier.as_str()), hash);
            }
        }
    }
    BlockHashSummary {
        default_hashes,
        valid_hashes,
    }
}

/// 从旧版 `block_palette.nbt` 字节提取全部方块状态哈希与首次出现的默认态哈希。
///
/// Extracts block-state hashes and first-seen default hashes from legacy `block_palette.nbt` bytes.
pub fn extract_palette_hash_summary(bytes: &[u8]) -> Result<BlockHashSummary, String> {
    let entries = sc_packloader::block::parse_legacy_palette_entries(bytes)?;
    let mut default_hashes = HashMap::new();
    let mut valid_hashes = std::collections::HashSet::with_capacity(entries.len());
    for entry in entries {
        let hash =
            sc_world::leveldb::block_hash::block_state_hash(&entry.name, entry.states.as_ref());
        valid_hashes.insert(hash);
        default_hashes
            .entry(Box::from(entry.name.as_str()))
            .or_insert(hash);
    }
    Ok(BlockHashSummary {
        default_hashes,
        valid_hashes,
    })
}

/// 编译整个 bundle。`preexisting` 是既有状态查询（生产传全局字典探测，
/// 测试传隔离表）：`hash -> (标识符, 类型化键)`；规范状态不同即使整包失败。
/// `item_exists` 是工具/掉落物品存在性查询（生产传版本包物品注册表探测，
/// 测试传隔离表；未知即拒绝整个包，无 `default` 回退）。
///
/// Compiles the whole bundle. `preexisting` is the existing-state lookup (production passes the global
/// dictionary probe, tests pass an isolated table): `hash -> (identifier, typed key)`; a differing canonical
/// state fails the whole pack.
/// `item_exists` is the tool/drop item existence lookup (production passes the version-pack item registry
/// probe, tests pass an isolated table; unknown rejects the whole pack, no `default` fallback).
///
/// 成功时返回完整校验的快照加告警（如值冲突；告警不拒绝）；
/// 失败时不产出部分结果（调用方不得发布）。
///
/// On success returns the fully validated snapshot plus warnings (e.g. conflicting values; warnings do not reject);
/// on failure produces no partial output (callers must not publish).
///
/// - `bundle`: 解析后的方块 bundle
/// - `pack_id`: 包标识（错误定位用）
/// - `budgets`: bundle 预算
/// - `preexisting`: 既有状态查询
/// - `item_exists`: 物品存在性判定
pub fn compile_bundle(
    bundle: &BlockJsonBundle,
    pack_id: &str,
    budgets: &BlockBundleBudgets,
    preexisting: &dyn Fn(u32) -> Option<(Box<str>, Box<str>)>,
    item_exists: &dyn Fn(&str) -> bool,
) -> Result<(BlockJsonSnapshot, Vec<String>), BlockJsonError> {
    use sc_packloader::block::{NETWORK_ID_MODE_HASHED, NETWORK_ID_MODE_PALETTE};
    if bundle.network_id_mode != NETWORK_ID_MODE_HASHED
        && bundle.network_id_mode != NETWORK_ID_MODE_PALETTE
    {
        return Err(BlockJsonError::new(
            pack_id,
            "<bundle>",
            "$.block_data.network_id_mode",
            format!("不支持的 network_id_mode {:?}", bundle.network_id_mode),
        ));
    }
    // Compiles in canonical path order: independent of packloader enumeration order.
    let mut ordered: Vec<&ParsedBlockFile> = bundle.files.iter().collect();
    ordered.sort_by(|a, b| a.zip_path.cmp(&b.zip_path));
    let total_states: usize = ordered.iter().map(|f| f.state_count()).sum();
    if total_states > budgets.max_total_states {
        return Err(BlockJsonError::new(
            pack_id,
            "<bundle>",
            "$",
            format!(
                "总状态数 {total_states} 超出预算 {}",
                budgets.max_total_states
            ),
        ));
    }

    // ---- Enumerates canonical states per file (schema canonical order, same rule as parse time) ----
    /// 富状态中间表示（规范键、类型化键、哈希、network id 与属性）。
    ///
    /// Rich-state intermediate representation (canonical key, typed key, hash,
    /// network id and props).
    struct RichState {
        key: String,
        typed_key: Box<str>,
        hash: u32,
        network_id: u32,
        props: Vec<(String, PropValue)>,
    }
    let mut rich: Vec<Vec<RichState>> = Vec::with_capacity(ordered.len());
    for file in ordered.iter() {
        let mut states = Vec::with_capacity(file.state_count());
        for index in 0..file.state_count() {
            let props = canonical_state_props(&file.properties, index);
            let states_nbt = states_nbt_of(&props);
            states.push(RichState {
                key: canonical_state_key(&props),
                typed_key: typed_state_key(&file.identifier, &props),
                hash: sc_world::leveldb::block_hash::block_state_hash(
                    &file.identifier,
                    Some(&states_nbt),
                ),
                network_id: file.network_ids[index],
                props,
            });
        }
        // Enumeration rules guarantee uniqueness; rechecked here (guards internal inconsistency).
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for st in states.iter() {
            if let Some(prev) = seen.insert(st.typed_key.as_ref(), st.key.as_str()) {
                return Err(BlockJsonError::new(
                    pack_id,
                    &file.zip_path,
                    "$.minecraft:block.sc:protocol_runtime_ids",
                    format!(
                        "重复的规范状态：key {prev:?} 与 {:?} 的带类型 states 相同",
                        st.key
                    ),
                ));
            }
        }
        rich.push(states);
    }

    // ---- Cross-file checks ----
    let mut seen_identifiers: HashMap<&str, &str> = HashMap::new();
    let mut network_map: HashMap<u32, (u32, String, String)> = HashMap::new();
    let mut hash_map: HashMap<u32, (String, Box<str>, String, String)> = HashMap::new();
    for (file, states) in ordered.iter().zip(rich.iter()) {
        if let Some(prev) =
            seen_identifiers.insert(file.identifier.as_str(), file.zip_path.as_str())
        {
            return Err(BlockJsonError::new(
                pack_id,
                &file.zip_path,
                "$.minecraft:block.description.identifier",
                format!(
                    "重复 identifier {:?}（已见于 {prev:?}；首版不提供隐式覆盖）",
                    file.identifier
                ),
            ));
        }
        for st in states.iter() {
            let id_field = format!("$.minecraft:block.sc:protocol_runtime_ids[{:?}]", st.key);
            if let Some((prev_hash, prev_file, prev_key)) = network_map.get(&st.network_id) {
                if *prev_hash != st.hash {
                    return Err(BlockJsonError::new(
                        pack_id,
                        &file.zip_path,
                        &id_field,
                        format!(
                            "protocol_runtime_id {} 与 {prev_file:?} 的 {prev_key:?} 重复但规范状态不同",
                            st.network_id
                        ),
                    ));
                }
            } else {
                network_map.insert(
                    st.network_id,
                    (st.hash, file.zip_path.clone(), st.key.clone()),
                );
            }
            if let Some((prev_id, prev_key, prev_file, prev_state)) = hash_map.get(&st.hash) {
                if prev_id != &file.identifier || prev_key != &st.typed_key {
                    return Err(BlockJsonError::new(
                        pack_id,
                        &file.zip_path,
                        &id_field,
                        format!(
                            "FNV 状态哈希冲突：与 {prev_file:?} 的 {prev_id:?}/{prev_state:?} 哈希相同但规范状态不同（整包拒绝，不做首见覆盖）",
                        ),
                    ));
                }
            } else {
                hash_map.insert(
                    st.hash,
                    (
                        file.identifier.clone(),
                        st.typed_key.clone(),
                        file.zip_path.clone(),
                        st.key.clone(),
                    ),
                );
            }
            if let Some((prev_id, prev_key)) = preexisting(st.hash) {
                if prev_id.as_ref() != file.identifier || prev_key.as_ref() != st.typed_key.as_ref()
                {
                    return Err(BlockJsonError::new(
                        pack_id,
                        &file.zip_path,
                        &id_field,
                        format!(
                            "与已存在状态冲突：哈希 {:#x} 已对应 {prev_id:?}（旧存档/字典中的不同规范状态），拒绝覆盖",
                            st.hash
                        ),
                    ));
                }
            }
        }
    }

    // minecraft:air must exist as the single empty state (baseline for world fill and generators; never guessed).
    let air = ordered
        .iter()
        .find(|f| f.identifier == "minecraft:air")
        .ok_or_else(|| BlockJsonError::new(pack_id, "<bundle>", "$", "缺少 minecraft:air 定义"))?;
    if air.state_count() != 1 || !air.properties.is_empty() {
        return Err(BlockJsonError::new(
            pack_id,
            &air.zip_path,
            "$.minecraft:block.description.states",
            "minecraft:air 必须为单个空状态",
        ));
    }

    // ---- permutation condition evaluation plus overlapping-overlay rejection (array-order independent) ----
    for file in ordered.iter() {
        let mut covered: HashMap<usize, HashMap<String, usize>> = HashMap::new();
        for (j, perm) in file.permutations.iter().enumerate() {
            let matched: Vec<usize> = (0..file.state_count())
                .filter(|s| {
                    perm.condition
                        .matches(&canonical_state_props(&file.properties, *s))
                })
                .collect();
            // Declared value domains guarantee condition-match existence; defensively rechecked here.
            if matched.is_empty() {
                return Err(BlockJsonError::new(
                    pack_id,
                    &file.zip_path,
                    format!("$.minecraft:block.permutations[{j}].condition"),
                    "条件不匹配任何合法状态",
                ));
            }
            for s in matched {
                let entry = covered.entry(s).or_default();
                for name in perm.components.keys() {
                    if let Some(prev) = entry.insert(name.clone(), j) {
                        let key = canonical_state_key(&canonical_state_props(&file.properties, s));
                        return Err(BlockJsonError::new(
                            pack_id,
                            &file.zip_path,
                            format!("$.minecraft:block.permutations[{j}]"),
                            format!(
                                "状态 {key:?} 的组件 {name:?} 已被规则 {prev} 覆盖（不依赖数组顺序，重叠即失败）"
                            ),
                        ));
                    }
                }
            }
        }
    }

    // ---- Assigns dense ids: types sorted by identifier, states by (identifier, typed key) ----
    let mut type_order: Vec<usize> = (0..ordered.len()).collect();
    type_order.sort_by(|a, b| ordered[*a].identifier.cmp(&ordered[*b].identifier));

    let mut state_order: Vec<(usize, usize)> = Vec::with_capacity(total_states);
    for (fi, states) in rich.iter().enumerate() {
        for (si, _) in states.iter().enumerate() {
            state_order.push((fi, si));
        }
    }
    state_order.sort_by(|a, b| {
        ordered[a.0]
            .identifier
            .cmp(&ordered[b.0].identifier)
            .then_with(|| rich[a.0][a.1].typed_key.cmp(&rich[b.0][b.1].typed_key))
    });

    // permutation expansion: shared components plus overlay (whole-component value replacement).
    // Merging happens at the validated JSON-map level (`BTreeMap::extend` overwrites same-name keys),
    // then fixed-column conversion runs once.
    let mut merged_maps: HashMap<(usize, usize), BTreeMap<String, serde_json::Value>> =
        HashMap::new();
    for (fi, file) in ordered.iter().enumerate() {
        for si in 0..file.state_count() {
            merged_maps.insert((fi, si), file.base.clone());
        }
        for perm in file.permutations.iter() {
            for si in 0..file.state_count() {
                if !perm
                    .condition
                    .matches(&canonical_state_props(&file.properties, si))
                {
                    continue;
                }
                let merged = merged_maps.get_mut(&(fi, si)).expect("merged maps");
                merged.extend(perm.components.clone());
            }
        }
    }

    // 元信息容器与全部稠密列由列宏统一预分配（列清单只有 `define_block_columns!` 一处）。
    let mut snapshot = BlockJsonSnapshot::with_capacity(total_states, ordered.len());
    snapshot.schema_version = bundle.schema_version;
    snapshot.network_id_mode = bundle.network_id_mode.clone();
    snapshot.fingerprint = bundle.fingerprint;

    let mut index_of: HashMap<(usize, usize), u32> = HashMap::with_capacity(total_states);
    for (idx, (fi, si)) in state_order.iter().enumerate() {
        index_of.insert((*fi, *si), idx as u32);
    }
    let mut warnings: Vec<String> = Vec::new();
    for (idx, (fi, si)) in state_order.iter().enumerate() {
        let file = &ordered[*fi];
        let st = &rich[*fi][*si];
        let merged = merged_maps.remove(&(*fi, *si)).expect("merged maps");
        let state_ctx = StateCompileCtx {
            merged: &merged,
            loot_tables: &bundle.loot_tables,
            file_properties: &file.properties,
            state_props: &st.props,
            pack_id,
            file: &file.zip_path,
            key: &st.key,
            budgets,
            item_exists,
        };
        compile_state_columns(&mut snapshot, &state_ctx, &mut warnings)?;
        snapshot.by_hash.insert(st.hash, idx as u32);
        snapshot.by_network_id.insert(st.network_id, idx as u32);
        snapshot.by_typed.insert(
            (Box::from(file.identifier.as_str()), st.typed_key.clone()),
            idx as u32,
        );
        snapshot.states.push(SnapState {
            index: idx as u32,
            type_id: 0,
            key: Box::from(st.key.as_str()),
            hash: st.hash,
            network_id: st.network_id,
            typed_key: st.typed_key.clone(),
            props: st.props.clone(),
        });
    }
    for (type_id, fi) in type_order.iter().enumerate() {
        let file = &ordered[*fi];
        let mut state_ids: Vec<u32> = (0..file.state_count())
            .map(|si| index_of[&(*fi, si)])
            .collect();
        state_ids.sort_unstable();
        // Default-state index = canonical index 0 (first declared value of every property).
        let default_state = index_of[&(*fi, file.default_index)];
        for sid in state_ids.iter() {
            snapshot.states[*sid as usize].type_id = type_id as u32;
        }
        snapshot
            .defaults
            .insert(Box::from(file.identifier.as_str()), default_state);
        snapshot.types.push(SnapType {
            identifier: Box::from(file.identifier.as_str()),
            file: Box::from(file.zip_path.as_str()),
            type_id: type_id as u32,
            properties: file.properties.clone(),
            default_state,
            state_ids,
        });
    }

    // Column-length invariant: every generated dense column must match `states`.
    snapshot.debug_assert_column_lengths();

    Ok((snapshot, warnings))
}