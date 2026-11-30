//! 版本包与 Java 数据包世界生成资产编排与闭环验证。
//!
//! Prepares, resolves, and compiles raw pack/datapack JSONs into immutable runtime assets.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use crate::config::{DimensionConfig, DimensionKind, WorldgenSchemaMode};
use crate::density::DensityPlan;
use crate::error::WorldgenError;
use crate::schema::biome_parameters::MultiNoiseParameterListFile;
use crate::schema::density_function::DensityNode;
use crate::schema::java_to_bedrock_map::BiomeIdRegistry;
use crate::schema::legacy_pack_adapter::{
    canonical_resource_id, collect_density_references, collect_noise_references,
    parse_density_function_bytes, parse_noise_settings_bytes, parse_surface_rule_bytes,
};
use crate::schema::noise::NoiseParameters;
use crate::schema::noise_settings::NoiseSettingsSpec;
use crate::schema::surface_rule::{SurfaceConditionSpec, SurfaceRuleNode};
use sc_world::generation::descriptor::GeneratorDescriptor;

/// 启动期从版本包/数据包注入的核心世界生成原始 JSON 集合。
#[derive(Clone, Debug, Default)]
pub struct WorldgenSources {
    pub density_functions: BTreeMap<String, Vec<u8>>,
    pub noises: BTreeMap<String, Vec<u8>>,
    pub noise_settings: BTreeMap<String, Vec<u8>>,
    pub material_rules: BTreeMap<String, Vec<u8>>,
    pub surface_rules: BTreeMap<String, Vec<u8>>,
    pub biome_parameters: BTreeMap<String, Vec<u8>>,
}

impl WorldgenSources {
    pub fn is_empty(&self) -> bool {
        self.density_functions.is_empty()
            && self.noises.is_empty()
            && self.noise_settings.is_empty()
            && self.material_rules.is_empty()
            && self.surface_rules.is_empty()
            && self.biome_parameters.is_empty()
    }

    pub fn len(&self) -> usize {
        self.density_functions.len()
            + self.noises.len()
            + self.noise_settings.len()
            + self.material_rules.len()
            + self.surface_rules.len()
            + self.biome_parameters.len()
    }
}

/// 版本包及行为包中的生物群系、结构与装饰特征原始资产。
#[derive(Clone, Debug, Default)]
pub struct WorldgenPackSources {
    pub biome_ids_json: Option<Vec<u8>>,
    pub biomes: BTreeMap<String, Vec<u8>>,
    pub feature_rules: BTreeMap<String, Vec<u8>>,
    pub features: BTreeMap<String, Vec<u8>>,
    pub worldgen_biomes: BTreeMap<String, Vec<u8>>,
    pub configured_features: BTreeMap<String, Vec<u8>>,
    pub placed_features: BTreeMap<String, Vec<u8>>,
    /// 原版方块标签 `tags/block/*.json`。
    pub block_tags: BTreeMap<String, Vec<u8>>,
    /// 原版 `worldgen/block_state_provider/*.json`。
    pub block_state_providers: BTreeMap<String, Vec<u8>>,
    pub worldgen_structures: BTreeMap<String, Vec<u8>>,
    pub worldgen_structure_sets: BTreeMap<String, Vec<u8>>,
    pub worldgen_template_pools: BTreeMap<String, Vec<u8>>,
    pub worldgen_processors: BTreeMap<String, Vec<u8>>,
    pub structure_templates: BTreeMap<String, Vec<u8>>,
}

impl WorldgenPackSources {
    pub fn is_empty(&self) -> bool {
        self.biome_ids_json.is_none()
            && self.biomes.is_empty()
            && self.feature_rules.is_empty()
            && self.features.is_empty()
            && self.worldgen_biomes.is_empty()
            && self.configured_features.is_empty()
            && self.placed_features.is_empty()
            && self.block_tags.is_empty()
            && self.block_state_providers.is_empty()
            && self.worldgen_structures.is_empty()
            && self.worldgen_structure_sets.is_empty()
            && self.worldgen_template_pools.is_empty()
            && self.worldgen_processors.is_empty()
            && self.structure_templates.is_empty()
    }
}

/// 闭合图中的单个可达密度节点记录。
#[derive(Clone, Debug)]
pub struct ClosureNode {
    pub id: String,
    pub node: DensityNode,
}

