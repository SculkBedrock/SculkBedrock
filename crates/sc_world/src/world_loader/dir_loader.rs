use crate::world::MinecraftWorld;
use crate::world_loader::worlds::dir::DirectoryWorld;
use crate::world_loader::WorldLoaderTrait;
use std::fs;
use std::path::{Path, PathBuf};
pub struct WorldDirectoryLoader {
    dir_path: PathBuf,
}

impl WorldDirectoryLoader {
    pub fn new<P: AsRef<Path>>(dir_path: P) -> Self {
        Self {
            dir_path: dir_path.as_ref().to_path_buf(),
        }
    }

    /// 被扫描的世界根目录（等待提示显示用）。
    ///
    /// Scanned worlds root directory (shown in the wait prompt).
    pub fn dir(&self) -> &Path {
        &self.dir_path
    }

    /// 轻量目录扫描：每个世界目录返回 `(dir, display name)`，
    /// 不读取 `level.dat`，也不打开任何 LevelDB。
    ///
    /// Lightweight directory scan: `(dir, display name)` per world directory
    /// without reading `level.dat` or opening any LevelDB.
    ///
    /// 启动等待循环每秒轮询本方法；完整加载
    /// [`WorldLoaderTrait::get_worlds`]（会打开每个世界的数据库）
    /// 只在目标名字出现后执行一次。
    ///
    /// The startup wait loop polls this every second; a full
    /// [`WorldLoaderTrait::get_worlds`] (which opens every world's database)
    /// runs exactly once, after the wanted name appears.
    pub fn peek_names(&self) -> Vec<(PathBuf, String)> {
        let mut names = vec![];
        if let Ok(read_dir) = fs::read_dir(&self.dir_path) {
            for entry in read_dir.flatten() {
                if entry.metadata().is_ok_and(|m| m.is_dir()) {
                    let dir_path = entry.path().as_path().to_path_buf();
                    names.push((dir_path.clone(), DirectoryWorld::peek_name(&dir_path)));
                }
            }
        }
        names
    }
}

impl WorldLoaderTrait for WorldDirectoryLoader {
    fn get_worlds(&self) -> Vec<MinecraftWorld> {
        let mut worlds = vec![];
        if let Ok(read_dir) = fs::read_dir(&self.dir_path) {
            for entry in read_dir.flatten() {
                if let Ok(metadata) = entry.metadata() {
                    if metadata.is_dir() {
                        let dir_path = entry.path().as_path().to_path_buf();
                        if let Ok(world) = DirectoryWorld::get_world(dir_path) {
                            worlds.push(world);
                        }
                    }
                }
            }
        }
        worlds
    }
}

#[cfg(test)]
mod tests {
    use super::WorldDirectoryLoader;
    use crate::world_loader::WorldLoaderTrait;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "sc-world-peek-{name}-{}-{seq}",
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
    fn loader_picks_up_an_auto_created_overworld() {
        // 自动创建 → 扫描器立刻能把它当作主世界识别出来（`levelname.txt` 身份）。
        let root = TempDir::new("auto-create");
        let dir = root.0.join("OverWorld");
        let world = crate::world_loader::worlds::dir::DirectoryWorld::create_default_world(
            dir, "OverWorld", 7,
        )
        .expect("create default world");
        drop(world);

        let loader = WorldDirectoryLoader::new(&root.0);
        let worlds = loader.get_worlds();
        assert_eq!(worlds.len(), 1, "扫描器必须找到刚创建的世界");
        assert_eq!(worlds[0].world_name, "OverWorld");
        assert_eq!(worlds[0].world_data.world_seed, 7);
    }

    #[test]
    fn peek_names_reads_display_names_without_opening_databases() {
        let root = TempDir::new("names");
        let named = root.0.join("world-a");
        let unnamed = root.0.join("world-b");
        fs::create_dir_all(&named).expect("world dir");
        fs::create_dir_all(&unnamed).expect("world dir");
        fs::write(named.join("levelname.txt"), "我的世界").expect("levelname");
        fs::write(root.0.join("not-a-world.txt"), b"x").expect("plain file");

        let loader = WorldDirectoryLoader::new(&root.0);
        let mut peeked = loader.peek_names();
        peeked.sort();
        assert_eq!(
            peeked,
            vec![
                (named.clone(), "我的世界".to_string()),
                (unnamed.clone(), "SculkBedrock Level".to_string()),
            ]
        );

        // Peeking must not create any LevelDB state (no open attempted).
        for dir in [&named, &unnamed] {
            assert!(!dir.join("LOCK").exists(), "peek must not lock");
            assert!(!dir.join("CURRENT").exists(), "peek must not create");
        }
    }
}
