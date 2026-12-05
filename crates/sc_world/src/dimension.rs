//! 数据驱动维度定义、能力表与启动期编译快照（`sc:dimension`）。
//!
//! Data-driven dimension definitions, capability flags, and startup compiled
//! snapshot (`sc:dimension`).
//!
//! 版本包 `definitions/dimensions/*.json` 与行为包 `dimensions/*.json` 由
//! `sc_packloader` 按层叠顺序读入原始字节后，在本模块完成严格解析、Fail-Closed
//! 校验与不可变快照发布。运行时玩法系统只查询 `DimensionRegistrySnapshot` 与
//! `DimensionType` 上的能力标志与边界，不再硬编码 `dimension == 1` 或常量高度表。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{Display, Formatter};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use sc_ecs::component::Component;
use sc_ecs::resource::Resource;
use sc_error::{capture_site, ScError, ScSite};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::chunk::{
    DIMENSION_END, DIMENSION_NETHER, DIMENSION_OVERWORLD, END_MAX_Y, END_MIN_Y, NETHER_MAX_Y,
    NETHER_MIN_Y, OVERWORLD_MAX_Y, OVERWORLD_MIN_Y, SUBCHUNK_SIZE,
};

/// 单包最大维度定义文件数（硬上限）。
pub const MAX_DIMENSION_DEFINITIONS: usize = 256;
/// 最小/最大合法世界高度（与 Bedrock SubChunk 极限对齐）。
pub const MIN_ALLOWED_DIMENSION_Y: i32 = -2032;
pub const MAX_ALLOWED_DIMENSION_Y: i32 = 2031;

static NEXT_WORLD_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// 运行期紧致维度类型索引（O(1) 数组下标）。
///
/// Compact runtime dimension type handle (O(1) array index into [`DimensionRegistrySnapshot`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DimensionTypeId(pub u16);

impl DimensionTypeId {
    pub const OVERWORLD: Self = Self(0);
    pub const THE_NETHER: Self = Self(1);
    pub const THE_END: Self = Self(2);
}

/// 逻辑世界组 ID（共享跨维度规则、门链接策略与可选存储根的一组 DimensionSpace）。
///
/// Logical world-group identifier bundling related `DimensionSpace` instances
/// (overworld + nether + end + custom spaces) and their shared [`ProfileDomainId`].
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorldGroupId(pub Uuid);

impl WorldGroupId {
    /// 生成随机世界组 ID。
    pub fn random() -> Self {
        Self(Uuid::new_v4())
    }

    /// 由规范组键派生确定性世界组 ID（同一磁盘目录重开时保持稳定）。
    pub fn from_group_name(name: &str) -> Self {
        let mut h: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
        for &b in name.as_bytes() {
            h ^= u128::from(b);
            h = h.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
        Self(Uuid::from_u128(h))
    }
}

/// 玩家存档域 ID（跨 WorldGroup 共享或隔离背包/生命/状态档案）。
///
/// Player profile isolation domain identifier. World groups with matching
/// `ProfileDomainId` share player inventory/vitals/gamemode state; distinct
/// domains keep separate persisted profiles swapped atomically on transfer.
#[derive(Component, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProfileDomainId(pub String);

impl ProfileDomainId {
    pub const DEFAULT_NAME: &'static str = "default";

    pub fn default_domain() -> Self {
        Self(Self::DEFAULT_NAME.to_string())
    }

    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ProfileDomainId {
    fn default() -> Self {
        Self::default_domain()
    }
}

/// 运行时挂载实例 ID（每次加载/重开单调递增，用于异步任务陈旧结果围栏）。
///
/// Monotonic per-mount runtime instance generation used to fence stale async
/// chunk/teleport/profile results across world unloads or server restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WorldInstanceId(pub u128);

impl WorldInstanceId {
    pub const fn new(raw: u128) -> Self {
        Self(raw)
    }

    pub fn allocate() -> Self {
        Self(u128::from(NEXT_WORLD_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)))
    }
}

/// Bedrock 客户端可见天空/雾效视觉外壳（协议层仅存在 0/1/2 三种维度渲染壳）。
///
/// Bedrock client visual shell mapped to protocol wire dimension IDs `0 | 1 | 2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionVisualKind {
    Overworld,
    Nether,
    TheEnd,
}

impl DimensionVisualKind {
    pub const fn expected_wire_dimension_id(self) -> i32 {
        match self {
            Self::Overworld => DIMENSION_OVERWORLD,
            Self::Nether => DIMENSION_NETHER,
            Self::TheEnd => DIMENSION_END,
        }
    }

    pub const fn from_wire_dimension_id(wire_dim: i32) -> Option<Self> {
        match wire_dim {
            DIMENSION_OVERWORLD => Some(Self::Overworld),
            DIMENSION_NETHER => Some(Self::Nether),
            DIMENSION_END => Some(Self::TheEnd),
            _ => None,
        }
    }
}

