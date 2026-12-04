//! Worker 有界暂存缓冲区与线程复用池（热路径零堆分配、O(1) 代际印章懒失效）。

use parking_lot::Mutex;

use sc_world::chunk::BlockRuntimeId;

use crate::density::compiler::DensityPlan;
use crate::density::volume::DensityVolume;

const MAX_POOLED_VOLUMES: usize = 32;

/// 复用型体积密度缓存槽（保留已分配内存，零稳态堆分配）。
#[derive(Clone, Debug)]
pub struct CachedVolume {
    pub valid: bool,
    pub volume: DensityVolume,
    pub buffer: Vec<f32>,
}

impl Default for CachedVolume {
    fn default() -> Self {
        Self {
            valid: false,
            volume: DensityVolume::with_block_step(1, 1, 1, 0, 0, 0),
            buffer: Vec::new(),
        }
    }
}

/// 单个 Worker/作业独占的密度求值暂存缓冲区，严禁在区块计算热路径触发 `Vec` 扩容。
#[derive(Clone, Debug)]
pub struct ScratchBuffer {
    pub eval_stamp: u64,
    pub cache_2d: Vec<(i32, i32, f32)>,
    pub cache_once: Vec<([i32; 3], u64, f32)>,
    /// Y 无关 `CacheOnce` 槽位的区块级 `(x, z) -> 值` 缓存（跨 `eval_stamp` 有效）。
    pub cache_once_2d: Vec<(i32, i32, f32)>,
    pub flat_cache: Vec<(i32, i32, f32)>,
    /// 当前正在填充格点角点值时 `CellCache` 槽临时值与脏位时间戳。
    pub cell_cache: Vec<(u64, f32)>,
    /// 批量 `DensityVolume` 缓存槽（按槽位下标对应 `DensityPlan`）。
    pub volume_cache_2d: Vec<CachedVolume>,
    pub volume_cache_once: Vec<CachedVolume>,
    pub volume_flat_cache: Vec<CachedVolume>,
    pub volume_cell_cache: Vec<CachedVolume>,
    /// 递归体积求值复用的 `Vec<f32>` 内存池（限长 32，稳态零堆分配）。
    pub volume_pool: Vec<Vec<f32>>,
    pub blended_scratch_min: Vec<f32>,
    pub blended_scratch_max: Vec<f32>,
    /// 编译期静态节点包络 `[min, max]`（首次使用 `ChunkNoiseSampler` 时按种子噪声惰性填充一次）。
    pub node_bounds: Vec<(f32, f32)>,
    /// 插值网格缓冲区：按 `[slot_idx][corner_idx]` 布局，仅当切换到更大网格时扩展一次。
    pub interpolated_slabs: Vec<Vec<f64>>,
    /// 是否处于细胞插值激活模式（关闭时 `Interpolated` 节点直通标量求值）。
    pub cell_interpolation_active: bool,
    pub cell_origin_x: i32,
    pub cell_origin_y: i32,
    pub cell_origin_z: i32,
    pub cells_y_count: usize,
    pub current_corners_trilinear: Vec<[f64; 8]>,
    pub current_cell_interp_values: Vec<f32>,
    pub cell_width: i32,
    pub cell_height: i32,
    /// Layer 1 零分配平坦方块缓存（XZY 列连续：`((lx << 4) | lz) * height + ly`）。
    pub flat_blocks: Vec<BlockRuntimeId>,
    pub pack_indices: Vec<u16>,
}

impl ScratchBuffer {
    pub fn for_plan(plan: &DensityPlan) -> Self {
        let interp_cnt = plan.interpolated_slots;
        Self {
            eval_stamp: 1,
            cache_2d: vec![(i32::MIN, i32::MIN, 0.0); plan.cache_2d_count],
            cache_once: vec![([i32::MIN, i32::MIN, i32::MIN], 0, 0.0); plan.cache_once_count],
            cache_once_2d: vec![(i32::MIN, i32::MIN, 0.0); plan.cache_once_count],
            flat_cache: vec![(i32::MIN, i32::MIN, 0.0); plan.flat_cache_count],
            cell_cache: vec![(0, 0.0); plan.cell_cache_count],
            volume_cache_2d: vec![CachedVolume::default(); plan.cache_2d_count],
            volume_cache_once: vec![CachedVolume::default(); plan.cache_once_count],
            volume_flat_cache: vec![CachedVolume::default(); plan.flat_cache_count],
            volume_cell_cache: vec![CachedVolume::default(); plan.cell_cache_count],
            volume_pool: Vec::with_capacity(MAX_POOLED_VOLUMES),
            blended_scratch_min: Vec::new(),
            blended_scratch_max: Vec::new(),
            node_bounds: Vec::new(),
            interpolated_slabs: vec![Vec::new(); interp_cnt],
            cell_interpolation_active: false,
            cell_origin_x: 0,
            cell_origin_y: 0,
            cell_origin_z: 0,
            cells_y_count: 0,
            current_corners_trilinear: vec![[0.0; 8]; interp_cnt],
            current_cell_interp_values: vec![0.0; interp_cnt],
            cell_width: 4,
            cell_height: 8,
            flat_blocks: Vec::new(),
            pack_indices: Vec::new(),
        }
    }

