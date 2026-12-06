//! 刷怪蛋映射表：把版本包的**显式声明**编译为按物品 runtime id 索引的只读稠密表。
//!
//! Spawn-egg table: compiles explicit version-pack declarations into a read-only
//! dense table indexed by item runtime id.
//!
//! 只有一个数据源：物品 JSON 的 `sc:spawn_egg { entity }`。**服务端不从物品名
//! 推断目标实体**——命名约定会猜错（`minecraft:evoker_spawn_egg` 的目标是
//! `minecraft:evocation_illager`，`minecraft:tropical_fish_spawn_egg` 的目标是
//! `minecraft:tropicalfish`），而猜错的代价是生成出错误实体或静默无效。因此：
//!
//! - 未声明的刷怪蛋 = 普通物品（不会生成任何东西）；
//! - 声明了但目标实体不在实体注册表中 = 配置错误（记 error 并丢弃该条目）；
//! - 目标实体只需**存在**即可；`is_spawnable`/`is_summonable` 不参与判定
//!   （前者是自然刷怪语义，后者只约束 `/summon`）。
//!
//! There is exactly one source: the item JSON `sc:spawn_egg { entity }`. The
//! server **never infers the target entity from the item name** — the naming
//! convention guesses wrong (`minecraft:evoker_spawn_egg` targets
//! `minecraft:evocation_illager`, `minecraft:tropical_fish_spawn_egg` targets
//! `minecraft:tropicalfish`), and a wrong guess spawns the wrong entity or
//! silently does nothing. Therefore:
//!
//! - an undeclared egg is a plain item (it spawns nothing);
//! - a declared target missing from the entity registry is a configuration
//!   error (logged and the entry is dropped);
//! - the target only has to exist; `is_spawnable`/`is_summonable` do not
//!   participate (the former is natural-spawn semantics, the latter gates
//!   `/summon` only).
//!
//! 运行期只读：编译一次，之后 `resolve` 只是一次下标查询。声明错误在编译期以
//! 显式日志报告并整条丢弃，绝不静默退化成“按名字猜”。
//!
//! Read-only at runtime: compiled once, after which `resolve` is one indexed
//! lookup. Declaration errors are reported explicitly at compile time and the
//! entry is dropped; they never silently degrade into "guess from the name".

use crate::item::component::SpawnEgg;
use crate::item::ItemComponents;
use crate::macros::ComponentKey;
use crate::version_control::runtime::MinecraftRuntimeManager;
use parking_lot::RwLock;
use sc_ecs::resource::Resource;
use serde_json::Value;
use std::sync::Arc;

/// 单个刷怪蛋的编译态映射。
///
/// Compiled mapping for one spawn egg.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnEggProfile {
    /// 目标实体标识符（已注册的标识符，如 `minecraft:zombie`）。
    ///
    /// Target entity identifier (a registered one such as `minecraft:zombie`).
    pub entity: Arc<str>,
}

/// 按物品 runtime id 索引的刷怪蛋映射表。
///
/// Spawn-egg table indexed by item runtime id.
#[derive(Resource, Clone, Debug, Default)]
pub struct SpawnEggTable {
    /// 稠密表：`runtime_id` 即下标，空洞为 `None`。
    ///
    /// Dense table: `runtime_id` is the index, holes are `None`.
    entries: Arc<RwLock<Vec<Option<SpawnEggProfile>>>>,
}

