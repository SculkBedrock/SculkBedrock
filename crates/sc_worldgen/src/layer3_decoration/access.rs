//! 装饰阶段的方块读写叠加层（PumpkinMC 风格扁平 3×3 邻域 + 稀疏 Section 覆盖层）。
//!
//! 原版特征在生成时会**读取此前特征写入的方块**（例如先铺草方块再种树），并可能写入相邻
//! 区块。为在 3-Layer 架构内保持「Worker 只准备、Owner 才发布」，本模块提供一个可变叠加层：
//!
//! - 3×3 邻域快照在构造时扁平展开为 `[Option<&BaseSnapshot>; 9]`，免去 BTreeMap 查询；
//! - 写入按 `(chunk_idx, section_idx)` 惰性分配 4096 槽位扁平数组，并由线程本地有界池复用；
//! - 读取先查 `dirty_sections[ci]` 位图，未写过的 section 1 条指令直通只读 `BaseSnapshot`；
//! - 48×48 列高度图缓存（`column_top` / `ocean_floor` / `base_ocean_floor`）全部扁平数组化。
//!
//! 该层**不持有任何 Region 锁**，也不直接修改 `BaseSnapshot`，因此并发求解互不干扰。

use std::cell::{Cell, RefCell};

use ahash::AHashMap;

use sc_world::chunk::BlockRuntimeId;
use sc_world::generation::view::{BaseSnapshot, GenerationView};

use crate::layer3_decoration::vanilla::ir::{
    block_flags, BlockTags, BLOCK_FLAG_FLUID, BLOCK_FLAG_LEAVES, BLOCK_FLAG_NON_MOTION_BLOCKING,
};

const UNWRITTEN: u32 = u32::MAX;
const UNSET_Y: i16 = i16::MIN;
const GRID_COLS: usize = 48 * 48;
const TL_SECTION_POOL_LIMIT: usize = 64;

thread_local! {
    static SECTION_OVERLAY_POOL: RefCell<Vec<Box<[u32; 4096]>>> = const { RefCell::new(Vec::new()) };
    static COL_BUF_POOL: RefCell<Vec<Box<[i16; GRID_COLS]>>> = const { RefCell::new(Vec::new()) };
    static CELL_COL_BUF_POOL: RefCell<Vec<Box<[Cell<i16>; GRID_COLS]>>> = const { RefCell::new(Vec::new()) };
}

fn acquire_section_buf() -> Box<[u32; 4096]> {
    SECTION_OVERLAY_POOL.with(|pool| {
        if let Some(buf) = pool.borrow_mut().pop() {
            buf
        } else {
            vec![UNWRITTEN; 4096]
                .into_boxed_slice()
                .try_into()
                .expect("4096 elements")
        }
    })
}

fn release_section_buf(mut buf: Box<[u32; 4096]>) {
    SECTION_OVERLAY_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if p.len() < TL_SECTION_POOL_LIMIT {
            buf.fill(UNWRITTEN);
            p.push(buf);
        }
    });
}

fn acquire_col_buf() -> Box<[i16; GRID_COLS]> {
    COL_BUF_POOL.with(|pool| {
        if let Some(buf) = pool.borrow_mut().pop() {
            buf
        } else {
            vec![UNSET_Y; GRID_COLS]
                .into_boxed_slice()
                .try_into()
                .expect("2304 elements")
        }
    })
}

fn release_col_buf(mut buf: Box<[i16; GRID_COLS]>) {
    COL_BUF_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if p.len() < 8 {
            buf.fill(UNSET_Y);
            p.push(buf);
        }
    });
}

fn acquire_cell_col_buf() -> Box<[Cell<i16>; GRID_COLS]> {
    CELL_COL_BUF_POOL.with(|pool| {
        if let Some(buf) = pool.borrow_mut().pop() {
            buf
        } else {
            let v: Vec<Cell<i16>> = (0..GRID_COLS).map(|_| Cell::new(UNSET_Y)).collect();
            v.into_boxed_slice().try_into().expect("2304 elements")
        }
    })
}