/// 从 `noise_settings` 根解析出的闭合依赖图及双指纹摘要。
#[derive(Clone, Debug, Default)]
pub struct PreparedWorldgen {
    pub root: String,
    pub closure: BTreeMap<String, ClosureNode>,
    pub edges: Vec<(String, String)>,
    pub referenced_noises: BTreeSet<String>,
    pub content_fingerprint: u64,
    pub closure_fingerprint: u64,
}

/// 链接并编译后的维度 NoiseSettings（保持与 `sc_bootstrap` 字段契约兼容）。
#[derive(Clone, Debug)]
pub struct CompiledNoiseSettings {
    pub dimension: DimensionConfig,
    pub spec: NoiseSettingsSpec,
    pub router: BTreeMap<String, usize>,
    pub noises: BTreeMap<String, NoiseParameters>,
    pub surface_rule: Option<SurfaceRuleNode>,
    pub overworld_biomes: Option<MultiNoiseParameterListFile>,
    pub nether_biomes: Option<MultiNoiseParameterListFile>,
}

/// 编译后的行为包/版本包生物群系、特征与结构资产摘要。
#[derive(Clone, Debug, Default)]
pub struct CompiledPackAssets {
    pub warnings: Vec<String>,
    pub biome_ids: BiomeIdRegistry,
    pub biome_count: usize,
    pub feature_rule_count: usize,
    pub feature_count: usize,
    pub structure_template_count: usize,
    pub structure_sets: BTreeMap<String, Vec<u8>>,
    pub feature_rules: BTreeMap<String, Vec<u8>>,
    pub placed_features: BTreeMap<String, Vec<u8>>,
    /// 原版 `worldgen/feature`（configured feature）原始 JSON。
    pub configured_features: BTreeMap<String, Vec<u8>>,
    /// 原版 `worldgen/biome` 原始 JSON（提供 11 step feature 列表）。
    pub worldgen_biomes: BTreeMap<String, Vec<u8>>,
    /// 原版方块标签 `tags/block/*.json`。
    pub block_tags: BTreeMap<String, Vec<u8>>,
    /// 原版 `worldgen/block_state_provider/*.json`。
    pub block_state_providers: BTreeMap<String, Vec<u8>>,
    /// 全局 feature 排序表（vanilla 11 step + 全局 index），decorator seed 的正确基础。
    pub feature_order: crate::layer3_decoration::FeatureOrderTable,
    pub jigsaw: crate::layer2_structure::CompiledJigsawLibrary,
}

/// 从 vanilla biome JSON 构建全局 feature 排序表；缺失 biome 时退化为按维度空表。
fn build_feature_order(
    worldgen_biomes: &BTreeMap<String, Vec<u8>>,
) -> crate::layer3_decoration::FeatureOrderTable {
    use crate::layer3_decoration::{
        BiomeFeatureTable, FeatureOrderTable, OVERWORLD_BIOME_ORDER,
    };
    use crate::schema::vanilla_feature::BiomeFeatures;

    let mut table = BiomeFeatureTable::new();
    for (name, bytes) in worldgen_biomes {
        if let Ok(biome) = serde_json::from_slice::<BiomeFeatures>(bytes) {
            table.insert(name.clone(), biome.features);
        }
    }
    // 生产使用主世界排序（Nether/End 可通过维度重建，接口预留）。
    FeatureOrderTable::build(OVERWORLD_BIOME_ORDER, &table)
}

impl CompiledPackAssets {
    /// 编译版本包扩展资产并收集告警而不崩溃。
    pub fn compile(sources: &WorldgenPackSources) -> Self {
        let (biome_ids, warnings) =
            BiomeIdRegistry::from_json_bytes(sources.biome_ids_json.as_deref());
        let jigsaw = crate::layer2_structure::CompiledJigsawLibrary::compile(
            &sources.worldgen_structures,
            &sources.worldgen_template_pools,
            &sources.worldgen_processors,
            &sources.structure_templates,
        );
        // 命名 provider 注册表是进程级只读缓存，须在特征编译前安装。
        crate::layer3_decoration::vanilla::ir::install_named_providers(
            &sources.block_state_providers,
        );
        let feature_order = build_feature_order(&sources.worldgen_biomes);
        Self {
            warnings,
            biome_ids,
            biome_count: sources.biomes.len() + sources.worldgen_biomes.len(),
            feature_rule_count: sources.feature_rules.len() + sources.placed_features.len(),
            feature_count: sources.features.len() + sources.configured_features.len(),
            structure_template_count: sources.structure_templates.len()
                + sources.worldgen_structures.len(),
            structure_sets: sources.worldgen_structure_sets.clone(),
            feature_rules: sources.feature_rules.clone(),
            placed_features: sources.placed_features.clone(),
            configured_features: sources.configured_features.clone(),
            worldgen_biomes: sources.worldgen_biomes.clone(),
            block_tags: sources.block_tags.clone(),
            block_state_providers: sources.block_state_providers.clone(),
            feature_order,
            jigsaw,
        }
    }
}

