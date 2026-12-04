//! 原版数据包特征 IR：方块状态 provider、方块谓词、整数/高度 provider 与放置修饰器。
//!
//! 全部语义以 PumpkinMC（`pumpkin-world` / `pumpkin-util`）与官方 26.3 数据包为准，
//! 洁净室实现：只读取 JSON 明文与官方 tag 定义，不参考任何反编译产物。
//!
//! 解析入口统一走 [`serde_json::Value`]，因为原版 `feature` 字段既可能是字符串引用，
//! 也可能是内联的嵌套 placed feature，用强类型 `Deserialize` 反而更脆弱。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use sc_world::block_dictionary::{BlockStateDictionary, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;
use serde_json::Value;

use crate::layer3_decoration::access::FeatureAccess;
use crate::random::ChunkRandom;

// ---------------------------------------------------------------------------
// 通用取值助手
// ---------------------------------------------------------------------------

pub fn get_i32(v: &Value, key: &str) -> Option<i32> {
    v.get(key).and_then(|x| x.as_i64()).map(|x| x as i32)
}

pub fn get_f32(v: &Value, key: &str) -> Option<f32> {
    v.get(key).and_then(|x| x.as_f64()).map(|x| x as f32)
}

pub fn get_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

/// 原版 `RandomSource::nextIntBetweenInclusive`。
#[inline]
pub fn next_between(rng: &mut ChunkRandom, min: i32, max: i32) -> i32 {
    if max <= min {
        min
    } else {
        min + rng.next_i32_bound(max - min + 1)
    }
}

// ---------------------------------------------------------------------------
// 方块标签
// ---------------------------------------------------------------------------

static NEXT_BLOCK_TAGS_ID: AtomicU64 = AtomicU64::new(1);

/// 官方 `data/minecraft/tags/block/*.json` 的解析结果（按方块名解析，含 `#` 嵌套展开）。
#[derive(Clone, Debug)]
pub struct BlockTags {
    id: u64,
    sets: AHashMap<String, AHashSet<String>>,
}

impl Default for BlockTags {
    fn default() -> Self {
        Self {
            id: 0,
            sets: AHashMap::new(),
        }
    }
}

impl BlockTags {
    /// 从 `tags/block/<name>.json` 字节集合构建并递归展开 `#` 引用。
    pub fn from_sources(sources: &BTreeMap<String, Vec<u8>>) -> Self {
        let mut raw: HashMap<String, Vec<String>> = HashMap::new();
        for (name, bytes) in sources {
            let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
                continue;
            };
            let Some(values) = v.get("values").and_then(|x| x.as_array()) else {
                continue;
            };
            let mut list = Vec::new();
            for entry in values {
                match entry {
                    Value::String(s) => list.push(s.clone()),
                    Value::Object(o) => {
                        if let Some(Value::String(s)) = o.get("id") {
                            list.push(s.clone());
                        }
                    }
                    _ => {}
                }
            }
            raw.insert(canonical(name), list);
        }
        let mut sets = AHashMap::new();
        for name in raw.keys() {
            let mut out = HashSet::new();
            let mut seen = HashSet::new();
            expand_tag(name, &raw, &mut out, &mut seen);
            sets.insert(name.clone(), out.into_iter().collect());
        }
        Self {
            id: NEXT_BLOCK_TAGS_ID.fetch_add(1, Ordering::Relaxed),
            sets,
        }
    }

    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// 判断方块名是否属于某标签（标签名可带或不带 `#`，自动兼容 Bedrock 别名）。
    pub fn contains(&self, tag: &str, block: &str) -> bool {
        let trimmed = tag.trim_start_matches('#');
        let set = if trimmed.contains(':') {
            self.sets.get(trimmed)
        } else {
            let key = canonical(trimmed);
            self.sets.get(&key)
        };
        let Some(set) = set else {
            return false;
        };
        set.contains(block) || set.contains(java_canonical_name(block))
    }

    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }
}

/// 把 Bedrock 专有方块名映射回 Java 规范名（用于匹配官方 Java block tags / predicates）。
pub fn java_canonical_name(name: &str) -> &str {
    match name {
        "minecraft:dirt_with_roots" => "minecraft:rooted_dirt",
        "minecraft:azalea_leaves_flowered" => "minecraft:flowering_azalea_leaves",
        "minecraft:reeds" => "minecraft:sugar_cane",
        "minecraft:waterlily" => "minecraft:lily_pad",
        "minecraft:magma" => "minecraft:magma_block",
        "minecraft:snow_layer" => "minecraft:snow",
        "minecraft:quartz_ore" => "minecraft:nether_quartz_ore",
        "minecraft:grass_path" => "minecraft:dirt_path",
        other => other,
    }
}

fn expand_tag(
    name: &str,
    raw: &HashMap<String, Vec<String>>,
    out: &mut HashSet<String>,
    seen: &mut HashSet<String>,
) {
    if !seen.insert(name.to_string()) {
        return;
    }
    let Some(entries) = raw.get(name) else { return };
    for e in entries {
        if let Some(tag) = e.strip_prefix('#') {
            expand_tag(&canonical(tag), raw, out, seen);
        } else {
            out.insert(canonical(e));
        }
    }
}

fn canonical(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}

#[inline]
fn canonical_eq(raw: &str, canonical_name: &str) -> bool {
    if raw.contains(':') {
        raw == canonical_name
    } else {
        canonical_name
            .strip_prefix("minecraft:")
            .is_some_and(|s| s == raw)
    }
}

/// 运行时 id → 方块名与热路径位标志（线程本地有界缓存，消除字符串哈希与全局锁）。
const TL_CACHE_LIMIT: usize = 4096;
const TL_TAG_CACHE_LIMIT: usize = 16384;

pub const BLOCK_FLAG_NON_EMPTY: u16 = 1 << 0;
pub const BLOCK_FLAG_AIR: u16 = 1 << 1;
pub const BLOCK_FLAG_FLUID: u16 = 1 << 2;
pub const BLOCK_FLAG_NON_MOTION_BLOCKING: u16 = 1 << 3;
pub const BLOCK_FLAG_LEAVES: u16 = 1 << 4;
pub const BLOCK_FLAG_SOLID: u16 = 1 << 5;
pub const BLOCK_FLAG_REPLACEABLE: u16 = 1 << 6;
pub const BLOCK_FLAG_AIR_LIKE: u16 = 1 << 7;
pub const BLOCK_FLAG_BEDROCK: u16 = 1 << 8;
pub const BLOCK_FLAG_STONE_ORE: u16 = 1 << 9;
pub const BLOCK_FLAG_DEEPSLATE_ORE: u16 = 1 << 10;

#[inline]
fn fnv1a_64_str(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 直接映射标志缓存槽数（2 的幂）。
const FLAG_DM_SLOTS: usize = 512;

struct ThreadLocalBlockCache {
    palette_gen: u64,
    tags_id: u64,
    entries: AHashMap<u32, Arc<sc_world::block_dictionary::BlockStateEntry>>,
    defaults: AHashMap<String, BlockRuntimeId>,
    with_props: AHashMap<(String, BTreeMap<String, String>), BlockRuntimeId>,
    flags: AHashMap<u32, u16>,
    tag_hits: AHashMap<(u64, u32), bool>,
    /// 直接映射标志缓存：`flag_keys[i] == rid + 1` 表示槽位有效（0 为空）。
    /// 高度图扫描/特征谓词对同一批方块反复取标志，哈希查表会成为逐方块热点。
    flag_keys: Box<[u32; FLAG_DM_SLOTS]>,
    flag_vals: Box<[u16; FLAG_DM_SLOTS]>,
}

impl ThreadLocalBlockCache {
    fn new() -> Self {
        Self {
            palette_gen: 0,
            tags_id: u64::MAX,
            entries: AHashMap::with_capacity(256),
            defaults: AHashMap::with_capacity(256),
            with_props: AHashMap::with_capacity(256),
            flags: AHashMap::with_capacity(256),
            tag_hits: AHashMap::with_capacity(512),
            flag_keys: Box::new([0u32; FLAG_DM_SLOTS]),
            flag_vals: Box::new([0u16; FLAG_DM_SLOTS]),
        }
    }

    #[inline(always)]
    fn flag_slot(rid: u32) -> usize {
        // 乘法散列高位取槽，避免低地址方块聚簇。
        (rid.wrapping_mul(2_654_435_761) >> 23) as usize & (FLAG_DM_SLOTS - 1)
    }

    #[inline]
    fn sync_generation(&mut self) {
        let cur = BlockStateDictionary::global().palette_generation();
        if self.palette_gen != cur {
            self.entries.clear();
            self.defaults.clear();
            self.with_props.clear();
            self.flags.clear();
            self.tag_hits.clear();
            self.flag_keys.fill(0);
            self.palette_gen = cur;
        }
    }

    #[inline]
    fn sync_tags(&mut self, tags: &BlockTags) {
        let tid = tags.id();
        if self.tags_id != tid {
            self.flags.clear();
            self.tag_hits.clear();
            self.flag_keys.fill(0);
            self.tags_id = tid;
        }
    }

    #[inline]
    fn get_or_insert_entry(
        &mut self,
        rid: u32,
    ) -> Option<&Arc<sc_world::block_dictionary::BlockStateEntry>> {
        if !self.entries.contains_key(&rid) {
            let entry = BlockStateDictionary::global().get(rid)?;
            if self.entries.len() >= TL_CACHE_LIMIT {
                self.entries.clear();
            }
            self.entries.insert(rid, entry);
        }
        self.entries.get(&rid)
    }

    #[inline]
    fn flags_of(&mut self, rid: u32, tags: &BlockTags) -> u16 {
        let slot = Self::flag_slot(rid);
        if self.flag_keys[slot] == rid.wrapping_add(1) {
            return self.flag_vals[slot];
        }
        self.sync_generation();
        self.sync_tags(tags);
        let slot = Self::flag_slot(rid);
        if self.flag_keys[slot] == rid.wrapping_add(1) {
            return self.flag_vals[slot];
        }
        if let Some(&f) = self.flags.get(&rid) {
            self.flag_keys[slot] = rid.wrapping_add(1);
            self.flag_vals[slot] = f;
            return f;
        }
        let computed = if let Some(entry) = self.get_or_insert_entry(rid) {
            let name = entry.name.as_str();
            let mut f = BLOCK_FLAG_NON_EMPTY;
            if is_air_only(name) {
                f |= BLOCK_FLAG_AIR;
            }
            if is_fluid(name) {
                f |= BLOCK_FLAG_FLUID;
            }
            if is_non_motion_blocking(name, tags) {
                f |= BLOCK_FLAG_NON_MOTION_BLOCKING;
            }
            if tags.contains("minecraft:leaves", name) {
                f |= BLOCK_FLAG_LEAVES;
            }
            if is_solid_block(name) {
                f |= BLOCK_FLAG_SOLID;
            }
            if is_replaceable(name, tags) {
                f |= BLOCK_FLAG_REPLACEABLE;
            }
            if is_air_like(name) {
                f |= BLOCK_FLAG_AIR_LIKE;
            }
            if name == "minecraft:bedrock" {
                f |= BLOCK_FLAG_BEDROCK;
            }
            if tags.contains("minecraft:stone_ore_replaceables", name) {
                f |= BLOCK_FLAG_STONE_ORE;
            }
            if tags.contains("minecraft:deepslate_ore_replaceables", name) {
                f |= BLOCK_FLAG_DEEPSLATE_ORE;
            }
            f
        } else {
            0
        };
        if self.flags.len() >= TL_CACHE_LIMIT {
            self.flags.clear();
        }
        self.flags.insert(rid, computed);
        let slot = Self::flag_slot(rid);
        self.flag_keys[slot] = rid.wrapping_add(1);
        self.flag_vals[slot] = computed;
        computed
    }
}

/// 线程本地 O(1) 整数位标志查询（消除高度图/矿石/谓词热路径上的字符串哈希与 `memchr`）。
#[inline]
pub fn block_flags(rid: BlockRuntimeId, tags: &BlockTags) -> u16 {
    TL_BLOCK_CACHE.with(|cell| cell.borrow_mut().flags_of(rid.0, tags))
}

/// 线程本地 O(1) 整数键标签成员查询（对高频矿石/树叶标签直接走位标志，其余走 `(tag_hash, rid)` 缓存）。
#[inline]
pub fn tag_contains_rid(tags: &BlockTags, tag: &str, rid: BlockRuntimeId) -> bool {
    let trimmed = tag.trim_start_matches('#');
    match trimmed {
        "minecraft:stone_ore_replaceables" | "stone_ore_replaceables" => {
            return (block_flags(rid, tags) & BLOCK_FLAG_STONE_ORE) != 0;
        }
        "minecraft:deepslate_ore_replaceables" | "deepslate_ore_replaceables" => {
            return (block_flags(rid, tags) & BLOCK_FLAG_DEEPSLATE_ORE) != 0;
        }
        "minecraft:leaves" | "leaves" => {
            return (block_flags(rid, tags) & BLOCK_FLAG_LEAVES) != 0;
        }
        _ => {}
    }
    let h = fnv1a_64_str(trimmed);
    TL_BLOCK_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_generation();
        cache.sync_tags(tags);
        if let Some(&hit) = cache.tag_hits.get(&(h, rid.0)) {
            return hit;
        }
        let ans = match cache.get_or_insert_entry(rid.0) {
            Some(entry) => {
                let name = entry.name.as_str();
                !name.is_empty() && tags.contains(trimmed, name)
            }
            None => false,
        };
        if cache.tag_hits.len() >= TL_TAG_CACHE_LIMIT {
            cache.tag_hits.clear();
        }
        cache.tag_hits.insert((h, rid.0), ans);
        ans
    })
}

