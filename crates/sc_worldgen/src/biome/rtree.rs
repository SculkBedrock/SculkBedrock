//! 6D 多噪声气候空间 R-Tree 检索（对齐 Mojang/PumpkinMC `Climate.RTree`）。

use crate::schema::biome_parameters::{BiomeParameterEntry, ClimateHyperCube, ParameterInterval};
use crate::schema::java_to_bedrock_map::{java_biome_to_bedrock, BiomeIdRegistry};

const QUANTIZE_SCALE: f32 = 10_000.0;

/// 定点量化坐标（与 Java `Climate.quantizeCoord` 对齐）。
#[inline]
pub fn quantize_coord(val: f32) -> i32 {
    let q = val * QUANTIZE_SCALE;
    q.clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

/// 采样查询点（7 维仅使用前 6 个气候通道 `T, H, C, E, D, W`）。
#[derive(Clone, Copy, Debug)]
pub struct TargetPoint {
    pub coords: [i32; 6],
}

impl TargetPoint {
    #[inline]
    pub fn new(
        temperature: f32,
        humidity: f32,
        continentalness: f32,
        erosion: f32,
        depth: f32,
        weirdness: f32,
    ) -> Self {
        Self {
            coords: [
                quantize_coord(temperature),
                quantize_coord(humidity),
                quantize_coord(continentalness),
                quantize_coord(erosion),
                quantize_coord(depth),
                quantize_coord(weirdness),
            ],
        }
    }
}

/// 绑定生物群系内部密集表索引、Bedrock 网络 ID 与标准化 Java 名 ID。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedBiome {
    pub dense_idx: u16,
    pub bedrock_id: u32,
}

/// 量化超立方体（6 个气候通道 + 预烘焙 offset 维度）。
///
/// 坐标量级为 `气候值 × 10_000`（实际包内约 `±2×10⁴`），`i32` 足够容纳；
/// 距离仍在 `i64` 中累加以避免 `d²` 溢出。相比 `[i64; 7]` 双数组（120 B），
/// 该布局把每个树节点压到约一半，显著减少 6D 最近邻遍历的缓存行流量。
#[derive(Clone, Copy, Debug)]
pub struct QuantizedBox {
    min: [i32; 6],
    max: [i32; 6],
    /// 第 7 维（offset）区间：参与建树排序与尺寸度量，但不参与逐点距离（已烘焙为 `offset_sq`）。
    off_min: i32,
    off_max: i32,
    /// Precomputed squared distance of dimension 6 (offset) to target 0.
    offset_sq: i32,
}

