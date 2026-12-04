//! 方块名称表：跨模块共享的静态分类数据。
//!
//! Block name tables: static classification data shared across modules.
//!
//! 名称表只用于**能力位不可用时的回退**（旧数据包/测试世界）。生产路径优先
//! 使用 [`crate::block::capabilities`] 的数据驱动位表。
//! Name tables are only a **fallback when capability bits are unavailable**
//! (legacy packs / test worlds). Production paths prefer the data-driven bit
//! table in [`crate::block::capabilities`].

/// 不构成碰撞障碍的流体方块名（空气由调用方单独判断）。
///
/// Fluid block names that never block movement (air is checked separately by
/// the caller).
pub const NON_SOLID_FLUID_BLOCKS: &[&str] = &[
    "minecraft:water",
    "minecraft:flowing_water",
    "minecraft:lava",
    "minecraft:flowing_lava",
    "minecraft:bubble_column",
];

/// 名称是否属于不构成碰撞障碍的流体。
///
/// Whether the name is a fluid that never blocks movement.
#[inline]
pub fn is_non_solid_fluid(name: &str) -> bool {
    NON_SOLID_FLUID_BLOCKS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fluid_table_matches_legacy_fallback_names() {
        for name in [
            "minecraft:water",
            "minecraft:flowing_water",
            "minecraft:lava",
            "minecraft:flowing_lava",
            "minecraft:bubble_column",
        ] {
            assert!(is_non_solid_fluid(name), "{name} must be non-solid");
        }
        assert!(!is_non_solid_fluid("minecraft:air"));
        assert!(!is_non_solid_fluid("minecraft:stone"));
    }
}
