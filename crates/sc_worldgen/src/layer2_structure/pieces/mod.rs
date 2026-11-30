//! 结构 Piece 构建与通用几何体素填充收集器。

pub mod classic;
pub mod complex;

use sc_world::chunk::BlockRuntimeId;

/// 三维结构占用包围盒（供 Layer 3 避免树冠/湖泊插入建筑内部）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructureBoundingBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

impl StructureBoundingBox {
    #[inline]
    pub const fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        x >= self.min_x
            && x <= self.max_x
            && y >= self.min_y
            && y <= self.max_y
            && z >= self.min_z
            && z <= self.max_z
    }

    #[inline]
    pub const fn intersects_chunk(&self, cx: i32, cz: i32) -> bool {
        let min_cx = self.min_x >> 4;
        let max_cx = self.max_x >> 4;
        let min_cz = self.min_z >> 4;
        let max_cz = self.max_z >> 4;
        cx >= min_cx && cx <= max_cx && cz >= min_cz && cz <= max_cz
    }
}

/// 收集某一个结构起点产生的所有世界坐标写入与包围盒。
#[derive(Clone, Debug, Default)]
pub struct PieceCollector {
    pub writes: Vec<(i32, i32, i32, BlockRuntimeId)>,
    pub boxes: Vec<StructureBoundingBox>,
}

impl PieceCollector {
    pub fn register_box(
        &mut self,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
    ) {
        self.boxes.push(StructureBoundingBox {
            min_x: min_x.min(max_x),
            min_y: min_y.min(max_y),
            min_z: min_z.min(max_z),
            max_x: min_x.max(max_x),
            max_y: min_y.max(max_y),
            max_z: min_z.max(max_z),
        });
    }

    #[inline]
    pub fn set(&mut self, wx: i32, wy: i32, wz: i32, block: BlockRuntimeId) {
        self.writes.push((wx, wy, wz, block));
    }

    pub fn fill_box(
        &mut self,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
        block: BlockRuntimeId,
    ) {
        let x0 = min_x.min(max_x);
        let x1 = min_x.max(max_x);
        let y0 = min_y.min(max_y);
        let y1 = min_y.max(max_y);
        let z0 = min_z.min(max_z);
        let z1 = min_z.max(max_z);
        for x in x0..=x1 {
            for z in z0..=z1 {
                for y in y0..=y1 {
                    self.writes.push((x, y, z, block));
                }
            }
        }
    }
}