thread_local! {
    static TL_BLOCK_CACHE: std::cell::RefCell<ThreadLocalBlockCache> =
        std::cell::RefCell::new(ThreadLocalBlockCache::new());
}

/// 线程本地无锁缓存的 `BlockStateEntry` 查找（消除多核下全局 `RwLock` 竞争）。
pub fn block_name(rid: BlockRuntimeId) -> Option<Arc<sc_world::block_dictionary::BlockStateEntry>> {
    TL_BLOCK_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_generation();
        if let Some(hit) = cache.entries.get(&rid.0) {
            return Some(Arc::clone(hit));
        }
        let entry = BlockStateDictionary::global().get(rid.0)?;
        if cache.entries.len() >= TL_CACHE_LIMIT {
            cache.entries.clear();
        }
        cache.entries.insert(rid.0, Arc::clone(&entry));
        Some(entry)
    })
}

/// 零堆分配读取方块标识符名（热路径优先使用，避免 `String::clone()`）。
#[inline]
pub fn with_block_name<R>(rid: BlockRuntimeId, f: impl FnOnce(&str) -> R) -> R {
    TL_BLOCK_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_generation();
        if let Some(hit) = cache.entries.get(&rid.0) {
            return f(hit.name.as_str());
        }
        if let Some(entry) = BlockStateDictionary::global().get(rid.0) {
            if cache.entries.len() >= TL_CACHE_LIMIT {
                cache.entries.clear();
            }
            let res = f(entry.name.as_str());
            cache.entries.insert(rid.0, entry);
            res
        } else {
            f("")
        }
    })
}

/// 把方块状态 NBT 转成可比较的字符串属性表。
pub fn state_map(entry: &sc_world::block_dictionary::BlockStateEntry) -> BTreeMap<String, String> {
    entry
        .states
        .as_ref()
        .map(|c| {
            c.iter()
                .map(|(k, v)| (k.clone(), nbt_to_string(v)))
                .collect()
        })
        .unwrap_or_default()
}

fn nbt_to_string(v: &sc_nbt::NbtValue) -> String {
    match v {
        sc_nbt::NbtValue::String(s) => s.clone(),
        sc_nbt::NbtValue::Byte(b) => b.to_string(),
        sc_nbt::NbtValue::Short(s) => s.to_string(),
        sc_nbt::NbtValue::Int(i) => i.to_string(),
        sc_nbt::NbtValue::Long(l) => l.to_string(),
        sc_nbt::NbtValue::Float(f) => f.to_string(),
        sc_nbt::NbtValue::Double(d) => d.to_string(),
        _ => String::new(),
    }
}

/// 单属性覆盖变体备忘录条目（键为「基础状态 + 属性名 + 属性值」）。
struct StateVariantEntry {
    base: BlockRuntimeId,
    key: Box<str>,
    value: Box<str>,
    /// `None` 表示该方块状态没有这个属性（调用方应原样返回 `base`）。
    out: Option<BlockRuntimeId>,
}

const TL_VARIANT_LIMIT: usize = 64;

thread_local! {
    static TL_STATE_VARIANTS: std::cell::RefCell<Vec<StateVariantEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 在 `base` 状态上覆盖单个属性并解析为运行时 id；命中线程本地备忘录时零分配。
///
/// 返回 `None` 表示该方块状态不含 `key` 属性（语义与 `props.contains_key(key)` 失败一致）。
///
/// 树干轴向（`axis` / `pillar_axis`）与树叶含水（`waterlogged`）会在同一次特征求解中
/// 被成千上万次重复请求；直接走 [`state_map`] + [`resolve_state`] 每次都要重建
/// `BTreeMap`、克隆字符串并用 SipHash 查表，是装饰阶段的主要分配来源。
///
/// 备忘录按「最近使用优先」反序扫描并限制在 64 条：实际工作集是「方块种类 × 属性值」的
/// 小集合，反序命中通常只需 1~4 次 `u32` 比较。
pub fn state_with_property(
    base: BlockRuntimeId,
    key: &str,
    value: &str,
) -> Option<BlockRuntimeId> {
    TL_STATE_VARIANTS.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(hit) = cache
            .iter()
            .rev()
            .find(|e| e.base == base && &*e.key == key && &*e.value == value)
        {
            return hit.out;
        }
        let out = {
            let Some(entry) = block_name(base) else {
                return None;
            };
            let mut props = state_map(&entry);
            if !props.contains_key(key) {
                None
            } else {
                props.insert(key.to_string(), value.to_string());
                Some(resolve_state(&entry.name, &props))
            }
        };
        if cache.len() >= TL_VARIANT_LIMIT {
            cache.clear();
        }
        cache.push(StateVariantEntry {
            base,
            key: key.into(),
            value: value.into(),
            out,
        });
        out
    })
}

/// 解析方块状态 provider 为运行时 id（带线程本地有界缓存，消除全局 `RwLock` 争用与调色板线性扫描）。
pub fn resolve_state(id: &str, properties: &BTreeMap<String, String>) -> BlockRuntimeId {
    if properties.is_empty() {
        return TL_BLOCK_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.sync_generation();
            if let Some(&rid) = cache.defaults.get(id) {
                return rid;
            }
            let rid = BlockRuntimeId(resolve_or_register_default(id));
            if cache.defaults.len() >= TL_CACHE_LIMIT {
                cache.defaults.clear();
            }
            cache.defaults.insert(id.to_string(), rid);
            rid
        });
    }
    TL_BLOCK_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync_generation();
        let key = (id.to_string(), properties.clone());
        if let Some(&rid) = cache.with_props.get(&key) {
            return rid;
        }
        let pairs: Vec<(&str, &str)> = properties
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let rid = BlockRuntimeId(
            sc_world::block_dictionary::resolve_or_register_with_properties(id, &pairs),
        );
        if cache.with_props.len() >= TL_CACHE_LIMIT {
            cache.with_props.clear();
        }
        cache.with_props.insert(key, rid);
        rid
    })
}

// ---------------------------------------------------------------------------
// 方块状态 provider
// ---------------------------------------------------------------------------

/// 惰性解析并缓存的方块状态运行时 id。
///
/// `StateProvider::Simple` / `Named` 会被特征在每个写入方块上重复求值，
/// 每次都走「线程本地缓存 + 字符串哈希」是装饰阶段的主要固定开销。
/// 这里把结果直接挂在 provider 上：命中只需一次原子读，并与方块字典
/// 调色板代际绑定，字典重建后自动失效。
#[derive(Debug, Default)]
pub struct CachedStateId {
    generation: std::sync::atomic::AtomicU64,
    rid: std::sync::atomic::AtomicU32,
}

impl Clone for CachedStateId {
    fn clone(&self) -> Self {
        use std::sync::atomic::Ordering;
        Self {
            generation: std::sync::atomic::AtomicU64::new(self.generation.load(Ordering::Relaxed)),
            rid: std::sync::atomic::AtomicU32::new(self.rid.load(Ordering::Relaxed)),
        }
    }
}

impl CachedStateId {
    #[inline]
    pub fn get_or_resolve(
        &self,
        id: &str,
        properties: &BTreeMap<String, String>,
    ) -> BlockRuntimeId {
        use std::sync::atomic::Ordering;
        let cur = sc_world::block_dictionary::BlockStateDictionary::global().palette_generation();
        if self.generation.load(Ordering::Relaxed) == cur {
            return BlockRuntimeId(self.rid.load(Ordering::Relaxed));
        }
        let rid = resolve_state(id, properties);
        self.rid.store(rid.0, Ordering::Relaxed);
        self.generation.store(cur, Ordering::Relaxed);
        rid
    }
}

