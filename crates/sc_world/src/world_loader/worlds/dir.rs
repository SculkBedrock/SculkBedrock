use crate::data_reader::{WorldDataReader, WorldDataReaderError};
use crate::leveldb::LevelDbWorldStorage;
use crate::manager::MinecraftWorldId;
use crate::storage::{NoSaveWorldStorage, WorldChunkProvider, WorldStorage};
use crate::world::MinecraftWorld;
use log::{info, warn};
use sc_binary::{ByteReader, ByteWriter};
use sc_log::t_log;
use sc_nbt::local::BedrockLocalNbt;
use sc_nbt::reader::NbtReader;
use sc_nbt::writer::NbtWriter;
use sc_nbt::NbtValue;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

/// `db` 目录是否已含 LevelDB 状态。
///
/// Whether a `db` directory already holds LevelDB state.
///
/// LevelDB 自身的产物是 `CURRENT`、`MANIFEST-*` 与 `*.log`；`LOCK` 和
/// `LOG` 由失败/空的打开尝试创建，不携带存档数据。
///
/// LevelDB's own artifacts are `CURRENT`, `MANIFEST-*` and `*.log`; `LOCK` and
/// `LOG` are created by a failed/empty open attempt and carry no save data.
fn directory_has_database_state(db_path: &std::path::Path) -> bool {
    let Ok(entries) = fs::read_dir(db_path) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("CURRENT")
            || name.starts_with("MANIFEST")
            || name.ends_with(".log")
            || name.ends_with(".ldb")
            || name.ends_with(".sst")
    })
}