/// 全局共享、线程安全、不可变的已编译世界生成定义。
#[derive(Clone, Debug)]
pub struct CompiledWorldgen {
    inner: Arc<CompiledWorldgenInner>,
}

#[derive(Debug)]
struct CompiledWorldgenInner {
    root: String,
    prepared: PreparedWorldgen,
    settings: CompiledNoiseSettings,
    plan: Arc<DensityPlan>,
    pack_assets: Option<Arc<CompiledPackAssets>>,
}

impl CompiledWorldgen {
    /// 使用默认宽松模式（Java Datapack 优先 + 兼容过渡版本包键）编译世界生成定义。
    pub fn compile(sources: &WorldgenSources, root: &str) -> Result<Self, WorldgenError> {
        Self::compile_with_mode(sources, root, WorldgenSchemaMode::AutoPreferJavaDatapack)
    }

    /// 按指定方言策略（如 `StrictJavaDatapack`）编译世界生成定义。
    pub fn compile_with_mode(
        sources: &WorldgenSources,
        root: &str,
        mode: WorldgenSchemaMode,
    ) -> Result<Self, WorldgenError> {
        let canonical_root = canonical_resource_id(root);
        let settings_bytes = find_by_canonical(&sources.noise_settings, &canonical_root)
            .ok_or_else(|| WorldgenError::InvalidRoot(canonical_root.clone()))?;
        let spec = parse_noise_settings_bytes(&canonical_root, settings_bytes, mode)?;

        let mut density_defs: BTreeMap<String, DensityNode> = BTreeMap::new();
        for (raw_k, bytes) in &sources.density_functions {
            let key = canonical_resource_id(raw_k);
            let node = parse_density_function_bytes(&key, bytes, mode)?;
            density_defs.insert(key, node);
        }

        // BFS 收集根路由可达密度函数与噪声依赖，构造成闭环并校验缺失与环路。
        let mut queue = VecDeque::new();
        let mut visited_density = BTreeSet::new();
        let mut closure = BTreeMap::new();
        let mut edges = Vec::new();
        let mut referenced_noises = BTreeSet::new();

        for (slot_name, root_node) in spec.noise_router.iter_named() {
            let mut refs = Vec::new();
            collect_density_references(root_node, &mut refs);
            extend_noise_refs(root_node, &mut referenced_noises);
            for target in refs {
                edges.push((format!("router:{slot_name}"), target.clone()));
                if visited_density.insert(target.clone()) {
                    queue.push_back((format!("router:{slot_name}"), target));
                }
            }
        }

        // 先加载 surface/material rule 并把其中的 ore_vein density 引用并入队列
        let mut rule_pool = BTreeMap::new();
        for (k, bytes) in &sources.material_rules {
            let id = canonical_resource_id(k);
            rule_pool.insert(id.clone(), parse_surface_rule_bytes(&id, bytes)?);
        }
        for (k, bytes) in &sources.surface_rules {
            let id = canonical_resource_id(k);
            rule_pool.insert(id.clone(), parse_surface_rule_bytes(&id, bytes)?);
        }

        let surface_rule = if let Some(inline) = &spec.surface_rule_inline {
            Some(inline.clone())
        } else if let Some(rule_ref) = &spec.surface_rule_ref {
            if rule_pool.is_empty() {
                None
            } else {
                Some(resolve_surface_rule_tree(
                    &canonical_resource_id(rule_ref),
                    &rule_pool,
                    &mut BTreeSet::new(),
                )?)
            }
        } else {
            None
        };
        let mut extra_density_roots = Vec::new();
        if let Some(sr) = &surface_rule {
            let mut sr_density_refs = Vec::new();
            collect_surface_rule_refs(sr, &mut referenced_noises, &mut sr_density_refs);
            for target in sr_density_refs {
                edges.push(("surface_rule".to_string(), target.clone()));
                extra_density_roots.push(target.clone());
                if visited_density.insert(target.clone()) {
                    queue.push_back(("surface_rule".to_string(), target));
                }
            }
        }
        const SURFACE_TERRAIN_NOISES: &[&str] = &[
            "minecraft:surface",
            "minecraft:surface_secondary",
            "minecraft:clay_bands_offset",
            "minecraft:badlands_pillar",
            "minecraft:badlands_surface",
            "minecraft:badlands_pillar_roof",
            "minecraft:iceberg_pillar",
            "minecraft:iceberg_pillar_roof",
            "minecraft:iceberg_surface",
        ];
        for &req in SURFACE_TERRAIN_NOISES {
            if find_by_canonical(&sources.noises, req).is_some() {
                referenced_noises.insert(req.to_string());
            }
        }

        while let Some((from_id, id)) = queue.pop_front() {
            let node = density_defs
                .get(&id)
                .ok_or_else(|| WorldgenError::UnresolvedReference {
                    from: from_id,
                    reference: id.clone(),
                })?
                .clone();
            let mut child_refs = Vec::new();
            collect_density_references(&node, &mut child_refs);
            extend_noise_refs(&node, &mut referenced_noises);
            for child in child_refs {
                edges.push((id.clone(), child.clone()));
                if visited_density.insert(child.clone()) {
                    queue.push_back((id.clone(), child));
                }
            }
            closure.insert(id.clone(), ClosureNode { id, node });
        }

        // 编译可达密度闭包成扁平 DAG 计划
        let plan = Arc::new(DensityPlan::compile_with_extras(
            &spec.noise_router,
            &extra_density_roots,
            &closure,
        )?);

        let mut noises = BTreeMap::new();
        let allow_legacy = mode == WorldgenSchemaMode::AutoPreferJavaDatapack;
        for (raw_k, bytes) in &sources.noises {
            let id = canonical_resource_id(raw_k);
            if referenced_noises.contains(&id) || sources.noise_settings.len() <= 7 {
                let parsed = NoiseParameters::parse_json_bytes(bytes, allow_legacy).map_err(|e| {
                    WorldgenError::AssetParse {
                        path: id.clone(),
                        message: e.to_string(),
                    }
                })?;
                noises.insert(id, parsed);
            }
        }
        for req_noise in &referenced_noises {
            if !noises.contains_key(req_noise) {
                return Err(WorldgenError::UnboundNoise(req_noise.clone()));
            }
        }

        let mut overworld_biomes = None;
        let mut nether_biomes = None;
        for (raw_k, bytes) in &sources.biome_parameters {
            let id = canonical_resource_id(raw_k);
            if id.ends_with("overworld") {
                overworld_biomes = Some(parse_biome_params(&id, bytes)?);
            } else if id.ends_with("nether") {
                nether_biomes = Some(parse_biome_params(&id, bytes)?);
            }
        }

        let mut router_slots = BTreeMap::new();
        for (idx, (name, _)) in spec.noise_router.iter_named().into_iter().enumerate() {
            router_slots.insert(name.to_string(), idx);
        }

        let (cell_xz, cell_y) = spec.explicit_cell_size.unwrap_or_else(|| {
            (
                spec.noise.cell_width_blocks(),
                spec.noise.cell_height_blocks(),
            )
        });
        let dimension = DimensionConfig {
            dimension: DimensionKind::from_root_name(&canonical_root),
            min_y: spec.noise.min_y,
            height: spec.noise.height,
            cell_size_xz: cell_xz,
            cell_size_y: cell_y,
            sea_level: spec.sea_level,
            aquifers_enabled: spec.aquifers_enabled,
            ore_veins_enabled: spec.ore_veins_enabled,
            legacy_random_source: spec.legacy_random_source,
            default_block: spec.default_block.clone(),
            default_fluid: spec.default_fluid.clone(),
        };

        let content_fingerprint = fingerprint_sources(sources);
        let closure_fingerprint = fingerprint_closure(&canonical_root, &closure, &edges, &dimension);

        let prepared = PreparedWorldgen {
            root: canonical_root.clone(),
            closure,
            edges,
            referenced_noises,
            content_fingerprint,
            closure_fingerprint,
        };

        let settings = CompiledNoiseSettings {
            dimension,
            spec,
            router: router_slots,
            noises,
            surface_rule,
            overworld_biomes,
            nether_biomes,
        };

        Ok(Self {
            inner: Arc::new(CompiledWorldgenInner {
                root: canonical_root,
                prepared,
                settings,
                plan,
                pack_assets: None,
            }),
        })
    }

