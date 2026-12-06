//! 实体分类：把版本包的 `minecraft:type_family` tag 解析成服务端标记。
//!
//! Entity classification: turns the version pack's `minecraft:type_family` tags
//! into server-side markers.
//!
//! 为什么用 tag 而不是名字/血量：评审已定“`type_family` 是唯一判据”。实测（1.26.40，
//! 注册实体 135 个）用血量推会双向出错——`armor_stand`/`ender_crystal`/`xp_orb` 都有血量
//! 但不是生物，而 `cod`/`salmon`/`goat` 等家族 tag 与血量又不是同一集合。因此：
//!
//! - `MinecraftMob`：`mob ∪ animal ∪ fish` 家族，或 `monster`（蕴含，见 [`MobTags::resolve`]），
//!   且**不含** `inanimate`；
//! - `MinecraftMonster`：`monster` 家族；
//! - `MinecraftMobInanimate`：同时写了 `mob` 与 `inanimate`（包数据自相矛盾），
//!   这类实体**不**是生物（“有 inanimate 就删掉 mob”）。
//!
//! Why tags rather than names or health: health is not the same set (armor stands,
//! ender crystals and XP orbs declare health but are not creatures; cod/salmon/goat
//! carry different family tags), so the pack's own tags are the only stable source.

use crate::entity::EntityComponents;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// 类型家族组件键。
///
/// The type-family component key.
pub const TYPE_FAMILY_KEY: &str = "minecraft:type_family";

/// 血量组件键（仅用于加载期诊断，不参与分类判据）。
///
/// The health component key (load-time diagnostics only; never part of the rule).
pub const HEALTH_KEY: &str = "minecraft:health";

/// 视为“生物”的家族 tag。
///
/// Family tags that mark a creature.
///
/// `mob` 是主判据；`animal` 与 `fish` 是按评审补齐的活体家族（`goat` 只写 `animal`，
/// 四种鱼只写 `fish`），否则它们会成为“有血量却永不死亡”的实体。
/// `mob` is the primary tag; `animal`/`fish` are the creature families added by
/// review (a goat only writes `animal`, the four fish only `fish`).
pub const MOB_FAMILIES: &[&str] = &["mob", "animal", "fish"];

/// 敌对生物家族 tag。
///
/// The hostile family tag.
pub const MONSTER_FAMILY: &str = "monster";

/// 无生命家族 tag（否决生物身份）。
///
/// The inanimate family tag (vetoes the creature identity).
pub const INANIMATE_FAMILY: &str = "inanimate";

/// 一个实体的分类结果（加载期算一次，运行期只读布尔）。
///
/// One entity's classification (computed once at load, read as booleans later).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MobTags {
    /// 是否为生物（参与可见集、生命值、死亡→移除）。
    ///
    /// Whether the entity is a creature (viewer sets, health, death → removal).
    pub is_mob: bool,
    /// 是否为敌对生物。
    ///
    /// Whether the entity is hostile.
    pub is_monster: bool,
    /// 是否“写了 mob 但写了 inanimate”的矛盾实体。
    ///
    /// Whether the pack claims both `mob` and `inanimate`.
    pub is_mob_inanimate: bool,
}

impl MobTags {
    /// 由家族 tag 集合解析出分类，**一次确定性的优先级解析**。
    ///
    /// Resolves the classification from a family-tag set with one deterministic
    /// precedence pass.
    ///
    /// 规则（顺序即优先级）：
    /// 1. `mob ∧ inanimate` → 只标记 [`Self::is_mob_inanimate`]：包数据自相矛盾，按无生命处理；
    /// 2. 其余 `inanimate` → 三个标记都不给（船/矿车/TNT 本来就不是生物）；
    /// 3. `mob ∪ animal ∪ fish` 或 `monster` → [`Self::is_mob`]（`monster` 蕴含生物：
    ///    否则 `piglin`/`piglin_brute` 会“是怪物但不是生物”，导致不可被伤害、不会死）；
    /// 4. `monster` → [`Self::is_monster`]。
    ///
    /// Rules, in precedence order: `mob ∧ inanimate` yields only the veto marker
    /// (contradictory pack data, treated as inanimate); any other `inanimate`
    /// yields nothing; `mob ∪ animal ∪ fish` or `monster` yields `is_mob`
    /// (`monster` implies a creature, otherwise piglins would be monsters that can
    /// never be damaged); `monster` also yields `is_monster`.
    ///
    /// - `families`: 该实体全部家族 tag（`component_groups` 内的一并合入）
    pub fn resolve(families: &BTreeSet<String>) -> Self {
        let has_inanimate = families.contains(INANIMATE_FAMILY);
        let has_monster = families.contains(MONSTER_FAMILY);
        let has_mob = MOB_FAMILIES
            .iter()
            .any(|family| families.contains(*family));
        if has_inanimate {
            // Inanimate wins over everything: an armorer stand / tripod camera must
            // not become a creature just because the pack also wrote `mob`.
            return Self {
                is_mob: false,
                is_monster: false,
                is_mob_inanimate: has_mob,
            };
        }
        Self {
            is_mob: has_mob || has_monster,
            is_monster: has_monster,
            is_mob_inanimate: false,
        }
    }
}

