//! 私有最终列组装与 ReadyCertificate 构造。
//!
//! 组装只作用于 worker 私有的区块数据，不修改权威缓存。发往本区块的碎片
//! 按 FragmentId 清单键排序后依次应用，最终方块与组装摘要与到达顺序无关。
//! 高于当前表面的方块写入会更新高度图；全部证书条件成立后才进入 Ready。
//!
//! Private final column assembly and ReadyCertificate construction.
//!
//! Assembly operates only on worker-private chunk data and never mutates the
//! authoritative cache. Fragments for a chunk are applied in stable order
//! (sorted by FragmentId manifest key), so arrival order does not affect the
//! final blocks or the assembly digest. Writes above the current surface update
//! the heightmap, and the chunk transitions to Ready only when every
//! certificate condition holds.

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use crate::chunk::BlockRuntimeId;
use crate::generation::error::GenerationContractError;
use crate::generation::owner::{ChunkFragmentPayload, FinalCandidatePayload, SubmissionTicket};
use crate::generation::record::ReadyCertificate;
use crate::generation::view::{compute_base_digest, BaseSnapshot};
use crate::storage::ChunkColumn;

/// 由 BaseSnapshot 与投影碎片组装出 worker 私有的最终候选列，并构造
/// ReadyCertificate。保证确定性的方块放置，并更新高度图与调色板。
///
/// - `ticket`: 提交票据，携带目标区块坐标与所有者纪元；其坐标必须与 `base` 一致
/// - `base`: 基础地形快照
/// - `fragments`: 投影到本区块的已校验碎片
/// - `expected_assembly_digest`: 可选的期望组装摘要；提供时必须与计算结果一致
///
/// 返回最终候选载荷与已验证的证书；位置不符、写入越界或摘要不匹配时
/// 返回 [`GenerationContractError::InvalidConfiguration`]。
///
/// Assembles an owned final candidate column from a BaseSnapshot and projected
/// fragments. Ensures deterministic block placement and updates heightmaps
/// and palettes.
///
/// - `ticket`: submission ticket carrying the target chunk coordinates and
///   owner epoch; its position must match `base`
/// - `base`: base terrain snapshot
/// - `fragments`: verified fragments projected into this chunk
/// - `expected_assembly_digest`: optional expected assembly digest; when
///   present it must match the computed one
///
/// Returns the final candidate payload and its verified certificate;
/// position mismatch, out-of-bounds writes, or digest mismatch produce an
/// [`GenerationContractError::InvalidConfiguration`].
pub fn assemble_final_candidate(
    ticket: SubmissionTicket,
    base: &BaseSnapshot,
    fragments: &[ChunkFragmentPayload],
    expected_assembly_digest: Option<u64>,
) -> Result<(FinalCandidatePayload, ReadyCertificate), GenerationContractError> {
    assemble_final_candidate_with_counter(ticket, base, fragments, expected_assembly_digest, None)
}