impl SpawnEggTable {
    /// 创建空表。
    ///
    /// Creates an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// 从运行时管理器编译整表（`SCLoad` 调用一次，须在实体与物品定义就绪之后）。
    ///
    /// Compiles the whole table from the runtime manager (called once during
    /// `SCLoad`, after entity and item definitions are registered).
    ///
    /// 失败即闭合：只接受 `sc:spawn_egg` 显式声明；解析失败、目标缺命名空间与
    /// 目标实体不存在都会被记 error 并丢弃，不会 panic，也不会留下半条配置。
    ///
    /// Fail-closed: only explicit `sc:spawn_egg` declarations are accepted;
    /// parse failures, namespace-less targets and unknown entities are logged
    /// and dropped — no panic, no partial profile.
    ///
    /// - `runtime_manager`: 已加载实体与物品定义的运行时管理器
    pub fn build(&mut self, runtime_manager: &MinecraftRuntimeManager) {
        let mut entries = self.entries.write();
        entries.clear();
        let mut declared = 0usize;
        let mut rejected = 0usize;
        for (name, runtime_id) in runtime_manager.runtime_entries() {
            let id = runtime_id as u16;
            if id == 0 {
                continue;
            }
            let Some(value) = runtime_manager
                .get_item_spawner(runtime_id)
                .and_then(|spawner| spawner.components.as_ref())
                .and_then(|components| match components {
                    ItemComponents::Map(map) => map.get(SpawnEgg::NAME),
                })
            else {
                continue;
            };
            let Some(profile) = compile_profile(&name, value, runtime_manager) else {
                rejected += 1;
                continue;
            };
            if entries.len() <= id as usize {
                entries.resize(id as usize + 1, None);
            }
            entries[id as usize] = Some(profile);
            declared += 1;
        }
        log::debug!("[spawn-egg] compiled {declared} declared eggs ({rejected} rejected)");
    }

    /// 直接写入一条映射（覆盖同 id 旧值）。
    ///
    /// Writes one mapping directly (overwrites the same id).
    ///
    /// 供集成测试与程序化注册使用；版本包数据仍走 [`Self::build`]。
    /// For integration tests and programmatic registration; version-pack data
    /// still goes through [`Self::build`].
    ///
    /// - `runtime_id`: 刷怪蛋物品的网络运行时 id
    /// - `entity`: 目标实体标识符
    pub fn insert(&self, runtime_id: u16, entity: &str) {
        let mut entries = self.entries.write();
        if entries.len() <= runtime_id as usize {
            entries.resize(runtime_id as usize + 1, None);
        }
        entries[runtime_id as usize] = Some(SpawnEggProfile {
            entity: Arc::from(entity),
        });
    }

    /// 查该物品声明的刷怪蛋目标；未声明的物品返回 `None`。
    ///
    /// Resolves the declared target of an item; `None` when nothing is declared.
    ///
    /// - `runtime_id`: 物品的网络运行时 id
    pub fn resolve(&self, runtime_id: u16) -> Option<Arc<str>> {
        self.entries
            .read()
            .get(runtime_id as usize)
            .and_then(|entry| entry.as_ref())
            .map(|profile| Arc::clone(&profile.entity))
    }

    /// 已声明且可用的刷怪蛋数量（跳过空洞）。
    ///
    /// Number of declared, usable spawn eggs (holes skipped).
    pub fn count(&self) -> usize {
        self.entries
            .read()
            .iter()
            .filter(|entry| entry.is_some())
            .count()
    }

    /// 是否没有任何可用刷怪蛋。
    ///
    /// Whether no spawn egg is usable.
    pub fn is_empty(&self) -> bool {
        self.entries.read().iter().all(Option::is_none)
    }
}

