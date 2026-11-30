//! 把版本包 `placed_feature` / `feature` / `biome` JSON 编译为按 step 全局排序的目录。
//!
//! 全局 index 来自 [`crate::layer3_decoration::feature_order::FeatureOrderTable`]，
//! 与原版 `FeatureSorter` 拓扑排序一致；它直接参与 `get_decorator_seed`，是树木等装饰
//! 种子正确性的前提。

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use crate::config::DimensionKind;
use crate::layer3_decoration::feature_order::{
    BiomeFeatureTable, END_BIOME_ORDER, FeatureOrderTable, NETHER_BIOME_ORDER, OVERWORLD_BIOME_ORDER,
};
use crate::layer3_decoration::vanilla::ir::{
    BlockColumnConfig, BlockColumnLayer, BlockPredicate, DiskConfig, EndSpikeSpec,
    FallenTreeConfig, FeatureKind, FeatureSize, FoliagePlacer, FossilConfig, GeodeConfig,
    HugeFungusConfig, IntProvider, LakeConfig, MangroveRootPlacerConfig, Modifier, MultifaceConfig,
    OreConfig, OreTarget, PlacedFeature, ProjectedRandomPatchySquareConfig,
    RandomNeighborSpreadConfig, RootSystemConfig, SingleBlockPillarConfig, SpringConfig,
    StateProvider, SteppedColumnClusterConfig, TreeConfig, TreeDecorator, TrunkPlacer,
    UnderwaterMagmaConfig, VegetationPatchConfig, get_f32, get_i32, get_str,
};
use crate::schema::java_to_bedrock_map::BiomeIdRegistry;

/// 单个 placed feature 的编译结果。
#[derive(Clone, Debug)]
pub struct CompiledFeature {
    pub placed: PlacedFeature,
    /// 该 placed feature 的原始配置是否被完整支持（false 表示内部为 `NoOp`）。
    pub supported: bool,
}

/// 维度内编译完毕的特征目录。
#[derive(Clone, Debug, Default)]
pub struct VanillaCatalog {
    /// 11 个 step，每 step 内按全局 index 排序的 placed feature 名。
    pub steps: Vec<Vec<String>>,
    /// placed feature 名 → 编译结果。
    pub features: HashMap<String, CompiledFeature>,
    /// Java 生物群系名 → 11 step 的 placed feature 名列表。
    pub biome_table: BiomeFeatureTable,
    /// Java 生物群系名 → 所有 step 出现过的 feature 名（`biome` 修饰器用）。
    pub biome_feature_sets: HashMap<String, HashSet<String>>,
    /// 生物群系数字 id → Java 名。
    pub biome_names: HashMap<u32, String>,
    /// 寒冷/有降水的生物群系 id。
    pub cold_biomes: HashSet<u32>,
    /// 编译期诊断：未支持的特征类型计数（类型名 → 次数）。
    pub unsupported: BTreeMap<String, usize>,
}

impl VanillaCatalog {
    /// 从版本包原始 JSON 编译目录；缺少必要数据时返回 `None`（调用方回退旧目录）。
    pub fn compile(
        dimension: DimensionKind,
        biome_ids: &BiomeIdRegistry,
        configured_features: &BTreeMap<String, Vec<u8>>,
        placed_features: &BTreeMap<String, Vec<u8>>,
        worldgen_biomes: &BTreeMap<String, Vec<u8>>,
    ) -> Option<Self> {
        if placed_features.is_empty() || worldgen_biomes.is_empty() {
            return None;
        }
        let configured: HashMap<String, Value> = configured_features
            .iter()
            .filter_map(|(name, bytes)| {
                serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .map(|v| (short(name), v))
            })
            .collect();
        let placed: HashMap<String, Value> = placed_features
            .iter()
            .filter_map(|(name, bytes)| {
                serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .map(|v| (short(name), v))
            })
            .collect();

        let mut biome_table: BiomeFeatureTable = BTreeMap::new();
        let mut biome_feature_sets: HashMap<String, HashSet<String>> = HashMap::new();
        let mut biome_names: HashMap<u32, String> = HashMap::new();
        for (name, bytes) in worldgen_biomes {
            let java_name = canonical_java(name);
            let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
                continue;
            };
            let Some(steps) = v.get("features").and_then(|x| x.as_array()) else {
                continue;
            };
            let mut per_step = Vec::new();
            let mut set = HashSet::new();
            for step in steps {
                let list: Vec<String> = step
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| s.as_str().map(|s| short(s)))
                            .collect()
                    })
                    .unwrap_or_default();
                for f in &list {
                    set.insert(f.clone());
                }
                per_step.push(list);
            }
            biome_table.insert(java_name.clone(), per_step);
            biome_feature_sets.insert(java_name.clone(), set);
            if let Some(id) = biome_ids.try_resolve_id(&java_name) {
                // 多个 Java 群系映射到同一 Bedrock ID 时（如 `dappled_forest`→`forest`=4、
                // `end_highlands/end_barrens`→`the_end`=9），必须由与 Bedrock ID 规范同名的
                // 主群系（`forest`、`the_end`）优先占有，避免按字母序被别名抢占。
                let is_canonical = biome_ids
                    .name_of(id)
                    .map(crate::schema::java_to_bedrock_map::bedrock_biome_to_java)
                    == Some(java_name.as_str());
                if is_canonical {
                    biome_names.insert(id, java_name);
                } else {
                    biome_names.entry(id).or_insert(java_name);
                }
            }
        }

        let order = match dimension {
            DimensionKind::Overworld => FeatureOrderTable::build(OVERWORLD_BIOME_ORDER, &biome_table),
            DimensionKind::Nether => FeatureOrderTable::build(NETHER_BIOME_ORDER, &biome_table),
            DimensionKind::End => FeatureOrderTable::build(END_BIOME_ORDER, &biome_table),
        };
        let mut steps = Vec::with_capacity(order.step_count());
        for i in 0..order.step_count() {
            steps.push(order.step_features(i).to_vec());
        }

        let mut compiler = Compiler {
            configured: &configured,
            placed: &placed,
            unsupported: BTreeMap::new(),
        };
        let mut features = HashMap::new();
        for step in &steps {
            for name in step {
                if features.contains_key(name) {
                    continue;
                }
                let Some(def) = placed.get(name) else {
                    continue;
                };
                let placed_feature = compiler.compile_placed(def);
                let supported = !matches!(placed_feature.feature, FeatureKind::NoOp);
                features.insert(
                    name.clone(),
                    CompiledFeature {
                        placed: placed_feature,
                        supported,
                    },
                );
            }
        }

        let cold_biomes = biome_names
            .iter()
            .filter(|(_, name)| is_cold_biome(name))
            .map(|(id, _)| *id)
            .collect();

        Some(Self {
            steps,
            features,
            biome_table,
            biome_feature_sets,
            biome_names,
            cold_biomes,
            unsupported: compiler.unsupported,
        })
    }

    /// 某 step 内出现在给定群系集合中的 placed feature（保留全局 index）。
    pub fn select(&self, biomes: &HashSet<String>, step: usize) -> Vec<(usize, &str)> {
        let Some(list) = self.steps.get(step) else {
            return Vec::new();
        };
        list.iter()
            .enumerate()
            .filter(|(_, name)| {
                biomes.iter().any(|b| {
                    self.biome_table
                        .get(b)
                        .and_then(|steps| steps.get(step))
                        .is_some_and(|names| names.iter().any(|n| n == *name))
                })
            })
            .map(|(i, name)| (i, name.as_str()))
            .collect()
    }

    pub fn step_count(&self) -> usize {
        self.steps.len()
    }
}