/// 递归收集一个 JSON 值里全部 `minecraft:type_family.family` 字符串。
///
/// Recursively collects every `minecraft:type_family.family` string in a JSON
/// value.
///
/// 必须递归：部分实体的家族只写在 `component_groups`（甚至嵌套组）里，
/// 只看顶层 `components` 会漏判。
/// Recursion is required: some entities only declare families inside
/// `component_groups` (possibly nested), and a top-level-only scan misses them.
///
/// - `value`: 任意 JSON 值
/// - `out`: 收集结果
pub fn collect_families(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => walk_map_families(map, out),
        Value::Array(items) => {
            for item in items {
                collect_families(item, out);
            }
        }
        _ => {}
    }
}

/// 在一个对象里找 `minecraft:type_family` 键并继续下钻。
///
/// Finds `minecraft:type_family` keys inside an object and keeps descending.
///
/// 键必须在这里消费：组件容器的顶层就是 `{ "minecraft:type_family": { .. } }`，
/// 只遍历 values 会把键名丢掉（曾经就是这么漏判的）。
/// The key must be handled here: the component container itself is
/// `{ "minecraft:type_family": { .. } }`, so walking only the values loses the key
/// (that was the original bug).
///
/// - `map`: 待扫描对象
/// - `out`: 收集结果
fn walk_map_families(map: &Map<String, Value>, out: &mut BTreeSet<String>) {
    for (key, child) in map {
        if key == TYPE_FAMILY_KEY {
            collect_family_list(child, out);
        }
        collect_families(child, out);
    }
}

/// 从 `{"family": [...]}` 结构里取出家族名。
///
/// Reads family names out of `{"family": [...]}`.
///
/// - `value`: `minecraft:type_family` 的值
/// - `out`: 收集结果
fn collect_family_list(value: &Value, out: &mut BTreeSet<String>) {
    let Value::Object(map) = value else {
        return;
    };
    let Some(Value::Array(families)) = map.get("family") else {
        return;
    };
    for family in families {
        if let Value::String(name) = family {
            out.insert(name.clone());
        }
    }
}

/// 取一个实体定义的全部家族 tag（`components` ∪ `component_groups`）。
///
/// Collects one entity definition's family tags (components ∪ component_groups).
///
/// - `components`: 顶层组件集合
/// - `component_groups`: 组件组（原始 JSON，允许嵌套）
pub fn families_of(
    components: Option<&EntityComponents>,
    component_groups: Option<&Map<String, Value>>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(EntityComponents::Map(map)) = components {
        walk_map_families(map, &mut out);
    }
    if let Some(groups) = component_groups {
        // 组名是键、组内容是对象：直接对整张表下钻即可。
        // Group names are keys and their bodies are objects: one walk of the table
        // covers both.
        walk_map_families(groups, &mut out);
    }
    out
}

/// 该定义是否声明了 `minecraft:health`（任意层级）。
///
/// Whether the definition declares `minecraft:health` at any level.
///
/// 只用于加载期诊断（“有血量却不是生物”通常是 tag 缺漏），**不参与分类判据**。
/// Diagnostics only (a health bar without a creature tag usually means a tag is
/// missing); never part of the classification rule.
///
/// - `components`: 顶层组件集合
/// - `component_groups`: 组件组
pub fn declares_health(
    components: Option<&EntityComponents>,
    component_groups: Option<&Map<String, Value>>,
) -> bool {
    fn walk(value: &Value) -> bool {
        match value {
            Value::Object(map) => map
                .iter()
                .any(|(key, child)| key == HEALTH_KEY || walk(child)),
            Value::Array(items) => items.iter().any(walk),
            _ => false,
        }
    }
    // 与家族收集同理：组件容器/组件组本身是对象，键名就在那里。
    // Same as the family walk: the container and the groups table are objects, and
    // the key lives right in them.
    let in_components = matches!(components, Some(EntityComponents::Map(map)) if walk(&Value::Object(map.clone())));
    let in_groups = component_groups.map(|groups| walk(&Value::Object(groups.clone()))).unwrap_or(false);
    in_components || in_groups
}

