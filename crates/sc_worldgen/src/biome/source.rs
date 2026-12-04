//! 生物群系数据源与区块级生物群系高速缓存写入（支持 Overworld/Nether MultiNoise & End）。

use std::sync::Arc;

use sc_world::chunk::{Chunk, PalettedBiomeStorage, SUBCHUNK_SIZE};

use crate::biome::rtree::{BiomeTree, ResolvedBiome, TargetPoint};
use crate::biome::zoom::{
    obfuscate_seed, zoom_biome_quart_coord, zoom_biome_quart_coord_cached, VoronoiCornerCache,
};
use crate::config::DimensionKind;
use crate::density::{ChunkNoiseSampler, DensityPlan, DensityVolume, NodeId};
use crate::noise::SeededNoiseBank;
use crate::pipeline::scratch::ScratchBuffer;
use crate::schema::java_to_bedrock_map::{java_biome_to_bedrock, BiomeIdRegistry};
use crate::schema::noise_settings::NoiseSettingsSpec;

/// 生物群系查询路由节点索引缓存。
#[derive(Clone, Copy, Debug)]
pub struct ClimateRouterNodes {
    pub temperature: Option<NodeId>,
    pub humidity: Option<NodeId>,
    pub continents: Option<NodeId>,
    pub erosion: Option<NodeId>,
    pub depth: Option<NodeId>,
    pub ridges: Option<NodeId>,
}

impl ClimateRouterNodes {
    pub fn from_plan(plan: &DensityPlan) -> Self {
        Self {
            temperature: plan.slot("temperature"),
            humidity: plan.slot("vegetation"),
            continents: plan.slot("continents"),
            erosion: plan.slot("erosion"),
            depth: plan.slot("depth"),
            ridges: plan.slot("ridges"),
        }
    }
}

/// 统一生物群系生成器。
#[derive(Clone, Debug)]
pub enum CompiledBiomeSource {
    MultiNoise {
        tree: Arc<BiomeTree>,
        nodes: ClimateRouterNodes,
    },
    End {
        the_end_id: u32,
        end_highlands_id: u32,
        end_midlands_id: u32,
        small_end_islands_id: u32,
        end_barrens_id: u32,
        erosion_node: Option<NodeId>,
        java_names: Vec<String>,
        bedrock_ids: Vec<u32>,
    },
    Fixed {
        bedrock_id: u32,
        java_names: Vec<String>,
        bedrock_ids: Vec<u32>,
    },
}

impl CompiledBiomeSource {
    pub fn build(
        dimension: DimensionKind,
        _spec: &NoiseSettingsSpec,
        plan: &DensityPlan,
        registry: &BiomeIdRegistry,
        overworld_params: Option<&crate::schema::biome_parameters::MultiNoiseParameterListFile>,
        nether_params: Option<&crate::schema::biome_parameters::MultiNoiseParameterListFile>,
    ) -> Self {
        let nodes = ClimateRouterNodes::from_plan(plan);
        match dimension {
            DimensionKind::Overworld => {
                if let Some(list) = overworld_params {
                    if !list.biomes.is_empty() {
                        let tree = Arc::new(BiomeTree::build(&list.biomes, registry));
                        return Self::MultiNoise { tree, nodes };
                    }
                }
                let id = registry.resolve_id("minecraft:plains");
                Self::Fixed {
                    bedrock_id: id,
                    java_names: vec!["minecraft:plains".to_string()],
                    bedrock_ids: vec![id],
                }
            }
            DimensionKind::Nether => {
                if let Some(list) = nether_params {
                    if !list.biomes.is_empty() {
                        let tree = Arc::new(BiomeTree::build(&list.biomes, registry));
                        return Self::MultiNoise { tree, nodes };
                    }
                }
                let id = registry.resolve_id(java_biome_to_bedrock("minecraft:nether_wastes"));
                Self::Fixed {
                    bedrock_id: id,
                    java_names: vec!["minecraft:nether_wastes".to_string()],
                    bedrock_ids: vec![id],
                }
            }
            DimensionKind::End => {
                let id_main = registry.resolve_id("minecraft:the_end");
                let id_high = registry.resolve_id("minecraft:end_highlands");
                let id_mid = registry.resolve_id("minecraft:end_midlands");
                let id_small = registry.resolve_id("minecraft:small_end_islands");
                let id_barrens = registry.resolve_id("minecraft:end_barrens");
                Self::End {
                    the_end_id: id_main,
                    end_highlands_id: id_high,
                    end_midlands_id: id_mid,
                    small_end_islands_id: id_small,
                    end_barrens_id: id_barrens,
                    erosion_node: nodes.erosion,
                    java_names: vec![
                        "minecraft:the_end".to_string(),
                        "minecraft:end_highlands".to_string(),
                        "minecraft:end_midlands".to_string(),
                        "minecraft:small_end_islands".to_string(),
                        "minecraft:end_barrens".to_string(),
                    ],
                    bedrock_ids: vec![id_main, id_high, id_mid, id_small, id_barrens],
                }
            }
        }
    }