struct Compiler<'a> {
    configured: &'a HashMap<String, Value>,
    placed: &'a HashMap<String, Value>,
    unsupported: BTreeMap<String, usize>,
}

impl Compiler<'_> {
    /// 编译一个 `placed_feature` JSON（含 `feature` + `placement`）。
    fn compile_placed(&mut self, def: &Value) -> PlacedFeature {
        self.compile_placed_at(def, 0)
    }

    fn compile_placed_at(&mut self, def: &Value, depth: usize) -> PlacedFeature {
        let feature =
            self.compile_configured_ref(def.get("feature").unwrap_or(&Value::Null), depth);
        let placement = def
            .get("placement")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().map(Modifier::from_value).collect())
            .unwrap_or_default();
        PlacedFeature {
            feature,
            placement,
            name: None,
        }
    }

    /// 解析 placed feature 的 `feature` 字段：**只指向 configured feature**
    /// （可以是字符串、内联 configured，或内联 placed 包裹）。
    fn compile_configured_ref(&mut self, v: &Value, depth: usize) -> FeatureKind {
        if depth > 16 {
            return FeatureKind::NoOp;
        }
        match v {
            Value::String(name) => {
                let key = short(name);
                let Some(cfg) = self.configured.get(&key).cloned() else {
                    self.note_unsupported("missing_configured_feature");
                    return FeatureKind::NoOp;
                };
                self.compile_configured(&cfg)
            }
            Value::Object(o) if o.contains_key("feature") => {
                self.compile_configured_ref(o.get("feature").unwrap_or(&Value::Null), depth + 1)
            }
            Value::Object(_) => self.compile_configured(v),
            _ => FeatureKind::NoOp,
        }
    }

    /// 解析选择器子项：**先按 placed feature 解析**，再退回 configured feature。
    fn compile_placed_child_at(&mut self, v: &Value, depth: usize) -> PlacedFeature {
        if depth > 16 {
            return PlacedFeature {
                feature: FeatureKind::NoOp,
                placement: Vec::new(),
                name: None,
            };
        }
        match v {
            Value::String(name) => {
                let key = short(name);
                if let Some(def) = self.placed.get(&key).cloned() {
                    let mut pf = self.compile_placed_at(&def, depth + 1);
                    pf.name = Some(key);
                    return pf;
                }
                PlacedFeature {
                    feature: self.compile_configured_ref(v, depth + 1),
                    placement: Vec::new(),
                    name: Some(key),
                }
            }
            Value::Object(o) if o.contains_key("feature") => {
                let feature =
                    self.compile_configured_ref(o.get("feature").unwrap_or(&Value::Null), depth + 1);
                let placement = o
                    .get("placement")
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().map(Modifier::from_value).collect())
                    .unwrap_or_default();
                PlacedFeature {
                    feature,
                    placement,
                    name: None,
                }
            }
            _ => PlacedFeature {
                feature: self.compile_configured_ref(v, depth + 1),
                placement: Vec::new(),
                name: None,
            },
        }
    }

    fn compile_placed_child(&mut self, v: &Value) -> PlacedFeature {
        self.compile_placed_child_at(v, 0)
    }

    fn note_unsupported(&mut self, kind: &str) {
        *self.unsupported.entry(kind.to_string()).or_insert(0) += 1;
    }

    fn compile_configured(&mut self, v: &Value) -> FeatureKind {
        let kind = get_str(v, "type").unwrap_or("");
        match kind {
            "minecraft:tree" => FeatureKind::Tree(Box::new(parse_tree(v))),
            "minecraft:fallen_tree" => FeatureKind::FallenTree(parse_fallen_tree(v)),
            "minecraft:ore" => FeatureKind::Ore(parse_ore(v)),
            "minecraft:scattered_ore" => FeatureKind::ScatteredOre(parse_ore(v)),
            "minecraft:disk" => FeatureKind::Disk(parse_disk(v)),
            "minecraft:lake" => FeatureKind::Lake(parse_lake(v)),
            "minecraft:spring_feature" => FeatureKind::Spring(parse_spring(v)),
            "minecraft:simple_block" => FeatureKind::SimpleBlock {
                to_place: StateProvider::from_value(v.get("to_place").unwrap_or(&Value::Null)),
                schedule_tick: v.get("schedule_tick").and_then(|x| x.as_bool()).unwrap_or(false),
            },
            "minecraft:block_column" => FeatureKind::BlockColumn(parse_block_column(v)),
            "minecraft:multiface_growth" => FeatureKind::MultifaceGrowth(parse_multiface(v)),
            "minecraft:underwater_magma" => {
                FeatureKind::UnderwaterMagma(parse_underwater_magma(v))
            }
            "minecraft:freeze_top_layer" => FeatureKind::FreezeTopLayer,
            "minecraft:geode" => FeatureKind::Geode(Box::new(parse_geode(v))),
            "minecraft:monster_room" => FeatureKind::MonsterRoom,
            "minecraft:random_selector" => {
                let default = self.compile_placed_child(v.get("default").unwrap_or(&Value::Null));
                let mut entries = Vec::new();
                if let Some(list) = v.get("features").and_then(|x| x.as_array()) {
                    for e in list {
                        let chance = get_f32(e, "chance").unwrap_or(0.0);
                        let child = self.compile_placed_child(e.get("feature").unwrap_or(&Value::Null));
                        entries.push((chance, child));
                    }
                }
                FeatureKind::RandomSelector {
                    default: Box::new(default),
                    features: entries,
                }
            }
            "minecraft:weighted_random_selector" => {
                let mut entries = Vec::new();
                if let Some(list) = v.get("features").and_then(|x| x.as_array()) {
                    for e in list {
                        let weight = get_i32(e, "weight").unwrap_or(1).max(0) as u32;
                        let child_val = e
                            .get("data")
                            .or_else(|| e.get("feature"))
                            .unwrap_or(&Value::Null);
                        let child = self.compile_placed_child(child_val);
                        entries.push((weight, child));
                    }
                }
                FeatureKind::WeightedSelector(entries)
            }
            "minecraft:simple_random_selector" => {
                let mut entries = Vec::new();
                if let Some(list) = v.get("features").and_then(|x| x.as_array()) {
                    for e in list {
                        entries.push(self.compile_placed_child(e));
                    }
                }
                FeatureKind::SimpleSelector(entries)
            }
            "minecraft:random_boolean_selector" => FeatureKind::RandomBooleanSelector {
                probability: get_f32(v, "probability").unwrap_or(0.0),
                feature_true: Box::new(self.compile_placed_child(
                    v.get("feature_true").unwrap_or(&Value::Null),
                )),
                feature_false: Box::new(self.compile_placed_child(
                    v.get("feature_false").unwrap_or(&Value::Null),
                )),
            },
            "minecraft:sequence" => {
                let mut entries = Vec::new();
                if let Some(list) = v.get("features").and_then(|x| x.as_array()) {
                    for e in list {
                        entries.push(self.compile_placed_child(e));
                    }
                }
                FeatureKind::Sequence(entries)
            }
            "minecraft:block_pile" => FeatureKind::BlockPile(StateProvider::from_value(
                v.get("state_provider").unwrap_or(&Value::Null),
            )),
            "minecraft:block_blob" => FeatureKind::BlockBlob {
                state: StateProvider::from_value(v.get("state").unwrap_or(&Value::Null)),
                can_place_on: v
                    .get("can_place_on")
                    .map(BlockPredicate::from_value)
                    .unwrap_or(BlockPredicate::AlwaysTrue),
            },
            "minecraft:bamboo" => FeatureKind::Bamboo {
                probability: get_f32(v, "probability").unwrap_or(0.0),
            },
            "minecraft:vines" => FeatureKind::Vines,
            "minecraft:huge_brown_mushroom" | "minecraft:huge_red_mushroom" => {
                FeatureKind::HugeMushroom {
                    is_red: kind == "minecraft:huge_red_mushroom",
                    cap_provider: StateProvider::from_value(
                        v.get("cap_provider").unwrap_or(&Value::Null),
                    ),
                    stem_provider: StateProvider::from_value(
                        v.get("stem_provider").unwrap_or(&Value::Null),
                    ),
                    foliage_radius: get_i32(v, "foliage_radius").unwrap_or(2),
                    can_place_on: v
                        .get("can_place_on")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysTrue),
                }
            }
            "minecraft:vegetation_patch" | "minecraft:waterlogged_vegetation_patch" => {
                let veg = self.compile_placed_child(
                    v.get("vegetation_feature").unwrap_or(&Value::Null),
                );
                FeatureKind::VegetationPatch(Box::new(VegetationPatchConfig {
                    waterlogged: kind == "minecraft:waterlogged_vegetation_patch",
                    replaceable: get_str(v, "replaceable")
                        .unwrap_or("#minecraft:lush_ground_replaceable")
                        .to_string(),
                    ground_state: StateProvider::from_value(
                        v.get("ground_state").unwrap_or(&Value::Null),
                    ),
                    vegetation_feature: veg,
                    ceiling: get_str(v, "surface") == Some("ceiling"),
                    depth: IntProvider::from_value(v.get("depth").unwrap_or(&Value::Null)),
                    extra_bottom_block_chance: get_f32(v, "extra_bottom_block_chance")
                        .unwrap_or(0.0),
                    vertical_range: get_i32(v, "vertical_range").unwrap_or(5),
                    vegetation_chance: get_f32(v, "vegetation_chance").unwrap_or(0.0),
                    xz_radius: IntProvider::from_value(v.get("xz_radius").unwrap_or(&Value::Null)),
                    extra_edge_column_chance: get_f32(v, "extra_edge_column_chance")
                        .unwrap_or(0.0),
                }))
            }
            "minecraft:netherrack_replace_blobs" => FeatureKind::ReplaceBlobs {
                state: StateProvider::from_value(v.get("state").unwrap_or(&Value::Null)),
                target: get_str(v, "target")
                    .or_else(|| v.get("target").and_then(|t| get_str(t, "id").or_else(|| get_str(t, "Name"))))
                    .unwrap_or("minecraft:netherrack")
                    .to_string(),
                radius: IntProvider::from_value(v.get("radius").unwrap_or(&Value::Null)),
            },
            "minecraft:delta_feature" => FeatureKind::DeltaFeature {
                contents: StateProvider::from_value(v.get("contents").unwrap_or(&Value::Null)),
                rim: StateProvider::from_value(v.get("rim").unwrap_or(&Value::Null)),
                size: IntProvider::from_value(v.get("size").unwrap_or(&Value::Null)),
                rim_size: IntProvider::from_value(v.get("rim_size").unwrap_or(&Value::Null)),
            },
            "minecraft:random_neighbor_spread" => {
                let accepted = match v.get("accepted_neighbors") {
                    Some(Value::String(s)) => vec![s.clone()],
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect(),
                    _ => Vec::new(),
                };
                FeatureKind::RandomNeighborSpread(Box::new(RandomNeighborSpreadConfig {
                    block: StateProvider::from_value(v.get("block").unwrap_or(&Value::Null)),
                    accepted_neighbors: accepted,
                    can_replace: v
                        .get("can_replace")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysTrue),
                    attempts: get_i32(v, "attempts").unwrap_or(0),
                    xz_offset: IntProvider::from_value(v.get("xz_offset").unwrap_or(&Value::Null)),
                    y_offset: IntProvider::from_value(v.get("y_offset").unwrap_or(&Value::Null)),
                }))
            }
            "minecraft:end_island" => FeatureKind::EndIsland,
            "minecraft:chorus_plant" => FeatureKind::ChorusPlant,
            "minecraft:overlay" => {
                let mut entries = Vec::new();
                if let Some(list) = v.get("features").and_then(|x| x.as_array()) {
                    for e in list {
                        entries.push(self.compile_placed_child(e));
                    }
                }
                FeatureKind::Overlay(entries)
            }
            "minecraft:single_block_pillar" => {
                let direction = match get_str(v, "direction").unwrap_or("down") {
                    "up" => [0, 1, 0],
                    "north" => [0, 0, -1],
                    "south" => [0, 0, 1],
                    "west" => [-1, 0, 0],
                    "east" => [1, 0, 0],
                    _ => [0, -1, 0],
                };
                let cap_feature = v
                    .get("cap_feature")
                    .map(|c| self.compile_placed_child(c));
                FeatureKind::SingleBlockPillar(Box::new(SingleBlockPillarConfig {
                    block: StateProvider::from_value(v.get("block").unwrap_or(&Value::Null)),
                    can_replace: v
                        .get("can_replace")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysTrue),
                    direction,
                    chance_to_continue: get_f32(v, "chance_to_continue").unwrap_or(0.9),
                    cap_feature,
                }))
            }
            "minecraft:projected_random_patchy_square" => {
                FeatureKind::ProjectedRandomPatchySquare(Box::new(
                    ProjectedRandomPatchySquareConfig {
                        block: StateProvider::from_value(v.get("block").unwrap_or(&Value::Null)),
                        project_through: v
                            .get("project_through")
                            .map(BlockPredicate::from_value)
                            .unwrap_or(BlockPredicate::AlwaysTrue),
                        size: IntProvider::from_value(v.get("size").unwrap_or(&Value::Null)),
                        max_projection_height: get_i32(v, "max_projection_height").unwrap_or(8),
                    },
                ))
            }
            "minecraft:stepped_column_cluster" => {
                FeatureKind::SteppedColumnCluster(Box::new(SteppedColumnClusterConfig {
                    block: StateProvider::from_value(v.get("block").unwrap_or(&Value::Null)),
                    continue_through: v
                        .get("continue_through")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysFalse),
                    can_replace: v
                        .get("can_replace")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysTrue),
                    cannot_place_on: get_str(v, "cannot_place_on")
                        .unwrap_or("#minecraft:cannot_replace_below_tree_trunk")
                        .to_string(),
                    cluster_reach: IntProvider::from_value(
                        v.get("cluster_reach").unwrap_or(&Value::Null),
                    ),
                    column_count: IntProvider::from_value(
                        v.get("column_count").unwrap_or(&Value::Null),
                    ),
                    column_reach: IntProvider::from_value(
                        v.get("column_reach").unwrap_or(&Value::Null),
                    ),
                    height: IntProvider::from_value(v.get("height").unwrap_or(&Value::Null)),
                }))
            }
            "minecraft:huge_fungus" => {
                let valid_base_block = get_str(v, "valid_base_block")
                    .or_else(|| {
                        v.get("valid_base_block")
                            .and_then(|o| get_str(o, "id").or_else(|| get_str(o, "Name")))
                    })
                    .unwrap_or("minecraft:crimson_nylium")
                    .to_string();
                FeatureKind::HugeFungus(Box::new(HugeFungusConfig {
                    valid_base_block,
                    stem_state: StateProvider::from_value(
                        v.get("stem_state").unwrap_or(&Value::Null),
                    ),
                    hat_state: StateProvider::from_value(
                        v.get("hat_state").unwrap_or(&Value::Null),
                    ),
                    decor_state: StateProvider::from_value(
                        v.get("decor_state").unwrap_or(&Value::Null),
                    ),
                    replaceable_blocks: v
                        .get("replaceable_blocks")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysFalse),
                    planted: v.get("planted").and_then(|x| x.as_bool()).unwrap_or(false),
                }))
            }
            "minecraft:blue_ice" => FeatureKind::BlueIce,
            "minecraft:spike" => FeatureKind::Spike {
                state: StateProvider::from_value(
                    v.get("state")
                        .unwrap_or(&Value::String("minecraft:packed_ice".to_string())),
                ),
                can_place_on: v
                    .get("can_place_on")
                    .map(BlockPredicate::from_value)
                    .unwrap_or(BlockPredicate::MatchingBlocks {
                        blocks: vec!["minecraft:snow_block".to_string()],
                        offset: None,
                    }),
                can_replace: v
                    .get("can_replace")
                    .map(BlockPredicate::from_value)
                    .unwrap_or(BlockPredicate::AlwaysTrue),
            },
            "minecraft:iceberg" => FeatureKind::Iceberg {
                state: StateProvider::from_value(
                    v.get("state")
                        .unwrap_or(&Value::String("minecraft:packed_ice".to_string())),
                ),
            },
            "minecraft:fossil" => {
                let is_diamond = get_str(v, "overlay_processors")
                    .is_some_and(|s| s.contains("diamond"));
                FeatureKind::Fossil(Box::new(FossilConfig {
                    is_diamond,
                    max_empty_corners_allowed: get_i32(v, "max_empty_corners_allowed")
                        .unwrap_or(4),
                }))
            }
            "minecraft:root_system" => {
                let child = self.compile_placed_child(v.get("feature").unwrap_or(&Value::Null));
                let root_replaceable = match v.get("root_replaceable") {
                    Some(Value::String(tag)) => BlockPredicate::MatchingBlockTag {
                        tag: tag.trim_start_matches('#').to_string(),
                        offset: None,
                    },
                    Some(other) => BlockPredicate::from_value(other),
                    None => BlockPredicate::AlwaysFalse,
                };
                FeatureKind::RootSystem(Box::new(RootSystemConfig {
                    feature: child,
                    required_vertical_space_for_tree: get_i32(
                        v,
                        "required_vertical_space_for_tree",
                    )
                    .unwrap_or(3),
                    root_radius: get_i32(v, "root_radius").unwrap_or(3),
                    root_replaceable,
                    root_state_provider: StateProvider::from_value(
                        v.get("root_state_provider").unwrap_or(&Value::Null),
                    ),
                    root_placement_attempts: get_i32(v, "root_placement_attempts").unwrap_or(20),
                    root_column_max_height: get_i32(v, "root_column_max_height").unwrap_or(100),
                    hanging_root_radius: get_i32(v, "hanging_root_radius").unwrap_or(3),
                    hanging_roots_vertical_span: get_i32(v, "hanging_roots_vertical_span")
                        .unwrap_or(2),
                    hanging_root_state_provider: StateProvider::from_value(
                        v.get("hanging_root_state_provider").unwrap_or(&Value::Null),
                    ),
                    hanging_root_placement_attempts: get_i32(
                        v,
                        "hanging_root_placement_attempts",
                    )
                    .unwrap_or(20),
                    allowed_vertical_water_for_tree: get_i32(
                        v,
                        "allowed_vertical_water_for_tree",
                    )
                    .unwrap_or(2),
                    allowed_tree_position: v
                        .get("allowed_tree_position")
                        .map(BlockPredicate::from_value)
                        .unwrap_or(BlockPredicate::AlwaysTrue),
                }))
            }
            "minecraft:end_spike" => {
                let mut spikes = Vec::new();
                if let Some(arr) = v.get("spikes").and_then(|x| x.as_array()) {
                    for s in arr {
                        spikes.push(EndSpikeSpec {
                            center_x: get_i32(s, "centerX").unwrap_or(0),
                            center_z: get_i32(s, "centerZ").unwrap_or(0),
                            radius: get_i32(s, "radius").unwrap_or(3),
                            height: get_i32(s, "height").unwrap_or(80),
                            guarded: s.get("guarded").and_then(|x| x.as_bool()).unwrap_or(false),
                        });
                    }
                }
                FeatureKind::EndSpike {
                    crystal_invulnerable: v
                        .get("crystal_invulnerable")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false),
                    spikes,
                }
            }
            "minecraft:end_gateway" => {
                let exit = v.get("exit").and_then(|x| x.as_array()).and_then(|a| {
                    if a.len() == 3 {
                        Some((
                            a[0].as_i64()? as i32,
                            a[1].as_i64()? as i32,
                            a[2].as_i64()? as i32,
                        ))
                    } else {
                        None
                    }
                });
                FeatureKind::EndGateway {
                    exit,
                    exact: v.get("exact").and_then(|x| x.as_bool()).unwrap_or(false),
                }
            }
            "minecraft:end_platform" => FeatureKind::EndPlatform,
            "minecraft:end_podium" => FeatureKind::EndPodium {
                active: v.get("active").and_then(|x| x.as_bool()).unwrap_or(false),
            },
            "minecraft:bonus_chest" => FeatureKind::BonusChest,
            "minecraft:void_start_platform" => FeatureKind::VoidStartPlatform,
            "minecraft:sculk_patch" => FeatureKind::SculkPatch {
                charge_count: get_i32(v, "charge_count").unwrap_or(10),
                amount_per_charge: get_i32(v, "amount_per_charge").unwrap_or(32),
                spread_attempts: get_i32(v, "spread_attempts").unwrap_or(64),
            },
            "minecraft:speleothem_cluster" => FeatureKind::SpeleothemCluster {
                radius: IntProvider::from_value(
                    v.get("radius")
                        .unwrap_or(&serde_json::json!({"type":"minecraft:uniform","min_inclusive":2,"max_inclusive":6})),
                ),
                height: IntProvider::from_value(
                    v.get("height")
                        .unwrap_or(&serde_json::json!({"type":"minecraft:uniform","min_inclusive":3,"max_inclusive":7})),
                ),
            },
            "minecraft:large_dripstone" => FeatureKind::LargeDripstone {
                floor_to_ceiling_search_range: get_i32(v, "floor_to_ceiling_search_range")
                    .unwrap_or(30),
                column_radius: IntProvider::from_value(
                    v.get("column_radius")
                        .unwrap_or(&serde_json::json!({"type":"minecraft:uniform","min_inclusive":3,"max_inclusive":19})),
                ),
            },
            "minecraft:no_op" => FeatureKind::NoOp,
            other => {
                self.note_unsupported(other);
                FeatureKind::NoOp
            }
        }
    }

}