    /// 绑定额外编译好的生物群系/结构/特征版本包资产。
    pub fn with_pack_assets(self, assets: Arc<CompiledPackAssets>) -> Self {
        let next = CompiledWorldgenInner {
            root: self.inner.root.clone(),
            prepared: self.inner.prepared.clone(),
            settings: self.inner.settings.clone(),
            plan: Arc::clone(&self.inner.plan),
            pack_assets: Some(assets),
        };
        Self {
            inner: Arc::new(next),
        }
    }

    /// 构造带真实 `BiomeIdRegistry` 的编译期生物群系数据源。
    pub fn build_biome_source(&self) -> crate::biome::CompiledBiomeSource {
        let fallback_registry = BiomeIdRegistry::default();
        let registry = self
            .inner
            .pack_assets
            .as_ref()
            .map(|a| &a.biome_ids)
            .unwrap_or(&fallback_registry);
        crate::biome::CompiledBiomeSource::build(
            self.inner.settings.dimension.dimension,
            &self.inner.settings.spec,
            &self.inner.plan,
            registry,
            self.inner.settings.overworld_biomes.as_ref(),
            self.inner.settings.nether_biomes.as_ref(),
        )
    }

    pub fn pack_assets(&self) -> Option<&Arc<CompiledPackAssets>> {
        self.inner.pack_assets.as_ref()
    }

