//! 第三层具体原版特征算法族实现（Ores / Trees / Flora & World Features）。

pub mod flora_world;
pub mod ore;
pub mod tree;

pub use flora_world::{
    apply_freeze_top_layer, apply_freeze_top_layer_with_overrides, place_basalt_columns,
    place_disk, place_dripstone_cluster, place_forest_rock, place_geode, place_glowstone_cluster,
    place_ice_spike, place_lake, place_lush_cave_patch, place_monster_dungeon, place_random_patch,
    place_spring, PatchVariant, RandomPatchConfig,
};
pub use ore::{
    deepslate_ore_replaceables, netherrack_ore_replaceables, place_ore_vein,
    stone_ore_replaceables, OreFeatureConfig, OreReplaceTarget,
};
pub use tree::{place_tree_feature, TreeSpecies};