#[derive(Clone, Debug)]
pub enum StateProvider {
    Simple {
        id: String,
        properties: BTreeMap<String, String>,
        resolved: CachedStateId,
    },
    Weighted(Vec<(u32, StateProvider)>),
    Rule {
        rules: Vec<(BlockPredicate, StateProvider)>,
        fallback: Option<Box<StateProvider>>,
    },
    NoiseThreshold {
        default_state: String,
        high_states: Vec<String>,
        low_states: Vec<String>,
        high_chance: f32,
        scale: f32,
        threshold: f64,
        noise: crate::noise::double_perlin::DoublePerlinNoise,
    },
    RandomizedInt {
        property: String,
        source: Box<StateProvider>,
        values: IntProvider,
    },
    Rotated(Box<StateProvider>),
    Named(String),
}

impl StateProvider {
    pub fn from_value(v: &Value) -> Self {
        match v {
            Value::String(s) => Self::Named(s.clone()),
            Value::Object(o) => {
                let kind = get_str(v, "type").unwrap_or("");
                match kind {
                    "minecraft:weighted" | "minecraft:weighted_state_provider" => {
                        let mut entries = Vec::new();
                        if let Some(list) = o.get("entries").and_then(|x| x.as_array()) {
                            for e in list {
                                let weight = get_i32(e, "weight").unwrap_or(1).max(0) as u32;
                                let data = e.get("data").unwrap_or(&Value::Null);
                                entries.push((weight, Self::from_value(data)));
                            }
                        }
                        Self::Weighted(entries)
                    }
                    "minecraft:rule_based" | "minecraft:rule_based_state_provider" => {
                        let mut rules = Vec::new();
                        if let Some(list) = o.get("rules").and_then(|x| x.as_array()) {
                            for r in list {
                                let pred = BlockPredicate::from_value(
                                    r.get("if_true").unwrap_or(&Value::Null),
                                );
                                let then = Self::from_value(r.get("then").unwrap_or(&Value::Null));
                                rules.push((pred, then));
                            }
                        }
                        let fallback = o.get("fallback").map(|f| Box::new(Self::from_value(f)));
                        Self::Rule { rules, fallback }
                    }
                    "minecraft:noise_threshold" | "minecraft:noise_threshold_provider" => {
                        let strings = |key: &str| -> Vec<String> {
                            o.get(key)
                                .and_then(|x| x.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|s| s.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default()
                        };
                        let noise_value = o.get("noise").cloned().unwrap_or(Value::Null);
                        let seed = v.get("seed").and_then(|x| x.as_i64()).unwrap_or(0);
                        // 原版 `NormalNoise.create(LegacyRandomSource(seed), params)`。
                        let noise = crate::schema::noise::NoiseParameters::from_value(&noise_value)
                            .map(|params| {
                                let mut legacy = crate::random::LegacyRandom::new(seed);
                                crate::noise::double_perlin::DoublePerlinNoise::from_random_source(
                                    &mut legacy,
                                    &params,
                                )
                            })
                            .unwrap_or_else(|| {
                                let mut legacy = crate::random::LegacyRandom::new(seed);
                                crate::noise::double_perlin::DoublePerlinNoise::from_random_source(
                                    &mut legacy,
                                    &crate::schema::noise::NoiseParameters {
                                        first_octave: 0,
                                        amplitudes: vec![1.0],
                                    },
                                )
                            });
                        Self::NoiseThreshold {
                            default_state: get_str(v, "default_state")
                                .unwrap_or("minecraft:air")
                                .to_string(),
                            high_states: strings("high_states"),
                            low_states: strings("low_states"),
                            high_chance: get_f32(v, "high_chance").unwrap_or(0.0),
                            scale: get_f32(v, "scale").unwrap_or(1.0),
                            threshold: v.get("threshold").and_then(|x| x.as_f64()).unwrap_or(0.0),
                            noise,
                        }
                    }
                    "minecraft:randomized_int" | "minecraft:randomized_int_state_provider" => {
                        Self::RandomizedInt {
                            property: get_str(v, "property").unwrap_or("").to_string(),
                            source: Box::new(Self::from_value(
                                o.get("source").unwrap_or(&Value::Null),
                            )),
                            values: IntProvider::from_value(
                                o.get("values").unwrap_or(&Value::Null),
                            ),
                        }
                    }
                    "minecraft:rotated" | "minecraft:rotated_block_provider" => {
                        Self::Rotated(Box::new(Self::from_value(
                            o.get("state").unwrap_or(&Value::Null),
                        )))
                    }
                    _ => {
                        let id = get_str(v, "id").unwrap_or("minecraft:air").to_string();
                        let properties = o
                            .get("properties")
                            .and_then(|p| p.as_object())
                            .map(|m| {
                                m.iter()
                                    .filter_map(|(k, val)| {
                                        val.as_str().map(|s| (k.clone(), s.to_string()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Self::Simple {
                            id,
                            properties,
                            resolved: CachedStateId::default(),
                        }
                    }
                }
            }
            _ => Self::Simple {
                id: "minecraft:air".to_string(),
                properties: BTreeMap::new(),
                resolved: CachedStateId::default(),
            },
        }
    }

    /// 原版 `BlockStateProvider::getOptional`：规则型 provider 在无规则命中且无 fallback 时
    /// 返回 `None`（调用方据此决定是否替换方块）。
    pub fn get_optional(
        &self,
        rng: &mut ChunkRandom,
        access: &FeatureAccess<'_>,
        pos: (i32, i32, i32),
        tags: &BlockTags,
    ) -> Option<BlockRuntimeId> {
        match self {
            Self::Rule { rules, fallback } => {
                for (pred, provider) in rules {
                    if pred.test(access, pos, tags) {
                        return provider.get_optional(rng, access, pos, tags);
                    }
                }
                match fallback {
                    Some(f) => f.get_optional(rng, access, pos, tags),
                    None => None,
                }
            }
            Self::Named(name) => match named_provider(name) {
                Some(provider) if !matches!(provider, Self::Named(_)) => {
                    provider.get_optional(rng, access, pos, tags)
                }
                _ => Some(named_provider_state(name).unwrap_or_else(|| {
                    BlockRuntimeId(resolve_or_register_default(&canonical(name)))
                })),
            },
            _ => Some(self.get(rng, access, pos, tags)),
        }
    }

    /// 求值一个具体方块状态（与位置无关的 provider 只需 RNG）。
    pub fn get(
        &self,
        rng: &mut ChunkRandom,
        access: &FeatureAccess<'_>,
        pos: (i32, i32, i32),
        tags: &BlockTags,
    ) -> BlockRuntimeId {
        match self {
            Self::Simple { id, properties, resolved } => resolved.get_or_resolve(id, properties),
            Self::Weighted(entries) => {
                let total: u32 = entries.iter().map(|(w, _)| *w).sum();
                if total == 0 {
                    return BlockRuntimeId(resolve_or_register_default("minecraft:air"));
                }
                let mut roll = rng.next_i32_bound(total as i32) as u32;
                for (w, p) in entries {
                    if roll < *w {
                        return p.get(rng, access, pos, tags);
                    }
                    roll -= *w;
                }
                entries
                    .last()
                    .map(|(_, p)| p.get(rng, access, pos, tags))
                    .unwrap_or(BlockRuntimeId(resolve_or_register_default("minecraft:air")))
            }
            Self::Rule { rules, fallback } => {
                for (pred, provider) in rules {
                    if pred.test(access, pos, tags) {
                        return provider.get(rng, access, pos, tags);
                    }
                }
                match fallback {
                    Some(f) => f.get(rng, access, pos, tags),
                    None => access.get(pos.0, pos.1, pos.2),
                }
            }
            Self::RandomizedInt {
                property,
                source,
                values,
            } => {
                let mut base = source.get(rng, access, pos, tags);
                let value = values.get(rng);
                if let Some(entry) = block_name(base) {
                    let mut props = state_map(&entry);
                    props.insert(property.clone(), value.to_string());
                    base = resolve_state(&entry.name, &props);
                }
                base
            }
            Self::Rotated(inner) => {
                let axis = match rng.next_i32_bound(3) {
                    0 => "x",
                    1 => "y",
                    _ => "z",
                };
                let base = inner.get(rng, access, pos, tags);
                if let Some(entry) = block_name(base) {
                    let mut props = state_map(&entry);
                    if props.contains_key("pillar_axis") {
                        props.insert("pillar_axis".to_string(), axis.to_string());
                        return resolve_state(&entry.name, &props);
                    } else if props.contains_key("axis") {
                        props.insert("axis".to_string(), axis.to_string());
                        return resolve_state(&entry.name, &props);
                    }
                }
                base
            }
            // 命名 provider：优先查官方 `block_state_provider` 注册表；其次处理
            // 树木贴地泥土的语义等价物；其余按裸方块 ID 解析（如 weighted provider
            // 中的 `"minecraft:short_grass"` / `"minecraft:fern"`）。
            Self::Named(name) => match named_provider(name) {
                Some(provider) if !matches!(provider, Self::Named(_)) => {
                    provider.get(rng, access, pos, tags)
                }
                _ => named_provider_state(name).unwrap_or_else(|| {
                    BlockRuntimeId(resolve_or_register_default(&canonical(name)))
                }),
            },
            // 原版 `NoiseThresholdBlockStateProvider::get`：噪声低于阈值取 low_states，
            // 否则按 high_chance 取 high_states，再退回 default_state。
            Self::NoiseThreshold {
                default_state,
                high_states,
                low_states,
                high_chance,
                scale,
                threshold,
                noise,
            } => {
                let s = f64::from(*scale);
                let value = f64::from(noise.sample_f32(
                    pos.0 as f64 * s,
                    pos.1 as f64 * s,
                    pos.2 as f64 * s,
                ));
                let empty = BTreeMap::new();
                if value < *threshold {
                    if low_states.is_empty() {
                        return resolve_state(default_state, &empty);
                    }
                    let idx = rng.next_i32_bound(low_states.len() as i32) as usize;
                    return resolve_state(&low_states[idx], &empty);
                }
                if rng.next_f32() < *high_chance && !high_states.is_empty() {
                    let idx = rng.next_i32_bound(high_states.len() as i32) as usize;
                    return resolve_state(&high_states[idx], &empty);
                }
                resolve_state(default_state, &empty)
            }
        }
    }
}

/// 少数代码内建 provider 的静态等价物（其余由专门逻辑处理）。
fn named_provider_state(name: &str) -> Option<BlockRuntimeId> {
    match name {
        "minecraft:soil_beneath_tree" => Some(BlockRuntimeId(resolve_or_register_default(
            "minecraft:dirt",
        ))),
        "minecraft:podzol_beneath_tree" => Some(BlockRuntimeId(resolve_or_register_default(
            "minecraft:podzol",
        ))),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 命名 provider 注册表（`worldgen/block_state_provider/*.json`）
// ---------------------------------------------------------------------------

static NAMED_PROVIDERS: std::sync::OnceLock<HashMap<String, StateProvider>> =
    std::sync::OnceLock::new();

/// 安装官方 `worldgen/block_state_provider` 注册表；只允许首次安装。
pub fn install_named_providers(sources: &BTreeMap<String, Vec<u8>>) {
    let mut map = HashMap::new();
    for (name, bytes) in sources {
        if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
            map.insert(canonical(name), StateProvider::from_value(&v));
        }
    }
    let _ = NAMED_PROVIDERS.set(map);
}

/// 按名查找已安装的 provider。
pub fn named_provider(name: &str) -> Option<&'static StateProvider> {
    let map = NAMED_PROVIDERS.get()?;
    // 带命名空间的名字占绝对多数：直接以 `&str` 借用查表，避免每次 `canonical()` 分配。
    if name.contains(':') {
        map.get(name)
    } else {
        map.get(&canonical(name))
    }
}

// ---------------------------------------------------------------------------
// 方块谓词
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum BlockPredicate {
    AlwaysTrue,
    AlwaysFalse,
    AllOf(Vec<BlockPredicate>),
    AnyOf(Vec<BlockPredicate>),
    Not(Box<BlockPredicate>),
    MatchingBlocks {
        blocks: Vec<String>,
        offset: Option<(i32, i32, i32)>,
    },
    MatchingBlockTag {
        tag: String,
        offset: Option<(i32, i32, i32)>,
    },
    MatchingFluids {
        fluids: Vec<String>,
        offset: Option<(i32, i32, i32)>,
    },
    WouldSurvive {
        state: String,
    },
    Solid {
        offset: Option<(i32, i32, i32)>,
    },
    Replaceable {
        offset: Option<(i32, i32, i32)>,
    },
    HasSturdyFace {
        offset: Option<(i32, i32, i32)>,
        direction: [i32; 3],
    },
    InsideWorldBounds {
        offset: (i32, i32, i32),
    },
    Unobstructed {
        offset: Option<(i32, i32, i32)>,
    },
    Offset(Box<BlockPredicate>, (i32, i32, i32)),
    HeightRange {
        min: VerticalAnchor,
        max: VerticalAnchor,
    },
    VolumeMatch {
        min: [i32; 3],
        max: [i32; 3],
        match_pred: Box<BlockPredicate>,
    },
    Unsupported,
}

fn offset_of(v: &Value) -> Option<(i32, i32, i32)> {
    let arr = v.get("offset")?.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    Some((
        arr[0].as_i64()? as i32,
        arr[1].as_i64()? as i32,
        arr[2].as_i64()? as i32,
    ))
}

fn string_or_list(v: &Value, key: &str) -> Vec<String> {
    match v.get(key) {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

impl BlockPredicate {
    pub fn from_value(v: &Value) -> Self {
        let kind = get_str(v, "type").unwrap_or("");
        match kind {
            "minecraft:true" | "" => Self::AlwaysTrue,
            "minecraft:false" => Self::AlwaysFalse,
            "minecraft:all_of" => Self::AllOf(
                v.get("predicates")
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().map(Self::from_value).collect())
                    .unwrap_or_default(),
            ),
            "minecraft:any_of" => Self::AnyOf(
                v.get("predicates")
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().map(Self::from_value).collect())
                    .unwrap_or_default(),
            ),
            "minecraft:not" => Self::Not(Box::new(Self::from_value(
                v.get("predicate").unwrap_or(&Value::Null),
            ))),
            "minecraft:matching_blocks" => Self::MatchingBlocks {
                blocks: string_or_list(v, "blocks"),
                offset: offset_of(v),
            },
            "minecraft:matching_block_tag" => Self::MatchingBlockTag {
                tag: get_str(v, "tag").unwrap_or("").to_string(),
                offset: offset_of(v),
            },
            "minecraft:matching_fluids" => Self::MatchingFluids {
                fluids: string_or_list(v, "fluids"),
                offset: offset_of(v),
            },
            "minecraft:would_survive" => Self::WouldSurvive {
                state: get_str(v, "state")
                    .or_else(|| v.get("state").and_then(|s| get_str(s, "id").or_else(|| get_str(s, "Name"))))
                    .unwrap_or("minecraft:air")
                    .to_string(),
            },
            "minecraft:solid" => Self::Solid {
                offset: offset_of(v),
            },
            "minecraft:replaceable" => Self::Replaceable {
                offset: offset_of(v),
            },
            "minecraft:has_sturdy_face" => Self::HasSturdyFace {
                offset: offset_of(v),
                direction: match get_str(v, "direction").unwrap_or("up") {
                    "down" => [0, -1, 0],
                    "north" => [0, 0, -1],
                    "south" => [0, 0, 1],
                    "west" => [-1, 0, 0],
                    "east" => [1, 0, 0],
                    _ => [0, 1, 0],
                },
            },
            "minecraft:inside_world_bounds" => Self::InsideWorldBounds {
                offset: offset_of(v).unwrap_or((0, 0, 0)),
            },
            "minecraft:unobstructed" => Self::Unobstructed {
                offset: offset_of(v),
            },
            "minecraft:offset" => Self::Offset(
                Box::new(Self::from_value(v.get("predicate").unwrap_or(&Value::Null))),
                offset_of(v).unwrap_or((0, 0, 0)),
            ),
            "minecraft:height_range" => Self::HeightRange {
                min: v
                    .get("min_inclusive")
                    .map(VerticalAnchor::from_value)
                    .unwrap_or(VerticalAnchor::AboveBottom(0)),
                max: v
                    .get("max_inclusive")
                    .map(VerticalAnchor::from_value)
                    .unwrap_or(VerticalAnchor::BelowTop(0)),
            },
            "minecraft:volume_match" => {
                let arr3 = |key: &str| -> [i32; 3] {
                    v.get(key)
                        .and_then(|x| x.as_array())
                        .filter(|a| a.len() == 3)
                        .map(|a| {
                            [
                                a[0].as_i64().unwrap_or(0) as i32,
                                a[1].as_i64().unwrap_or(0) as i32,
                                a[2].as_i64().unwrap_or(0) as i32,
                            ]
                        })
                        .unwrap_or([0, 0, 0])
                };
                Self::VolumeMatch {
                    min: arr3("min"),
                    max: arr3("max"),
                    match_pred: Box::new(Self::from_value(v.get("match").unwrap_or(&Value::Null))),
                }
            }
            _ => Self::Unsupported,
        }
    }

    pub fn test(&self, access: &FeatureAccess<'_>, pos: (i32, i32, i32), tags: &BlockTags) -> bool {
        let at = |o: Option<(i32, i32, i32)>| {
            let (dx, dy, dz) = o.unwrap_or((0, 0, 0));
            (pos.0 + dx, pos.1 + dy, pos.2 + dz)
        };
        match self {
            Self::AlwaysTrue => true,
            Self::AlwaysFalse | Self::Unsupported => false,
            Self::AllOf(list) => list.iter().all(|p| p.test(access, pos, tags)),
            Self::AnyOf(list) => list.iter().any(|p| p.test(access, pos, tags)),
            Self::Not(p) => !p.test(access, pos, tags),
            Self::MatchingBlocks { blocks, offset } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                with_block_name(b, |name| {
                    if name.is_empty() {
                        return false;
                    }
                    let jname = java_canonical_name(name);
                    blocks
                        .iter()
                        .any(|n| canonical_eq(n, name) || canonical_eq(n, jname))
                })
            }
            Self::MatchingBlockTag { tag, offset } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                tag_contains_rid(tags, tag, b)
            }
            Self::MatchingFluids { fluids, offset } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                if (block_flags(b, tags) & BLOCK_FLAG_FLUID) == 0 {
                    return false;
                }
                with_block_name(b, |name| {
                    if name.is_empty() {
                        return false;
                    }
                    // 流动水/岩浆在 Bedrock 侧可能折叠为同一方块名，此处按前缀匹配。
                    fluids.iter().any(|f| {
                        canonical_eq(f, name)
                            || (f.ends_with("water") && name == "minecraft:water")
                            || (f.ends_with("lava") && name == "minecraft:lava")
                    })
                })
            }
            Self::WouldSurvive { state } => can_survive(state, access, pos, tags),
            Self::Solid { offset } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                let f = block_flags(b, tags);
                (f & BLOCK_FLAG_NON_EMPTY) != 0 && (f & BLOCK_FLAG_SOLID) != 0
            }
            Self::Replaceable { offset } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                let f = block_flags(b, tags);
                (f & BLOCK_FLAG_NON_EMPTY) != 0 && (f & BLOCK_FLAG_REPLACEABLE) != 0
            }
            Self::HasSturdyFace { offset, direction: _ } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                let f = block_flags(b, tags);
                (f & BLOCK_FLAG_NON_EMPTY) != 0 && (f & BLOCK_FLAG_SOLID) != 0
            }
            Self::InsideWorldBounds { offset } => {
                let p = at(Some(*offset));
                !access.out_of_height(p.1)
            }
            Self::Unobstructed { offset } => {
                let p = at(*offset);
                let b = access.get(p.0, p.1, p.2);
                let f = block_flags(b, tags);
                (f & BLOCK_FLAG_NON_EMPTY) != 0 && (f & BLOCK_FLAG_AIR_LIKE) != 0
            }
            Self::Offset(inner, o) => {
                let p = (pos.0 + o.0, pos.1 + o.1, pos.2 + o.2);
                inner.test(access, p, tags)
            }
            Self::HeightRange { min, max } => {
                let height = access.max_y() - access.min_y() + 1;
                let lo = min.resolve_with_sea_level(access.min_y(), height, access.sea_level());
                let hi = max.resolve_with_sea_level(access.min_y(), height, access.sea_level());
                pos.1 >= lo && pos.1 <= hi
            }
            Self::VolumeMatch {
                min,
                max,
                match_pred,
            } => {
                for x in min[0]..=max[0] {
                    for y in min[1]..=max[1] {
                        for z in min[2]..=max[2] {
                            if !match_pred.test(access, (pos.0 + x, pos.1 + y, pos.2 + z), tags) {
                                return false;
                            }
                        }
                    }
                }
                true
            }
        }
    }
}

/// 原版 `canSurvive` 的近似：按方块名分派到 tag 规则。
///
/// 严格区分陆生植物（禁止置于水/岩浆中或水面上）与水生植物（海草必须置于水中、睡莲必须置于水面上）。
pub fn can_survive(
    state: &str,
    access: &FeatureAccess<'_>,
    pos: (i32, i32, i32),
    tags: &BlockTags,
) -> bool {
    let name = canonical(state);
    let below = access.get(pos.0, pos.1 - 1, pos.2);
    let below_name = block_name(below).map(|e| e.name.clone()).unwrap_or_default();
    let here = access.get(pos.0, pos.1, pos.2);
    let here_name = block_name(here).map(|e| e.name.clone()).unwrap_or_default();
    let here_is_fluid = is_fluid(&here_name);
    let below_is_fluid = is_fluid(&below_name);
    // 陆生植物所在格绝不能是水/岩浆（即便 `replaceable_by_trees` 包含 `water`）。
    let here_ok_land =
        !here_is_fluid && (is_air_only(&here_name) || is_land_replaceable(&here_name, tags));

    let supported_by = |tag: &str| tags.contains(tag, &below_name);

    if name == "minecraft:seagrass" || name == "minecraft:tall_seagrass" {
        return here_name == "minecraft:water"
            && is_solid_block(&below_name)
            && !tags.contains("minecraft:cannot_support_seagrass", &below_name);
    }
    if name == "minecraft:lily_pad" || name == "minecraft:waterlily" {
        return here_ok_land && below_name == "minecraft:water";
    }
    if name == "minecraft:sugar_cane" || name == "minecraft:reeds" {
        if !here_ok_land {
            return false;
        }
        if below_name == "minecraft:sugar_cane" || below_name == "minecraft:reeds" {
            return true;
        }
        if supported_by("minecraft:supports_sugar_cane") {
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let n = access.get(pos.0 + dx, pos.1 - 1, pos.2 + dz);
                if let Some(e) = block_name(n) {
                    if e.name == "minecraft:water"
                        || tags.contains("minecraft:supports_sugar_cane_adjacently", &e.name)
                    {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    if name == "minecraft:cactus" {
        return here_ok_land && supported_by("minecraft:supports_cactus");
    }
    if name == "minecraft:bamboo" || name == "minecraft:bamboo_sapling" {
        return here_ok_land && supported_by("minecraft:supports_bamboo");
    }
    if name == "minecraft:dead_bush"
        || name == "minecraft:short_dry_grass"
        || name == "minecraft:tall_dry_grass"
    {
        return here_ok_land && supported_by("minecraft:supports_dry_vegetation");
    }
    if name == "minecraft:brown_mushroom" || name == "minecraft:red_mushroom" {
        return here_ok_land
            && (supported_by("minecraft:overrides_mushroom_light_requirement")
                || is_solid_block(&below_name));
    }
    if name == "minecraft:fire" {
        return here_ok_land && !below_is_fluid && is_solid_block(&below_name);
    }
    if name == "minecraft:soul_fire" {
        return here_ok_land
            && (below_name == "minecraft:soul_sand"
                || below_name == "minecraft:soul_soil"
                || supported_by("minecraft:soul_fire_base_blocks"));
    }
    if matches!(
        name.as_str(),
        "minecraft:crimson_roots"
            | "minecraft:warped_roots"
            | "minecraft:nether_sprouts"
            | "minecraft:crimson_fungus"
            | "minecraft:warped_fungus"
    ) {
        return here_ok_land
            && (supported_by("minecraft:nylium")
                || below_name == "minecraft:soul_soil"
                || supported_by("minecraft:supports_vegetation"));
    }
    if name == "minecraft:bamboo" {
        return here_ok_land
            && (supported_by("minecraft:supports_bamboo")
                || supported_by("minecraft:bamboo_plantable_on")
                || supported_by("minecraft:supports_vegetation")
                || matches!(
                    below_name.as_str(),
                    "minecraft:sand"
                        | "minecraft:red_sand"
                        | "minecraft:gravel"
                        | "minecraft:bamboo"
                        | "minecraft:bamboo_sapling"
                ));
    }
    if name == "minecraft:mangrove_propagule" {
        return supported_by("minecraft:supports_mangrove_propagule")
            || supported_by("minecraft:supports_vegetation");
    }
    if tags.contains("minecraft:saplings", &name) {
        return !below_is_fluid && supported_by("minecraft:supports_vegetation");
    }
    // 花、草、灌木、花簇、落叶等陆生植被：严格需要脚下为 `supports_vegetation` 且当前格非流体。
    if is_vegetation(&name, tags) {
        return here_ok_land && !below_is_fluid && supported_by("minecraft:supports_vegetation");
    }
    // 其余未知陆生方块：禁止置于水/岩浆内或浮在水面上。
    !here_is_fluid && !is_air_only(&below_name) && !below_is_fluid
}

/// 需要「可支撑植被」底座的植被方块集合（原版 `canSurvive` 分支）。
fn is_vegetation(name: &str, tags: &BlockTags) -> bool {
    matches!(
        name,
        "minecraft:short_grass"
            | "minecraft:fern"
            | "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:bush"
            | "minecraft:firefly_bush"
            | "minecraft:red_shrub"
            | "minecraft:sweet_berry_bush"
            | "minecraft:closed_eyeblossom"
            | "minecraft:open_eyeblossom"
            | "minecraft:wildflowers"
            | "minecraft:pink_petals"
            | "minecraft:leaf_litter"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
            | "minecraft:pitcher_plant"
            | "minecraft:torchflower"
            | "minecraft:spore_blossom"
            | "minecraft:nether_sprouts"
    ) || tags.contains("minecraft:small_flowers", name)
        || tags.contains("minecraft:saplings", name)
}

fn is_air_only(name: &str) -> bool {
    matches!(name, "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air")
}

fn is_fluid(name: &str) -> bool {
    matches!(name, "minecraft:water" | "minecraft:lava")
}

fn is_air_like(name: &str) -> bool {
    is_air_only(name)
        || is_fluid(name)
        || matches!(
            name,
            "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:snow_layer"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
        )
}

/// 原版 `MOTION_BLOCKING` / `MOTION_BLOCKING_NO_LEAVES` 高度图需跳过的非阻挡方块（不含流体）。
pub fn is_non_motion_blocking(name: &str, tags: &BlockTags) -> bool {
    is_air_only(name)
        || matches!(
            name,
            "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:short_dry_grass"
                | "minecraft:tall_dry_grass"
                | "minecraft:dead_bush"
                | "minecraft:bush"
                | "minecraft:firefly_bush"
                | "minecraft:sweet_berry_bush"
                | "minecraft:wildflowers"
                | "minecraft:pink_petals"
                | "minecraft:leaf_litter"
                | "minecraft:sunflower"
                | "minecraft:lilac"
                | "minecraft:rose_bush"
                | "minecraft:peony"
                | "minecraft:vine"
                | "minecraft:glow_lichen"
                | "minecraft:snow_layer"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
                | "minecraft:sugar_cane"
                | "minecraft:reeds"
                | "minecraft:brown_mushroom"
                | "minecraft:red_mushroom"
        )
        || tags.contains("minecraft:small_flowers", name)
        || tags.contains("minecraft:saplings", name)
}

fn is_solid_block(name: &str) -> bool {
    !is_air_like(name)
        && !matches!(
            name,
            "minecraft:glass"
                | "minecraft:ice"
                | "minecraft:leaves"
                | "minecraft:oak_leaves"
                | "minecraft:birch_leaves"
                | "minecraft:spruce_leaves"
                | "minecraft:jungle_leaves"
                | "minecraft:acacia_leaves"
                | "minecraft:dark_oak_leaves"
                | "minecraft:mangrove_leaves"
                | "minecraft:cherry_leaves"
                | "minecraft:pale_oak_leaves"
                | "minecraft:azalea_leaves"
                | "minecraft:flowering_azalea_leaves"
                | "minecraft:brown_mushroom"
                | "minecraft:red_mushroom"
                | "minecraft:crimson_fungus"
                | "minecraft:warped_fungus"
                | "minecraft:crimson_roots"
                | "minecraft:warped_roots"
                | "minecraft:nether_sprouts"
                | "minecraft:fire"
                | "minecraft:soul_fire"
                | "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:dead_bush"
                | "minecraft:bush"
                | "minecraft:vine"
                | "minecraft:weeping_vines"
                | "minecraft:weeping_vines_plant"
                | "minecraft:twisting_vines"
                | "minecraft:twisting_vines_plant"
                | "minecraft:glow_lichen"
                | "minecraft:leaf_litter"
                | "minecraft:wildflowers"
                | "minecraft:pink_petals"
                | "minecraft:snow"
                | "minecraft:snow_layer"
                | "minecraft:sugar_cane"
                | "minecraft:bamboo"
                | "minecraft:bamboo_sapling"
        )
        && !name.ends_with("_sapling")
}

fn is_land_replaceable(name: &str, tags: &BlockTags) -> bool {
    !is_fluid(name) && is_replaceable(name, tags)
}

fn is_replaceable(name: &str, tags: &BlockTags) -> bool {
    is_air_like(name)
        || tags.contains("minecraft:replaceable_by_trees", name)
        || matches!(
            name,
            "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:snow_layer"
                | "minecraft:dead_bush"
                | "minecraft:vine"
        )
}

// ---------------------------------------------------------------------------
// 整数 / 高度 provider
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum IntProvider {
    Constant(i32),
    Uniform {
        min: i32,
        max: i32,
    },
    BiasedToBottom {
        min: i32,
        max: i32,
    },
    VeryBiasedToBottom {
        min: i32,
        max: i32,
        inner: i32,
    },
    Trapezoid {
        min: i32,
        max: i32,
        plateau: i32,
    },
    Clamped {
        source: Box<IntProvider>,
        min: i32,
        max: i32,
    },
    ClampedNormal {
        mean: f32,
        deviation: f32,
        min: i32,
        max: i32,
    },
    Weighted(Vec<(u32, IntProvider)>),
}

impl IntProvider {
    pub fn from_value(v: &Value) -> Self {
        match v {
            Value::Number(n) => Self::Constant(n.as_i64().unwrap_or(0) as i32),
            Value::Object(o) => {
                let kind = get_str(v, "type").unwrap_or("");
                // 原版部分 provider（如 `offset` 的 trapezoid）使用 `min` / `max` 简写。
                let min = get_i32(v, "min_inclusive").or_else(|| get_i32(v, "min"));
                let max = get_i32(v, "max_inclusive").or_else(|| get_i32(v, "max"));
                match kind {
                    "minecraft:uniform" => Self::Uniform {
                        min: min.unwrap_or(0),
                        max: max.unwrap_or(0),
                    },
                    "minecraft:biased_to_bottom" => Self::BiasedToBottom {
                        min: min.unwrap_or(0),
                        max: max.unwrap_or(0),
                    },
                    "minecraft:very_biased_to_bottom" => Self::VeryBiasedToBottom {
                        min: min.unwrap_or(0),
                        max: max.unwrap_or(0),
                        inner: get_i32(v, "inner").unwrap_or(1),
                    },
                    "minecraft:trapezoid" => Self::Trapezoid {
                        min: min.unwrap_or(0),
                        max: max.unwrap_or(0),
                        plateau: get_i32(v, "plateau").unwrap_or(0),
                    },
                    "minecraft:clamped" => Self::Clamped {
                        source: Box::new(Self::from_value(
                            o.get("source").unwrap_or(&Value::Null),
                        )),
                        min: min.unwrap_or(0),
                        max: max.unwrap_or(0),
                    },
                    "minecraft:clamped_normal" => Self::ClampedNormal {
                        mean: get_f32(v, "mean").unwrap_or(0.0),
                        deviation: get_f32(v, "deviation").unwrap_or(1.0),
                        min: min.unwrap_or(0),
                        max: max.unwrap_or(0),
                    },
                    "minecraft:weighted_list" => {
                        let mut entries = Vec::new();
                        if let Some(list) = o.get("distribution").and_then(|x| x.as_array()) {
                            for e in list {
                                let w = get_i32(e, "weight").unwrap_or(1).max(0) as u32;
                                entries.push((w, Self::from_value(e.get("data").unwrap_or(&Value::Null))));
                            }
                        }
                        Self::Weighted(entries)
                    }
                    "minecraft:constant" => Self::Constant(get_i32(v, "value").unwrap_or(0)),
                    _ => Self::Constant(get_i32(v, "value").unwrap_or(0)),
                }
            }
            _ => Self::Constant(0),
        }
    }

    pub fn get(&self, rng: &mut ChunkRandom) -> i32 {
        match self {
            Self::Constant(v) => *v,
            Self::Uniform { min, max } => next_between(rng, *min, *max),
            Self::BiasedToBottom { min, max } => {
                if min > max {
                    return *min;
                }
                let range = max - min + 1;
                let bound = rng.next_i32_bound(range) + 1;
                min + rng.next_i32_bound(bound)
            }
            Self::VeryBiasedToBottom { min, max, inner: _ } => {
                if min > max {
                    return *min;
                }
                let range = max - min + 1;
                let b1 = rng.next_i32_bound(range) + 1;
                let b2 = rng.next_i32_bound(b1) + 1;
                min + rng.next_i32_bound(b2)
            }
            Self::Trapezoid { min, max, plateau } => {
                if min > max {
                    return *min;
                }
                if *plateau == 0 && *max == -*min {
                    return rng.next_i32_bound(*max + 1) - rng.next_i32_bound(*max + 1);
                }
                let range = max - min;
                if *plateau >= range {
                    return min + rng.next_i32_bound(range + 1);
                }
                let start = (range - plateau) / 2;
                let end = range - start;
                min + rng.next_i32_bound(end + 1) + rng.next_i32_bound(start + 1)
            }
            Self::Clamped { source, min, max } => source.get(rng).clamp(*min, *max),
            Self::ClampedNormal {
                mean,
                deviation,
                min,
                max,
            } => {
                let normal = *mean + (rng.next_gaussian() as f32) * *deviation;
                normal.clamp(*min as f32, *max as f32) as i32
            }
            Self::Weighted(entries) => {
                let total: u32 = entries.iter().map(|(w, _)| *w).sum();
                if total == 0 {
                    return 0;
                }
                let mut roll = rng.next_i32_bound(total as i32) as u32;
                for (w, p) in entries {
                    if roll < *w {
                        return p.get(rng);
                    }
                    roll -= *w;
                }
                entries.last().map(|(_, p)| p.get(rng)).unwrap_or(0)
            }
        }
    }

    pub fn get_max(&self) -> i32 {
        match self {
            Self::Constant(v) => *v,
            Self::Uniform { max, .. }
            | Self::BiasedToBottom { max, .. }
            | Self::VeryBiasedToBottom { max, .. }
            | Self::Trapezoid { max, .. }
            | Self::Clamped { max, .. }
            | Self::ClampedNormal { max, .. } => *max,
            Self::Weighted(entries) => entries.iter().map(|(_, p)| p.get_max()).max().unwrap_or(0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum VerticalAnchor {
    Absolute(i32),
    AboveBottom(i32),
    BelowTop(i32),
    RelativeToSeaLevel(i32),
}

impl VerticalAnchor {
    pub fn from_value(v: &Value) -> Self {
        if let Some(n) = v.get("absolute").and_then(|x| x.as_i64()) {
            Self::Absolute(n as i32)
        } else if let Some(n) = v.get("above_bottom").and_then(|x| x.as_i64()) {
            Self::AboveBottom(n as i32)
        } else if let Some(n) = v.get("below_top").and_then(|x| x.as_i64()) {
            Self::BelowTop(n as i32)
        } else if let Some(n) = v.get("relative_to_sea_level").and_then(|x| x.as_i64()) {
            Self::RelativeToSeaLevel(n as i32)
        } else if let Some(n) = v.as_i64() {
            Self::Absolute(n as i32)
        } else {
            Self::Absolute(0)
        }
    }

    pub fn resolve(self, min_y: i32, height: i32) -> i32 {
        self.resolve_with_sea_level(min_y, height, 63)
    }

    pub fn resolve_with_sea_level(self, min_y: i32, height: i32, sea_level: i32) -> i32 {
        match self {
            Self::Absolute(n) => n,
            Self::AboveBottom(n) => min_y + n,
            Self::BelowTop(n) => height - 1 + min_y - n,
            Self::RelativeToSeaLevel(n) => sea_level + n,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum HeightProvider {
    Uniform {
        min: VerticalAnchor,
        max: VerticalAnchor,
    },
    Trapezoid {
        min: VerticalAnchor,
        max: VerticalAnchor,
        plateau: i32,
    },
    VeryBiasedToBottom {
        min: VerticalAnchor,
        max: VerticalAnchor,
        inner: i32,
    },
}

impl HeightProvider {
    pub fn from_value(v: &Value) -> Self {
        let min = VerticalAnchor::from_value(v.get("min_inclusive").unwrap_or(&Value::Null));
        let max = VerticalAnchor::from_value(v.get("max_inclusive").unwrap_or(&Value::Null));
        match get_str(v, "type").unwrap_or("minecraft:uniform") {
            "minecraft:trapezoid" => Self::Trapezoid {
                min,
                max,
                plateau: get_i32(v, "plateau").unwrap_or(0),
            },
            "minecraft:very_biased_to_bottom" => Self::VeryBiasedToBottom {
                min,
                max,
                inner: get_i32(v, "inner").unwrap_or(1),
            },
            _ => Self::Uniform { min, max },
        }
    }

    pub fn get(&self, rng: &mut ChunkRandom, min_y: i32, height: i32) -> i32 {
        match self {
            Self::Uniform { min, max } => {
                let (a, b) = (min.resolve(min_y, height), max.resolve(min_y, height));
                if a > b {
                    a
                } else {
                    next_between(rng, a, b)
                }
            }
            Self::Trapezoid { min, max, plateau } => {
                let (a, b) = (min.resolve(min_y, height), max.resolve(min_y, height));
                if a > b {
                    return a;
                }
                let range = b - a;
                if *plateau >= range {
                    return next_between(rng, a, b);
                }
                let start = (range - plateau) / 2;
                let end = range - start;
                a + rng.next_i32_bound(end + 1) + rng.next_i32_bound(start + 1)
            }
            Self::VeryBiasedToBottom { min, max, inner } => {
                let (a, b) = (min.resolve(min_y, height), max.resolve(min_y, height));
                let inner = (*inner).max(1);
                if b - a - inner < 0 {
                    return a;
                }
                let upper = next_between(rng, a + inner, b);
                let biased = next_between(rng, a, upper - 1);
                next_between(rng, a, biased - 1 + inner)
            }
        }
    }
}

/// `heightmap` 修饰器与 `surface_relative_threshold_filter` 使用的列高类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeightmapKind {
    WorldSurfaceWg,
    OceanFloorWg,
    WorldSurface,
    OceanFloor,
    MotionBlocking,
    MotionBlockingNoLeaves,
}

impl HeightmapKind {
    pub fn parse(s: &str) -> Self {
        match s {
            "WORLD_SURFACE_WG" => Self::WorldSurfaceWg,
            "OCEAN_FLOOR_WG" => Self::OceanFloorWg,
            "WORLD_SURFACE" => Self::WorldSurface,
            "MOTION_BLOCKING_NO_LEAVES" => Self::MotionBlockingNoLeaves,
            "MOTION_BLOCKING" => Self::MotionBlocking,
            _ => Self::OceanFloor,
        }
    }

    /// 该列最高方块之上的第一个空 y（原版 `getTopY` 的排他上界语义）。
    ///
    /// `*_WG` 变体在特征阶段使用**冻结**快照（不随特征写入更新），其余为实时高度。
    pub fn top_exclusive(
        self,
        access: &mut FeatureAccess<'_>,
        tags: &BlockTags,
        x: i32,
        z: i32,
    ) -> i32 {
        match self {
            Self::WorldSurfaceWg => access.base_surface_y(x, z) + 1,
            Self::OceanFloorWg => access.base_ocean_floor_y(x, z, tags) + 1,
            Self::WorldSurface => access.surface_y(x, z) + 1,
            Self::OceanFloor => access.ocean_floor_y(x, z, tags) + 1,
            Self::MotionBlocking => access.motion_blocking_y(x, z, false, tags) + 1,
            Self::MotionBlockingNoLeaves => access.motion_blocking_y(x, z, true, tags) + 1,
        }
    }
}

// ---------------------------------------------------------------------------
// 放置修饰器
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Modifier {
    Count(IntProvider),
    CountOnEveryLayer(IntProvider),
    InSquare,
    Heightmap(HeightmapKind),
    HeightRange(HeightProvider),
    RandomOffset { xz: IntProvider, y: IntProvider },
    Offset { x: IntProvider, y: IntProvider, z: IntProvider },
    Rarity(u32),
    Biome,
    SurfaceWaterDepth(i32),
    SurfaceRelativeThreshold { heightmap: HeightmapKind, min: Option<i32>, max: Option<i32> },
    BlockPredicate(BlockPredicate),
    EnvironmentScan {
        direction: [i32; 3],
        target: BlockPredicate,
        allowed: Option<BlockPredicate>,
        max_steps: i32,
    },
    Fixed(Vec<(i32, i32, i32)>),
    NoiseBasedCount { ratio: i32, factor: f64, offset: f64 },
    NoiseThresholdCount { noise_level: f64, below: i32, above: i32 },
    Unsupported,
}

impl Modifier {
    pub fn from_value(v: &Value) -> Self {
        let kind = get_str(v, "type").unwrap_or("");
        match kind {
            "minecraft:count" => Self::Count(IntProvider::from_value(
                v.get("count").unwrap_or(&Value::Null),
            )),
            "minecraft:count_on_every_layer" => Self::CountOnEveryLayer(IntProvider::from_value(
                v.get("count").unwrap_or(&Value::Null),
            )),
            "minecraft:in_square" => Self::InSquare,
            "minecraft:heightmap" => {
                Self::Heightmap(HeightmapKind::parse(get_str(v, "heightmap").unwrap_or("")))
            }
            "minecraft:height_range" => Self::HeightRange(HeightProvider::from_value(
                v.get("height").unwrap_or(&Value::Null),
            )),
            "minecraft:random_offset" => Self::RandomOffset {
                xz: IntProvider::from_value(v.get("xz_spread").unwrap_or(&Value::Null)),
                y: IntProvider::from_value(v.get("y_spread").unwrap_or(&Value::Null)),
            },
            "minecraft:offset" => Self::Offset {
                x: IntProvider::from_value(v.get("x").unwrap_or(&Value::Null)),
                y: IntProvider::from_value(v.get("y").unwrap_or(&Value::Null)),
                z: IntProvider::from_value(v.get("z").unwrap_or(&Value::Null)),
            },
            "minecraft:rarity_filter" => {
                Self::Rarity(get_i32(v, "chance").unwrap_or(1).max(1) as u32)
            }
            "minecraft:biome" => Self::Biome,
            "minecraft:surface_water_depth_filter" => {
                Self::SurfaceWaterDepth(get_i32(v, "max_water_depth").unwrap_or(0))
            }
            "minecraft:surface_relative_threshold_filter" => Self::SurfaceRelativeThreshold {
                heightmap: HeightmapKind::parse(get_str(v, "heightmap").unwrap_or("")),
                min: get_i32(v, "min_inclusive"),
                max: get_i32(v, "max_inclusive"),
            },
            "minecraft:block_predicate_filter" => Self::BlockPredicate(BlockPredicate::from_value(
                v.get("predicate").unwrap_or(&Value::Null),
            )),
            "minecraft:environment_scan" => Self::EnvironmentScan {
                direction: match get_str(v, "direction_of_search").unwrap_or("down") {
                    "up" => [0, 1, 0],
                    "north" => [0, 0, -1],
                    "south" => [0, 0, 1],
                    "west" => [-1, 0, 0],
                    "east" => [1, 0, 0],
                    _ => [0, -1, 0],
                },
                target: BlockPredicate::from_value(
                    v.get("target_condition").unwrap_or(&Value::Null),
                ),
                allowed: v
                    .get("allowed_search_condition")
                    .map(BlockPredicate::from_value),
                max_steps: get_i32(v, "max_steps").unwrap_or(0),
            },
            "minecraft:fixed_placement" => {
                let mut list = Vec::new();
                if let Some(arr) = v.get("positions").and_then(|x| x.as_array()) {
                    for p in arr {
                        if let Some(a) = p.as_array() {
                            if a.len() == 3 {
                                list.push((
                                    a[0].as_i64().unwrap_or(0) as i32,
                                    a[1].as_i64().unwrap_or(0) as i32,
                                    a[2].as_i64().unwrap_or(0) as i32,
                                ));
                            }
                        }
                    }
                }
                Self::Fixed(list)
            }
            "minecraft:noise_based_count" => Self::NoiseBasedCount {
                ratio: get_i32(v, "noise_to_count_ratio")
                    .or_else(|| get_i32(v, "to_count_ratio"))
                    .unwrap_or(0),
                factor: v
                    .get("noise_factor")
                    .or_else(|| v.get("factor"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(1.0),
                offset: v
                    .get("noise_offset")
                    .or_else(|| v.get("offset"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0),
            },
            "minecraft:noise_threshold_count" => Self::NoiseThresholdCount {
                noise_level: v.get("noise_level").and_then(|x| x.as_f64()).unwrap_or(0.0),
                below: get_i32(v, "below_noise").unwrap_or(0),
                above: get_i32(v, "above_noise").unwrap_or(0),
            },
            _ => Self::Unsupported,
        }
    }
}

// ---------------------------------------------------------------------------
// 特征配置
// ---------------------------------------------------------------------------

/// 一个已编译的 placed feature：内部特征 + 有序修饰器链。
#[derive(Clone, Debug)]
pub struct PlacedFeature {
    pub feature: FeatureKind,
    pub placement: Vec<Modifier>,
    /// 命名引用时的 placed feature 名（选择器内联子特征为 `None`，沿用父名）。
    pub name: Option<String>,
}

/// 原版 configured feature 的强类型表示（仅建模世界生成所需字段）。
#[derive(Clone, Debug)]
pub enum FeatureKind {
    Tree(Box<TreeConfig>),
    FallenTree(FallenTreeConfig),
    Ore(OreConfig),
    ScatteredOre(OreConfig),
    Disk(DiskConfig),
    Lake(LakeConfig),
    Spring(SpringConfig),
    SimpleBlock {
        to_place: StateProvider,
        schedule_tick: bool,
    },
    BlockColumn(BlockColumnConfig),
    MultifaceGrowth(MultifaceConfig),
    UnderwaterMagma(UnderwaterMagmaConfig),
    FreezeTopLayer,
    Geode(Box<GeodeConfig>),
    MonsterRoom,
    RandomSelector {
        default: Box<PlacedFeature>,
        features: Vec<(f32, PlacedFeature)>,
    },
    WeightedSelector(Vec<(u32, PlacedFeature)>),
    SimpleSelector(Vec<PlacedFeature>),
    RandomBooleanSelector {
        probability: f32,
        feature_true: Box<PlacedFeature>,
        feature_false: Box<PlacedFeature>,
    },
    Sequence(Vec<PlacedFeature>),
    BlockPile(StateProvider),
    BlockBlob {
        state: StateProvider,
        can_place_on: BlockPredicate,
    },
    Bamboo {
        probability: f32,
    },
    Vines,
    HugeMushroom {
        is_red: bool,
        cap_provider: StateProvider,
        stem_provider: StateProvider,
        foliage_radius: i32,
        can_place_on: BlockPredicate,
    },
    VegetationPatch(Box<VegetationPatchConfig>),
    ReplaceBlobs {
        state: StateProvider,
        target: String,
        radius: IntProvider,
    },
    DeltaFeature {
        contents: StateProvider,
        rim: StateProvider,
        size: IntProvider,
        rim_size: IntProvider,
    },
    RandomNeighborSpread(Box<RandomNeighborSpreadConfig>),
    EndIsland,
    ChorusPlant,
    Overlay(Vec<PlacedFeature>),
    SingleBlockPillar(Box<SingleBlockPillarConfig>),
    ProjectedRandomPatchySquare(Box<ProjectedRandomPatchySquareConfig>),
    SteppedColumnCluster(Box<SteppedColumnClusterConfig>),
    HugeFungus(Box<HugeFungusConfig>),
    BlueIce,
    Spike {
        state: StateProvider,
        can_place_on: BlockPredicate,
        can_replace: BlockPredicate,
    },
    Iceberg {
        state: StateProvider,
    },
    Fossil(Box<FossilConfig>),
    RootSystem(Box<RootSystemConfig>),
    EndSpike {
        crystal_invulnerable: bool,
        spikes: Vec<EndSpikeSpec>,
    },
    EndGateway {
        exit: Option<(i32, i32, i32)>,
        exact: bool,
    },
    EndPlatform,
    EndPodium {
        active: bool,
    },
    BonusChest,
    VoidStartPlatform,
    SculkPatch {
        charge_count: i32,
        amount_per_charge: i32,
        spread_attempts: i32,
    },
    SpeleothemCluster {
        radius: IntProvider,
        height: IntProvider,
    },
    LargeDripstone {
        floor_to_ceiling_search_range: i32,
        column_radius: IntProvider,
    },
    /// 尚未移植的特征类型：确定性地不产生写入。
    NoOp,
}

#[derive(Clone, Debug)]
pub struct SingleBlockPillarConfig {
    pub block: StateProvider,
    pub can_replace: BlockPredicate,
    pub direction: [i32; 3],
    pub chance_to_continue: f32,
    pub cap_feature: Option<PlacedFeature>,
}

#[derive(Clone, Debug)]
pub struct ProjectedRandomPatchySquareConfig {
    pub block: StateProvider,
    pub project_through: BlockPredicate,
    pub size: IntProvider,
    pub max_projection_height: i32,
}

#[derive(Clone, Debug)]
pub struct SteppedColumnClusterConfig {
    pub block: StateProvider,
    pub continue_through: BlockPredicate,
    pub can_replace: BlockPredicate,
    pub cannot_place_on: String,
    pub cluster_reach: IntProvider,
    pub column_count: IntProvider,
    pub column_reach: IntProvider,
    pub height: IntProvider,
}

#[derive(Clone, Debug)]
pub struct HugeFungusConfig {
    pub valid_base_block: String,
    pub stem_state: StateProvider,
    pub hat_state: StateProvider,
    pub decor_state: StateProvider,
    pub replaceable_blocks: BlockPredicate,
    pub planted: bool,
}

#[derive(Clone, Debug)]
pub struct FossilConfig {
    pub is_diamond: bool,
    pub max_empty_corners_allowed: i32,
}

#[derive(Clone, Debug)]
pub struct RootSystemConfig {
    pub feature: PlacedFeature,
    pub required_vertical_space_for_tree: i32,
    pub root_radius: i32,
    pub root_replaceable: BlockPredicate,
    pub root_state_provider: StateProvider,
    pub root_placement_attempts: i32,
    pub root_column_max_height: i32,
    pub hanging_root_radius: i32,
    pub hanging_roots_vertical_span: i32,
    pub hanging_root_state_provider: StateProvider,
    pub hanging_root_placement_attempts: i32,
    pub allowed_vertical_water_for_tree: i32,
    pub allowed_tree_position: BlockPredicate,
}

#[derive(Clone, Copy, Debug)]
pub struct EndSpikeSpec {
    pub center_x: i32,
    pub center_z: i32,
    pub radius: i32,
    pub height: i32,
    pub guarded: bool,
}

#[derive(Clone, Debug)]
pub struct VegetationPatchConfig {
    pub waterlogged: bool,
    pub replaceable: String,
    pub ground_state: StateProvider,
    pub vegetation_feature: PlacedFeature,
    pub ceiling: bool,
    pub depth: IntProvider,
    pub extra_bottom_block_chance: f32,
    pub vertical_range: i32,
    pub vegetation_chance: f32,
    pub xz_radius: IntProvider,
    pub extra_edge_column_chance: f32,
}

#[derive(Clone, Debug)]
pub struct RandomNeighborSpreadConfig {
    pub block: StateProvider,
    pub accepted_neighbors: Vec<String>,
    pub can_replace: BlockPredicate,
    pub attempts: i32,
    pub xz_offset: IntProvider,
    pub y_offset: IntProvider,
}

#[derive(Clone, Debug, Default)]
pub struct TreeConfig {
    pub trunk_provider: Option<StateProvider>,
    pub foliage_provider: Option<StateProvider>,
    pub below_trunk_provider: Option<StateProvider>,
    pub trunk_placer: TrunkPlacer,
    pub foliage_placer: FoliagePlacer,
    pub minimum_size: FeatureSize,
    pub ignore_vines: bool,
    pub decorators: Vec<TreeDecorator>,
    pub root_placer: Option<MangroveRootPlacerConfig>,
}

#[derive(Clone, Debug)]
pub struct MangroveRootPlacerConfig {
    pub trunk_offset_y: IntProvider,
    pub root_provider: StateProvider,
    pub muddy_roots_provider: StateProvider,
    pub muddy_roots_in: Vec<String>,
    pub can_grow_through: Vec<String>,
    pub max_root_width: i32,
    pub max_root_length: i32,
    pub random_skew_chance: f32,
    pub above_root_provider: Option<StateProvider>,
    pub above_root_placement_chance: f32,
}

#[derive(Clone, Debug, Default)]
pub struct TrunkPlacer {
    pub kind: String,
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
    /// `upwards_branching_trunk_placer` 的 `can_grow_through` 方块集合。
    pub can_grow_through: Vec<String>,
    /// `bending_trunk_placer` 的额外参数。
    pub extra: Value,
}

#[derive(Clone, Debug, Default)]
pub struct FoliagePlacer {
    pub kind: String,
    pub radius: Option<IntProvider>,
    pub offset: Option<IntProvider>,
    pub extra: Value,
}

#[derive(Clone, Debug, Default)]
pub struct FeatureSize {
    pub kind: String,
    pub limit: i32,
    pub upper_limit: i32,
    pub lower_size: i32,
    pub middle_size: i32,
    pub upper_size: i32,
    pub min_clipped_height: Option<i32>,
}

#[derive(Clone, Debug)]
pub enum TreeDecorator {
    PlaceOnGround {
        tries: i32,
        radius: i32,
        height: i32,
        provider: StateProvider,
    },
    AlterGround { provider: StateProvider },
    Beehive { probability: f32 },
    LeaveVine { probability: f32 },
    TrunkVine,
    Cocoa { probability: f32 },
    AttachedToLeaves {
        provider: StateProvider,
        probability: f32,
        directions: Vec<[i32; 3]>,
    },
    AttachedToLogs {
        provider: StateProvider,
        probability: f32,
        directions: Vec<[i32; 3]>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct FallenTreeConfig {
    pub trunk_provider: Option<StateProvider>,
    pub log_length: Option<IntProvider>,
    pub log_decorators: Vec<TreeDecorator>,
    pub stump_decorators: Vec<TreeDecorator>,
}

#[derive(Clone, Debug)]
pub struct OreConfig {
    pub size: i32,
    pub discard_chance_on_air_exposure: f32,
    pub targets: Vec<OreTarget>,
}

#[derive(Clone, Debug)]
pub struct OreTarget {
    pub state: String,
    pub target: RuleTest,
}

/// 矿石替换目标判定（原版 `RuleTest`，支持组合与高度条件）。
#[derive(Clone, Debug)]
pub enum RuleTest {
    AlwaysTrue,
    TagMatch(String),
    BlockMatch(String),
    BlockStateMatch(String),
    RandomBlockMatch { block: String, probability: f32 },
    RandomBlockStateMatch { state: String, probability: f32 },
    AllOf(Vec<RuleTest>),
    AnyOf(Vec<RuleTest>),
    Not(Box<RuleTest>),
    HeightMatch { min: i32, max: i32 },
}

impl RuleTest {
    pub fn from_value(v: &Value) -> Self {
        let kind = v
            .get("predicate_type")
            .and_then(|x| x.as_str())
            .or_else(|| v.get("type").and_then(|x| x.as_str()))
            .unwrap_or("");
        let block_or_state = |key: &str| -> String {
            v.get(key)
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .or_else(|| {
                    v.get(key)
                        .and_then(|x| x.get("id").and_then(|i| i.as_str()).map(str::to_string))
                })
                .unwrap_or_default()
        };
        let children = |key: &str| -> Vec<RuleTest> {
            v.get(key)
                .and_then(|x| x.as_array())
                .map(|a| a.iter().map(Self::from_value).collect())
                .unwrap_or_default()
        };
        match kind {
            "minecraft:tag_match" => Self::TagMatch(
                v.get("tag")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
            "minecraft:block_match" => Self::BlockMatch(block_or_state("block")),
            "minecraft:blockstate_match" => Self::BlockStateMatch(block_or_state("block_state")),
            "minecraft:random_block_match" => Self::RandomBlockMatch {
                block: block_or_state("block"),
                probability: get_f32(v, "probability").unwrap_or(0.0),
            },
            "minecraft:random_blockstate_match" => Self::RandomBlockStateMatch {
                state: block_or_state("block_state"),
                probability: get_f32(v, "probability").unwrap_or(0.0),
            },
            "minecraft:all_of" => {
                let mut rules = children("rules");
                if rules.is_empty() {
                    rules = children("predicates");
                }
                Self::AllOf(rules)
            }
            "minecraft:any_of" => {
                let mut rules = children("rules");
                if rules.is_empty() {
                    rules = children("predicates");
                }
                Self::AnyOf(rules)
            }
            "minecraft:not" => {
                let inner = v
                    .get("rule")
                    .or_else(|| v.get("predicate"))
                    .unwrap_or(&Value::Null);
                Self::Not(Box::new(Self::from_value(inner)))
            }
            "minecraft:height_match" => Self::HeightMatch {
                min: get_i32(v, "min_inclusive").unwrap_or(i32::MIN),
                max: get_i32(v, "max_inclusive").unwrap_or(i32::MAX),
            },
            _ => Self::AlwaysTrue,
        }
    }

    #[inline]
    pub fn test_rid(
        &self,
        rid: BlockRuntimeId,
        y: i32,
        tags: &BlockTags,
        rng: &mut ChunkRandom,
    ) -> bool {
        match self {
            Self::AlwaysTrue => true,
            Self::AllOf(rules) => rules.iter().all(|r| r.test_rid(rid, y, tags, rng)),
            Self::AnyOf(rules) => rules.iter().any(|r| r.test_rid(rid, y, tags, rng)),
            Self::Not(inner) => !inner.test_rid(rid, y, tags, rng),
            Self::HeightMatch { min, max } => *min <= y && y <= *max,
            Self::TagMatch(tag) => tag_contains_rid(tags, tag, rid),
            Self::BlockMatch(block) => with_block_name(rid, |name| {
                canonical_eq(block, name) || canonical_eq(block, java_canonical_name(name))
            }),
            Self::BlockStateMatch(state) => with_block_name(rid, |name| {
                canonical_eq(state, name) || canonical_eq(state, java_canonical_name(name))
            }),
            Self::RandomBlockMatch { block, probability } => {
                let matched = with_block_name(rid, |name| {
                    canonical_eq(block, name) || canonical_eq(block, java_canonical_name(name))
                });
                matched && rng.next_f32() < *probability
            }
            Self::RandomBlockStateMatch { state, probability } => {
                let matched = with_block_name(rid, |name| {
                    canonical_eq(state, name) || canonical_eq(state, java_canonical_name(name))
                });
                matched && rng.next_f32() < *probability
            }
        }
    }

    pub fn test(
        &self,
        access: &FeatureAccess<'_>,
        pos: (i32, i32, i32),
        tags: &BlockTags,
        rng: &mut ChunkRandom,
    ) -> bool {
        match self {
            Self::AlwaysTrue => true,
            Self::HeightMatch { min, max } => *min <= pos.1 && pos.1 <= *max,
            _ => self.test_rid(access.get(pos.0, pos.1, pos.2), pos.1, tags, rng),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiskConfig {
    pub half_height: i32,
    pub radius: IntProvider,
    pub state_provider: StateProvider,
    pub target: BlockPredicate,
}

#[derive(Clone, Debug)]
pub struct LakeConfig {
    pub fluid: StateProvider,
    pub barrier: StateProvider,
    pub can_place: BlockPredicate,
    pub can_replace_with_air_or_fluid: BlockPredicate,
    pub can_replace_with_barrier: BlockPredicate,
}

#[derive(Clone, Debug)]
pub struct SpringConfig {
    pub state: StateProvider,
    pub valid_blocks: Vec<String>,
    pub requires_block_below: bool,
    pub rock_count: i32,
    pub hole_count: i32,
}

#[derive(Clone, Debug)]
pub struct BlockColumnConfig {
    pub direction: [i32; 3],
    pub allowed_placement: BlockPredicate,
    pub layers: Vec<BlockColumnLayer>,
    pub prioritize_tip: bool,
}

#[derive(Clone, Debug)]
pub struct BlockColumnLayer {
    pub height: IntProvider,
    pub provider: StateProvider,
}

#[derive(Clone, Debug)]
pub struct MultifaceConfig {
    pub block: String,
    pub can_be_placed_on: Vec<String>,
    pub search_range: i32,
    pub can_place_on_floor: bool,
    pub can_place_on_ceiling: bool,
    pub can_place_on_wall: bool,
    pub chance_of_spreading: f32,
}

#[derive(Clone, Debug)]
pub struct UnderwaterMagmaConfig {
    pub floor_search_range: i32,
    pub placement_radius_around_floor: i32,
    pub placement_probability_per_valid_position: f32,
}

#[derive(Clone, Debug, Default)]
pub struct GeodeConfig {
    pub outer_wall_distance: Option<IntProvider>,
    pub distribution_points: Option<IntProvider>,
    pub point_offset: Option<IntProvider>,
    pub min_gen_offset: i32,
    pub max_gen_offset: i32,
    pub invalid_blocks_threshold: i32,
    pub use_alternate_layer0_chance: f32,
    pub use_potential_placements_chance: f64,
    pub placements_require_layer0_alternate: bool,
    pub generate_crack_chance: f32,
    pub base_crack_size: f32,
    pub crack_point_offset: i32,
    pub noise_multiplier: f64,
    pub filling_layer: f64,
    pub inner_layer_r: f64,
    pub middle_layer_r: f64,
    pub outer_layer_r: f64,
    pub filling: Option<StateProvider>,
    pub inner_layer: Option<StateProvider>,
    pub alternate_inner_layer: Option<StateProvider>,
    pub middle_layer: Option<StateProvider>,
    pub outer_layer: Option<StateProvider>,
    pub inner_placements: Vec<String>,
    pub cannot_replace: String,
    pub invalid_blocks: String,
}

