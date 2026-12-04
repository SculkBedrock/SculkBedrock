//! PumpkinMC / 原版对齐的 Layer 2a 结构布局规划（`RandomSpread` / `ConcentricRings`），纯种子确定性且带显式有界缓存。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use sc_world::chunk::ChunkPosition;
use serde_json::Value;

use crate::config::DimensionKind;
use crate::random::ChunkRandom;
use crate::schema::legacy_pack_adapter::canonical_resource_id;

/// 最大缓存的结构起始判定区块数，防止内存无界增长。
const MAX_CACHED_START_CHUNKS: usize = 4096;

/// 全量原版结构族标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StructureKind {
    Village,
    DesertWell,
    DesertPyramid,
    JungleTemple,
    SwampHut,
    Igloo,
    PillagerOutpost,
    RuinedPortal,
    OceanMonument,
    WoodlandMansion,
    Mineshaft,
    Stronghold,
    Shipwreck,
    OceanRuin,
    BuriedTreasure,
    TrailRuins,
    AncientCity,
    TrialChambers,
    NetherFortress,
    BastionRemnant,
    NetherFossil,
    EndCity,
}

impl StructureKind {
    pub fn from_id(id: &str) -> Option<Self> {
        let lower = id.to_ascii_lowercase();
        if lower.contains("village") {
            Some(Self::Village)
        } else if lower.contains("desert_well") {
            Some(Self::DesertWell)
        } else if lower.contains("desert_pyramid") {
            Some(Self::DesertPyramid)
        } else if lower.contains("jungle_pyramid") || lower.contains("jungle_temple") {
            Some(Self::JungleTemple)
        } else if lower.contains("swamp_hut") {
            Some(Self::SwampHut)
        } else if lower.contains("igloo") {
            Some(Self::Igloo)
        } else if lower.contains("pillager_outpost") {
            Some(Self::PillagerOutpost)
        } else if lower.contains("ruined_portal") {
            Some(Self::RuinedPortal)
        } else if lower.contains("monument") {
            Some(Self::OceanMonument)
        } else if lower.contains("mansion") {
            Some(Self::WoodlandMansion)
        } else if lower.contains("mineshaft") {
            Some(Self::Mineshaft)
        } else if lower.contains("stronghold") {
            Some(Self::Stronghold)
        } else if lower.contains("shipwreck") {
            Some(Self::Shipwreck)
        } else if lower.contains("ocean_ruin") {
            Some(Self::OceanRuin)
        } else if lower.contains("buried_treasure") {
            Some(Self::BuriedTreasure)
        } else if lower.contains("trail_ruins") {
            Some(Self::TrailRuins)
        } else if lower.contains("ancient_city") {
            Some(Self::AncientCity)
        } else if lower.contains("trial_chambers") {
            Some(Self::TrialChambers)
        } else if lower.contains("fortress") {
            Some(Self::NetherFortress)
        } else if lower.contains("bastion") {
            Some(Self::BastionRemnant)
        } else if lower.contains("nether_fossil") {
            Some(Self::NetherFossil)
        } else if lower.contains("end_city") {
            Some(Self::EndCity)
        } else {
            None
        }
    }

    pub const fn dimension(self) -> DimensionKind {
        match self {
            Self::NetherFortress | Self::BastionRemnant | Self::NetherFossil => {
                DimensionKind::Nether
            }
            Self::EndCity => DimensionKind::End,
            _ => DimensionKind::Overworld,
        }
    }

    /// 跨区块脚印半径（以区块为单位，用于 Layer 2b `GenerationView` 邻域就绪检验与 `ExtentRegistry`）。
    pub const fn footprint_radius_chunks(self) -> i32 {
        match self {
            Self::DesertWell | Self::SwampHut | Self::BuriedTreasure | Self::NetherFossil => 0,
            Self::Igloo | Self::DesertPyramid | Self::JungleTemple | Self::RuinedPortal
            | Self::Shipwreck | Self::OceanRuin | Self::PillagerOutpost => 1,
            Self::Village | Self::OceanMonument | Self::WoodlandMansion | Self::Mineshaft
            | Self::Stronghold | Self::TrailRuins | Self::AncientCity | Self::TrialChambers
            | Self::NetherFortress | Self::BastionRemnant | Self::EndCity => 2,
        }
    }

