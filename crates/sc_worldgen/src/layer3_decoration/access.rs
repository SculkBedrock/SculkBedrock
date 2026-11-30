//! 装饰阶段的方块读写叠加层。
//!
//! 原版特征在生成时会**读取此前特征写入的方块**（例如先铺草方块再种树），并可能写入相邻
//! 区块。为在 3-Layer 架构内保持「Worker 只准备、Owner 才发布」，本模块提供一个可变叠加层：
//!
//! - 读取：先查本阶段未提交写入，再回落到只读 [`GenerationView`] 的 `BaseSnapshot`；
//! - 写入：只记录到内存映射，最终由 [`super::solver`] 投影为带全序 ID 的 Fragment；
//! - 高度图：以基础快照的列高为底，叠加本阶段写入的列顶，供 `heightmap` 类修饰器使用。
//!
//! 该层**不持有任何 Region 锁**，也不直接修改 `BaseSnapshot`，因此并发求解互不干扰。

use ahash::AHashMap;

use sc_world::chunk::BlockRuntimeId;
use sc_world::generation::view::GenerationView;

/// 一次装饰起源求解期间的可变方块视图（世界坐标）。
pub struct FeatureAccess<'a> {
    view: &'a GenerationView,
    min_y: i32,
    max_y: i32,
    sea_level: i32,
    air: BlockRuntimeId,
    cave_air: BlockRuntimeId,
    void_air: BlockRuntimeId,
    water: BlockRuntimeId,
    lava: BlockRuntimeId,
    /// 未提交写入（世界坐标 → 运行时 id）。
    writes: AHashMap<(i32, i32, i32), BlockRuntimeId>,
    /// 追加式写入日志（用于按特征切片，产出带正确身份的 Fragment）。
    log: Vec<((i32, i32, i32), BlockRuntimeId)>,
    /// 每列因本阶段写入抬升后的最高非空气 y（惰性维护）。
    column_top: AHashMap<(i32, i32), i32>,
    /// 每列最高「固体」y（跳过水/岩浆），供 `surface_water_depth_filter` 使用。
    ocean_floor: AHashMap<(i32, i32), i32>,
    /// 多面生长方块（地衣/幽匿脉络）的逻辑面位图。
    ///
    /// Bedrock 的 `glow_lichen` 只有单一状态、没有六面属性，因此用本表保存「已放置哪些面」，
    /// 以复刻原版「同面不重复、按面扩散」的判定与 RNG 消耗顺序。
    face_bits: AHashMap<(i32, i32, i32), u8>,
}

impl<'a> FeatureAccess<'a> {
    pub fn new(
        view: &'a GenerationView,
        min_y: i32,
        max_y: i32,
        air: BlockRuntimeId,
        water: BlockRuntimeId,
        lava: BlockRuntimeId,
    ) -> Self {
        let cave_air = crate::layer3_decoration::vanilla::ir::resolve_state(
            "minecraft:cave_air",
            &std::collections::BTreeMap::new(),
        );
        let void_air = crate::layer3_decoration::vanilla::ir::resolve_state(
            "minecraft:void_air",
            &std::collections::BTreeMap::new(),
        );
        Self {
            view,
            min_y,
            max_y,
            sea_level: 63,
            air,
            cave_air,
            void_air,
            water,
            lava,
            writes: AHashMap::new(),
            log: Vec::new(),
            column_top: AHashMap::new(),
            ocean_floor: AHashMap::new(),
            face_bits: AHashMap::new(),
        }
    }

    #[inline]
    pub fn is_air_id(&self, b: BlockRuntimeId) -> bool {
        b == self.air || b == self.cave_air || b == self.void_air
    }

    pub fn with_sea_level(mut self, sea_level: i32) -> Self {
        self.sea_level = sea_level;
        self
    }

    #[inline]
    pub fn sea_level(&self) -> i32 {
        self.sea_level
    }

    #[inline]
    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    #[inline]
    pub fn max_y(&self) -> i32 {
        self.max_y
    }

    /// 垂直方向是否越界（原版 `HeightLimitView::out_of_height`）。
    #[inline]
    pub fn out_of_height(&self, y: i32) -> bool {
        y < self.min_y || y > self.max_y
    }

    /// 读取世界坐标方块；缺失邻块快照或垂直越界时按空气处理（特征读越界不应中断生成）。
    pub fn get(&self, x: i32, y: i32, z: i32) -> BlockRuntimeId {
        if let Some(&b) = self.writes.get(&(x, y, z)) {
            return b;
        }
        if self.out_of_height(y) {
            return self.air;
        }
        self.view.block_at(x, y, z).unwrap_or(self.air)
    }

    /// 写入世界坐标方块（记录为未提交写入）。
    pub fn set(&mut self, x: i32, y: i32, z: i32, block: BlockRuntimeId) {
        if self.out_of_height(y) {
            return;
        }
        let is_air = self.is_air_id(block);
        self.writes.insert((x, y, z), block);
        self.log.push(((x, y, z), block));
        self.ocean_floor.remove(&(x, z));
        if !is_air {
            let entry = self.column_top.entry((x, z)).or_insert(i32::MIN);
            if y > *entry {
                *entry = y;
            }
        }
    }

    #[inline]
    pub fn is_air(&self, x: i32, y: i32, z: i32) -> bool {
        self.is_air_id(self.get(x, y, z))
    }

    /// 原版 `blocks_spawn`：空气 / 水 / 岩浆视为可生成空间。
    #[inline]
    pub fn blocks_spawn(&self, x: i32, y: i32, z: i32) -> bool {
        let b = self.get(x, y, z);
        self.is_air_id(b) || b == self.water || b == self.lava
    }

