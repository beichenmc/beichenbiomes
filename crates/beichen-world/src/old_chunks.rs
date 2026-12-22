//! The running world's old chunks, read from its own region storage (`OldChunkSource`).
//!
//! Vanilla keeps a per-region bit set of the old chunks (`IOWorker.getOrCreateOldDataForRegion`) and reads each
//! old chunk's blending data through the chunk IO: one shared `RegionFile` per region serves reads and writes
//! (`RegionFileStorage`), so a read always sees the latest sector offsets. This port's chunk IO workers own
//! their region files privately (`chunkio`), so [`RegionOldChunks`] cannot share them. The first query
//! scans the region through one file handle, reading each slot's current sector offset before its
//! payload. Only the resulting bits are cached, not the sector offsets: workers can move records
//! and reuse their old sectors while the scan runs. Individual stored chunk reads still open a
//! fresh `ChunkStore`. A chunk's blending data is calculated once and kept.
//!
//! Where it runs: the generator threads (`chunkgen::ChunkGenerator`) call it. The tick thread never does:
//! the tick thread only runs structure checks (`ChunkGenerator::structure_start_present`), which read no
//! blending data.

use rustc_hash::FxHashMap;
use std::path::Path;
use std::sync::Mutex;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::{Chunk, ChunkStore};
use mc_worldgen::blending::{BlendingData, OldChunk};
use mc_worldgen::old_chunks::{calculate_blending_data, OldChunkSource, StoredOldChunk};

/// A stored chunk as `BlendingData.calculateData` reads it (`ChunkAccess`): its blocks, its biomes (a section
/// missing from storage reads as PLAINS, the vanilla default of `SerializableChunkData.parse`), and no primed
/// WORLD_SURFACE_WG (a chunk read from disk carries only the final heightmaps).
pub struct ChunkOldView(pub Chunk);

impl OldChunk for ChunkOldView {
    fn block_state(&self, x: i32, y: i32, z: i32) -> BlockState {
        self.0.get_block(BlockPos::new(x, y, z))
    }

    fn primed_world_surface(&self, _x: i32, _z: i32) -> Option<i32> {
        None
    }

    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        // `ChunkAccess.getNoiseBiome`: quart y -> section y is floor(quartY / 4).
        let section_y = quart_y.div_euclid(4);
        let index = (section_y - self.0.range.min_section()) as usize;
        match self.0.sections.get(index).and_then(|s| s.as_ref()) {
            Some(section) => section.biomes.get(
                ((quart_x & 3) * 4) as usize,
                ((quart_y & 3) * 4) as usize,
                ((quart_z & 3) * 4) as usize,
            ),
            None => mc_world::biome_plains(),
        }
    }
}

/// The old chunks of the world at `world_dir` for generation: `None` (with a warning) when its region storage
/// cannot be opened, which leaves the generator unblended rather than failing the level.
pub fn open_for_generation(world_dir: &Path, range: HeightRange) -> Option<std::sync::Arc<dyn OldChunkSource>> {
    match RegionOldChunks::open(world_dir, range) {
        Ok(source) => Some(std::sync::Arc::new(source)),
        Err(why) => {
            tracing::warn!("old chunks of {} unavailable, generating unblended: {why}", world_dir.display());
            None
        }
    }
}

/// Old-bit arrays are per region: `IOWorker`'s bit set, index `z * 32 + x` of the region's chunks.
type RegionBits = [bool; 32 * 32];

/// Past this many cached blending records the cache is cleared (the values are pure; a clear costs a recompute).
const BLENDING_CACHE_CAP: usize = 1 << 14;

/// The old chunks of a world, read from its region files.
pub struct RegionOldChunks {
    world_dir: std::path::PathBuf,
    range: HeightRange,
    regions: Mutex<FxHashMap<(i32, i32), std::sync::Arc<RegionBits>>>,
    blending: Mutex<FxHashMap<(i32, i32), Option<BlendingData>>>,
}

impl RegionOldChunks {
    /// Opens the region files of the world at `world_dir` for the height range of its dimension.
    pub fn open(world_dir: &Path, range: HeightRange) -> Result<Self, String> {
        ChunkStore::open(world_dir, range).map_err(|e| format!("old chunks: {e}"))?;
        Ok(Self {
            world_dir: world_dir.to_path_buf(),
            range,
            regions: Mutex::new(FxHashMap::default()),
            blending: Mutex::new(FxHashMap::default()),
        })
    }

    /// One stored chunk, read through a store opened for this read only (see the module docs).
    fn load(&self, pos: ChunkPos) -> Option<Chunk> {
        ChunkStore::open(&self.world_dir, self.range).ok()?.load(pos).ok().flatten()
    }

    /// The old bits of region `(rx, rz)`, scanned on first use.
    fn region_bits(&self, rx: i32, rz: i32) -> std::sync::Arc<RegionBits> {
        if let Some(bits) = self.regions.lock().unwrap().get(&(rx, rz)) {
            return bits.clone();
        }
        let bits = ChunkStore::open(&self.world_dir, self.range)
            .map(|store| store.scan_blending(rx, rz))
            .unwrap_or([false; 32 * 32]);
        let bits = std::sync::Arc::new(bits);
        self.regions.lock().unwrap().insert((rx, rz), bits.clone());
        bits
    }
}

impl OldChunkSource for RegionOldChunks {
    fn is_old_chunk(&self, pos: ChunkPos) -> bool {
        let (rx, rz) = (pos.x.div_euclid(32), pos.z.div_euclid(32));
        let bits = self.region_bits(rx, rz);
        bits[(pos.z.rem_euclid(32) * 32 + pos.x.rem_euclid(32)) as usize]
    }

    fn stored_old_chunk(&self, pos: ChunkPos) -> Option<StoredOldChunk> {
        if !self.is_old_chunk(pos) {
            return None;
        }
        let chunk = self.load(pos)?;
        let packed = chunk.blending.as_ref()?;
        let (min_section, max_section) = (packed.min_section, packed.max_section);
        let heights = packed.heights.clone();
        Some(StoredOldChunk {
            min_section,
            max_section,
            heights,
            content: Box::new(ChunkOldView(chunk)),
        })
    }

    fn blending_data(&self, pos: ChunkPos) -> Option<BlendingData> {
        let key = (pos.x, pos.z);
        if let Some(cached) = self.blending.lock().unwrap().get(&key) {
            return cached.clone();
        }
        // Computed without the cache lock: the calculation reads other chunks.
        let value = calculate_blending_data(self, pos);
        let mut cache = self.blending.lock().unwrap();
        if cache.len() >= BLENDING_CACHE_CAP {
            cache.clear();
        }
        cache.insert(key, value.clone());
        value
    }
}
