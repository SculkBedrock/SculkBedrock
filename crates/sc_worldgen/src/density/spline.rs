//! 扁平化立方埃尔米特样条曲线编译器与零分配求值器（Cubic Hermite Spline）。

use crate::density::compiler::NodeId;

/// 样条曲线点取值：常数或指向嵌套子样条的索引。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplinePointTarget {
    Constant(f32),
    Nested(u32),
}

/// 扁平化后的单个样条控制点。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompiledSplinePoint {
    pub location: f32,
    pub value: SplinePointTarget,
    pub derivative: f32,
}

/// 扁平化后的一条样条曲线元数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompiledSpline {
    pub coordinate_node: NodeId,
    pub points_start: u32,
    pub points_len: u16,
}

/// 样条表格汇总，存储在不可变 [`crate::density::DensityPlan`] 内供所有 Worker 共享。
#[derive(Clone, Debug, Default)]
pub struct SplineTable {
    pub splines: Vec<CompiledSpline>,
    pub points: Vec<CompiledSplinePoint>,
}

impl SplineTable {
    /// 线性延长或埃尔米特插值求值，栈上递归仅深度受 JSON 嵌套层数限制，完全零堆分配。
    #[inline]
    pub fn eval_with<F>(&self, spline_idx: u32, eval_node: &mut F) -> f64
    where
        F: FnMut(NodeId) -> f64,
    {
        f64::from(self.eval_f32(spline_idx, &mut |id| eval_node(id) as f32))
    }

    /// 精确 `f32` 样条求值（与 PumpkinMC `SplineFunction` 逐位一致）。
    #[inline]
    pub fn eval_f32<F>(&self, spline_idx: u32, eval_node: &mut F) -> f32
    where
        F: FnMut(NodeId) -> f32,
    {
        let sp = &self.splines[spline_idx as usize];
        let pts = &self.points
            [sp.points_start as usize..(sp.points_start as usize + sp.points_len as usize)];
        if pts.is_empty() {
            return 0.0;
        }
        let x = eval_node(sp.coordinate_node);
        let idx = pts.partition_point(|p| x >= p.location);
        if idx == 0 {
            let p = pts[0];
            let v = self.eval_target(p.value, eval_node);
            return v + p.derivative * (x - p.location);
        }
        if idx == pts.len() {
            let p = pts[pts.len() - 1];
            let v = self.eval_target(p.value, eval_node);
            return v + p.derivative * (x - p.location);
        }

        let p0 = pts[idx - 1];
        let p1 = pts[idx];
        let v0 = self.eval_target(p0.value, eval_node);
        let v1 = self.eval_target(p1.value, eval_node);
        let dx = p1.location - p0.location;
        if dx.abs() <= f32::EPSILON {
            return v0;
        }
        let t = (x - p0.location) / dx;
        let h00 = (1.0 + 2.0 * t) * (1.0 - t) * (1.0 - t);
        let h10 = t * (1.0 - t) * (1.0 - t);
        let h01 = t * t * (3.0 - 2.0 * t);
        let h11 = t * t * (t - 1.0);
        h00.mul_add(
            v0,
            h10.mul_add(
                p0.derivative * dx,
                h01.mul_add(v1, h11 * (p1.derivative * dx)),
            ),
        )
    }

    #[inline]
    fn eval_target<F>(&self, target: SplinePointTarget, eval_node: &mut F) -> f32
    where
        F: FnMut(NodeId) -> f32,
    {
        match target {
            SplinePointTarget::Constant(c) => c,
            SplinePointTarget::Nested(sub_idx) => self.eval_f32(sub_idx, eval_node),
        }
    }

    /// 递归遍历一条样条曲线引用的全部输入节点 ID（用于编译期推导 Y 无关性）。
    pub fn for_each_coord_node(&self, spline_idx: u32, f: &mut impl FnMut(NodeId)) {
        let sp = &self.splines[spline_idx as usize];
        f(sp.coordinate_node);
        let pts = &self.points
            [sp.points_start as usize..(sp.points_start as usize + sp.points_len as usize)];
        for pt in pts {
            if let SplinePointTarget::Nested(sub_idx) = pt.value {
                self.for_each_coord_node(sub_idx, f);
            }
        }
    }

    /// 计算编译期样条数值包络 `(min, max)`（严格对齐 Pumpkin `SplineFunction`）。
    pub fn bounds(&self, spline_idx: u32, node_bounds: &[(f32, f32)]) -> (f32, f32) {
        let sp = &self.splines[spline_idx as usize];
        let pts = &self.points
            [sp.points_start as usize..(sp.points_start as usize + sp.points_len as usize)];
        if pts.is_empty() {
            return (0.0, 0.0);
        }
        let target_bounds = |target: SplinePointTarget| -> (f32, f32) {
            match target {
                SplinePointTarget::Constant(c) => (c, c),
                SplinePointTarget::Nested(sub) => self.bounds(sub, node_bounds),
            }
        };
        let (input_min, input_max) = node_bounds
            .get(sp.coordinate_node.0 as usize)
            .copied()
            .unwrap_or((f32::NEG_INFINITY, f32::INFINITY));

        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;

        if let Some(first) = pts.first() {
            if input_min < first.location {
                let (pmin, pmax) = target_bounds(first.value);
                let smin = pmin + first.derivative * (input_min - first.location);
                let smax = pmax + first.derivative * (input_min - first.location);
                min = min.min(smin.min(smax));
                max = max.max(smin.max(smax));
            }
        }
        if let Some(last) = pts.last() {
            if input_max > last.location {
                let (pmin, pmax) = target_bounds(last.value);
                let smin = pmin + last.derivative * (input_max - last.location);
                let smax = pmax + last.derivative * (input_max - last.location);
                min = min.min(smin.min(smax));
                max = max.max(smin.max(smax));
            }
        }
        for pt in pts {
            let (pmin, pmax) = target_bounds(pt.value);
            min = min.min(pmin);
            max = max.max(pmax);
        }
        for window in pts.windows(2) {
            let p1 = window[0];
            let p2 = window[1];
            if p1.derivative != 0.0 || p2.derivative != 0.0 {
                let dx = p2.location - p1.location;
                let (p1_min, p1_max) = target_bounds(p1.value);
                let (p2_min, p2_max) = target_bounds(p2.value);
                let p1_partial = p1.derivative * dx;
                let p2_partial = p2.derivative * dx;
                let pts_min = p1_min.min(p2_min);
                let pts_max = p1_max.max(p2_max);
                let z = p1_partial - p2_max + p1_min;
                let aa = p1_partial - p2_min + p1_max;
                let ab = -p2_partial + p2_min - p1_max;
                let ac = -p2_partial + p2_max - p1_max;
                min = min.min(pts_min + 0.25 * z.min(ab));
                max = max.max(pts_max + 0.25 * aa.max(ac));
            }
        }
        (min, max)
    }
}