    pub fn biome_name_list(&self) -> &[String] {
        match self {
            Self::MultiNoise { tree, .. } => &tree.java_names,
            Self::End { java_names, .. } => java_names,
            Self::Fixed { java_names, .. } => java_names,
        }
    }

    fn sample_nodes_quart(
        nodes: &ClimateRouterNodes,
        sampler: &mut ChunkNoiseSampler<'_>,
        qx: i32,
        qy: i32,
        qz: i32,
    ) -> TargetPoint {
        let bx = qx << 2;
        let by = qy << 2;
        let bz = qz << 2;
        let sample_opt = |s: &mut ChunkNoiseSampler<'_>, n: Option<NodeId>| -> f32 {
            match n {
                Some(id) => s.sample_direct_f32(id, bx, by, bz),
                None => 0.0,
            }
        };
        let t = sample_opt(sampler, nodes.temperature);
        let h = sample_opt(sampler, nodes.humidity);
        let c = sample_opt(sampler, nodes.continents);
        let e = sample_opt(sampler, nodes.erosion);
        let d = sample_opt(sampler, nodes.depth);
        let w = sample_opt(sampler, nodes.ridges);
        TargetPoint::new(t, h, c, e, d, w)
    }

    /// 采样指定 Quart 坐标的 6D 量化气候点（供 `SpawnFinder` 复用）。
    pub fn sample_climate_quart(
        &self,
        sampler: &mut ChunkNoiseSampler<'_>,
        qx: i32,
        qy: i32,
        qz: i32,
    ) -> Option<TargetPoint> {
        match self {
            Self::MultiNoise { nodes, .. } => {
                Some(Self::sample_nodes_quart(nodes, sampler, qx, qy, qz))
            }
            _ => None,
        }
    }

    /// 按 Quart 生物群系坐标 `(qx, qy, qz)` 采样得到 [`ResolvedBiome`]。
    pub fn sample_quart(
        &self,
        sampler: &mut ChunkNoiseSampler<'_>,
        qx: i32,
        qy: i32,
        qz: i32,
        hint: &mut Option<usize>,
    ) -> ResolvedBiome {
        match self {
            Self::MultiNoise { tree, nodes } => {
                let pt = Self::sample_nodes_quart(nodes, sampler, qx, qy, qz);
                tree.search(&pt, hint)
            }
            Self::End {
                the_end_id,
                end_highlands_id,
                end_midlands_id,
                small_end_islands_id,
                end_barrens_id,
                erosion_node,
                ..
            } => {
                let chunk_x = qx >> 2;
                let chunk_z = qz >> 2;
                if i64::from(chunk_x) * i64::from(chunk_x) + i64::from(chunk_z) * i64::from(chunk_z)
                    <= 4096
                {
                    return ResolvedBiome {
                        dense_idx: 0,
                        bedrock_id: *the_end_id,
                    };
                }
                let bx = (chunk_x * 2 + 1) * 8;
                let bz = (chunk_z * 2 + 1) * 8;
                let erosion_val = match erosion_node {
                    Some(id) => sampler.sample_direct(*id, bx, 0, bz),
                    None => sampler
                        .noises
                        .end_islands
                        .sample_end_islands(bx, bz, false),
                };
                if erosion_val > 0.25 {
                    ResolvedBiome {
                        dense_idx: 1,
                        bedrock_id: *end_highlands_id,
                    }
                } else if erosion_val >= -0.0625 {
                    ResolvedBiome {
                        dense_idx: 2,
                        bedrock_id: *end_midlands_id,
                    }
                } else if erosion_val < -0.21875 {
                    ResolvedBiome {
                        dense_idx: 3,
                        bedrock_id: *small_end_islands_id,
                    }
                } else {
                    ResolvedBiome {
                        dense_idx: 4,
                        bedrock_id: *end_barrens_id,
                    }
                }
            }
            Self::Fixed { bedrock_id, .. } => ResolvedBiome {
                dense_idx: 0,
                bedrock_id: *bedrock_id,
            },
        }
    }
}