/// 维度存储后端布局模式。
///
/// Per-dimension storage backend layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionStorageMode {
    /// 与主世界共享同一个 `<world>/db` LevelDB（靠 ChunkKey.dimension 0/1/2 分区）。
    SingleDb,
    /// 使用独立子目录 LevelDB（`<world>/dimensions/<ns>/<name>/db`）。
    SplitDb,
}

/// 编译后的维度存储规格。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DimensionStorageSpec {
    pub mode: DimensionStorageMode,
    /// 写入 LevelDB ChunkKey 的维度前缀 id（`SingleDb` 为 0/1/2，`SplitDb` 默认 0）。
    pub leveldb_dimension_id: i32,
    /// 可选历史独立目录名（例如 `"OverWorld"` / `"TheNether"` / `"TheEnd"`）。
    pub folder_name: Option<String>,
}

/// 世界生成器类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionWorldgenKind {
    Noise,
    Void,
    Flat,
}

/// 维度世界生成绑定描述。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DimensionWorldgenSpec {
    pub generator_kind: DimensionWorldgenKind,
    pub noise_settings: Option<String>,
    pub fixed_biome: Option<String>,
}

/// 维度游戏规则/环境物理能力表（取代代码中的 `dimension == 1` 硬编码）。
///
/// Data-driven per-dimension gameplay & physics capability flags.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DimensionCapabilities {
    pub ultrawarm: bool,
    pub water_evaporates: bool,
    pub lava_fast_flow: bool,
    pub lava_flow_push_strength: f32,
    /// 该维度里火焰是否永不熄灭（末地基岩的永燃属于维度能力，不是方块数据）。
    ///
    /// Whether fire never dies in this dimension (End bedrock's eternal fire is a
    /// dimension capability, not block data).
    pub eternal_fire: bool,
    pub natural: bool,
    pub bed_works: bool,
    pub respawn_anchor_works: bool,
    pub has_skylight: bool,
    pub has_ceiling: bool,
    pub piglin_safe: bool,
    pub raids_enabled: bool,
}

impl Default for DimensionCapabilities {
    fn default() -> Self {
        Self {
            ultrawarm: false,
            water_evaporates: false,
            lava_fast_flow: false,
            lava_flow_push_strength: 0.0023,
            eternal_fire: false,
            natural: true,
            bed_works: true,
            respawn_anchor_works: false,
            has_skylight: true,
            has_ceiling: false,
            piglin_safe: false,
            raids_enabled: true,
        }
    }
}

/// 跨维度传送目标平台类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnPlatformKind {
    #[default]
    None,
    ObsidianPlatform,
}

/// 维度传送门链接配置。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortalLinkSpec {
    pub nether_portal_target: Option<String>,
    pub end_portal_target: Option<String>,
    /// 自定义传送门通道映射（`channel -> target_dimension_identifier`）。
    pub links: BTreeMap<String, String>,
    pub spawn_platform: SpawnPlatformKind,
}

impl PortalLinkSpec {
    /// 根据传送门通道名称（如 `"nether"`、`"end"` 或自定义键）解析目标维度标识符。
    pub fn resolve_target(&self, channel: &str) -> Option<&str> {
        if let Some(target) = self.links.get(channel) {
            return Some(target.as_str());
        }
        match channel {
            "nether" => self.nether_portal_target.as_deref(),
            "end" => self.end_portal_target.as_deref(),
            _ => None,
        }
    }
}

/// 编译校验后的不可变维度定义。
///
/// Validated immutable compiled dimension definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DimensionType {
    pub type_id: DimensionTypeId,
    pub identifier: String,
    pub wire_dimension_id: i32,
    pub visual_kind: DimensionVisualKind,
    pub min_y: i32,
    pub max_y: i32,
    pub logical_height: i32,
    pub coordinate_scale: f64,
    pub storage: DimensionStorageSpec,
    pub worldgen: DimensionWorldgenSpec,
    pub capabilities: DimensionCapabilities,
    pub portal: PortalLinkSpec,
}

impl DimensionType {
    /// 竖直方块边界 `[min_y, max_y]`（含两端）。
    #[inline]
    pub const fn bounds(&self) -> (i32, i32) {
        (self.min_y, self.max_y)
    }

    /// 写入 LevelDB 区块键使用的维度数值。
    #[inline]
    pub const fn leveldb_dimension_id(&self) -> i32 {
        self.storage.leveldb_dimension_id
    }

    /// `<world_dir>/dimensions/<namespace>/<name>` 相对路径（`SplitDb` 用）。
    pub fn split_db_relative_dir(&self) -> PathBuf {
        let (ns, name) = self
            .identifier
            .split_once(':')
            .unwrap_or(("minecraft", self.identifier.as_str()));
        let sanitized_name = name.replace('/', "_");
        PathBuf::from("dimensions").join(ns).join(sanitized_name)
    }