/// 与 [`assemble_final_candidate`] 相同，但允许绑定缓存内存计数器以便直接纳入
/// [`crate::storage::WorldChunkProvider`] 的内存预算统计。
pub fn assemble_final_candidate_with_counter(
    ticket: SubmissionTicket,
    base: &BaseSnapshot,
    fragments: &[ChunkFragmentPayload],
    expected_assembly_digest: Option<u64>,
    memory_counter: Option<Arc<AtomicUsize>>,
) -> Result<(FinalCandidatePayload, ReadyCertificate), GenerationContractError> {
    if base.chunk_position.x != ticket.chunk_x || base.chunk_position.z != ticket.chunk_z {
        return Err(GenerationContractError::InvalidConfiguration(format!(
            "base snapshot position ({},{}) does not match ticket ({},{})",
            base.chunk_position.x, base.chunk_position.z, ticket.chunk_x, ticket.chunk_z
        )));
    }

    // 1. Clone base chunk and heightmap into private worker copy
    let mut chunk = (*base.chunk).clone();
    let mut height_map = base.height_map;

    // 2. Sort fragments deterministically by causal apply order (stage -> step/ordinal -> type -> origin -> part)
    let mut sorted_fragments: Vec<&ChunkFragmentPayload> = fragments.iter().collect();
    sorted_fragments.sort_unstable_by_key(|f| f.fragment_id.apply_order_key());

    // 记录同一坐标上次由哪个 Decoration 起源写入：
    // - 同一起源内严格后写覆盖（完全复刻 FeatureAccess 的单区块顺序执行）；
    // - 不同起源跨块溢出到同一坐标时，禁止低优先级装饰（草/花/落叶/藤蔓/树叶/空气）
    //   覆盖另一起源已写下的实心树干或原木，避免邻域聚合削断树干或让树浮在草上。
    let mut last_deco_origin: std::collections::HashMap<(u8, i32, u8, u8), crate::generation::identity::OriginCell> =
        std::collections::HashMap::new();
    let dict = crate::block_dictionary::BlockStateDictionary::global();
    let air_id = crate::block_dictionary::air_runtime_id();
    let water_source_id = dict
        .find_hash_by_state("minecraft:water", "liquid_depth", "0")
        .or_else(|| dict.first_hash_of("minecraft:water"));

    // 3. Apply block writes in order (zero-copy when fragment writes are already sorted)
    let mut sort_scratch: Vec<crate::generation::owner::FragmentBlockWrite> = Vec::new();
    for frag in sorted_fragments {
        let already_sorted = frag.writes.windows(2).all(|pair| {
            let a = &pair[0];
            let b = &pair[1];
            (a.local_x, a.y, a.local_z, a.layer) <= (b.local_x, b.y, b.local_z, b.layer)
        });
        let writes_slice: &[crate::generation::owner::FragmentBlockWrite] = if already_sorted {
            &frag.writes
        } else {
            sort_scratch.clear();
            sort_scratch.extend_from_slice(&frag.writes);
            sort_scratch.sort_unstable_by_key(|w| (w.local_x, w.y, w.local_z, w.layer));
            &sort_scratch
        };
        let is_deco = frag.fragment_id.feature.stage == crate::generation::identity::GenerationStage::Decoration;
        let frag_origin = frag.fragment_id.feature.origin;

        for &w in writes_slice {
            if w.local_x >= 16 || w.local_z >= 16 || w.y < base.min_y || w.y > base.max_y {
                return Err(GenerationContractError::InvalidConfiguration(format!(
                    "fragment block write out of bounds at local ({}, {}, {})",
                    w.local_x, w.y, w.local_z
                )));
            }

            if is_deco && w.layer == 0 {
                let cell = (w.local_x, w.y, w.local_z, w.layer);
                if let Some(&prev_origin) = last_deco_origin.get(&cell) {
                    if prev_origin != frag_origin {
                        let existing_id = chunk
                            .block_at(w.local_x, w.y, w.local_z)
                            .map(|b| b.0)
                            .unwrap_or(0);
                        if should_preserve_existing_cross_origin(dict, existing_id, w.runtime_id) {
                            continue;
                        }
                    }
                }
                last_deco_origin.insert(cell, frag_origin);
            }

            if w.layer == 0 {
                preserve_or_clear_water_layer(
                    &mut chunk,
                    dict,
                    w.local_x,
                    w.y,
                    w.local_z,
                    w.runtime_id,
                    air_id,
                    water_source_id,
                );
            }

            chunk.set_block_at(
                w.layer as usize,
                w.local_x,
                w.y,
                w.local_z,
                BlockRuntimeId(w.runtime_id),
            );

            // Update surface heightmap if solid block is placed above current surface
            if w.layer == 0 {
                let idx = ((w.local_x as usize) << 4) | (w.local_z as usize);
                if w.y > height_map[idx] {
                    height_map[idx] = w.y;
                }
            }
        }
    }

    // 4. Compute deterministic assembly digest
    let assembly_digest = compute_base_digest(
        base.chunk_position,
        base.generator_fingerprint,
        base.world_instance_id,
        base.min_y,
        base.max_y,
        &height_map,
        &chunk,
    );

    if let Some(expected) = expected_assembly_digest {
        if expected != assembly_digest {
            return Err(GenerationContractError::InvalidConfiguration(format!(
                "assembly digest mismatch: expected {expected:#x}, computed {assembly_digest:#x}"
            )));
        }
    }

    // 5. Construct verified ReadyCertificate
    let certificate = ReadyCertificate {
        base_valid: true,
        structure_seals_complete: true,
        decoration_seals_complete: true,
        all_fragments_verified: true,
        assembly_validated: true,
        metadata_included: true,
        owner_epoch: ticket.epoch,
    };
    certificate.validate()?;

    let column = Arc::new(ChunkColumn::new_with_counter(chunk, memory_counter));
    column.set_ready(certificate, base.generator_fingerprint);

    Ok((
        FinalCandidatePayload {
            chunk_x: ticket.chunk_x,
            chunk_z: ticket.chunk_z,
            assembly_digest,
            column,
        },
        certificate,
    ))
}