    /// 是否需要参与 Layer 1 `Beardifier` 地形适配（以及默认适应方式，严格对齐 PumpkinMC）。
    pub const fn default_adaptation(self) -> crate::layer2_structure::beardifier::TerrainAdaptation {
        use crate::layer2_structure::beardifier::TerrainAdaptation;
        match self {
            Self::Village | Self::PillagerOutpost | Self::NetherFossil => TerrainAdaptation::BeardThin,
            Self::AncientCity => TerrainAdaptation::BeardBox,
            Self::Stronghold | Self::TrailRuins => TerrainAdaptation::Bury,
            Self::TrialChambers => TerrainAdaptation::Encapsulate,
            _ => TerrainAdaptation::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpreadType {
    Linear,
    Triangular,
}

#[derive(Clone, Debug)]
pub enum PlacementRule {
    RandomSpread {
        spacing: i32,
        separation: i32,
        salt: i32,
        spread_type: SpreadType,
        frequency: f32,
        avoid_set_salt: Option<(i32, i32, i32, i32)>, // (spacing, separation, salt, chunk_radius)
    },
    ConcentricRings {
        distance: i32,
        spread: i32,
        count: usize,
        salt: i32,
    },
    ChunkProbability {
        salt: i32,
        probability: f32,
    },
}

#[derive(Clone, Debug)]
pub struct StructureSetEntry {
    pub id: String,
    pub dimension: DimensionKind,
    pub placement: PlacementRule,
    pub candidates: Vec<(StructureKind, String, u32)>,
}

/// 纯种子确定性规划出的结构起点记录（Layer 2a 输出，不含世界方块数据）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedStructureStart {
    pub set_id: String,
    pub structure_id: String,
    pub kind: StructureKind,
    pub anchor_chunk: ChunkPosition,
    pub start_seed: i64,
    pub nominal_y_hint: i32,
}

/// 分片有界 LRU 规划缓存 + ConcentricRings 一次性 Ring 表。
#[derive(Debug)]
pub struct StructurePlanner {
    seed: i64,
    dimension: DimensionKind,
    sets: Vec<StructureSetEntry>,
    stronghold_rings: Vec<ChunkPosition>,
    chunk_cache: Mutex<BoundedChunkStartCache>,
    /// 规划配置指纹：线程本地前置缓存用它隔离不同种子/维度/结构集的规划器实例。
    cache_nonce: u64,
}

#[derive(Debug)]
struct BoundedChunkStartCache {
    map: HashMap<(i32, i32), Arc<Vec<PlannedStructureStart>>>,
    fifo: VecDeque<(i32, i32)>,
}

impl BoundedChunkStartCache {
    fn new() -> Self {
        Self {
            map: HashMap::with_capacity(512),
            fifo: VecDeque::with_capacity(MAX_CACHED_START_CHUNKS),
        }
    }

    fn get(&self, key: (i32, i32)) -> Option<Arc<Vec<PlannedStructureStart>>> {
        self.map.get(&key).cloned()
    }

    fn insert(&mut self, key: (i32, i32), val: Arc<Vec<PlannedStructureStart>>) {
        if self.map.contains_key(&key) {
            return;
        }
        if self.fifo.len() >= MAX_CACHED_START_CHUNKS {
            if let Some(old) = self.fifo.pop_front() {
                self.map.remove(&old);
            }
        }
        self.fifo.push_back(key);
        self.map.insert(key, val);
    }
}

const TL_START_CACHE_LIMIT: usize = 4096;

thread_local! {
    /// 线程本地结构起点前置缓存（键含规划器指纹，容量有界）。
    static TL_START_CACHE: std::cell::RefCell<
        ahash::AHashMap<(u64, i32, i32), Arc<Vec<PlannedStructureStart>>>,
    > = std::cell::RefCell::new(ahash::AHashMap::new());
}

impl StructurePlanner {
    pub fn dimension(&self) -> DimensionKind {
        self.dimension
    }

    pub fn build(
        seed: i64,
        dimension: DimensionKind,
        pack_structure_sets: &std::collections::BTreeMap<String, Vec<u8>>,
    ) -> Self {
        let mut sets = default_vanilla_structure_sets(dimension);
        // 用版本包 behavior_packs/*/worldgen/structure_sets/*.json 覆盖或补充
        for (raw_name, bytes) in pack_structure_sets {
            if let Some(parsed) = parse_pack_structure_set(raw_name, bytes) {
                if parsed.dimension == dimension {
                    if let Some(existing) = sets.iter_mut().find(|s| s.id == parsed.id) {
                        *existing = parsed;
                    } else {
                        sets.push(parsed);
                    }
                }
            }
        }

        let mut stronghold_rings = Vec::new();
        for s in &sets {
            if let PlacementRule::ConcentricRings {
                distance,
                spread,
                count,
                salt,
            } = s.placement
            {
                stronghold_rings = compute_concentric_rings(seed, distance, spread, count, salt);
                break;
            }
        }

        let mut nonce = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |v: u64| {
            nonce ^= v;
            nonce = nonce.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(seed as u64);
        mix(dimension.numeric_id() as u64);
        for s in &sets {
            for b in s.id.as_bytes() {
                mix(u64::from(*b));
            }
            mix(s.candidates.len() as u64);
        }
        Self {
            seed,
            dimension,
            sets,
            stronghold_rings,
            chunk_cache: Mutex::new(BoundedChunkStartCache::new()),
            cache_nonce: nonce,
        }
    }

    /// 获取恰好以区块 `(cx, cz)` 为起始锚点的结构清单（O(1) 命中缓存）。
    ///
    /// 前置一层线程本地缓存：每个目标区块的 `structure_origins_in_halo` 与 `Beardifier`
    /// 过滤会各自扫描 5×5 区块，等于每区块 50 次同键查询；共享分片锁在 11 Worker 下
    /// 会退化成缓存行乒乓。规划结果对给定规划器完全确定，可安全按线程复用。
    pub fn starts_at_chunk(&self, cx: i32, cz: i32) -> Arc<Vec<PlannedStructureStart>> {
        let key = (self.cache_nonce, cx, cz);
        if let Some(hit) = TL_START_CACHE.with(|c| c.borrow().get(&key).cloned()) {
            return hit;
        }
        let val = self.starts_at_chunk_cached(cx, cz);
        TL_START_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() >= TL_START_CACHE_LIMIT {
                c.clear();
            }
            c.insert(key, Arc::clone(&val));
        });
        val
    }

    fn starts_at_chunk_cached(&self, cx: i32, cz: i32) -> Arc<Vec<PlannedStructureStart>> {
        if let Some(cached) = self.chunk_cache.lock().get((cx, cz)) {
            return cached;
        }
        let mut out = Vec::new();
        for set in &self.sets {
            if set.candidates.is_empty() {
                continue;
            }
            let matched = match &set.placement {
                PlacementRule::RandomSpread {
                    spacing,
                    separation,
                    salt,
                    spread_type,
                    frequency,
                    avoid_set_salt,
                } => {
                    let chosen = random_spread_chunk(
                        self.seed,
                        cx,
                        cz,
                        *spacing,
                        *separation,
                        *salt,
                        *spread_type,
                    );
                    if chosen != (cx, cz) {
                        false
                    } else if *frequency < 1.0 && !check_frequency(self.seed, cx, cz, *salt, *frequency) {
                        false
                    } else if let Some((av_sp, av_sep, av_salt, radius)) = *avoid_set_salt {
                        !has_chunk_within(
                            self.seed, cx, cz, av_sp, av_sep, av_salt, SpreadType::Linear, radius,
                        )
                    } else {
                        true
                    }
                }
                PlacementRule::ConcentricRings { .. } => {
                    self.stronghold_rings.contains(&ChunkPosition::new(cx, cz))
                }
                PlacementRule::ChunkProbability { salt, probability } => {
                    let mut rng = ChunkRandom::new(self.seed, false);
                    let pop = rng.set_population_seed(self.seed, cx * 16, cz * 16);
                    rng.set_decorator_seed(pop, *salt, 0);
                    rng.next_f32() < *probability
                }
            };

            if matched {
                let mut rng = ChunkRandom::new(self.seed, false);
                rng.set_region_seed(self.seed, cx, cz, 0x51A7_1001);
                let total_weight: u32 = set.candidates.iter().map(|c| c.2.max(1)).sum();
                let mut roll = rng.next_i32_bound(total_weight as i32) as u32;
                let mut picked = &set.candidates[0];
                for cand in &set.candidates {
                    let w = cand.2.max(1);
                    if roll < w {
                        picked = cand;
                        break;
                    }
                    roll -= w;
                }
                let start_seed = (i64::from(cx).wrapping_mul(341873128712))
                    ^ (i64::from(cz).wrapping_mul(132897987541))
                    ^ self.seed
                    ^ (picked.1.len() as i64 * 0x9E37_79B9);
                let nominal_y_hint = match picked.0 {
                    StructureKind::AncientCity => -51,
                    StructureKind::Stronghold => 12,
                    StructureKind::TrailRuins => 52,
                    StructureKind::TrialChambers => -18,
                    StructureKind::Mineshaft => 24,
                    StructureKind::NetherFortress => 64,
                    StructureKind::BastionRemnant => 54,
                    StructureKind::NetherFossil => 42,
                    StructureKind::EndCity => 62,
                    _ => 64,
                };
                out.push(PlannedStructureStart {
                    set_id: set.id.clone(),
                    structure_id: picked.1.clone(),
                    kind: picked.0,
                    anchor_chunk: ChunkPosition::new(cx, cz),
                    start_seed,
                    nominal_y_hint,
                });
            }
        }
        let arc = Arc::new(out);
        self.chunk_cache.lock().insert((cx, cz), Arc::clone(&arc));
        arc
    }

    /// 枚举覆盖或邻接目标区块 `(cx, cz)` 的全部已规划结构起点。
    pub fn starts_affecting_chunk(&self, cx: i32, cz: i32, radius: i32) -> Vec<PlannedStructureStart> {
        let mut all = Vec::new();
        for ox in (cx - radius)..=(cx + radius) {
            for oz in (cz - radius)..=(cz + radius) {
                let list = self.starts_at_chunk(ox, oz);
                for st in list.iter() {
                    let r = st.kind.footprint_radius_chunks();
                    if (st.anchor_chunk.x - cx).abs() <= r && (st.anchor_chunk.z - cz).abs() <= r {
                        all.push(st.clone());
                    }
                }
            }
        }
        all
    }
}

#[inline]
pub fn random_spread_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    spacing: i32,
    separation: i32,
    salt: i32,
    spread_type: SpreadType,
) -> (i32, i32) {
    let sp = spacing.max(1);
    let max_offset = (sp - separation).max(1);
    let reg_x = cx.div_euclid(sp);
    let reg_z = cz.div_euclid(sp);
    let mut rng = ChunkRandom::new(seed, false);
    rng.set_region_seed(seed, reg_x, reg_z, salt);
    let (dx, dz) = match spread_type {
        SpreadType::Linear => (rng.next_i32_bound(max_offset), rng.next_i32_bound(max_offset)),
        SpreadType::Triangular => {
            let x = (rng.next_i32_bound(max_offset) + rng.next_i32_bound(max_offset)) / 2;
            let z = (rng.next_i32_bound(max_offset) + rng.next_i32_bound(max_offset)) / 2;
            (x, z)
        }
    };
    (reg_x * sp + dx, reg_z * sp + dz)
}