/// 构建一个全新的 `level.dat` NBT 根值。
///
/// Builds a brand-new `level.dat` NBT root.
///
/// 只写 Bedrock 存档头里**必需**的字段（即 `MinecraftWorldData` 中既没有
/// `serde_inline_default` 也没有 `serde(default)` 的那些），其余由 serde
/// 默认值补齐。数值取原版"新建世界"的默认，布尔统一写成 `Byte(0|1)`
/// （`deserialize_nbt_bool` 按 `i8` 读取）。
///
/// Only the fields the reader cannot default are written (those without
/// `serde_inline_default`/`serde(default)` in `MinecraftWorldData`); everything
/// else falls back to serde defaults. Values mirror a freshly created vanilla
/// world, and booleans are `Byte(0|1)` because `deserialize_nbt_bool` reads an
/// `i8`.
///
/// - `name`: 世界名（写进 `LevelName`）
/// - `seed`: 世界种子（写进 `RandomSeed`）
pub fn default_level_dat(name: &str, seed: i64) -> NbtValue {
    use sc_nbt::compound::CompoundNbt;

    let mut c = CompoundNbt::new(None);
    let bool_ = |v: bool| NbtValue::Byte(if v { 1 } else { 0 });

    // ── 身份与出生点 ──────────────────────────────────────────────────────
    c.insert("LevelName", NbtValue::String(name.to_string()));
    c.insert("RandomSeed", NbtValue::Long(seed));
    c.insert("SpawnX", NbtValue::Int(0));
    // 32767 是 Bedrock 的"出生点未设置"哨兵：加载期按地表扫描重新校准。
    c.insert("SpawnY", NbtValue::Int(32767));
    c.insert("SpawnZ", NbtValue::Int(0));
    c.insert("LimitedWorldOriginX", NbtValue::Int(0));
    c.insert("LimitedWorldOriginY", NbtValue::Int(0));
    c.insert("LimitedWorldOriginZ", NbtValue::Int(0));
    c.insert("limitedWorldDepth", NbtValue::Int(16));
    c.insert("limitedWorldWidth", NbtValue::Int(16));
    c.insert("Generator", NbtValue::Int(1));
    c.insert("Difficulty", NbtValue::Int(1));
    c.insert("StorageVersion", NbtValue::Int(10));
    c.insert("WorldVersion", NbtValue::Int(1));
    c.insert("InventoryVersion", NbtValue::String(String::new()));
    c.insert("NetworkVersion", NbtValue::Int(0));
    c.insert("lastOpenedWithVersion", NbtValue::List(vec![]));
    c.insert("MinimumCompatibleClientVersion", NbtValue::List(vec![]));

    // ── 时间与天气 ────────────────────────────────────────────────────────
    c.insert("Time", NbtValue::Long(0));
    c.insert("currentTick", NbtValue::Long(0));
    c.insert("LastPlayed", NbtValue::Long(0));
    c.insert("worldStartCount", NbtValue::Long(0));
    c.insert("daylightCycle", NbtValue::Int(0));
    c.insert("rainLevel", NbtValue::Float(0.0));
    c.insert("rainTime", NbtValue::Int(0));
    c.insert("lightningLevel", NbtValue::Float(0.0));
    c.insert("lightningTime", NbtValue::Int(0));

    // ── 多人/权限/平台 ────────────────────────────────────────────────────
    c.insert("LANBroadcast", bool_(true));
    c.insert("LANBroadcastIntent", bool_(true));
    c.insert("MultiplayerGame", bool_(true));
    c.insert("MultiplayerGameIntent", bool_(true));
    c.insert("XBLBroadcastIntent", NbtValue::Int(0));
    c.insert("Platform", NbtValue::Int(0));
    c.insert("PlatformBroadcastIntent", NbtValue::Int(0));
    c.insert("permissionsLevel", NbtValue::Int(1));
    c.insert("playerPermissionsLevel", NbtValue::Int(1));
    c.insert("prid", NbtValue::String(String::new()));
    c.insert("serverChunkTickRange", NbtValue::Int(4));

    // ── 玩法开关（全部取"新建世界"默认）──────────────────────────────────
    c.insert("cheatsEnabled", bool_(false));
    c.insert("commandsEnabled", bool_(true));
    c.insert("bonusChestEnabled", bool_(false));
    c.insert("bonusChestSpawned", bool_(false));
    c.insert("SpawnV1Villagers", bool_(false));
    c.insert("spawnMobs", bool_(true));
    c.insert("startWithMapEnabled", bool_(false));
    c.insert("texturePacksRequired", bool_(false));
    c.insert("recipesunlock", bool_(true));
    c.insert("requiresCopiedPackRemovalCheck", bool_(false));
    c.insert("immutableWorld", bool_(false));
    c.insert("isRandomSeedAllowed", bool_(true));
    c.insert("BiomeOverride", NbtValue::String(String::new()));
    c.insert("CenterMapsToOrigin", bool_(false));
    c.insert("ConfirmedPlatformLockedContent", bool_(false));

    // ── 编辑器/模板来源标记 ───────────────────────────────────────────────
    c.insert("editorWorldType", NbtValue::Int(0));
    c.insert("eduOffer", NbtValue::Int(0));
    c.insert("educationFeaturesEnabled", bool_(false));
    c.insert("hasBeenLoadedInCreative", bool_(false));
    c.insert("hasLockedBehaviorPack", bool_(false));
    c.insert("hasLockedResourcePack", bool_(false));
    c.insert("isCreatedInEditor", bool_(false));
    c.insert("isExportedFromEditor", bool_(false));
    c.insert("isFromLockedTemplate", bool_(false));
    c.insert("isFromWorldTemplate", bool_(false));
    c.insert("isSingleUseWorld", bool_(false));
    c.insert("isWorldTemplateOptionLocked", bool_(false));

    NbtValue::Compound(c)
}

/// 把 NBT 根值编码成 `level.dat` 字节（8 字节头 + little-endian NBT）。
///
/// Encodes the NBT root into `level.dat` bytes (8-byte header + little-endian NBT).
///
/// 头部沿用 Bedrock 的 `[version = 10][nbt_len]` 布局；读取侧只跳过这 8 个字节，
/// 但客户端与外部工具会校验版本号。
///
/// The header keeps Bedrock's `[version = 10][nbt_len]` layout; the reader only
/// skips these 8 bytes, but clients and external tools validate the version.
fn encode_level_dat(root: &NbtValue) -> Result<Vec<u8>, WorldDataReaderError> {
    let mut body = ByteWriter::new();
    NbtWriter::from_writer(&mut body)
        .write::<BedrockLocalNbt>(root)
        .map_err(WorldDataReaderError::io)?;
    let payload = body.as_slice();
    let mut out = ByteWriter::new();
    out.write(&10u32.to_le_bytes())
        .map_err(WorldDataReaderError::io)?;
    out.write(&(payload.len() as u32).to_le_bytes())
        .map_err(WorldDataReaderError::io)?;
    out.write(payload).map_err(WorldDataReaderError::io)?;
    Ok(out.as_slice().to_vec())
}

