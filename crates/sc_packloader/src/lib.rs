//! Minecraft Bedrock 资源包加载器（版本包、资源包、行为包）。
//!
//! Minecraft Bedrock resource pack loader (version packs, resource packs, behavior packs).

use crate::definitions::biome::manager::MinecraftBiomeManager;
use crate::definitions::biome::MinecraftBiomeSpawner;
use crate::entity::MinecraftEntitySpawner;
use crate::item::MinecraftItemSpawner;
use crate::pack::pack_manager::ResourcePackManager;
use crate::pack_loader::zipped_loader::ResourcePackZippedLoader;
use crate::pack_loader::PackLoaderTrait;
use crate::version_control::loader::{VersionPackLoadMode, VersionPackLoader};
use crate::version_control::manager::{resolve_pack_plan, ProtocolPackView, VersionPackCatalog};
use crate::version_control::runtime::MinecraftRuntimeManager;
use crate::version_control::SCVersionPack;
use chrono::Local;
use definitions::attribute::DefaultEntityAttributes;
use log::{error, info, trace, warn};
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::params::resource::ResMut;
use sc_ecs::world::World;
use sc_error::{ScError, ScSite, capture_site};
use sc_log::{t, t_log};
use sc_utils::game::structs::server_properties::{ServerProperties, VersionPacksConfig};
use sc_utils::schedule::SCPreLoad;
use serde::Deserialize;
use std::borrow::Cow;
use std::env;
use std::error::Error;
use std::fmt::{Display, Formatter};

pub mod block;
pub mod definitions;
pub mod entity;
pub mod ident;
pub mod item;
pub mod loot_tables;
pub mod macros;

pub mod pack;
pub mod pack_loader;
pub mod recipe_source;
pub mod types;
pub mod version_control;

types_export![
    MinecraftJsonDeserializer,
    MinecraftJson,
    MinecraftEntitySpawner = "minecraft:entity",
    MinecraftItemSpawner = "minecraft:item",
    MinecraftBiomeSpawner = "minecraft:biome",
];

/// 资源包加载器错误类型。
///
/// Error type for the pack loader.
#[derive(Debug, ScError)]
pub enum PackLoaderError {
    /// 所需的版本包缺失。
    ///
    /// The required version pack is missing.
    #[sc_error(code = "packloader.version_pack_not_found")]
    VersionPackNotFound {
        /// 缺失的包名。
        ///
        /// Name of the missing pack.
        name: Cow<'static, str>,
        /// 说明错误原因的英文详情。
        ///
        /// English detail explaining the cause.
        detail: String,
        /// 错误构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
}

impl PackLoaderError {
    /// 构造“版本包缺失”错误，并捕获调用位置。
    ///
    /// Builds a missing-version-pack error, capturing the call site.
    ///
    /// - `name`: 缺失的版本包名称
    #[track_caller]
    pub fn version_pack_not_found(name: Cow<'static, str>) -> Self {
        let detail = format!("version pack '{name}' not found");
        Self::VersionPackNotFound {
            name,
            detail,
            site: capture_site(),
        }
    }
}

impl Display for PackLoaderError {
    /// 以 `[错误码] 详情 (at 位置)` 的格式格式化错误。
    ///
    /// Formats the error as `[code] detail (at site)`.
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VersionPackNotFound { detail, site, .. } => {
                write!(f, "[packloader.version_pack_not_found] {detail} (at {site})")
            }
        }
    }
}

impl Error for PackLoaderError {}

/// 资源包加载器插件：在预加载阶段注册版本包与资源包加载系统。
///
/// Pack loader plugin: registers version-pack and resource-pack loading
/// systems at the pre-load stage.
pub struct SCPackLoaderPlugin;

impl Plugin for SCPackLoaderPlugin {
    /// 向应用注册加载系统（运行于预加载调度点）。
    ///
    /// Registers the loading systems on the app (at the pre-load schedule).
    fn build(&self, app: &App) {
        app.add_systems(SCPreLoad, (load_version, load_pack));
    }
}

