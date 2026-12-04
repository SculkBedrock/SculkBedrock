//! 密度函数与 `ChunkNoiseSampler` 求值执行器（标量直采 + 细胞角点三线性插值双模式）。

use crate::density::compiler::{DensityOp, DensityPlan, NodeId};
use crate::density::volume::DensityVolume;
use crate::noise::{BlendedId, SeededNoiseBank};
use crate::pipeline::scratch::ScratchBuffer;
use crate::schema::density_function::{CacheMarkerKind, CoordinateAxis, DistanceMetric, RarityValueMapper};

/// Beardifier 等外部结构密度微扰钩子（Phase 3 注入结构包络盒，Phase 1 默认零贡献）。
pub trait BeardifierSampler {
    fn sample(&self, block_x: i32, block_y: i32, block_z: i32) -> f64;

    fn fill_volume(&self, buffer: &mut [f32], volume: &DensityVolume) {
        volume.fill_with(buffer, |x, y, z| self.sample(x, y, z) as f32);
    }
}

/// Y 无关 `CacheOnce` 槽位在标量快路径中的 `y` 哨兵（世界 y 合法范围远小于该值）。
const Y_INDEPENDENT_SENTINEL: i32 = i32::MIN;

/// 空 Beardifier（Layer 1 无结构盒时零开销）。
#[derive(Clone, Copy, Debug, Default)]
pub struct ZeroBeardifier;

impl BeardifierSampler for ZeroBeardifier {
    #[inline(always)]
    fn sample(&self, _x: i32, _y: i32, _z: i32) -> f64 {
        0.0
    }

    #[inline(always)]
    fn fill_volume(&self, buffer: &mut [f32], _volume: &DensityVolume) {
        buffer.fill(0.0);
    }
}

/// 高性能无锁区块噪声采样器（`ChunkNoiseSampler`）。
pub struct ChunkNoiseSampler<'a, B: BeardifierSampler = ZeroBeardifier> {
    pub plan: &'a DensityPlan,
    pub noises: &'a SeededNoiseBank,
    pub scratch: &'a mut ScratchBuffer,
    pub beardifier: &'a B,
}

impl<'a> ChunkNoiseSampler<'a, ZeroBeardifier> {
    pub fn new(
        plan: &'a DensityPlan,
        noises: &'a SeededNoiseBank,
        scratch: &'a mut ScratchBuffer,
    ) -> Self {
        static ZERO: ZeroBeardifier = ZeroBeardifier;
        Self {
            plan,
            noises,
            scratch,
            beardifier: &ZERO,
        }
    }
}

impl<'a, B: BeardifierSampler> ChunkNoiseSampler<'a, B> {
    pub fn with_beardifier(
        plan: &'a DensityPlan,
        noises: &'a SeededNoiseBank,
        scratch: &'a mut ScratchBuffer,
        beardifier: &'a B,
    ) -> Self {
        Self {
            plan,
            noises,
            scratch,
            beardifier,
        }
    }

    /// 精确标量采样（`f32`）：关闭细胞网格插值，直接对坐标 `(x, y, z)` 执行完整 DAG 求值（与 PumpkinMC 逐位一致）。
    #[inline]
    pub fn sample_direct_f32(&mut self, node: NodeId, x: i32, y: i32, z: i32) -> f32 {
        let prev = self.scratch.cell_interpolation_active;
        self.scratch.cell_interpolation_active = false;
        self.scratch.advance_sample_stamp();
        let val = self.eval_node_f32(node, x, y, z);
        self.scratch.cell_interpolation_active = prev;
        val
    }

    /// 精确标量采样：关闭细胞网格插值，直接对坐标 `(x, y, z)` 执行完整 DAG 求值。
    #[inline]
    pub fn sample_direct(&mut self, node: NodeId, x: i32, y: i32, z: i32) -> f64 {
        f64::from(self.sample_direct_f32(node, x, y, z))
    }

    /// 为整个区块预填充所有 `Interpolated` 槽位的格点角点缓存，对齐 PumpkinMC `ChunkNoiseGenerator::sample_start_y`。
    pub fn fill_chunk_corners(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
        cell_width: i32,
        cell_height: i32,
    ) {
        let cw = cell_width.max(1);
        let ch = cell_height.max(1);
        let cells_xz = (16 / cw).max(1) as usize;
        let cells_y = (height / ch).max(1) as usize;
        let base_x = chunk_x * 16;
        let base_z = chunk_z * 16;

        self.scratch.cell_width = cw;
        self.scratch.cell_height = ch;
        self.scratch.cell_origin_x = base_x;
        self.scratch.cell_origin_y = min_y;
        self.scratch.cell_origin_z = base_z;
        self.scratch.ensure_slab_capacity(cells_xz, cells_y);
        self.scratch.cell_interpolation_active = false;

        let stride_z = cells_y + 1;
        let stride_x = (cells_xz + 1) * stride_z;
        let num_interp = self.plan.interpolated_nodes.len();

        for cx in 0..=cells_xz {
            let bx = base_x + (cx as i32) * cw;
            for cz in 0..=cells_xz {
                let bz = base_z + (cz as i32) * cw;
                for cy in 0..=cells_y {
                    let by = min_y + (cy as i32) * ch;
                    let idx = cx * stride_x + cz * stride_z + cy;
                    self.scratch.advance_sample_stamp();
                    for slot in 0..num_interp {
                        let target = self.plan.interpolated_nodes[slot];
                        let val = f64::from(self.eval_node_f32(target, bx, by, bz));
                        self.scratch.interpolated_slabs[slot][idx] = val;
                    }
                }
            }
        }
        self.scratch.cell_interpolation_active = true;
    }

    /// 选定单个细胞 `(cx, cy, cz)`，把 8 个角点装入快表并激活三线性插值。
    #[inline]
    pub fn select_cell(&mut self, cx: usize, cy: usize, cz: usize) {
        let cells_xz = (16 / self.scratch.cell_width.max(1)).max(1) as usize;
        let stride_z = self.scratch.cells_y_count + 1;
        let stride_x = (cells_xz + 1) * stride_z;

        let i000 = cx * stride_x + cz * stride_z + cy;
        let i100 = (cx + 1) * stride_x + cz * stride_z + cy;
        let i010 = i000 + 1;
        let i110 = i100 + 1;
        let i001 = cx * stride_x + (cz + 1) * stride_z + cy;
        let i101 = (cx + 1) * stride_x + (cz + 1) * stride_z + cy;
        let i011 = i001 + 1;
        let i111 = i101 + 1;

        let num_interp = self.plan.interpolated_nodes.len();
        for slot in 0..num_interp {
            let slab = &self.scratch.interpolated_slabs[slot];
            self.scratch.current_corners_trilinear[slot] = [
                slab[i000], slab[i100], slab[i010], slab[i110], slab[i001], slab[i101], slab[i011],
                slab[i111],
            ];
        }
    }

    /// 更新当前细胞内部偏移 `(dx, dy, dz)` 并计算每个 `Interpolated` 槽位的插值结果，再求值根节点。
    #[inline]
    pub fn sample_in_cell(
        &mut self,
        root: NodeId,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        tx: f64,
        ty: f64,
        tz: f64,
    ) -> f64 {
        let tx32 = tx as f32;
        let ty32 = ty as f32;
        let tz32 = tz as f32;
        let num_interp = self.plan.interpolated_nodes.len();
        for slot in 0..num_interp {
            let c = self.scratch.current_corners_trilinear[slot];
            let x00 = (c[0] as f32) + tx32 * ((c[1] as f32) - (c[0] as f32));
            let x10 = (c[2] as f32) + tx32 * ((c[3] as f32) - (c[2] as f32));
            let x01 = (c[4] as f32) + tx32 * ((c[5] as f32) - (c[4] as f32));
            let x11 = (c[6] as f32) + tx32 * ((c[7] as f32) - (c[6] as f32));
            let xy0 = x00 + ty32 * (x10 - x00);
            let xy1 = x01 + ty32 * (x11 - x01);
            self.scratch.current_cell_interp_values[slot] = xy0 + tz32 * (xy1 - xy0);
        }
        self.scratch.advance_sample_stamp();
        f64::from(self.eval_node_f32(root, block_x, block_y, block_z))
    }