/// 写出 `level.dat`。
///
/// Writes `level.dat`.
fn write_level_dat(
    path: &std::path::Path,
    root: &NbtValue,
) -> Result<(), WorldDataReaderError> {
    let bytes = encode_level_dat(root)?;
    fs::write(path, bytes).map_err(WorldDataReaderError::io)
}

pub struct DirectoryWorld;

impl DirectoryWorld {
    /// 打开或创建指定的 LevelDB 世界存储目录（支持 SplitDb 自定义竖直边界覆盖）。
    pub fn open_storage(
        db_path: PathBuf,
        display_name: &str,
        bounds_override: Option<(i32, i32)>,
    ) -> Result<Arc<dyn WorldStorage>, WorldDataReaderError> {
        if !db_path.exists() {
            let _ = fs::create_dir_all(&db_path);
        }
        if db_path.is_dir() {
            let create = !directory_has_database_state(&db_path);
            let opened = if create {
                info!("{}", t_log!("console.world.db_create", name = display_name));
                LevelDbWorldStorage::open_or_create_with_bounds(db_path, bounds_override)
            } else {
                LevelDbWorldStorage::open_with_bounds(db_path, bounds_override)
            };
            match opened {
                Ok(storage) => {
                    info!("{}", t_log!("console.world.db_opened", name = display_name));
                    Ok(Arc::new(storage))
                }
                Err(error) => {
                    warn!(
                        "{}",
                        t_log!(
                            "console.world.db_open_fail",
                            name = display_name,
                            error = error
                        )
                    );
                    Err(WorldDataReaderError::io(std::io::Error::other(format!(
                        "cannot open world {display_name} database: {error}"
                    ))))
                }
            }
        } else {
            info!("{}", t_log!("console.world.db_no_dir", name = display_name));
            Ok(Arc::new(NoSaveWorldStorage))
        }
    }

    /// 在不触碰 `level.dat` 或 LevelDB 的情况下取世界目录显示名
    /// （`levelname.txt`，回退规则与 [`DirectoryWorld::get_world`] 完全一致）。
    ///
    /// Display name of a world directory without touching `level.dat` or the
    /// LevelDB (`levelname.txt`, falling back exactly like [`DirectoryWorld::get_world`]).
    ///
    /// - `dir`: 世界目录路径
    ///
    /// 启动等待循环每秒轮询本方法；单次调用只是一次廉价文件读取。
    ///
    /// The startup wait loop polls this every second; one call is a cheap
    /// file read.
    pub(crate) fn peek_name(dir: &std::path::Path) -> String {
        let mut level_name_path = dir.to_path_buf();
        level_name_path.push("levelname.txt");
        fs::read_to_string(level_name_path).unwrap_or_else(|_| "SculkBedrock Level".to_string())
    }

    /// 在 `dir` 下创建一个可直接加载的默认世界。
    ///
    /// Creates a loadable default world under `dir`.
    ///
    /// 依次写出：目录 → `levelname.txt`（世界身份）→ `level.dat`（模板改写）→
    /// `db/`（由 [`Self::open_storage`] 按需创建），最后按正常路径加载一次，
    /// 保证返回值与从磁盘读到的完全一致。
    ///
    /// Writes, in order: the directory → `levelname.txt` (world identity) →
    /// `level.dat` (patched template) → `db/` (created on demand by
    /// [`Self::open_storage`]), then loads it through the normal path so the
    /// returned world is exactly what a restart would read.
    ///
    /// - `dir`: 世界目录
    /// - `display_name`: 世界显示名（必须与配置的主世界名一致才会被认作主世界）
    /// - `seed`: 世界种子
    pub fn create_default_world(
        dir: PathBuf,
        display_name: &str,
        seed: i64,
    ) -> Result<MinecraftWorld, WorldDataReaderError> {
        fs::create_dir_all(&dir).map_err(WorldDataReaderError::io)?;
        // 已有 level.dat 说明它解析不了（调用方只在缺失/损坏时创建）：
        // 先改名保留，绝不静默覆盖用户的存档头。
        //
        // An existing level.dat means it failed to parse (the caller only creates
        // when it is missing or corrupt): rename it aside instead of silently
        // overwriting the user's save header.
        let level_dat = dir.join("level.dat");
        if level_dat.is_file() {
            let broken = dir.join("level.dat.broken");
            if let Err(error) = fs::rename(&level_dat, &broken) {
                warn!(
                    "{}",
                    t_log!(
                        "console.world.corrupt_level_dat_backup_fail",
                        path = level_dat.display(),
                        error = error
                    )
                );
            } else {
                warn!(
                    "{}",
                    t_log!(
                        "console.world.corrupt_level_dat_backed_up",
                        path = broken.display()
                    )
                );
            }
        }
        fs::write(dir.join("levelname.txt"), display_name)
            .map_err(WorldDataReaderError::io)?;
        let root = default_level_dat(display_name, seed);
        write_level_dat(&level_dat, &root)?;
        info!(
            "{}",
            t_log!(
                "console.world.created_default",
                name = display_name,
                dir = dir.display(),
                seed = seed
            )
        );
        Self::get_world(dir)
    }

