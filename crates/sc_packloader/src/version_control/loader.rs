//! 版本包加载器：扫描版本包目录并解析为 [`SCVersionPack`]。
//!
//! Version pack loader: scans the version pack directory and parses it into
//! an [`SCVersionPack`].

use crate::block::load_block_json_bundle;
use crate::definitions::attribute::EntityAttribute;
use crate::pack_loader::pack::zipped::{PackSource, MAX_BINARY_ENTRY_BYTES, MAX_JSON_ENTRY_BYTES};
use crate::pack_loader::zipped_loader::get_extension;
use crate::version_control::json_budget::BudgetReader;
use crate::version_control::runtime::MinecraftRuntimeJson;
use crate::version_control::scdb;
use crate::version_control::WorldgenDataBundle;
use crate::version_control::{SCVersionPack, SCVersionPackManifest};
use crate::{MinecraftJson, MinecraftJsonDeserializer};
use json_comments::StripComments;
use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use sc_error::{ScError, ScSite, capture_site};
use sc_log::t_log;

/// 判断 JSON 条目大小是否在预算之内。
///
/// Whether the size of a JSON entry is within budget.
///
/// - `size`: 条目字节数
fn json_entry_is_allowed(size: u64) -> bool {
    size <= MAX_JSON_ENTRY_BYTES
}

/// 判断二进制条目大小是否在预算之内。
///
/// Whether the size of a binary entry is within budget.
///
/// - `size`: 条目字节数
fn binary_entry_is_allowed(size: u64) -> bool {
    size <= MAX_BINARY_ENTRY_BYTES
}