/// 量化到 `i32`（真实包内远未触及边界；超出则饱和，不会静默回绕）。
#[inline]
fn quantize_i32(v: f64) -> i32 {
    let q = (v * f64::from(QUANTIZE_SCALE)).round();
    q.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

impl QuantizedBox {
    #[inline]
    fn compute_offset_sq(min6: i32, max6: i32) -> i32 {
        let off_d = if 0 > max6 {
            -max6
        } else if 0 < min6 {
            min6
        } else {
            0
        };
        off_d.saturating_mul(off_d)
    }

    pub fn from_cube(p: &ClimateHyperCube) -> Self {
        let q = |iv: ParameterInterval| -> (i32, i32) {
            let a = quantize_i32(f64::from(iv.min));
            let b = quantize_i32(f64::from(iv.max));
            if a <= b { (a, b) } else { (b, a) }
        };
        let (t0, t1) = q(p.temperature);
        let (h0, h1) = q(p.humidity);
        let (c0, c1) = q(p.continentalness);
        let (e0, e1) = q(p.erosion);
        let (d0, d1) = q(p.depth);
        let (w0, w1) = q(p.weirdness);
        let off = quantize_i32(f64::from(p.offset));
        Self {
            min: [t0, h0, c0, e0, d0, w0],
            max: [t1, h1, c1, e1, d1, w1],
            off_min: off,
            off_max: off,
            offset_sq: Self::compute_offset_sq(off, off),
        }
    }

    fn from_entry(entry: &BiomeParameterEntry) -> Self {
        Self::from_cube(&entry.parameters)
    }

    #[inline]
    fn hull(a: Self, b: Self) -> Self {
        let mut min = [0i32; 6];
        let mut max = [0i32; 6];
        for i in 0..6 {
            min[i] = a.min[i].min(b.min[i]);
            max[i] = a.max[i].max(b.max[i]);
        }
        let off_min = a.off_min.min(b.off_min);
        let off_max = a.off_max.max(b.off_max);
        Self {
            min,
            max,
            off_min,
            off_max,
            offset_sq: Self::compute_offset_sq(off_min, off_max),
        }
    }

    /// 64-bit squared distance matching Java `Climate.RTree` (`long`), using
    /// precomputed `offset_sq` and unrolled branchless clamping.
    #[inline(always)]
    pub fn distance_sq(&self, target: &TargetPoint) -> i64 {
        let mut sum = i64::from(self.offset_sq);
        for i in 0..6 {
            let v = target.coords[i];
            let hi = v - self.max[i];
            let lo = self.min[i] - v;
            let d = if hi > 0 { hi } else if lo > 0 { lo } else { 0 };
            sum = sum.wrapping_add(i64::from(d).wrapping_mul(i64::from(d)));
        }
        sum
    }

    /// 第 `dim` 维区间中点（`dim == 6` 为 offset 维度）。
    #[inline]
    fn mid_of(&self, dim: usize) -> i64 {
        if dim == 6 {
            (i64::from(self.off_min) + i64::from(self.off_max)) >> 1
        } else {
            (i64::from(self.min[dim]) + i64::from(self.max[dim])) >> 1
        }
    }

    #[inline]
    fn size_metric(&self) -> i128 {
        let mut sum = 0i128;
        for i in 0..6 {
            sum += i128::from((self.max[i] - self.min[i]).abs());
        }
        sum + i128::from((self.off_max - self.off_min).abs())
    }
}

#[derive(Clone, Debug)]
enum RTreeNode {
    Leaf {
        bounds: QuantizedBox,
        biome: ResolvedBiome,
    },
    SubTree {
        bounds: QuantizedBox,
        children: [u32; 6],
        len: u8,
    },
}

/// 分支因子 10 的 6D 空间生物群系检索树，支持携带最近叶线索实现热点 O(1) 剪枝。
#[derive(Clone, Debug)]
pub struct BiomeTree {
    nodes: Vec<RTreeNode>,
    root: Option<usize>,
    pub java_names: Vec<String>,
    pub bedrock_ids: Vec<u32>,
}

impl BiomeTree {
    pub fn build(entries: &[BiomeParameterEntry], registry: &BiomeIdRegistry) -> Self {
        let mut java_names = Vec::new();
        let mut bedrock_ids = Vec::new();
        let mut name_to_idx = std::collections::HashMap::new();

        let mut leaves = Vec::with_capacity(entries.len());
        for entry in entries {
            let idx = if let Some(&existing) = name_to_idx.get(&entry.biome) {
                existing
            } else {
                let dense_idx = java_names.len() as u16;
                let bedrock_id = registry.resolve_id(java_biome_to_bedrock(&entry.biome));
                java_names.push(entry.biome.clone());
                bedrock_ids.push(bedrock_id);
                name_to_idx.insert(entry.biome.clone(), dense_idx);
                dense_idx
            };
            let biome = ResolvedBiome {
                dense_idx: idx,
                bedrock_id: bedrock_ids[idx as usize],
            };
            leaves.push(RTreeNode::Leaf {
                bounds: QuantizedBox::from_entry(entry),
                biome,
            });
        }

        if leaves.is_empty() {
            return Self {
                nodes: Vec::new(),
                root: None,
                java_names,
                bedrock_ids,
            };
        }

        let mut nodes = leaves;
        let mut indices: Vec<usize> = (0..nodes.len()).collect();
        let root = build_recursive(&mut nodes, &mut indices);

        Self {
            nodes,
            root: Some(root),
            java_names,
            bedrock_ids,
        }
    }

    #[inline]
    pub fn search(&self, target: &TargetPoint, last_leaf_hint: &mut Option<usize>) -> ResolvedBiome {
        let Some(root_idx) = self.root else {
            return ResolvedBiome {
                dense_idx: 0,
                bedrock_id: 1,
            };
        };

        // Every leaf lies inside the root bounding box, so no leaf can ever have
        // distance_sq strictly less than `lower_bound`. Because traversal updates
        // `best_leaf` only on strict `<`, reaching `best_dist <= lower_bound`
        // proves optimality with 100% bit-exact tie-breaking (crucial for sky
        // quarts where depth < 0 makes every leaf have distance_sq >= depth^2 > 0).
        let lower_bound = match &self.nodes[root_idx] {
            RTreeNode::Leaf { bounds, .. } | RTreeNode::SubTree { bounds, .. } => {
                bounds.distance_sq(target)
            }
        };

        let mut best_leaf = root_idx;
        let mut best_dist = i64::MAX;

        if let Some(hint_idx) = *last_leaf_hint {
            if let Some(RTreeNode::Leaf { bounds, biome }) = self.nodes.get(hint_idx) {
                best_leaf = hint_idx;
                best_dist = bounds.distance_sq(target);
                if best_dist <= lower_bound {
                    return *biome;
                }
            }
        }

        self.search_node(root_idx, target, lower_bound, &mut best_leaf, &mut best_dist);
        *last_leaf_hint = Some(best_leaf);
        match self.nodes[best_leaf] {
            RTreeNode::Leaf { biome, .. } => biome,
            _ => ResolvedBiome {
                dense_idx: 0,
                bedrock_id: 1,
            },
        }
    }

    fn search_node(
        &self,
        idx: usize,
        target: &TargetPoint,
        lower_bound: i64,
        best_leaf: &mut usize,
        best_dist: &mut i64,
    ) {
        match &self.nodes[idx] {
            RTreeNode::Leaf { bounds, .. } => {
                let d = bounds.distance_sq(target);
                if d < *best_dist {
                    *best_dist = d;
                    *best_leaf = idx;
                }
            }
            RTreeNode::SubTree { children, len, .. } => {
                for &child_u32 in &children[..*len as usize] {
                    let child = child_u32 as usize;
                    match &self.nodes[child] {
                        RTreeNode::Leaf { bounds, .. } => {
                            let d = bounds.distance_sq(target);
                            if d < *best_dist {
                                *best_dist = d;
                                *best_leaf = child;
                                if d <= lower_bound {
                                    return;
                                }
                            }
                        }
                        RTreeNode::SubTree { bounds, .. } => {
                            if bounds.distance_sq(target) < *best_dist {
                                self.search_node(child, target, lower_bound, best_leaf, best_dist);
                                if *best_dist <= lower_bound {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn node_bounds(nodes: &[RTreeNode], idx: usize) -> QuantizedBox {
    match &nodes[idx] {
        RTreeNode::Leaf { bounds, .. } | RTreeNode::SubTree { bounds, .. } => *bounds,
    }
}

fn sort_nodes(nodes: &[RTreeNode], slice: &mut [usize], start_dim: usize, absolute: bool) {
    slice.sort_by(|&ia, &ib| {
        let a = node_bounds(nodes, ia);
        let b = node_bounds(nodes, ib);
        for d in 0..7usize {
            let dim = (start_dim + d) % 7;
            let ca = a.mid_of(dim);
            let cb = b.mid_of(dim);
            let va = if absolute { ca.abs() } else { ca };
            let vb = if absolute { cb.abs() } else { cb };
            let ord = va.cmp(&vb);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    });
}

fn bucketize(slice: &[usize]) -> Vec<Vec<usize>> {
    let expected = 6.0f64.powf(((slice.len() as f64 - 0.01).ln() / 6.0f64.ln()).floor()) as usize;
    let chunk_sz = expected.max(1);
    let mut buckets = Vec::new();
    let mut cur = Vec::new();
    for &idx in slice {
        cur.push(idx);
        if cur.len() >= chunk_sz {
            buckets.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        buckets.push(cur);
    }
    buckets
}

fn build_bounds(nodes: &[RTreeNode], slice: &[usize]) -> QuantizedBox {
    let mut combined = node_bounds(nodes, slice[0]);
    for &idx in &slice[1..] {
        combined = QuantizedBox::hull(combined, node_bounds(nodes, idx));
    }
    combined
}

fn build_recursive(nodes: &mut Vec<RTreeNode>, slice: &mut [usize]) -> usize {
    if slice.len() == 1 {
        return slice[0];
    }
    if slice.len() <= 6 {
        slice.sort_by_key(|&idx| {
            let b = node_bounds(nodes, idx);
            let mut total = 0i64;
            for dim in 0..7usize {
                total += b.mid_of(dim).abs();
            }
            total
        });
        let combined = build_bounds(nodes, slice);
        let new_idx = nodes.len();
        let mut inline = [0u32; 6];
        for (slot, &c) in inline.iter_mut().zip(slice.iter()) {
            *slot = c as u32;
        }
        nodes.push(RTreeNode::SubTree {
            bounds: combined,
            children: inline,
            len: slice.len() as u8,
        });
        return new_idx;
    }

    // 与 Mojang / Pumpkin `RTree::build` 逐位一致的 7D 最小外框周长和划分
    let mut best_dim = 0usize;
    let mut best_cost = i128::MAX;
    let mut best_buckets: Vec<Vec<usize>> = Vec::new();
    for axis in 0..7usize {
        sort_nodes(nodes, slice, axis, false);
        let buckets = bucketize(slice);
        let mut cost = 0i128;
        for bucket in &buckets {
            cost += build_bounds(nodes, bucket).size_metric();
        }
        if cost < best_cost {
            best_cost = cost;
            best_dim = axis;
            best_buckets = buckets;
        }
    }

    best_buckets.sort_by_key(|bucket| {
        let space = build_bounds(nodes, bucket);
        space.mid_of(best_dim).abs()
    });

    let mut children = Vec::with_capacity(best_buckets.len());
    for mut bucket in best_buckets {
        children.push(build_recursive(nodes, &mut bucket));
    }

    let combined = build_bounds(nodes, &children);
    let new_idx = nodes.len();
    debug_assert!(children.len() <= 6);
    let mut inline = [0u32; 6];
    for (slot, &c) in inline.iter_mut().zip(children.iter()) {
        *slot = c as u32;
    }
    nodes.push(RTreeNode::SubTree {
        bounds: combined,
        children: inline,
        len: children.len() as u8,
    });
    new_idx
}