// ---------------------------------------------------------------------------
// 各 feature 配置解析
// ---------------------------------------------------------------------------

fn parse_tree(v: &Value) -> TreeConfig {
    TreeConfig {
        trunk_provider: v.get("trunk_provider").map(StateProvider::from_value),
        foliage_provider: v.get("foliage_provider").map(StateProvider::from_value),
        below_trunk_provider: v.get("below_trunk_provider").map(StateProvider::from_value),
        trunk_placer: parse_trunk_placer(v.get("trunk_placer").unwrap_or(&Value::Null)),
        foliage_placer: parse_foliage_placer(v.get("foliage_placer").unwrap_or(&Value::Null)),
        minimum_size: parse_feature_size(v.get("minimum_size").unwrap_or(&Value::Null)),
        ignore_vines: v.get("ignore_vines").and_then(|x| x.as_bool()).unwrap_or(false),
        decorators: v
            .get("decorators")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(parse_decorator).collect())
            .unwrap_or_default(),
        root_placer: v.get("root_placer").and_then(parse_root_placer),
    }
}

fn parse_root_placer(v: &Value) -> Option<MangroveRootPlacerConfig> {
    if get_str(v, "type") != Some("minecraft:mangrove_root_placer") {
        return None;
    }
    let mrp = v.get("mangrove_root_placement").unwrap_or(&Value::Null);
    let str_or_arr = |obj: &Value, key: &str| -> Vec<String> {
        match obj.get(key) {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    };
    let above = v.get("above_root_placement");
    Some(MangroveRootPlacerConfig {
        trunk_offset_y: IntProvider::from_value(v.get("trunk_offset_y").unwrap_or(&Value::Null)),
        root_provider: StateProvider::from_value(v.get("root_provider").unwrap_or(&Value::Null)),
        muddy_roots_provider: StateProvider::from_value(
            mrp.get("muddy_roots_provider").unwrap_or(&Value::Null),
        ),
        muddy_roots_in: str_or_arr(mrp, "muddy_roots_in"),
        can_grow_through: str_or_arr(mrp, "can_grow_through"),
        max_root_width: get_i32(mrp, "max_root_width").unwrap_or(8),
        max_root_length: get_i32(mrp, "max_root_length").unwrap_or(15),
        random_skew_chance: get_f32(mrp, "random_skew_chance").unwrap_or(0.2),
        above_root_provider: above
            .and_then(|a| a.get("above_root_provider"))
            .map(StateProvider::from_value),
        above_root_placement_chance: above
            .and_then(|a| get_f32(a, "above_root_placement_chance"))
            .unwrap_or(0.0),
    })
}

fn parse_trunk_placer(v: &Value) -> TrunkPlacer {
    TrunkPlacer {
        kind: get_str(v, "type").unwrap_or("").to_string(),
        base_height: get_i32(v, "base_height").unwrap_or(4),
        height_rand_a: get_i32(v, "height_rand_a").unwrap_or(0),
        height_rand_b: get_i32(v, "height_rand_b").unwrap_or(0),
        can_grow_through: match v.get("can_grow_through") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|s| s.as_str().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        },
        extra: v.clone(),
    }
}

