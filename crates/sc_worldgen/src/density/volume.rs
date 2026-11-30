//! PumpkinMC 对齐的三维密度批采样域定义（`DensityVolume`）。
//!
//! Memory layout: `index = (z * size_x + x) * size_y + y` (Y varies fastest inside X inside Z).

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct DensityVolume {
    pub size_x: usize,
    pub size_y: usize,
    pub size_z: usize,
    pub min_block_x: i32,
    pub min_block_y: i32,
    pub min_block_z: i32,
    pub step_block_x: i32,
    pub step_block_y: i32,
    pub step_block_z: i32,
}

impl DensityVolume {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub const fn new(
        size_x: usize,
        size_y: usize,
        size_z: usize,
        min_block_x: i32,
        min_block_y: i32,
        min_block_z: i32,
        step_block_x: i32,
        step_block_y: i32,
        step_block_z: i32,
    ) -> Self {
        debug_assert!(size_x > 0 && size_y > 0 && size_z > 0);
        debug_assert!(step_block_x > 0 && step_block_y > 0 && step_block_z > 0);
        Self {
            size_x,
            size_y,
            size_z,
            min_block_x,
            min_block_y,
            min_block_z,
            step_block_x,
            step_block_y,
            step_block_z,
        }
    }

    #[inline]
    pub const fn with_block_step(
        size_x: usize,
        size_y: usize,
        size_z: usize,
        min_block_x: i32,
        min_block_y: i32,
        min_block_z: i32,
    ) -> Self {
        Self::new(
            size_x,
            size_y,
            size_z,
            min_block_x,
            min_block_y,
            min_block_z,
            1,
            1,
            1,
        )
    }

    #[inline(always)]
    pub const fn index_unchecked(&self, x: usize, y: usize, z: usize) -> usize {
        y + (x + z * self.size_x) * self.size_y
    }

    #[inline(always)]
    pub const fn block_x(&self, x: usize) -> i32 {
        self.min_block_x + x as i32 * self.step_block_x
    }

    #[inline(always)]
    pub const fn block_y(&self, y: usize) -> i32 {
        self.min_block_y + y as i32 * self.step_block_y
    }

    #[inline(always)]
    pub const fn block_z(&self, z: usize) -> i32 {
        self.min_block_z + z as i32 * self.step_block_z
    }

    #[inline]
    pub const fn max_block_x(&self) -> i32 {
        self.min_block_x + self.size_x as i32 * self.step_block_x - 1
    }

    #[inline]
    pub const fn max_block_y(&self) -> i32 {
        self.min_block_y + self.size_y as i32 * self.step_block_y - 1
    }

    #[inline]
    pub const fn max_block_z(&self) -> i32 {
        self.min_block_z + self.size_z as i32 * self.step_block_z - 1
    }

    #[inline(always)]
    pub const fn size(&self) -> usize {
        self.size_x * self.size_y * self.size_z
    }

    #[inline]
    pub const fn is_block_step(&self) -> bool {
        self.step_block_x == 1 && self.step_block_y == 1 && self.step_block_z == 1
    }

    #[inline]
    pub const fn index_of_block(&self, block_x: i32, block_y: i32, block_z: i32) -> Option<usize> {
        let rx = block_x - self.min_block_x;
        let ry = block_y - self.min_block_y;
        let rz = block_z - self.min_block_z;
        if rx < 0 || ry < 0 || rz < 0 {
            return None;
        }
        if self.is_block_step() {
            if rx < self.size_x as i32 && ry < self.size_y as i32 && rz < self.size_z as i32 {
                return Some(self.index_unchecked(rx as usize, ry as usize, rz as usize));
            }
            return None;
        }
        if rx < self.size_x as i32 * self.step_block_x
            && ry < self.size_y as i32 * self.step_block_y
            && rz < self.size_z as i32 * self.step_block_z
            && rx.rem_euclid(self.step_block_x) == 0
            && ry.rem_euclid(self.step_block_y) == 0
            && rz.rem_euclid(self.step_block_z) == 0
        {
            Some(self.index_unchecked(
                rx.div_euclid(self.step_block_x) as usize,
                ry.div_euclid(self.step_block_y) as usize,
                rz.div_euclid(self.step_block_z) as usize,
            ))
        } else {
            None
        }
    }

    #[inline]
    pub fn fill_with(&self, buffer: &mut [f32], mut sample: impl FnMut(i32, i32, i32) -> f32) {
        debug_assert_eq!(buffer.len(), self.size());
        let mut idx = 0usize;
        for z in 0..self.size_z {
            let bz = self.block_z(z);
            for x in 0..self.size_x {
                let bx = self.block_x(x);
                for y in 0..self.size_y {
                    buffer[idx] = sample(bx, self.block_y(y), bz);
                    idx += 1;
                }
            }
        }
    }
}