/// 将单个 [`SCVersionPack`] 的生物群系与运行时注册表提取出来；`collect_recipes` 为 true
/// 时同时收集 `recipes/` 文件供配方编译器消费（主包消费、辅包跳过）。
fn extract_biomes_and_runtime(
    pack: &mut SCVersionPack,
    collect_recipes: bool,
) -> Result<
    (
        MinecraftBiomeManager,
        usize,
        MinecraftRuntimeManager,
        Vec<crate::recipe_source::RecipeSourceFile>,
        Vec<crate::recipe_source::RecipeSourceError>,
    ),
    String,
> {
    let biomes = pack.take_biomes();
    let biomes_len = biomes.len();
    let mut biome_manager = MinecraftBiomeManager::from_vec(biomes);
    biome_manager.set_biome_ids(pack.take_biome_ids());
    biome_manager.build_nbt();

    let mut behavior_packs = pack.take_behavior_packs();
    behavior_packs.sort_by_key(|(version_a, _)| *version_a);

    let mut recipe_files = Vec::new();
    let mut recipe_errors = Vec::new();
    if collect_recipes {
        let recipe_budgets = crate::recipe_source::RecipeSourceBudgets::default();
        for (order, (_, bp)) in behavior_packs.iter().enumerate() {
            let (mut files, mut errors) =
                crate::recipe_source::read_recipes_from_resource_pack(bp, order, &recipe_budgets);
            recipe_files.append(&mut files);
            recipe_errors.append(&mut errors);
        }
    }

    let mut runtime_manager = MinecraftRuntimeManager::new(pack.take_runtime_id());
    for (version, bp) in behavior_packs {
        trace!("PackLoader >> Version Pack >> Game Version: {}", version);
        runtime_manager.push_item_map(bp.items);
        runtime_manager.push_entity_map(bp.entities);
    }

    let entity_identifiers_dat = pack.take_entity_identifiers();
    runtime_manager
        .load_entity_identifiers(entity_identifiers_dat)
        .map_err(|e| format!("entity_identifiers decode failed: {e}"))?;

    if let Some(creative_items_json) = pack.take_creative_items() {
        runtime_manager.load_creative_items(creative_items_json);
    }

    Ok((
        biome_manager,
        biomes_len,
        runtime_manager,
        recipe_files,
        recipe_errors,
    ))
}