fn parse_foliage_placer(v: &Value) -> FoliagePlacer {
    FoliagePlacer {
        kind: get_str(v, "type").unwrap_or("").to_string(),
        radius: v.get("radius").map(IntProvider::from_value),
        offset: v.get("offset").map(IntProvider::from_value),
        extra: v.clone(),
    }
}

fn parse_feature_size(v: &Value) -> FeatureSize {
    let kind = get_str(v, "type")
        .unwrap_or("minecraft:two_layers_feature_size")
        .to_string();
    let default_upper_limit = if kind == "minecraft:three_layers_feature_size" {
        1
    } else {
        0
    };
    FeatureSize {
        kind,
        limit: get_i32(v, "limit").unwrap_or(1),
        upper_limit: get_i32(v, "upper_limit").unwrap_or(default_upper_limit),
        lower_size: get_i32(v, "lower_size").unwrap_or(0),
        middle_size: get_i32(v, "middle_size").unwrap_or(1),
        upper_size: get_i32(v, "upper_size").unwrap_or(1),
        min_clipped_height: get_i32(v, "min_clipped_height"),
    }
}

fn parse_decorator(v: &Value) -> Option<TreeDecorator> {
    let kind = get_str(v, "type")?;
    Some(match kind {
        "minecraft:place_on_ground" => TreeDecorator::PlaceOnGround {
            tries: get_i32(v, "tries").unwrap_or(128),
            radius: get_i32(v, "radius").unwrap_or(2),
            height: get_i32(v, "height").unwrap_or(1),
            provider: StateProvider::from_value(
                v.get("block_state_provider").unwrap_or(&Value::Null),
            ),
        },
        "minecraft:alter_ground" => TreeDecorator::AlterGround {
            provider: StateProvider::from_value(v.get("provider").unwrap_or(&Value::Null)),
        },
        "minecraft:beehive" => TreeDecorator::Beehive {
            probability: get_f32(v, "probability").unwrap_or(0.0),
        },
        "minecraft:leave_vine" => TreeDecorator::LeaveVine {
            probability: get_f32(v, "probability").unwrap_or(0.25),
        },
        "minecraft:trunk_vine" => TreeDecorator::TrunkVine,
        "minecraft:cocoa" => TreeDecorator::Cocoa {
            probability: get_f32(v, "probability").unwrap_or(0.0),
        },
        "minecraft:attached_to_leaves" => TreeDecorator::AttachedToLeaves {
            provider: StateProvider::from_value(v.get("block_provider").unwrap_or(&Value::Null)),
            probability: get_f32(v, "probability").unwrap_or(0.0),
            directions: parse_directions(v.get("directions")),
        },
        "minecraft:attached_to_logs" => TreeDecorator::AttachedToLogs {
            provider: StateProvider::from_value(v.get("block_provider").unwrap_or(&Value::Null)),
            probability: get_f32(v, "probability").unwrap_or(0.0),
            directions: parse_directions(v.get("directions")),
        },
        _ => return None,
    })
}