    /// 冻结的 `*_WG` 列高：仅取基础快照，忽略本阶段特征写入（原版特征阶段语义）。
    pub fn base_surface_y(&self, x: i32, z: i32) -> i32 {
        self.view.surface_height_at(x, z).unwrap_or(self.min_y)
    }

    /// 冻结的 `OCEAN_FLOOR_WG` 列高：仅查基础快照，跳过空气、流体与非阻挡植物（对齐 PumpkinMC `blocks_movement`）。
    pub fn base_ocean_floor_y(
        &self,
        x: i32,
        z: i32,
        tags: &crate::layer3_decoration::vanilla::ir::BlockTags,
    ) -> i32 {
        let mut y = self.base_surface_y(x, z);
        while y >= self.min_y {
            let b = self.view.block_at(x, y, z).unwrap_or(self.air);
            if b != self.air && b != self.water && b != self.lava {
                let stops = crate::layer3_decoration::vanilla::ir::with_block_name(b, |name| {
                    !matches!(name, "minecraft:water" | "minecraft:lava")
                        && !crate::layer3_decoration::vanilla::ir::is_non_motion_blocking(name, tags)
                });
                if stops {
                    break;
                }
            }
            y -= 1;
        }
        y
    }

    /// 实时列顶：基础表面与本阶段写入取较高者（非 `_WG` 高度图语义）。
    pub fn surface_y(&self, x: i32, z: i32) -> i32 {
        let base = self.view.surface_height_at(x, z).unwrap_or(self.min_y);
        match self.column_top.get(&(x, z)) {
            Some(&top) if top > base => top,
            _ => base,
        }
    }

    /// 实时 `MOTION_BLOCKING` / `MOTION_BLOCKING_NO_LEAVES` 列高：
    /// 跳过空气与非阻挡植物（可选跳过树叶），保留流体与实体方块。
    pub fn motion_blocking_y(
        &self,
        x: i32,
        z: i32,
        skip_leaves: bool,
        tags: &crate::layer3_decoration::vanilla::ir::BlockTags,
    ) -> i32 {
        let mut y = self.surface_y(x, z);
        while y >= self.min_y {
            let b = self.get(x, y, z);
            if b == self.air {
                y -= 1;
                continue;
            }
            if b == self.water || b == self.lava {
                break;
            }
            let skip = crate::layer3_decoration::vanilla::ir::with_block_name(b, |name| {
                (skip_leaves && tags.contains("minecraft:leaves", name))
                    || crate::layer3_decoration::vanilla::ir::is_non_motion_blocking(name, tags)
            });
            if skip {
                y -= 1;
                continue;
            }
            break;
        }
        y
    }

    /// 列顶下方最高的阻挡移动且非流体的方块 y（原版 `OCEAN_FLOOR` 语义：`blocks_movement`）。
    ///
    /// 结果按列缓存；`surface_water_depth_filter` 与树木高度图用它区分「水面/非阻挡植物」与「实心地面」。
    pub fn ocean_floor_y(
        &mut self,
        x: i32,
        z: i32,
        tags: &crate::layer3_decoration::vanilla::ir::BlockTags,
    ) -> i32 {
        if let Some(&y) = self.ocean_floor.get(&(x, z)) {
            return y;
        }
        let mut y = self.surface_y(x, z);
        while y >= self.min_y {
            let b = self.get(x, y, z);
            if b != self.air && b != self.water && b != self.lava {
                let stops = crate::layer3_decoration::vanilla::ir::with_block_name(b, |name| {
                    !matches!(name, "minecraft:water" | "minecraft:lava")
                        && !crate::layer3_decoration::vanilla::ir::is_non_motion_blocking(name, tags)
                });
                if stops {
                    break;
                }
            }
            y -= 1;
        }
        self.ocean_floor.insert((x, z), y);
        y
    }

    /// 读取任意坐标的生物群系 id。
    pub fn biome_id(&self, x: i32, y: i32, z: i32) -> u32 {
        self.view.biome_at(x, y, z).unwrap_or(0)
    }

    /// 读取某坐标已放置的面位图（`bit = 1 << face_index`）。
    pub fn face_bits(&self, x: i32, y: i32, z: i32) -> u8 {
        self.face_bits.get(&(x, y, z)).copied().unwrap_or(0)
    }

    /// 记录某坐标的一个面（逻辑标记，不改变方块状态）。
    pub fn add_face_bit(&mut self, x: i32, y: i32, z: i32, face: u8) {
        *self.face_bits.entry((x, y, z)).or_insert(0) |= 1u8 << face;
    }

    /// 写入日志长度，用作「从此刻起」切片的标记。
    pub fn log_len(&self) -> usize {
        self.log.len()
    }

    /// 取回 `mark` 之后某特征产生的最终写入（同一坐标以最后一次为准）。
    pub fn collect_since(&self, mark: usize) -> Vec<(i32, i32, i32, BlockRuntimeId)> {
        let mut latest: AHashMap<(i32, i32, i32), BlockRuntimeId> = AHashMap::new();
        for &(p, b) in &self.log[mark.min(self.log.len())..] {
            latest.insert(p, b);
        }
        let mut list: Vec<_> = latest
            .into_iter()
            .map(|((x, y, z), b)| (x, y, z, b))
            .collect();
        list.sort_unstable_by_key(|(x, y, z, _)| (*x, *y, *z));
        list
    }

    /// 消费叠加层，按坐标有序产出写入列表（确定性）。
    pub fn into_writes(self) -> Vec<(i32, i32, i32, BlockRuntimeId)> {
        let mut list: Vec<_> = self
            .writes
            .into_iter()
            .map(|((x, y, z), b)| (x, y, z, b))
            .collect();
        list.sort_unstable_by_key(|(x, y, z, _)| (*x, *y, *z));
        list
    }
}