    /// 原版主世界内置定义（供无版本包的隔离单测回退）。
    pub fn vanilla_overworld() -> Self {
        Self {
            type_id: DimensionTypeId::OVERWORLD,
            identifier: "minecraft:overworld".to_string(),
            wire_dimension_id: DIMENSION_OVERWORLD,
            visual_kind: DimensionVisualKind::Overworld,
            min_y: OVERWORLD_MIN_Y,
            max_y: OVERWORLD_MAX_Y,
            logical_height: OVERWORLD_MAX_Y - OVERWORLD_MIN_Y + 1,
            coordinate_scale: 1.0,
            storage: DimensionStorageSpec {
                mode: DimensionStorageMode::SingleDb,
                leveldb_dimension_id: DIMENSION_OVERWORLD,
                folder_name: Some("OverWorld".to_string()),
            },
            worldgen: DimensionWorldgenSpec {
                generator_kind: DimensionWorldgenKind::Noise,
                noise_settings: Some("minecraft:overworld".to_string()),
                fixed_biome: None,
            },
            capabilities: DimensionCapabilities::default(),
            portal: PortalLinkSpec {
                nether_portal_target: Some("minecraft:the_nether".to_string()),
                end_portal_target: Some("minecraft:the_end".to_string()),
                links: BTreeMap::new(),
                spawn_platform: SpawnPlatformKind::None,
            },
        }
    }

    /// 原版下界内置定义（供无版本包的隔离单测回退）。
    pub fn vanilla_the_nether() -> Self {
        Self {
            type_id: DimensionTypeId::THE_NETHER,
            identifier: "minecraft:the_nether".to_string(),
            wire_dimension_id: DIMENSION_NETHER,
            visual_kind: DimensionVisualKind::Nether,
            min_y: NETHER_MIN_Y,
            max_y: NETHER_MAX_Y,
            logical_height: NETHER_MAX_Y - NETHER_MIN_Y + 1,
            coordinate_scale: 8.0,
            storage: DimensionStorageSpec {
                mode: DimensionStorageMode::SingleDb,
                leveldb_dimension_id: DIMENSION_NETHER,
                folder_name: Some("TheNether".to_string()),
            },
            worldgen: DimensionWorldgenSpec {
                generator_kind: DimensionWorldgenKind::Noise,
                noise_settings: Some("minecraft:nether".to_string()),
                fixed_biome: None,
            },
            capabilities: DimensionCapabilities {
                ultrawarm: true,
                water_evaporates: true,
                lava_fast_flow: true,
                lava_flow_push_strength: 0.007,
                eternal_fire: false,
                natural: false,
                bed_works: false,
                respawn_anchor_works: true,
                has_skylight: false,
                has_ceiling: true,
                piglin_safe: true,
                raids_enabled: false,
            },
            portal: PortalLinkSpec {
                nether_portal_target: Some("minecraft:overworld".to_string()),
                end_portal_target: None,
                links: BTreeMap::new(),
                spawn_platform: SpawnPlatformKind::None,
            },
        }
    }

    /// 原版末地内置定义（供无版本包的隔离单测回退）。
    pub fn vanilla_the_end() -> Self {
        Self {
            type_id: DimensionTypeId::THE_END,
            identifier: "minecraft:the_end".to_string(),
            wire_dimension_id: DIMENSION_END,
            visual_kind: DimensionVisualKind::TheEnd,
            min_y: END_MIN_Y,
            max_y: END_MAX_Y,
            logical_height: END_MAX_Y - END_MIN_Y + 1,
            coordinate_scale: 1.0,
            storage: DimensionStorageSpec {
                mode: DimensionStorageMode::SingleDb,
                leveldb_dimension_id: DIMENSION_END,
                folder_name: Some("TheEnd".to_string()),
            },
            worldgen: DimensionWorldgenSpec {
                generator_kind: DimensionWorldgenKind::Noise,
                noise_settings: Some("minecraft:end".to_string()),
                fixed_biome: None,
            },
            capabilities: DimensionCapabilities {
                ultrawarm: false,
                water_evaporates: false,
                lava_fast_flow: false,
                lava_flow_push_strength: 0.0023,
                // 末地基岩上的火永不熄灭（原版行为）。
                // Fire on End bedrock never dies (vanilla behaviour).
                eternal_fire: true,
                natural: false,
                bed_works: false,
                respawn_anchor_works: false,
                has_skylight: false,
                has_ceiling: false,
                piglin_safe: false,
                raids_enabled: true,
            },
            portal: PortalLinkSpec {
                nether_portal_target: None,
                end_portal_target: Some("minecraft:overworld".to_string()),
                links: BTreeMap::new(),
                spawn_platform: SpawnPlatformKind::ObsidianPlatform,
            },
        }
    }