    pub fn get_world(path: PathBuf) -> Result<MinecraftWorld, WorldDataReaderError> {
        //world name
        let world_name = Self::peek_name(&path);

        //world data
        let mut level_dat_path = path.clone();
        level_dat_path.push("level.dat");
        let world_data = WorldDataReader::new(level_dat_path)?;

        let mut db_path = path.clone();
        db_path.push("db");
        let storage = Self::open_storage(db_path, &world_name, None)?;
        let chunk_provider = WorldChunkProvider::new(storage);

        Ok(MinecraftWorld::new(
            MinecraftWorldId::random(),
            world_name,
            path,
            world_data,
            chunk_provider,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{directory_has_database_state, DirectoryWorld};
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "sc-world-db-{name}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_absent_or_empty_directory_has_no_database_state() {
        let directory = TempDir::new("empty");
        assert!(!directory_has_database_state(&directory.0));

        // LOCK/LOG appear after a failed open attempt and carry no save data.
        fs::write(directory.0.join("LOCK"), b"").expect("write LOCK");
        fs::write(directory.0.join("LOG"), b"").expect("write LOG");
        assert!(!directory_has_database_state(&directory.0));

        assert!(!directory_has_database_state(&directory.0.join("missing")));
    }

    #[test]
    fn any_leveldb_artifact_counts_as_existing_state() {
        let directory = TempDir::new("existing");
        for artifact in ["CURRENT", "MANIFEST-000001", "000005.log"] {
            fs::write(directory.0.join(artifact), b"x").expect("write artifact");
            assert!(
                directory_has_database_state(&directory.0),
                "{artifact} must be recognized as database state"
            );
            fs::remove_file(directory.0.join(artifact)).expect("remove artifact");
            assert!(!directory_has_database_state(&directory.0));
        }
    }

    #[test]
    fn create_default_world_writes_identity_and_reloads() {
        let root = TempDir::new("create-default");
        let dir = root.0.join("OverWorld");
        let world = DirectoryWorld::create_default_world(dir.clone(), "OverWorld", 4242)
            .expect("create default world");
        assert_eq!(world.world_name, "OverWorld");
        assert_eq!(world.world_data.world_seed, 4242);
        assert_eq!(world.world_data.world_name, "OverWorld");
        assert_eq!(
            world.world_data.spawn_y, 32767,
            "出生点应写成哨兵，交给加载期按地表校准"
        );
        // 文件头必须沿用 Bedrock 的 `[version = 10][nbt_len]` 布局。
        let bytes = fs::read(dir.join("level.dat")).expect("level.dat");
        assert_eq!(&bytes[..4], &10u32.to_le_bytes(), "level.dat 版本号必须为 10");
        let declared = u32::from_le_bytes(bytes[4..8].try_into().expect("len")) as usize;
        assert_eq!(
            declared,
            bytes.len() - 8,
            "头部声明的长度必须等于 NBT 负载长度"
        );
        assert_eq!(
            fs::read_to_string(dir.join("levelname.txt")).expect("levelname"),
            "OverWorld"
        );
        // 释放数据库句柄后重新加载，确认磁盘上的世界可重复打开。
        drop(world);
        let reopened = DirectoryWorld::get_world(dir).expect("reopen created world");
        assert_eq!(reopened.world_name, "OverWorld");
        assert_eq!(reopened.world_data.world_seed, 4242);
    }
}