fn release_cell_col_buf(buf: Box<[Cell<i16>; GRID_COLS]>) {
    CELL_COL_BUF_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if p.len() < 8 {
            for c in buf.iter() {
                c.set(UNSET_Y);
            }
            p.push(buf);
        }
    });
}

/// 一次装饰起源求解期间的可变方块视图（世界坐标）。
pub struct FeatureAccess<'a> {
    view: &'a GenerationView,
    /// 3×3 邻域最小区块坐标 `(origin_cx - 1, origin_cz - 1)`。
    base_cx: i32,
    base_cz: i32,
    base_bx: i32,
    base_bz: i32,
    /// 3×3 邻域只读快照直通表（索引 `dcx * 3 + dcz`）。
    snaps: [Option<&'a BaseSnapshot>; 9],
    min_y: i32,
    max_y: i32,
    section_count: usize,
    sea_level: i32,
    air: BlockRuntimeId,
    cave_air: BlockRuntimeId,
    void_air: BlockRuntimeId,
    water: BlockRuntimeId,
    lava: BlockRuntimeId,
    /// 每个 3×3 区块已发生写入的 section 位图（低 `section_count` 位有效）。
    dirty_sections: [u64; 9],
    /// 稀疏 4096 槽位写入覆盖层（索引 `chunk_idx * section_count + sec`）。
    overlay_sections: Vec<Option<Box<[u32; 4096]>>>,
    /// 越出 3×3 或极端 sentinel 值的稀少回退表（惰性分配）。
    extra_writes: Option<AHashMap<(i32, i32, i32), BlockRuntimeId>>,
    /// 追加式写入日志（用于按特征切片，产出带正确身份的 Fragment）。
    log: Vec<((i32, i32, i32), BlockRuntimeId)>,
    /// 48×48 邻域每列本阶段抬升后的最高非空气 y。
    column_top: Option<Box<[i16; GRID_COLS]>>,
    /// 48×48 邻域每列实时最高固体 y（`OCEAN_FLOOR`）。
    ocean_floor: Option<Box<[i16; GRID_COLS]>>,
    /// 48×48 邻域每列冻结基础最高固体 y（`OCEAN_FLOOR_WG`）。
    base_ocean_floor: Option<Box<[Cell<i16>; GRID_COLS]>>,
    /// 越出 48×48 的极少回退高度缓存。
    extra_column_top: Option<AHashMap<(i32, i32), i32>>,
    extra_ocean_floor: Option<AHashMap<(i32, i32), i32>>,
    /// 多面生长方块（地衣/幽匿脉络）的逻辑面位图。
    face_bits: Option<AHashMap<(i32, i32, i32), u8>>,
}

impl Drop for FeatureAccess<'_> {
    fn drop(&mut self) {
        for slot in &mut self.overlay_sections {
            if let Some(buf) = slot.take() {
                release_section_buf(buf);
            }
        }
        if let Some(buf) = self.column_top.take() {
            release_col_buf(buf);
        }
        if let Some(buf) = self.ocean_floor.take() {
            release_col_buf(buf);
        }
        if let Some(buf) = self.base_ocean_floor.take() {
            release_cell_col_buf(buf);
        }
    }
}

