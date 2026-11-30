//! PumpkinMC / 原版对齐的地表植被与世界特征生成器：
//! `RandomPatch` / `Disk` / `Lake` / `Spring` / `Geode` / `DripstoneCluster` /
//! `IceSpike` / `BasaltColumns` / `GlowstoneCluster` / `MonsterDungeon` / `FreezeTopLayer`。

use std::collections::HashMap;

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::BlockRuntimeId;
use sc_world::generation::view::GenerationView;

use crate::error::WorldgenError;
use crate::layer2_structure::StructureOccupancyMask;
use crate::layer3_decoration::placement::{view_block, view_biome, view_surface};
use crate::random::ChunkRandom;

#[derive(Clone, Debug)]
pub struct PatchVariant {
    pub weight: u32,
    pub lower: BlockRuntimeId,
    pub upper: Option<BlockRuntimeId>,
}

#[derive(Clone, Debug)]
pub struct RandomPatchConfig {
    pub tries: u32,
    pub xz_spread: i32,
    pub y_spread: i32,
    pub variants: Vec<PatchVariant>,
    pub total_weight: u32,
    pub require_soil: bool,
    pub tall_min: i32,
    pub tall_max: i32,
    pub near_water: bool,
    pub allow_underwater: bool,
    pub water_surface: bool,
}

impl RandomPatchConfig {
    pub fn single(
        tries: u32,
        xz_spread: i32,
        y_spread: i32,
        plant: BlockRuntimeId,
    ) -> Self {
        Self::weighted(
            tries,
            xz_spread,
            y_spread,
            vec![PatchVariant {
                weight: 1,
                lower: plant,
                upper: None,
            }],
        )
    }

    pub fn double(
        tries: u32,
        xz_spread: i32,
        y_spread: i32,
        lower: BlockRuntimeId,
        upper: BlockRuntimeId,
    ) -> Self {
        Self::weighted(
            tries,
            xz_spread,
            y_spread,
            vec![PatchVariant {
                weight: 1,
                lower,
                upper: Some(upper),
            }],
        )
    }

    pub fn weighted(
        tries: u32,
        xz_spread: i32,
        y_spread: i32,
        variants: Vec<PatchVariant>,
    ) -> Self {
        let total_weight = variants.iter().map(|v| v.weight.max(1)).sum::<u32>().max(1);
        Self {
            tries,
            xz_spread,
            y_spread,
            variants,
            total_weight,
            require_soil: true,
            tall_min: 1,
            tall_max: 1,
            near_water: false,
            allow_underwater: false,
            water_surface: false,
        }
    }

    pub fn with_tall_range(mut self, tall_min: i32, tall_max: i32) -> Self {
        self.tall_min = tall_min.max(1);
        self.tall_max = tall_max.max(self.tall_min);
        self
    }

    pub fn with_near_water(mut self) -> Self {
        self.near_water = true;
        self
    }

    pub fn with_underwater(mut self) -> Self {
        self.allow_underwater = true;
        self
    }

    pub fn with_water_surface(mut self) -> Self {
        self.water_surface = true;
        self.require_soil = false;
        self
    }

    fn pick(&self, rng: &mut ChunkRandom) -> Option<&PatchVariant> {
        if self.variants.is_empty() {
            return None;
        }
        if self.variants.len() == 1 {
            return self.variants.first();
        }
        let mut target = rng.next_i32_bound(self.total_weight as i32) as u32;
        for v in &self.variants {
            let w = v.weight.max(1);
            if target < w {
                return Some(v);
            }
            target -= w;
        }
        self.variants.last()
    }
}

#[inline]
fn blk(name: &str) -> BlockRuntimeId {
    BlockRuntimeId(resolve_or_register_default(name))
}

