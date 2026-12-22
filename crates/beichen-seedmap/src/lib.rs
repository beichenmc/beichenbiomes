//! `beichen-seedmap` — exact Minecraft 26.4 seed map, seed finder, and 3D
//! renderer backed by `mc-worldgen`.
//!
//! Uses the engine's locally extracted data. No game assets or GUI dependencies bundled.

pub mod atlas;
pub mod bank;
pub mod biome;
#[cfg(feature = "gpu")]
pub mod gpu_search;
mod mesh;
pub mod render;
pub mod scene;
pub mod search;
pub mod structures;
pub mod vanilla_engine;
pub mod voxel3d;

pub use biome::{ALL_BIOMES, BiomeCategory, BiomeId, SURFACE_BIOME_COUNT};
pub use render::{MapLayer, MapRenderConfig, RenderImage, write_png};
pub use search::{
    BiomeCountEntry, FilterCondition, FilterPreset, GpuDeviceInfo, SearchBackend, SearchProgress,
    SearchStats, SeedFilter, SeedMatch, SeedMetrics,
};
pub use structures::{ALL_STRUCTURES, StructureKind, StructureMask, StructurePlacement};
pub use mc_worldgen::{SaltSource, WorldgenConfig, WorldgenProfile};
pub use vanilla_engine::{
    VanillaColumnInfo, VanillaWorldHandle, detect_gpu_device, init_vanilla_data, list_gpu_devices,
    render_3d_vanilla_perspective, search_vanilla_seeds_with_config,
    search_vanilla_seeds_with_options, search_vanilla_seeds_with_progress,
};
pub use voxel3d::{
    ChunkMesh3D, Render3DConfig, SkyPreset, Voxel3DConfig, VoxelVertex, camera_view_proj,
    rasterize_chunk_meshes_3d,
};

/// Vanilla Overworld sea level: first air block above the ocean surface.
pub const SEA_LEVEL: i32 = 63;

/// Stable generator identifier for exact vanilla world generation.
pub const GENERATOR_ID: &str = "minecraft:normal";

/// Stable generator identifier for the opt-in experimental Turbo profile.
pub const TURBO_GENERATOR_ID: &str = "beichen:turbo_experimental";

/// Numeric schema version for the deterministic seed-map layout.
pub const GENERATOR_VERSION: u32 = 1;

/// Minecraft parses signed decimal seeds first. For text (including a number
/// outside the signed long range), it sign-extends Java's UTF-16 string hash.
pub fn parse_seed(raw: &str) -> Result<i64, &'static str> {
    let seed = raw.trim();
    if seed.is_empty() {
        return Err("enter a numeric or text seed");
    }
    Ok(seed
        .parse()
        .unwrap_or_else(|_| i64::from(mc_random::java_string_hash(seed))))
}