/// 单个区块的带 1-Quart 边界的生物群系切片缓存（支持地表规则列查 + Voronoi 写入）。
#[derive(Clone, Debug)]
pub struct ChunkBiomeCache {
    pub biome_seed: i64,
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub min_qy: i32,
    pub count_qy: usize,
    /// `[6 * 6 * count_qy]`：覆盖 `[chunk_qx - 1 ..= chunk_qx + 4]` 以支撑无额外查询的 Voronoi 放大。
    pub quarts: Vec<ResolvedBiome>,
}

impl ChunkBiomeCache {
    /// 填充一个区块高度范围内的全部 4×4×4 Quart 格点（带 ±1 Quart 边缘以兼容 BiomeZoomer）。
    pub fn generate(
        source: &CompiledBiomeSource,
        seed: i64,
        plan: &DensityPlan,
        noises: &SeededNoiseBank,
        scratch: &mut ScratchBuffer,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
    ) -> Self {
        let min_qy = min_y >> 2;
        let count_qy = (height >> 2).max(1) as usize;
        let base_qx = (chunk_x << 2) - 1;
        let base_qz = (chunk_z << 2) - 1;

        let mut quarts = vec![
            ResolvedBiome {
                dense_idx: 0,
                bedrock_id: 1,
            };
            6 * 6 * count_qy
        ];

        let mut sampler = ChunkNoiseSampler::new(plan, noises, scratch);
        match source {
            CompiledBiomeSource::Fixed { bedrock_id, .. } => {
                quarts.fill(ResolvedBiome {
                    dense_idx: 0,
                    bedrock_id: *bedrock_id,
                });
            }
            CompiledBiomeSource::End { .. } => {
                let cx0 = chunk_x - 1;
                let cz0 = chunk_z - 1;
                let mut cell = [[ResolvedBiome {
                    dense_idx: 0,
                    bedrock_id: 1,
                }; 3]; 3];
                let mut hint = None;
                for dx in 0..3i32 {
                    for dz in 0..3i32 {
                        let qx = (cx0 + dx) << 2;
                        let qz = (cz0 + dz) << 2;
                        cell[dx as usize][dz as usize] =
                            source.sample_quart(&mut sampler, qx, 0, qz, &mut hint);
                    }
                }
                for lx in 0..6usize {
                    let gx = ((base_qx + lx as i32) >> 2) - cx0;
                    for lz in 0..6usize {
                        let gz = ((base_qz + lz as i32) >> 2) - cz0;
                        let val = cell[gx as usize][gz as usize];
                        let base = (lx * 6 + lz) * count_qy;
                        quarts[base..base + count_qy].fill(val);
                    }
                }
            }
            CompiledBiomeSource::MultiNoise { tree, nodes } => {
                let vol = DensityVolume::new(
                    6,
                    count_qy,
                    6,
                    base_qx << 2,
                    min_qy << 2,
                    base_qz << 2,
                    4,
                    4,
                    4,
                );
                let len = vol.size();
                let mut t_buf = sampler.scratch.take_volume_buffer(len);
                let mut h_buf = sampler.scratch.take_volume_buffer(len);
                let mut c_buf = sampler.scratch.take_volume_buffer(len);
                let mut e_buf = sampler.scratch.take_volume_buffer(len);
                let mut d_buf = sampler.scratch.take_volume_buffer(len);
                let mut w_buf = sampler.scratch.take_volume_buffer(len);

                let mut sample_opt_vol = |n: Option<NodeId>, buf: &mut [f32]| match n {
                    Some(id) => sampler.sample_volume(id, buf, &vol, 4, 8),
                    None => buf.fill(0.0),
                };
                sample_opt_vol(nodes.temperature, &mut t_buf);
                sample_opt_vol(nodes.humidity, &mut h_buf);
                sample_opt_vol(nodes.continents, &mut c_buf);
                sample_opt_vol(nodes.erosion, &mut e_buf);
                sample_opt_vol(nodes.depth, &mut d_buf);
                sample_opt_vol(nodes.ridges, &mut w_buf);

                // Preserve PumpkinMC's exact `(section_y, lx, ly, lz)` traversal order so
                // `last_leaf_hint` tie-breaking matches Mojang/PumpkinMC bit-for-bit.
                let mut hint = None;
                let mut prev_coords = [i32::MIN; 6];
                let mut prev_biome = ResolvedBiome {
                    dense_idx: 0,
                    bedrock_id: 1,
                };
                for ly_block in (0..count_qy).step_by(4) {
                    let ly_end = (ly_block + 4).min(count_qy);
                    for lx in 1..5usize {
                        for ly in ly_block..ly_end {
                            for lz in 1..5usize {
                                let v_idx = vol.index_unchecked(lx, ly, lz);
                                let pt = TargetPoint::new(
                                    t_buf[v_idx],
                                    h_buf[v_idx],
                                    c_buf[v_idx],
                                    e_buf[v_idx],
                                    d_buf[v_idx],
                                    w_buf[v_idx],
                                );
                                let biome = if pt.coords == prev_coords {
                                    prev_biome
                                } else {
                                    let b = tree.search(&pt, &mut hint);
                                    prev_coords = pt.coords;
                                    prev_biome = b;
                                    b
                                };
                                quarts[(lx * 6 + lz) * count_qy + ly] = biome;
                            }
                        }
                    }
                }
                for lx in 0..6usize {
                    for lz in 0..6usize {
                        if (1..5).contains(&lx) && (1..5).contains(&lz) {
                            continue;
                        }
                        for ly in 0..count_qy {
                            let v_idx = vol.index_unchecked(lx, ly, lz);
                            let pt = TargetPoint::new(
                                t_buf[v_idx],
                                h_buf[v_idx],
                                c_buf[v_idx],
                                e_buf[v_idx],
                                d_buf[v_idx],
                                w_buf[v_idx],
                            );
                            let biome = if pt.coords == prev_coords {
                                prev_biome
                            } else {
                                let b = tree.search(&pt, &mut hint);
                                prev_coords = pt.coords;
                                prev_biome = b;
                                b
                            };
                            quarts[(lx * 6 + lz) * count_qy + ly] = biome;
                        }
                    }
                }

                sampler.scratch.return_volume_buffer(t_buf);
                sampler.scratch.return_volume_buffer(h_buf);
                sampler.scratch.return_volume_buffer(c_buf);
                sampler.scratch.return_volume_buffer(e_buf);
                sampler.scratch.return_volume_buffer(d_buf);
                sampler.scratch.return_volume_buffer(w_buf);
            }
        }

        Self {
            biome_seed: obfuscate_seed(seed),
            chunk_x,
            chunk_z,
            min_qy,
            count_qy,
            quarts,
        }
    }

