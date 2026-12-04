//! PumpkinMC / Mojang 对齐的单八度三维 ImprovedNoise（256 置换表 + quintic 平滑 + 16 经典梯度）。

use crate::random::{DynamicRng, LegacyRandom, RngSource};

const ROUND_OFF: f64 = 33_554_432.0;
const HALF_ROUND_OFF: f64 = f64::from_bits(0x416F_FFFF_FFFF_FFFF);
const SHIFT_UP_EPSILON_F32: f64 = 1.0E-7f32 as f64;

/// 16 个规范整数梯度向量表，索引掩码 `& 0xF` 直接取用。
const GRADIENTS: [[f64; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

const GRADIENTS_F32: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

#[inline(always)]
pub fn wrap_pumpkin(x: f64) -> f64 {
    if (-HALF_ROUND_OFF..HALF_ROUND_OFF).contains(&x) {
        x
    } else {
        x - (x / ROUND_OFF + 0.5).floor() * ROUND_OFF
    }
}

#[inline(always)]
pub fn floor_to_i32(x: f64) -> i32 {
    x.floor() as i32
}

#[inline(always)]
fn smoothstep_f32(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline(always)]
fn lerp_f32(alpha: f32, a: f32, b: f32) -> f32 {
    a + alpha * (b - a)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lerp3_f32(
    tx: f32,
    ty: f32,
    tz: f32,
    c000: f32,
    c100: f32,
    c010: f32,
    c110: f32,
    c001: f32,
    c101: f32,
    c011: f32,
    c111: f32,
) -> f32 {
    let x00 = lerp_f32(tx, c000, c100);
    let x10 = lerp_f32(tx, c010, c110);
    let x01 = lerp_f32(tx, c001, c101);
    let x11 = lerp_f32(tx, c011, c111);
    let xy0 = lerp_f32(ty, x00, x10);
    let xy1 = lerp_f32(ty, x01, x11);
    lerp_f32(tz, xy0, xy1)
}

#[inline(always)]
fn grad_dot_f32(hash: i32, x: f32, y: f32, z: f32) -> f32 {
    let g = &GRADIENTS_F32[(hash & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

#[inline(always)]
fn grad_dot_xz_f32(g: &[f32; 3], x: f32, z: f32) -> f32 {
    g[0] * x + g[2] * z
}

/// Y 轴预计算表的最大长度；超出则回退到逐点内联计算（`size_y` 实际为 49/50 等小值）。
const Y_TABLE_MAX: usize = 128;

/// 普通 `PerlinNoise` 的 Y 轴预计算项：`(floor_y, relative_y, alpha_y)`。
#[derive(Clone, Copy)]
struct YEntry {
    floor_y: i32,
    relative_y: f32,
    alpha_y: f32,
}

impl YEntry {
    #[inline(always)]
    fn new(by: i32, y_scale: f64, yo: f64) -> Self {
        let y = wrap_pumpkin(f64::from(by) * y_scale) + yo;
        let floor_y = floor_to_i32(y);
        let relative_y = (y - f64::from(floor_y)) as f32;
        Self {
            floor_y,
            relative_y,
            alpha_y: smoothstep_f32(relative_y),
        }
    }
}

/// `SmearedPerlinNoise` 的 Y 轴预计算项（额外含 `fudge` 后的相对 y）。
#[derive(Clone, Copy)]
struct SmearYEntry {
    floor_y: i32,
    relative_y: f64,
    alpha_y: f32,
    fudged_relative_y: f32,
}

impl SmearYEntry {
    #[inline(always)]
    fn new(by: i32, y_scale: f64, yo: f64, fudge_y_scale: f64) -> Self {
        let original_y = f64::from(by) * y_scale;
        let y = wrap_pumpkin(original_y) + yo;
        let floor_y = floor_to_i32(y);
        let relative_y = y - f64::from(floor_y);
        let fudge_limit = if original_y >= 0.0 && original_y < relative_y {
            original_y
        } else {
            relative_y
        };
        let fudge = f64::from(floor_to_i32(
            fudge_limit / fudge_y_scale + SHIFT_UP_EPSILON_F32,
        )) * fudge_y_scale;
        Self {
            floor_y,
            relative_y,
            alpha_y: smoothstep_f32(relative_y as f32),
            fudged_relative_y: (relative_y - fudge) as f32,
        }
    }
}

/// 缓存 XZ 水平面固定角点，供 Y 循环批量体积采样复用（对齐 PumpkinMC `Corners`）。
#[derive(Clone, Copy)]
pub struct CornersF32 {
    d000_xz: f32,
    d100_xz: f32,
    d010_xz: f32,
    d110_xz: f32,
    d001_xz: f32,
    d101_xz: f32,
    d011_xz: f32,
    d111_xz: f32,
    g000_y: f32,
    g100_y: f32,
    g010_y: f32,
    g110_y: f32,
    g001_y: f32,
    g101_y: f32,
    g011_y: f32,
    g111_y: f32,
}

impl CornersF32 {
    const fn zero() -> Self {
        Self {
            d000_xz: 0.0,
            d100_xz: 0.0,
            d010_xz: 0.0,
            d110_xz: 0.0,
            d001_xz: 0.0,
            d101_xz: 0.0,
            d011_xz: 0.0,
            d111_xz: 0.0,
            g000_y: 0.0,
            g100_y: 0.0,
            g010_y: 0.0,
            g110_y: 0.0,
            g001_y: 0.0,
            g101_y: 0.0,
            g011_y: 0.0,
            g111_y: 0.0,
        }
    }

    #[inline(always)]
    fn lerp(&self, alpha_x: f32, alpha_y: f32, alpha_z: f32, relative_y: f32) -> f32 {
        lerp3_f32(
            alpha_x,
            alpha_y,
            alpha_z,
            self.d000_xz + self.g000_y * relative_y,
            self.d100_xz + self.g100_y * relative_y,
            self.d010_xz + self.g010_y * (relative_y - 1.0),
            self.d110_xz + self.g110_y * (relative_y - 1.0),
            self.d001_xz + self.g001_y * relative_y,
            self.d101_xz + self.g101_y * relative_y,
            self.d011_xz + self.g011_y * (relative_y - 1.0),
            self.d111_xz + self.g111_y * (relative_y - 1.0),
        )
    }
}

#[inline(always)]
fn smoothstep(t: f64) -> f64 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline(always)]
fn smoothstep_derivative(t: f64) -> f64 {
    30.0 * t * t * (t - 1.0) * (t - 1.0)
}

#[inline(always)]
fn lerp(alpha: f64, a: f64, b: f64) -> f64 {
    a + alpha * (b - a)
}

#[inline(always)]
fn lerp3(
    tx: f64,
    ty: f64,
    tz: f64,
    c000: f64,
    c100: f64,
    c010: f64,
    c110: f64,
    c001: f64,
    c101: f64,
    c011: f64,
    c111: f64,
) -> f64 {
    let x00 = lerp(tx, c000, c100);
    let x10 = lerp(tx, c010, c110);
    let x01 = lerp(tx, c001, c101);
    let x11 = lerp(tx, c011, c111);
    let xy0 = lerp(ty, x00, x10);
    let xy1 = lerp(ty, x01, x11);
    lerp(tz, xy0, xy1)
}

#[inline(always)]
fn grad_dot(hash: u8, x: f64, y: f64, z: f64) -> f64 {
    let g = GRADIENTS[(hash & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

/// 单八度改进型 Perlin 噪声。
#[derive(Clone, Debug)]
pub struct ImprovedNoise {
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
    pub p: [u8; 256],
}

impl ImprovedNoise {
    pub fn new_dynamic(rng: &mut DynamicRng) -> Self {
        let xo = rng.next_f64() * 256.0;
        let yo = rng.next_f64() * 256.0;
        let zo = rng.next_f64() * 256.0;
        let mut p = [0u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_i32_bound((256 - i) as i32) as usize;
            p.swap(i, j);
        }
        Self { xo, yo, zo, p }
    }

    pub fn new_legacy(rng: &mut LegacyRandom) -> Self {
        let xo = rng.next_f64() * 256.0;
        let yo = rng.next_f64() * 256.0;
        let zo = rng.next_f64() * 256.0;
        let mut p = [0u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_i32_bound((256 - i) as i32) as usize;
            p.swap(i, j);
        }
        Self { xo, yo, zo, p }
    }

    #[inline(always)]
    fn perm(&self, i: i32) -> i32 {
        i32::from(self.p[(i & 255) as usize])
    }

    #[inline(always)]
    fn permute_to_grad_f32(&self, x: i32) -> &'static [f32; 3] {
        &GRADIENTS_F32[(self.perm(x) & 15) as usize]
    }

    /// 构造通用任意 `RngSource` 驱动的单八度 `ImprovedNoise`（对应 Pumpkin `PerlinNoise::new`）。
    pub fn new_rng<R: RngSource>(rng: &mut R) -> Self {
        let xo = rng.next_f64() * 256.0;
        let yo = rng.next_f64() * 256.0;
        let zo = rng.next_f64() * 256.0;
        let mut p = [0u8; 256];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let j = i + rng.next_i32_bound((256 - i) as i32) as usize;
            p.swap(i, j);
        }
        Self { xo, yo, zo, p }
    }

    /// PumpkinMC 精确 `f32` Perlin 单点采样。
    #[inline]
    pub fn sample_f32(&self, x: f64, y: f64, z: f64) -> f32 {
        let wx = wrap_pumpkin(x) + self.xo;
        let wy = wrap_pumpkin(y) + self.yo;
        let wz = wrap_pumpkin(z) + self.zo;
        let floor_x = floor_to_i32(wx);
        let floor_y = floor_to_i32(wy);
        let floor_z = floor_to_i32(wz);
        let rel_x = (wx - f64::from(floor_x)) as f32;
        let rel_y = (wy - f64::from(floor_y)) as f32;
        let rel_z = (wz - f64::from(floor_z)) as f32;
        self.sample_and_lerp_f32(floor_x, floor_y, floor_z, rel_x, rel_y, rel_z, rel_y)
    }

    /// PumpkinMC 精确 `SmearedPerlinNoise` 单点采样（供 `BlendedNoise` 使用）。
    #[inline]
    pub fn sample_smeared_f32(&self, x: f64, original_y: f64, z: f64, fudge_y_scale: f64) -> f32 {
        let wx = wrap_pumpkin(x) + self.xo;
        let wy = wrap_pumpkin(original_y) + self.yo;
        let wz = wrap_pumpkin(z) + self.zo;
        let floor_x = floor_to_i32(wx);
        let floor_y = floor_to_i32(wy);
        let floor_z = floor_to_i32(wz);
        let rel_x = (wx - f64::from(floor_x)) as f32;
        let rel_y = wy - f64::from(floor_y);
        let rel_z = (wz - f64::from(floor_z)) as f32;
        let fudge_limit = if original_y >= 0.0 && original_y < rel_y {
            original_y
        } else {
            rel_y
        };
        let fudge = f64::from(floor_to_i32(
            fudge_limit / fudge_y_scale + SHIFT_UP_EPSILON_F32,
        )) * fudge_y_scale;
        let fudged_rel_y = (rel_y - fudge) as f32;
        self.sample_and_lerp_f32(
            floor_x,
            floor_y,
            floor_z,
            rel_x,
            fudged_rel_y,
            rel_z,
            rel_y as f32,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sample_and_lerp_f32(
        &self,
        ix: i32,
        iy: i32,
        iz: i32,
        fx: f32,
        fy_for_grad: f32,
        fz: f32,
        fy_for_fade: f32,
    ) -> f32 {
        let x0 = self.perm(ix);
        let x1 = self.perm(ix + 1);
        let xy00 = self.perm(x0 + iy);
        let xy01 = self.perm(x0 + iy + 1);
        let xy10 = self.perm(x1 + iy);
        let xy11 = self.perm(x1 + iy + 1);

        let d000 = grad_dot_f32(self.perm(xy00 + iz), fx, fy_for_grad, fz);
        let d100 = grad_dot_f32(self.perm(xy10 + iz), fx - 1.0, fy_for_grad, fz);
        let d010 = grad_dot_f32(self.perm(xy01 + iz), fx, fy_for_grad - 1.0, fz);
        let d110 = grad_dot_f32(self.perm(xy11 + iz), fx - 1.0, fy_for_grad - 1.0, fz);
        let d001 = grad_dot_f32(self.perm(xy00 + iz + 1), fx, fy_for_grad, fz - 1.0);
        let d101 = grad_dot_f32(self.perm(xy10 + iz + 1), fx - 1.0, fy_for_grad, fz - 1.0);
        let d011 = grad_dot_f32(self.perm(xy01 + iz + 1), fx, fy_for_grad - 1.0, fz - 1.0);
        let d111 = grad_dot_f32(
            self.perm(xy11 + iz + 1),
            fx - 1.0,
            fy_for_grad - 1.0,
            fz - 1.0,
        );

        let tx = smoothstep_f32(fx);
        let ty = smoothstep_f32(fy_for_fade);
        let tz = smoothstep_f32(fz);

        lerp3_f32(tx, ty, tz, d000, d100, d010, d110, d001, d101, d011, d111)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn corners_f32(
        &self,
        x0: i32,
        x1: i32,
        floor_y: i32,
        floor_z: i32,
        relative_x: f32,
        relative_z: f32,
        corners: &mut CornersF32,
    ) {
        let xy00 = self.perm(x0 + floor_y);
        let xy01 = self.perm(x0 + floor_y + 1);
        let xy10 = self.perm(x1 + floor_y);
        let xy11 = self.perm(x1 + floor_y + 1);
        let g000 = self.permute_to_grad_f32(xy00 + floor_z);
        corners.d000_xz = grad_dot_xz_f32(g000, relative_x, relative_z);
        corners.g000_y = g000[1];
        let g100 = self.permute_to_grad_f32(xy10 + floor_z);
        corners.d100_xz = grad_dot_xz_f32(g100, relative_x - 1.0, relative_z);
        corners.g100_y = g100[1];
        let g010 = self.permute_to_grad_f32(xy01 + floor_z);
        corners.d010_xz = grad_dot_xz_f32(g010, relative_x, relative_z);
        corners.g010_y = g010[1];
        let g110 = self.permute_to_grad_f32(xy11 + floor_z);
        corners.d110_xz = grad_dot_xz_f32(g110, relative_x - 1.0, relative_z);
        corners.g110_y = g110[1];
        let g001 = self.permute_to_grad_f32(xy00 + floor_z + 1);
        corners.d001_xz = grad_dot_xz_f32(g001, relative_x, relative_z - 1.0);
        corners.g001_y = g001[1];
        let g101 = self.permute_to_grad_f32(xy10 + floor_z + 1);
        corners.d101_xz = grad_dot_xz_f32(g101, relative_x - 1.0, relative_z - 1.0);
        corners.g101_y = g101[1];
        let g011 = self.permute_to_grad_f32(xy01 + floor_z + 1);
        corners.d011_xz = grad_dot_xz_f32(g011, relative_x, relative_z - 1.0);
        corners.g011_y = g011[1];
        let g111 = self.permute_to_grad_f32(xy11 + floor_z + 1);
        corners.d111_xz = grad_dot_xz_f32(g111, relative_x - 1.0, relative_z - 1.0);
        corners.g111_y = g111[1];
    }

    /// PumpkinMC 风格批量体积累加（布局：`index = (z * size_x + x) * size_y + y`，Y 为内循环，且 `y_scale == 0.0` 直接折叠 Y 循环）。
    #[allow(clippy::too_many_arguments)]
    pub fn add_to_volume_f32(
        &self,
        buffer: &mut [f32],
        size_x: usize,
        size_y: usize,
        size_z: usize,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        step_x: i32,
        step_y: i32,
        step_z: i32,
        xz_scale: f64,
        y_scale: f64,
        amplitude: f32,
    ) {
        let mut corners = CornersF32::zero();
        let mut index = 0usize;
        if y_scale == 0.0 {
            let y = wrap_pumpkin(0.0) + self.yo;
            let floor_y = floor_to_i32(y);
            let relative_y = (y - f64::from(floor_y)) as f32;
            let alpha_y = smoothstep_f32(relative_y);
            for iz in 0..size_z {
                let bz = min_z + iz as i32 * step_z;
                let z = wrap_pumpkin(f64::from(bz) * xz_scale) + self.zo;
                let floor_z = floor_to_i32(z);
                let relative_z = (z - f64::from(floor_z)) as f32;
                let alpha_z = smoothstep_f32(relative_z);
                for ix in 0..size_x {
                    let bx = min_x + ix as i32 * step_x;
                    let x = wrap_pumpkin(f64::from(bx) * xz_scale) + self.xo;
                    let floor_x = floor_to_i32(x);
                    let relative_x = (x - f64::from(floor_x)) as f32;
                    let x0 = self.perm(floor_x);
                    let x1 = self.perm(floor_x + 1);
                    let alpha_x = smoothstep_f32(relative_x);
                    self.corners_f32(x0, x1, floor_y, floor_z, relative_x, relative_z, &mut corners);
                    let val = amplitude * corners.lerp(alpha_x, alpha_y, alpha_z, relative_y);
                    for slot in &mut buffer[index..index + size_y] {
                        *slot += val;
                    }
                    index += size_y;
                }
            }
            return;
        }
        // Y 轴数学（`wrap_pumpkin` / `floor` / `smoothstep`）对每个 `(iz, ix)` 完全相同，
        // 预计算一次即可：`5×5` 角点体积下可省 25 倍重复，且 `size_y` 小（49/50）。
        let mut y_table = [YEntry {
            floor_y: 0,
            relative_y: 0.0,
            alpha_y: 0.0,
        }; Y_TABLE_MAX];
        let table_len = if size_y <= Y_TABLE_MAX { size_y } else { 0 };
        for (iy, slot) in y_table.iter_mut().take(table_len).enumerate() {
            let by = min_y + iy as i32 * step_y;
            *slot = YEntry::new(by, y_scale, self.yo);
        }
        for iz in 0..size_z {
            let bz = min_z + iz as i32 * step_z;
            let z = wrap_pumpkin(f64::from(bz) * xz_scale) + self.zo;
            let floor_z = floor_to_i32(z);
            let relative_z = (z - f64::from(floor_z)) as f32;
            let alpha_z = smoothstep_f32(relative_z);
            for ix in 0..size_x {
                let bx = min_x + ix as i32 * step_x;
                let x = wrap_pumpkin(f64::from(bx) * xz_scale) + self.xo;
                let floor_x = floor_to_i32(x);
                let relative_x = (x - f64::from(floor_x)) as f32;
                let x0 = self.perm(floor_x);
                let x1 = self.perm(floor_x + 1);
                let alpha_x = smoothstep_f32(relative_x);
                let mut last_floor_y = i32::MIN;
                for iy in 0..size_y {
                    let entry = if table_len != 0 {
                        y_table[iy]
                    } else {
                        YEntry::new(min_y + iy as i32 * step_y, y_scale, self.yo)
                    };
                    if last_floor_y != entry.floor_y {
                        self.corners_f32(
                            x0,
                            x1,
                            entry.floor_y,
                            floor_z,
                            relative_x,
                            relative_z,
                            &mut corners,
                        );
                        last_floor_y = entry.floor_y;
                    }
                    buffer[index] +=
                        amplitude * corners.lerp(alpha_x, entry.alpha_y, alpha_z, entry.relative_y);
                    index += 1;
                }
            }
        }
    }

    /// `SmearedPerlinNoise` 批量体积累加（供 `BlendedNoise::sample_volume` 使用）。
    #[allow(clippy::too_many_arguments)]
    pub fn add_smeared_to_volume_f32(
        &self,
        buffer: &mut [f32],
        size_x: usize,
        size_y: usize,
        size_z: usize,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        step_x: i32,
        step_y: i32,
        step_z: i32,
        xz_scale: f64,
        y_scale: f64,
        fudge_y_scale: f64,
        amplitude: f32,
    ) {
        let mut corners = CornersF32::zero();
        let mut index = 0usize;
        // 与 `add_to_volume_f32` 同理：把 `wrap_pumpkin` / `floor` / `smoothstep` /
        // `fudge` 的 `f64` 除法全部提到 `(iz, ix)` 循环之外。
        let mut y_table = [SmearYEntry {
            floor_y: 0,
            relative_y: 0.0,
            alpha_y: 0.0,
            fudged_relative_y: 0.0,
        }; Y_TABLE_MAX];
        let table_len = if size_y <= Y_TABLE_MAX { size_y } else { 0 };
        for (iy, slot) in y_table.iter_mut().take(table_len).enumerate() {
            let by = min_y + iy as i32 * step_y;
            *slot = SmearYEntry::new(by, y_scale, self.yo, fudge_y_scale);
        }
        for iz in 0..size_z {
            let bz = min_z + iz as i32 * step_z;
            let z = wrap_pumpkin(f64::from(bz) * xz_scale) + self.zo;
            let floor_z = floor_to_i32(z);
            let relative_z = (z - f64::from(floor_z)) as f32;
            let alpha_z = smoothstep_f32(relative_z);
            for ix in 0..size_x {
                let bx = min_x + ix as i32 * step_x;
                let x = wrap_pumpkin(f64::from(bx) * xz_scale) + self.xo;
                let floor_x = floor_to_i32(x);
                let relative_x = (x - f64::from(floor_x)) as f32;
                let x0 = self.perm(floor_x);
                let x1 = self.perm(floor_x + 1);
                let alpha_x = smoothstep_f32(relative_x);
                let mut last_floor_y = i32::MIN;
                for iy in 0..size_y {
                    let entry = if table_len != 0 {
                        y_table[iy]
                    } else {
                        SmearYEntry::new(
                            min_y + iy as i32 * step_y,
                            y_scale,
                            self.yo,
                            fudge_y_scale,
                        )
                    };
                    if last_floor_y != entry.floor_y {
                        self.corners_f32(
                            x0,
                            x1,
                            entry.floor_y,
                            floor_z,
                            relative_x,
                            relative_z,
                            &mut corners,
                        );
                        last_floor_y = entry.floor_y;
                    }
                    buffer[index] += amplitude
                        * corners.lerp(alpha_x, entry.alpha_y, alpha_z, entry.fudged_relative_y);
                    index += 1;
                }
            }
        }
    }

    /// 采样 3D 噪声值；支持 `y_scale` / `y_max`（`y_scale == 0` 时可压扁 Y 维度，与原版 `PerlinNoise` 一致）。
    #[inline]
    pub fn noise(&self, x: f64, y: f64, z: f64, y_scale: f64, y_max: f64) -> f64 {
        let dx = x + self.xo;
        let dy = y + self.yo;
        let dz = z + self.zo;

        let ix = dx.floor() as i32;
        let iy = dy.floor() as i32;
        let iz = dz.floor() as i32;

        let fx = dx - f64::from(ix);
        let fy = dy - f64::from(iy);
        let fz = dz - f64::from(iz);

        let shift = if y_scale != 0.0 {
            let bound = if y_max >= 0.0 && y_max < fy { y_max } else { fy };
            (bound / y_scale + 1.0e-7).floor() * y_scale
        } else {
            0.0
        };

        self.sample_and_lerp(ix, iy, iz, fx, fy - shift, fz, fy)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sample_and_lerp(
        &self,
        ix: i32,
        iy: i32,
        iz: i32,
        fx: f64,
        fy_for_grad: f64,
        fz: f64,
        fy_for_fade: f64,
    ) -> f64 {
        let a = self.perm(ix);
        let b = self.perm(ix + 1);
        let aa = self.perm(a + iy);
        let ab = self.perm(a + iy + 1);
        let ba = self.perm(b + iy);
        let bb = self.perm(b + iy + 1);

        let aaa = self.p[((aa + iz) & 255) as usize];
        let baa = self.p[((ba + iz) & 255) as usize];
        let aba = self.p[((ab + iz) & 255) as usize];
        let bba = self.p[((bb + iz) & 255) as usize];
        let aab = self.p[((aa + iz + 1) & 255) as usize];
        let bab = self.p[((ba + iz + 1) & 255) as usize];
        let abb = self.p[((ab + iz + 1) & 255) as usize];
        let bbb = self.p[((bb + iz + 1) & 255) as usize];

        let g000 = grad_dot(aaa, fx, fy_for_grad, fz);
        let g100 = grad_dot(baa, fx - 1.0, fy_for_grad, fz);
        let g010 = grad_dot(aba, fx, fy_for_grad - 1.0, fz);
        let g110 = grad_dot(bba, fx - 1.0, fy_for_grad - 1.0, fz);
        let g001 = grad_dot(aab, fx, fy_for_grad, fz - 1.0);
        let g101 = grad_dot(bab, fx - 1.0, fy_for_grad, fz - 1.0);
        let g011 = grad_dot(abb, fx, fy_for_grad - 1.0, fz - 1.0);
        let g111 = grad_dot(bbb, fx - 1.0, fy_for_grad - 1.0, fz - 1.0);

        let tx = smoothstep(fx);
        let ty = smoothstep(fy_for_fade);
        let tz = smoothstep(fz);

        lerp3(tx, ty, tz, g000, g100, g010, g110, g001, g101, g011, g111)
    }

    /// 采样 3D 噪声并同步输出解析偏导数 `(value, dx, dy, dz)`（供后续斜率计算使用）。
    pub fn noise_with_derivative(&self, x: f64, y: f64, z: f64) -> (f64, f64, f64, f64) {
        let dx = x + self.xo;
        let dy = y + self.yo;
        let dz = z + self.zo;

        let ix = dx.floor() as i32;
        let iy = dy.floor() as i32;
        let iz = dz.floor() as i32;

        let fx = dx - f64::from(ix);
        let fy = dy - f64::from(iy);
        let fz = dz - f64::from(iz);

        let a = self.perm(ix);
        let b = self.perm(ix + 1);
        let aa = self.perm(a + iy);
        let ab = self.perm(a + iy + 1);
        let ba = self.perm(b + iy);
        let bb = self.perm(b + iy + 1);

        let h000 = self.p[((aa + iz) & 255) as usize];
        let h100 = self.p[((ba + iz) & 255) as usize];
        let h010 = self.p[((ab + iz) & 255) as usize];
        let h110 = self.p[((bb + iz) & 255) as usize];
        let h001 = self.p[((aa + iz + 1) & 255) as usize];
        let h101 = self.p[((ba + iz + 1) & 255) as usize];
        let h011 = self.p[((ab + iz + 1) & 255) as usize];
        let h111 = self.p[((bb + iz + 1) & 255) as usize];

        let g000 = GRADIENTS[(h000 & 15) as usize];
        let g100 = GRADIENTS[(h100 & 15) as usize];
        let g010 = GRADIENTS[(h010 & 15) as usize];
        let g110 = GRADIENTS[(h110 & 15) as usize];
        let g001 = GRADIENTS[(h001 & 15) as usize];
        let g101 = GRADIENTS[(h101 & 15) as usize];
        let g011 = GRADIENTS[(h011 & 15) as usize];
        let g111 = GRADIENTS[(h111 & 15) as usize];

        let d000 = grad_dot(h000, fx, fy, fz);
        let d100 = grad_dot(h100, fx - 1.0, fy, fz);
        let d010 = grad_dot(h010, fx, fy - 1.0, fz);
        let d110 = grad_dot(h110, fx - 1.0, fy - 1.0, fz);
        let d001 = grad_dot(h001, fx, fy, fz - 1.0);
        let d101 = grad_dot(h101, fx - 1.0, fy, fz - 1.0);
        let d011 = grad_dot(h011, fx, fy - 1.0, fz - 1.0);
        let d111 = grad_dot(h111, fx - 1.0, fy - 1.0, fz - 1.0);

        let tx = smoothstep(fx);
        let ty = smoothstep(fy);
        let tz = smoothstep(fz);
        let dtx = smoothstep_derivative(fx);
        let dty = smoothstep_derivative(fy);
        let dtz = smoothstep_derivative(fz);

        let val = lerp3(tx, ty, tz, d000, d100, d010, d110, d001, d101, d011, d111);
        let gx = lerp3(
            tx, ty, tz, g000[0], g100[0], g010[0], g110[0], g001[0], g101[0], g011[0], g111[0],
        ) + dtx
            * lerp(
                ty,
                lerp(tz, d100 - d000, d101 - d001),
                lerp(tz, d110 - d010, d111 - d011),
            );
        let gy = lerp3(
            tx, ty, tz, g000[1], g100[1], g010[1], g110[1], g001[1], g101[1], g011[1], g111[1],
        ) + dty
            * lerp(
                tx,
                lerp(tz, d010 - d000, d011 - d001),
                lerp(tz, d110 - d100, d111 - d101),
            );
        let gz = lerp3(
            tx, ty, tz, g000[2], g100[2], g010[2], g110[2], g001[2], g101[2], g011[2], g111[2],
        ) + dtz
            * lerp(
                tx,
                lerp(ty, d001 - d000, d011 - d010),
                lerp(ty, d101 - d100, d111 - d110),
            );

        (val, gx, gy, gz)
    }
}