fn parse_directions(v: Option<&Value>) -> Vec<[i32; 3]> {
    let Some(list) = v.and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|d| match d.as_str()? {
            "up" => Some([0, 1, 0]),
            "down" => Some([0, -1, 0]),
            "north" => Some([0, 0, -1]),
            "south" => Some([0, 0, 1]),
            "west" => Some([-1, 0, 0]),
            "east" => Some([1, 0, 0]),
            _ => None,
        })
        .collect()
}

fn parse_fallen_tree(v: &Value) -> FallenTreeConfig {
    FallenTreeConfig {
        trunk_provider: v.get("trunk_provider").map(StateProvider::from_value),
        log_length: v.get("log_length").map(IntProvider::from_value),
        log_decorators: v
            .get("log_decorators")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(parse_decorator).collect())
            .unwrap_or_default(),
        stump_decorators: v
            .get("stump_decorators")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(parse_decorator).collect())
            .unwrap_or_default(),
    }
}

fn parse_ore(v: &Value) -> OreConfig {
    let targets = v
        .get("targets")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .map(|t| OreTarget {
                    state: get_str(t, "state").unwrap_or("minecraft:air").to_string(),
                    target: crate::layer3_decoration::vanilla::ir::RuleTest::from_value(
                        t.get("target").unwrap_or(&Value::Null),
                    ),
                })
                .collect()
        })
        .unwrap_or_default();
    OreConfig {
        size: get_i32(v, "size").unwrap_or(0),
        discard_chance_on_air_exposure: get_f32(v, "discard_chance_on_air_exposure").unwrap_or(0.0),
        targets,
    }
}