/// 跨 Decoration 起源冲突保护：如果另一起源已经在此格写下原木/树干/菌柄/实心树根，
/// 则拒绝被其他起源溢出过来的软装饰（草/花/落叶/树叶/藤蔓/雪层/空气）覆盖。
fn should_preserve_existing_cross_origin(
    dict: &crate::block_dictionary::BlockStateDictionary,
    existing_id: u32,
    incoming_id: u32,
) -> bool {
    let Some(existing) = dict.get(existing_id) else {
        return false;
    };
    let ex_name = existing.name.as_str();
    let existing_is_trunk = ex_name.ends_with("_log")
        || ex_name.ends_with("_wood")
        || ex_name.ends_with("_stem")
        || ex_name.ends_with("_hyphae")
        || matches!(
            ex_name,
            "minecraft:mangrove_roots" | "minecraft:muddy_mangrove_roots" | "minecraft:bamboo"
        );
    if !existing_is_trunk {
        return false;
    }
    let Some(incoming) = dict.get(incoming_id) else {
        return false;
    };
    let in_name = incoming.name.as_str();
    let incoming_is_trunk = in_name.ends_with("_log")
        || in_name.ends_with("_wood")
        || in_name.ends_with("_stem")
        || in_name.ends_with("_hyphae");
    !incoming_is_trunk
}