/// 加载版本包：扫描目录并按 `[version_packs]` 选定主包与多协议辅包。
///
/// Loads version packs: scans manifests, resolves primary and optional auxiliary
/// protocol packs from `[version_packs]` config, and builds `VersionPackCatalog`.
fn load_version(world: World) {
    let start = Local::now().timestamp_millis();
    let vp_config = world
        .get_resource::<ServerProperties>()
        .map(|props| props.version_packs.clone())
        .unwrap_or_else(VersionPacksConfig::default);

    let pack_root = {
        let configured = std::path::PathBuf::from(&vp_config.directory);
        if configured.is_absolute() {
            configured
        } else {
            let Ok(mut current_dir) = env::current_dir() else {
                error!("{}", t_log!("console.pack.cwd_fail"));
                return;
            };
            current_dir.push(configured);
            current_dir
        }
    };

    let loader = VersionPackLoader::new(pack_root);
    let discovered = loader.scan_manifests();
    let end = Local::now().timestamp_millis();
    info!(
        "{}",
        t_log!(
            "console.version_pack",
            count = discovered.len(),
            ms = end - start
        )
    );

    if discovered.is_empty() {
        error!("{}", t!("console.version_pack.not_found"));
        return;
    }

    let plan = match resolve_pack_plan(&discovered, &vp_config) {
        Ok(plan) => plan,
        Err(err) => {
            error!("VersionPack selection error: {err}");
            return;
        }
    };
    for warning in &plan.warnings {
        warn!("VersionPack >> {warning}");
    }

    let primary_entry = plan.primary;
    let mut select_version = match loader.load_entry(primary_entry, VersionPackLoadMode::AuthoritativeFull) {
        Ok(pack) => pack,
        Err(err) => {
            error!(
                "VersionPack >> failed to load primary pack `{}`: {err}",
                primary_entry.label
            );
            return;
        }
    };

    info!(
        "{}",
        t_log!(
            "console.version_pack.load.default",
            name = &select_version.manifest.name,
            version = select_version.manifest.minecraft_version
        )
    );

    // Load biomes & behavior packs & runtime tables for primary pack
    let biome_start = Local::now().timestamp_millis();
    let attributes = select_version.take_attributes();
    let default_attributes = DefaultEntityAttributes::new(attributes);
    let plugin_count = select_version.plugins_len();

    let (biome_manager, biomes_len, runtime_manager, recipe_files, recipe_errors) =
        match extract_biomes_and_runtime(&mut select_version, true) {
            Ok(data) => data,
            Err(error) => {
                error!("{}", t_log!("console.pack.entity_ids_fail", error = error));
                return;
            }
        };
    let biome_end = Local::now().timestamp_millis();
    info!(
        "{}",
        t_log!(
            "console.version_pack.load_biomes",
            count = biomes_len,
            ms = biome_end - biome_start
        )
    );

    let recipe_file_count = recipe_files.len();
    let recipe_error_count = recipe_errors.len();
    info!(
        "{}",
        t_log!(
            "console.version_pack.load_plugins",
            count = plugin_count,
            ms = Local::now().timestamp_millis() - biome_end
        )
    );

    // Load auxiliary protocol packs (ProtocolViewOnly: no worldgen/dimensions/plugins/recipes)
    let mut auxiliary_views = Vec::with_capacity(plan.auxiliary.len());
    for aux_entry in &plan.auxiliary {
        match loader.load_entry(aux_entry, VersionPackLoadMode::ProtocolViewOnly) {
            Ok(mut aux_pack) => match extract_biomes_and_runtime(&mut aux_pack, false) {
                Ok((aux_biomes, _, mut aux_runtime, _, _)) => {
                    if let Err(err) = aux_runtime.generate_palette() {
                        warn!(
                            "VersionPack >> failed to build palette for `{}` (pv={}): {err}",
                            aux_entry.label, aux_pack.manifest.protocol_version
                        );
                    }
                    let block_json_bundle = aux_pack.take_block_json_bundle();
                    let block_palette = aux_pack.take_block_palette();
                    let block_json_declared = aux_pack.has_declared_block_json();
                    info!(
                        "VersionPack >> mounted protocol view `{}` (mc={}, pv={})",
                        aux_entry.label,
                        aux_pack.manifest.network_version(),
                        aux_pack.manifest.protocol_version
                    );
                    auxiliary_views.push(ProtocolPackView {
                        pack_label: aux_entry.label.clone(),
                        manifest: aux_pack.manifest,
                        runtime_manager: std::sync::Arc::new(aux_runtime),
                        biome_manager: std::sync::Arc::new(aux_biomes),
                        block_json_bundle,
                        block_palette,
                        block_json_declared,
                    });
                }
                Err(err) => {
                    error!(
                        "VersionPack >> failed to initialize protocol view `{}`: {err}",
                        aux_entry.label
                    );
                    return;
                }
            },
            Err(err) => {
                error!(
                    "VersionPack >> failed to load auxiliary pack `{}`: {err}",
                    aux_entry.label
                );
                return;
            }
        }
    }

    let catalog = VersionPackCatalog {
        primary_protocol: select_version.manifest.protocol_version,
        primary_declared_protocols: select_version.manifest.declared_protocols(),
        primary_pack_label: primary_entry.label.clone(),
        primary_manifest: Some(select_version.manifest.clone()),
        motd_protocol: plan.motd_protocol,
        auxiliary_packs: auxiliary_views,
        protocol_aliases: plan.protocol_aliases,
    };

    let total_end = Local::now().timestamp_millis();
    info!(
        "{}",
        t_log!("console.version_pack.load_pack", ms = total_end - start)
    );

    world
        .insert_resource(select_version)
        .insert_resource(catalog)
        .insert_resource(runtime_manager)
        .insert_resource(biome_manager)
        .insert_resource(default_attributes)
        .insert_resource(crate::recipe_source::RawRecipeSources {
            files: recipe_files,
            errors: recipe_errors,
        });
    if recipe_error_count > 0 {
        warn!(
            "{}",
            t_log!(
                "console.pack.recipe_sources",
                loaded = recipe_file_count,
                skipped = recipe_error_count
            )
        );
    } else {
        info!(
            "{}",
            t_log!("console.pack.recipe_files", count = recipe_file_count)
        );
    }
}