    /// 快速读取内部 Quart 格点（无 Voronoi 抖动）。
    #[inline]
    pub fn quart_at(&self, world_qx: i32, world_qy: i32, world_qz: i32) -> ResolvedBiome {
        let base_qx = (self.chunk_x << 2) - 1;
        let base_qz = (self.chunk_z << 2) - 1;
        let lx = (world_qx - base_qx).clamp(0, 5) as usize;
        let lz = (world_qz - base_qz).clamp(0, 5) as usize;
        let ly = (world_qy - self.min_qy).clamp(0, self.count_qy as i32 - 1) as usize;
        self.quarts[(lx * 6 + lz) * self.count_qy + ly]
    }

    /// 若 `(wx, world_y, wz)` 对应的 8 个 Voronoi Quart 角点同属一个生物群系，直接返回该群系而无需执行 LCG 抖动。
    #[inline(always)]
    fn uniform_voronoi_biome(&self, wx: i32, world_y: i32, wz: i32) -> Option<ResolvedBiome> {
        let qx = (wx - 2) >> 2;
        let qy = (world_y - 2) >> 2;
        let qz = (wz - 2) >> 2;
        let base_qx = (self.chunk_x << 2) - 1;
        let base_qz = (self.chunk_z << 2) - 1;
        let max_qy = self.count_qy as i32 - 1;
        let lx0 = (qx - base_qx).clamp(0, 5) as usize;
        let lx1 = (qx + 1 - base_qx).clamp(0, 5) as usize;
        let lz0 = (qz - base_qz).clamp(0, 5) as usize;
        let lz1 = (qz + 1 - base_qz).clamp(0, 5) as usize;
        let ly0 = (qy - self.min_qy).clamp(0, max_qy) as usize;
        let ly1 = (qy + 1 - self.min_qy).clamp(0, max_qy) as usize;
        let c = self.count_qy;
        let i00 = (lx0 * 6 + lz0) * c;
        let i01 = (lx0 * 6 + lz1) * c;
        let i10 = (lx1 * 6 + lz0) * c;
        let i11 = (lx1 * 6 + lz1) * c;
        let b0 = self.quarts[i00 + ly0];
        if b0 == self.quarts[i00 + ly1]
            && b0 == self.quarts[i01 + ly0]
            && b0 == self.quarts[i01 + ly1]
            && b0 == self.quarts[i10 + ly0]
            && b0 == self.quarts[i10 + ly1]
            && b0 == self.quarts[i11 + ly0]
            && b0 == self.quarts[i11 + ly1]
        {
            Some(b0)
        } else {
            None
        }
    }