    pub fn root(&self) -> &str {
        &self.inner.root
    }

    pub fn prepared(&self) -> &PreparedWorldgen {
        &self.inner.prepared
    }

    pub fn settings(&self) -> &CompiledNoiseSettings {
        &self.inner.settings
    }

    pub fn plan(&self) -> &Arc<DensityPlan> {
        &self.inner.plan
    }

    pub fn descriptor(&self, seed: i64, registry_fingerprint: u64) -> GeneratorDescriptor {
        self.inner.settings.dimension.to_descriptor(
            seed,
            &self.inner.root,
            self.inner.prepared.closure_fingerprint,
            registry_fingerprint,
        )
    }

    /// 按世界种子构筑全部只读噪声采样表（先对齐 `DensityPlan::noise_names` 序号，再补充规则级噪声）。
    pub fn build_noise_bank(&self, seed: i64) -> Result<crate::noise::SeededNoiseBank, WorldgenError> {
        let mut ordered: Vec<(String, NoiseParameters)> =
            Vec::with_capacity(self.inner.settings.noises.len());
        let mut seen = BTreeSet::new();

        for req in &self.inner.plan.noise_names {
            let params = self
                .inner
                .settings
                .noises
                .get(req)
                .ok_or_else(|| WorldgenError::UnboundNoise(req.clone()))?
                .clone();
            ordered.push((req.clone(), params));
            seen.insert(req.clone());
        }
        for (name, params) in &self.inner.settings.noises {
            if !seen.contains(name) {
                ordered.push((name.clone(), params.clone()));
            }
        }

        Ok(crate::noise::SeededNoiseBank::build(
            seed,
            self.inner.settings.dimension.legacy_random_source,
            &ordered,
            &self.inner.plan.blended_specs,
        ))
    }
}

fn extend_noise_refs(node: &DensityNode, out: &mut BTreeSet<String>) {
    let mut buf = Vec::new();
    collect_noise_references(node, &mut buf);
    out.extend(buf);
}

fn find_by_canonical<'a>(
    map: &'a BTreeMap<String, Vec<u8>>,
    canonical: &str,
) -> Option<&'a [u8]> {
    if let Some(v) = map.get(canonical) {
        return Some(v.as_slice());
    }
    let slash_form = canonical.replacen(':', "/", 1);
    if let Some(v) = map.get(&slash_form) {
        return Some(v.as_slice());
    }
    let bare = canonical
        .strip_prefix("minecraft:")
        .or_else(|| slash_form.strip_prefix("minecraft/"));
    if let Some(b) = bare {
        if let Some(v) = map.get(b) {
            return Some(v.as_slice());
        }
    }
    for (k, v) in map {
        if canonical_resource_id(k) == canonical {
            return Some(v.as_slice());
        }
    }
    None
}

