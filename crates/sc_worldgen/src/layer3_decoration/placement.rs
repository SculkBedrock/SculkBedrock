//! PumpkinMC / 原版 `PlacementModifier` 组合管道（`Count`, `InSquare`, `Heightmap`, `HeightRange`, `Rarity`, `Biome`, `WaterDepth`, `EnvScan`, `CountOnEveryLayer`）。

use sc_world::block_dictionary::{air_runtime_id, resolve_or_register_default};
use sc_world::chunk::ChunkPosition;
use sc_world::generation::error::GenerationContractError;
use sc_world::generation::view::GenerationView;

use crate::error::WorldgenError;
use crate::random::ChunkRandom;

#[derive(Clone, Copy, Debug)]
pub enum HeightDistribution {
    Uniform { min_y: i32, max_y: i32 },
    Trapezoid { min_y: i32, max_y: i32, plateau: i32 },
    BiasedToBottom { min_y: i32, max_y: i32 },
    VeryBiasedToBottom { min_y: i32, max_y: i32 },
}

impl HeightDistribution {
    pub fn sample(&self, rng: &mut ChunkRandom) -> i32 {
        match *self {
            Self::Uniform { min_y, max_y } => {
                if max_y <= min_y {
                    min_y
                } else {
                    min_y + rng.next_i32_bound(max_y - min_y + 1)
                }
            }
            Self::Trapezoid {
                min_y,
                max_y,
                plateau,
            } => {
                if max_y <= min_y {
                    return min_y;
                }
                let span = max_y - min_y;
                let plat = plateau.clamp(0, span);
                let tri = (span - plat) / 2;
                let range1 = span - tri + 1;
                let range2 = tri + 1;
                min_y
                    + rng.next_i32_bound(range1.max(1))
                    + rng.next_i32_bound(range2.max(1))
            }
            Self::BiasedToBottom { min_y, max_y } => {
                if max_y <= min_y {
                    return min_y;
                }
                let span = max_y - min_y + 1;
                let a = rng.next_i32_bound(span);
                let b = rng.next_i32_bound((a + 1).max(1));
                min_y + b
            }
            Self::VeryBiasedToBottom { min_y, max_y } => {
                if max_y <= min_y {
                    return min_y;
                }
                let span = max_y - min_y + 1;
                let a = rng.next_i32_bound(span);
                let b = rng.next_i32_bound((a + 1).max(1));
                let c = rng.next_i32_bound((b + 1).max(1));
                min_y + c
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum HeightmapKind {
    WorldSurface,
    MotionBlocking,
    OceanFloor,
}

#[derive(Clone, Debug)]
pub enum PlacementModifier {
    Count(i32),
    CountRange { min: i32, max: i32 },
    CountExtra {
        base: i32,
        extra_chance: f32,
        extra_count: i32,
    },
    RarityFilter(i32),
    InSquare,
    Heightmap(HeightmapKind),
    HeightRange(HeightDistribution),
    SurfaceWaterDepthMax(i32),
    RequireAirAndSolidBelow,
    CountOnEveryLayer(i32),
}

/// 通过有序修饰器列表展开起源区块内的所有合法候选 `(wx, wy, wz)` 坐标（严格检验 `GenerationView` 邻域依赖）。
pub fn evaluate_placements(
    modifiers: &[PlacementModifier],
    origin_x: i32,
    origin_z: i32,
    min_y: i32,
    max_y: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
) -> Result<Vec<(i32, i32, i32)>, WorldgenError> {
    let mut positions = Vec::with_capacity(64);
    let mut scratch = Vec::with_capacity(64);
    evaluate_placements_into(
        modifiers,
        origin_x,
        origin_z,
        min_y,
        max_y,
        rng,
        view,
        &mut positions,
        &mut scratch,
    )?;
    Ok(positions)
}

/// 复用调用方缓冲区的零额外堆分配版本 [`evaluate_placements`]。
#[allow(clippy::too_many_arguments)]
pub fn evaluate_placements_into(
    modifiers: &[PlacementModifier],
    origin_x: i32,
    origin_z: i32,
    min_y: i32,
    max_y: i32,
    rng: &mut ChunkRandom,
    view: &GenerationView,
    positions: &mut Vec<(i32, i32, i32)>,
    next: &mut Vec<(i32, i32, i32)>,
) -> Result<(), WorldgenError> {
    let air = air_runtime_id();
    let water = resolve_or_register_default("minecraft:water");
    let flowing_water = resolve_or_register_default("minecraft:flowing_water");
    positions.clear();
    positions.push((origin_x * 16, 0, origin_z * 16));

    for m in modifiers {
        next.clear();
        match m {
            PlacementModifier::Count(c) => {
                for &(x, y, z) in positions.iter() {
                    for _ in 0..(*c).max(0) {
                        next.push((x, y, z));
                    }
                }
            }
            PlacementModifier::CountRange { min, max } => {
                let lo = (*min).min(*max);
                let span = ((*max - lo) + 1).max(1);
                for &(x, y, z) in positions.iter() {
                    let c = (lo + rng.next_i32_bound(span)).max(0);
                    for _ in 0..c {
                        next.push((x, y, z));
                    }
                }
            }
            PlacementModifier::CountExtra {
                base,
                extra_chance,
                extra_count,
            } => {
                for &(x, y, z) in positions.iter() {
                    let total = *base + if rng.next_f32() < *extra_chance { *extra_count } else { 0 };
                    for _ in 0..total.max(0) {
                        next.push((x, y, z));
                    }
                }
            }
            PlacementModifier::RarityFilter(chance) => {
                let c = (*chance).max(1);
                for &(x, y, z) in positions.iter() {
                    if rng.next_i32_bound(c) == 0 {
                        next.push((x, y, z));
                    }
                }
            }
            PlacementModifier::InSquare => {
                for &(x, y, z) in positions.iter() {
                    let dx = rng.next_i32_bound(16);
                    let dz = rng.next_i32_bound(16);
                    next.push((x + dx, y, z + dz));
                }
            }
            PlacementModifier::Heightmap(kind) => {
                for &(x, _y, z) in positions.iter() {
                    let surface = view_surface(view, x, z)?;
                    let h = match kind {
                        HeightmapKind::WorldSurface | HeightmapKind::MotionBlocking => surface + 1,
                        HeightmapKind::OceanFloor => {
                            view_ocean_floor_inner(view, x, z, min_y, air, water, flowing_water)? + 1
                        }
                    };
                    if h >= min_y && h <= max_y {
                        next.push((x, h, z));
                    }
                }
            }
            PlacementModifier::HeightRange(dist) => {
                for &(x, _y, z) in positions.iter() {
                    let h = dist.sample(rng).clamp(min_y, max_y);
                    next.push((x, h, z));
                }
            }
            PlacementModifier::SurfaceWaterDepthMax(max_depth) => {
                for &(x, y, z) in positions.iter() {
                    let world_top = view_surface(view, x, z)? + 1;
                    let ocean_floor =
                        view_ocean_floor_inner(view, x, z, min_y, air, water, flowing_water)? + 1;
                    if world_top - ocean_floor <= *max_depth {
                        next.push((x, y, z));
                    }
                }
            }
            PlacementModifier::RequireAirAndSolidBelow => {
                for &(x, y, z) in positions.iter() {
                    if y <= min_y || y > max_y {
                        continue;
                    }
                    let cur = view_block(view, x, y, z)?;
                    let below = view_block(view, x, y - 1, z)?;
                    if cur == air && below != air {
                        next.push((x, y, z));
                    }
                }
            }
            PlacementModifier::CountOnEveryLayer(count) => {
                for &(x, _y, z) in positions.iter() {
                    let top = view_surface(view, x, z)?;
                    let mut placed = 0;
                    for y in (min_y + 2..=top.min(max_y)).rev() {
                        if placed >= *count {
                            break;
                        }
                        let cur = view_block(view, x, y, z)?;
                        let below = view_block(view, x, y - 1, z)?;
                        if cur == air && below != air {
                            next.push((x, y, z));
                            placed += 1;
                        }
                    }
                }
            }
        }
        std::mem::swap(positions, next);
        if positions.is_empty() {
            break;
        }
    }

    Ok(())
}

#[inline]
pub fn view_surface(view: &GenerationView, wx: i32, wz: i32) -> Result<i32, WorldgenError> {
    view.surface_height_at(wx, wz).map_err(map_view_err)
}

#[inline]
fn view_ocean_floor_inner(
    view: &GenerationView,
    wx: i32,
    wz: i32,
    min_y: i32,
    air: u32,
    water: u32,
    flowing_water: u32,
) -> Result<i32, WorldgenError> {
    let mut cur = view_surface(view, wx, wz)?;
    while cur > min_y {
        let b = view_block(view, wx, cur, wz)?;
        if b != air && b != water && b != flowing_water {
            break;
        }
        cur -= 1;
    }
    Ok(cur)
}

/// 返回 `(wx, wz)` 忽略空气与水体后的最高固态海床/河床表面 Y（与 PumpkinMC `OCEAN_FLOOR` 对齐）。
#[inline]
pub fn view_ocean_floor(
    view: &GenerationView,
    wx: i32,
    wz: i32,
    min_y: i32,
) -> Result<i32, WorldgenError> {
    let air = air_runtime_id();
    let water = resolve_or_register_default("minecraft:water");
    let flowing_water = resolve_or_register_default("minecraft:flowing_water");
    view_ocean_floor_inner(view, wx, wz, min_y, air, water, flowing_water)
}

#[inline]
pub fn view_block(view: &GenerationView, wx: i32, wy: i32, wz: i32) -> Result<u32, WorldgenError> {
    view.block_at(wx, wy, wz)
        .map(|b| b.0)
        .map_err(map_view_err)
}

#[inline]
pub fn view_biome(view: &GenerationView, wx: i32, wy: i32, wz: i32) -> Result<u32, WorldgenError> {
    view.biome_at(wx, wy, wz).map_err(map_view_err)
}

#[inline]
fn map_view_err(err: GenerationContractError) -> WorldgenError {
    match err {
        GenerationContractError::MissingDependency {
            chunk_x, chunk_z, ..
        } => WorldgenError::MissingDependency {
            stage: "decoration",
            chunk: ChunkPosition::new(chunk_x, chunk_z),
        },
        other => WorldgenError::ExtentViolation(other),
    }
}