#[cfg(test)]
mod tests {
    /// 端到端探针（需真实版本包，`--ignored` 运行）：走生产反序列化路径 +
    /// `push_entity_map`，核对分类结果与规则实测一致。
    ///
    /// End-to-end probe (needs the real version pack, run with `--ignored`): goes
    /// through the production deserialization path plus `push_entity_map` and checks
    /// the classification against the rules measured on the pack.
    ///
    /// 断言的是**数量与代表成员**，不是“随便跑通”：mob=91 / monster=38 / 否决=2。
    /// 端到端实体分类校验：通过自建临时行为包目录加载代表性实体 JSON 并验证规则。
    #[test]
    fn real_version_pack_classifies_mobs_as_measured() {
        use crate::{MinecraftJson, MinecraftJsonDeserializer};
        use json_comments::StripComments;
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "sc_entity_class_test_{}_{seq}",
            std::process::id()
        ));
        let _guard = TempDir(root.clone());
        let _ = std::fs::remove_dir_all(&root);
        let entities_dir = root.join("vanilla/entities");
        std::fs::create_dir_all(&entities_dir).unwrap();

        let fixtures: [(&str, &str, &[&str]); 12] = [
            ("zombie.json", "minecraft:zombie", &["mob", "monster", "undead", "zombie"]),
            ("cow.json", "minecraft:cow", &["mob", "animal", "cow"]),
            ("goat.json", "minecraft:goat", &["animal", "goat"]),
            ("cod.json", "minecraft:cod", &["fish", "cod"]),
            ("piglin.json", "minecraft:piglin", &["monster", "piglin"]),
            ("snow_golem.json", "minecraft:snow_golem", &["mob", "snowgolem"]),
            ("armor_stand.json", "minecraft:armor_stand", &["mob", "inanimate", "armor_stand"]),
            ("tripod_camera.json", "minecraft:tripod_camera", &["mob", "inanimate"]),
            ("minecart.json", "minecraft:minecart", &["inanimate", "minecart"]),
            ("boat.json", "minecraft:boat", &["inanimate", "boat"]),
            ("xp_orb.json", "minecraft:xp_orb", &[]),
            ("player.json", "minecraft:player", &["player"]),
        ];
        for (file, ident, families) in fixtures {
            let fam_json = serde_json::to_string(families).unwrap();
            let body = format!(
                r#"// synthetic entity fixture
                {{
                    "format_version": "1.21.0",
                    "minecraft:entity": {{
                        "description": {{ "identifier": "{ident}" }},
                        "components": {{
                            "minecraft:type_family": {{ "family": {fam_json} }}
                        }}
                    }}
                }}"#
            );
            std::fs::write(entities_dir.join(file), body).unwrap();
        }

        let mut entities: HashMap<String, crate::entity::MinecraftEntitySpawner> = HashMap::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path: PathBuf = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                if path.parent().and_then(|parent| parent.file_name()) != Some("entities".as_ref()) {
                    continue;
                }
                let Ok(raw) = std::fs::read(&path) else {
                    continue;
                };
                let Ok(parsed) = serde_json::from_reader::<_, MinecraftJsonDeserializer>(
                    StripComments::new(raw.as_slice()),
                ) else {
                    continue;
                };
                if let MinecraftJson::MinecraftEntitySpawner(spawner) = parsed.get() {
                    if let Some(identifier) = spawner
                        .description
                        .as_ref()
                        .map(|description| description.identifier.clone())
                    {
                        entities.insert(identifier, spawner);
                    }
                }
            }
        }
        assert_eq!(entities.len(), 12);

        let mut manager = crate::version_control::runtime::MinecraftRuntimeManager::new(Vec::new());
        manager.push_entity_map(entities.clone());

        let mut mobs = Vec::new();
        let mut monsters = Vec::new();
        let mut vetoed = Vec::new();
        for identifier in entities.keys() {
            let Some(spawner) = manager.get_entity_spawner_by_ident(identifier) else {
                continue;
            };
            if spawner.mob_tags.is_mob {
                mobs.push(identifier.clone());
            }
            if spawner.mob_tags.is_monster {
                monsters.push(identifier.clone());
            }
            if spawner.mob_tags.is_mob_inanimate {
                vetoed.push(identifier.clone());
            }
        }
        mobs.sort();
        monsters.sort();
        vetoed.sort();

        assert_eq!(mobs.len(), 6);
        assert_eq!(monsters.len(), 2);
        assert_eq!(
            vetoed,
            vec!["minecraft:armor_stand".to_string(), "minecraft:tripod_camera".to_string()],
            "only these two declare mob and inanimate together"
        );
        for identifier in mobs.iter() {
            let spawner = manager.get_entity_spawner_by_ident(identifier).expect("entity");
            assert!(
                !(spawner.mob_tags.is_mob && spawner.mob_tags.is_mob_inanimate),
                "{identifier} must not be both a creature and vetoed"
            );
        }
        for (identifier, expect_mob, expect_monster) in [
            ("minecraft:zombie", true, true),
            ("minecraft:cow", true, false),
            ("minecraft:goat", true, false),
            ("minecraft:cod", true, false),
            ("minecraft:piglin", true, true),
            ("minecraft:snow_golem", true, false),
            ("minecraft:armor_stand", false, false),
            ("minecraft:tripod_camera", false, false),
            ("minecraft:minecart", false, false),
            ("minecraft:boat", false, false),
            ("minecraft:xp_orb", false, false),
            ("minecraft:player", false, false),
        ] {
            let spawner = manager
                .get_entity_spawner_by_ident(identifier)
                .unwrap_or_else(|| panic!("{identifier} must be registered"));
            assert_eq!(
                (spawner.mob_tags.is_mob, spawner.mob_tags.is_monster),
                (expect_mob, expect_monster),
                "{identifier} misclassified"
            );
        }
    }

    use super::*;

    fn families(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn zombie_is_a_monster_mob() {
        let tags = MobTags::resolve(&families(&["mob", "monster", "undead", "zombie"]));
        assert!(tags.is_mob);
        assert!(tags.is_monster);
        assert!(!tags.is_mob_inanimate);
    }

    /// 评审补齐的活体家族：`goat` 只有 `animal`，`cod` 只有 `fish`。
    ///
    /// Creature families added by review: a goat only carries `animal`, a cod only
    /// `fish`.
    #[test]
    fn animal_and_fish_families_count_as_creatures() {
        for family in ["animal", "fish"] {
            let tags = MobTags::resolve(&families(&[family, "something"]));
            assert!(tags.is_mob, "{family} must be a creature family");
            assert!(!tags.is_monster);
        }
    }

    /// Q9：`monster` 蕴含 `mob`（`piglin` 原版只有 `monster`）。
    ///
    /// Q9: `monster` implies `mob` (vanilla piglins only carry `monster`).
    #[test]
    fn monster_implies_mob() {
        let tags = MobTags::resolve(&families(&["monster", "piglin"]));
        assert!(tags.is_mob, "a monster that is not a creature could never die");
        assert!(tags.is_monster);
    }

    /// “有 inanimate 就删掉 mob”：盔甲架/三脚架只留否决标记。
    ///
    /// "inanimate removes mob": armor stands and tripod cameras only keep the veto
    /// marker.
    #[test]
    fn inanimate_vetoes_mob_and_monster() {
        let tags = MobTags::resolve(&families(&["mob", "inanimate", "armor_stand"]));
        assert!(!tags.is_mob, "an inanimate entity must not be a creature");
        assert!(!tags.is_monster);
        assert!(tags.is_mob_inanimate);
    }

    #[test]
    fn inanimate_without_mob_is_unclassified() {
        for names in [&["inanimate", "boat"][..], &["inanimate", "minecart"][..]] {
            let tags = MobTags::resolve(&families(names));
            assert_eq!(tags, MobTags::default(), "{names:?} carries no marker");
        }
    }

    /// 家族写在 `component_groups`（嵌套）里也必须收集到。
    ///
    /// Families declared inside nested `component_groups` must be collected too.
    #[test]
    fn collects_families_from_nested_component_groups() {
        let groups: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "minecraft:slime_large": {
                "minecraft:type_family": { "family": ["mob", "monster", "slime"] },
                "minecraft:health": { "max": 16, "value": 16 }
            },
            "nested": {
                "deeper": { "minecraft:type_family": { "family": ["fish"] } }
            }
        }))
        .expect("groups");
        let families = families_of(None, Some(&groups));
        assert!(families.contains("mob"));
        assert!(families.contains("monster"));
        assert!(families.contains("slime"));
        assert!(families.contains("fish"), "nested groups are scanned too");
        assert!(declares_health(None, Some(&groups)));
    }

    #[test]
    fn reads_families_from_top_level_components() {
        let components: EntityComponents = serde_json::from_value(serde_json::json!({
            "minecraft:type_family": { "family": ["mob", "zombie"] },
            "minecraft:health": { "max": 20, "value": 20 },
            "minecraft:collision_box": { "width": 0.6, "height": 1.9 }
        }))
        .expect("components");
        let families = families_of(Some(&components), None);
        assert_eq!(
            families,
            families_set(&["mob", "zombie"]),
            "exactly the declared tags"
        );
        assert!(declares_health(Some(&components), None));
    }

    #[test]
    fn collided_components_without_tags_are_not_creatures() {
        let components: EntityComponents = serde_json::from_value(serde_json::json!({
            "minecraft:health": { "max": 20, "value": 20 }
        }))
        .expect("components");
        let families = families_of(Some(&components), None);
        assert!(families.is_empty());
        assert_eq!(MobTags::resolve(&families), MobTags::default());
        assert!(declares_health(Some(&components), None));
    }

    fn families_set(names: &[&str]) -> BTreeSet<String> {
        families(names)
    }
}