/// 版本包加载错误类型。
///
/// Version pack loader error type.
#[derive(Debug, ScError)]
pub enum VersionPackLoaderError {
    /// 压缩包条目读取失败。
    ///
    /// Zip entry failure.
    #[sc_error(code = "packloader.version.zip")]
    ZipError {
        /// 条目路径。
        ///
        /// Entry path.
        path: String,
        /// 底层压缩包错误。
        ///
        /// Underlying zip error.
        source: zip::result::ZipError,
        /// 说明错误原因的英文详情。
        ///
        /// English detail explaining the cause.
        detail: String,
        /// 错误构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// JSON 解析失败。
    ///
    /// JSON parse failure.
    #[sc_error(code = "packloader.version.json")]
    JsonError {
        /// 条目路径。
        ///
        /// Entry path.
        path: String,
        /// 底层 JSON 错误。
        ///
        /// Underlying JSON error.
        source: serde_json::Error,
        /// 说明错误原因的英文详情。
        ///
        /// English detail explaining the cause.
        detail: String,
        /// 错误构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 文件读写失败。
    ///
    /// File I/O failure.
    #[sc_error(code = "packloader.version.io")]
    IoError {
        /// 条目路径。
        ///
        /// Entry path.
        path: String,
        /// 底层 I/O 错误。
        ///
        /// Underlying I/O error.
        source: std::io::Error,
        /// 说明错误原因的英文详情。
        ///
        /// English detail explaining the cause.
        detail: String,
        /// 错误构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 必需文件缺失。
    ///
    /// Required file is missing.
    #[sc_error(code = "packloader.version.not_found")]
    FileNotFound {
        /// 缺失的条目路径。
        ///
        /// Missing entry path.
        path: &'static str,
        /// 说明错误原因的英文详情。
        ///
        /// English detail explaining the cause.
        detail: String,
        /// 错误构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    /// 条目内容未通过校验。
    ///
    /// Entry contents fail validation.
    #[sc_error(code = "packloader.version.deserialization")]
    DeserializationError {
        /// 说明错误原因的英文详情。
        ///
        /// English detail explaining the cause.
        detail: String,
        /// 错误构造位置。
        ///
        /// Construction site.
        site: ScSite,
    },
    //LoadPluginsError(SCPluginLoaderError),
}

impl VersionPackLoaderError {
    /// 构造压缩包错误，并捕获调用位置。
    ///
    /// Builds a zip error, capturing the call site.
    ///
    /// - `path`: 条目路径
    /// - `source`: 底层压缩包错误
    #[track_caller]
    pub fn zip_error(path: String, source: zip::result::ZipError) -> Self {
        let detail = format!("failed to read '{path}': {source}");
        Self::ZipError {
            path,
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造 JSON 错误，并捕获调用位置。
    ///
    /// Builds a JSON error, capturing the call site.
    ///
    /// - `path`: 条目路径
    /// - `source`: 底层 JSON 错误
    #[track_caller]
    pub fn json_error(path: String, source: serde_json::Error) -> Self {
        let detail = format!("failed to parse '{path}': {source}");
        Self::JsonError {
            path,
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造 I/O 错误，并捕获调用位置。
    ///
    /// Builds an I/O error, capturing the call site.
    ///
    /// - `path`: 条目路径
    /// - `source`: 底层 I/O 错误
    #[track_caller]
    pub fn io_error(path: String, source: std::io::Error) -> Self {
        let detail = format!("failed to read '{path}': {source}");
        Self::IoError {
            path,
            source,
            detail,
            site: capture_site(),
        }
    }

    /// 构造文件缺失错误，并捕获调用位置。
    ///
    /// Builds a missing-file error, capturing the call site.
    ///
    /// - `path`: 缺失的条目路径
    #[track_caller]
    pub fn file_not_found(path: &'static str) -> Self {
        Self::FileNotFound {
            path,
            detail: format!("required file '{path}' not found"),
            site: capture_site(),
        }
    }

    /// 构造校验错误，并捕获调用位置。
    ///
    /// Builds a validation error, capturing the call site.
    ///
    /// - `detail`: 说明错误原因的英文详情
    #[track_caller]
    pub fn deserialization_error(detail: String) -> Self {
        Self::DeserializationError {
            detail,
            site: capture_site(),
        }
    }
}

impl std::fmt::Display for VersionPackLoaderError {
    /// 以 `[错误码] 详情 (at 位置)` 的格式格式化错误。
    ///
    /// Formats the error as `[code] detail (at site)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZipError { detail, site, .. } => {
                write!(f, "[packloader.version.zip] {detail} (at {site})")
            }
            Self::JsonError { detail, site, .. } => {
                write!(f, "[packloader.version.json] {detail} (at {site})")
            }
            Self::IoError { detail, site, .. } => {
                write!(f, "[packloader.version.io] {detail} (at {site})")
            }
            Self::FileNotFound { detail, site, .. } => {
                write!(f, "[packloader.version.not_found] {detail} (at {site})")
            }
            Self::DeserializationError { detail, site } => {
                write!(f, "[packloader.version.deserialization] {detail} (at {site})")
            }
        }
    }
}

impl Error for VersionPackLoaderError {
    /// 返回底层错误源（若有）。
    ///
    /// Returns the underlying error source, if any.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ZipError { source, .. } => Some(source),
            Self::JsonError { source, .. } => Some(source),
            Self::IoError { source, .. } => Some(source),
            _ => None,
        }
    }
}


/// 版本包加载模式：主包全量加载 vs 辅协议包仅加载网络协议视图。
///
/// Version pack loading mode: full authoritative load for the primary pack vs
/// lightweight protocol-view load for auxiliary protocol packs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionPackLoadMode {
    /// 主版本包：全量加载世界生成、维度、标签、属性、插件与方块/物品表。
    ///
    /// Authoritative full load: worldgen, dimensions, tags, attributes, plugins, blocks, items.
    AuthoritativeFull,
    /// 辅协议版本包：仅加载网络协议下发与 ID 对齐所需数据（跳过地形/维度/插件）。
    ///
    /// Protocol-only load: skips worldgen, dimensions, plugins, attributes, and gameplay tags.
    ProtocolViewOnly,
}

/// 扫描 `version_packs/` 时发现的候选版本包元数据（仅读取 manifest.json）。
///
/// Candidate version pack metadata discovered by scanning `version_packs/`
/// (reads only `manifest.json`).
#[derive(Clone, Debug)]
pub struct DiscoveredVersionPack {
    /// 版本包磁盘路径（目录或 `.zip`/`.scver` 文件）。
    pub path: PathBuf,
    /// 是否为目录形式。
    pub is_dir: bool,
    /// 展示用标签（目录/文件名）。
    pub label: String,
    /// 用于配置匹配的别名列表（目录名、去扩展名、manifest 名称、`name@version` 等）。
    pub aliases: Vec<String>,
    /// 解析后的清单元数据。
    pub manifest: SCVersionPackManifest,
}

impl DiscoveredVersionPack {
    fn from_path_and_manifest(
        path: PathBuf,
        is_dir: bool,
        manifest: SCVersionPackManifest,
    ) -> Self {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let stem = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or(&file_name)
            .to_string();
        let mut aliases = Vec::new();
        let mut push_alias = |value: String| {
            if !value.is_empty() && !aliases.contains(&value) {
                aliases.push(value);
            }
        };
        push_alias(file_name.clone());
        push_alias(stem);
        push_alias(manifest.name.clone());
        push_alias(format!("{}@{}", manifest.name, manifest.minecraft_version));
        push_alias(format!("{}-{}", manifest.name, manifest.minecraft_version));
        push_alias(format!("pv:{}", manifest.protocol_version));
        Self {
            path,
            is_dir,
            label: if file_name.is_empty() {
                manifest.name.clone()
            } else {
                file_name
            },
            aliases,
            manifest,
        }
    }

    /// 检查给定配置选择器是否命中该版本包（优先精确匹配，其次大小写不敏感）。
    pub fn matches_selector(&self, selector: &str) -> bool {
        let trimmed = selector.trim();
        !trimmed.is_empty()
            && self
                .aliases
                .iter()
                .any(|alias| alias == trimmed || alias.eq_ignore_ascii_case(trimmed))
    }
}

/// 版本包加载器：扫描版本包目录。
///
/// Version pack loader: scans the version pack directory.
pub struct VersionPackLoader {
    /// 版本包所在目录。
    ///
    /// Directory holding the version packs.
    dir_path: PathBuf,
}

impl VersionPackLoader {
    /// 以指定目录构造加载器。
    ///
    /// Builds a loader for the given directory.
    ///
    /// - `dir_path`: 版本包所在目录
    pub fn new<P: AsRef<Path>>(dir_path: P) -> Self {
        Self {
            dir_path: dir_path.as_ref().to_path_buf(),
        }
    }

    fn open_pack_source(path: &Path, is_dir: bool, cache_dir: &Path) -> Option<PackSource> {
        if is_dir {
            return Some(PackSource::from_dir(path.to_path_buf()));
        }
        let compiled_path = match scdb::load_or_compile_path(path, cache_dir) {
            Ok(compiled_path) => compiled_path,
            Err(error) => {
                log::warn!(
                    "{}",
                    t_log!(
                        "console.pack.unreadable",
                        path = path.display(),
                        error = error
                    )
                );
                return None;
            }
        };
        let bytes = match fs::read(&compiled_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                log::warn!(
                    "{}",
                    t_log!(
                        "console.pack.compiled_open_fail",
                        path = compiled_path.display(),
                        error = error
                    )
                );
                return None;
            }
        };
        match PackSource::from_bytes(bytes) {
            Ok(pack) => Some(pack),
            Err(error) => {
                log::warn!(
                    "{}",
                    t_log!("console.pack.invalid", path = path.display(), error = error)
                );
                None
            }
        }
    }

    fn scan_candidate_paths(&self) -> Vec<(PathBuf, bool)> {
        let mut out = Vec::new();
        let read_dir = match fs::read_dir(&self.dir_path) {
            Ok(read_dir) => read_dir,
            Err(error) => {
                log::warn!(
                    "{}",
                    t_log!(
                        "console.pack.dir_unreadable",
                        dir = self.dir_path.display(),
                        error = error
                    )
                );
                return out;
            }
        };
        for entry in read_dir {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    log::warn!(
                        "{}",
                        t_log!(
                            "console.pack.dir_entry",
                            dir = self.dir_path.display(),
                            error = error
                        )
                    );
                    continue;
                }
            };
            let path = entry.path();
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    log::warn!(
                        "{}",
                        t_log!(
                            "console.pack.entry_meta",
                            path = path.display(),
                            error = error
                        )
                    );
                    continue;
                }
            };
            if metadata.is_dir() {
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'))
                {
                    continue;
                }
                if path.join("manifest.json").is_file() {
                    out.push((path, true));
                }
                continue;
            }
            let extension = get_extension(&path);
            if metadata.is_file() && (extension == "zip" || extension == "scver") {
                out.push((path, false));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// 轻量扫描目录中全部版本包的 `manifest.json`，不解析数据段（确定性排序）。
    ///
    /// Scans all valid version packs in the directory by reading only `manifest.json`
    /// in deterministic path order.
    pub fn scan_manifests(&self) -> Vec<DiscoveredVersionPack> {
        let cache_dir = self.dir_path.join(".scdb");
        scdb::clear_stale_cache(&cache_dir);
        let mut discovered = Vec::new();
        for (path, is_dir) in self.scan_candidate_paths() {
            let Some(mut pack) = Self::open_pack_source(&path, is_dir, &cache_dir) else {
                continue;
            };
            match ZippedVersionPack::get_manifest(&mut pack) {
                Ok(manifest) => {
                    discovered.push(DiscoveredVersionPack::from_path_and_manifest(
                        path, is_dir, manifest,
                    ));
                }
                Err(error) => {
                    log::warn!("skipping invalid version pack {}: {error}", path.display());
                }
            }
        }
        discovered
    }

    /// 按指定加载模式装载单个已发现的版本包。
    ///
    /// Loads a single discovered version pack using the specified [`VersionPackLoadMode`].
    pub fn load_entry(
        &self,
        entry: &DiscoveredVersionPack,
        mode: VersionPackLoadMode,
    ) -> Result<SCVersionPack, VersionPackLoaderError> {
        let cache_dir = self.dir_path.join(".scdb");
        let mut pack = Self::open_pack_source(&entry.path, entry.is_dir, &cache_dir).ok_or_else(
            || {
                VersionPackLoaderError::deserialization_error(format!(
                    "failed to open version pack {}",
                    entry.path.display()
                ))
            },
        )?;
        ZippedVersionPack::get_version_with_mode(&mut pack, mode)
    }

    /// 扫描目录中的全部版本包并完整解析。
    ///
    /// Scans the directory for all version packs and parses them.
    ///
    /// 无效或损坏的版本包会被跳过并记录告警，不会中断整体扫描。
    pub fn get_versions(&self) -> Vec<SCVersionPack> {
        let mut versions = Vec::new();
        let cache_dir = self.dir_path.join(".scdb");
        scdb::clear_stale_cache(&cache_dir);
        for (path, is_dir) in self.scan_candidate_paths() {
            let Some(mut pack) = Self::open_pack_source(&path, is_dir, &cache_dir) else {
                continue;
            };
            match ZippedVersionPack::get_version_with_mode(
                &mut pack,
                VersionPackLoadMode::AuthoritativeFull,
            ) {
                Ok(version) => versions.push(version),
                Err(error) => {
                    log::warn!("skipping invalid version pack {}: {error}", path.display())
                }
            }
        }
        versions
    }
}