    #[inline]
    pub fn prepare_flat_blocks(&mut self, height: usize, air: BlockRuntimeId) -> &mut Vec<BlockRuntimeId> {
        let len = 256 * height;
        self.flat_blocks.resize(len, air);
        self.flat_blocks[..len].fill(air);
        &mut self.flat_blocks
    }

    #[inline]
    pub fn reset_chunk_caches(&mut self) {
        self.cache_2d.fill((i32::MIN, i32::MIN, 0.0));
        self.cache_once_2d.fill((i32::MIN, i32::MIN, 0.0));
        self.flat_cache.fill((i32::MIN, i32::MIN, 0.0));
        self.advance_sample_stamp();
        for c in &mut self.volume_cache_2d {
            c.valid = false;
        }
        for c in &mut self.volume_cache_once {
            c.valid = false;
        }
        for c in &mut self.volume_flat_cache {
            c.valid = false;
        }
        for c in &mut self.volume_cell_cache {
            c.valid = false;
        }
    }

    #[inline]
    pub fn take_volume_buffer(&mut self, len: usize) -> Vec<f32> {
        let mut best_idx = None;
        let mut best_cap = usize::MAX;
        for (i, buf) in self.volume_pool.iter().enumerate() {
            let cap = buf.capacity();
            if cap >= len && cap < best_cap {
                best_cap = cap;
                best_idx = Some(i);
                if cap == len {
                    break;
                }
            }
        }
        let mut v = match best_idx {
            Some(i) => self.volume_pool.swap_remove(i),
            None => Vec::with_capacity(len.next_power_of_two().max(64)),
        };
        v.resize(len, 0.0);
        v
    }

    #[inline]
    pub fn return_volume_buffer(&mut self, mut buf: Vec<f32>) {
        if self.volume_pool.len() < MAX_POOLED_VOLUMES {
            buf.clear();
            self.volume_pool.push(buf);
        }
    }

    #[inline]
    pub fn advance_sample_stamp(&mut self) {
        self.eval_stamp = self.eval_stamp.wrapping_add(1);
        if self.eval_stamp == 0 {
            self.cache_once.fill(([i32::MIN, i32::MIN, i32::MIN], 0, 0.0));
            self.cell_cache.fill((0, 0.0));
            self.eval_stamp = 1;
        }
    }

    /// 预确保所有 `Interpolated` 网格缓冲区可容纳单个 XZ 区块角点列 `(cells_x+1)*(cells_z+1)*(cells_y+1)`。
    pub fn ensure_slab_capacity(&mut self, cells_xz: usize, cells_y: usize) {
        let needed = (cells_xz + 1) * (cells_xz + 1) * (cells_y + 1);
        self.cells_y_count = cells_y;
        for slab in &mut self.interpolated_slabs {
            if slab.len() < needed {
                slab.resize(needed, 0.0);
            }
        }
    }
}

/// 线程安全的有界 `ScratchBuffer` 归还池，池满后多余缓冲区直接释放，避免内存无界膨胀。
#[derive(Debug)]
pub struct ScratchPool {
    plan: std::sync::Arc<DensityPlan>,
    max_capacity: usize,
    buffers: Mutex<Vec<Box<ScratchBuffer>>>,
}

impl ScratchPool {
    pub fn new(plan: std::sync::Arc<DensityPlan>, max_capacity: usize) -> Self {
        let cap = max_capacity.max(1);
        Self {
            plan,
            max_capacity: cap,
            buffers: Mutex::new(Vec::with_capacity(cap)),
        }
    }

    pub fn acquire(&self) -> ScratchGuard<'_> {
        let mut buf = self
            .buffers
            .lock()
            .pop()
            .unwrap_or_else(|| Box::new(ScratchBuffer::for_plan(&self.plan)));
        buf.reset_chunk_caches();
        ScratchGuard {
            pool: self,
            buf: Some(buf),
        }
    }

    fn release(&self, buf: Box<ScratchBuffer>) {
        let mut guard = self.buffers.lock();
        if guard.len() < self.max_capacity {
            guard.push(buf);
        }
    }
}

/// RAII 借用守卫：脱离作用域后自动回收至池中。
pub struct ScratchGuard<'a> {
    pool: &'a ScratchPool,
    buf: Option<Box<ScratchBuffer>>,
}

impl<'a> std::ops::Deref for ScratchGuard<'a> {
    type Target = ScratchBuffer;
    fn deref(&self) -> &Self::Target {
        self.buf.as_ref().expect("scratch buffer active")
    }
}

impl<'a> std::ops::DerefMut for ScratchGuard<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.buf.as_mut().expect("scratch buffer active")
    }
}

impl<'a> Drop for ScratchGuard<'a> {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take() {
            self.pool.release(buf);
        }
    }
}