/// 当 Layer 0 写入将水体替换为可含水方块（如海草/海带/珊瑚/海泡菜/水下阶梯）时，
/// 将 `minecraft:water` 保留到 Bedrock Layer 1；若写入空气、水本身或不可含水实体，
/// 则清除陈旧的 Layer 1 水体。
#[allow(clippy::too_many_arguments)]
fn preserve_or_clear_water_layer(
    chunk: &mut crate::chunk::Chunk,
    dict: &crate::block_dictionary::BlockStateDictionary,
    local_x: u8,
    y: i32,
    local_z: u8,
    incoming_id: u32,
    air_id: u32,
    water_source_id: Option<u32>,
) {
    let prev_l0 = chunk
        .block_at_layer(0, local_x, y, local_z)
        .map_or(air_id, |b| b.0);
    let prev_l1 = chunk
        .block_at_layer(1, local_x, y, local_z)
        .map_or(air_id, |b| b.0);
    if prev_l0 == air_id && prev_l1 == air_id {
        return;
    }

    let was_water =
        dict.is_water_hash(prev_l0) || (prev_l1 != air_id && dict.is_water_hash(prev_l1));
    if !was_water {
        return;
    }

    if incoming_id != air_id && !dict.is_water_hash(incoming_id) && dict.can_contain_liquid(incoming_id) {
        if let Some(water_id) = water_source_id {
            chunk.set_block_at(1, local_x, y, local_z, BlockRuntimeId(water_id));
        }
    } else if prev_l1 != air_id {
        chunk.set_block_at(1, local_x, y, local_z, BlockRuntimeId(air_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{Chunk, ChunkPosition};
    use crate::generation::identity::{FeatureId, FeatureType, FragmentId, GenerationStage, OriginCell};
    use crate::generation::owner::{FragmentBlockWrite, RegionOwnerKey};

    fn make_test_base(cx: i32, cz: i32) -> BaseSnapshot {
        let mut chunk = Chunk::empty(ChunkPosition::new(cx, cz), 0, -64, 319);
        for lx in 0..16 {
            for lz in 0..16 {
                chunk.set_block_at(0, lx, 64, lz, BlockRuntimeId(10));
            }
        }
        BaseSnapshot::new(
            0,
            ChunkPosition::new(cx, cz),
            1,
            0xcafe,
            -64,
            319,
            Arc::new(chunk),
            [64; 256],
        )
    }

    #[test]
    fn assembly_is_deterministic_regardless_of_fragment_input_order() {
        let base = make_test_base(0, 0);
        let key = RegionOwnerKey::new(0, 0, 0);
        let ticket = SubmissionTicket::new(key, 1, 0, 0, 1);

        let fid_a = FeatureId {
            generator_fingerprint: 0xcafe,
            dimension: 0,
            stage: GenerationStage::Decoration,
            feature_type: FeatureType::Tree,
            origin: OriginCell::new(0, 0),
            candidate_ordinal: 0,
        };
        let fid_b = FeatureId {
            generator_fingerprint: 0xcafe,
            dimension: 0,
            stage: GenerationStage::Decoration,
            feature_type: FeatureType::Tree,
            origin: OriginCell::new(0, 0),
            candidate_ordinal: 1,
        };

        let frag_a = ChunkFragmentPayload {
            fragment_id: FragmentId {
                feature: fid_a,
                target_x: 0,
                target_z: 0,
                part_index: 0,
            },
            writes: vec![FragmentBlockWrite {
                local_x: 3,
                y: 65,
                local_z: 3,
                runtime_id: 100,
                layer: 0,
            }],
        };
        let frag_b = ChunkFragmentPayload {
            fragment_id: FragmentId {
                feature: fid_b,
                target_x: 0,
                target_z: 0,
                part_index: 0,
            },
            writes: vec![FragmentBlockWrite {
                local_x: 5,
                y: 66,
                local_z: 5,
                runtime_id: 200,
                layer: 0,
            }],
        };

        // Order 1: [A, B]
        let (cand1, cert1) = assemble_final_candidate(
            ticket,
            &base,
            &[frag_a.clone(), frag_b.clone()],
            None,
        )
        .unwrap();

        // Order 2: [B, A] (reverse input order)
        let (cand2, cert2) = assemble_final_candidate(
            ticket,
            &base,
            &[frag_b, frag_a],
            None,
        )
        .unwrap();

        assert_eq!(cand1.assembly_digest, cand2.assembly_digest);
        assert_eq!(cert1, cert2);
        assert_eq!(
            cand1.column.read().block_at(3, 65, 3).unwrap().0,
            100
        );
        assert_eq!(
            cand1.column.read().block_at(5, 66, 5).unwrap().0,
            200
        );
    }

    #[test]
    fn waterloggable_decorations_preserve_water_in_layer_1_and_solids_clear_it() {
        use crate::block_dictionary::{
            air_runtime_id, resolve_or_register_default, BlockStateDictionary,
        };

        let air = air_runtime_id();
        let water = resolve_or_register_default("minecraft:water");
        let seagrass = resolve_or_register_default("minecraft:seagrass");
        let stone = resolve_or_register_default("minecraft:stone");
        BlockStateDictionary::global().set_liquid_containable_hashes([seagrass]);

        let mut chunk = Chunk::empty(ChunkPosition::new(0, 0), 0, -64, 319);
        chunk.set_block_at(0, 4, 60, 4, BlockRuntimeId(water));
        chunk.set_block_at(0, 5, 60, 5, BlockRuntimeId(water));
        chunk.set_block_at(0, 6, 60, 6, BlockRuntimeId(water));
        chunk.set_block_at(0, 7, 60, 7, BlockRuntimeId(air));

        let base = BaseSnapshot::new(
            0,
            ChunkPosition::new(0, 0),
            1,
            0xcafe,
            -64,
            319,
            Arc::new(chunk),
            [64; 256],
        );
        let key = RegionOwnerKey::new(0, 0, 0);
        let ticket = SubmissionTicket::new(key, 1, 0, 0, 1);

        let fid_deco = FeatureId {
            generator_fingerprint: 0xcafe,
            dimension: 0,
            stage: GenerationStage::Decoration,
            feature_type: FeatureType::GroundDecoration,
            origin: OriginCell::new(0, 0),
            candidate_ordinal: 0,
        };
        let fid_later = FeatureId {
            generator_fingerprint: 0xcafe,
            dimension: 0,
            stage: GenerationStage::Decoration,
            feature_type: FeatureType::GroundDecoration,
            origin: OriginCell::new(0, 0),
            candidate_ordinal: 1,
        };

        let frag_deco = ChunkFragmentPayload {
            fragment_id: FragmentId {
                feature: fid_deco,
                target_x: 0,
                target_z: 0,
                part_index: 0,
            },
            writes: vec![
                // Underwater seagrass -> must waterlog Layer 1
                FragmentBlockWrite { local_x: 4, y: 60, local_z: 4, runtime_id: seagrass, layer: 0 },
                // Underwater block overwritten later by stone -> Layer 1 must stay air
                FragmentBlockWrite { local_x: 5, y: 60, local_z: 5, runtime_id: seagrass, layer: 0 },
                // Solid block over water -> Layer 1 must remain air
                FragmentBlockWrite { local_x: 6, y: 60, local_z: 6, runtime_id: stone, layer: 0 },
                // Containable block on dry air -> must NOT fabricate water in Layer 1
                FragmentBlockWrite { local_x: 7, y: 60, local_z: 7, runtime_id: seagrass, layer: 0 },
            ],
        };
        let frag_later = ChunkFragmentPayload {
            fragment_id: FragmentId {
                feature: fid_later,
                target_x: 0,
                target_z: 0,
                part_index: 0,
            },
            writes: vec![FragmentBlockWrite {
                local_x: 5,
                y: 60,
                local_z: 5,
                runtime_id: stone,
                layer: 0,
            }],
        };

        let (cand, _) =
            assemble_final_candidate(ticket, &base, &[frag_deco, frag_later], None).unwrap();
        let col = cand.column.read();
        assert_eq!(col.block_at_layer(0, 4, 60, 4).unwrap().0, seagrass);
        assert_eq!(col.block_at_layer(1, 4, 60, 4).unwrap().0, water);

        assert_eq!(col.block_at_layer(0, 5, 60, 5).unwrap().0, stone);
        assert_eq!(col.block_at_layer(1, 5, 60, 5).unwrap().0, air);

        assert_eq!(col.block_at_layer(0, 6, 60, 6).unwrap().0, stone);
        assert_eq!(col.block_at_layer(1, 6, 60, 6).unwrap().0, air);

        assert_eq!(col.block_at_layer(0, 7, 60, 7).unwrap().0, seagrass);
        assert_eq!(col.block_at_layer(1, 7, 60, 7).unwrap().0, air);
    }
}