/// 压缩版本包解析器：从包源读取各段数据。
///
/// Zipped version pack parser: reads every section from a pack source.
pub struct ZippedVersionPack;

impl ZippedVersionPack {
    /// 读取并解析 `manifest.json`。
    ///
    /// Reads and parses `manifest.json`.
    ///
    /// - `pack`: 包源
    ///
    /// # Errors
    /// 文件缺失、超出 JSON 预算或解析失败时返回错误。
    fn get_manifest(
        pack: &mut PackSource,
    ) -> Result<SCVersionPackManifest, VersionPackLoaderError> {
        let Some(size) = pack.file_size("manifest.json") else {
            return Err(VersionPackLoaderError::file_not_found("manifest.json"));
        };
        if !json_entry_is_allowed(size) {
            return Err(VersionPackLoaderError::deserialization_error(
                "manifest.json exceeds JSON budget".to_string(),
            ));
        }
        let Some(bytes) = pack.read_file("manifest.json") else {
            return Err(VersionPackLoaderError::file_not_found("manifest.json"));
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice()))
            .map_err(|e| VersionPackLoaderError::json_error("manifest.json".to_string(), e))
    }

    /// 读取并解析 `definitions/runtime.json`（运行时 id 映射表）。
    ///
    /// Reads and parses `definitions/runtime.json` (the runtime id mapping
    /// table).
    ///
    /// - `pack`: 包源
    ///
    /// # Errors
    /// 文件缺失、超出 JSON 预算或解析失败时返回错误。
    fn get_runtime_id(
        pack: &mut PackSource,
    ) -> Result<Vec<MinecraftRuntimeJson>, VersionPackLoaderError> {
        let Some(size) = pack.file_size("definitions/runtime.json") else {
            return Err(VersionPackLoaderError::file_not_found(
                "definitions/attributes.json",
            ));
        };
        if !json_entry_is_allowed(size) {
            return Err(VersionPackLoaderError::deserialization_error(
                "definitions/runtime.json exceeds JSON budget".to_string(),
            ));
        }
        let Some(bytes) = pack.read_file("definitions/runtime.json") else {
            return Err(VersionPackLoaderError::file_not_found(
                "definitions/attributes.json",
            ));
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice())).map_err(|e| {
            VersionPackLoaderError::json_error("definitions/runtime.json".to_string(), e)
        })
    }

    /// 将每个内嵌行为包打开为独立来源（先目录包，再按归档顺序的压缩包；
    /// 对同一版本包是确定的）。公开以便外部消费者（如 `sc_block` 的测试）
    /// 把同样的来源交给方块数据包加载器。
    ///
    /// Opens every nested behavior pack as its own source (directory packs
    /// first, then zip packs in archive order; deterministic for a given
    /// version pack). Public so external consumers (e.g. `sc_block` tests)
    /// can feed the same sources to the block bundle loader.
    ///
    /// - `pack`: 版本包来源
    pub fn get_behavior_packs(pack: &mut PackSource) -> Vec<PackSource> {
        // Directory wins on a file/dir name collision (active edit).
        let mut out = Vec::new();
        let mut dir_stems = std::collections::HashSet::new();
        if let PackSource::Dir(root) = pack {
            for sub in
                PackSource::from_dir(root.clone()).subdirs_with("behavior_packs", "manifest.json")
            {
                if let Some(stem) = sub.rsplit('/').next() {
                    dir_stems.insert(stem.to_ascii_lowercase());
                }
                out.push(PackSource::from_dir(root.join(&sub)));
            }
        }
        for (name, bytes) in pack.dir_files_bytes("behavior_packs") {
            let lower = name.to_ascii_lowercase();
            if !(lower.ends_with(".zip") || lower.ends_with(".mcpack")) {
                continue;
            }
            let stem = name
                .rsplit('/')
                .next()
                .unwrap_or(&name)
                .rsplit_once('.')
                .map(|(stem, _)| stem.to_ascii_lowercase())
                .unwrap_or_default();
            if dir_stems.contains(&stem) {
                log::debug!("version pack dir wins over file for {name}");
                continue;
            }
            match PackSource::from_bytes(bytes) {
                Ok(source) => out.push(source),
                Err(error) => log::warn!("behavior pack 打包无法打开 {name}: {error}"),
            }
        }
        out
    }

    /// 读取并解析 `definitions/biomes/` 下的全部生物群系定义。
    ///
    /// Reads and parses every biome definition under `definitions/biomes/`.
    ///
    /// - `pack`: 包源
    ///
    /// # Errors
    /// 首个解析失败即返回错误。
    fn get_biomes(
        pack: &mut PackSource,
    ) -> Result<Vec<crate::definitions::biome::MinecraftBiomeSpawner>, VersionPackLoaderError> {
        let mut biomes = Vec::new();
        let mut first_error = None;
        pack.for_each_json_file("definitions/biomes", &mut |name, json| {
            if first_error.is_some() {
                return;
            }
            let parsed = serde_json::from_reader::<_, MinecraftJsonDeserializer>(
                StripComments::new(json.as_bytes()),
            );
            match parsed.map(|value| value.get()) {
                Ok(MinecraftJson::MinecraftBiomeSpawner(biome)) => biomes.push(biome),
                Ok(_) => first_error = Some(VersionPackLoaderError::deserialization_error(name)),
                Err(error) => first_error = Some(VersionPackLoaderError::json_error(name, error)),
            }
        });
        match first_error {
            Some(error) => Err(error),
            None => Ok(biomes),
        }
    }

    /// 读取 `definitions/biome_ids.json`（生物群系标识名 → 网络 id，可选）。
    ///
    /// Reads `definitions/biome_ids.json` (biome identifier → network id,
    /// optional).
    ///
    /// - `pack`: 包源
    fn get_biome_ids(pack: &mut PackSource) -> HashMap<String, i16> {
        let Some(size) = pack.file_size("definitions/biome_ids.json") else {
            return HashMap::new();
        };
        if !json_entry_is_allowed(size) {
            return HashMap::new();
        }
        let Some(bytes) = pack.read_file("definitions/biome_ids.json") else {
            return HashMap::new();
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice())).unwrap_or_default()
    }

    /// 读取 `definitions/block_tags.json`（可选的方块标签表）。
    /// 文件缺失、超出预算或无法解析时回退为空表。
    ///
    /// Reads `definitions/block_tags.json` (optional block tag table).
    /// Missing, over-budget, or unparsable files fall back to an empty table.
    ///
    /// - `pack`: 包源
    fn get_block_tags(pack: &mut PackSource) -> HashMap<String, Vec<String>> {
        let Some(size) = pack.file_size("definitions/block_tags.json") else {
            return HashMap::new();
        };
        if !json_entry_is_allowed(size) {
            return HashMap::new();
        }
        let Some(bytes) = pack.read_file("definitions/block_tags.json") else {
            return HashMap::new();
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice())).unwrap_or_default()
    }

    /// 读取 `definitions/recipe_groups.json`（可选的合成原料组表）。
    ///
    /// Reads `definitions/recipe_groups.json` (optional ingredient group table).
    ///
    /// 文件缺失、超出预算或无法解析时回退为空表（调用方为失败即闭合策略：
    /// 精确匹配不受影响，标签/伪名查询没有成员）。复用方块标签的预算与风格。
    ///
    /// Missing, over-budget, or unparsable files fall back to an empty table
    /// (callers are fail-closed: exact matches are unaffected, tag/pseudo-name
    /// queries have no members). Reuses the block_tags budget and style.
    ///
    /// - `pack`: 包源
    fn get_recipe_groups(pack: &mut PackSource) -> HashMap<String, Vec<String>> {
        let Some(size) = pack.file_size("definitions/recipe_groups.json") else {
            return HashMap::new();
        };
        if !json_entry_is_allowed(size) {
            return HashMap::new();
        }
        let Some(bytes) = pack.read_file("definitions/recipe_groups.json") else {
            return HashMap::new();
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice())).unwrap_or_default()
    }

    /// 读取 `definitions/biome_features.json`（可选的世界生成特性调度数据）。
    /// 文件缺失时返回默认值；调度语义位于世界生成。
    ///
    /// Reads `definitions/biome_features.json` (optional worldgen
    /// feature-scheduling data). Returns default when absent; scheduling
    /// semantics live in world generation.
    ///
    /// - `pack`: 包源
    fn get_biome_features(
        pack: &mut PackSource,
    ) -> crate::version_control::biome_features::BiomeFeaturesData {
        let Some(size) = pack.file_size("definitions/biome_features.json") else {
            return Default::default();
        };
        if !json_entry_is_allowed(size) {
            return Default::default();
        }
        let Some(bytes) = pack.read_file("definitions/biome_features.json") else {
            return Default::default();
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice())).unwrap_or_default()
    }

    /// 读取并解析 `definitions/attributes.json`（实体属性默认值表）。
    ///
    /// Reads and parses `definitions/attributes.json` (the default entity
    /// attribute table).
    ///
    /// - `pack`: 包源
    ///
    /// # Errors
    /// 文件缺失、超出 JSON 预算或解析失败时返回错误。
    fn get_attributes(
        pack: &mut PackSource,
    ) -> Result<HashMap<String, EntityAttribute>, VersionPackLoaderError> {
        let Some(size) = pack.file_size("definitions/attributes.json") else {
            return Err(VersionPackLoaderError::file_not_found(
                "definitions/runtime.json",
            ));
        };
        if !json_entry_is_allowed(size) {
            return Err(VersionPackLoaderError::deserialization_error(
                "definitions/attributes.json exceeds JSON budget".to_string(),
            ));
        }
        let Some(bytes) = pack.read_file("definitions/attributes.json") else {
            return Err(VersionPackLoaderError::file_not_found(
                "definitions/runtime.json",
            ));
        };
        serde_json::from_reader(BudgetReader::new(bytes.as_slice())).map_err(|e| {
            VersionPackLoaderError::json_error("definitions/attributes.json".to_string(), e)
        })
    }

    /// 读取 `plugins/` 下的全部插件归档字节。
    ///
    /// Reads the bytes of every plugin archive under `plugins/`.
    ///
    /// - `pack`: 包源
    fn get_plugins(pack: &mut PackSource) -> Vec<Vec<u8>> {
        pack.dir_files_bytes("plugins")
            .into_iter()
            .map(|(_, bytes)| bytes)
            .collect()
    }

    /// 读取 `definitions/entity_identifiers.nbt`（必需的原版实体标识符 NBT）。
    /// 文件缺失或无法读取时返回 `FileNotFound`。
    ///
    /// Reads `definitions/entity_identifiers.nbt` (required vanilla
    /// entity-identifier NBT). Returns `FileNotFound` when absent or
    /// unreadable.
    ///
    /// - `pack`: 包源
    ///
    /// # Errors
    /// 文件缺失、无法读取或超出二进制预算时返回错误。
    fn get_entity_identifiers(pack: &mut PackSource) -> Result<Vec<u8>, VersionPackLoaderError> {
        let Some(size) = pack.file_size("definitions/entity_identifiers.nbt") else {
            return Err(VersionPackLoaderError::file_not_found(
                "definitions/entity_identifiers.nbt",
            ));
        };
        if !binary_entry_is_allowed(size) {
            return Err(VersionPackLoaderError::file_not_found(
                "definitions/entity_identifiers.nbt",
            ));
        }
        pack.read_file("definitions/entity_identifiers.nbt").ok_or(
            VersionPackLoaderError::file_not_found("definitions/entity_identifiers.nbt"),
        )
    }

    /// 读取 `definitions/block_palette.nbt`（可选的方块调色板字节）。
    /// 文件缺失或超出预算时返回 `None`。
    ///
    /// Reads `definitions/block_palette.nbt` (optional block palette bytes).
    /// Returns `None` when absent or over budget.
    ///
    /// - `pack`: 包源
    fn get_block_palette(pack: &mut PackSource) -> Option<Vec<u8>> {
        let size = pack.file_size("definitions/block_palette.nbt")?;
        if !binary_entry_is_allowed(size) {
            return None;
        }
        pack.read_file("definitions/block_palette.nbt")
    }

    /// 读取 `definitions/creative_items.json`（可选的创造模式物品表）。
    /// 文件缺失或超出预算时返回 `None`。
    ///
    /// Reads `definitions/creative_items.json` (optional creative-item table).
    /// Returns `None` when absent or over budget.
    ///
    /// - `pack`: 包源
    fn get_creative_items(pack: &mut PackSource) -> Option<Vec<u8>> {
        let size = pack.file_size("definitions/creative_items.json")?;
        if !json_entry_is_allowed(size) {
            return None;
        }
        pack.read_file("definitions/creative_items.json")
    }

    /// 读入版本包及行为包层叠下的全部世界生成、生物群系、特性与结构资产。
    ///
    /// Loads worldgen, biome, feature, and structure assets layered across
    /// `definitions/` and version-ordered `behavior_packs/`.
    fn get_worldgen_with_behavior_packs(
        pack: &mut PackSource,
        behavior_packs: &mut [PackSource],
    ) -> WorldgenDataBundle {
        const MAX_STRUCTURE_BYTES_TOTAL: usize = 128 * 1024 * 1024;
        let mut bundle = WorldgenDataBundle::default();

        fn strip_suffixes<'a>(s: &'a str, suffixes: &[&str]) -> &'a str {
            for suf in suffixes {
                if let Some(stripped) = s.strip_suffix(suf) {
                    return stripped;
                }
            }
            s
        }

        fn insert_prefixed_json(
            pack: &mut PackSource,
            dir: &str,
            strip_prefix: &str,
            suffixes: &[&str],
            dst: &mut HashMap<String, Vec<u8>>,
        ) {
            for (path, bytes) in pack.dir_files_bytes(dir) {
                let lower = path.to_ascii_lowercase();
                if !lower.ends_with(".json") {
                    continue;
                }
                let rel = path.strip_prefix(strip_prefix).unwrap_or(&path);
                let key = strip_suffixes(rel, suffixes).to_string();
                dst.insert(key, bytes);
            }
        }

        insert_prefixed_json(
            pack,
            "definitions/worldgen/density_function",
            "definitions/worldgen/density_function/",
            &[".json"],
            &mut bundle.density_functions,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/noise",
            "definitions/worldgen/noise/",
            &[".json"],
            &mut bundle.noises,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/noise_settings",
            "definitions/worldgen/noise_settings/",
            &[".json"],
            &mut bundle.noise_settings,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/material_rule",
            "definitions/worldgen/material_rule/",
            &[".json"],
            &mut bundle.material_rules,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/surface_rule",
            "definitions/worldgen/surface_rule/",
            &[".json"],
            &mut bundle.surface_rules,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/biome_parameters",
            "definitions/worldgen/biome_parameters/",
            &[".json"],
            &mut bundle.biome_parameters,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/multi_noise_biome_source_parameter_list",
            "definitions/worldgen/multi_noise_biome_source_parameter_list/",
            &[".json"],
            &mut bundle.biome_parameters,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/biome",
            "definitions/worldgen/biome/",
            &[".json"],
            &mut bundle.worldgen_biomes,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/configured_feature",
            "definitions/worldgen/configured_feature/",
            &[".json"],
            &mut bundle.configured_features,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/placed_feature",
            "definitions/worldgen/placed_feature/",
            &[".json"],
            &mut bundle.placed_features,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/block_tags",
            "definitions/worldgen/block_tags/",
            &[".json"],
            &mut bundle.worldgen_block_tags,
        );
        insert_prefixed_json(
            pack,
            "definitions/worldgen/block_state_provider",
            "definitions/worldgen/block_state_provider/",
            &[".json"],
            &mut bundle.worldgen_block_state_providers,
        );
        bundle.biome_ids_json = pack.read_file("definitions/biome_ids.json");
        insert_prefixed_json(
            pack,
            "definitions/biomes",
            "definitions/biomes/",
            &[".biome.json", ".json"],
            &mut bundle.biomes,
        );
        insert_prefixed_json(
            pack,
            "definitions/feature_rules",
            "definitions/feature_rules/",
            &[".json"],
            &mut bundle.feature_rules,
        );
        insert_prefixed_json(
            pack,
            "definitions/features",
            "definitions/features/",
            &[".json"],
            &mut bundle.features,
        );

        let ranked_indices = Self::rank_behavior_packs(behavior_packs);

        let mut structure_bytes_total = 0usize;
        for (_, bp_name_or_idx, idx) in ranked_indices {
            let _ = bp_name_or_idx;
            let bp = &mut behavior_packs[idx];
            insert_prefixed_json(
                bp,
                "biomes",
                "biomes/",
                &[".biome.json", ".json"],
                &mut bundle.biomes,
            );
            insert_prefixed_json(
                bp,
                "feature_rules",
                "feature_rules/",
                &[".json"],
                &mut bundle.feature_rules,
            );
            insert_prefixed_json(
                bp,
                "features",
                "features/",
                &[".json"],
                &mut bundle.features,
            );
            insert_prefixed_json(
                bp,
                "worldgen/structures",
                "worldgen/structures/",
                &[".json"],
                &mut bundle.worldgen_structures,
            );
            insert_prefixed_json(
                bp,
                "worldgen/structure_sets",
                "worldgen/structure_sets/",
                &[".json"],
                &mut bundle.worldgen_structure_sets,
            );
            insert_prefixed_json(
                bp,
                "worldgen/template_pools",
                "worldgen/template_pools/",
                &[".json"],
                &mut bundle.worldgen_template_pools,
            );
            insert_prefixed_json(
                bp,
                "worldgen/processors",
                "worldgen/processors/",
                &[".json"],
                &mut bundle.worldgen_processors,
            );
            for (path, bytes) in bp.dir_files_bytes("structures") {
                let lower = path.to_ascii_lowercase();
                if !lower.ends_with(".mcstructure") && !lower.ends_with(".nbt") {
                    continue;
                }
                let next_total = structure_bytes_total.saturating_add(bytes.len());
                if next_total > MAX_STRUCTURE_BYTES_TOTAL {
                    continue;
                }
                structure_bytes_total = next_total;
                let rel = path.strip_prefix("structures/").unwrap_or(&path);
                let key = strip_suffixes(rel, &[".mcstructure", ".nbt"]).to_string();
                bundle.structures.insert(key, bytes);
            }
        }

        bundle
    }

    /// 对内嵌行为包按层叠优先级排序（基础 `vanilla*` 在前，高版本与非原版包在后，跳过实验/编辑/服务端包）。
    ///
    /// Orders embedded behavior packs deterministically by overlay precedence
    /// (vanilla base first, higher version / custom packs later; skips experimental/editor/server packs).
    fn rank_behavior_packs(behavior_packs: &mut [PackSource]) -> Vec<(u32, String, usize)> {
        #[derive(serde::Deserialize)]
        struct BpHeader {
            #[serde(default)]
            name: String,
            #[serde(default)]
            version: Vec<u64>,
        }
        #[derive(serde::Deserialize)]
        struct BpManifest {
            header: Option<BpHeader>,
        }

        let mut ranked: Vec<(u8, (u64, u64, u64), String, usize)> = Vec::new();
        for (idx, bp) in behavior_packs.iter_mut().enumerate() {
            let (name, ver) = bp
                .read_file("manifest.json")
                .and_then(|bytes| {
                    serde_json::from_reader::<_, BpManifest>(StripComments::new(bytes.as_slice()))
                        .ok()
                })
                .and_then(|m| m.header)
                .map(|h| {
                    let v = (
                        h.version.first().copied().unwrap_or(0),
                        h.version.get(1).copied().unwrap_or(0),
                        h.version.get(2).copied().unwrap_or(0),
                    );
                    (h.name, v)
                })
                .unwrap_or_else(|| (String::new(), (0, 0, 0)));

            let dir_hint = match bp {
                PackSource::Dir(p) => p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase(),
                PackSource::Zip { .. } => name.to_ascii_lowercase(),
            };
            if dir_hint.starts_with("experimental_")
                || dir_hint.starts_with("chemistry")
                || dir_hint.starts_with("editor")
                || dir_hint.starts_with("server_")
            {
                continue;
            }
            let tier = if dir_hint == "vanilla" || dir_hint.starts_with("vanilla_") {
                0
            } else {
                1
            };
            ranked.push((tier, ver, dir_hint, idx));
        }
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        ranked
            .into_iter()
            .enumerate()
            .map(|(rank, (_, _, label, idx))| (rank as u32 + 1, label, idx))
            .collect()
    }

    /// 读取版本包 `definitions/dimensions/*.json` 与行为包 `dimensions/*.json`（新包覆盖旧包）。
    /// 超出文件数或字节预算时显式记录错误到 `DimensionDataBundle.errors`，不静默丢弃。
    ///
    /// Loads version-pack `definitions/dimensions/*.json` layered with ranked
    /// `behavior_packs/*/dimensions/*.json` (newer packs override base entries).
    /// Budget violations are recorded explicitly into `DimensionDataBundle.errors`.
    fn get_dimensions_with_behavior_packs(
        pack: &mut PackSource,
        pack_name: &str,
        behavior_packs: &mut [PackSource],
    ) -> super::DimensionDataBundle {
        const MAX_DIMENSION_FILES: usize = 256;
        const MAX_DIMENSION_FILE_BYTES: usize = 256 * 1024;
        const MAX_DIMENSION_TOTAL_BYTES: usize = 16 * 1024 * 1024;

        let mut bundle = super::DimensionDataBundle::default();
        let mut total_bytes: usize = 0;

        fn collect_dir(
            source: &mut PackSource,
            dir: &str,
            prefix: &str,
            pack_label: &str,
            layer_order: u32,
            total_bytes: &mut usize,
            bundle: &mut super::DimensionDataBundle,
        ) {
            let mut files = source.dir_files_bytes(dir);
            files.sort_by(|a, b| a.0.cmp(&b.0));
            for (path, bytes) in files {
                let lower = path.to_ascii_lowercase();
                if !lower.ends_with(".json") {
                    continue;
                }
                if bytes.len() > MAX_DIMENSION_FILE_BYTES || !json_entry_is_allowed(bytes.len() as u64)
                {
                    bundle.errors.push(format!(
                        "{pack_label}:{path}: dimension JSON exceeds per-file budget ({}B)",
                        bytes.len()
                    ));
                    continue;
                }
                let next_total = total_bytes.saturating_add(bytes.len());
                if next_total > MAX_DIMENSION_TOTAL_BYTES {
                    bundle.errors.push(format!(
                        "{pack_label}:{path}: total dimension JSON bytes exceed budget ({MAX_DIMENSION_TOTAL_BYTES}B)"
                    ));
                    continue;
                }
                *total_bytes = next_total;
                let rel = path.strip_prefix(prefix).unwrap_or(&path);
                let relative_key = rel.strip_suffix(".json").unwrap_or(rel).to_string();
                let is_new_key = !bundle.entries.contains_key(&relative_key);
                if is_new_key && bundle.entries.len() >= MAX_DIMENSION_FILES {
                    bundle.errors.push(format!(
                        "{pack_label}:{path}: dimension definition count exceeds limit ({MAX_DIMENSION_FILES})"
                    ));
                    continue;
                }
                bundle.entries.insert(
                    relative_key.clone(),
                    super::DimensionSourceEntry {
                        relative_key,
                        source_path: path,
                        pack_name: pack_label.to_string(),
                        layer_order,
                        raw_bytes: bytes,
                    },
                );
            }
        }

        collect_dir(
            pack,
            "definitions/dimensions",
            "definitions/dimensions/",
            pack_name,
            0,
            &mut total_bytes,
            &mut bundle,
        );

        let ranked = Self::rank_behavior_packs(behavior_packs);
        for (layer_order, label, idx) in ranked {
            let bp = &mut behavior_packs[idx];
            let bp_label = if label.is_empty() {
                format!("behavior_pack#{idx}")
            } else {
                label
            };
            collect_dir(
                bp,
                "dimensions",
                "dimensions/",
                &bp_label,
                layer_order,
                &mut total_bytes,
                &mut bundle,
            );
        }

        bundle
    }

    /// 解析完整版本包：读取清单与各段数据，组装为 [`SCVersionPack`]。
    ///
    /// Parses a complete version pack: reads the manifest and every section,
    /// assembling them into an [`SCVersionPack`].
    ///
    /// - `pack`: 包源
    ///
    /// # Errors
    /// 必需段缺失、解析失败或清单声明的 `block_data` 加载失败时返回错误。
    pub fn get_version(pack: &mut PackSource) -> Result<SCVersionPack, VersionPackLoaderError> {
        Self::get_version_with_mode(pack, VersionPackLoadMode::AuthoritativeFull)
    }

    /// 按加载模式解析版本包：`ProtocolViewOnly` 跳过地形生成、维度、属性与插件。
    ///
    /// Parses a version pack in the requested [`VersionPackLoadMode`].
    pub fn get_version_with_mode(
        pack: &mut PackSource,
        mode: VersionPackLoadMode,
    ) -> Result<SCVersionPack, VersionPackLoaderError> {
        let manifest = Self::get_manifest(pack)?;
        let mut behavior_packs = Self::get_behavior_packs(pack);
        let runtime_id = Self::get_runtime_id(pack)?;
        let biomes = Self::get_biomes(pack)?;
        let biome_ids = Self::get_biome_ids(pack);
        let entity_identifiers = Self::get_entity_identifiers(pack)?;
        let creative_items = Self::get_creative_items(pack);
        let block_palette = Self::get_block_palette(pack);

        let full = mode == VersionPackLoadMode::AuthoritativeFull;
        let block_tags = if full {
            Self::get_block_tags(pack)
        } else {
            HashMap::new()
        };
        let recipe_groups = if full {
            Self::get_recipe_groups(pack)
        } else {
            HashMap::new()
        };
        let biome_features = if full {
            Self::get_biome_features(pack)
        } else {
            Default::default()
        };
        let attributes = if full {
            Self::get_attributes(pack)?
        } else {
            HashMap::new()
        };
        let plugins = if full {
            Self::get_plugins(pack)
        } else {
            Vec::new()
        };
        let worldgen = if full {
            Self::get_worldgen_with_behavior_packs(pack, &mut behavior_packs)
        } else {
            WorldgenDataBundle::default()
        };
        let dimensions = if full {
            Self::get_dimensions_with_behavior_packs(pack, &manifest.name, &mut behavior_packs)
        } else {
            Default::default()
        };
        // New block bundle: only loaded when the manifest declares `block_data`; any failure after declaration
        // returns Err directly (the whole pack is skipped; no fallback to the legacy format).
        let pack_id = manifest.name.clone();
        let (block_json_bundle, block_json_declared) = match manifest.block_data.as_ref() {
            None => (None, false),
            Some(decl) => {
                let bundle =
                    load_block_json_bundle(&mut behavior_packs, decl, &pack_id).map_err(|e| {
                        VersionPackLoaderError::deserialization_error(format!("block_data: {e}"))
                    })?;
                (bundle, true)
            }
        };
        Ok(SCVersionPack {
            manifest,
            behavior_packs,
            biomes,
            attributes,
            plugins,
            runtime_id,
            entity_identifiers,
            block_palette,
            creative_items,
            biome_ids,
            block_tags,
            recipe_groups,
            biome_features,
            worldgen,
            dimensions,
            block_json_bundle,
            block_json_declared,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Build a minimal synthetic version pack directory (same layout as
    /// the zip form). Returns the dir path; callers remove it when done.
    fn make_mini_pack_dir(tag: &str, with_inner_pack: bool) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sc_pack_dir_test_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let manifest = serde_json::json!({
            "name": "MiniDirTest",
            "description": "test",
            "authors": [],
            "minecraft_version": "1.26.40",
            "protocol_version": 2168
        });
        std::fs::create_dir_all(dir.join("definitions")).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("definitions/runtime.json"), b"[]").unwrap();
        std::fs::write(dir.join("definitions/attributes.json"), b"{}").unwrap();
        std::fs::write(dir.join("definitions/entity_identifiers.nbt"), b"\x00").unwrap();
        if with_inner_pack {
            let inner = dir.join("behavior_packs/bp1");
            std::fs::create_dir_all(inner.join("recipes")).unwrap();
            std::fs::create_dir_all(inner.join("items")).unwrap();
            std::fs::write(
                inner.join("manifest.json"),
                r#"{"format_version":2,"header":{"name":"bp1","uuid":"00000000-0000-0000-0000-000000000001","version":[1,0,0]}}"#,
            )
            .unwrap();
            std::fs::write(
                inner.join("recipes/r.json"),
                r#"{"format_version":"1.12","minecraft:recipe_shapeless":{"description":{"identifier":"minecraft:dir_test"},"tags":["crafting_table"],"ingredients":[{"item":"minecraft:stone"}],"result":{"item":"minecraft:out"}}}"#,
            )
            .unwrap();
            std::fs::write(
                inner.join("items/coal.json"),
                r#"{"format_version":"1.10","minecraft:item":{"description":{"identifier":"minecraft:coal"},"components":{}}}"#,
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn dir_pack_loads_like_zip_with_inner_pack_dir() {
        let dir = make_mini_pack_dir("basic", true);
        let mut source = PackSource::from_dir(dir.clone());
        // Unified helper sees the same layout as the zip form.
        assert!(source.file_size("manifest.json").unwrap_or(0) > 0);
        assert!(source.read_file("missing.json").is_none());
        let mut pack = ZippedVersionPack::get_version(&mut source).expect("目录包应可加载");
        assert_eq!(pack.manifest.name, "MiniDirTest");
        let mut behavior = pack.take_behavior_packs();
        assert_eq!(behavior.len(), 1, "inner pack dir loads");
        let (_, resource) = behavior.pop().unwrap();
        assert!(resource.items.contains_key("minecraft:coal"));
        let budgets = crate::recipe_source::RecipeSourceBudgets::default();
        let (files, errors) =
            crate::recipe_source::read_recipes_from_resource_pack(&resource, 0, &budgets);
        assert!(errors.is_empty(), "errors: {errors:?}");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, "recipes/r.json");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dir_pack_without_manifest_is_skipped() {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sc_pack_dir_test_nomanifest_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut source = PackSource::from_dir(dir.clone());
        assert!(ZippedVersionPack::get_version(&mut source).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn version_scan_discovers_pack_dirs_beside_zips() {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "sc_pack_scan_test_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A directory pack (moved into place), a junk dir, and a dot-dir.
        let pack_dir = make_mini_pack_dir("scan", false);
        std::fs::rename(&pack_dir, root.join("mypack")).unwrap();
        std::fs::create_dir_all(root.join("junk")).unwrap();
        std::fs::create_dir_all(root.join(".scdb")).unwrap();
        let loader = VersionPackLoader::new(&root);
        let versions = loader.get_versions();
        assert_eq!(versions.len(), 1, "exactly the manifest dir loads");
        assert_eq!(versions[0].manifest.name, "MiniDirTest");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Build a minimal synthetic version pack (manifest + required definitions + optional blocks dir).
    fn make_mini_pack(block_files: &[(&str, &str)], declare: bool) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        let mut manifest = serde_json::json!({
            "name": "MiniTest",
            "description": "test",
            "authors": [],
            "minecraft_version": "1.26.40",
            "protocol_version": 2168
        });
        if declare {
            manifest["block_data"] = serde_json::json!({
                "schema_version": 1,
                "directory": "blocks",
                "network_id_mode": "hashed"
            });
        }
        // Block files live inside a nested behavior pack (`blocks/**/*.json`).
        let inner_entries: Vec<(String, Vec<u8>)> = block_files
            .iter()
            .map(|(n, c)| (n.to_string(), c.as_bytes().to_vec()))
            .collect();
        let behavior_pack_bytes = {
            let mut inner = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (name, bytes) in inner_entries {
                inner.start_file(name, options).unwrap();
                inner.write_all(&bytes).unwrap();
            }
            inner.finish().unwrap().into_inner()
        };
        let entries: Vec<(String, Vec<u8>)> = std::iter::once((
            "manifest.json".to_string(),
            serde_json::to_vec(&manifest).unwrap(),
        ))
        .chain([
            ("definitions/runtime.json".to_string(), b"[]".to_vec()),
            ("definitions/attributes.json".to_string(), b"{}".to_vec()),
            (
                "definitions/entity_identifiers.nbt".to_string(),
                b"\x00".to_vec(),
            ),
        ])
        .chain(std::iter::once((
            "behavior_packs/inner.zip".to_string(),
            behavior_pack_bytes,
        )))
        .collect();
        for (name, bytes) in entries {
            writer.start_file(name, options).unwrap();
            writer.write_all(&bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    const MINI_AIR: &str = r#"{
        "format_version": "1.10.0",
        "minecraft:block": {
            "description": {"identifier": "minecraft:air", "states": {}},
            "components": {},
            "sc:protocol_runtime_ids": [0]
        }
    }"#;

    /// Without a block_data declaration, use the legacy path (bundle is None, undeclared).
    #[test]
    fn legacy_pack_without_declaration_has_no_bundle() {
        let bytes = make_mini_pack(&[], false);
        let mut source = PackSource::from_bytes(bytes).expect("pack source 打开失败");
        let mut pack = ZippedVersionPack::get_version(&mut source).expect("旧包应可加载");
        assert!(!pack.has_declared_block_json());
        assert!(pack.take_block_json_bundle().is_none());
    }

    /// Declared packs load the bundle from nested behavior packs; zero or broken files fail the whole pack (no fallback).
    #[test]
    fn declared_pack_loads_bundle_and_fails_loud_without_fallback() {
        let bytes = make_mini_pack(&[("blocks/minecraft/air.json", MINI_AIR)], true);
        let mut source = PackSource::from_bytes(bytes).expect("pack source 打开失败");
        let mut pack = ZippedVersionPack::get_version(&mut source).expect("声明包应可加载");
        assert!(pack.has_declared_block_json());
        let bundle = pack.take_block_json_bundle().expect("bundle 应存在");
        assert_eq!(bundle.files.len(), 1);
        assert_eq!(bundle.files[0].identifier, "minecraft:air");
        assert_eq!(bundle.network_id_mode, "hashed");

        // Declared but zero files: fail the whole pack.
        let bytes = make_mini_pack(&[], true);
        let mut source = PackSource::from_bytes(bytes).expect("pack source 打开失败");
        ZippedVersionPack::get_version(&mut source).expect_err("零文件必须整包失败");

        // Declared but broken file: fail the whole pack (path-attributed error, no legacy fallback).
        let bytes = make_mini_pack(&[("blocks/minecraft/air.json", "{oops")], true);
        let mut source = PackSource::from_bytes(bytes).expect("pack source 打开失败");
        let e = ZippedVersionPack::get_version(&mut source).expect_err("坏文件必须整包失败");
        assert!(e.to_string().contains("air.json"), "实际：{e}");
    }

    #[test]
    fn dimension_definitions_layer_base_and_behavior_packs_by_rank() {
        let dir = make_mini_pack_dir("dims_layered", false);
        std::fs::create_dir_all(dir.join("definitions/dimensions")).unwrap();
        std::fs::write(
            dir.join("definitions/dimensions/overworld.json"),
            br#"{"format_version":"1.26.40","sc:dimension":{"description":{"identifier":"minecraft:overworld","wire_dimension_id":0},"bounds":{"min_y":-64,"max_y":319,"logical_height":384},"coordinate_scale":1.0,"storage":{"mode":"single_db","leveldb_dimension_id":0,"folder_name":"OverWorld"},"worldgen":{"generator_kind":"noise"},"capabilities":{},"portal":{}}}"#,
        )
        .unwrap();

        let vanilla_bp = dir.join("behavior_packs/vanilla");
        std::fs::create_dir_all(vanilla_bp.join("dimensions")).unwrap();
        std::fs::write(
            vanilla_bp.join("manifest.json"),
            r#"{"format_version":2,"header":{"name":"vanilla","uuid":"00000000-0000-0000-0000-000000000002","version":[1,0,0]}}"#,
        )
        .unwrap();
        std::fs::write(
            vanilla_bp.join("dimensions/overworld.json"),
            br#"{"base":"vanilla"}"#,
        )
        .unwrap();

        let custom_bp = dir.join("behavior_packs/custom_realm");
        std::fs::create_dir_all(custom_bp.join("dimensions")).unwrap();
        std::fs::write(
            custom_bp.join("manifest.json"),
            r#"{"format_version":2,"header":{"name":"custom_realm","uuid":"00000000-0000-0000-0000-000000000003","version":[1,2,0]}}"#,
        )
        .unwrap();
        std::fs::write(
            custom_bp.join("dimensions/overworld.json"),
            br#"{"base":"custom_override"}"#,
        )
        .unwrap();
        std::fs::write(
            custom_bp.join("dimensions/custom_sky.json"),
            br#"{"base":"custom_sky"}"#,
        )
        .unwrap();

        let mut source = PackSource::from_dir(dir.clone());
        let mut pack = ZippedVersionPack::get_version(&mut source).expect("目录包应可加载");
        assert!(pack.has_dimensions());
        let bundle = pack.take_dimensions();
        assert!(bundle.errors.is_empty(), "errors: {:?}", bundle.errors);
        assert_eq!(bundle.entries.len(), 2);
        let overworld = bundle.entries.get("overworld").expect("overworld entry");
        assert_eq!(overworld.pack_name, "custom_realm");
        assert!(std::str::from_utf8(&overworld.raw_bytes)
            .unwrap()
            .contains("custom_override"));
        let sky = bundle.entries.get("custom_sky").expect("custom_sky entry");
        assert_eq!(sky.pack_name, "custom_realm");
        assert!(!pack.has_dimensions());
        std::fs::remove_dir_all(&dir).ok();
    }

}