fn parse_disk(v: &Value) -> DiskConfig {
    DiskConfig {
        half_height: get_i32(v, "half_height").unwrap_or(0),
        radius: IntProvider::from_value(v.get("radius").unwrap_or(&Value::Null)),
        state_provider: StateProvider::from_value(
            v.get("state_provider").unwrap_or(&Value::Null),
        ),
        target: BlockPredicate::from_value(v.get("target").unwrap_or(&Value::Null)),
    }
}

fn parse_lake(v: &Value) -> LakeConfig {
    LakeConfig {
        fluid: StateProvider::from_value(v.get("fluid").unwrap_or(&Value::Null)),
        barrier: StateProvider::from_value(v.get("barrier").unwrap_or(&Value::Null)),
        can_place: v
            .get("can_place_feature")
            .map(BlockPredicate::from_value)
            .unwrap_or(BlockPredicate::AlwaysTrue),
        can_replace_with_air_or_fluid: v
            .get("can_replace_with_air_or_fluid")
            .map(BlockPredicate::from_value)
            .unwrap_or(BlockPredicate::AlwaysTrue),
        can_replace_with_barrier: v
            .get("can_replace_with_barrier")
            .map(BlockPredicate::from_value)
            .unwrap_or(BlockPredicate::AlwaysTrue),
    }
}