/// 从指定目录加载一类资源包（`{name}s/` 目录）并合并进管理器。
///
/// Loads one category of packs (the `{name}s/` directory) and merges them
/// into the manager.
///
/// - `manager`: 资源包管理器，加载结果追加其中
/// - `name`: 包类别名（如 `resource_pack`/`behavior_pack`）
fn load_pack0(manager: &mut ResourcePackManager, name: &str) {
    let start = Local::now().timestamp_millis();
    let Ok(mut current_dir) = env::current_dir() else {
        error!("{}", t_log!("console.pack.res_cwd_fail"));
        return;
    };
    current_dir.push(format!("{}s", name));
    let zipped_loader = ResourcePackZippedLoader::new(current_dir);
    let packs = zipped_loader.get_resource_packs();
    let count = packs.len();
    manager.extends(packs);
    let end = Local::now().timestamp_millis();
    let console_name = format!("console.{}", name);
    info!(
        "{}",
        t_log!(console_name.as_str(), count = count, ms = end - start)
    );
}

/// 加载全部资源包与行为包，生成方块调色板并将管理器注册为世界资源。
///
/// Loads all resource and behavior packs, generates the block palette, and
/// registers the manager as a world resource.
fn load_pack(world: World, mut runtime_manager: ResMut<MinecraftRuntimeManager>) {
    let mut manager = ResourcePackManager::new();
    load_pack0(&mut manager, "resource_pack"); //resource packs
    load_pack0(&mut manager, "behavior_pack"); //behavior packs

    runtime_manager.push_entity_map(manager.get_entities());
    runtime_manager.push_item_map(manager.get_items());
    if let Some(mut catalog) = world.get_resource_mut::<VersionPackCatalog>() {
        for aux in &mut catalog.auxiliary_packs {
            let aux_rm = std::sync::Arc::make_mut(&mut aux.runtime_manager);
            aux_rm.push_entity_map(manager.get_entities());
            aux_rm.push_item_map(manager.get_items());
            if let Err(error) = aux_rm.generate_palette() {
                warn!(
                    "VersionPack >> auxiliary palette build failed ({}): {error}",
                    aux.pack_label
                );
            }
        }
    }
    // Parsed tables are merged into the runtime registry: the manager keeps only manifest + zip bytes
    // (for client download), releasing the duplicate entities/items copies.
    manager.clear_parsed_content();

    info!(
        "{}",
        t_log!(
            "console.resource_pack.entities",
            count = runtime_manager.entities_len()
        )
    );
    info!(
        "{}",
        t_log!(
            "console.resource_pack.items",
            count = runtime_manager.items_len()
        )
    );

    if let Err(error) = runtime_manager.generate_palette() {
        error!(
            "{}",
            t_log!("console.pack.runtime_palette_fail", error = error)
        );
    }
    // entity_network_nbt was already loaded in load_version via load_entity_identifiers from
    // the entity_identifiers.dat file; no manual build needed here
    world.insert_resource(manager);
}