    /// 按传统数值维度 `0 | 1 | 2` 取原版回退定义。
    pub fn vanilla_fallback_for_wire(wire_dim: i32) -> Self {
        match wire_dim {
            DIMENSION_NETHER => Self::vanilla_the_nether(),
            DIMENSION_END => Self::vanilla_the_end(),
            _ => Self::vanilla_overworld(),
        }
    }
}

/// SplitDb 维度目录 `dimension.json` 描述符（防止重开时高度/生成器静默漂移）。
///
/// Persisted descriptor under `<world>/dimensions/<ns>/<name>/dimension.json`
/// verifying vertical bounds and identity across restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DimensionDiskDescriptor {
    pub schema_version: u32,
    pub identifier: String,
    pub min_y: i32,
    pub max_y: i32,
    pub seed: i64,
    pub noise_settings: Option<String>,
}

/// 从 `sc_packloader` 传入的原始维度源文件。
#[derive(Clone, Debug)]
pub struct DimensionCompileInput {
    pub relative_key: String,
    pub source_path: String,
    pub pack_name: String,
    pub layer_order: u32,
    pub raw_bytes: Vec<u8>,
}

/// 维度编译失败错误（Fail-Closed）。
#[derive(Debug, ScError)]
pub enum DimensionCompileError {
    #[sc_error(code = "world.dimension.compile")]
    InvalidDefinition {
        detail: String,
        site: ScSite,
    },
}

impl DimensionCompileError {
    #[track_caller]
    fn invalid(detail: impl Into<String>) -> Self {
        Self::InvalidDefinition {
            detail: detail.into(),
            site: capture_site(),
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::InvalidDefinition { detail, .. } => detail,
        }
    }
}

impl Display for DimensionCompileError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidDefinition { detail, site } => {
                write!(f, "[world.dimension.compile] {detail} (at {site})")
            }
        }
    }
}

impl std::error::Error for DimensionCompileError {}

#[derive(Deserialize)]
struct RawDimensionDocument {
    format_version: String,
    #[serde(rename = "sc:dimension")]
    dimension: RawDimensionBody,
}

#[derive(Deserialize)]
struct RawDimensionBody {
    description: RawDimensionDescription,
    bounds: RawDimensionBounds,
    #[serde(default = "default_coordinate_scale")]
    coordinate_scale: f64,
    storage: RawDimensionStorage,
    #[serde(default)]
    worldgen: RawDimensionWorldgen,
    #[serde(default)]
    capabilities: DimensionCapabilities,
    #[serde(default)]
    portal: PortalLinkSpec,
}

const fn default_coordinate_scale() -> f64 {
    1.0
}

#[derive(Deserialize)]
struct RawDimensionDescription {
    identifier: String,
    wire_dimension_id: i32,
    #[serde(default)]
    visual_kind: Option<DimensionVisualKind>,
}

#[derive(Deserialize)]
struct RawDimensionBounds {
    min_y: i32,
    max_y: i32,
    #[serde(default)]
    logical_height: Option<i32>,
}

#[derive(Deserialize)]
struct RawDimensionStorage {
    mode: DimensionStorageMode,
    #[serde(default)]
    leveldb_dimension_id: Option<i32>,
    #[serde(default)]
    folder_name: Option<String>,
}

#[derive(Deserialize)]
struct RawDimensionWorldgen {
    #[serde(default = "default_worldgen_kind")]
    generator_kind: DimensionWorldgenKind,
    #[serde(default)]
    noise_settings: Option<String>,
    #[serde(default)]
    fixed_biome: Option<String>,
}

impl Default for RawDimensionWorldgen {
    fn default() -> Self {
        Self {
            generator_kind: DimensionWorldgenKind::Noise,
            noise_settings: None,
            fixed_biome: None,
        }
    }
}

const fn default_worldgen_kind() -> DimensionWorldgenKind {
    DimensionWorldgenKind::Noise
}

/// 全局编译后的不可变维度注册表快照（ECS Resource）。
///
/// Immutable compiled dimension registry snapshot published at startup.
/// O(1) lookup by [`DimensionTypeId`] and identifier; carries a deterministic
/// 64-bit fingerprint.
#[derive(Resource, Clone, Debug)]
pub struct DimensionRegistrySnapshot {
    inner: Arc<DimensionRegistryInner>,
}

#[derive(Debug)]
struct DimensionRegistryInner {
    types: Vec<DimensionType>,
    by_identifier: HashMap<String, DimensionTypeId>,
    fingerprint: u64,
}

impl Default for DimensionRegistrySnapshot {
    fn default() -> Self {
        Self::vanilla_builtin()
    }
}

