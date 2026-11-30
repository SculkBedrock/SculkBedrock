//! 第二层（`Structure`）：种子规划 + `Beardifier` + Jigsaw/模板 + 地形感知结构片求解与 Seal 投影。

pub mod beardifier;
pub mod jigsaw;
pub mod pieces;
pub mod placement;
pub mod solver;
pub mod template;
pub mod vanilla;

pub use beardifier::{BeardifierBox, ChunkBeardifier, TerrainAdaptation};
pub use jigsaw::CompiledJigsawLibrary;
pub use pieces::{PieceCollector, StructureBoundingBox};
pub use placement::{
    compute_concentric_rings, random_spread_chunk, PlannedStructureStart, PlacementRule,
    SpreadType, StructureKind, StructurePlanner, StructureSetEntry,
};
pub use solver::{
    is_structure_biome_eligible, StructureLayerSolver, StructureOccupancyMask,
    StructureOriginResult,
};
pub use template::{StructureMirror, StructureRotation, StructureTemplate};