    /// 方块精度 Voronoi 采样得到确定性群系（供 SurfaceRule & Chunk::biomes 共用）。
    #[inline]
    pub fn biome_at_block(&self, local_x: u8, world_y: i32, local_z: u8) -> ResolvedBiome {
        let wx = (self.chunk_x << 4) + i32::from(local_x);
        let wz = (self.chunk_z << 4) + i32::from(local_z);
        if let Some(uniform) = self.uniform_voronoi_biome(wx, world_y, wz) {
            return uniform;
        }
        let (qx, qy, qz) = zoom_biome_quart_coord(self.biome_seed, wx, world_y, wz);
        self.quart_at(qx, qy, qz)
    }

    /// 复用列角点缓存的 Voronoi 生物群系查询（热路径加速）。
    #[inline]
    pub fn biome_at_block_cached(
        &self,
        cache: &mut VoronoiCornerCache,
        local_x: u8,
        world_y: i32,
        local_z: u8,
    ) -> ResolvedBiome {
        let wx = (self.chunk_x << 4) + i32::from(local_x);
        let wz = (self.chunk_z << 4) + i32::from(local_z);
        if let Some(uniform) = self.uniform_voronoi_biome(wx, world_y, wz) {
            return uniform;
        }
        let (qx, qy, qz) = zoom_biome_quart_coord_cached(cache, self.biome_seed, wx, world_y, wz);
        self.quart_at(qx, qy, qz)
    }

    /// 把本区块所有子区块生物群系高效地打包写入 [`Chunk::biomes`]。
    pub fn write_to_chunk(&self, chunk: &mut Chunk) {
        let section_cnt = chunk.subchunk_count();
        chunk.biomes = Vec::with_capacity(section_cnt);
        let mut indices = vec![0u16; 4096];
        let mut voronoi_cache = VoronoiCornerCache::new();

        for sec in 0..section_cnt {
            let sec_min_y = chunk.min_y + (sec as i32) * SUBCHUNK_SIZE;
            // 先扫描覆盖本段可能触及的全部 Quart 格是否单一值
            let qy_lo = (sec_min_y - 2) >> 2;
            let qy_hi = (sec_min_y + 15 + 2) >> 2;
            let first = self.quart_at(self.chunk_x << 2, qy_lo.max(self.min_qy), self.chunk_z << 2);
            let mut uniform = true;
            'check: for lx in 0..6usize {
                let qx = (self.chunk_x << 2) - 1 + lx as i32;
                for lz in 0..6usize {
                    let qz = (self.chunk_z << 2) - 1 + lz as i32;
                    for qy in qy_lo..=qy_hi {
                        if self.quart_at(qx, qy, qz).bedrock_id != first.bedrock_id {
                            uniform = false;
                            break 'check;
                        }
                    }
                }
            }

            if uniform {
                chunk.biomes.push(PalettedBiomeStorage::single(first.bedrock_id));
                continue;
            }

            let mut palette: Vec<u32> = Vec::with_capacity(8);
            for lx in 0..16u8 {
                let x_off = usize::from(lx) << 8;
                for lz in 0..16u8 {
                    let xz_off = x_off | (usize::from(lz) << 4);
                    for ly in 0..16u8 {
                        let wy = sec_min_y + i32::from(ly);
                        let bid = self.biome_at_block_cached(&mut voronoi_cache, lx, wy, lz).bedrock_id;
                        let pal_idx = if let Some(pos) = palette.iter().position(|&p| p == bid) {
                            pos as u16
                        } else {
                            let idx = palette.len() as u16;
                            palette.push(bid);
                            idx
                        };
                        indices[xz_off | usize::from(ly)] = pal_idx;
                    }
                }
            }
            chunk
                .biomes
                .push(PalettedBiomeStorage::from_indices(palette, &indices));
        }
    }
}
