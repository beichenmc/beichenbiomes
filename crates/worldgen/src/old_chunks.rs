//! The old-generation chunks a new chunk blends with: a world's own chunk storage, as the generator reads it.
//!
//! Vanilla reads these through the chunk IO: `IOWorker.isOldChunkAround` (IOWorker) for the
//! blend radius, `BlendingData.getOrUpdateBlendingData` (BlendingData) for each old chunk's
//! data, and `BlendingData.sideByGenerationAge` (BlendingData) for the sides that face a chunk
//! of the other generation. A world implements [`OldChunkSource`] over its storage (the server's region reader,
//! the offline harness's `--old-world` region files); [`blender_for`] is `Blender.of` over it.

use mc_data::math::ChunkPos;

use crate::blender::{Blender, HEIGHT_BLENDING_RANGE_CHUNKS};
use crate::blending::{BlendingData, OldChunk, Side};

/// `CompositeDirection.Direction8` neighbour steps and their [`Side`] (CompositeDirection).
pub const NEIGHBOURS: [(i32, i32, Side); 8] = [
    (0, -1, Side::North),
    (1, -1, Side::NorthEast),
    (1, 0, Side::East),
    (1, 1, Side::SouthEast),
    (0, 1, Side::South),
    (-1, 1, Side::SouthWest),
    (-1, 0, Side::West),
    (-1, -1, Side::NorthWest),
];

/// An old chunk as storage holds it: its blending record and its content for `calculateData`.
pub struct StoredOldChunk {
    /// `BlendingData.Packed.minSection` / `maxSection`.
    pub min_section: i32,
    pub max_section: i32,
    /// `BlendingData.Packed.heights`, `None` when no column has a height.
    pub heights: Option<Vec<f32>>,
    /// The chunk's blocks, biomes and primed heightmap, as `BlendingData.calculateData` reads them.
    pub content: Box<dyn OldChunk>,
}

/// The old chunks of one world.
pub trait OldChunkSource: Send + Sync {
    /// `IOWorker.isOldChunk` for the stored chunk at `pos`: it is in storage and carries blending data
    /// (IOWorker).
    fn is_old_chunk(&self, pos: ChunkPos) -> bool;

    /// The stored record of the old chunk at `pos`; `None` when the chunk is absent or not old.
    fn stored_old_chunk(&self, pos: ChunkPos) -> Option<StoredOldChunk>;

    /// `IOWorker.isOldChunkAround` (IOWorker): an old chunk in the square of `range` chunks around
    /// `pos`, both ends inclusive.
    fn is_old_chunk_around(&self, pos: ChunkPos, range: i32) -> bool {
        (-range..=range).any(|dx| (-range..=range).any(|dz| self.is_old_chunk(ChunkPos::new(pos.x + dx, pos.z + dz))))
    }

    /// `BlendingData.getOrUpdateBlendingData` (BlendingData): the old chunk's data with its columns
    /// calculated for the sides that face a chunk of the other generation. `None` for a chunk without blending
    /// data. An implementation returns [`calculate_blending_data`], possibly from a cache.
    fn blending_data(&self, pos: ChunkPos) -> Option<BlendingData>;
}

/// The uncached `BlendingData.getOrUpdateBlendingData` over `source` (see [`OldChunkSource::blending_data`]).
pub fn calculate_blending_data(source: &dyn OldChunkSource, pos: ChunkPos) -> Option<BlendingData> {
    let stored = source.stored_old_chunk(pos)?;
    let mut data = BlendingData::from_packed(stored.min_section, stored.max_section, stored.heights.as_deref());
    // `sideByGenerationAge(region, x, z, false)`: the neighbours that are not old (BlendingData).
    let sides: Vec<Side> = NEIGHBOURS
        .iter()
        .filter(|(dx, dz, _)| !source.is_old_chunk(ChunkPos::new(pos.x + dx, pos.z + dz)))
        .map(|&(_, _, side)| side)
        .collect();
    data.calculate(&*stored.content, &sides);
    Some(data)
}

/// `Blender.of(region)` for the chunk at `pos` over `source` (Blender): the blender of a new chunk.
/// Empty when no old chunk is in the blend radius.
pub fn blender_for(source: &dyn OldChunkSource, pos: ChunkPos) -> Blender {
    let around = source.is_old_chunk_around(pos, HEIGHT_BLENDING_RANGE_CHUNKS);
    Blender::of(pos.x, pos.z, around, |x, z| calculate_blending_data(source, ChunkPos::new(x, z)))
}

/// A stored old chunk as the generator reads it (`FeatureChunk`): its blocks over the level's height range, its biome
/// palette and its heightmaps primed from the blocks (`ProtoChunk.primeHeightmaps`, for a chunk stored without its
/// maps). Vanilla never runs the status steps of a stored chunk again: a new neighbour's features read these blocks.
pub fn feature_chunk_from_stored(
    content: &dyn OldChunk,
    pos: ChunkPos,
    level_min_y: i32,
    level_height: i32,
    gen_min_y: i32,
    gen_depth: i32,
) -> crate::feature::region::FeatureChunk {
    use crate::chunk::ProtoChunkSections;
    let mut sections = ProtoChunkSections::new_with_gen(level_min_y, level_height, gen_min_y, gen_depth, pos.x, pos.z);
    for z in 0..16 {
        for x in 0..16 {
            for y in level_min_y..level_min_y + level_height {
                let state = content.block_state(pos.x * 16 + x, y, pos.z * 16 + z);
                if state != mc_data::block::BlockState::AIR {
                    sections.set(x as usize, y, z as usize, state);
                }
            }
        }
    }
    for section in 0..(level_height / 16) {
        let section_min_y = level_min_y + section * 16;
        for qz in 0..4usize {
            for qy in 0..4usize {
                for qx in 0..4usize {
                    let biome = content.noise_biome(
                        pos.x * 4 + qx as i32,
                        (section_min_y >> 2) + qy as i32,
                        pos.z * 4 + qz as i32,
                    );
                    sections.set_biome_quart(section as usize, qx, qy, qz, biome);
                }
            }
        }
    }
    // `ChunkAccess.getHeight` primes a missing map from the blocks (ChunkAccess): the WORLDGEN maps too,
    // which the feature region reads from the sections.
    sections.prime_worldgen_heightmaps();
    let mut out = crate::feature::region::FeatureChunk::new(sections);
    out.heightmaps.prime_all(&out.sections);
    out
}

/// The palette source of the neighbour chunk at `pos` (see `BiomePaletteCache::with_neighbour_source`): an old chunk
/// is its stored palette, any other chunk the palette its blender makes (`Blender.of`, `ChunkStatusTasks`).
pub fn neighbour_biomes(
    source: &dyn OldChunkSource,
    pos: ChunkPos,
    min_y: i32,
    height: i32,
) -> crate::chunk::NeighbourBiomes {
    match source.stored_old_chunk(pos) {
        Some(stored) => crate::chunk::NeighbourBiomes::Stored(crate::chunk::stored_biome_palette(
            &*stored.content,
            pos.x,
            pos.z,
            min_y,
            height,
        )),
        None => crate::chunk::NeighbourBiomes::Blended(blender_for(source, pos)),
    }
}
