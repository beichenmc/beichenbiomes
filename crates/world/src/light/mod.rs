//! Light model + engine: the 26.1.2 vanilla light pipeline.
//!
//! - [`layer`]: `DataLayer` port (`LightData`) — nibble layers with lazy
//!   defaults, `SectionLight` sky/block pairs.
//! - [`shape`]: `VoxelShape`/`Shapes` face-occlusion math on `mc-data`'s
//!   per-state occlusion AABBs (`shapeOccludes`, `isEdgeOccluded`,
//!   `hasDifferentLightProperties`, opacity).
//! - [`sources`]: `ChunkSkyLightSources` — per-column lowest-sky-source map.
pub mod engine;
pub mod layer;
pub mod offline;
pub mod shape;
pub mod sources;
#[cfg(test)]
mod tests;
pub use engine::{
    block_node, sec_node, DirtyLightSection, LevelLightEngine, LightChunkView, LightLayer, LightWorld,
};
pub use layer::{pack_nibbles, layer_index, LightData, SectionLight, LAYER_BYTES};
pub use sources::{SkyLightSources, NEG_INF};