fn check_frequency(seed: i64, cx: i32, cz: i32, salt: i32, freq: f32) -> bool {
    let mut rng = ChunkRandom::new(seed, false);
    rng.set_region_seed(seed, cx, cz, salt ^ 0x1A2B_3C4D);
    rng.next_f32() < freq
}

#[allow(clippy::too_many_arguments)]
fn has_chunk_within(
    seed: i64,
    cx: i32,
    cz: i32,
    spacing: i32,
    separation: i32,
    salt: i32,
    spread_type: SpreadType,
    radius: i32,
) -> bool {
    let min_rx = (cx - radius).div_euclid(spacing);
    let max_rx = (cx + radius).div_euclid(spacing);
    let min_rz = (cz - radius).div_euclid(spacing);
    let max_rz = (cz + radius).div_euclid(spacing);
    for rx in min_rx..=max_rx {
        for rz in min_rz..=max_rz {
            let (px, pz) = random_spread_chunk(
                seed,
                rx * spacing,
                rz * spacing,
                spacing,
                separation,
                salt,
                spread_type,
            );
            if (px - cx).abs() <= radius && (pz - cz).abs() <= radius {
                return true;
            }
        }
    }
    false
}

/// Mojang / PumpkinMC 经典 Stronghold 8 环 128 座同心分布算法。
pub fn compute_concentric_rings(
    seed: i64,
    distance: i32,
    spread: i32,
    count: usize,
    salt: i32,
) -> Vec<ChunkPosition> {
    let mut out = Vec::with_capacity(count);
    let mut rng = ChunkRandom::new(seed ^ i64::from(salt), false);
    let mut angle = rng.next_f64() * std::f64::consts::TAU;
    let mut ring = 0usize;
    let mut placed_in_ring = 0usize;
    let mut ring_total = spread.max(1) as usize;

    for i in 0..count {
        let dist = f64::from(4 * distance + distance * (ring as i32) * 6)
            + (rng.next_f64() - 0.5) * f64::from(distance) * 2.5;
        let cx = (angle.cos() * dist).round() as i32;
        let cz = (angle.sin() * dist).round() as i32;
        out.push(ChunkPosition::new(cx, cz));

        angle += std::f64::consts::TAU / (ring_total as f64);
        placed_in_ring += 1;
        if placed_in_ring == ring_total {
            ring += 1;
            placed_in_ring = 0;
            ring_total += (2 * ring_total) / (ring + 1);
            ring_total = ring_total.min(count - (i + 1));
            angle += rng.next_f64() * std::f64::consts::TAU;
        }
    }
    out
}