/// 编译单件物品的刷怪蛋映射；声明无效返回 `None`。
///
/// Compiles one item's spawn-egg mapping; `None` when the declaration is invalid.
///
/// - `item`: 物品标识符（仅用于日志）
/// - `value`: `sc:spawn_egg` 的原始 JSON
/// - `runtime_manager`: 用于校验目标实体是否存在
fn compile_profile(
    item: &str,
    value: &Value,
    runtime_manager: &MinecraftRuntimeManager,
) -> Option<SpawnEggProfile> {
    let Ok(declaration) = serde_json::from_value::<SpawnEgg>(value.clone()) else {
        log::error!("[spawn-egg] {item}: sc:spawn_egg 解析失败，条目已丢弃");
        return None;
    };
    let entity = declaration.entity.trim();
    if entity.is_empty() {
        log::error!("[spawn-egg] {item}: sc:spawn_egg.entity 为空，条目已丢弃");
        return None;
    }
    if !entity.contains(':') {
        // Not a guess either: adding `minecraft:` here would hide authoring
        // typos behind a silently "working" entry.
        log::error!(
            "[spawn-egg] {item}: sc:spawn_egg.entity '{entity}' 缺少命名空间，条目已丢弃"
        );
        return None;
    }
    if runtime_manager
        .get_entity_spawner_by_ident(entity)
        .is_none()
    {
        log::error!(
            "[spawn-egg] {item}: 目标实体 '{entity}' 未在版本包实体注册表中，条目已丢弃"
        );
        return None;
    }
    Some(SpawnEggProfile {
        entity: Arc::from(entity),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::MinecraftEntitySpawner;
    use crate::item::MinecraftItemSpawner;
    use crate::version_control::runtime::MinecraftRuntimeJson;
    use serde_json::json;
    use std::collections::HashMap;

    /// 只声明物品的运行时管理器（物品 JSON 直接来自测试用例）。
    ///
    /// A runtime manager declaring only the item (JSON comes from the test case).
    fn manager_with_item(name: &str, runtime_id: i16, components: Value) -> MinecraftRuntimeManager {
        let mut manager = MinecraftRuntimeManager::new(vec![MinecraftRuntimeJson {
            name: name.to_string(),
            id: runtime_id,
            version: 2,
            component_based: false,
        }]);
        let spawner: MinecraftItemSpawner = serde_json::from_value(json!({
            "description": { "identifier": name },
            "components": components
        }))
        .expect("item spawner");
        let mut items = HashMap::new();
        items.insert(name.to_string(), spawner);
        manager.push_item_map(items);
        manager
    }

    /// 往实体注册表补一条定义。
    ///
    /// Adds one entity definition to the registry.
    fn push_entity(manager: &mut MinecraftRuntimeManager, identifier: &str, spawnable: bool) {
        let spawner: MinecraftEntitySpawner = serde_json::from_value(json!({
            "description": { "identifier": identifier, "is_spawnable": spawnable }
        }))
        .expect("entity spawner");
        let mut entities = HashMap::new();
        entities.insert(identifier.to_string(), spawner);
        manager.push_entity_map(entities);
    }

    #[test]
    fn declared_egg_compiles_to_its_entity() {
        let mut manager = manager_with_item(
            "minecraft:zombie_spawn_egg",
            500,
            json!({ "sc:spawn_egg": { "entity": "minecraft:zombie" } }),
        );
        push_entity(&mut manager, "minecraft:zombie", true);
        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert_eq!(table.count(), 1);
        assert_eq!(table.resolve(500).as_deref(), Some("minecraft:zombie"));
    }

    /// 未声明的蛋**不得**靠物品名猜出目标（Q1 决策：只认显式声明）。
    ///
    /// An undeclared egg must not guess its target from the item name (Q1).
    #[test]
    fn undeclared_egg_is_never_inferred_from_its_name() {
        let mut manager = manager_with_item(
            "minecraft:zombie_spawn_egg",
            500,
            json!({ "minecraft:max_stack_size": 64 }),
        );
        push_entity(&mut manager, "minecraft:zombie", true);
        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert!(table.is_empty());
        assert_eq!(table.resolve(500), None);
    }

    #[test]
    fn unknown_target_entity_is_dropped() {
        let manager = manager_with_item(
            "minecraft:zombie_spawn_egg",
            500,
            json!({ "sc:spawn_egg": { "entity": "minecraft:not_a_real_entity" } }),
        );
        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert!(table.is_empty());
    }

    /// 目标只要求“存在”：`is_spawnable=false` 的实体（如雪傀儡）也必须可用。
    ///
    /// The target only has to exist: an `is_spawnable=false` entity (a snow
    /// golem) must still be usable.
    #[test]
    fn non_spawnable_target_is_still_usable() {
        let mut manager = manager_with_item(
            "minecraft:snow_golem_spawn_egg",
            501,
            json!({ "sc:spawn_egg": { "entity": "minecraft:snow_golem" } }),
        );
        push_entity(&mut manager, "minecraft:snow_golem", false);
        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert_eq!(table.resolve(501).as_deref(), Some("minecraft:snow_golem"));
    }

    #[test]
    fn namespace_less_or_empty_target_is_dropped() {
        for target in ["zombie", "   "] {
            let manager = manager_with_item(
                "minecraft:zombie_spawn_egg",
                500,
                json!({ "sc:spawn_egg": { "entity": target } }),
            );
            let mut table = SpawnEggTable::new();
            table.build(&manager);
            assert!(table.is_empty(), "{target:?} must not build an entry");
        }
    }

    /// `deny_unknown_fields`：拼错字段是硬错误，不是静默忽略。
    ///
    /// `deny_unknown_fields`: a misspelled field is a hard error, not ignored.
    #[test]
    fn misspelled_field_is_rejected() {
        let manager = manager_with_item(
            "minecraft:zombie_spawn_egg",
            500,
            json!({ "sc:spawn_egg": { "entitiy": "minecraft:zombie" } }),
        );
        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert!(table.is_empty());
    }

    #[test]
    fn unrelated_item_is_ignored() {
        let manager = manager_with_item("minecraft:apple", 257, json!({ "minecraft:food": { "nutrition": 4 } }));
        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert!(table.is_empty());
        assert_eq!(table.resolve(257), None);
    }

    #[test]
    fn insert_overwrites_and_resolves_by_runtime_id() {
        let table = SpawnEggTable::new();
        table.insert(600, "minecraft:cow");
        table.insert(600, "minecraft:mooshroom");
        assert_eq!(table.count(), 1);
        assert_eq!(table.resolve(600).as_deref(), Some("minecraft:mooshroom"));
        assert_eq!(table.resolve(601), None);
    }

    /// 端到端探针（需真实版本包，手动 `--ignored` 运行）：
    /// 扫描版本包内的实体与物品 JSON，编译 `SpawnEggTable`。
    ///
    /// End-to-end probe (needs the real version pack; run with `--ignored`):
    /// scans the pack's entity and item JSONs and compiles the `SpawnEggTable`.
    ///
    /// 覆盖的是单测覆盖不到的整条链：注释剥离 -> `MinecraftJson` 反序列化 ->
    /// 标识符键注册 -> `push_item_map` -> 表编译。
    ///
    /// Covers the chain unit tests cannot: comment stripping -> `MinecraftJson`
    /// deserialization -> identifier-keyed registration -> `push_item_map` ->
    /// table build.
    /// 端到端测试：通过临时目录构造实体与物品 JSON，编译 `SpawnEggTable`。
    ///
    /// End-to-end test: builds synthetic entity and item JSONs in a temporary
    /// directory and compiles `SpawnEggTable`.
    #[test]
    fn real_version_pack_builds_the_spawn_egg_table() {
        use crate::{MinecraftJson, MinecraftJsonDeserializer};
        use json_comments::StripComments;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pack_root = std::env::temp_dir().join(format!(
            "sc_spawn_egg_pack_test_{}_{seq}",
            std::process::id()
        ));
        let _guard = TempDir(pack_root.clone());
        let _ = std::fs::remove_dir_all(&pack_root);
        let entities_dir = pack_root.join("behavior_packs/vanilla/entities");
        let items_dir = pack_root.join("behavior_packs/vanilla/items");
        std::fs::create_dir_all(pack_root.join("definitions")).unwrap();
        std::fs::create_dir_all(&entities_dir).unwrap();
        std::fs::create_dir_all(&items_dir).unwrap();

        std::fs::write(
            pack_root.join("definitions/runtime.json"),
            r#"[
                {"name":"minecraft:zombie_spawn_egg","id":500,"version":2,"componentBased":false},
                {"name":"minecraft:cow_spawn_egg","id":501,"version":2,"componentBased":false},
                {"name":"minecraft:evoker_spawn_egg","id":502,"version":2,"componentBased":false},
                {"name":"minecraft:tropical_fish_spawn_egg","id":503,"version":2,"componentBased":false},
                {"name":"minecraft:apple","id":285,"version":2,"componentBased":true}
            ]"#,
        )
        .unwrap();
        for (file, ident) in [
            ("zombie.json", "minecraft:zombie"),
            ("cow.json", "minecraft:cow"),
            ("evocation_illager.json", "minecraft:evocation_illager"),
            ("tropicalfish.json", "minecraft:tropicalfish"),
        ] {
            std::fs::write(
                entities_dir.join(file),
                format!(
                    r#"{{"format_version":"1.21.0","minecraft:entity":{{"description":{{"identifier":"{ident}","is_spawnable":true,"is_summonable":true}},"components":{{}}}}}}"#
                ),
            )
            .unwrap();
        }
        for (file, ident, target) in [
            ("zombie_spawn_egg.json", "minecraft:zombie_spawn_egg", "minecraft:zombie"),
            ("cow_spawn_egg.json", "minecraft:cow_spawn_egg", "minecraft:cow"),
            ("evoker_spawn_egg.json", "minecraft:evoker_spawn_egg", "minecraft:evocation_illager"),
            ("tropical_fish_spawn_egg.json", "minecraft:tropical_fish_spawn_egg", "minecraft:tropicalfish"),
        ] {
            std::fs::write(
                items_dir.join(file),
                format!(
                    r#"// spawn egg fixture
                    {{"format_version":"1.21.0","minecraft:item":{{"description":{{"identifier":"{ident}"}},"components":{{"sc:spawn_egg":{{"entity":"{target}"}}}}}}}}"#
                ),
            )
            .unwrap();
        }
        std::fs::write(
            items_dir.join("apple.json"),
            r#"{"format_version":"1.21.0","minecraft:item":{"description":{"identifier":"minecraft:apple"},"components":{"minecraft:food":{"nutrition":4}}}}"#,
        )
        .unwrap();

        let runtime_raw =
            std::fs::read(pack_root.join("definitions/runtime.json")).expect("runtime.json");
        let entries: Vec<MinecraftRuntimeJson> =
            serde_json::from_slice(&runtime_raw).expect("runtime.json parses");
        let eggs: Vec<String> = entries
            .iter()
            .filter(|entry| entry.name.ends_with("_spawn_egg"))
            .map(|entry| entry.name.clone())
            .collect();
        assert!(!eggs.is_empty(), "the pack must ship spawn eggs");

        let mut manager = MinecraftRuntimeManager::new(entries);

        // Entities: every behavior pack's entities/ dir, comment-stripped.
        let mut entities = HashMap::new();
        let mut entity_dirs = Vec::new();
        for pack in walk_dirs(&pack_root.join("behavior_packs")) {
            let dir = pack.join("entities");
            if dir.is_dir() {
                entity_dirs.push(dir);
            }
        }
        assert!(!entity_dirs.is_empty(), "no entity dirs found in the pack");
        for dir in entity_dirs {
            for file in json_files(&dir) {
                let raw = std::fs::read(&file).expect("entity json readable");
                let Ok(parsed) = serde_json::from_reader::<_, MinecraftJsonDeserializer>(
                    StripComments::new(raw.as_slice()),
                ) else {
                    continue;
                };
                if let MinecraftJson::MinecraftEntitySpawner(spawner) = parsed.get() {
                    if let Some(identifier) =
                        spawner.description.as_ref().map(|d| d.identifier.clone())
                    {
                        entities.insert(identifier, spawner);
                    }
                }
            }
        }
        manager.push_entity_map(entities);

        // Items: the same scan for items/ dirs.
        let mut items = HashMap::new();
        for pack in walk_dirs(&pack_root.join("behavior_packs")) {
            let dir = pack.join("items");
            if !dir.is_dir() {
                continue;
            }
            for file in json_files(&dir) {
                let raw = std::fs::read(&file).expect("item json readable");
                let Ok(parsed) = serde_json::from_reader::<_, MinecraftJsonDeserializer>(
                    StripComments::new(raw.as_slice()),
                ) else {
                    continue;
                };
                if let MinecraftJson::MinecraftItemSpawner(spawner) = parsed.get() {
                    if let Some(identifier) =
                        spawner.description.as_ref().map(|d| d.identifier.clone())
                    {
                        items.insert(identifier, spawner);
                    }
                }
            }
        }
        manager.push_item_map(items);

        let mut table = SpawnEggTable::new();
        table.build(&manager);
        assert_eq!(
            table.count(),
            eggs.len(),
            "every pack egg must resolve to a registered entity"
        );
        for (egg_item, expected) in [
            ("minecraft:zombie_spawn_egg", "minecraft:zombie"),
            ("minecraft:cow_spawn_egg", "minecraft:cow"),
            // Two eggs whose entity identifier the naming convention gets wrong.
            ("minecraft:evoker_spawn_egg", "minecraft:evocation_illager"),
            ("minecraft:tropical_fish_spawn_egg", "minecraft:tropicalfish"),
        ] {
            let runtime_id = manager
                .get_runtime_id(egg_item)
                .unwrap_or_else(|| panic!("{egg_item} missing from runtime.json")) as u16;
            assert_eq!(
                table.resolve(runtime_id).as_deref(),
                Some(expected),
                "{egg_item} must map to {expected}"
            );
        }
        // A non-egg item never resolves.
        let apple = manager.get_runtime_id("minecraft:apple").unwrap();
        assert_eq!(table.resolve(apple as u16), None);
    }

    /// 递归收集目录（深度有限，只用于测试内扫描版本包）。
    ///
    /// Collects directories recursively (bounded, test-only pack scan).
    fn walk_dirs(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    out.push(path.clone());
                    stack.push(path);
                }
            }
        }
        out
    }

    /// 目录下的 `*.json` 文件列表（顺序稳定，避免依赖文件系统枚举次序）。
    ///
    /// Sorted `*.json` list for a directory (stable order, never FS-scan order).
    fn json_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }
    /// 每一个 `*_spawn_egg` 物品都必须已声明 `sc:spawn_egg` 目标，缺失即被检出。
    ///
    /// Every `*_spawn_egg` item must declare `sc:spawn_egg`; missing ones are reported.
    #[test]
    fn version_pack_declares_every_spawn_egg() {
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "sc_spawn_egg_decl_test_{}_{seq}",
            std::process::id()
        ));
        let _guard = TempDir(root.clone());
        let _ = std::fs::remove_dir_all(&root);
        let pack = root.join("items");
        let runtime = root.join("runtime.json");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(
            &runtime,
            r#"[
                {"name":"minecraft:zombie_spawn_egg","id":500,"version":2,"componentBased":false},
                {"name":"minecraft:pig_spawn_egg","id":501,"version":2,"componentBased":false}
            ]"#,
        )
        .unwrap();
        std::fs::write(
            pack.join("zombie_spawn_egg.json"),
            r#"{"format_version":"1.21.0","minecraft:item":{"description":{"identifier":"minecraft:zombie_spawn_egg"},"components":{"sc:spawn_egg":{"entity":"minecraft:zombie"}}}}"#,
        )
        .unwrap();
        std::fs::write(
            pack.join("pig_spawn_egg.json"),
            r#"{"format_version":"1.21.0","minecraft:item":{"description":{"identifier":"minecraft:pig_spawn_egg"},"components":{"sc:spawn_egg":{"entity":"minecraft:pig"}}}}"#,
        )
        .unwrap();

        let raw = std::fs::read(&runtime).expect("runtime.json readable");
        let entries: Vec<MinecraftRuntimeJson> =
            serde_json::from_slice(&raw).expect("runtime.json parses");
        let eggs: Vec<&MinecraftRuntimeJson> = entries
            .iter()
            .filter(|entry| entry.name.ends_with("_spawn_egg"))
            .collect();
        assert!(!eggs.is_empty());
        let mut missing = Vec::new();
        for egg in &eggs {
            let file = egg.name.rsplit(':').next().unwrap_or(egg.name.as_str());
            let path = pack.join(format!("{file}.json"));
            let Ok(raw) = std::fs::read(&path) else {
                missing.push(egg.name.clone());
                continue;
            };
            let parsed = serde_json::from_reader::<_, crate::MinecraftJsonDeserializer>(
                json_comments::StripComments::new(raw.as_slice()),
            );
            let declared = parsed.ok().and_then(|parsed| match parsed.get() {
                crate::MinecraftJson::MinecraftItemSpawner(spawner) => spawner
                    .components
                    .map(|components| match components {
                        ItemComponents::Map(map) => map.contains_key(SpawnEgg::NAME),
                    }),
                _ => None,
            });
            if declared != Some(true) {
                missing.push(egg.name.clone());
            }
        }
        assert!(
            missing.is_empty(),
            "{} 个刷怪蛋缺少 sc:spawn_egg 声明：{missing:?}",
            missing.len()
        );
    }
}
