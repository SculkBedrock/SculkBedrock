//! 多噪声 R-Tree 与 Voronoi 生物群系系统。

pub mod rtree;
pub mod source;
pub mod spawn_finder;
pub mod zoom;

pub use rtree::{BiomeTree, QuantizedBox, ResolvedBiome, TargetPoint};
pub use source::{ChunkBiomeCache, CompiledBiomeSource};
pub use spawn_finder::find_spawn_xz;
pub use zoom::{obfuscate_seed, zoom_biome_quart_coord, zoom_biome_quart_coord_cached, VoronoiCornerCache};