impl<'a> FeatureAccess<'a> {
    /// 以显式起源区块 `(origin_cx, origin_cz)` 构建扁平 3×3 装饰叠加层（热路径推荐）。
    #[allow(clippy::too_many_arguments)]
    pub fn new_at_origin(
        view: &'a GenerationView,
        origin_cx: i32,
        origin_cz: i32,
        min_y: i32,
        max_y: i32,
        air: BlockRuntimeId,
        water: BlockRuntimeId,
        lava: BlockRuntimeId,
    ) -> Self {
        let empty = std::collections::BTreeMap::new();
        let cave_air = crate::layer3_decoration::vanilla::ir::resolve_state("minecraft:cave_air", &empty);
        let void_air = crate::layer3_decoration::vanilla::ir::resolve_state("minecraft:void_air", &empty);
        let base_cx = origin_cx - 1;
        let base_cz = origin_cz - 1;
        let mut snaps = [None; 9];
        for dcx in 0..3 {
            for dcz in 0..3 {
                snaps[dcx * 3 + dcz] = view
                    .snapshot(base_cx + dcx as i32, base_cz + dcz as i32)
                    .map(|arc| arc.as_ref());
            }
        }
        let section_count = (((max_y - min_y).max(0) >> 4) + 1) as usize;
        Self {
            view,
            base_cx,
            base_cz,
            base_bx: base_cx * 16,
            base_bz: base_cz * 16,
            snaps,
            min_y,
            max_y,
            section_count,
            sea_level: 63,
            air,
            cave_air,
            void_air,
            water,
            lava,
            dirty_sections: [0; 9],
            overlay_sections: (0..(9 * section_count)).map(|_| None).collect(),
            extra_writes: None,
            log: Vec::with_capacity(256),
            column_top: Some(acquire_col_buf()),
            ocean_floor: Some(acquire_col_buf()),
            base_ocean_floor: Some(acquire_cell_col_buf()),
            extra_column_top: None,
            extra_ocean_floor: None,
            face_bits: None,
        }
    }