    #[inline]
    fn eval_node_f32(&mut self, node: NodeId, x: i32, y: i32, z: i32) -> f32 {
        // 先把不可变借用提到局部变量：递归调用会重新借用 `&mut self`，
        // 若每次都经 `self.plan` / `self.noises` 取引用，编译器必须在每次递归后重载字段。
        let plan: &'a DensityPlan = self.plan;
        let noises: &'a SeededNoiseBank = self.noises;
        let op = &plan.ops[node.0 as usize];
        match op {
            DensityOp::Constant(v) => *v as f32,
            DensityOp::Abs(a) => self.eval_node_f32(*a, x, y, z).abs(),
            DensityOp::Square(a) => {
                let v = self.eval_node_f32(*a, x, y, z);
                v * v
            }
            DensityOp::Cube(a) => {
                let v = self.eval_node_f32(*a, x, y, z);
                v * v * v
            }
            DensityOp::HalfNegative(a) => {
                let v = self.eval_node_f32(*a, x, y, z);
                if v > 0.0 { v } else { v * 0.5 }
            }
            DensityOp::QuarterNegative(a) => {
                let v = self.eval_node_f32(*a, x, y, z);
                if v > 0.0 { v } else { v * 0.25 }
            }
            DensityOp::Squeeze(a) => {
                let v = self.eval_node_f32(*a, x, y, z).clamp(-1.0, 1.0);
                v / 2.0 - v * v * v / 24.0
            }
            DensityOp::Negate(a) => -self.eval_node_f32(*a, x, y, z),
            DensityOp::Invert(a) => {
                let v = self.eval_node_f32(*a, x, y, z);
                if v == 0.0 { f32::INFINITY } else { 1.0 / v }
            }
            DensityOp::Add(a, b) => {
                self.eval_node_f32(*a, x, y, z) + self.eval_node_f32(*b, x, y, z)
            }
            DensityOp::Sub(a, b) => {
                self.eval_node_f32(*a, x, y, z) - self.eval_node_f32(*b, x, y, z)
            }
            DensityOp::Mul(a, b) => {
                let va = self.eval_node_f32(*a, x, y, z);
                if va == 0.0 {
                    0.0
                } else {
                    va * self.eval_node_f32(*b, x, y, z)
                }
            }
            DensityOp::Div(a, b) => {
                let va = self.eval_node_f32(*a, x, y, z);
                if va == 0.0 {
                    0.0
                } else {
                    let vb = self.eval_node_f32(*b, x, y, z);
                    if vb == 0.0 { 0.0 } else { va / vb }
                }
            }
            DensityOp::Min(a, b) => {
                let va = self.eval_node_f32(*a, x, y, z);
                va.min(self.eval_node_f32(*b, x, y, z))
            }
            DensityOp::Max(a, b) => {
                let va = self.eval_node_f32(*a, x, y, z);
                va.max(self.eval_node_f32(*b, x, y, z))
            }
            DensityOp::Lerp {
                alpha,
                first,
                second,
            } => {
                let t = self.eval_node_f32(*alpha, x, y, z);
                if t == 0.0 {
                    return self.eval_node_f32(*first, x, y, z);
                }
                if t == 1.0 {
                    return self.eval_node_f32(*second, x, y, z);
                }
                let v1 = self.eval_node_f32(*first, x, y, z);
                let v2 = self.eval_node_f32(*second, x, y, z);
                v1 + t * (v2 - v1)
            }
            DensityOp::Clamp { input, min, max } => {
                self.eval_node_f32(*input, x, y, z).clamp(*min as f32, *max as f32)
            }
            DensityOp::YClampedGradient {
                from_y,
                to_y,
                from_value,
                to_value,
            } => clamped_map_f32(y, *from_y, *to_y, *from_value as f32, *to_value as f32),
            DensityOp::AxisGradient {
                axis,
                from_coord,
                to_coord,
                from_value,
                to_value,
            } => {
                let c = match axis {
                    CoordinateAxis::X => x,
                    CoordinateAxis::Y => y,
                    CoordinateAxis::Z => z,
                };
                clamped_map_f32(c, *from_coord, *to_coord, *from_value as f32, *to_value as f32)
            }
            DensityOp::Noise {
                noise,
                xz_scale,
                y_scale,
            } => noises.sample_double_perlin_f32(
                *noise,
                f64::from(x) * *xz_scale,
                f64::from(y) * *y_scale,
                f64::from(z) * *xz_scale,
            ),
            DensityOp::ShiftedNoise {
                noise,
                xz_scale,
                y_scale,
                shift_x,
                shift_y,
                shift_z,
            } => {
                let sx = f64::from(x) * *xz_scale + f64::from(self.eval_node_f32(*shift_x, x, y, z));
                let sy = f64::from(y) * *y_scale + f64::from(self.eval_node_f32(*shift_y, x, y, z));
                let sz = f64::from(z) * *xz_scale + f64::from(self.eval_node_f32(*shift_z, x, y, z));
                noises.sample_double_perlin_f32(*noise, sx, sy, sz)
            }
            DensityOp::ShiftA(nid) => {
                self.noises
                    .sample_double_perlin_f32(*nid, f64::from(x) * 0.25, 0.0, f64::from(z) * 0.25)
                    * 4.0
            }
            DensityOp::ShiftB(nid) => {
                self.noises
                    .sample_double_perlin_f32(*nid, f64::from(z) * 0.25, f64::from(x) * 0.25, 0.0)
                    * 4.0
            }
            DensityOp::Shift(nid) => {
                noises.sample_double_perlin_f32(
                    *nid,
                    f64::from(x) * 0.25,
                    f64::from(y) * 0.25,
                    f64::from(z) * 0.25,
                ) * 4.0
            }
            DensityOp::OldBlendedNoise { blended_idx } => self
                .noises
                .sample_blended_f32(crate::noise::BlendedId(*blended_idx), x, y, z),
            DensityOp::WeirdScaledSampler {
                mapper,
                noise,
                input,
            } => {
                let v = self.eval_node_f32(*input, x, y, z);
                let mult = match mapper {
                    RarityValueMapper::Type1 => rarity_scale_3d_f32(v),
                    RarityValueMapper::Type2 => rarity_scale_2d_f32(v),
                };
                mult * self
                    .noises
                    .sample_double_perlin_f32(
                        *noise,
                        f64::from(x) / f64::from(mult),
                        f64::from(y) / f64::from(mult),
                        f64::from(z) / f64::from(mult),
                    )
                    .abs()
            }
            DensityOp::IntervalSelect {
                input,
                thresholds_start,
                thresholds_len,
                funcs_start,
                funcs_len,
            } => {
                let v = self.eval_node_f32(*input, x, y, z);
                let ts = &self.plan.thresholds_pool
                    [*thresholds_start as usize..(*thresholds_start as usize + *thresholds_len as usize)];
                let fs = &self.plan.interval_funcs_pool
                    [*funcs_start as usize..(*funcs_start as usize + *funcs_len as usize)];
                let mut branch = ts.len();
                for (i, &t) in ts.iter().enumerate() {
                    if v < t as f32 {
                        branch = i;
                        break;
                    }
                }
                let target = fs.get(branch).copied().unwrap_or_else(|| fs[fs.len() - 1]);
                self.eval_node_f32(target, x, y, z)
            }
            DensityOp::Spline(spline_idx) => {
                let idx = *spline_idx;
                let splines = &self.plan.splines;
                eval_compiled_spline_f32(splines, idx, &mut |coord_node| {
                    self.eval_node_f32(coord_node, x, y, z)
                })
            }
            DensityOp::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let v = self.eval_node_f32(*input, x, y, z);
                if (*min_inclusive as f32) <= v && v < (*max_exclusive as f32) {
                    self.eval_node_f32(*when_in_range, x, y, z)
                } else {
                    self.eval_node_f32(*when_out_of_range, x, y, z)
                }
            }
            DensityOp::Cache { kind, slot, arg } => {
                let slot_idx = *slot as usize;
                match kind {
                    CacheMarkerKind::Cache2d => {
                        let (lx, lz, val) = self.scratch.cache_2d[slot_idx];
                        if lx == x && lz == z {
                            return val;
                        }
                        let indep = self.plan.is_y_independent[arg.0 as usize];
                        let vc = &self.scratch.volume_cache_2d[slot_idx];
                        if vc.valid {
                            let check_y = if indep && vc.volume.size_y == 1 {
                                vc.volume.min_block_y
                            } else {
                                y
                            };
                            if let Some(idx) = vc.volume.index_of_block(x, check_y, z) {
                                let v = vc.buffer[idx];
                                self.scratch.cache_2d[slot_idx] = (x, z, v);
                                return v;
                            }
                        }
                        let computed = self.eval_node_f32(*arg, x, y, z);
                        self.scratch.cache_2d[slot_idx] = (x, z, computed);
                        computed
                    }
                    CacheMarkerKind::CacheOnce => {
                        // Y 无关节点在同一 `eval_stamp` 内只需按 `(x, z)` 命中：
                        // `FindTopSurface` 会沿 Y 逐 `cell_height` 下探求值 `density`，
                        // 若仍比对 `y`，`offset` / `factor` / `continents` / `erosion`
                        // / `ridges` / `shift_*` 这些 `cache` 节点会在每次下探时全部 Miss，
                        // 单列可放大 15~30 倍重复求值。用 `y` 哨兵把键退化为 `(x, z)`，
                        // 与「节点值不依赖 y」的编译期事实一致，逐位等价。
                        let stamp = self.scratch.eval_stamp;
                        let indep = self.plan.is_y_independent[arg.0 as usize];
                        // Y 无关且不处于细胞插值模式时，节点值是 `(x, z)` 的纯函数：
                        // 提升为区块级 2D 缓存（跨 `eval_stamp` 有效），消除
                        // `erosion` 之类节点沿整列逐体素的重复求值。
                        if indep && !self.scratch.cell_interpolation_active {
                            let (cx2, cz2, v2) = self.scratch.cache_once_2d[slot_idx];
                            if cx2 == x && cz2 == z {
                                return v2;
                            }
                        }
                        let key_y = if indep { Y_INDEPENDENT_SENTINEL } else { y };
                        let (cached_pos, cached_stamp, val) = self.scratch.cache_once[slot_idx];
                        if cached_stamp == stamp && cached_pos == [x, key_y, z] {
                            return val;
                        }
                        let vc = &self.scratch.volume_cache_once[slot_idx];
                        if vc.valid {
                            let check_y = if indep && vc.volume.size_y == 1 {
                                vc.volume.min_block_y
                            } else {
                                y
                            };
                            if let Some(idx) = vc.volume.index_of_block(x, check_y, z) {
                                let v = vc.buffer[idx];
                                self.scratch.cache_once[slot_idx] = ([x, key_y, z], stamp, v);
                                if indep && !self.scratch.cell_interpolation_active {
                                    self.scratch.cache_once_2d[slot_idx] = (x, z, v);
                                }
                                return v;
                            }
                        }
                        let computed = self.eval_node_f32(*arg, x, y, z);
                        self.scratch.cache_once[slot_idx] = ([x, key_y, z], stamp, computed);
                        if indep && !self.scratch.cell_interpolation_active {
                            self.scratch.cache_once_2d[slot_idx] = (x, z, computed);
                        }
                        computed
                    }
                    CacheMarkerKind::FlatCache => {
                        let qx = x >> 2;
                        let qz = z >> 2;
                        let (lqx, lqz, val) = self.scratch.flat_cache[slot_idx];
                        if lqx == qx && lqz == qz {
                            return val;
                        }
                        let vc = &self.scratch.volume_flat_cache[slot_idx];
                        if vc.valid {
                            if let Some(idx) = vc.volume.index_of_block(qx << 2, 0, qz << 2) {
                                let v = vc.buffer[idx];
                                self.scratch.flat_cache[slot_idx] = (qx, qz, v);
                                return v;
                            }
                        }
                        let computed = self.eval_node_f32(*arg, qx << 2, 0, qz << 2);
                        self.scratch.flat_cache[slot_idx] = (qx, qz, computed);
                        computed
                    }
                    CacheMarkerKind::Interpolated => {
                        if self.scratch.cell_interpolation_active {
                            self.scratch.current_cell_interp_values[slot_idx]
                        } else {
                            self.eval_node_f32(*arg, x, y, z)
                        }
                    }
                    CacheMarkerKind::CacheAllInCell => {
                        let stamp = self.scratch.eval_stamp;
                        let (cached_stamp, val) = self.scratch.cell_cache[slot_idx];
                        if cached_stamp == stamp {
                            return val;
                        }
                        let computed = self.eval_node_f32(*arg, x, y, z);
                        self.scratch.cell_cache[slot_idx] = (stamp, computed);
                        computed
                    }
                }
            }
            DensityOp::BlendAlpha => 1.0,
            DensityOp::BlendOffset => 0.0,
            DensityOp::BlendDensity(a) => self.eval_node_f32(*a, x, y, z),
            DensityOp::Beardifier => self.beardifier.sample(x, y, z) as f32,
            DensityOp::EndIslands {
                include_main_island,
            } => {
                // PumpkinMC 精确除法 `pos.x / 8, pos.z / 8`（正数向零截断，外岛与 Java 一致）
                let _ = include_main_island;
                self.noises
                    .end_islands
                    .sample_end_islands(x, z, *include_main_island) as f32
            }
            DensityOp::Slice {
                axis,
                coord,
                input,
            } => {
                let (sx, sy, sz) = match axis {
                    CoordinateAxis::X => (*coord, y, z),
                    CoordinateAxis::Y => (x, *coord, z),
                    CoordinateAxis::Z => (x, y, *coord),
                };
                self.eval_node_f32(*input, sx, sy, sz)
            }
            DensityOp::DistanceToPoint { metric, point } => {
                let dx = (f64::from(x) - point[0]) as f32;
                let dy = (f64::from(y) - point[1]) as f32;
                let dz = (f64::from(z) - point[2]) as f32;
                match metric {
                    DistanceMetric::Euclidean => (dx * dx + dy * dy + dz * dz).sqrt(),
                    DistanceMetric::Manhattan => dx.abs() + dy.abs() + dz.abs(),
                    DistanceMetric::Chebyshev => dx.abs().max(dy.abs()).max(dz.abs()),
                }
            }
            DensityOp::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                let upper = self.eval_node_f32(*upper_bound, x, 0, z);
                let step = (*cell_height).max(1);
                let top_y = (upper / step as f32).floor() as i32 * step;
                if top_y <= *lower_bound {
                    return *lower_bound as f32;
                }
                let mut cur_y = top_y;
                while cur_y >= *lower_bound {
                    if self.eval_node_f32(*density, x, cur_y, z) > 0.0 {
                        return cur_y as f32;
                    }
                    cur_y -= step;
                }
                *lower_bound as f32
            }
        }
    }

    /// 惰性预计算当前 `DensityPlan` + `SeededNoiseBank` 各节点的数值上下界（供 `Min`/`Max` 批量剪枝使用）。
    fn ensure_node_bounds(&mut self) {
        if self.scratch.node_bounds.len() == self.plan.ops.len() {
            return;
        }
        let mut bounds: Vec<(f32, f32)> = Vec::with_capacity(self.plan.ops.len());
        for op in &self.plan.ops {
            let b = match op {
                DensityOp::Constant(v) => {
                    let f = *v as f32;
                    (f, f)
                }
                DensityOp::Abs(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    if amin >= 0.0 {
                        (amin, amax)
                    } else if amax <= 0.0 {
                        (-amax, -amin)
                    } else {
                        (0.0, (-amin).max(amax))
                    }
                }
                DensityOp::Square(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    let sq0 = amin * amin;
                    let sq1 = amax * amax;
                    if amin <= 0.0 && amax >= 0.0 {
                        (0.0, sq0.max(sq1))
                    } else {
                        (sq0.min(sq1), sq0.max(sq1))
                    }
                }
                DensityOp::Cube(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    (amin * amin * amin, amax * amax * amax)
                }
                DensityOp::HalfNegative(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    let f = |v: f32| if v > 0.0 { v } else { v * 0.5 };
                    (f(amin), f(amax))
                }
                DensityOp::QuarterNegative(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    let f = |v: f32| if v > 0.0 { v } else { v * 0.25 };
                    (f(amin), f(amax))
                }
                DensityOp::Squeeze(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    let f = |v: f32| {
                        let c = v.clamp(-1.0, 1.0);
                        c / 2.0 - c * c * c / 24.0
                    };
                    (f(amin), f(amax))
                }
                DensityOp::Negate(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    (-amax, -amin)
                }
                DensityOp::Invert(a) => {
                    let (amin, amax) = bounds[a.0 as usize];
                    if amin <= 0.0 && amax >= 0.0 {
                        (f32::NEG_INFINITY, f32::INFINITY)
                    } else {
                        (1.0 / amax, 1.0 / amin)
                    }
                }
                DensityOp::Add(a, b) => {
                    let (a0, a1) = bounds[a.0 as usize];
                    let (b0, b1) = bounds[b.0 as usize];
                    (a0 + b0, a1 + b1)
                }
                DensityOp::Sub(a, b) => {
                    let (a0, a1) = bounds[a.0 as usize];
                    let (b0, b1) = bounds[b.0 as usize];
                    (a0 - b1, a1 - b0)
                }
                DensityOp::Mul(a, b) => {
                    let (a0, a1) = bounds[a.0 as usize];
                    let (b0, b1) = bounds[b.0 as usize];
                    if !a0.is_finite() || !a1.is_finite() || !b0.is_finite() || !b1.is_finite() {
                        (f32::NEG_INFINITY, f32::INFINITY)
                    } else {
                        let p = [a0 * b0, a0 * b1, a1 * b0, a1 * b1];
                        (
                            p[0].min(p[1]).min(p[2]).min(p[3]),
                            p[0].max(p[1]).max(p[2]).max(p[3]),
                        )
                    }
                }
                DensityOp::Div(_, _) => (f32::NEG_INFINITY, f32::INFINITY),
                DensityOp::Min(a, b) => {
                    let (a0, a1) = bounds[a.0 as usize];
                    let (b0, b1) = bounds[b.0 as usize];
                    (a0.min(b0), a1.min(b1))
                }
                DensityOp::Max(a, b) => {
                    let (a0, a1) = bounds[a.0 as usize];
                    let (b0, b1) = bounds[b.0 as usize];
                    (a0.max(b0), a1.max(b1))
                }
                DensityOp::Lerp {
                    alpha,
                    first,
                    second,
                } => {
                    let (t0, t1) = bounds[alpha.0 as usize];
                    let (f0, f1) = bounds[first.0 as usize];
                    let (s0, s1) = bounds[second.0 as usize];
                    if t0 >= 0.0 && t1 <= 1.0 {
                        (f0.min(s0), f1.max(s1))
                    } else {
                        (f32::NEG_INFINITY, f32::INFINITY)
                    }
                }
                DensityOp::Clamp { input: _, min, max } => (*min as f32, *max as f32),
                DensityOp::YClampedGradient {
                    from_value,
                    to_value,
                    ..
                }
                | DensityOp::AxisGradient {
                    from_value,
                    to_value,
                    ..
                } => {
                    let a = *from_value as f32;
                    let b = *to_value as f32;
                    (a.min(b), a.max(b))
                }
                DensityOp::Noise { noise, .. } | DensityOp::ShiftedNoise { noise, .. } => {
                    let m = self.noises.double_perlin(*noise).max_value as f32;
                    (-m, m)
                }
                DensityOp::ShiftA(n) | DensityOp::ShiftB(n) | DensityOp::Shift(n) => {
                    let m = self.noises.double_perlin(*n).max_value as f32 * 4.0;
                    (-m, m)
                }
                DensityOp::OldBlendedNoise { blended_idx } => {
                    let m = self.noises.blended(BlendedId(*blended_idx)).max_value as f32;
                    (-m, m)
                }
                DensityOp::WeirdScaledSampler { mapper, noise, .. } => {
                    let mult_max = match mapper {
                        RarityValueMapper::Type1 => 2.0f32,
                        RarityValueMapper::Type2 => 3.0f32,
                    };
                    let m = (self.noises.double_perlin(*noise).max_value as f32) * mult_max;
                    (0.0, m)
                }
                DensityOp::IntervalSelect {
                    funcs_start,
                    funcs_len,
                    ..
                } => {
                    let fs = &self.plan.interval_funcs_pool
                        [*funcs_start as usize..(*funcs_start as usize + *funcs_len as usize)];
                    let mut lo = f32::INFINITY;
                    let mut hi = f32::NEG_INFINITY;
                    for &f in fs {
                        let (a, b) = bounds[f.0 as usize];
                        lo = lo.min(a);
                        hi = hi.max(b);
                    }
                    (lo, hi)
                }
                DensityOp::Spline(idx) => self.plan.splines.bounds(*idx, &bounds),
                DensityOp::RangeChoice {
                    when_in_range,
                    when_out_of_range,
                    ..
                } => {
                    let (a0, a1) = bounds[when_in_range.0 as usize];
                    let (b0, b1) = bounds[when_out_of_range.0 as usize];
                    (a0.min(b0), a1.max(b1))
                }
                DensityOp::Cache { arg, .. }
                | DensityOp::BlendDensity(arg)
                | DensityOp::Slice { input: arg, .. } => bounds[arg.0 as usize],
                DensityOp::BlendAlpha => (1.0, 1.0),
                DensityOp::BlendOffset => (0.0, 0.0),
                DensityOp::Beardifier | DensityOp::FindTopSurface { .. } => {
                    (f32::NEG_INFINITY, f32::INFINITY)
                }
                DensityOp::EndIslands { .. } => (-0.84375, 0.5625),
                DensityOp::DistanceToPoint { .. } => (0.0, f32::INFINITY),
            };
            bounds.push(b);
        }
        self.scratch.node_bounds = bounds;
    }

    /// PumpkinMC 对齐的三维批量密度求值入口（Y 内循环、池化临时缓冲区、`Interpolated` 增量插值与 2D Y 折叠）。
    pub fn sample_volume(
        &mut self,
        root: NodeId,
        buffer: &mut [f32],
        volume: &DensityVolume,
        default_cw: i32,
        default_ch: i32,
    ) {
        debug_assert_eq!(buffer.len(), volume.size());
        self.ensure_node_bounds();
        self.sample_volume_inner(root, buffer, volume, default_cw.max(1), default_ch.max(1));
    }

    fn broadcast_y_slice(&mut self, node: NodeId, buffer: &mut [f32], volume: &DensityVolume, slice_y: i32, cw: i32, ch: i32) {
        let col_vol = DensityVolume::new(
            volume.size_x,
            1,
            volume.size_z,
            volume.min_block_x,
            slice_y,
            volume.min_block_z,
            volume.step_block_x,
            1,
            volume.step_block_z,
        );
        let col_len = col_vol.size();
        let mut col_buf = self.scratch.take_volume_buffer(col_len);
        self.sample_volume_inner(node, &mut col_buf, &col_vol, cw, ch);
        let sy = volume.size_y;
        let sx = volume.size_x;
        let mut col_idx = 0usize;
        for z in 0..volume.size_z {
            for x in 0..sx {
                let val = col_buf[col_idx];
                col_idx += 1;
                let dst = (z * sx + x) * sy;
                buffer[dst..dst + sy].fill(val);
            }
        }
        self.scratch.return_volume_buffer(col_buf);
    }

    fn sample_volume_inner(
        &mut self,
        node: NodeId,
        buffer: &mut [f32],
        volume: &DensityVolume,
        default_cw: i32,
        default_ch: i32,
    ) {
        let node_idx = node.0 as usize;
        if volume.size_y > 1
            && self.plan.is_y_independent[node_idx]
            && !matches!(
                self.plan.ops[node_idx],
                DensityOp::Constant(_)
                    | DensityOp::Noise { .. }
                    | DensityOp::ShiftA(_)
                    | DensityOp::ShiftB(_)
                    | DensityOp::EndIslands { .. }
                    | DensityOp::BlendAlpha
                    | DensityOp::BlendOffset
                    | DensityOp::Cache { .. }
                    | DensityOp::Slice { .. }
                    | DensityOp::AxisGradient { .. }
                    | DensityOp::FindTopSurface { .. }
            )
        {
            self.broadcast_y_slice(node, buffer, volume, 0, default_cw, default_ch);
            return;
        }

        let op = self.plan.ops[node_idx].clone();
        match op {
            DensityOp::Constant(v) => {
                buffer.fill(v as f32);
            }
            DensityOp::Abs(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    *v = v.abs();
                }
            }
            DensityOp::Square(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    *v *= *v;
                }
            }
            DensityOp::Cube(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    let x = *v;
                    *v = x * x * x;
                }
            }
            DensityOp::HalfNegative(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    if *v <= 0.0 {
                        *v *= 0.5;
                    }
                }
            }
            DensityOp::QuarterNegative(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    if *v <= 0.0 {
                        *v *= 0.25;
                    }
                }
            }
            DensityOp::Squeeze(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    let c = v.clamp(-1.0, 1.0);
                    *v = c / 2.0 - c * c * c / 24.0;
                }
            }
            DensityOp::Negate(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    *v = -*v;
                }
            }
            DensityOp::Invert(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                for v in buffer.iter_mut() {
                    *v = if *v == 0.0 { f32::INFINITY } else { 1.0 / *v };
                }
            }
            DensityOp::Add(a, b) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                let mut rhs = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(b, &mut rhs, volume, default_cw, default_ch);
                for (dst, &r) in buffer.iter_mut().zip(rhs.iter()) {
                    *dst += r;
                }
                self.scratch.return_volume_buffer(rhs);
            }
            DensityOp::Sub(a, b) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                let mut rhs = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(b, &mut rhs, volume, default_cw, default_ch);
                for (dst, &r) in buffer.iter_mut().zip(rhs.iter()) {
                    *dst -= r;
                }
                self.scratch.return_volume_buffer(rhs);
            }
            DensityOp::Mul(a, b) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                if buffer.iter().all(|&v| v == 0.0) {
                    return;
                }
                let mut rhs = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(b, &mut rhs, volume, default_cw, default_ch);
                for (dst, &r) in buffer.iter_mut().zip(rhs.iter()) {
                    if *dst != 0.0 {
                        *dst *= r;
                    }
                }
                self.scratch.return_volume_buffer(rhs);
            }
            DensityOp::Div(a, b) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                if buffer.iter().all(|&v| v == 0.0) {
                    return;
                }
                let mut rhs = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(b, &mut rhs, volume, default_cw, default_ch);
                for (dst, &r) in buffer.iter_mut().zip(rhs.iter()) {
                    *dst = if *dst == 0.0 || r == 0.0 { 0.0 } else { *dst / r };
                }
                self.scratch.return_volume_buffer(rhs);
            }
            DensityOp::Min(a, b) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                let (b_min, _) = self.scratch.node_bounds[b.0 as usize];
                if b_min.is_finite() && buffer.iter().all(|&v| v < b_min) {
                    return;
                }
                let mut rhs = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(b, &mut rhs, volume, default_cw, default_ch);
                for (dst, &r) in buffer.iter_mut().zip(rhs.iter()) {
                    *dst = dst.min(r);
                }
                self.scratch.return_volume_buffer(rhs);
            }
            DensityOp::Max(a, b) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
                let (_, b_max) = self.scratch.node_bounds[b.0 as usize];
                if b_max.is_finite() && buffer.iter().all(|&v| v > b_max) {
                    return;
                }
                let mut rhs = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(b, &mut rhs, volume, default_cw, default_ch);
                for (dst, &r) in buffer.iter_mut().zip(rhs.iter()) {
                    *dst = dst.max(r);
                }
                self.scratch.return_volume_buffer(rhs);
            }
            DensityOp::Lerp {
                alpha,
                first,
                second,
            } => {
                self.sample_volume_inner(alpha, buffer, volume, default_cw, default_ch);
                if buffer.iter().all(|&t| t == 0.0) {
                    self.sample_volume_inner(first, buffer, volume, default_cw, default_ch);
                    return;
                }
                if buffer.iter().all(|&t| t == 1.0) {
                    self.sample_volume_inner(second, buffer, volume, default_cw, default_ch);
                    return;
                }
                let mut b_first = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(first, &mut b_first, volume, default_cw, default_ch);
                let mut b_second = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(second, &mut b_second, volume, default_cw, default_ch);
                for ((dst, &f), &s) in buffer.iter_mut().zip(b_first.iter()).zip(b_second.iter()) {
                    let t = *dst;
                    *dst = if t == 0.0 {
                        f
                    } else if t == 1.0 {
                        s
                    } else {
                        f + t * (s - f)
                    };
                }
                self.scratch.return_volume_buffer(b_first);
                self.scratch.return_volume_buffer(b_second);
            }
            DensityOp::Clamp { input, min, max } => {
                self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                let lo = min as f32;
                let hi = max as f32;
                for v in buffer.iter_mut() {
                    *v = v.clamp(lo, hi);
                }
            }
            DensityOp::YClampedGradient {
                from_y,
                to_y,
                from_value,
                to_value,
            } => {
                let fv = from_value as f32;
                let tv = to_value as f32;
                let sx = volume.size_x;
                let sy = volume.size_y;
                for y in 0..sy {
                    let val = clamped_map_f32(volume.block_y(y), from_y, to_y, fv, tv);
                    for z in 0..volume.size_z {
                        for x in 0..sx {
                            buffer[(z * sx + x) * sy + y] = val;
                        }
                    }
                }
            }
            DensityOp::AxisGradient {
                axis,
                from_coord,
                to_coord,
                from_value,
                to_value,
            } => {
                let fv = from_value as f32;
                let tv = to_value as f32;
                let sx = volume.size_x;
                let sy = volume.size_y;
                match axis {
                    CoordinateAxis::X => {
                        for x in 0..sx {
                            let val = clamped_map_f32(volume.block_x(x), from_coord, to_coord, fv, tv);
                            for z in 0..volume.size_z {
                                let base = (z * sx + x) * sy;
                                buffer[base..base + sy].fill(val);
                            }
                        }
                    }
                    CoordinateAxis::Y => {
                        for y in 0..sy {
                            let val = clamped_map_f32(volume.block_y(y), from_coord, to_coord, fv, tv);
                            for z in 0..volume.size_z {
                                for x in 0..sx {
                                    buffer[(z * sx + x) * sy + y] = val;
                                }
                            }
                        }
                    }
                    CoordinateAxis::Z => {
                        let slab = sx * sy;
                        for z in 0..volume.size_z {
                            let val = clamped_map_f32(volume.block_z(z), from_coord, to_coord, fv, tv);
                            let base = z * slab;
                            buffer[base..base + slab].fill(val);
                        }
                    }
                }
            }
            DensityOp::Noise {
                noise,
                xz_scale,
                y_scale,
            } => {
                buffer.fill(0.0);
                self.noises.double_perlin(noise).add_to_volume_f32(
                    buffer,
                    volume.size_x,
                    volume.size_y,
                    volume.size_z,
                    volume.min_block_x,
                    volume.min_block_y,
                    volume.min_block_z,
                    volume.step_block_x,
                    volume.step_block_y,
                    volume.step_block_z,
                    xz_scale,
                    y_scale,
                    1.0,
                );
            }
            DensityOp::ShiftedNoise {
                noise,
                xz_scale,
                y_scale,
                shift_x,
                shift_y,
                shift_z,
            } => {
                self.sample_volume_inner(shift_x, buffer, volume, default_cw, default_ch);
                let mut sy_buf = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(shift_y, &mut sy_buf, volume, default_cw, default_ch);
                let mut sz_buf = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(shift_z, &mut sz_buf, volume, default_cw, default_ch);
                let dp = self.noises.double_perlin(noise);
                let mut idx = 0usize;
                if y_scale == 0.0 && volume.size_y > 1 {
                    for z in 0..volume.size_z {
                        let base_z = f64::from(volume.block_z(z)) * xz_scale;
                        for x in 0..volume.size_x {
                            let base_x = f64::from(volume.block_x(x)) * xz_scale;
                            let mut last_sx = f32::NAN;
                            let mut last_sy = f32::NAN;
                            let mut last_sz = f32::NAN;
                            let mut last_val = 0.0f32;
                            for _ in 0..volume.size_y {
                                let sx = buffer[idx];
                                let sy = sy_buf[idx];
                                let sz = sz_buf[idx];
                                if sx.to_bits() != last_sx.to_bits()
                                    || sy.to_bits() != last_sy.to_bits()
                                    || sz.to_bits() != last_sz.to_bits()
                                {
                                    last_sx = sx;
                                    last_sy = sy;
                                    last_sz = sz;
                                    last_val = dp.sample_f32(
                                        base_x + f64::from(sx),
                                        f64::from(sy),
                                        base_z + f64::from(sz),
                                    );
                                }
                                buffer[idx] = last_val;
                                idx += 1;
                            }
                        }
                    }
                } else {
                    for z in 0..volume.size_z {
                        let base_z = f64::from(volume.block_z(z)) * xz_scale;
                        for x in 0..volume.size_x {
                            let base_x = f64::from(volume.block_x(x)) * xz_scale;
                            for y in 0..volume.size_y {
                                let nx = base_x + f64::from(buffer[idx]);
                                let ny = f64::from(volume.block_y(y)) * y_scale
                                    + f64::from(sy_buf[idx]);
                                let nz = base_z + f64::from(sz_buf[idx]);
                                buffer[idx] = dp.sample_f32(nx, ny, nz);
                                idx += 1;
                            }
                        }
                    }
                }
                self.scratch.return_volume_buffer(sy_buf);
                self.scratch.return_volume_buffer(sz_buf);
            }
            DensityOp::ShiftA(nid) => {
                buffer.fill(0.0);
                self.noises.double_perlin(nid).add_to_volume_f32(
                    buffer,
                    volume.size_x,
                    volume.size_y,
                    volume.size_z,
                    volume.min_block_x,
                    0,
                    volume.min_block_z,
                    volume.step_block_x,
                    1,
                    volume.step_block_z,
                    0.25,
                    0.0,
                    4.0,
                );
            }
            DensityOp::ShiftB(nid) => {
                let col_len = volume.size_z * volume.size_x;
                let mut cols = self.scratch.take_volume_buffer(col_len);
                cols.fill(0.0);
                self.noises.double_perlin(nid).add_to_volume_f32(
                    &mut cols,
                    volume.size_z,
                    volume.size_x,
                    1,
                    volume.min_block_z,
                    volume.min_block_x,
                    0,
                    volume.step_block_z,
                    volume.step_block_x,
                    1,
                    0.25,
                    0.25,
                    4.0,
                );
                let sx = volume.size_x;
                let sy = volume.size_y;
                for z in 0..volume.size_z {
                    for x in 0..sx {
                        let val = cols[z * sx + x];
                        let dst = (z * sx + x) * sy;
                        buffer[dst..dst + sy].fill(val);
                    }
                }
                self.scratch.return_volume_buffer(cols);
            }
            DensityOp::Shift(nid) => {
                buffer.fill(0.0);
                self.noises.double_perlin(nid).add_to_volume_f32(
                    buffer,
                    volume.size_x,
                    volume.size_y,
                    volume.size_z,
                    volume.min_block_x,
                    volume.min_block_y,
                    volume.min_block_z,
                    volume.step_block_x,
                    volume.step_block_y,
                    volume.step_block_z,
                    0.25,
                    0.25,
                    4.0,
                );
            }
            DensityOp::OldBlendedNoise { blended_idx } => {
                let b = &self.noises.blendeds[blended_idx as usize];
                let mut s_min = std::mem::take(&mut self.scratch.blended_scratch_min);
                let mut s_max = std::mem::take(&mut self.scratch.blended_scratch_max);
                b.sample_volume_f32(
                    buffer,
                    &mut s_min,
                    &mut s_max,
                    volume.size_x,
                    volume.size_y,
                    volume.size_z,
                    volume.min_block_x,
                    volume.min_block_y,
                    volume.min_block_z,
                    volume.step_block_x,
                    volume.step_block_y,
                    volume.step_block_z,
                );
                self.scratch.blended_scratch_min = s_min;
                self.scratch.blended_scratch_max = s_max;
            }
            DensityOp::WeirdScaledSampler {
                mapper,
                noise,
                input,
            } => {
                self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                let dp = self.noises.double_perlin(noise);
                let mut idx = 0usize;
                for z in 0..volume.size_z {
                    let bz = f64::from(volume.block_z(z));
                    for x in 0..volume.size_x {
                        let bx = f64::from(volume.block_x(x));
                        for y in 0..volume.size_y {
                            let mult = match mapper {
                                RarityValueMapper::Type1 => rarity_scale_3d_f32(buffer[idx]),
                                RarityValueMapper::Type2 => rarity_scale_2d_f32(buffer[idx]),
                            };
                            let m64 = f64::from(mult);
                            buffer[idx] = mult
                                * dp.sample_f32(
                                    bx / m64,
                                    f64::from(volume.block_y(y)) / m64,
                                    bz / m64,
                                )
                                .abs();
                            idx += 1;
                        }
                    }
                }
            }
            DensityOp::IntervalSelect {
                input,
                thresholds_start,
                thresholds_len,
                funcs_start,
                funcs_len,
            } => {
                self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                let t_start = thresholds_start as usize;
                let t_len = thresholds_len as usize;
                let f_start = funcs_start as usize;
                let f_len = funcs_len as usize;
                let mut needed = vec![false; f_len];
                for &v in buffer.iter() {
                    let ts = &self.plan.thresholds_pool[t_start..t_start + t_len];
                    let mut branch = t_len;
                    for (i, &t) in ts.iter().enumerate() {
                        if v < t as f32 {
                            branch = i;
                            break;
                        }
                    }
                    needed[branch.min(f_len - 1)] = true;
                }
                let active_count = needed.iter().filter(|&&b| b).count();
                if active_count == 1 {
                    let only = needed.iter().position(|&b| b).unwrap_or(0);
                    let fnode = self.plan.interval_funcs_pool[f_start + only];
                    self.sample_volume_inner(fnode, buffer, volume, default_cw, default_ch);
                    return;
                }
                let mut fbufs: Vec<Option<Vec<f32>>> = vec![None; f_len];
                for i in 0..f_len {
                    if needed[i] {
                        let mut b = self.scratch.take_volume_buffer(buffer.len());
                        let fnode = self.plan.interval_funcs_pool[f_start + i];
                        self.sample_volume_inner(fnode, &mut b, volume, default_cw, default_ch);
                        fbufs[i] = Some(b);
                    }
                }
                let ts = &self.plan.thresholds_pool[t_start..t_start + t_len];
                for (idx, dst) in buffer.iter_mut().enumerate() {
                    let v = *dst;
                    let mut branch = t_len;
                    for (i, &t) in ts.iter().enumerate() {
                        if v < t as f32 {
                            branch = i;
                            break;
                        }
                    }
                    let b_idx = branch.min(f_len - 1);
                    if let Some(fb) = &fbufs[b_idx] {
                        *dst = fb[idx];
                    }
                }
                for b in fbufs.into_iter().flatten() {
                    self.scratch.return_volume_buffer(b);
                }
            }
            DensityOp::Spline(spline_idx) => {
                let mut coord_nodes: Vec<NodeId> = Vec::with_capacity(4);
                self.plan.splines.for_each_coord_node(spline_idx, &mut |nid| {
                    if !coord_nodes.contains(&nid) {
                        coord_nodes.push(nid);
                    }
                });
                let mut coord_bufs: Vec<(NodeId, Vec<f32>)> = Vec::with_capacity(coord_nodes.len());
                for cid in coord_nodes {
                    let mut b = self.scratch.take_volume_buffer(buffer.len());
                    self.sample_volume_inner(cid, &mut b, volume, default_cw, default_ch);
                    coord_bufs.push((cid, b));
                }
                let splines = &self.plan.splines;
                let mut last_val = 0.0f32;
                for (idx, dst) in buffer.iter_mut().enumerate() {
                    if idx > 0
                        && coord_bufs
                            .iter()
                            .all(|(_, cb)| cb[idx].to_bits() == cb[idx - 1].to_bits())
                    {
                        *dst = last_val;
                        continue;
                    }
                    last_val = eval_compiled_spline_f32(splines, spline_idx, &mut |cid| {
                        let pos = coord_bufs.iter().position(|(id, _)| *id == cid).unwrap();
                        coord_bufs[pos].1[idx]
                    });
                    *dst = last_val;
                }
                for (_, b) in coord_bufs {
                    self.scratch.return_volume_buffer(b);
                }
            }
            DensityOp::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                let lo = min_inclusive as f32;
                let hi = max_exclusive as f32;
                let mut any_in = false;
                let mut any_out = false;
                for &v in buffer.iter() {
                    if lo <= v && v < hi {
                        any_in = true;
                    } else {
                        any_out = true;
                    }
                    if any_in && any_out {
                        break;
                    }
                }
                if !any_out {
                    self.sample_volume_inner(when_in_range, buffer, volume, default_cw, default_ch);
                    return;
                }
                if !any_in {
                    self.sample_volume_inner(
                        when_out_of_range,
                        buffer,
                        volume,
                        default_cw,
                        default_ch,
                    );
                    return;
                }
                let mut in_buf = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(
                    when_in_range,
                    &mut in_buf,
                    volume,
                    default_cw,
                    default_ch,
                );
                let mut out_buf = self.scratch.take_volume_buffer(buffer.len());
                self.sample_volume_inner(
                    when_out_of_range,
                    &mut out_buf,
                    volume,
                    default_cw,
                    default_ch,
                );
                for ((dst, &vi), &vo) in buffer.iter_mut().zip(in_buf.iter()).zip(out_buf.iter()) {
                    let x = *dst;
                    *dst = if lo <= x && x < hi { vi } else { vo };
                }
                self.scratch.return_volume_buffer(in_buf);
                self.scratch.return_volume_buffer(out_buf);
            }
            DensityOp::Cache { kind, slot, arg } => {
                let slot_idx = slot as usize;
                match kind {
                    CacheMarkerKind::Interpolated => {
                        let (cfg_xz, cfg_y) = self
                            .plan
                            .interpolated_cell_sizes
                            .get(slot_idx)
                            .copied()
                            .unwrap_or((0, 0));
                        let cell_xz = if cfg_xz > 0 { cfg_xz } else { default_cw };
                        let cell_y = if cfg_y > 0 { cfg_y } else { default_ch };
                        self.sample_interpolated_volume(
                            arg, buffer, volume, cell_xz, cell_y, default_cw, default_ch,
                        );
                    }
                    CacheMarkerKind::FlatCache => {
                        let min_qx = volume.min_block_x >> 2;
                        let max_qx = volume.max_block_x() >> 2;
                        let min_qz = volume.min_block_z >> 2;
                        let max_qz = volume.max_block_z() >> 2;
                        let nqx = (max_qx - min_qx + 1).max(1) as usize;
                        let nqz = (max_qz - min_qz + 1).max(1) as usize;
                        if nqx * nqz <= volume.size_x * volume.size_z + 32 {
                            let hit = {
                                let vc = &self.scratch.volume_flat_cache[slot_idx];
                                vc.valid
                                    && vc
                                        .volume
                                        .index_of_block(min_qx << 2, 0, min_qz << 2)
                                        .is_some()
                                    && vc
                                        .volume
                                        .index_of_block(max_qx << 2, 0, max_qz << 2)
                                        .is_some()
                            };
                            if !hit {
                                let q_vol = DensityVolume::new(
                                    nqx,
                                    1,
                                    nqz,
                                    min_qx << 2,
                                    0,
                                    min_qz << 2,
                                    4,
                                    1,
                                    4,
                                );
                                let mut q_buf = self.scratch.take_volume_buffer(q_vol.size());
                                self.sample_volume_inner(
                                    arg, &mut q_buf, &q_vol, default_cw, default_ch,
                                );
                                let prev = std::mem::take(
                                    &mut self.scratch.volume_flat_cache[slot_idx].buffer,
                                );
                                if !prev.is_empty() {
                                    self.scratch.return_volume_buffer(prev);
                                }
                                self.scratch.volume_flat_cache[slot_idx].volume = q_vol;
                                self.scratch.volume_flat_cache[slot_idx].buffer = q_buf;
                                self.scratch.volume_flat_cache[slot_idx].valid = true;
                            }
                            let vc = &self.scratch.volume_flat_cache[slot_idx];
                            let sx = volume.size_x;
                            let sy = volume.size_y;
                            for z in 0..volume.size_z {
                                let qz_b = (volume.block_z(z) >> 2) << 2;
                                for x in 0..sx {
                                    let qx_b = (volume.block_x(x) >> 2) << 2;
                                    let idx = vc
                                        .volume
                                        .index_of_block(qx_b, 0, qz_b)
                                        .expect("flat_cache bounds verified");
                                    let val = vc.buffer[idx];
                                    let dst = (z * sx + x) * sy;
                                    buffer[dst..dst + sy].fill(val);
                                }
                            }
                        } else {
                            let sx = volume.size_x;
                            let sy = volume.size_y;
                            for z in 0..volume.size_z {
                                let qz = volume.block_z(z) >> 2;
                                for x in 0..sx {
                                    let qx = volume.block_x(x) >> 2;
                                    let val = self.eval_node_f32(arg, qx << 2, 0, qz << 2);
                                    let dst = (z * sx + x) * sy;
                                    buffer[dst..dst + sy].fill(val);
                                }
                            }
                        }
                    }
                    CacheMarkerKind::Cache2d
                    | CacheMarkerKind::CacheOnce
                    | CacheMarkerKind::CacheAllInCell => {
                        let indep = self.plan.is_y_independent[arg.0 as usize];
                        let target_vol = if indep {
                            DensityVolume::new(
                                volume.size_x,
                                1,
                                volume.size_z,
                                volume.min_block_x,
                                0,
                                volume.min_block_z,
                                volume.step_block_x,
                                1,
                                volume.step_block_z,
                            )
                        } else {
                            *volume
                        };
                        let cache_vec = match kind {
                            CacheMarkerKind::Cache2d => &mut self.scratch.volume_cache_2d,
                            CacheMarkerKind::CacheOnce => &mut self.scratch.volume_cache_once,
                            CacheMarkerKind::CacheAllInCell => &mut self.scratch.volume_cell_cache,
                            _ => unreachable!(),
                        };
                        let exact_hit = {
                            let vc = &cache_vec[slot_idx];
                            vc.valid && vc.volume == target_vol
                        };
                        if !exact_hit {
                            let mut cbuf = self.scratch.take_volume_buffer(target_vol.size());
                            self.sample_volume_inner(
                                arg,
                                &mut cbuf,
                                &target_vol,
                                default_cw,
                                default_ch,
                            );
                            let cache_vec = match kind {
                                CacheMarkerKind::Cache2d => &mut self.scratch.volume_cache_2d,
                                CacheMarkerKind::CacheOnce => &mut self.scratch.volume_cache_once,
                                CacheMarkerKind::CacheAllInCell => {
                                    &mut self.scratch.volume_cell_cache
                                }
                                _ => unreachable!(),
                            };
                            let prev = std::mem::take(&mut cache_vec[slot_idx].buffer);
                            cache_vec[slot_idx].volume = target_vol;
                            cache_vec[slot_idx].buffer = cbuf;
                            cache_vec[slot_idx].valid = true;
                            if !prev.is_empty() {
                                self.scratch.return_volume_buffer(prev);
                            }
                        }
                        let cache_vec = match kind {
                            CacheMarkerKind::Cache2d => &self.scratch.volume_cache_2d,
                            CacheMarkerKind::CacheOnce => &self.scratch.volume_cache_once,
                            CacheMarkerKind::CacheAllInCell => &self.scratch.volume_cell_cache,
                            _ => unreachable!(),
                        };
                        let cbuf = &cache_vec[slot_idx].buffer;
                        if indep && volume.size_y > 1 {
                            let sx = volume.size_x;
                            let sy = volume.size_y;
                            let mut col_idx = 0usize;
                            for z in 0..volume.size_z {
                                for x in 0..sx {
                                    let val = cbuf[col_idx];
                                    col_idx += 1;
                                    let dst = (z * sx + x) * sy;
                                    buffer[dst..dst + sy].fill(val);
                                }
                            }
                        } else {
                            buffer.copy_from_slice(cbuf);
                        }
                    }
                }
            }
            DensityOp::BlendAlpha => buffer.fill(1.0),
            DensityOp::BlendOffset => buffer.fill(0.0),
            DensityOp::BlendDensity(a) => {
                self.sample_volume_inner(a, buffer, volume, default_cw, default_ch);
            }
            DensityOp::Beardifier => {
                self.beardifier.fill_volume(buffer, volume);
            }
            DensityOp::EndIslands {
                include_main_island,
            } => {
                let sx = volume.size_x;
                let sy = volume.size_y;
                for z in 0..volume.size_z {
                    let bz = volume.block_z(z);
                    for x in 0..sx {
                        let val = self.noises.end_islands.sample_end_islands(
                            volume.block_x(x),
                            bz,
                            include_main_island,
                        ) as f32;
                        let dst = (z * sx + x) * sy;
                        buffer[dst..dst + sy].fill(val);
                    }
                }
            }
            DensityOp::Slice { axis, coord, input } => match axis {
                CoordinateAxis::X => {
                    if volume.size_x == 1 && volume.min_block_x == coord {
                        self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                        return;
                    }
                    let slice_vol = DensityVolume::new(
                        1,
                        volume.size_y,
                        volume.size_z,
                        coord,
                        volume.min_block_y,
                        volume.min_block_z,
                        1,
                        volume.step_block_y,
                        volume.step_block_z,
                    );
                    let mut sbuf = self.scratch.take_volume_buffer(slice_vol.size());
                    self.sample_volume_inner(input, &mut sbuf, &slice_vol, default_cw, default_ch);
                    let sy = volume.size_y;
                    let sx = volume.size_x;
                    for z in 0..volume.size_z {
                        let z_src = &sbuf[z * sy..(z + 1) * sy];
                        for x in 0..sx {
                            let dst = (z * sx + x) * sy;
                            buffer[dst..dst + sy].copy_from_slice(z_src);
                        }
                    }
                    self.scratch.return_volume_buffer(sbuf);
                }
                CoordinateAxis::Y => {
                    if volume.size_y == 1 && volume.min_block_y == coord {
                        self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                        return;
                    }
                    self.broadcast_y_slice(input, buffer, volume, coord, default_cw, default_ch);
                }
                CoordinateAxis::Z => {
                    if volume.size_z == 1 && volume.min_block_z == coord {
                        self.sample_volume_inner(input, buffer, volume, default_cw, default_ch);
                        return;
                    }
                    let slice_vol = DensityVolume::new(
                        volume.size_x,
                        volume.size_y,
                        1,
                        volume.min_block_x,
                        volume.min_block_y,
                        coord,
                        volume.step_block_x,
                        volume.step_block_y,
                        1,
                    );
                    let mut sbuf = self.scratch.take_volume_buffer(slice_vol.size());
                    self.sample_volume_inner(input, &mut sbuf, &slice_vol, default_cw, default_ch);
                    let slab = volume.size_x * volume.size_y;
                    for z in 0..volume.size_z {
                        let dst = z * slab;
                        buffer[dst..dst + slab].copy_from_slice(&sbuf);
                    }
                    self.scratch.return_volume_buffer(sbuf);
                }
            },
            DensityOp::DistanceToPoint { metric, point } => {
                let mut idx = 0usize;
                for z in 0..volume.size_z {
                    let dz = (f64::from(volume.block_z(z)) - point[2]) as f32;
                    for x in 0..volume.size_x {
                        let dx = (f64::from(volume.block_x(x)) - point[0]) as f32;
                        for y in 0..volume.size_y {
                            let dy = (f64::from(volume.block_y(y)) - point[1]) as f32;
                            buffer[idx] = match metric {
                                DistanceMetric::Euclidean => (dx * dx + dy * dy + dz * dz).sqrt(),
                                DistanceMetric::Manhattan => dx.abs() + dy.abs() + dz.abs(),
                                DistanceMetric::Chebyshev => dx.abs().max(dy.abs()).max(dz.abs()),
                            };
                            idx += 1;
                        }
                    }
                }
            }
            DensityOp::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                let col_vol = DensityVolume::new(
                    volume.size_x,
                    1,
                    volume.size_z,
                    volume.min_block_x,
                    0,
                    volume.min_block_z,
                    volume.step_block_x,
                    1,
                    volume.step_block_z,
                );
                let mut uppers = self.scratch.take_volume_buffer(col_vol.size());
                self.sample_volume_inner(upper_bound, &mut uppers, &col_vol, default_cw, default_ch);
                let step = cell_height.max(1);
                let sx = volume.size_x;
                let sy = volume.size_y;
                let mut col_idx = 0usize;
                for z in 0..volume.size_z {
                    let bz = volume.block_z(z);
                    for x in 0..sx {
                        let bx = volume.block_x(x);
                        let upper = uppers[col_idx];
                        col_idx += 1;
                        let top_y = (upper / step as f32).floor() as i32 * step;
                        let mut surface = lower_bound as f32;
                        if top_y > lower_bound {
                            let mut cur_y = top_y;
                            while cur_y >= lower_bound {
                                if self.eval_node_f32(density, bx, cur_y, bz) > 0.0 {
                                    surface = cur_y as f32;
                                    break;
                                }
                                cur_y -= step;
                            }
                        }
                        let dst = (z * sx + x) * sy;
                        buffer[dst..dst + sy].fill(surface);
                    }
                }
                self.scratch.return_volume_buffer(uppers);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_interpolated_volume(
        &mut self,
        arg: NodeId,
        buffer: &mut [f32],
        volume: &DensityVolume,
        cell_xz: i32,
        cell_y: i32,
        default_cw: i32,
        default_ch: i32,
    ) {
        let aligned = (volume.step_block_x == cell_xz || volume.size_x == 1)
            && (volume.step_block_y == cell_y || volume.size_y == 1)
            && (volume.step_block_z == cell_xz || volume.size_z == 1)
            && volume.min_block_x.rem_euclid(cell_xz) == 0
            && volume.min_block_y.rem_euclid(cell_y) == 0
            && volume.min_block_z.rem_euclid(cell_xz) == 0;
        if aligned {
            self.sample_volume_inner(arg, buffer, volume, default_cw, default_ch);
            return;
        }
        if volume.is_block_step() {
            self.sample_interpolated_block_step(
                arg, buffer, volume, cell_xz, cell_y, default_cw, default_ch,
            );
            return;
        }
        let block_volume = DensityVolume::with_block_step(
            volume.size_x * volume.step_block_x as usize,
            volume.size_y * volume.step_block_y as usize,
            volume.size_z * volume.step_block_z as usize,
            volume.min_block_x,
            volume.min_block_y,
            volume.min_block_z,
        );
        let mut blocks = self.scratch.take_volume_buffer(block_volume.size());
        self.sample_interpolated_block_step(
            arg,
            &mut blocks,
            &block_volume,
            cell_xz,
            cell_y,
            default_cw,
            default_ch,
        );
        for z in 0..volume.size_z {
            let bz_idx = z * volume.step_block_z as usize;
            for x in 0..volume.size_x {
                let bx_idx = x * volume.step_block_x as usize;
                for y in 0..volume.size_y {
                    let by_idx = y * volume.step_block_y as usize;
                    buffer[volume.index_unchecked(x, y, z)] =
                        blocks[block_volume.index_unchecked(bx_idx, by_idx, bz_idx)];
                }
            }
        }
        self.scratch.return_volume_buffer(blocks);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_interpolated_block_step(
        &mut self,
        arg: NodeId,
        buffer: &mut [f32],
        volume: &DensityVolume,
        cell_xz: i32,
        cell_y: i32,
        default_cw: i32,
        default_ch: i32,
    ) {
        let min_cell_x = volume.min_block_x.div_euclid(cell_xz);
        let min_cell_y = volume.min_block_y.div_euclid(cell_y);
        let min_cell_z = volume.min_block_z.div_euclid(cell_xz);
        let max_block_x = volume.max_block_x();
        let max_block_y = volume.max_block_y();
        let max_block_z = volume.max_block_z();
        let cell_count_x = (max_block_x.div_euclid(cell_xz) - min_cell_x + 1) as usize;
        let cell_count_y = (max_block_y.div_euclid(cell_y) - min_cell_y + 1) as usize;
        let cell_count_z = (max_block_z.div_euclid(cell_xz) - min_cell_z + 1) as usize;
        let corner_count = |count: usize, max_block: i32, cell_size: i32| {
            if max_block.rem_euclid(cell_size) == 0 {
                count
            } else {
                count + 1
            }
        };
        let cell_volume = DensityVolume::new(
            corner_count(cell_count_x, max_block_x, cell_xz),
            corner_count(cell_count_y, max_block_y, cell_y),
            corner_count(cell_count_z, max_block_z, cell_xz),
            min_cell_x * cell_xz,
            min_cell_y * cell_y,
            min_cell_z * cell_xz,
            cell_xz,
            cell_y,
            cell_xz,
        );
        let mut corners = self.scratch.take_volume_buffer(cell_volume.size());
        self.sample_volume_inner(arg, &mut corners, &cell_volume, default_cw, default_ch);

        let inv_xz = 1.0f32 / cell_xz as f32;
        let inv_y = 1.0f32 / cell_y as f32;
        #[inline(always)]
        fn lerp_f32(t: f32, a: f32, b: f32) -> f32 {
            a + t * (b - a)
        }

        for cz in 0..cell_count_z {
            let nz = (cz + 1).min(cell_volume.size_z - 1);
            let cell_out_z = cell_volume.block_z(cz) - volume.min_block_z;
            let z0 = 0.max(-cell_out_z);
            let z1 = cell_xz.min(volume.size_z as i32 - cell_out_z) - 1;
            for cx in 0..cell_count_x {
                let nx = (cx + 1).min(cell_volume.size_x - 1);
                let cell_out_x = cell_volume.block_x(cx) - volume.min_block_x;
                let x0 = 0.max(-cell_out_x);
                let x1 = cell_xz.min(volume.size_x as i32 - cell_out_x) - 1;
                for cy in 0..cell_count_y {
                    let ny = (cy + 1).min(cell_volume.size_y - 1);
                    let cell_out_y = cell_volume.block_y(cy) - volume.min_block_y;
                    let y0 = 0.max(-cell_out_y);
                    let y1 = cell_y.min(volume.size_y as i32 - cell_out_y) - 1;
                    let v000 = corners[cell_volume.index_unchecked(cx, cy, cz)];
                    let v100 = corners[cell_volume.index_unchecked(nx, cy, cz)];
                    let v010 = corners[cell_volume.index_unchecked(cx, ny, cz)];
                    let v110 = corners[cell_volume.index_unchecked(nx, ny, cz)];
                    let v001 = corners[cell_volume.index_unchecked(cx, cy, nz)];
                    let v101 = corners[cell_volume.index_unchecked(nx, cy, nz)];
                    let v011 = corners[cell_volume.index_unchecked(cx, ny, nz)];
                    let v111 = corners[cell_volume.index_unchecked(nx, ny, nz)];

                    for z in z0..=z1 {
                        let az = z as f32 * inv_xz;
                        let out_z = (cell_out_z + z) as usize;
                        let v00 = lerp_f32(az, v000, v001);
                        let v01 = lerp_f32(az, v010, v011);
                        let v10 = lerp_f32(az, v100, v101);
                        let v11 = lerp_f32(az, v110, v111);
                        for x in x0..=x1 {
                            let ax = x as f32 * inv_xz;
                            let out_x = (cell_out_x + x) as usize;
                            let v_0 = lerp_f32(ax, v00, v10);
                            let v_1 = lerp_f32(ax, v01, v11);
                            let value_step = (v_1 - v_0) * inv_y;
                            let mut value = v_0 + value_step * y0 as f32;
                            let start = volume.index_unchecked(out_x, (cell_out_y + y0) as usize, out_z);
                            for slot in &mut buffer[start..start + (y1 - y0 + 1) as usize] {
                                *slot = value;
                                value += value_step;
                            }
                        }
                    }
                }
            }
        }

        self.scratch.return_volume_buffer(corners);
    }
}

