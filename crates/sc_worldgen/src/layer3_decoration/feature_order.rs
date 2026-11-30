//! 全局特征排序（PumpkinMC `generation/feature_order.rs` 洁净室移植）。
//!
//! Vanilla 用「全局 encounter index」给每个 placed feature 编号，feature 在同 step 内的
//! 先后顺序由一张有向图拓扑排序决定（边来自各 biome 的 feature 列表相邻关系）。
//! 该 index 直接参与 `get_decorator_seed(pop_seed, global_index, step)`，所以必须与
//! PumpkinMC 逐项一致，否则树木等装饰的种子全错。
//!
//! 数据来源：vanilla 26.3 `worldgen/biome/*.json` 的 `features` 数组 + PumpkinMC 官方
//! `feature_order.rs` 中写死的 biome 枚举顺序（下方常量）。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// 维度内 biome 的权威顺序（PumpkinMC `OVERWORLD_BIOMES` 等，顺序即打破平局的依据）。
pub const OVERWORLD_BIOME_ORDER: &[&str] = &[
    "minecraft:mushroom_fields", "minecraft:deep_frozen_ocean", "minecraft:frozen_ocean",
    "minecraft:deep_cold_ocean", "minecraft:cold_ocean", "minecraft:deep_ocean", "minecraft:ocean",
    "minecraft:deep_lukewarm_ocean", "minecraft:lukewarm_ocean", "minecraft:warm_ocean",
    "minecraft:stony_shore", "minecraft:swamp", "minecraft:mangrove_swamp",
    "minecraft:snowy_slopes", "minecraft:snowy_plains", "minecraft:snowy_beach",
    "minecraft:windswept_gravelly_hills", "minecraft:grove", "minecraft:windswept_hills",
    "minecraft:snowy_taiga", "minecraft:windswept_forest", "minecraft:taiga", "minecraft:plains",
    "minecraft:meadow", "minecraft:beach", "minecraft:forest",
    "minecraft:old_growth_spruce_taiga", "minecraft:flower_forest", "minecraft:birch_forest",
    "minecraft:dark_forest", "minecraft:pale_garden", "minecraft:savanna_plateau",
    "minecraft:savanna", "minecraft:jungle", "minecraft:badlands", "minecraft:desert",
    "minecraft:wooded_badlands", "minecraft:jagged_peaks", "minecraft:stony_peaks",
    "minecraft:frozen_river", "minecraft:river", "minecraft:ice_spikes", "minecraft:dappled_forest",
    "minecraft:old_growth_pine_taiga", "minecraft:sunflower_plains",
    "minecraft:old_growth_birch_forest", "minecraft:sparse_jungle", "minecraft:bamboo_jungle",
    "minecraft:eroded_badlands", "minecraft:windswept_savanna", "minecraft:cherry_grove",
    "minecraft:frozen_peaks", "minecraft:dripstone_caves", "minecraft:lush_caves",
    "minecraft:sulfur_caves", "minecraft:deep_dark",
];
pub const NETHER_BIOME_ORDER: &[&str] = &[
    "minecraft:nether_wastes", "minecraft:soul_sand_valley", "minecraft:crimson_forest",
    "minecraft:warped_forest", "minecraft:basalt_deltas",
];
pub const END_BIOME_ORDER: &[&str] = &[
    "minecraft:the_end", "minecraft:end_highlands", "minecraft:end_midlands",
    "minecraft:small_end_islands", "minecraft:end_barrens",
];

/// 一个 biome 的 11 step feature 列表。
pub type BiomeFeatureTable = BTreeMap<String, Vec<Vec<String>>>;

/// 编译后的全局排序结果：每个 step 内按全局 index 排列的 placed feature 名。
#[derive(Clone, Debug, Default)]
pub struct FeatureOrderTable {
    per_step: Vec<Vec<String>>,
}

impl FeatureOrderTable {
    /// 按 PumpkinMC `sort_features_per_step` 拓扑排序构建。
    pub fn build(biome_order: &[&str], table: &BiomeFeatureTable) -> Self {
        let mut encounter: HashMap<String, usize> = HashMap::new();
        let mut edges: BTreeMap<(usize, usize, String), BTreeSet<(usize, usize, String)>> =
            BTreeMap::new();
        let mut max_steps = 0usize;

        for biome in biome_order {
            let Some(features) = table.get(*biome) else { continue };
            max_steps = max_steps.max(features.len());
            let mut biome_features: Vec<(usize, usize, String)> = Vec::new();
            for (step, list) in features.iter().enumerate() {
                for feature in list {
                    let next = encounter.len();
                    let e = *encounter.entry(feature.clone()).or_insert(next);
                    let data = (step, e, feature.clone());
                    edges.entry(data.clone()).or_default();
                    biome_features.push(data);
                }
            }
            for pair in biome_features.windows(2) {
                edges.entry(pair[0].clone()).or_default().insert(pair[1].clone());
            }
        }

        let mut discovered = BTreeSet::new();
        let mut visiting = BTreeSet::new();
        let mut sorted = Vec::new();
        for f in edges.keys() {
            visit(f.clone(), &edges, &mut discovered, &mut visiting, &mut sorted);
        }
        sorted.reverse();

        let mut per_step = vec![Vec::new(); max_steps];
        for (step, _, feature) in sorted {
            if let Some(list) = per_step.get_mut(step) {
                list.push(feature);
            }
        }
        Self { per_step }
    }

    /// 按 vanilla 语义筛选：邻居 3x3 出现的 biome 在该 step 的 feature 并集，
    /// 全局 index 保持不变（这是种子正确性的核心）。
    pub fn select_with_biome_features(
        &self,
        table: &BiomeFeatureTable,
        biome_names: &[&str],
        step: usize,
    ) -> Vec<(usize, String)> {
        let mut selected: HashSet<String> = HashSet::new();
        for name in biome_names {
            if let Some(list) = table.get(*name).and_then(|v| v.get(step)) {
                selected.extend(list.iter().cloned());
            }
        }
        self.per_step
            .get(step)
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, f)| selected.contains(*f))
            .map(|(i, f)| (i, f.clone()))
            .collect()
    }

    /// 全局 index（step 内位置）。
    pub fn global_index(&self, feature: &str, step: usize) -> Option<usize> {
        self.per_step.get(step)?.iter().position(|f| f == feature)
    }

    pub fn step_count(&self) -> usize { self.per_step.len() }

    /// 调试/测试：返回某 step 的 feature 名列表。
    pub fn step_features(&self, step: usize) -> &[String] {
        self.per_step.get(step).map(|v| v.as_slice()).unwrap_or(&[])
    }
}

fn visit(
    feature: (usize, usize, String),
    edges: &BTreeMap<(usize, usize, String), BTreeSet<(usize, usize, String)>>,
    discovered: &mut BTreeSet<(usize, usize, String)>,
    visiting: &mut BTreeSet<(usize, usize, String)>,
    sorted: &mut Vec<(usize, usize, String)>,
) {
    if discovered.contains(&feature) { return; }
    debug_assert!(visiting.insert(feature.clone()), "feature order cycle: {feature:?}");
    if let Some(next) = edges.get(&feature) {
        for n in next {
            visit(n.clone(), edges, discovered, visiting, sorted);
        }
    }
    visiting.remove(&feature);
    discovered.insert(feature.clone());
    sorted.push(feature);
}