fn parse_spring(v: &Value) -> SpringConfig {
    SpringConfig {
        state: StateProvider::from_value(v.get("state").unwrap_or(&Value::Null)),
        valid_blocks: match v.get("valid_blocks") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|s| s.as_str().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        },
        requires_block_below: v
            .get("requires_block_below")
            .and_then(|x| x.as_bool())
            .unwrap_or(true),
        rock_count: get_i32(v, "rock_count").unwrap_or(4),
        hole_count: get_i32(v, "hole_count").unwrap_or(1),
    }
}

fn parse_block_column(v: &Value) -> BlockColumnConfig {
    BlockColumnConfig {
        direction: match get_str(v, "direction").unwrap_or("up") {
            "down" => [0, -1, 0],
            "north" => [0, 0, -1],
            "south" => [0, 0, 1],
            "west" => [-1, 0, 0],
            "east" => [1, 0, 0],
            _ => [0, 1, 0],
        },
        allowed_placement: BlockPredicate::from_value(
            v.get("allowed_placement").unwrap_or(&Value::Null),
        ),
        layers: v
            .get("layers")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .map(|l| BlockColumnLayer {
                        height: IntProvider::from_value(l.get("height").unwrap_or(&Value::Null)),
                        provider: StateProvider::from_value(
                            l.get("provider").unwrap_or(&Value::Null),
                        ),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        prioritize_tip: v
            .get("prioritize_tip")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
    }
}

fn parse_multiface(v: &Value) -> MultifaceConfig {
    MultifaceConfig {
        block: get_str(v, "block").unwrap_or("minecraft:air").to_string(),
        can_be_placed_on: v
            .get("can_be_placed_on")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        search_range: get_i32(v, "search_range").unwrap_or(10),
        can_place_on_floor: v
            .get("can_place_on_floor")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        can_place_on_ceiling: v
            .get("can_place_on_ceiling")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        can_place_on_wall: v
            .get("can_place_on_wall")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        chance_of_spreading: get_f32(v, "chance_of_spreading").unwrap_or(0.5),
    }
}

fn parse_underwater_magma(v: &Value) -> UnderwaterMagmaConfig {
    UnderwaterMagmaConfig {
        floor_search_range: get_i32(v, "floor_search_range").unwrap_or(5),
        placement_radius_around_floor: get_i32(v, "placement_radius_around_floor").unwrap_or(1),
        placement_probability_per_valid_position: get_f32(
            v,
            "placement_probability_per_valid_position",
        )
        .unwrap_or(0.5),
    }
}

fn parse_geode(v: &Value) -> GeodeConfig {
    let blocks = v.get("blocks").unwrap_or(&Value::Null);
    let strings = |key: &str| -> Vec<String> {
        blocks
            .get(key)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let layers = v.get("layers").unwrap_or(&Value::Null);
    let crack = v.get("crack").unwrap_or(&Value::Null);
    GeodeConfig {
        outer_wall_distance: Some(
            v.get("outer_wall_distance")
                .map(IntProvider::from_value)
                .unwrap_or(IntProvider::Uniform { min: 4, max: 5 }),
        ),
        distribution_points: Some(
            v.get("distribution_points")
                .map(IntProvider::from_value)
                .unwrap_or(IntProvider::Uniform { min: 3, max: 4 }),
        ),
        point_offset: Some(
            v.get("point_offset")
                .map(IntProvider::from_value)
                .unwrap_or(IntProvider::Uniform { min: 1, max: 2 }),
        ),
        min_gen_offset: get_i32(v, "min_gen_offset").unwrap_or(-16),
        max_gen_offset: get_i32(v, "max_gen_offset").unwrap_or(16),
        invalid_blocks_threshold: get_i32(v, "invalid_blocks_threshold").unwrap_or(1),
        use_alternate_layer0_chance: get_f32(v, "use_alternate_layer0_chance").unwrap_or(0.0),
        use_potential_placements_chance: v
            .get("use_potential_placements_chance")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.35),
        placements_require_layer0_alternate: v
            .get("placements_require_layer0_alternate")
            .and_then(|x| x.as_bool())
            .unwrap_or(true),
        generate_crack_chance: get_f32(crack, "generate_crack_chance").unwrap_or(1.0),
        base_crack_size: get_f32(crack, "base_crack_size").unwrap_or(2.0),
        crack_point_offset: get_i32(crack, "crack_point_offset").unwrap_or(2),
        noise_multiplier: v
            .get("noise_multiplier")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.05),
        filling_layer: layers.get("filling").and_then(|x| x.as_f64()).unwrap_or(1.7),
        inner_layer_r: layers.get("inner_layer").and_then(|x| x.as_f64()).unwrap_or(2.2),
        middle_layer_r: layers.get("middle_layer").and_then(|x| x.as_f64()).unwrap_or(3.2),
        outer_layer_r: layers.get("outer_layer").and_then(|x| x.as_f64()).unwrap_or(4.2),
        filling: blocks.get("filling_provider").map(StateProvider::from_value),
        inner_layer: blocks.get("inner_layer_provider").map(StateProvider::from_value),
        alternate_inner_layer: blocks
            .get("alternate_inner_layer_provider")
            .map(StateProvider::from_value),
        middle_layer: blocks.get("middle_layer_provider").map(StateProvider::from_value),
        outer_layer: blocks.get("outer_layer_provider").map(StateProvider::from_value),
        inner_placements: strings("inner_placements"),
        cannot_replace: blocks
            .get("cannot_replace")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        invalid_blocks: blocks
            .get("invalid_blocks")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    }
}

fn short(name: &str) -> String {
    name.split(':').next_back().unwrap_or(name).to_string()
}

/// 补全 `minecraft:` 命名空间，作为 Java 生物群系名。
fn canonical_java(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

fn is_cold_biome(name: &str) -> bool {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    n.contains("snowy")
        || n.contains("frozen")
        || n == "ice_spikes"
        || n == "grove"
        || n == "jagged_peaks"
        || n == "frozen_peaks"
        || n == "snowy_slopes"
        || n == "deep_frozen_ocean"
        || n == "frozen_ocean"
        || n == "frozen_river"
}

/// 供测试/工具：直接解析一个 `minecraft:tree` 配置 JSON。
pub fn parse_tree_config(bytes: &[u8]) -> Option<TreeConfig> {
    let v = serde_json::from_slice::<Value>(bytes).ok()?;
    if get_str(&v, "type") != Some("minecraft:tree") {
        return None;
    }
    Some(parse_tree(&v))
}