#[inline(always)]
fn eval_compiled_spline_f32<F: FnMut(NodeId) -> f32>(
    table: &crate::density::spline::SplineTable,
    idx: u32,
    cb: &mut F,
) -> f32 {
    table.eval_f32(idx, cb)
}

#[inline(always)]
fn clamped_map_f32(coord: i32, from_c: i32, to_c: i32, from_v: f32, to_v: f32) -> f32 {
    if from_c == to_c {
        return from_v;
    }
    let delta = (coord as f32 - from_c as f32) / (to_c as f32 - from_c as f32);
    if delta < 0.0 {
        from_v
    } else if delta > 1.0 {
        to_v
    } else {
        from_v + delta * (to_v - from_v)
    }
}

#[inline(always)]
fn rarity_scale_3d_f32(v: f32) -> f32 {
    if v < -0.5 {
        0.75
    } else if v < 0.0 {
        1.0
    } else if v < 0.5 {
        1.5
    } else {
        2.0
    }
}

#[inline(always)]
fn rarity_scale_2d_f32(v: f32) -> f32 {
    if v < -0.75 {
        0.5
    } else if v < -0.5 {
        0.75
    } else if v < 0.5 {
        1.0
    } else if v < 0.75 {
        2.0
    } else {
        3.0
    }
}