#[inline]
fn is_soil_block(id: u32) -> bool {
    id == blk("minecraft:grass_block").0
        || id == blk("minecraft:dirt").0
        || id == blk("minecraft:coarse_dirt").0
        || id == blk("minecraft:podzol").0
        || id == blk("minecraft:mycelium").0
        || id == blk("minecraft:mud").0
        || id == blk("minecraft:moss_block").0
        || id == blk("minecraft:sand").0
        || id == blk("minecraft:red_sand").0
        || id == blk("minecraft:dirt_with_roots").0
        || id == blk("minecraft:pale_moss_block").0
}

#[inline]
fn is_water_like(id: u32) -> bool {
    id == blk("minecraft:water").0 || id == blk("minecraft:flowing_water").0
}

#[inline]
fn is_liquid_like(id: u32) -> bool {
    is_water_like(id) || id == blk("minecraft:lava").0 || id == blk("minecraft:flowing_lava").0
}

/// `RandomPatchFeature`：按 `tries` 次在 `[±xz_spread, ±y_spread]` 随机扩散种植草、花、高花草、水草、仙人掌、竹子或甘蔗。
pub fn place_random_patch(
    cfg: &RandomPatchConfig,
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let sand = blk("minecraft:sand").0;
    let red_sand = blk("minecraft:red_sand").0;
    let cactus_id = blk("minecraft:cactus");
    let deadbush_id = blk("minecraft:deadbush");
    let terracotta = blk("minecraft:terracotta").0;
    let hardened_clay = blk("minecraft:hardened_clay").0;
    let gravel = blk("minecraft:gravel").0;
    let clay = blk("minecraft:clay").0;
    let stone = blk("minecraft:stone").0;

    let xz_span = (cfg.xz_spread.clamp(0, 8)) + 1;
    let y_span = (cfg.y_spread.clamp(0, 6)) + 1;
    let tall_lo = cfg.tall_min.max(1);
    let tall_hi = cfg.tall_max.max(tall_lo);

    for _ in 0..cfg.tries {
        let Some(chosen) = cfg.pick(rng) else {
            continue;
        };
        let wx = ax + rng.next_i32_bound(xz_span) - rng.next_i32_bound(xz_span);
        let wy = ay + rng.next_i32_bound(y_span) - rng.next_i32_bound(y_span);
        let wz = az + rng.next_i32_bound(xz_span) - rng.next_i32_bound(xz_span);

        let cur = view_block(view, wx, wy, wz)?;
        let valid_here = if cfg.allow_underwater {
            is_water_like(cur)
        } else {
            cur == air
        };
        if !valid_here {
            continue;
        }

        let below = view_block(view, wx, wy - 1, wz)?;
        if cfg.water_surface {
            if !is_water_like(below) {
                continue;
            }
        } else if cfg.require_soil {
            if chosen.lower == cactus_id {
                if below != sand && below != red_sand {
                    continue;
                }
                let mut crowded = false;
                for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let nb = view_block(view, wx + dx, wy, wz + dz)?;
                    if nb != air {
                        crowded = true;
                        break;
                    }
                }
                if crowded {
                    continue;
                }
            } else if chosen.lower == deadbush_id {
                if !is_soil_block(below) && below != terracotta && below != hardened_clay {
                    continue;
                }
            } else if cfg.allow_underwater {
                if !is_soil_block(below) && below != gravel && below != clay && below != stone {
                    continue;
                }
            } else if !is_soil_block(below) {
                continue;
            }
        } else if below == air || is_liquid_like(below) {
            continue;
        }

        if cfg.near_water {
            let mut has_water = false;
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                if is_water_like(view_block(view, wx + dx, wy - 1, wz + dz)?) {
                    has_water = true;
                    break;
                }
            }
            if !has_water {
                continue;
            }
        }

        if let Some(upper_id) = chosen.upper {
            let above = view_block(view, wx, wy + 1, wz)?;
            let valid_above = if cfg.allow_underwater {
                is_water_like(above)
            } else {
                above == air
            };
            if valid_above {
                out.push((wx, wy, wz, chosen.lower));
                out.push((wx, wy + 1, wz, upper_id));
            }
            continue;
        }

        let height = if tall_hi > tall_lo {
            tall_lo + rng.next_i32_bound(tall_hi - tall_lo + 1)
        } else {
            tall_lo
        };
        for dy in 0..height {
            let check = view_block(view, wx, wy + dy, wz)?;
            let ok = if cfg.allow_underwater {
                is_water_like(check)
            } else {
                dy == 0 || check == air
            };
            if !ok {
                break;
            }
            out.push((wx, wy + dy, wz, chosen.lower));
        }
    }
    Ok(())
}

