//! 集成测试：依赖闭包、Seal 记账、确定性最终拼装与 `RegionOwner` 所有权发布（Phase 0 契约基准，Phase 3/4 接入真实 Structure/Decoration 求解器）。

use std::sync::Arc;

use sc_world::block_dictionary::air_runtime_id;
use sc_world::chunk::{BlockRuntimeId, Chunk, ChunkPosition};
use sc_world::generation::extent::builtin_registry;
use sc_world::generation::{
    BaseSnapshot, ChunkFragmentPayload, FeatureId, FeatureType, FragmentBlockWrite, FragmentId,
    GenerationControlState, GenerationStage, OriginCell, RegionOwner, RegionOwnerKey,
    RegionPublishEvent, SubmissionTicket, TargetChunkTracker, WorkerSubmission,
    DEFAULT_REGION_SIZE_CHUNKS,
};
use sc_world::leveldb::block_hash::block_state_hash;

fn make_test_base(cx: i32, cz: i32, surface_y: i32, fill_block: u32) -> Arc<BaseSnapshot> {
    let mut chunk = Chunk::empty(ChunkPosition::new(cx, cz), 0, -64, 319);
    for lx in 0..16 {
        for lz in 0..16 {
            chunk.set_block_at(
                0,
                lx,
                -64,
                lz,
                BlockRuntimeId(block_state_hash("minecraft:bedrock", None)),
            );
            for y in -63..=surface_y {
                chunk.set_block_at(0, lx, y, lz, BlockRuntimeId(fill_block));
            }
        }
    }
    Arc::new(BaseSnapshot::new(
        0,
        ChunkPosition::new(cx, cz),
        1,
        0xcafe_1234,
        -64,
        319,
        Arc::new(chunk),
        [surface_y; 256],
    ))
}

#[test]
fn three_layer_extent_tracker_assemble_and_region_owner_publish() {
    let stone = block_state_hash("minecraft:stone", None);
    let oak_log = block_state_hash("minecraft:oak_log", None);
    let _air = air_runtime_id();

    let registry = builtin_registry();
    let target = OriginCell::new(0, 0);
    let needs = registry.needs_for(target).expect("needs_for succeeds");
    assert!(needs.contains(&target));

    let s00 = make_test_base(0, 0, 64, stone);
    let owner_key = RegionOwnerKey::region_of(0, 0, 0, DEFAULT_REGION_SIZE_CHUNKS);
    let mut owner = RegionOwner::new(owner_key, DEFAULT_REGION_SIZE_CHUNKS, 128, 64 * 1024);
    owner.register_chunk(0, 0, 0xcafe_1234).unwrap();

    let mut tracker = TargetChunkTracker::new(0, 0, 0, 128, 64 * 1024);
    tracker.set_base(s00.clone());

    let needed: Vec<OriginCell> = needs.iter().copied().collect();
    {
        let rec = owner.get_record_mut(0, 0).unwrap();
        rec.base_digest = Some(s00.digest);
        rec.register_expected_seals(GenerationStage::Structure, needed.clone())
            .unwrap();
        rec.register_expected_seals(GenerationStage::Decoration, needed.clone())
            .unwrap();
    }

    for o in &needed {
        owner
            .get_record_mut(0, 0)
            .unwrap()
            .apply_seal(GenerationStage::Structure, *o, 1, 0)
            .unwrap();
        let declared = if *o == target { 1 } else { 0 };
        owner
            .get_record_mut(0, 0)
            .unwrap()
            .apply_seal(GenerationStage::Decoration, *o, 2, declared)
            .unwrap();
    }

    let feature = FeatureId {
        generator_fingerprint: 0xcafe_1234,
        dimension: 0,
        stage: GenerationStage::Decoration,
        feature_type: FeatureType::Tree,
        origin: target,
        candidate_ordinal: 0,
    };
    let frag = ChunkFragmentPayload {
        fragment_id: FragmentId {
            feature,
            target_x: 0,
            target_z: 0,
            part_index: 0,
        },
        writes: vec![FragmentBlockWrite {
            local_x: 8,
            y: 65,
            local_z: 8,
            layer: 0,
            runtime_id: oak_log,
        }],
    };

    tracker.push_fragment(frag).unwrap();
    owner.get_record_mut(0, 0).unwrap().accept_fragment(1).unwrap();
    assert!(tracker.is_ready_for_assembly(owner.get_record(0, 0).unwrap()));

    let ticket = SubmissionTicket::new(owner_key, owner.epoch, 0, 0, 1);
    let (candidate, certificate) = tracker.assemble(ticket).unwrap();
    owner
        .mailbox
        .send(WorkerSubmission::FinalCandidatePrepared {
            ticket,
            candidate,
            certificate,
        })
        .unwrap();
    let events = owner.process_mailbox().unwrap();
    assert!(events
        .iter()
        .any(|e| matches!(e, RegionPublishEvent::ColumnPublished { .. })));
    assert_eq!(
        owner.get_record(0, 0).unwrap().state,
        GenerationControlState::Ready
    );
}
