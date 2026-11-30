//! Mojang / PumpkinMC 4×4×4 Quart -> 方块分辨率 Voronoi 生物群系放大器（`BiomeZoomer`）。

use sha2::{Digest, Sha256};

/// 将世界 64 位种子经 SHA-256 混淆为生物群系专用 `biome_seed`（对齐 `BiomeManager.obfuscateSeed`）。
pub fn obfuscate_seed(world_seed: i64) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(world_seed.to_le_bytes());
    let digest = hasher.finalize();
    i64::from_le_bytes(digest[0..8].try_into().expect("sha256 first 8 bytes"))
}

#[inline(always)]
fn lcg_next(seed: i64, salt: i64) -> i64 {
    let s = seed.wrapping_mul(seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
    s.wrapping_add(salt)
}

#[inline(always)]
fn fiddle(val: i64) -> f64 {
    let bits = (((val >> 24) & 1023) as i32) as f64 / 1024.0;
    (bits - 0.5) * 0.9
}

#[inline]
fn corner_offset(biome_seed: i64, cx: i32, cy: i32, cz: i32) -> [f64; 3] {
    let mut r = lcg_next(biome_seed, i64::from(cx));
    r = lcg_next(r, i64::from(cy));
    r = lcg_next(r, i64::from(cz));
    r = lcg_next(r, i64::from(cx));
    r = lcg_next(r, i64::from(cy));
    r = lcg_next(r, i64::from(cz));
    let ox = fiddle(r);
    r = lcg_next(r, biome_seed);
    let oy = fiddle(r);
    r = lcg_next(r, biome_seed);
    let oz = fiddle(r);
    [ox, oy, oz]
}

#[inline]
fn fiddled_distance(biome_seed: i64, qx: i32, qy: i32, qz: i32, fx: f64, fy: f64, fz: f64) -> f64 {
    let [ox, oy, oz] = corner_offset(biome_seed, qx, qy, qz);
    let dx = fx + ox;
    let dy = fy + oy;
    let dz = fz + oz;
    dx * dx + dy * dy + dz * dz
}

/// 垂直列扫描时的 8 角点 Voronoi 偏移缓存（同一 `(qx, qy, qz)` 4 次共享 + 向下步进复用半数角点）。
#[derive(Clone, Debug, Default)]
pub struct VoronoiCornerCache {
    valid: bool,
    qx: i32,
    qy: i32,
    qz: i32,
    offsets: [[f64; 3]; 8],
}

impl VoronoiCornerCache {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn get_offsets(&mut self, biome_seed: i64, qx: i32, qy: i32, qz: i32) -> &[[f64; 3]; 8] {
        if self.valid && self.qx == qx && self.qz == qz {
            if self.qy == qy {
                return &self.offsets;
            }
            if self.qy == qy + 1 {
                let mut next = [[0.0; 3]; 8];
                for corner in 0..8usize {
                    if (corner & 2) != 0 {
                        next[corner] = self.offsets[corner & !2];
                    } else {
                        let cx = if (corner & 4) == 0 { qx } else { qx + 1 };
                        let cz = if (corner & 1) == 0 { qz } else { qz + 1 };
                        next[corner] = corner_offset(biome_seed, cx, qy, cz);
                    }
                }
                self.qy = qy;
                self.offsets = next;
                return &self.offsets;
            }
            if self.qy + 1 == qy {
                let mut next = [[0.0; 3]; 8];
                for corner in 0..8usize {
                    if (corner & 2) == 0 {
                        next[corner] = self.offsets[corner | 2];
                    } else {
                        let cx = if (corner & 4) == 0 { qx } else { qx + 1 };
                        let cz = if (corner & 1) == 0 { qz } else { qz + 1 };
                        next[corner] = corner_offset(biome_seed, cx, qy + 1, cz);
                    }
                }
                self.qy = qy;
                self.offsets = next;
                return &self.offsets;
            }
        }
        for (corner, slot) in self.offsets.iter_mut().enumerate() {
            let cx = if (corner & 4) == 0 { qx } else { qx + 1 };
            let cy = if (corner & 2) == 0 { qy } else { qy + 1 };
            let cz = if (corner & 1) == 0 { qz } else { qz + 1 };
            *slot = corner_offset(biome_seed, cx, cy, cz);
        }
        self.valid = true;
        self.qx = qx;
        self.qy = qy;
        self.qz = qz;
        &self.offsets
    }
}

/// 复用角点缓存执行确定性 Voronoi 抖动邻域索引，返回 Quart 坐标 `(qx, qy, qz)`。
#[inline]
pub fn zoom_biome_quart_coord_cached(
    cache: &mut VoronoiCornerCache,
    biome_seed: i64,
    x: i32,
    y: i32,
    z: i32,
) -> (i32, i32, i32) {
    let x_adj = x - 2;
    let y_adj = y - 2;
    let z_adj = z - 2;
    let qx = x_adj >> 2;
    let qy = y_adj >> 2;
    let qz = z_adj >> 2;
    let fx = f64::from(x_adj & 3) * 0.25;
    let fy = f64::from(y_adj & 3) * 0.25;
    let fz = f64::from(z_adj & 3) * 0.25;

    let offsets = cache.get_offsets(biome_seed, qx, qy, qz);
    let mut best_corner = 0usize;
    let mut best_dist = f64::INFINITY;

    for (corner, offset) in offsets.iter().enumerate() {
        let dfx = if (corner & 4) == 0 { fx } else { fx - 1.0 };
        let dfy = if (corner & 2) == 0 { fy } else { fy - 1.0 };
        let dfz = if (corner & 1) == 0 { fz } else { fz - 1.0 };
        let dx = dfx + offset[0];
        let dy = dfy + offset[1];
        let dz = dfz + offset[2];
        let dist = dx * dx + dy * dy + dz * dz;
        if dist < best_dist {
            best_dist = dist;
            best_corner = corner;
        }
    }

    let rx = if (best_corner & 4) == 0 { qx } else { qx + 1 };
    let ry = if (best_corner & 2) == 0 { qy } else { qy + 1 };
    let rz = if (best_corner & 1) == 0 { qz } else { qz + 1 };
    (rx, ry, rz)
}

/// 对方块坐标 `(x, y, z)` 执行确定性 Voronoi 抖动邻域索引，返回需要读取的 Quart 生物群系坐标 `(qx, qy, qz)`。
#[inline]
pub fn zoom_biome_quart_coord(biome_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    let x_adj = x - 2;
    let y_adj = y - 2;
    let z_adj = z - 2;
    let qx = x_adj >> 2;
    let qy = y_adj >> 2;
    let qz = z_adj >> 2;
    let fx = f64::from(x_adj & 3) / 4.0;
    let fy = f64::from(y_adj & 3) / 4.0;
    let fz = f64::from(z_adj & 3) / 4.0;

    let mut best_corner = 0usize;
    let mut best_dist = f64::INFINITY;

    for corner in 0..8usize {
        let bx = (corner & 4) == 0;
        let by = (corner & 2) == 0;
        let bz = (corner & 1) == 0;
        let cx = if bx { qx } else { qx + 1 };
        let cy = if by { qy } else { qy + 1 };
        let cz = if bz { qz } else { qz + 1 };
        let dfx = if bx { fx } else { fx - 1.0 };
        let dfy = if by { fy } else { fy - 1.0 };
        let dfz = if bz { fz } else { fz - 1.0 };
        let dist = fiddled_distance(biome_seed, cx, cy, cz, dfx, dfy, dfz);
        if dist < best_dist {
            best_dist = dist;
            best_corner = corner;
        }
    }

    let rx = if (best_corner & 4) == 0 { qx } else { qx + 1 };
    let ry = if (best_corner & 2) == 0 { qy } else { qy + 1 };
    let rz = if (best_corner & 1) == 0 { qz } else { qz + 1 };
    (rx, ry, rz)
}