/// 原始针叶林苔石巨砾（`ForestRockFeature`）。
pub fn place_forest_rock(
    ax: i32,
    mut ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    while ay > 3 && view_block(view, ax, ay - 1, az)? == air {
        ay -= 1;
    }
    if ay <= 3 {
        return Ok(());
    }
    let ground = view_block(view, ax, ay - 1, az)?;
    if !is_soil_block(ground) && ground != blk("minecraft:stone").0 {
        return Ok(());
    }
    let mossy = blk("minecraft:mossy_cobblestone");
    let mut cur_y = ay;
    for _ in 0..3 {
        let rx = rng.next_i32_bound(2);
        let ry = rng.next_i32_bound(2);
        let rz = rng.next_i32_bound(2);
        let f = f32::from((rx + ry + rz) as i16) * 0.333 + 0.5;
        let max_sq = f * f;
        for dx in -rx..=rx {
            for dy in -ry..=ry {
                for dz in -rz..=rz {
                    let d_sq = (dx * dx + dy * dy + dz * dz) as f32;
                    if d_sq <= max_sq {
                        out.push((ax + dx, cur_y + dy, az + dz, mossy));
                    }
                }
            }
        }
        cur_y -= 1 + rng.next_i32_bound(2);
    }
    Ok(())
}

