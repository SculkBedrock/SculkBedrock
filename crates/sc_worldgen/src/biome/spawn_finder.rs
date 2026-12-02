//! 对齐原版 / PumpkinMC 的气候目标出生点搜索器（`SpawnFinder`）。
//!
//! Vanilla / PumpkinMC climate-target radial spawn finder: performs the two-pass
//! radial sweep (`radius <= 2048` step `512`, then `radius <= 512` step `32`)
//! against the zero-depth climate target intervals defined in `spawn_target`.

use crate::biome::rtree::QuantizedBox;
use crate::biome::source::CompiledBiomeSource;
use crate::biome::TargetPoint;
use crate::density::ChunkNoiseSampler;
use crate::schema::biome_parameters::ClimateHyperCube;

#[derive(Clone, Copy, Debug)]
struct SpawnCandidate {
    x: i32,
    z: i32,
    fitness: i128,
}

/// 在 `[-2048, 2048]` 气候网格内定位最符合 `spawn_target` 的出生点水平坐标 `(x, z)`。
pub fn find_spawn_xz(
    targets: &[ClimateHyperCube],
    biome_source: &CompiledBiomeSource,
    sampler: &mut ChunkNoiseSampler<'_>,
) -> Option<(i32, i32)> {
    if targets.is_empty() {
        return None;
    }
    if biome_source
        .sample_climate_quart(sampler, 0, 0, 0)
        .is_none()
    {
        return None;
    }

    let boxes: Vec<QuantizedBox> = targets.iter().map(QuantizedBox::from_cube).collect();
    let mut best = eval_candidate(&boxes, biome_source, sampler, 0, 0);
    radial_search(&boxes, biome_source, sampler, 2048.0, 512.0, &mut best);
    radial_search(&boxes, biome_source, sampler, 512.0, 32.0, &mut best);
    Some((best.x, best.z))
}

fn radial_search(
    boxes: &[QuantizedBox],
    biome_source: &CompiledBiomeSource,
    sampler: &mut ChunkNoiseSampler<'_>,
    max_radius: f32,
    radius_increment: f32,
    best: &mut SpawnCandidate,
) {
    let mut angle = 0.0_f32;
    let mut radius = radius_increment;
    let origin_x = best.x;
    let origin_z = best.z;

    while radius <= max_radius {
        let x = origin_x + (angle.sin() * radius) as i32;
        let z = origin_z + (angle.cos() * radius) as i32;
        let candidate = eval_candidate(boxes, biome_source, sampler, x, z);
        if candidate.fitness < best.fitness {
            *best = candidate;
        }
        angle += radius_increment / radius;
        if angle > std::f32::consts::PI * 2.0 {
            angle = 0.0;
            radius += radius_increment;
        }
    }
}

fn eval_candidate(
    boxes: &[QuantizedBox],
    biome_source: &CompiledBiomeSource,
    sampler: &mut ChunkNoiseSampler<'_>,
    block_x: i32,
    block_z: i32,
) -> SpawnCandidate {
    let qx = block_x >> 2;
    let qz = block_z >> 2;
    let sampled = biome_source
        .sample_climate_quart(sampler, qx, 0, qz)
        .unwrap_or(TargetPoint { coords: [0; 6] });
    let zero_depth = TargetPoint {
        coords: [
            sampled.coords[0],
            sampled.coords[1],
            sampled.coords[2],
            sampled.coords[3],
            0,
            sampled.coords[5],
        ],
    };

    let mut min_fitness = i128::MAX;
    for b in boxes {
        min_fitness = min_fitness.min(i128::from(b.distance_sq(&zero_depth)));
    }
    let dist_bias = i128::from(block_x) * i128::from(block_x)
        + i128::from(block_z) * i128::from(block_z);
    let fitness = min_fitness
        .saturating_mul(2048 * 2048)
        .saturating_add(dist_bias);
    SpawnCandidate {
        x: block_x,
        z: block_z,
        fitness,
    }
}