fn resolve_surface_rule_tree(
    id: &str,
    pool: &BTreeMap<String, SurfaceRuleNode>,
    visiting: &mut BTreeSet<String>,
) -> Result<SurfaceRuleNode, WorldgenError> {
    if !visiting.insert(id.to_string()) {
        return Err(WorldgenError::CycleDetected(id.to_string()));
    }
    let node = pool
        .get(id)
        .ok_or_else(|| WorldgenError::UnresolvedReference {
            from: "surface_rule".to_string(),
            reference: id.to_string(),
        })?
        .clone();
    let out = expand_surface_rule_node(node, pool, visiting)?;
    visiting.remove(id);
    Ok(out)
}

fn expand_surface_rule_node(
    node: SurfaceRuleNode,
    pool: &BTreeMap<String, SurfaceRuleNode>,
    visiting: &mut BTreeSet<String>,
) -> Result<SurfaceRuleNode, WorldgenError> {
    match node {
        SurfaceRuleNode::Reference(r) => {
            resolve_surface_rule_tree(&canonical_resource_id(&r), pool, visiting)
        }
        SurfaceRuleNode::Sequence { sequence } => {
            let mut resolved = Vec::with_capacity(sequence.len());
            for item in sequence {
                resolved.push(expand_surface_rule_node(item, pool, visiting)?);
            }
            Ok(SurfaceRuleNode::Sequence { sequence: resolved })
        }
        SurfaceRuleNode::Condition { if_true, then_run } => Ok(SurfaceRuleNode::Condition {
            if_true,
            then_run: Box::new(expand_surface_rule_node(*then_run, pool, visiting)?),
        }),
        other => Ok(other),
    }
}

fn collect_surface_rule_refs(
    node: &SurfaceRuleNode,
    noises: &mut BTreeSet<String>,
    density_refs: &mut Vec<String>,
) {
    match node {
        SurfaceRuleNode::Sequence { sequence } => {
            for item in sequence {
                collect_surface_rule_refs(item, noises, density_refs);
            }
        }
        SurfaceRuleNode::Condition { if_true, then_run } => {
            collect_condition_noises(if_true, noises);
            collect_surface_rule_refs(then_run, noises, density_refs);
        }
        SurfaceRuleNode::OreVein {
            density,
            filler_gap,
            richness,
            ..
        } => {
            for d in [density, filler_gap, richness] {
                if !d.is_empty() {
                    density_refs.push(canonical_resource_id(d));
                }
            }
        }
        SurfaceRuleNode::Block { .. }
        | SurfaceRuleNode::Bandlands
        | SurfaceRuleNode::Reference(_) => {}
    }
}

fn collect_condition_noises(cond: &SurfaceConditionSpec, noises: &mut BTreeSet<String>) {
    match cond {
        SurfaceConditionSpec::NoiseThreshold { noise, .. } => {
            noises.insert(canonical_resource_id(noise));
        }
        SurfaceConditionSpec::Not { invert } => collect_condition_noises(invert, noises),
        _ => {}
    }
}

fn parse_biome_params(
    path: &str,
    bytes: &[u8],
) -> Result<MultiNoiseParameterListFile, WorldgenError> {
    serde_json::from_slice(bytes).map_err(|e| WorldgenError::AssetParse {
        path: path.to_string(),
        message: e.to_string(),
    })
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

fn fingerprint_sources(sources: &WorldgenSources) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for map in [
        &sources.density_functions,
        &sources.noises,
        &sources.noise_settings,
        &sources.material_rules,
        &sources.surface_rules,
        &sources.biome_parameters,
    ] {
        for (k, v) in map {
            h = fnv1a_update(h, k.as_bytes());
            h = fnv1a_update(h, &[0xff]);
            h = fnv1a_update(h, v);
        }
    }
    h
}

fn fingerprint_closure(
    root: &str,
    closure: &BTreeMap<String, ClosureNode>,
    edges: &[(String, String)],
    dim: &DimensionConfig,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    h = fnv1a_update(h, root.as_bytes());
    h = fnv1a_update(h, &dim.min_y.to_le_bytes());
    h = fnv1a_update(h, &dim.height.to_le_bytes());
    h = fnv1a_update(h, &(closure.len() as u64).to_le_bytes());
    h = fnv1a_update(h, &(edges.len() as u64).to_le_bytes());
    for k in closure.keys() {
        h = fnv1a_update(h, k.as_bytes());
    }
    h
}
