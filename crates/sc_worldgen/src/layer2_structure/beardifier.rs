//! PumpkinMC / Mojang 对齐的 `Beardifier` 结构地形顺滑器（回接 Layer 1 密度采样）。

use std::sync::OnceLock;

use crate::density::BeardifierSampler;
use crate::layer2_structure::placement::{StructureKind, StructurePlanner};

const KERNEL_RADIUS: i32 = 12;
const KERNEL_SIZE: usize = 24;

/// 结构地形适应模式，完全对齐原版与数据包 `terrain_adaptation`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerrainAdaptation {
    None,
    BeardThin,
    BeardBox,
    Bury,
    Encapsulate,
}

/// 单个参与 `Beardifier` 计算的结构包围盒。
#[derive(Clone, Copy, Debug)]
pub struct BeardifierBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
    pub ground_y_delta: i32,
    pub adaptation: TerrainAdaptation,
}

static BEARD_KERNEL: OnceLock<Vec<f64>> = OnceLock::new();

fn beard_kernel() -> &'static [f64] {
    BEARD_KERNEL.get_or_init(|| {
        let mut table = vec![0.0f64; KERNEL_SIZE * KERNEL_SIZE * KERNEL_SIZE];
        for dz in 0..KERNEL_SIZE {
            let rz = dz as i32 - KERNEL_RADIUS;
            for dx in 0..KERNEL_SIZE {
                let rx = dx as i32 - KERNEL_RADIUS;
                for dy in 0..KERNEL_SIZE {
                    let ry = dy as i32 - KERNEL_RADIUS;
                    let idx = (dz * KERNEL_SIZE + dx) * KERNEL_SIZE + dy;
                    table[idx] = compute_beard_contribution(rx, ry, rz);
                }
            }
        }
        table
    })
}

#[inline]
fn compute_beard_contribution(dx: i32, dy: i32, dz: i32) -> f64 {
    let dist_sq = f64::from(dx * dx + dz * dz + dy * dy);
    let dy_off = f64::from(dy) + 0.5;
    let d_sq_adj = f64::from(dx * dx + dz * dz) + dy_off * dy_off;
    let factor = -dy_off * (d_sq_adj / 16.0).clamp(0.0, 1.0);
    factor * (-dist_sq / 16.0).exp() * 0.5
}

#[inline]
fn compute_bury_contribution(dx: f64, dy: f64, dz: f64) -> f64 {
    let d = (dx * dx + dy * dy + dz * dz).sqrt();
    if d >= 6.0 {
        0.0
    } else {
        (1.0 - d / 6.0) * 2.0
    }
}

/// 区块局部无锁 `Beardifier`，由 `StructurePlanner` 仅凭种子预生成。
#[derive(Clone, Debug, Default)]
pub struct ChunkBeardifier {
    boxes: Vec<BeardifierBox>,
    kernel: Option<&'static [f64]>,
}

impl ChunkBeardifier {
    pub fn empty() -> Self {
        Self::default()
    }

    /// 收集并展开影响 `(chunk_x, chunk_z)` 及其边缘 12 格缓冲带的所有 `Layer 2a` 结构箱。
    pub fn for_chunk(planner: &StructurePlanner, chunk_x: i32, chunk_z: i32) -> Self {
        Self::for_chunk_filtered(planner, chunk_x, chunk_z, |_, _, _, _| true)
    }

    pub fn for_chunk_filtered<F>(
        planner: &StructurePlanner,
        chunk_x: i32,
        chunk_z: i32,
        mut allow_start: F,
    ) -> Self
    where
        F: FnMut(StructureKind, i32, i32, i32) -> bool,
    {
        let starts = planner.starts_affecting_chunk(chunk_x, chunk_z, 2);
        if starts.is_empty() {
            return Self::empty();
        }
        let mut boxes = Vec::new();
        for st in starts {
            let adaptation = st.kind.default_adaptation();
            if adaptation == TerrainAdaptation::None {
                continue;
            }
            let ax = st.anchor_chunk.x * 16 + 8;
            let az = st.anchor_chunk.z * 16 + 8;
            let gy = st.nominal_y_hint;
            if !allow_start(st.kind, ax, gy, az) {
                continue;
            }
            boxes.push(BeardifierBox {
                min_x: ax - 6,
                min_y: gy,
                min_z: az - 6,
                max_x: ax + 6,
                max_y: gy + 8,
                max_z: az + 6,
                ground_y_delta: 0,
                adaptation,
            });
        }
        if boxes.is_empty() {
            return Self::empty();
        }
        Self {
            boxes,
            kernel: Some(beard_kernel()),
        }
    }
}

impl BeardifierSampler for ChunkBeardifier {
    #[inline]
    fn sample(&self, bx: i32, by: i32, bz: i32) -> f64 {
        if self.boxes.is_empty() {
            return 0.0;
        }
        let mut acc = 0.0f64;
        let kernel = self.kernel.unwrap_or(&[]);
        for b in &self.boxes {
            if bx < b.min_x - 12 || bx > b.max_x + 12 || bz < b.min_z - 12 || bz > b.max_z + 12 {
                continue;
            }
            if by < b.min_y - 12 || by > b.max_y + 12 {
                continue;
            }
            match b.adaptation {
                TerrainAdaptation::None => {}
                TerrainAdaptation::BeardThin | TerrainAdaptation::BeardBox => {
                    let dx = (bx - b.max_x).max(0).max(b.min_x - bx);
                    let dz = (bz - b.max_z).max(0).max(b.min_z - bz);
                    let dy_ground = by - (b.min_y + b.ground_y_delta);
                    let dy = if matches!(b.adaptation, TerrainAdaptation::BeardBox) {
                        (by - b.max_y).max(0).max(b.min_y - by)
                    } else {
                        dy_ground
                    };
                    if dx.abs() < KERNEL_RADIUS && dy.abs() < KERNEL_RADIUS && dz.abs() < KERNEL_RADIUS {
                        let kx = (dx + KERNEL_RADIUS) as usize;
                        let ky = (dy + KERNEL_RADIUS) as usize;
                        let kz = (dz + KERNEL_RADIUS) as usize;
                        let k_idx = (kz * KERNEL_SIZE + kx) * KERNEL_SIZE + ky;
                        if let Some(&v) = kernel.get(k_idx) {
                            acc += v;
                        }
                    }
                }
                TerrainAdaptation::Bury => {
                    let dx = (bx - b.max_x).max(0).max(b.min_x - bx);
                    let dy = (by - b.max_y).max(0).max(b.min_y - by);
                    let dz = (bz - b.max_z).max(0).max(b.min_z - bz);
                    acc += compute_bury_contribution(f64::from(dx), f64::from(dy), f64::from(dz));
                }
                TerrainAdaptation::Encapsulate => {
                    let dx = (bx - b.max_x).max(0).max(b.min_x - bx);
                    let dy = (by - b.max_y).max(0).max(b.min_y - by);
                    let dz = (bz - b.max_z).max(0).max(b.min_z - bz);
                    acc += compute_bury_contribution(
                        f64::from(dx) * 0.5,
                        f64::from(dy) * 0.5,
                        f64::from(dz) * 0.5,
                    );
                }
            }
        }
        acc
    }
}