fn parse_pack_structure_set(raw_name: &str, bytes: &[u8]) -> Option<StructureSetEntry> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let root = v.get("minecraft:structure_set")?;
    let id = root
        .pointer("/description/identifier")
        .and_then(Value::as_str)
        .map(canonical_resource_id)
        .unwrap_or_else(|| canonical_resource_id(raw_name));
    let placement_v = root.get("placement")?;
    let p_type = placement_v.get("type").and_then(Value::as_str)?;
    let placement = match p_type {
        "minecraft:random_spread" => {
            let spacing = placement_v.get("spacing").and_then(Value::as_i64)? as i32;
            let separation = placement_v.get("separation").and_then(Value::as_i64)? as i32;
            let salt = placement_v.get("salt").and_then(Value::as_i64).unwrap_or(0) as i32;
            let spread_type = match placement_v.get("spread_type").and_then(Value::as_str) {
                Some("triangular") => SpreadType::Triangular,
                _ => SpreadType::Linear,
            };
            PlacementRule::RandomSpread {
                spacing,
                separation,
                salt,
                spread_type,
                frequency: placement_v
                    .get("frequency")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0) as f32,
                avoid_set_salt: None,
            }
        }
        "minecraft:concentric_rings" => PlacementRule::ConcentricRings {
            distance: placement_v.get("distance").and_then(Value::as_i64).unwrap_or(32) as i32,
            spread: placement_v.get("spread").and_then(Value::as_i64).unwrap_or(3) as i32,
            count: placement_v.get("count").and_then(Value::as_i64).unwrap_or(128) as usize,
            salt: placement_v.get("salt").and_then(Value::as_i64).unwrap_or(0) as i32,
        },
        _ => return None,
    };

    let mut candidates = Vec::new();
    if let Some(arr) = root.get("structures").and_then(Value::as_array) {
        for item in arr {
            let Some(sname) = item.get("structure").and_then(Value::as_str) else {
                continue;
            };
            let weight = item.get("weight").and_then(Value::as_u64).unwrap_or(1) as u32;
            if let Some(kind) = StructureKind::from_id(sname) {
                candidates.push((kind, canonical_resource_id(sname), weight));
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let dimension = candidates[0].0.dimension();
    Some(StructureSetEntry {
        id,
        dimension,
        placement,
        candidates,
    })
}

/// 标准 PumpkinMC / 原版各维度核心 `StructureSet` 注册表。
pub fn default_vanilla_structure_sets(dimension: DimensionKind) -> Vec<StructureSetEntry> {
    let rs = |spacing, separation, salt, spread| PlacementRule::RandomSpread {
        spacing,
        separation,
        salt,
        spread_type: spread,
        frequency: 1.0,
        avoid_set_salt: None,
    };
    match dimension {
        DimensionKind::Overworld => vec![
            StructureSetEntry {
                id: "minecraft:villages".to_string(),
                dimension,
                placement: rs(34, 8, 10387312, SpreadType::Linear),
                candidates: vec![(StructureKind::Village, "minecraft:village".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:desert_pyramids".to_string(),
                dimension,
                placement: rs(32, 8, 14357617, SpreadType::Linear),
                candidates: vec![(StructureKind::DesertPyramid, "minecraft:desert_pyramid".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:desert_wells".to_string(),
                dimension,
                placement: rs(20, 6, 14357625, SpreadType::Linear),
                candidates: vec![(StructureKind::DesertWell, "minecraft:desert_well".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:jungle_temples".to_string(),
                dimension,
                placement: rs(32, 8, 14357619, SpreadType::Linear),
                candidates: vec![(StructureKind::JungleTemple, "minecraft:jungle_pyramid".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:swamp_huts".to_string(),
                dimension,
                placement: rs(32, 8, 14357620, SpreadType::Linear),
                candidates: vec![(StructureKind::SwampHut, "minecraft:swamp_hut".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:igloos".to_string(),
                dimension,
                placement: rs(32, 8, 14357618, SpreadType::Linear),
                candidates: vec![(StructureKind::Igloo, "minecraft:igloo".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:pillager_outposts".to_string(),
                dimension,
                placement: PlacementRule::RandomSpread {
                    spacing: 32,
                    separation: 8,
                    salt: 165745296,
                    spread_type: SpreadType::Linear,
                    frequency: 0.2,
                    avoid_set_salt: Some((34, 8, 10387312, 10)),
                },
                candidates: vec![(StructureKind::PillagerOutpost, "minecraft:pillager_outpost".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:ruined_portals".to_string(),
                dimension,
                placement: rs(40, 15, 34222645, SpreadType::Linear),
                candidates: vec![(StructureKind::RuinedPortal, "minecraft:ruined_portal".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:ocean_monuments".to_string(),
                dimension,
                placement: rs(32, 5, 10387313, SpreadType::Triangular),
                candidates: vec![(StructureKind::OceanMonument, "minecraft:monument".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:woodland_mansions".to_string(),
                dimension,
                placement: rs(80, 20, 10387319, SpreadType::Triangular),
                candidates: vec![(StructureKind::WoodlandMansion, "minecraft:mansion".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:mineshafts".to_string(),
                dimension,
                placement: PlacementRule::ChunkProbability {
                    salt: 0x4D49_4E45,
                    probability: 0.004,
                },
                candidates: vec![(StructureKind::Mineshaft, "minecraft:mineshaft".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:strongholds".to_string(),
                dimension,
                placement: PlacementRule::ConcentricRings {
                    distance: 32,
                    spread: 3,
                    count: 128,
                    salt: 0,
                },
                candidates: vec![(StructureKind::Stronghold, "minecraft:stronghold".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:shipwrecks".to_string(),
                dimension,
                placement: rs(24, 4, 165745295, SpreadType::Linear),
                candidates: vec![(StructureKind::Shipwreck, "minecraft:shipwreck".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:ocean_ruins".to_string(),
                dimension,
                placement: rs(20, 8, 14357621, SpreadType::Linear),
                candidates: vec![(StructureKind::OceanRuin, "minecraft:ocean_ruin".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:buried_treasures".to_string(),
                dimension,
                placement: PlacementRule::ChunkProbability {
                    salt: 10387320,
                    probability: 0.01,
                },
                candidates: vec![(StructureKind::BuriedTreasure, "minecraft:buried_treasure".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:trail_ruins".to_string(),
                dimension,
                placement: rs(34, 8, 83469867, SpreadType::Linear),
                candidates: vec![(StructureKind::TrailRuins, "minecraft:trail_ruins".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:ancient_cities".to_string(),
                dimension,
                placement: rs(24, 8, 20083232, SpreadType::Linear),
                candidates: vec![(StructureKind::AncientCity, "minecraft:ancient_city".to_string(), 1)],
            },
            StructureSetEntry {
                id: "minecraft:trial_chambers".to_string(),
                dimension,
                placement: rs(34, 12, 94251327, SpreadType::Linear),
                candidates: vec![(StructureKind::TrialChambers, "minecraft:trial_chambers".to_string(), 1)],
            },
        ],
        DimensionKind::Nether => vec![
            StructureSetEntry {
                id: "minecraft:nether_complexes".to_string(),
                dimension,
                placement: rs(27, 4, 30084232, SpreadType::Linear),
                candidates: vec![
                    (StructureKind::NetherFortress, "minecraft:fortress".to_string(), 2),
                    (StructureKind::BastionRemnant, "minecraft:bastion_remnant".to_string(), 3),
                ],
            },
            StructureSetEntry {
                id: "minecraft:nether_fossils".to_string(),
                dimension,
                placement: rs(2, 1, 14357921, SpreadType::Linear),
                candidates: vec![(StructureKind::NetherFossil, "minecraft:nether_fossil".to_string(), 1)],
            },
        ],
        DimensionKind::End => vec![StructureSetEntry {
            id: "minecraft:end_cities".to_string(),
            dimension,
            placement: rs(20, 11, 10387313, SpreadType::Triangular),
            candidates: vec![(StructureKind::EndCity, "minecraft:end_city".to_string(), 1)],
        }],
    }
}