impl DimensionRegistrySnapshot {
    /// 构建内置原版三维度快照（供独立单元测试或无自定义包场景使用）。
    pub fn vanilla_builtin() -> Self {
        let types = vec![
            DimensionType::vanilla_overworld(),
            DimensionType::vanilla_the_nether(),
            DimensionType::vanilla_the_end(),
        ];
        Self::from_validated_vec(types)
    }

    /// 从 `sc_packloader` 的分层维度定义输入编译并严格校验注册表（Fail-Closed）。
    pub fn compile(
        inputs: &[DimensionCompileInput],
        pre_errors: &[String],
    ) -> Result<Self, DimensionCompileError> {
        if let Some(first) = pre_errors.first() {
            return Err(DimensionCompileError::invalid(format!(
                "version pack dimension pre-load error: {first}"
            )));
        }
        if inputs.is_empty() {
            return Err(DimensionCompileError::invalid(
                "dimension bundle contains no definitions",
            ));
        }
        if inputs.len() > MAX_DIMENSION_DEFINITIONS {
            return Err(DimensionCompileError::invalid(format!(
                "dimension count {} exceeds limit {MAX_DIMENSION_DEFINITIONS}",
                inputs.len()
            )));
        }

        let mut sorted: Vec<&DimensionCompileInput> = inputs.iter().collect();
        sorted.sort_by(|a, b| {
            a.layer_order
                .cmp(&b.layer_order)
                .then_with(|| a.relative_key.cmp(&b.relative_key))
                .then_with(|| a.source_path.cmp(&b.source_path))
        });

        struct StagedDimension {
            layer_order: u32,
            source_label: String,
            dim: DimensionType,
        }

        let mut by_ident: BTreeMap<String, StagedDimension> = BTreeMap::new();

        for input in sorted {
            let source_label = format!("{}:{}", input.pack_name, input.source_path);
            let doc: RawDimensionDocument = serde_json::from_slice(&input.raw_bytes)
                .map_err(|e| DimensionCompileError::invalid(format!("{source_label}: {e}")))?;

            if doc.format_version.trim().is_empty() {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: format_version must not be empty"
                )));
            }

            let body = doc.dimension;
            let identifier = body.description.identifier.trim().to_string();
            validate_namespaced_identifier(&identifier, &source_label)?;

            let wire_dim = body.description.wire_dimension_id;
            let derived_visual =
                DimensionVisualKind::from_wire_dimension_id(wire_dim).ok_or_else(|| {
                    DimensionCompileError::invalid(format!(
                        "{source_label}: invalid wire_dimension_id {wire_dim} (must be 0, 1, or 2)"
                    ))
                })?;
            let visual_kind = body.description.visual_kind.unwrap_or(derived_visual);
            if visual_kind.expected_wire_dimension_id() != wire_dim {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: visual_kind {visual_kind:?} disagrees with wire_dimension_id {wire_dim}"
                )));
            }

            let min_y = body.bounds.min_y;
            let max_y = body.bounds.max_y;
            if min_y < MIN_ALLOWED_DIMENSION_Y
                || max_y > MAX_ALLOWED_DIMENSION_Y
                || min_y >= max_y
            {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: invalid vertical bounds [{min_y}, {max_y}]"
                )));
            }
            let subchunk = SUBCHUNK_SIZE;
            if min_y.rem_euclid(subchunk) != 0 || (max_y + 1).rem_euclid(subchunk) != 0 {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: vertical bounds [{min_y}, {max_y}] must align to 16-block subchunks (min_y % 16 == 0 and (max_y + 1) % 16 == 0)"
                )));
            }
            let total_height = max_y - min_y + 1;
            let logical_height = body.bounds.logical_height.unwrap_or(total_height);
            if logical_height < subchunk || logical_height > total_height {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: logical_height {logical_height} out of range [{subchunk}, {total_height}]"
                )));
            }

            if !body.coordinate_scale.is_finite()
                || body.coordinate_scale < 0.0001
                || body.coordinate_scale > 10_000.0
            {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: coordinate_scale {} must be finite and within [0.0001, 10000.0]",
                    body.coordinate_scale
                )));
            }

            let push = body.capabilities.lava_flow_push_strength;
            if !push.is_finite() || !(0.0..=1.0).contains(&push) {
                return Err(DimensionCompileError::invalid(format!(
                    "{source_label}: lava_flow_push_strength {push} must be finite and in [0.0, 1.0]"
                )));
            }

            if let Some(folder) = body.storage.folder_name.as_deref() {
                if folder.is_empty()
                    || folder.contains('/')
                    || folder.contains('\\')
                    || folder.contains("..")
                {
                    return Err(DimensionCompileError::invalid(format!(
                        "{source_label}: invalid storage.folder_name {folder:?}"
                    )));
                }
            }

            let leveldb_dimension_id = match body.storage.mode {
                DimensionStorageMode::SingleDb => {
                    let id = body.storage.leveldb_dimension_id.ok_or_else(|| {
                        DimensionCompileError::invalid(format!(
                            "{source_label}: single_db storage requires storage.leveldb_dimension_id"
                        ))
                    })?;
                    if !(0..=2).contains(&id) {
                        return Err(DimensionCompileError::invalid(format!(
                            "{source_label}: single_db leveldb_dimension_id {id} must be 0, 1, or 2"
                        )));
                    }
                    id
                }
                DimensionStorageMode::SplitDb => body.storage.leveldb_dimension_id.unwrap_or(0),
            };

            if let Some(existing) = by_ident.get(&identifier) {
                if existing.layer_order == input.layer_order {
                    return Err(DimensionCompileError::invalid(format!(
                        "{source_label}: duplicate dimension identifier '{identifier}' in layer {} (previously defined by {})",
                        input.layer_order, existing.source_label
                    )));
                }
            }

            let compiled = DimensionType {
                type_id: DimensionTypeId(0),
                identifier: identifier.clone(),
                wire_dimension_id: wire_dim,
                visual_kind,
                min_y,
                max_y,
                logical_height,
                coordinate_scale: body.coordinate_scale,
                storage: DimensionStorageSpec {
                    mode: body.storage.mode,
                    leveldb_dimension_id,
                    folder_name: body.storage.folder_name,
                },
                worldgen: DimensionWorldgenSpec {
                    generator_kind: body.worldgen.generator_kind,
                    noise_settings: body.worldgen.noise_settings,
                    fixed_biome: body.worldgen.fixed_biome,
                },
                capabilities: body.capabilities,
                portal: body.portal,
            };

            by_ident.insert(
                identifier,
                StagedDimension {
                    layer_order: input.layer_order,
                    source_label,
                    dim: compiled,
                },
            );
        }

        if !by_ident.contains_key("minecraft:overworld") {
            return Err(DimensionCompileError::invalid(
                "dimension registry missing required 'minecraft:overworld'",
            ));
        }

        // Verify SingleDb LevelDB dimension keys do not collide across distinct dimensions.
        let mut seen_single_db_ids: HashSet<i32> = HashSet::new();
        for staged in by_ident.values() {
            if staged.dim.storage.mode == DimensionStorageMode::SingleDb
                && !seen_single_db_ids.insert(staged.dim.storage.leveldb_dimension_id)
            {
                return Err(DimensionCompileError::invalid(format!(
                    "{} ('{}'): duplicate single_db leveldb_dimension_id {}",
                    staged.source_label,
                    staged.dim.identifier,
                    staged.dim.storage.leveldb_dimension_id
                )));
            }
        }

        // Verify all portal target links point to known registered dimensions.
        for staged in by_ident.values() {
            for (kind, target) in [
                ("nether_portal_target", &staged.dim.portal.nether_portal_target),
                ("end_portal_target", &staged.dim.portal.end_portal_target),
            ] {
                if let Some(target_ident) = target {
                    if !by_ident.contains_key(target_ident) {
                        return Err(DimensionCompileError::invalid(format!(
                            "{} ('{}'): portal.{kind} references unknown dimension '{target_ident}'",
                            staged.source_label, staged.dim.identifier
                        )));
                    }
                }
            }
            for (channel, target_ident) in &staged.dim.portal.links {
                if !by_ident.contains_key(target_ident) {
                    return Err(DimensionCompileError::invalid(format!(
                        "{} ('{}'): portal.links['{channel}'] references unknown dimension '{target_ident}'",
                        staged.source_label, staged.dim.identifier
                    )));
                }
            }
        }

        let mut ordered: Vec<DimensionType> = by_ident.into_values().map(|s| s.dim).collect();
        ordered.sort_by(|a, b| {
            canonical_sort_rank(&a.identifier)
                .cmp(&canonical_sort_rank(&b.identifier))
                .then_with(|| a.identifier.cmp(&b.identifier))
        });

        for (idx, dim) in ordered.iter_mut().enumerate() {
            dim.type_id = DimensionTypeId(idx as u16);
        }

        Ok(Self::from_validated_vec(ordered))
    }

    fn from_validated_vec(types: Vec<DimensionType>) -> Self {
        let mut by_identifier = HashMap::with_capacity(types.len());
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for dim in &types {
            by_identifier.insert(dim.identifier.clone(), dim.type_id);
            mix(&mut hash, &dim.type_id.0.to_le_bytes());
            mix(&mut hash, dim.identifier.as_bytes());
            mix(&mut hash, &dim.wire_dimension_id.to_le_bytes());
            mix(&mut hash, &dim.min_y.to_le_bytes());
            mix(&mut hash, &dim.max_y.to_le_bytes());
            mix(&mut hash, &dim.coordinate_scale.to_bits().to_le_bytes());
            mix(
                &mut hash,
                &dim.storage.leveldb_dimension_id.to_le_bytes(),
            );
            mix(&mut hash, &[dim.capabilities.ultrawarm as u8]);
            mix(&mut hash, &[dim.capabilities.water_evaporates as u8]);
            mix(&mut hash, &[dim.capabilities.lava_fast_flow as u8]);
        }

        Self {
            inner: Arc::new(DimensionRegistryInner {
                types,
                by_identifier,
                fingerprint: hash,
            }),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.types.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.types.is_empty()
    }

    #[inline]
    pub fn fingerprint(&self) -> u64 {
        self.inner.fingerprint
    }

    #[inline]
    pub fn get(&self, id: DimensionTypeId) -> Option<&DimensionType> {
        self.inner.types.get(id.0 as usize)
    }

    #[inline]
    pub fn by_identifier(&self, identifier: &str) -> Option<&DimensionType> {
        let id = self.inner.by_identifier.get(identifier).copied()?;
        self.get(id)
    }

    /// 查找指定数字维度 id 对应的注册条目（优先匹配原版同名维度 `minecraft:overworld`/`the_nether`/`the_end`）。
    pub fn by_wire_dimension_legacy(&self, wire_dim: i32) -> Option<&DimensionType> {
        let canonical = match wire_dim {
            DIMENSION_OVERWORLD => Some("minecraft:overworld"),
            DIMENSION_NETHER => Some("minecraft:the_nether"),
            DIMENSION_END => Some("minecraft:the_end"),
            _ => None,
        };
        if let Some(ident) = canonical {
            if let Some(found) = self.by_identifier(ident) {
                return Some(found);
            }
        }
        self.inner
            .types
            .iter()
            .find(|dim| dim.wire_dimension_id == wire_dim)
    }

    pub fn overworld(&self) -> &DimensionType {
        self.by_identifier("minecraft:overworld")
            .unwrap_or_else(|| &self.inner.types[0])
    }

    pub fn iter(&self) -> impl Iterator<Item = &DimensionType> {
        self.inner.types.iter()
    }
}