    /// 兼容入口：自动根据 `view` 快照中心推导 3×3 起源坐标。
    pub fn new(
        view: &'a GenerationView,
        min_y: i32,
        max_y: i32,
        air: BlockRuntimeId,
        water: BlockRuntimeId,
        lava: BlockRuntimeId,
    ) -> Self {
        let (origin_cx, origin_cz) = if view.snapshots().is_empty() {
            (0, 0)
        } else {
            let mut min_x = i32::MAX;
            let mut max_x = i32::MIN;
            let mut min_z = i32::MAX;
            let mut max_z = i32::MIN;
            for &(cx, cz) in view.snapshots().keys() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_z = min_z.min(cz);
                max_z = max_z.max(cz);
            }
            ((min_x + max_x) / 2, (min_z + max_z) / 2)
        };
        Self::new_at_origin(view, origin_cx, origin_cz, min_y, max_y, air, water, lava)
    }

    #[inline]
    pub fn is_air_id(&self, b: BlockRuntimeId) -> bool {
        b == self.air || b == self.cave_air || b == self.void_air
    }

    /// 原版 `Blocks.AIR` / `Blocks.CAVE_AIR` 语义（**不含** `void_air`）。
    ///
    /// 与 `is_air_id(b) && name ∈ {air, cave_air}` 逐位等价，但省掉一次线程本地
    /// 方块名解析（`with_block_name`），用于矿石暴露判定等逐方块热路径。
    #[inline]
    pub fn is_plain_air_id(&self, b: BlockRuntimeId) -> bool {
        b == self.air || b == self.cave_air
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

    #[inline(always)]
    fn col_index(&self, x: i32, z: i32) -> Option<usize> {
        let lx = x.wrapping_sub(self.base_bx) as usize;
        let lz = z.wrapping_sub(self.base_bz) as usize;
        if lx < 48 && lz < 48 {
            Some(lx * 48 + lz)
        } else {
            None
        }
    }

    #[inline(always)]
    fn base_block_in_3x3(&self, x: i32, y: i32, z: i32) -> Option<BlockRuntimeId> {
        let dcx = (x >> 4).wrapping_sub(self.base_cx) as usize;
        let dcz = (z >> 4).wrapping_sub(self.base_cz) as usize;
        if dcx < 3 && dcz < 3 {
            let snap = self.snaps[dcx * 3 + dcz];
            return Some(snap.map_or(self.air, |s| {
                s.block_at((x & 15) as u8, y, (z & 15) as u8)
            }));
        }
        None
    }

    /// 读取世界坐标方块；缺失邻块快照或垂直越界时按空气处理（特征读越界不应中断生成）。
    #[inline]
    pub fn get(&self, x: i32, y: i32, z: i32) -> BlockRuntimeId {
        if self.out_of_height(y) {
            return self.air;
        }
        let dcx = (x >> 4).wrapping_sub(self.base_cx) as usize;
        let dcz = (z >> 4).wrapping_sub(self.base_cz) as usize;
        if dcx < 3 && dcz < 3 {
            let ci = dcx * 3 + dcz;
            let sec = ((y - self.min_y) >> 4) as usize;
            if sec < 64 && (self.dirty_sections[ci] & (1u64 << sec)) != 0 {
                if let Some(buf) = &self.overlay_sections[ci * self.section_count + sec] {
                    let lidx = (((x & 15) as usize) << 8)
                        | (((z & 15) as usize) << 4)
                        | ((y & 15) as usize);
                    let raw = buf[lidx];
                    if raw != UNWRITTEN {
                        return BlockRuntimeId(raw);
                    }
                }
            }
            if let Some(extra) = &self.extra_writes {
                if let Some(&b) = extra.get(&(x, y, z)) {
                    return b;
                }
            }
            return self.snaps[ci].map_or(self.air, |s| {
                s.block_at((x & 15) as u8, y, (z & 15) as u8)
            });
        }
        if let Some(extra) = &self.extra_writes {
            if let Some(&b) = extra.get(&(x, y, z)) {
                return b;
            }
        }
        self.view.block_at(x, y, z).unwrap_or(self.air)
    }

    /// 写入世界坐标方块（记录为未提交写入）。
    #[inline]
    pub fn set(&mut self, x: i32, y: i32, z: i32, block: BlockRuntimeId) {
        if self.out_of_height(y) {
            return;
        }
        let dcx = (x >> 4).wrapping_sub(self.base_cx) as usize;
        let dcz = (z >> 4).wrapping_sub(self.base_cz) as usize;
        if dcx < 3 && dcz < 3 && block.0 != UNWRITTEN {
            let ci = dcx * 3 + dcz;
            let sec = ((y - self.min_y) >> 4) as usize;
            if sec < 64 && sec < self.section_count {
                let slot = &mut self.overlay_sections[ci * self.section_count + sec];
                let buf = slot.get_or_insert_with(acquire_section_buf);
                let lidx = (((x & 15) as usize) << 8)
                    | (((z & 15) as usize) << 4)
                    | ((y & 15) as usize);
                buf[lidx] = block.0;
                self.dirty_sections[ci] |= 1u64 << sec;
            } else {
                self.extra_writes
                    .get_or_insert_with(AHashMap::new)
                    .insert((x, y, z), block);
            }
        } else {
            self.extra_writes
                .get_or_insert_with(AHashMap::new)
                .insert((x, y, z), block);
        }
        self.log.push(((x, y, z), block));

        let is_air = self.is_air_id(block);
        if let Some(cidx) = self.col_index(x, z) {
            if let Some(of) = &mut self.ocean_floor {
                of[cidx] = UNSET_Y;
            }
            if !is_air {
                if let Some(ct) = &mut self.column_top {
                    let yi = y as i16;
                    if yi > ct[cidx] {
                        ct[cidx] = yi;
                    }
                }
            }
        } else {
            if let Some(of) = &mut self.extra_ocean_floor {
                of.remove(&(x, z));
            }
            if !is_air {
                let entry = self
                    .extra_column_top
                    .get_or_insert_with(AHashMap::new)
                    .entry((x, z))
                    .or_insert(i32::MIN);
                if y > *entry {
                    *entry = y;
                }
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
    #[inline]
    pub fn base_surface_y(&self, x: i32, z: i32) -> i32 {
        let dcx = (x >> 4).wrapping_sub(self.base_cx) as usize;
        let dcz = (z >> 4).wrapping_sub(self.base_cz) as usize;
        if dcx < 3 && dcz < 3 {
            return self.snaps[dcx * 3 + dcz]
                .map_or(self.min_y, |s| s.surface_height_at((x & 15) as u8, (z & 15) as u8));
        }
        self.view.surface_height_at(x, z).unwrap_or(self.min_y)
    }

    /// 冻结的 `OCEAN_FLOOR_WG` 列高：仅查基础快照，跳过空气、流体与非阻挡植物（带 48×48 列缓存 + O(1) 整数位标志）。
    pub fn base_ocean_floor_y(&self, x: i32, z: i32, tags: &BlockTags) -> i32 {
        let cidx = self.col_index(x, z);
        if let Some(idx) = cidx {
            if let Some(cache) = &self.base_ocean_floor {
                let cached = cache[idx].get();
                if cached != UNSET_Y {
                    return i32::from(cached);
                }
            }
        }
        let mut y = self.base_surface_y(x, z);
        let dcx = (x >> 4).wrapping_sub(self.base_cx) as usize;
        let dcz = (z >> 4).wrapping_sub(self.base_cz) as usize;
        let snap = if dcx < 3 && dcz < 3 {
            self.snaps[dcx * 3 + dcz]
        } else {
            self.view.snapshot(x >> 4, z >> 4).map(|a| a.as_ref())
        };
        let lx = (x & 15) as u8;
        let lz = (z & 15) as u8;
        if let Some(snap) = snap {
            while y >= self.min_y {
                let b = snap.block_at(lx, y, lz);
                if b != self.air && b != self.water && b != self.lava {
                    let f = block_flags(b, tags);
                    if (f & (BLOCK_FLAG_FLUID | BLOCK_FLAG_NON_MOTION_BLOCKING)) == 0 {
                        break;
                    }
                }
                y -= 1;
            }
        } else {
            y = self.min_y - 1;
        }
        if let Some(idx) = cidx {
            if let Some(cache) = &self.base_ocean_floor {
                cache[idx].set(y as i16);
            }
        }
        y
    }

    /// 实时列顶：基础表面与本阶段写入取较高者（非 `_WG` 高度图语义）。
    #[inline]
    pub fn surface_y(&self, x: i32, z: i32) -> i32 {
        let base = self.base_surface_y(x, z);
        if let Some(cidx) = self.col_index(x, z) {
            if let Some(ct) = &self.column_top {
                let top = ct[cidx];
                if top != UNSET_Y && i32::from(top) > base {
                    return i32::from(top);
                }
            }
            return base;
        }
        match self.extra_column_top.as_ref().and_then(|m| m.get(&(x, z))) {
            Some(&top) if top > base => top,
            _ => base,
        }
    }

    /// 实时 `MOTION_BLOCKING` / `MOTION_BLOCKING_NO_LEAVES` 列高：
    /// 跳过空气与非阻挡植物（可选跳过树叶），保留流体与实体方块。
    pub fn motion_blocking_y(&self, x: i32, z: i32, skip_leaves: bool, tags: &BlockTags) -> i32 {
        let mut y = self.surface_y(x, z);
        let skip_mask = if skip_leaves {
            BLOCK_FLAG_NON_MOTION_BLOCKING | BLOCK_FLAG_LEAVES
        } else {
            BLOCK_FLAG_NON_MOTION_BLOCKING
        };
        while y >= self.min_y {
            let b = self.get(x, y, z);
            if b == self.air {
                y -= 1;
                continue;
            }
            if b == self.water || b == self.lava {
                break;
            }
            let f = block_flags(b, tags);
            if (f & skip_mask) != 0 {
                y -= 1;
                continue;
            }
            break;
        }
        y
    }

    /// 列顶下方最高的阻挡移动且非流体的方块 y（原版 `OCEAN_FLOOR` 语义：`blocks_movement`）。
    pub fn ocean_floor_y(&mut self, x: i32, z: i32, tags: &BlockTags) -> i32 {
        let cidx = self.col_index(x, z);
        if let Some(idx) = cidx {
            if let Some(of) = &self.ocean_floor {
                let cached = of[idx];
                if cached != UNSET_Y {
                    return i32::from(cached);
                }
            }
        } else if let Some(&y) = self.extra_ocean_floor.as_ref().and_then(|m| m.get(&(x, z))) {
            return y;
        }

        let mut y = self.surface_y(x, z);
        while y >= self.min_y {
            let b = self.get(x, y, z);
            if b != self.air && b != self.water && b != self.lava {
                let f = block_flags(b, tags);
                if (f & (BLOCK_FLAG_FLUID | BLOCK_FLAG_NON_MOTION_BLOCKING)) == 0 {
                    break;
                }
            }
            y -= 1;
        }

        if let Some(idx) = cidx {
            if let Some(of) = &mut self.ocean_floor {
                of[idx] = y as i16;
            }
        } else {
            self.extra_ocean_floor
                .get_or_insert_with(AHashMap::new)
                .insert((x, z), y);
        }
        y
    }

    /// 读取任意坐标的生物群系 id。
    #[inline]
    pub fn biome_id(&self, x: i32, y: i32, z: i32) -> u32 {
        let dcx = (x >> 4).wrapping_sub(self.base_cx) as usize;
        let dcz = (z >> 4).wrapping_sub(self.base_cz) as usize;
        if dcx < 3 && dcz < 3 {
            return self.snaps[dcx * 3 + dcz]
                .map_or(0, |s| s.biome_at((x & 15) as u8, y, (z & 15) as u8));
        }
        self.view.biome_at(x, y, z).unwrap_or(0)
    }

    /// 读取某坐标已放置的面位图（`bit = 1 << face_index`）。
    #[inline]
    pub fn face_bits(&self, x: i32, y: i32, z: i32) -> u8 {
        self.face_bits
            .as_ref()
            .and_then(|m| m.get(&(x, y, z)).copied())
            .unwrap_or(0)
    }

    /// 记录某坐标的一个面（逻辑标记，不改变方块状态）。
    #[inline]
    pub fn add_face_bit(&mut self, x: i32, y: i32, z: i32, face: u8) {
        *self
            .face_bits
            .get_or_insert_with(AHashMap::new)
            .entry((x, y, z))
            .or_insert(0) |= 1u8 << face;
    }

    /// 写入日志长度，用作「从此刻起」切片的标记。
    #[inline]
    pub fn log_len(&self) -> usize {
        self.log.len()
    }

    /// 取回 `mark` 之后某特征产生的最终写入（同一坐标以最后一次为准）。
    ///
    /// 绝大多数特征只写 1~16 个方块；对这些小集合用线性去重（O(n²) 但 n 很小）即可，
    /// 避免每个特征都分配一次哈希表——装饰阶段每起源要跑上百个特征。
    pub fn collect_since(&self, mark: usize) -> Vec<(i32, i32, i32, BlockRuntimeId)> {
        let slice = &self.log[mark.min(self.log.len())..];
        if slice.is_empty() {
            return Vec::new();
        }
        if slice.len() == 1 {
            let ((x, y, z), b) = slice[0];
            return vec![(x, y, z, b)];
        }
        if slice.len() <= 16 {
            let mut list: Vec<(i32, i32, i32, BlockRuntimeId)> = Vec::with_capacity(slice.len());
            for &((x, y, z), b) in slice {
                if let Some(slot) = list.iter_mut().find(|(lx, ly, lz, _)| {
                    *lx == x && *ly == y && *lz == z
                }) {
                    slot.3 = b;
                } else {
                    list.push((x, y, z, b));
                }
            }
            list.sort_unstable_by_key(|(x, y, z, _)| (*x, *y, *z));
            return list;
        }
        let mut latest: AHashMap<(i32, i32, i32), BlockRuntimeId> =
            AHashMap::with_capacity(slice.len());
        for &(p, b) in slice {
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
        self.collect_since(0)
    }

    /// 读取只读基础方块（忽略本阶段写入），供内部测试与校验使用。
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn base_block(&self, x: i32, y: i32, z: i32) -> BlockRuntimeId {
        if self.out_of_height(y) {
            return self.air;
        }
        if let Some(b) = self.base_block_in_3x3(x, y, z) {
            return b;
        }
        self.view.block_at(x, y, z).unwrap_or(self.air)
    }
}
