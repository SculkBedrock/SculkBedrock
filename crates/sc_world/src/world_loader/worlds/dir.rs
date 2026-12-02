use crate::data_reader::{WorldDataReader, WorldDataReaderError};
use crate::leveldb::LevelDbWorldStorage;
use crate::manager::MinecraftWorldId;
use crate::storage::{NoSaveWorldStorage, WorldChunkProvider, WorldStorage};
use crate::world::MinecraftWorld;
use log::{info, warn};
use sc_log::t_log;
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
    use super::directory_has_database_state;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sc-world-db-{name}"));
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
}