fn canonical_sort_rank(identifier: &str) -> u8 {
    match identifier {
        "minecraft:overworld" => 0,
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => 3,
    }
}

fn validate_namespaced_identifier(
    ident: &str,
    source_label: &str,
) -> Result<(), DimensionCompileError> {
    if ident.is_empty() || ident.len() > 128 {
        return Err(DimensionCompileError::invalid(format!(
            "{source_label}: identifier '{ident}' length must be 1..=128"
        )));
    }
    let Some((ns, path)) = ident.split_once(':') else {
        return Err(DimensionCompileError::invalid(format!(
            "{source_label}: identifier '{ident}' must be namespaced (namespace:path)"
        )));
    };
    let valid_ns = !ns.is_empty()
        && ns
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'));
    let valid_path = !path.is_empty()
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains("//")
        && path
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'/'));
    if !valid_ns || !valid_path {
        return Err(DimensionCompileError::invalid(format!(
            "{source_label}: invalid characters in dimension identifier '{ident}'"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_json(ident: &str, wire_dim: i32, min_y: i32, max_y: i32, mode: &str) -> Vec<u8> {
        let leveldb_part = if mode == "single_db" {
            format!(r#","leveldb_dimension_id":{wire_dim}"#)
        } else {
            String::new()
        };
        serde_json::to_vec(&serde_json::json!({
            "format_version": "1.26.40",
            "sc:dimension": {
                "description": {
                    "identifier": ident,
                    "wire_dimension_id": wire_dim
                },
                "bounds": {
                    "min_y": min_y,
                    "max_y": max_y
                },
                "coordinate_scale": 1.0,
                "storage": serde_json::from_str::<serde_json::Value>(&format!(
                    r#"{{"mode":"{mode}"{leveldb_part}}}"#
                )).unwrap(),
                "worldgen": {
                    "generator_kind": "noise"
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn compiles_vanilla_and_custom_dimensions_with_dense_ids() {
        let custom_json = br#"{
          "format_version": "1.26.40",
          "sc:dimension": {
            "description": {
              "identifier": "custom:lava_sky",
              "wire_dimension_id": 0,
              "visual_kind": "overworld"
            },
            "bounds": {
              "min_y": 0,
              "max_y": 255,
              "logical_height": 256
            },
            "coordinate_scale": 2.0,
            "storage": {
              "mode": "split_db"
            },
            "worldgen": {
              "generator_kind": "noise",
              "noise_settings": "minecraft:overworld"
            },
            "capabilities": {
              "ultrawarm": true,
              "water_evaporates": true,
              "lava_fast_flow": true,
              "lava_flow_push_strength": 0.007
            },
            "portal": {
              "nether_portal_target": "minecraft:overworld"
            }
          }
        }"#;

        let snapshot = DimensionRegistrySnapshot::compile(
            &[
                DimensionCompileInput {
                    relative_key: "overworld".into(),
                    source_path: "definitions/dimensions/overworld.json".into(),
                    pack_name: "vanilla".into(),
                    layer_order: 0,
                    raw_bytes: minimal_json("minecraft:overworld", 0, -64, 319, "single_db"),
                },
                DimensionCompileInput {
                    relative_key: "the_nether".into(),
                    source_path: "definitions/dimensions/the_nether.json".into(),
                    pack_name: "vanilla".into(),
                    layer_order: 0,
                    raw_bytes: minimal_json("minecraft:the_nether", 1, 0, 127, "single_db"),
                },
                DimensionCompileInput {
                    relative_key: "the_end".into(),
                    source_path: "definitions/dimensions/the_end.json".into(),
                    pack_name: "vanilla".into(),
                    layer_order: 0,
                    raw_bytes: minimal_json("minecraft:the_end", 2, 0, 255, "single_db"),
                },
                DimensionCompileInput {
                    relative_key: "custom_lava_sky".into(),
                    source_path: "dimensions/custom_lava_sky.json".into(),
                    pack_name: "custom_bp".into(),
                    layer_order: 1,
                    raw_bytes: custom_json.to_vec(),
                },
            ],
            &[],
        )
        .expect("valid dimension bundle should compile");

        assert_eq!(snapshot.len(), 4);
        assert_eq!(
            snapshot.by_identifier("minecraft:overworld").unwrap().type_id,
            DimensionTypeId::OVERWORLD
        );
        assert_eq!(
            snapshot.by_identifier("minecraft:the_nether").unwrap().type_id,
            DimensionTypeId::THE_NETHER
        );
        assert_eq!(
            snapshot.by_identifier("minecraft:the_end").unwrap().type_id,
            DimensionTypeId::THE_END
        );
        let custom = snapshot.by_identifier("custom:lava_sky").unwrap();
        assert_eq!(custom.type_id, DimensionTypeId(3));
        assert_eq!(custom.wire_dimension_id, 0);
        assert!(custom.capabilities.water_evaporates);
        assert!(custom.capabilities.lava_fast_flow);
        assert_eq!(custom.bounds(), (0, 255));
        assert_eq!(
            custom.split_db_relative_dir(),
            PathBuf::from("dimensions").join("custom").join("lava_sky")
        );
    }

    #[test]
    fn invalid_bounds_scale_and_colliding_storage_fail_closed() {
        // Non-subchunk-aligned max_y fails.
        let err = DimensionRegistrySnapshot::compile(
            &[DimensionCompileInput {
                relative_key: "overworld".into(),
                source_path: "overworld.json".into(),
                pack_name: "vanilla".into(),
                layer_order: 0,
                raw_bytes: minimal_json("minecraft:overworld", 0, -64, 300, "single_db"),
            }],
            &[],
        )
        .unwrap_err();
        assert!(err.detail().contains("align to 16-block"), "{err}");

        // Colliding single_db leveldb_dimension_id fails.
        let err = DimensionRegistrySnapshot::compile(
            &[
                DimensionCompileInput {
                    relative_key: "overworld".into(),
                    source_path: "overworld.json".into(),
                    pack_name: "vanilla".into(),
                    layer_order: 0,
                    raw_bytes: minimal_json("minecraft:overworld", 0, -64, 319, "single_db"),
                },
                DimensionCompileInput {
                    relative_key: "dup".into(),
                    source_path: "dup.json".into(),
                    pack_name: "vanilla".into(),
                    layer_order: 0,
                    raw_bytes: minimal_json("custom:dup", 0, 0, 255, "single_db"),
                },
            ],
            &[],
        )
        .unwrap_err();
        assert!(err.detail().contains("duplicate single_db"), "{err}");

        // Broken portal target fails closed.
        let bad_portal = br#"{
          "format_version": "1.26.40",
          "sc:dimension": {
            "description": { "identifier": "minecraft:overworld", "wire_dimension_id": 0 },
            "bounds": { "min_y": -64, "max_y": 319 },
            "storage": { "mode": "single_db", "leveldb_dimension_id": 0 },
            "portal": { "nether_portal_target": "custom:missing" }
          }
        }"#;
        let err = DimensionRegistrySnapshot::compile(
            &[DimensionCompileInput {
                relative_key: "overworld".into(),
                source_path: "overworld.json".into(),
                pack_name: "vanilla".into(),
                layer_order: 0,
                raw_bytes: bad_portal.to_vec(),
            }],
            &[],
        )
        .unwrap_err();
        assert!(err.detail().contains("unknown dimension"), "{err}");
    }
}