/// 繁茂洞穴植被斑块（`MossPatch` / 发光浆果藤 / 杜鹃）。
pub fn place_lush_cave_patch(
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    if view_block(view, ax, ay, az)? != air {
        return Ok(());
    }
    let moss = blk("minecraft:moss_block");
    let moss_carpet = blk("minecraft:moss_carpet");
    let azalea = blk("minecraft:azalea");
    let flower_azalea = blk("minecraft:flowering_azalea");
    let cave_vines = blk("minecraft:cave_vines");
    let stone = blk("minecraft:stone").0;
    let deepslate = blk("minecraft:deepslate").0;

    for dx in -3..=3 {
        for dz in -3..=3 {
            if dx * dx + dz * dz > 10 || rng.next_f32() < 0.25 {
                continue;
            }
            let wx = ax + dx;
            let wz = az + dz;
            // 洞底生苔与杜鹃
            for dy in 0..=4 {
                let b = view_block(view, wx, ay - dy, wz)?;
                if b != air {
                    if b == stone || b == deepslate || is_soil_block(b) {
                        out.push((wx, ay - dy, wz, moss));
                        let above_y = ay - dy + 1;
                        if view_block(view, wx, above_y, wz)? == air {
                            let roll = rng.next_f32();
                            if roll < 0.08 {
                                out.push((wx, above_y, wz, flower_azalea));
                            } else if roll < 0.18 {
                                out.push((wx, above_y, wz, azalea));
                            } else if roll < 0.42 {
                                out.push((wx, above_y, wz, moss_carpet));
                            }
                        }
                    }
                    break;
                }
            }
            // 洞顶悬吊发光浆果藤
            if rng.next_f32() < 0.2 {
                for dy in 1..=6 {
                    let b = view_block(view, wx, ay + dy, wz)?;
                    if b != air {
                        if b == stone || b == deepslate || b == moss.0 {
                            let len = 1 + rng.next_i32_bound(4);
                            for k in 1..=len {
                                if view_block(view, wx, ay + dy - k, wz)? != air {
                                    break;
                                }
                                out.push((wx, ay + dy - k, wz, cave_vines));
                            }
                        }
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

/// 河床/海底 `DiskConfiguration` 圆盘沉积（沙、粘土、砾石替换泥土/沙层）。
pub fn place_disk(
    state: BlockRuntimeId,
    radius: i32,
    half_height: i32,
    ax: i32,
    ay: i32,
    az: i32,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let r = radius.clamp(1, 5);
    let hh = half_height.clamp(1, 3);
    let water_here = is_water_like(view_block(view, ax, ay, az)?);
    if !water_here && !is_water_like(view_block(view, ax, ay + 1, az)?) {
        return Ok(());
    }
    let dirt = blk("minecraft:dirt").0;
    let grass = blk("minecraft:grass_block").0;
    let sand = blk("minecraft:sand").0;
    let gravel = blk("minecraft:gravel").0;
    let air = air_runtime_id();

    for dx in -r..=r {
        for dz in -r..=r {
            if dx * dx + dz * dz > r * r {
                continue;
            }
            let wx = ax + dx;
            let wz = az + dz;
            for dy in -hh..=hh {
                let wy = ay + dy;
                let existing = view_block(view, wx, wy, wz)?;
                if existing == dirt || existing == grass || existing == sand || existing == gravel {
                    let above = view_block(view, wx, wy + 1, wz)?;
                    if above != air {
                        out.push((wx, wy, wz, state));
                    }
                }
            }
        }
    }
    Ok(())
}

/// 原版 `LakeFeature`：布尔椭圆体组合坑洼 + 流体填充 + 石质/沙质岸堤边界。
#[allow(clippy::too_many_arguments)]
pub fn place_lake(
    fluid: BlockRuntimeId,
    barrier: BlockRuntimeId,
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    occupancy_masks: &[&StructureOccupancyMask],
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let origin_y = ay - 4;
    if origin_y <= -58 {
        return Ok(());
    }
    // 使用 16x8x16 位掩码复刻原版椭球叠合湖泊形状，并限制写入范围在 [ax-8..ax+7] (保持 ±1 区块半径)
    let mut grid = [false; 16 * 8 * 16];
    let idx = |lx: usize, ly: usize, lz: usize| -> usize { (lx * 16 + lz) * 8 + ly };

    let blobs = rng.next_i32_bound(4) + 4;
    for _ in 0..blobs {
        let rx = rng.next_f64() * 6.0 + 3.0;
        let ry = rng.next_f64() * 4.0 + 2.0;
        let rz = rng.next_f64() * 6.0 + 3.0;
        let cx = rng.next_f64() * (16.0 - rx - 2.0) + 1.0 + rx / 2.0;
        let cy = rng.next_f64() * (8.0 - ry - 4.0) + 2.0 + ry / 2.0;
        let cz = rng.next_f64() * (16.0 - rz - 2.0) + 1.0 + rz / 2.0;
        for lx in 1..15usize {
            for lz in 1..15usize {
                for ly in 1..7usize {
                    let dx = (lx as f64 - cx) / (rx / 2.0);
                    let dy = (ly as f64 - cy) / (ry / 2.0);
                    let dz = (lz as f64 - cz) / (rz / 2.0);
                    if dx * dx + dy * dy + dz * dz < 1.0 {
                        grid[idx(lx, ly, lz)] = true;
                    }
                }
            }
        }
    }

    let air_id = air_runtime_id();
    let air = BlockRuntimeId(air_id);
    let ox = ax - 8;
    let oz = az - 8;

    // 检查是否侵入结构保护掩码或水域外溢悬空
    for lx in 0..16usize {
        for lz in 0..16usize {
            for ly in 0..8usize {
                let is_inside = grid[idx(lx, ly, lz)];
                if is_inside && occupancy_masks.iter().any(|m| m.contains(ox + lx as i32, origin_y + ly as i32, oz + lz as i32)) {
                    return Ok(());
                }
                let boundary = !is_inside
                    && ((lx < 15 && grid[idx(lx + 1, ly, lz)])
                        || (lx > 0 && grid[idx(lx - 1, ly, lz)])
                        || (lz < 15 && grid[idx(lx, ly, lz + 1)])
                        || (lz > 0 && grid[idx(lx, ly, lz - 1)])
                        || (ly < 7 && grid[idx(lx, ly + 1, lz)])
                        || (ly > 0 && grid[idx(lx, ly - 1, lz)]));
                if boundary {
                    let existing = view_block(view, ox + lx as i32, origin_y + ly as i32, oz + lz as i32)?;
                    if ly >= 4 && is_liquid_like(existing) {
                        return Ok(());
                    }
                    if ly < 4 && existing == air_id {
                        return Ok(());
                    }
                }
            }
        }
    }

    for lx in 0..16usize {
        for lz in 0..16usize {
            for ly in 0..8usize {
                let wx = ox + lx as i32;
                let wy = origin_y + ly as i32;
                let wz = oz + lz as i32;
                if grid[idx(lx, ly, lz)] {
                    let block = if ly >= 4 { air } else { fluid };
                    out.push((wx, wy, wz, block));
                } else {
                    let near_fluid = ((lx < 15 && grid[idx(lx + 1, ly, lz)])
                        || (lx > 0 && grid[idx(lx - 1, ly, lz)])
                        || (lz < 15 && grid[idx(lx, ly, lz + 1)])
                        || (lz > 0 && grid[idx(lx, ly, lz - 1)])
                        || (ly > 0 && grid[idx(lx, ly - 1, lz)]))
                        && ly < 4;
                    if near_fluid && view_block(view, wx, wy, wz)? != air_id {
                        out.push((wx, wy, wz, barrier));
                    }
                }
            }
        }
    }
    Ok(())
}

/// 原版 `SpringFeature`（峭壁水泉/岩浆泉：四面石壁中有 3 面实体且上方实体，至少一侧面向洞穴空气）。
pub fn place_spring(
    fluid: BlockRuntimeId,
    wx: i32,
    wy: i32,
    wz: i32,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let stone = blk("minecraft:stone").0;
    let deepslate = blk("minecraft:deepslate").0;
    let netherrack = blk("minecraft:netherrack").0;
    let is_rock = |id: u32| id == stone || id == deepslate || id == netherrack;

    if !is_rock(view_block(view, wx, wy, wz)?) && view_block(view, wx, wy, wz)? != air {
        return Ok(());
    }
    if !is_rock(view_block(view, wx, wy + 1, wz)?) {
        return Ok(());
    }
    let below = view_block(view, wx, wy - 1, wz)?;
    if below != air && !is_rock(below) {
        return Ok(());
    }

    let mut rock_sides = 0;
    let mut air_sides = 0;
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let nb = view_block(view, wx + dx, wy, wz + dz)?;
        if is_rock(nb) {
            rock_sides += 1;
        } else if nb == air {
            air_sides += 1;
        }
    }
    if rock_sides == 3 && air_sides == 1 {
        out.push((wx, wy, wz, fluid));
    }
    Ok(())
}

/// 原版 `GeodeFeature` 紫水晶晶洞（空腔 + 紫水晶芽母岩 + 方解石内壳 + 平滑玄武岩外壳）。
pub fn place_geode(
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    if view_block(view, ax, ay, az)? == air_runtime_id() {
        return Ok(());
    }
    let radius = 4 + rng.next_i32_bound(2);
    let r_f = radius as f64;
    let basalt = blk("minecraft:smooth_basalt");
    let calcite = blk("minecraft:calcite");
    let amethyst = blk("minecraft:amethyst_block");
    let budding = blk("minecraft:budding_amethyst");
    let air = BlockRuntimeId(air_runtime_id());

    let crack_dx = rng.next_i32_bound(3) - 1;
    let crack_dz = if crack_dx == 0 { 1 } else { 0 };

    for dx in -radius..=radius {
        for dy in -radius..=radius {
            for dz in -radius..=radius {
                let d2 = (dx * dx + dy * dy + dz * dz) as f64;
                let dist = d2.sqrt();
                let wx = ax + dx;
                let wy = ay + dy;
                let wz = az + dz;
                if dist <= r_f - 2.3 {
                    // 晶洞裂口或内部留空
                    out.push((wx, wy, wz, air));
                } else if dist <= r_f - 1.3 {
                    if dx * crack_dx + dz * crack_dz > radius - 2 && dy > -1 {
                        out.push((wx, wy, wz, air));
                    } else {
                        let block = if rng.next_f32() < 0.12 { budding } else { amethyst };
                        out.push((wx, wy, wz, block));
                    }
                } else if dist <= r_f - 0.4 {
                    out.push((wx, wy, wz, calcite));
                } else if dist <= r_f + 0.35 {
                    out.push((wx, wy, wz, basalt));
                }
            }
        }
    }
    Ok(())
}

/// `DripstoneClusterFeature`：溶洞钟乳石柱与滴水石块底座。
pub fn place_dripstone_cluster(
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let dripstone = blk("minecraft:dripstone_block");
    let pointed = blk("minecraft:pointed_dripstone");
    let r = 2 + rng.next_i32_bound(3);

    for dx in -r..=r {
        for dz in -r..=r {
            if dx * dx + dz * dz > r * r {
                continue;
            }
            let wx = ax + dx;
            let wz = az + dz;
            // 向上寻找洞顶
            let mut ceil_y = None;
            for dy in 1..=14 {
                if view_block(view, wx, ay + dy, wz)? != air {
                    ceil_y = Some(ay + dy);
                    break;
                }
            }
            if let Some(cy) = ceil_y {
                out.push((wx, cy, wz, dripstone));
                let len = 1 + rng.next_i32_bound(4);
                for k in 1..=len {
                    if view_block(view, wx, cy - k, wz)? != air {
                        break;
                    }
                    out.push((wx, cy - k, wz, pointed));
                }
            }
            // 向下寻找洞底
            let mut floor_y = None;
            for dy in 0..=10 {
                if view_block(view, wx, ay - dy, wz)? != air {
                    floor_y = Some(ay - dy);
                    break;
                }
            }
            if let Some(fy) = floor_y {
                out.push((wx, fy, wz, dripstone));
                let len = 1 + rng.next_i32_bound(3);
                for k in 1..=len {
                    if view_block(view, wx, fy + k, wz)? != air {
                        break;
                    }
                    out.push((wx, fy + k, wz, pointed));
                }
            }
        }
    }
    Ok(())
}

/// 原版 `IceSpikeFeature` 冰刺：锥形浮冰柱拔地而起，高塔随机拔高。
pub fn place_ice_spike(
    ax: i32,
    mut ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let snow = blk("minecraft:snow_block").0;
    while ay > 2 && view_block(view, ax, ay, az)? == air {
        ay -= 1;
    }
    let ground = view_block(view, ax, ay, az)?;
    if ground != snow && !is_soil_block(ground) && ground != blk("minecraft:ice").0 {
        return Ok(());
    }
    ay += rng.next_i32_bound(4);
    let height = rng.next_i32_bound(4) + 7;
    let width = height / 4 + rng.next_i32_bound(2);
    let tall_boost = if width > 1 && rng.next_i32_bound(60) == 0 {
        10 + rng.next_i32_bound(20)
    } else {
        0
    };
    let packed_ice = blk("minecraft:packed_ice");

    let total_h = height + tall_boost;
    for dy in 0..total_h {
        let f = (1.0 - f32::from(dy as i16) / f32::from(total_h.max(1) as i16)) * f32::from(width.max(1) as i16);
        let r = f.ceil() as i32;
        for dx in -r..=r {
            let fx = dx.abs() as f32 - 0.25;
            for dz in -r..=r {
                let fz = dz.abs() as f32 - 0.25;
                if (dx == 0 && dz == 0) || fx * fx + fz * fz <= f * f {
                    if (dx.abs() == r || dz.abs() == r) && rng.next_f32() > 0.75 {
                        continue;
                    }
                    let wy = ay + dy;
                    let cur = view_block(view, ax + dx, wy, az + dz)?;
                    if cur == air || is_soil_block(cur) || cur == snow || cur == blk("minecraft:ice").0 {
                        out.push((ax + dx, wy, az + dz, packed_ice));
                    }
                    if dy != 0 && r > 1 {
                        let wy_down = ay - dy;
                        let down = view_block(view, ax + dx, wy_down, az + dz)?;
                        if down == air || is_soil_block(down) || down == snow || down == blk("minecraft:ice").0 {
                            out.push((ax + dx, wy_down, az + dz, packed_ice));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// 下界玄武岩三角洲 `BasaltColumnsFeature` 垂直玄武岩柱。
pub fn place_basalt_columns(
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let basalt = blk("minecraft:basalt");
    let reach = 1 + rng.next_i32_bound(3);
    for dx in -reach..=reach {
        for dz in -reach..=reach {
            let wx = ax + dx;
            let wz = az + dz;
            if view_block(view, wx, ay, wz)? != air || view_block(view, wx, ay - 1, wz)? == air {
                continue;
            }
            let h = 1 + rng.next_i32_bound(5);
            for dy in 0..h {
                if view_block(view, wx, ay + dy, wz)? != air {
                    break;
                }
                out.push((wx, ay + dy, wz, basalt));
            }
        }
    }
    Ok(())
}

/// 原版 `GlowstoneFeature` 下界天花板垂悬荧石簇。
pub fn place_glowstone_cluster(
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let netherrack = blk("minecraft:netherrack").0;
    let basalt = blk("minecraft:basalt").0;
    let blackstone = blk("minecraft:blackstone").0;
    let glowstone = blk("minecraft:glowstone");

    if view_block(view, ax, ay, az)? != air {
        return Ok(());
    }
    let above = view_block(view, ax, ay + 1, az)?;
    if above != netherrack && above != basalt && above != blackstone {
        return Ok(());
    }
    out.push((ax, ay, az, glowstone));

    let mut placed_coords = vec![(ax, ay, az)];
    for _ in 0..120 {
        let px = ax + rng.next_i32_bound(8) - rng.next_i32_bound(8);
        let py = ay - rng.next_i32_bound(10);
        let pz = az + rng.next_i32_bound(8) - rng.next_i32_bound(8);
        if view_block(view, px, py, pz)? != air {
            continue;
        }
        let mut adj = 0;
        for &(ox, oy, oz) in &[
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            if placed_coords.contains(&(px + ox, py + oy, pz + oz)) {
                adj += 1;
            }
        }
        if adj == 1 {
            placed_coords.push((px, py, pz));
            out.push((px, py, pz, glowstone));
        }
    }
    Ok(())
}

/// 原版 `MonsterRoomFeature` 刷怪笼地牢（苔石地面 + 圆石墙壁 + 中央 `mob_spawner` + 1..=2 个战利品箱）。
pub fn place_monster_dungeon(
    ax: i32,
    ay: i32,
    az: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let air_id = air_runtime_id();
    let air = BlockRuntimeId(air_id);
    let hx = rng.next_i32_bound(2) + 2;
    let hz = rng.next_i32_bound(2) + 2;
    let min_x = ax - hx - 1;
    let max_x = ax + hx + 1;
    let min_z = az - hz - 1;
    let max_z = az + hz + 1;

    // 校验顶部/底部均处于地下岩层且侧边有少数洞穴开口（原版 1..=5 个洞口）
    let mut openings = 0;
    for dx in min_x..=max_x {
        for dy in (ay - 1)..=(ay + 4) {
            for dz in min_z..=max_z {
                let b = view_block(view, dx, dy, dz)?;
                if (dy == ay - 1 || dy == ay + 4) && b == air_id {
                    return Ok(());
                }
                if (dx == min_x || dx == max_x || dz == min_z || dz == max_z)
                    && dy == ay
                    && b == air_id
                    && view_block(view, dx, dy + 1, dz)? == air_id
                {
                    openings += 1;
                }
            }
        }
    }
    if !(1..=5).contains(&openings) {
        return Ok(());
    }

    let cobble = blk("minecraft:cobblestone");
    let mossy = blk("minecraft:mossy_cobblestone");
    let spawner = blk("minecraft:mob_spawner");
    let chest = blk("minecraft:chest");

    for dx in min_x..=max_x {
        for dz in min_z..=max_z {
            for dy in (ay - 1)..=(ay + 3) {
                let is_wall = dx == min_x || dx == max_x || dz == min_z || dz == max_z;
                if dy == ay - 1 {
                    let block = if rng.next_i32_bound(4) != 0 { mossy } else { cobble };
                    out.push((dx, dy, dz, block));
                } else if is_wall {
                    if view_block(view, dx, dy, dz)? != air_id {
                        out.push((dx, dy, dz, cobble));
                    }
                } else {
                    out.push((dx, dy, dz, air));
                }
            }
        }
    }

    out.push((ax, ay, az, spawner));
    out.push((ax - hx, ay, az, chest));
    if hx >= 3 {
        out.push((ax, ay, az + hz, chest));
    }
    Ok(())
}

/// 原版 `SnowAndFreezeFeature`（Layer 3 末尾 `TopLayerModification` 阶段：寒冷群系露水结冰 + 地表覆雪）。
pub fn apply_freeze_top_layer(
    cx: i32,
    cz: i32,
    view: &GenerationView,
    cold_biome_ids: &[u32],
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    let empty = HashMap::new();
    apply_freeze_top_layer_with_overrides(cx, cz, view, cold_biome_ids, &empty, out)
}

pub fn apply_freeze_top_layer_with_overrides(
    cx: i32,
    cz: i32,
    view: &GenerationView,
    cold_biome_ids: &[u32],
    surface_overrides: &HashMap<(i32, i32), (i32, BlockRuntimeId)>,
    out: &mut Vec<(i32, i32, i32, BlockRuntimeId)>,
) -> Result<(), WorldgenError> {
    if cold_biome_ids.is_empty() {
        return Ok(());
    }
    let water = blk("minecraft:water").0;
    let flowing_water = blk("minecraft:flowing_water").0;
    let ice = blk("minecraft:ice");
    let snow_layer = blk("minecraft:snow_layer");
    let packed_ice = blk("minecraft:packed_ice").0;
    let air = air_runtime_id();

    let base_x = cx * 16;
    let base_z = cz * 16;
    for lx in 0..16 {
        for lz in 0..16 {
            let wx = base_x + lx;
            let wz = base_z + lz;
            let base_top_y = view_surface(view, wx, wz)?;
            let (top_y, top_block) = match surface_overrides.get(&(wx, wz)) {
                Some(&(ov_y, ov_blk)) if ov_y >= base_top_y => (ov_y, ov_blk.0),
                _ => (base_top_y, view_block(view, wx, base_top_y, wz)?),
            };
            let biome = view_biome(view, wx, top_y, wz)?;
            if !cold_biome_ids.contains(&biome) {
                continue;
            }
            if top_block == water || top_block == flowing_water {
                out.push((wx, top_y, wz, ice));
            } else if top_block != air
                && top_block != ice.0
                && top_block != packed_ice
                && (top_y > base_top_y || view_block(view, wx, top_y + 1, wz)? == air)
            {
                out.push((wx, top_y + 1, wz, snow_layer));
            }
        }
    }
    Ok(())
}
