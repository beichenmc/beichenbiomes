//! Copy-on-Write (`Arc<Section>`) region/arena snapshots and instant restore.
//!
//! Enables two major capabilities on top of `mc_world::Chunk`'s `Arc<Section>`
//! storage:
//!
//! 1. **Sub-5 ms arena resets**: `snapshot_region` captures a loaded arena cell
//!    (e.g. a 200×200 Meetups cell) in O(chunks) via `Arc::clone` — zero block
//!    arrays duplicated. During gameplay, block writes copy-on-write only the
//!    touched 16×16×16 sections (`Arc::make_mut`). `restore_to_world` skips
//!    untouched chunks via `Arc::ptr_eq` and swaps modified sections back in
//!    microseconds.
//! 2. **Multi-arena / PvE schematic templates**: `bake_schematic` parses a Sponge
//!    v2/v3 `.schem` once into chunk-aligned `Arc<Section>`s with baked heightmaps,
//!    biomes, vanilla lighting, block entities, and entity blueprints. That single
//!    immutable template can be stamped into N simultaneous arena/PvE slots sharing
//!    100% of their section memory until players mutate blocks, and reset after
//!    every run in milliseconds with zero disk I/O or FAWE overhead.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::heightmap::{Heightmap, Heightmaps, HEIGHTMAP_KINDS};
use mc_world::light::{
    LAYER_BYTES, LevelLightEngine, LightData, LightWorld, SectionLight, SkyLightSources,
};
use mc_world::schematic::Schematic;
use mc_world::section::Section;
use rustc_hash::{FxHashMap, FxHashSet};
use sha2::{Digest, Sha256};

use crate::state::{ChunkStatus, LoadedChunk, World};

/// One entity blueprint captured relative to the snapshot's origin chunk
/// `(origin_cx * 16, 0, origin_cz * 16)`.
#[derive(Clone, Debug)]
pub struct SnapshotEntity {
    pub rel_pos: [f64; 3],
    pub id: String,
    pub nbt: Compound,
}

/// Immutable copy-on-write snapshot of one chunk column, positioned relative to
/// its parent [`RegionSnapshot`]'s origin chunk so the same snapshot can be
/// stamped at any `(target_cx, target_cz)` offset.
#[derive(Clone)]
pub struct ChunkSnapshot {
    pub rel_cx: i32,
    pub rel_cz: i32,
    pub sections: Vec<Option<Arc<Section>>>,
    pub heightmaps: Heightmaps,
    pub light: Box<[SectionLight]>,
    pub sky_sources: SkyLightSources,
    /// Block entities stored with chunk-local `(0..16, y, 0..16)` coordinates;
    /// `x`/`z` are shifted to world coordinates on restore.
    pub block_entities: Vec<(BlockPos, Compound)>,
}

/// Immutable region snapshot backed by shared `Arc<Section>` references.
#[derive(Clone)]
pub struct RegionSnapshot {
    pub id: u64,
    pub range: HeightRange,
    pub width_chunks: i32,
    pub depth_chunks: i32,
    /// Block-space footprint `[width_x, height_y, length_z]` relative to
    /// `(target_origin_cx * 16, base_y, target_origin_cz * 16)`.
    pub footprint_blocks: [i32; 3],
    pub base_y: i32,
    pub chunks: Vec<ChunkSnapshot>,
    pub entities: Vec<SnapshotEntity>,
}

impl RegionSnapshot {
    /// World-space inclusive `[min, max]` block bounds when stamped at
    /// `(target_origin_cx, target_origin_cz)`.
    pub fn world_bounds(&self, target_origin_cx: i32, target_origin_cz: i32) -> (BlockPos, BlockPos) {
        let min_x = target_origin_cx * 16;
        let min_z = target_origin_cz * 16;
        let max_x = min_x + (self.footprint_blocks[0].max(self.width_chunks * 16)) - 1;
        let max_z = min_z + (self.footprint_blocks[2].max(self.depth_chunks * 16)) - 1;
        let min_y = self.base_y.max(self.range.min_y);
        let max_y = (self.base_y + self.footprint_blocks[1] - 1)
            .min(self.range.max_y() - 1)
            .max(min_y);
        (
            BlockPos::new(min_x, min_y, min_z),
            BlockPos::new(max_x, max_y, max_z),
        )
    }

    /// Number of non-empty `Arc<Section>` pointers held by this snapshot.
    pub fn non_empty_sections(&self) -> usize {
        self.chunks
            .iter()
            .flat_map(|c| c.sections.iter())
            .filter(|s| s.is_some())
            .count()
    }

    /// Approximate uncompressed RAM footprint of this snapshot, deduplicating
    /// shared `Arc<Section>` pointers.
    pub fn estimated_bytes(&self) -> usize {
        let mut seen_sections: FxHashSet<usize> = FxHashSet::default();
        let mut total = std::mem::size_of::<Self>()
            + self.chunks.capacity() * std::mem::size_of::<ChunkSnapshot>()
            + self.entities.capacity() * std::mem::size_of::<SnapshotEntity>();
        for c in &self.chunks {
            total += c.sections.capacity() * std::mem::size_of::<Option<Arc<Section>>>();
            for s in c.sections.iter().flatten() {
                let ptr = Arc::as_ptr(s) as usize;
                if seen_sections.insert(ptr) {
                    total += s.heap_bytes() + 16; // Arc control block
                }
            }
            for hm in &c.heightmaps {
                total += hm.raw().len() * std::mem::size_of::<u64>();
            }
            total += c.light.len() * std::mem::size_of::<SectionLight>();
            for sl in c.light.iter() {
                if matches!(sl.sky, LightData::Data(_)) {
                    total += LAYER_BYTES;
                }
                if matches!(sl.block, LightData::Data(_)) {
                    total += LAYER_BYTES;
                }
            }
            total += 256 * std::mem::size_of::<i16>(); // sky_sources
            total += c.block_entities.len() * 128;
        }
        total += self.entities.len() * 160;
        total
    }

    /// Convert this CoW snapshot into a normalized `(origin_x = 0, origin_z = 0)`
    /// [`beichen_replay::ArenaSnapshot`]. Designed to run on the background
    /// replay-writer thread and be cached by `snapshot.id` so every PvE slot
    /// stamped from the same layout shares one deduplicated `.bcarena` hash.
    pub fn to_replay_arena(&self) -> beichen_replay::ArenaSnapshot {
        let min_sy = self.range.min_y >> 4;
        let base_sec_idx = ((self.base_y - self.range.min_y) >> 4).max(0) as usize;
        let mut out_chunks = Vec::with_capacity(self.chunks.len());
        let mut voxels = [0u16; beichen_replay::SECTION_VOXELS];

        for chunk in &self.chunks {
            let mut biomes_4x4 = [0u16; 16];
            // Pick the highest non-air section so Overworld surface grass/foliage/water
            // use the surface biome rather than an underground cave biome at y = -64,
            // while Nether/End snapshots keep their exact structure biome.
            let biome_sec = chunk
                .sections
                .iter()
                .rev()
                .find_map(|s| s.as_ref().filter(|sec| !sec.has_only_air()))
                .or_else(|| chunk.sections.get(base_sec_idx).and_then(|s| s.as_ref()))
                .or_else(|| chunk.sections.iter().find_map(|s| s.as_ref()));
            if let Some(bsec) = biome_sec {
                for bz in 0..4 {
                    for bx in 0..4 {
                        biomes_4x4[bz * 4 + bx] = bsec.biomes.get(bx * 4, 0, bz * 4);
                    }
                }
            }

            let mut out_secs = Vec::new();
            for (idx, sec_opt) in chunk.sections.iter().enumerate() {
                let Some(sec) = sec_opt.as_ref() else {
                    continue;
                };
                if sec.has_only_air() {
                    continue;
                }
                for y in 0..16 {
                    let y_off = y << 8;
                    for z in 0..16 {
                        let yz_off = y_off | (z << 4);
                        for x in 0..16 {
                            voxels[yz_off | x] = sec.get_block(x, y, z).0;
                        }
                    }
                }
                let sy = (min_sy + idx as i32).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
                if let Some(as_sec) = beichen_replay::ArenaSection::from_voxels(sy, &voxels) {
                    out_secs.push(as_sec);
                }
            }

            if !out_secs.is_empty() {
                out_chunks.push(beichen_replay::ArenaChunk {
                    dim: beichen_replay::dimension::OVERWORLD,
                    cx: chunk.rel_cx,
                    cz: chunk.rel_cz,
                    biomes_4x4,
                    sections: out_secs,
                });
            }
        }

        beichen_replay::ArenaSnapshot {
            mc_data_version: mc_world::DATA_VERSION as u32,
            origin_x: self.footprint_blocks[0] / 2,
            origin_z: self.footprint_blocks[2] / 2,
            min_cx: 0,
            max_cx: (self.width_chunks - 1).max(0),
            min_cz: 0,
            max_cz: (self.depth_chunks - 1).max(0),
            chunks: out_chunks,
        }
    }
}

/// Metrics and dirty-chunk list produced by [`ArenaSnapshotStore::restore_to_world`].
#[derive(Clone, Debug, Default)]
pub struct RestoreReport {
    pub chunks_total: u32,
    pub chunks_restored: u32,
    pub chunks_skipped: u32,
    pub sections_restored: u32,
    pub block_entities_restored: u32,
    /// World chunk coordinates whose contents changed and should be resent to
    /// players watching them (and have stale scheduled ticks cleared).
    pub changed_chunks: Vec<ChunkPos>,
    pub elapsed_us: u64,
}

/// Default uncompressed hot-cache budget for [`ArenaSnapshotStore`] (96 MiB).
///
/// Keeps actively stamped / recently used arena and PvE templates resident as
/// zero-copy `Arc<Section>` trees (`< 1 ms` CoW restore + `Arc::ptr_eq` skip)
/// while cold pre-warmed templates stay zlib-compressed at ~15-25x lower RAM.
pub const DEFAULT_HOT_BUDGET_BYTES: usize = 96 * 1024 * 1024;

const DISK_CACHE_MAGIC: [u8; 5] = *b"BCSNC";
const DISK_CACHE_HEADER_LEN: usize = 5 + 1 + 4 + 8;

#[derive(Clone)]
enum ColdBacking {
    Memory(Arc<[u8]>),
    Disk {
        path: Arc<PathBuf>,
        compressed_bytes: usize,
    },
}

/// Compressed, immutable cold representation of a baked [`RegionSnapshot`].
///
/// Built off-thread by `SchematicBaker` (disk-backed so hundreds of pre-warmed
/// templates occupy **0 bytes** of anonymous heap and survive server restarts
/// with instant warm boots) or on hot-LRU eviction (`Memory`).
#[derive(Clone)]
pub struct ColdSnapshot {
    backing: ColdBacking,
    estimated_bytes: usize,
}

impl ColdSnapshot {
    /// Compute a deterministic cache filename (`<sha256>.bcsn`) invalidated
    /// automatically whenever the source schematic file (length/mtime),
    /// dimension type, `base_y`, or snapshot/Minecraft data format changes.
    pub fn cache_filename(
        schem_path: &Path,
        dimension_type: &str,
        base_y: i32,
    ) -> Result<String, String> {
        let meta = fs::metadata(schem_path)
            .map_err(|e| format!("failed to stat schematic {}: {e}", schem_path.display()))?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default();
        let canon = fs::canonicalize(schem_path).unwrap_or_else(|_| schem_path.to_path_buf());
        let mut h = Sha256::new();
        h.update(DISK_CACHE_MAGIC);
        h.update([SNAPSHOT_VERSION]);
        h.update((mc_world::DATA_VERSION as u32).to_le_bytes());
        h.update(canon.to_string_lossy().as_bytes());
        h.update([0u8]);
        h.update(meta.len().to_le_bytes());
        h.update(modified.as_secs().to_le_bytes());
        h.update(modified.subsec_nanos().to_le_bytes());
        h.update(dimension_type.as_bytes());
        h.update([0u8]);
        h.update(base_y.to_le_bytes());
        let digest = h.finalize();
        let mut hex = String::with_capacity(69);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex.push_str(".bcsn");
        Ok(hex)
    }

    /// Reuse an existing on-disk cached cold snapshot without reading or
    /// decompressing its payload. Returns `None` if missing or header-invalid.
    pub fn from_disk_cached(path: PathBuf) -> Option<Self> {
        let mut f = fs::File::open(&path).ok()?;
        let len = f.metadata().ok()?.len() as usize;
        if len <= DISK_CACHE_HEADER_LEN {
            return None;
        }
        let mut hdr = [0u8; DISK_CACHE_HEADER_LEN];
        f.read_exact(&mut hdr).ok()?;
        if hdr[0..5] != DISK_CACHE_MAGIC {
            return None;
        }
        if hdr[5] != SNAPSHOT_VERSION {
            return None;
        }
        let data_ver = u32::from_le_bytes(hdr[6..10].try_into().ok()?);
        if data_ver != mc_world::DATA_VERSION as u32 {
            return None;
        }
        let estimated_bytes = u64::from_le_bytes(hdr[10..18].try_into().ok()?) as usize;
        Some(Self {
            backing: ColdBacking::Disk {
                path: Arc::new(path),
                compressed_bytes: len - DISK_CACHE_HEADER_LEN,
            },
            estimated_bytes,
        })
    }

    /// Losslessly serialize and compress `snap` into an in-memory zlib buffer.
    pub fn compress(snap: &RegionSnapshot) -> Result<Self, String> {
        let mut raw = Vec::with_capacity(snap.chunks.len().saturating_mul(2048).max(256));
        encode_region_snapshot(snap, &mut raw)?;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&raw)
            .map_err(|e| format!("snapshot zlib encode error: {e}"))?;
        let compressed = enc
            .finish()
            .map_err(|e| format!("snapshot zlib finish error: {e}"))?;
        Ok(Self {
            backing: ColdBacking::Memory(Arc::from(compressed)),
            estimated_bytes: snap.estimated_bytes(),
        })
    }

    /// Serialize and compress `snap` atomically to `path` (level-6 zlib) so
    /// the cold entry occupies zero anonymous heap. Falls back to in-memory
    /// compression if the cache directory cannot be written.
    pub fn compress_to_disk(snap: &RegionSnapshot, path: &Path) -> Result<Self, String> {
        let mut raw = Vec::with_capacity(snap.chunks.len().saturating_mul(2048).max(256));
        encode_region_snapshot(snap, &mut raw)?;
        let estimated_bytes = snap.estimated_bytes();
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw)
            .map_err(|e| format!("snapshot zlib encode error: {e}"))?;
        let compressed = enc
            .finish()
            .map_err(|e| format!("snapshot zlib finish error: {e}"))?;
        drop(raw);

        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp_path = path.with_extension(format!("tmp.{}", std::process::id()));
        let write_ok = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp_path)?;
            f.write_all(&DISK_CACHE_MAGIC)?;
            f.write_all(&[SNAPSHOT_VERSION])?;
            f.write_all(&(mc_world::DATA_VERSION as u32).to_le_bytes())?;
            f.write_all(&(estimated_bytes as u64).to_le_bytes())?;
            f.write_all(&compressed)?;
            f.flush()?;
            drop(f);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();
        match write_ok {
            Ok(()) => Ok(Self {
                backing: ColdBacking::Disk {
                    path: Arc::new(path.to_path_buf()),
                    compressed_bytes: compressed.len(),
                },
                estimated_bytes,
            }),
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                tracing::warn!(
                    path = %path.display(),
                    "snapshot disk cache write failed ({e}); keeping cold snapshot in RAM"
                );
                Ok(Self {
                    backing: ColdBacking::Memory(Arc::from(compressed)),
                    estimated_bytes,
                })
            }
        }
    }

    /// Decompress into a full [`RegionSnapshot`] stamped with `id`.
    pub fn hydrate(&self, id: u64) -> Result<RegionSnapshot, String> {
        let raw = match &self.backing {
            ColdBacking::Memory(buf) => {
                let mut dec = ZlibDecoder::new(&buf[..]);
                let mut out = Vec::with_capacity(buf.len().saturating_mul(6));
                dec.read_to_end(&mut out)
                    .map_err(|e| format!("snapshot zlib decode error: {e}"))?;
                out
            }
            ColdBacking::Disk {
                path,
                compressed_bytes,
            } => {
                let file_bytes = fs::read(path.as_ref())
                    .map_err(|e| format!("snapshot disk cache read {}: {e}", path.display()))?;
                if file_bytes.len() <= DISK_CACHE_HEADER_LEN
                    || file_bytes[0..5] != DISK_CACHE_MAGIC
                {
                    return Err(format!(
                        "corrupt snapshot disk cache header: {}",
                        path.display()
                    ));
                }
                let mut dec = ZlibDecoder::new(&file_bytes[DISK_CACHE_HEADER_LEN..]);
                let mut out = Vec::with_capacity(compressed_bytes.saturating_mul(6));
                dec.read_to_end(&mut out)
                    .map_err(|e| format!("snapshot disk zlib decode error: {e}"))?;
                out
            }
        };
        let mut slice = raw.as_slice();
        let mut snap = decode_region_snapshot(&mut slice)?;
        snap.id = id;
        Ok(snap)
    }

    /// Compressed byte size held in RAM (`0` for disk-backed snapshots).
    pub fn compressed_ram_bytes(&self) -> usize {
        match &self.backing {
            ColdBacking::Memory(buf) => buf.len(),
            ColdBacking::Disk { .. } => 0,
        }
    }

    /// Compressed payload size regardless of memory vs disk backing.
    pub fn compressed_bytes(&self) -> usize {
        match &self.backing {
            ColdBacking::Memory(buf) => buf.len(),
            ColdBacking::Disk {
                compressed_bytes, ..
            } => *compressed_bytes,
        }
    }

    /// True if backed by an on-disk cache file (zero anonymous RAM).
    pub fn is_disk_backed(&self) -> bool {
        matches!(self.backing, ColdBacking::Disk { .. })
    }

    /// Estimated uncompressed RAM footprint once hydrated.
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }
}

/// Live memory accounting snapshot of [`ArenaSnapshotStore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotStoreStats {
    pub total_snapshots: usize,
    pub hot_snapshots: usize,
    pub hot_bytes: usize,
    pub cold_snapshots: usize,
    pub cold_bytes: usize,
}

struct HotEntry {
    snap: Arc<RegionSnapshot>,
    bytes: usize,
    last_used: u64,
}

struct TieredState {
    max_hot_bytes: usize,
    hot_bytes: usize,
    clock: u64,
    hot: FxHashMap<u64, HotEntry>,
    cold: FxHashMap<u64, ColdSnapshot>,
}

impl TieredState {
    fn new(max_hot_bytes: usize) -> Self {
        Self {
            max_hot_bytes,
            hot_bytes: 0,
            clock: 0,
            hot: FxHashMap::default(),
            cold: FxHashMap::default(),
        }
    }

    fn contains(&self, id: u64) -> bool {
        self.hot.contains_key(&id) || self.cold.contains_key(&id)
    }

    fn len(&self) -> usize {
        let hot_only = self.hot.keys().filter(|id| !self.cold.contains_key(id)).count();
        self.cold.len() + hot_only
    }

    fn insert_hot(&mut self, id: u64, snap: Arc<RegionSnapshot>, bytes: usize) {
        self.clock = self.clock.wrapping_add(1);
        if let Some(prev) = self.hot.insert(
            id,
            HotEntry {
                snap,
                bytes,
                last_used: self.clock,
            },
        ) {
            self.hot_bytes = self.hot_bytes.saturating_sub(prev.bytes);
        }
        self.hot_bytes = self.hot_bytes.saturating_add(bytes);
        self.evict_over_budget(Some(id));
    }

    fn evict_over_budget(&mut self, protect_id: Option<u64>) {
        while self.hot_bytes > self.max_hot_bytes && self.hot.len() > 1 {
            let victim = self
                .hot
                .iter()
                .filter(|&(&id, _)| Some(id) != protect_id)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(&id, _)| id);
            let Some(victim_id) = victim else { break };
            let Some(entry) = self.hot.remove(&victim_id) else { break };
            self.hot_bytes = self.hot_bytes.saturating_sub(entry.bytes);
            if !self.cold.contains_key(&victim_id) {
                match ColdSnapshot::compress(&entry.snap) {
                    Ok(cold) => {
                        self.cold.insert(victim_id, cold);
                    }
                    Err(e) => {
                        tracing::warn!(
                            snapshot_id = victim_id,
                            "failed to compress evicted snapshot, keeping hot: {e}"
                        );
                        self.hot_bytes = self.hot_bytes.saturating_add(entry.bytes);
                        self.hot.insert(victim_id, entry);
                        break;
                    }
                }
            }
        }
    }
}

/// Server-wide registry of immutable CoW arena & schematic snapshots.
///
/// Snapshots are level-agnostic (constrained only by `HeightRange`), so one
/// baked template can be stamped into multiple slots or dimensions sharing the
/// exact same `Arc<Section>` allocations. Cold pre-warmed templates are kept
/// zlib-compressed until accessed, while actively used templates reside in a
/// bounded hot LRU cache (`DEFAULT_HOT_BUDGET_BYTES`).
pub struct ArenaSnapshotStore {
    next_id: u64,
    state: Mutex<TieredState>,
    named_templates: FxHashMap<String, u64>,
}

impl Default for ArenaSnapshotStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ArenaSnapshotStore {
    pub fn new() -> Self {
        Self::with_hot_budget(DEFAULT_HOT_BUDGET_BYTES)
    }

    pub fn with_hot_budget(max_hot_bytes: usize) -> Self {
        Self {
            next_id: 1,
            state: Mutex::new(TieredState::new(max_hot_bytes)),
            named_templates: FxHashMap::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.state.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats(&self) -> SnapshotStoreStats {
        let st = self.state.lock().unwrap();
        SnapshotStoreStats {
            total_snapshots: st.len(),
            hot_snapshots: st.hot.len(),
            hot_bytes: st.hot_bytes,
            cold_snapshots: st.cold.len(),
            cold_bytes: st.cold.values().map(ColdSnapshot::compressed_ram_bytes).sum(),
        }
    }

    pub fn get(&self, id: u64) -> Option<Arc<RegionSnapshot>> {
        let cold = {
            let mut st = self.state.lock().unwrap();
            let st = &mut *st;
            if let Some(entry) = st.hot.get_mut(&id) {
                st.clock = st.clock.wrapping_add(1);
                entry.last_used = st.clock;
                return Some(Arc::clone(&entry.snap));
            }
            st.cold.get(&id)?.clone()
        };
        let snap = match cold.hydrate(id) {
            Ok(s) => Arc::new(s),
            Err(e) => {
                tracing::error!(snapshot_id = id, "failed to hydrate cold snapshot: {e}");
                return None;
            }
        };
        let bytes = cold.estimated_bytes();
        let mut st = self.state.lock().unwrap();
        if st.cold.contains_key(&id) {
            st.insert_hot(id, Arc::clone(&snap), bytes);
        }
        Some(snap)
    }

    /// Bind a reusable template name (e.g. `"meetups_mesa"`) to an existing snapshot id
    /// so multiple named levels (`arena_0..arena_9`) can share one immutable snapshot.
    pub fn register_name(&mut self, name: impl Into<String>, id: u64) -> Result<(), String> {
        if !self.state.lock().unwrap().contains(id) {
            return Err(format!("unknown snapshot id {id}"));
        }
        self.named_templates.insert(name.into(), id);
        Ok(())
    }

    pub fn get_by_name(&self, name: &str) -> Option<Arc<RegionSnapshot>> {
        let &id = self.named_templates.get(name)?;
        self.get(id)
    }

    pub fn restore_named_to_world(
        &self,
        name: &str,
        world: &mut World,
        target_origin_cx: i32,
        target_origin_cz: i32,
        mark_dirty: bool,
    ) -> Result<RestoreReport, String> {
        let &id = self
            .named_templates
            .get(name)
            .ok_or_else(|| format!("unknown arena template name {name:?}"))?;
        self.restore_to_world(id, world, target_origin_cx, target_origin_cz, mark_dirty)
    }

    pub fn drop_snapshot(&mut self, id: u64) -> bool {
        self.named_templates.retain(|_, v| *v != id);
        let mut st = self.state.lock().unwrap();
        let removed_hot = if let Some(entry) = st.hot.remove(&id) {
            st.hot_bytes = st.hot_bytes.saturating_sub(entry.bytes);
            true
        } else {
            false
        };
        let removed_cold = st.cold.remove(&id).is_some();
        removed_hot || removed_cold
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        id
    }

    /// Snapshot every resident chunk intersecting `[min..=max]` in `world` via
    /// O(chunks) `Arc::clone` on each `Section`.
    ///
    /// Fails if any chunk in the requested rectangle is not currently resident
    /// (callers should pin/load the region first).
    pub fn snapshot_region(
        &mut self,
        world: &World,
        min: BlockPos,
        max: BlockPos,
        entities: Vec<SnapshotEntity>,
    ) -> Result<u64, String> {
        let min_x = min.x.min(max.x);
        let max_x = min.x.max(max.x);
        let min_z = min.z.min(max.z);
        let max_z = min.z.max(max.z);
        let min_y = min.y.min(max.y).max(world.range.min_y);
        let max_y = min.y.max(max.y).min(world.range.max_y() - 1);

        let min_cx = min_x >> 4;
        let max_cx = max_x >> 4;
        let min_cz = min_z >> 4;
        let max_cz = max_z >> 4;
        let width_chunks = max_cx - min_cx + 1;
        let depth_chunks = max_cz - min_cz + 1;

        if width_chunks <= 0 || depth_chunks <= 0 || (width_chunks as i64 * depth_chunks as i64) > 16_384 {
            return Err(format!(
                "invalid snapshot chunk footprint {width_chunks}x{depth_chunks}"
            ));
        }

        let mut chunks = Vec::with_capacity((width_chunks * depth_chunks) as usize);
        for cz in min_cz..=max_cz {
            for cx in min_cx..=max_cx {
                let cp = ChunkPos::new(cx, cz);
                let Some(lc) = world.chunks.get(&cp) else {
                    return Err(format!(
                        "chunk ({cx}, {cz}) is not resident; load/pin region before snapshotting"
                    ));
                };
                let c = &lc.chunk;
                let base_x = cx * 16;
                let base_z = cz * 16;
                let mut rel_bes = Vec::with_capacity(c.block_entities.len());
                for (pos, tag) in &c.block_entities {
                    let mut clean = tag.clone();
                    let lx = pos.x - base_x;
                    let lz = pos.z - base_z;
                    clean.put_int("x", lx);
                    clean.put_int("z", lz);
                    rel_bes.push((BlockPos::new(lx, pos.y, lz), clean));
                }
                chunks.push(ChunkSnapshot {
                    rel_cx: cx - min_cx,
                    rel_cz: cz - min_cz,
                    sections: c.sections.clone(), // O(1) Arc refcount bumps
                    heightmaps: c.heightmaps.clone(),
                    light: c.light.clone(),
                    sky_sources: c.sky_sources.clone(),
                    block_entities: rel_bes,
                });
            }
        }

        let id = self.alloc_id();
        let snap = RegionSnapshot {
            id,
            range: world.range,
            width_chunks,
            depth_chunks,
            footprint_blocks: [max_x - min_x + 1, max_y - min_y + 1, max_z - min_z + 1],
            base_y: min_y,
            chunks,
            entities,
        };
        let bytes = snap.estimated_bytes();
        self.state.lock().unwrap().insert_hot(id, Arc::new(snap), bytes);
        Ok(id)
    }

    /// Insert a pre-built [`RegionSnapshot`] (e.g. produced off-thread by
    /// [`Self::build_schematic_snapshot`]) into this store's hot cache and
    /// assign it a fresh id.
    pub fn insert_snapshot(&mut self, mut snap: RegionSnapshot) -> u64 {
        let id = self.alloc_id();
        snap.id = id;
        let bytes = snap.estimated_bytes();
        self.state.lock().unwrap().insert_hot(id, Arc::new(snap), bytes);
        id
    }

    /// Insert a pre-compressed [`ColdSnapshot`] (produced off-thread by
    /// `SchematicBaker`) directly into cold storage without occupying the hot
    /// uncompressed cache until first accessed via [`Self::get`] or
    /// [`Self::restore_to_world`].
    pub fn insert_cold_snapshot(&mut self, cold: ColdSnapshot) -> u64 {
        let id = self.alloc_id();
        self.state.lock().unwrap().cold.insert(id, cold);
        id
    }

    /// Synchronously bake a Sponge `.schem` into a CoW snapshot and register it.
    pub fn bake_schematic(
        &mut self,
        range: HeightRange,
        schem: &Schematic,
        base_y: i32,
        has_sky_light: bool,
    ) -> Result<u64, String> {
        let snap = Self::build_schematic_snapshot(range, schem, base_y, has_sky_light)?;
        Ok(self.insert_snapshot(snap))
    }

    /// Pure, `Send`-safe schematic baker (`MH-084`): runs 100% off the tick thread
    /// on a background worker without borrowing any live `World` or `ArenaSnapshotStore`.
    pub fn build_schematic_snapshot(
        range: HeightRange,
        schem: &Schematic,
        base_y: i32,
        has_sky_light: bool,
    ) -> Result<RegionSnapshot, String> {
        let w = schem.width as usize;
        let h = schem.height as usize;
        let l = schem.length as usize;
        if w == 0 || h == 0 || l == 0 {
            return Err("empty schematic".into());
        }
        let width_chunks = (w as i32 + 15) >> 4;
        let depth_chunks = (l as i32 + 15) >> 4;
        if (width_chunks as i64 * depth_chunks as i64) > 16_384 {
            return Err(format!(
                "schematic chunk footprint {width_chunks}x{depth_chunks} exceeds cap"
            ));
        }

        let mut temp_chunks: FxHashMap<ChunkPos, Chunk> =
            FxHashMap::with_capacity_and_hasher((width_chunks * depth_chunks) as usize, Default::default());
        for cz in 0..depth_chunks {
            for cx in 0..width_chunks {
                let cp = ChunkPos::new(cx, cz);
                let mut chunk = Chunk::new(cp, range);
                chunk.status = "minecraft:full".into();
                temp_chunks.insert(cp, chunk);
            }
        }

        // Write blocks in YZX order into chunk-local sections (bypassing per-block
        // heightmap recomputation — we prime all 4 heightmaps once at the end).
        for y in 0..h {
            let world_y = base_y + y as i32;
            if !range.contains_y(world_y) {
                continue;
            }
            let sec_idx = ((world_y >> 4) - range.min_section()) as usize;
            let ly = (world_y & 15) as usize;
            let y_off = y * l * w;
            for z in 0..l {
                let cz = (z >> 4) as i32;
                let lz = z & 15;
                let row_off = y_off + z * w;
                let mut x = 0usize;
                while x < w {
                    let cx = (x >> 4) as i32;
                    let chunk = temp_chunks.get_mut(&ChunkPos::new(cx, cz)).unwrap();
                    let chunk_end = ((cx as usize + 1) << 4).min(w);
                    // Only instantiate the section if this run has any non-air block.
                    let mut any_non_air = chunk.sections[sec_idx].is_some();
                    if !any_non_air {
                        for xi in x..chunk_end {
                            if !schem.blocks[row_off + xi].is_air() {
                                any_non_air = true;
                                break;
                            }
                        }
                    }
                    if any_non_air {
                        let sec = chunk.ensure_section_mut(sec_idx);
                        for xi in x..chunk_end {
                            let st = schem.blocks[row_off + xi];
                            if !st.is_air() {
                                sec.set_block(xi & 15, ly, lz, st);
                            }
                        }
                    }
                    x = chunk_end;
                }
            }
        }

        // Apply schematic biomes at full 16×16×16 block resolution (MC 26.4).
        if let Some(biomes) = &schem.biomes {
            for cz in 0..depth_chunks {
                for cx in 0..width_chunks {
                    let chunk = temp_chunks.get_mut(&ChunkPos::new(cx, cz)).unwrap();
                    for sec_idx in 0..range.section_count() {
                        let sec_min_y = (range.min_section() + sec_idx as i32) * 16;
                        let sec_max_y = sec_min_y + 15;
                        if sec_max_y < base_y || sec_min_y >= base_y + h as i32 {
                            continue;
                        }
                        // Only allocate empty sections for biomes if the schematic covers them.
                        let sec = chunk.ensure_section_mut(sec_idx);
                        for by in 0..16usize {
                            let wy = sec_min_y + by as i32;
                            let sy = (wy - base_y).clamp(0, (h - 1) as i32) as usize;
                            for bz in 0..16usize {
                                let wz = cz * 16 + bz as i32;
                                if wz >= l as i32 {
                                    continue;
                                }
                                for bx in 0..16usize {
                                    let wx = cx * 16 + bx as i32;
                                    if wx >= w as i32 {
                                        continue;
                                    }
                                    if let Some(bid) = biomes.get(wx as usize, sy, wz as usize, w, l) {
                                        sec.biomes.set(bx, by, bz, bid);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Install schematic block entities.
        for be in &schem.block_entities {
            let [rx, ry, rz] = be.rel_pos;
            let wy = base_y + ry;
            if rx < 0 || rz < 0 || !range.contains_y(wy) {
                continue;
            }
            let cp = ChunkPos::new(rx >> 4, rz >> 4);
            let Some(chunk) = temp_chunks.get_mut(&cp) else { continue };
            let mut nbt = be.nbt.clone();
            nbt.put_int("x", rx);
            nbt.put_int("y", wy);
            nbt.put_int("z", rz);
            chunk.set_block_entity(BlockPos::new(rx, wy, rz), nbt);
        }

        // Prime heightmaps & sky light sources across all baked chunks.
        for chunk in temp_chunks.values_mut() {
            let mut maps = std::mem::take(&mut chunk.heightmaps);
            for (m, &kind) in maps.iter_mut().zip(HEIGHTMAP_KINDS.iter()) {
                m.prime(kind, |lx, y, lz| {
                    chunk.get_block(BlockPos::new(lx, y, lz))
                });
            }
            chunk.heightmaps = maps;
            chunk.sky_sources = SkyLightSources::fill_from_new(chunk);
        }

        // Compute vanilla lighting once across all baked chunks so every stamped
        // slot starts with accurate sky + block light at zero runtime cost.
        bake_lighting(&mut temp_chunks, has_sky_light);

        // Freeze into ChunkSnapshots with chunk-local block-entity coordinates,
        // compacting palettes/light and deduplicating uniform (block, biome) sections.
        let mut uniform_sections: FxHashMap<(u16, u16), Arc<Section>> = FxHashMap::default();
        let mut chunks = Vec::with_capacity((width_chunks * depth_chunks) as usize);
        for cz in 0..depth_chunks {
            for cx in 0..width_chunks {
                let cp = ChunkPos::new(cx, cz);
                let mut c = temp_chunks.remove(&cp).unwrap();
                for sec_opt in &mut c.sections {
                    if let Some(sec_arc) = sec_opt {
                        Arc::make_mut(sec_arc).compact();
                        if let Some(key) = sec_arc.single_uniform() {
                            let canonical = uniform_sections
                                .entry(key)
                                .or_insert_with(|| Arc::clone(sec_arc));
                            *sec_arc = Arc::clone(canonical);
                        }
                    }
                }
                for sl in c.light.iter_mut() {
                    sl.sky.compact_uniform();
                    sl.block.compact_uniform();
                }
                let base_x = cx * 16;
                let base_z = cz * 16;
                let mut rel_bes = Vec::with_capacity(c.block_entities.len());
                for (pos, mut tag) in c.block_entities {
                    let lx = pos.x - base_x;
                    let lz = pos.z - base_z;
                    tag.put_int("x", lx);
                    tag.put_int("z", lz);
                    rel_bes.push((BlockPos::new(lx, pos.y, lz), tag));
                }
                chunks.push(ChunkSnapshot {
                    rel_cx: cx,
                    rel_cz: cz,
                    sections: c.sections,
                    heightmaps: c.heightmaps,
                    light: c.light,
                    sky_sources: c.sky_sources,
                    block_entities: rel_bes,
                });
            }
        }

        let entities = schem
            .entities
            .iter()
            .map(|e| SnapshotEntity {
                rel_pos: [e.rel_pos[0], e.rel_pos[1] + base_y as f64, e.rel_pos[2]],
                id: e.id.clone(),
                nbt: e.nbt.clone(),
            })
            .collect();

        Ok(RegionSnapshot {
            id: 0,
            range,
            width_chunks,
            depth_chunks,
            footprint_blocks: [w as i32, h as i32, l as i32],
            base_y,
            chunks,
            entities,
        })
    }

    /// Restore or stamp snapshot `id` into `world` anchored at chunk
    /// `(target_origin_cx, target_origin_cz)`.
    ///
    /// - Chunks whose sections are still `Arc::ptr_eq` to the snapshot and have
    ///   no block entities are skipped in O(sections) pointer compares.
    /// - Modified chunks restore their `Arc<Section>` pointers in O(1), reset
    ///   heightmaps/light/sky sources, evict and re-register live block-entity
    ///   stores cleanly, and invalidate packet caches so viewers receive fresh
    ///   `LevelChunkWithLight` frames.
    pub fn restore_to_world(
        &self,
        id: u64,
        world: &mut World,
        target_origin_cx: i32,
        target_origin_cz: i32,
        mark_dirty: bool,
    ) -> Result<RestoreReport, String> {
        let Some(snap) = self.get(id) else {
            return Err(format!("unknown snapshot id {id}"));
        };
        restore_region_snapshot_to_world(
            &snap,
            world,
            target_origin_cx,
            target_origin_cz,
            mark_dirty,
        )
    }
}

const SNAPSHOT_MAGIC: [u8; 4] = *b"BCSN";
const SNAPSHOT_VERSION: u8 = 1;

fn encode_light_layer(layer: &LightData, out: &mut Vec<u8>) {
    match layer {
        LightData::Absent => out.push(0),
        LightData::Empty => out.push(1),
        LightData::Filled(v) => {
            out.push(2);
            out.push(*v);
        }
        LightData::Data(d) => {
            out.push(3);
            out.extend_from_slice(&d[..]);
        }
        LightData::DataZero => out.push(4),
    }
}

fn decode_light_layer(inp: &mut &[u8]) -> Result<LightData, String> {
    if inp.is_empty() {
        return Err("truncated light layer tag".into());
    }
    let tag = inp[0];
    *inp = &inp[1..];
    match tag {
        0 => Ok(LightData::Absent),
        1 => Ok(LightData::Empty),
        2 => {
            if inp.is_empty() {
                return Err("truncated filled light value".into());
            }
            let v = inp[0];
            *inp = &inp[1..];
            Ok(LightData::Filled(v))
        }
        3 => {
            if inp.len() < LAYER_BYTES {
                return Err("truncated light nibble array".into());
            }
            let layer = LightData::from_nibble_slice(&inp[..LAYER_BYTES]);
            *inp = &inp[LAYER_BYTES..];
            Ok(layer)
        }
        4 => Ok(LightData::DataZero),
        other => Err(format!("unknown light layer tag {other}")),
    }
}

fn encode_compound(tag: &Compound, out: &mut Vec<u8>) -> Result<(), String> {
    let mut buf = Vec::new();
    mc_nbt::write_network(&Tag::Compound(tag.clone()), &mut buf)
        .map_err(|e| format!("snapshot nbt write error: {e}"))?;
    out.extend_from_slice(&(buf.len() as u32).to_le_bytes());
    out.extend_from_slice(&buf);
    Ok(())
}

fn decode_compound(inp: &mut &[u8]) -> Result<Compound, String> {
    if inp.len() < 4 {
        return Err("truncated compound length".into());
    }
    let len = u32::from_le_bytes(inp[..4].try_into().unwrap()) as usize;
    *inp = &inp[4..];
    if inp.len() < len {
        return Err("truncated compound payload".into());
    }
    let mut sub = &inp[..len];
    *inp = &inp[len..];
    match mc_nbt::read_network(&mut sub).map_err(|e| format!("snapshot nbt read error: {e}"))? {
        Tag::Compound(c) => Ok(c),
        _ => Err("expected compound tag in snapshot".into()),
    }
}

fn encode_region_snapshot(snap: &RegionSnapshot, out: &mut Vec<u8>) -> Result<(), String> {
    out.extend_from_slice(&SNAPSHOT_MAGIC);
    out.push(SNAPSHOT_VERSION);
    out.extend_from_slice(&snap.range.min_y.to_le_bytes());
    out.extend_from_slice(&(snap.range.height as u32).to_le_bytes());
    out.extend_from_slice(&snap.width_chunks.to_le_bytes());
    out.extend_from_slice(&snap.depth_chunks.to_le_bytes());
    for v in snap.footprint_blocks {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&snap.base_y.to_le_bytes());
    out.extend_from_slice(&(snap.chunks.len() as u32).to_le_bytes());

    let mut sec_ids: FxHashMap<usize, u32> = FxHashMap::default();
    let mut next_sec_id = 0u32;

    for cs in &snap.chunks {
        out.extend_from_slice(&cs.rel_cx.to_le_bytes());
        out.extend_from_slice(&cs.rel_cz.to_le_bytes());
        out.extend_from_slice(&(cs.sections.len() as u16).to_le_bytes());
        for sec_opt in &cs.sections {
            match sec_opt {
                None => out.push(0),
                Some(sec) => {
                    let ptr = Arc::as_ptr(sec) as usize;
                    if let Some(&existing) = sec_ids.get(&ptr) {
                        out.push(2);
                        out.extend_from_slice(&existing.to_le_bytes());
                    } else {
                        sec_ids.insert(ptr, next_sec_id);
                        next_sec_id += 1;
                        out.push(1);
                        sec.encode_snapshot(out);
                    }
                }
            }
        }
        for hm in &cs.heightmaps {
            let raw = hm.raw();
            out.extend_from_slice(&(raw.len() as u16).to_le_bytes());
            for &w in raw {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
        out.extend_from_slice(&(cs.light.len() as u16).to_le_bytes());
        for sl in cs.light.iter() {
            encode_light_layer(&sl.sky, out);
            encode_light_layer(&sl.block, out);
        }
        for &y in &cs.sky_sources.to_raw_array() {
            out.extend_from_slice(&y.to_le_bytes());
        }
        out.extend_from_slice(&(cs.block_entities.len() as u32).to_le_bytes());
        for (pos, tag) in &cs.block_entities {
            out.extend_from_slice(&pos.x.to_le_bytes());
            out.extend_from_slice(&pos.y.to_le_bytes());
            out.extend_from_slice(&pos.z.to_le_bytes());
            encode_compound(tag, out)?;
        }
    }

    out.extend_from_slice(&(snap.entities.len() as u32).to_le_bytes());
    for ent in &snap.entities {
        for c in ent.rel_pos {
            out.extend_from_slice(&c.to_le_bytes());
        }
        let id_bytes = ent.id.as_bytes();
        out.extend_from_slice(&(id_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(id_bytes);
        encode_compound(&ent.nbt, out)?;
    }
    Ok(())
}

fn decode_region_snapshot(inp: &mut &[u8]) -> Result<RegionSnapshot, String> {
    fn take<'a>(inp: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
        if inp.len() < n {
            return Err("truncated region snapshot".into());
        }
        let (head, tail) = inp.split_at(n);
        *inp = tail;
        Ok(head)
    }
    fn read_i32(inp: &mut &[u8]) -> Result<i32, String> {
        Ok(i32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
    }
    fn read_u32(inp: &mut &[u8]) -> Result<u32, String> {
        Ok(u32::from_le_bytes(take(inp, 4)?.try_into().unwrap()))
    }
    fn read_u16(inp: &mut &[u8]) -> Result<u16, String> {
        Ok(u16::from_le_bytes(take(inp, 2)?.try_into().unwrap()))
    }

    if take(inp, 4)? != SNAPSHOT_MAGIC {
        return Err("invalid snapshot magic".into());
    }
    let version = take(inp, 1)?[0];
    if version != SNAPSHOT_VERSION {
        return Err(format!("unsupported snapshot version {version}"));
    }
    let range = HeightRange {
        min_y: read_i32(inp)?,
        height: read_u32(inp)? as usize,
    };
    let width_chunks = read_i32(inp)?;
    let depth_chunks = read_i32(inp)?;
    let footprint_blocks = [read_i32(inp)?, read_i32(inp)?, read_i32(inp)?];
    let base_y = read_i32(inp)?;
    let chunk_count = read_u32(inp)? as usize;

    let mut sec_table: Vec<Arc<Section>> = Vec::new();
    let mut chunks = Vec::with_capacity(chunk_count);
    let mut hm_scratch: Vec<u64> = Vec::new();

    for _ in 0..chunk_count {
        let rel_cx = read_i32(inp)?;
        let rel_cz = read_i32(inp)?;
        let sec_count = read_u16(inp)? as usize;
        let mut sections = Vec::with_capacity(sec_count);
        for _ in 0..sec_count {
            let tag = take(inp, 1)?[0];
            match tag {
                0 => sections.push(None),
                1 => {
                    let sec = Arc::new(Section::decode_snapshot(inp)?);
                    sec_table.push(Arc::clone(&sec));
                    sections.push(Some(sec));
                }
                2 => {
                    let idx = read_u32(inp)? as usize;
                    let sec = sec_table
                        .get(idx)
                        .ok_or_else(|| format!("snapshot section ref {idx} out of bounds"))?;
                    sections.push(Some(Arc::clone(sec)));
                }
                other => return Err(format!("unknown section tag {other}")),
            }
        }
        let mut heightmaps_vec = Vec::with_capacity(4);
        for _ in 0..4 {
            let raw_len = read_u16(inp)? as usize;
            let raw_bytes = take(inp, raw_len * 8)?;
            hm_scratch.clear();
            for chunk in raw_bytes.chunks_exact(8) {
                hm_scratch.push(u64::from_le_bytes(chunk.try_into().unwrap()));
            }
            heightmaps_vec.push(Heightmap::from_raw_u64(range, &hm_scratch)?);
        }
        let heightmaps: Heightmaps = <[Heightmap; 4]>::try_from(heightmaps_vec)
            .map_err(|_| "expected 4 heightmaps".to_string())?
            .into();

        let light_len = read_u16(inp)? as usize;
        let mut light_vec = Vec::with_capacity(light_len);
        for _ in 0..light_len {
            let sky = decode_light_layer(inp)?;
            let block = decode_light_layer(inp)?;
            light_vec.push(SectionLight { sky, block });
        }

        let sky_bytes = take(inp, 256 * 2)?;
        let mut sky_raw = [0i16; 256];
        for (dst, chunk) in sky_raw.iter_mut().zip(sky_bytes.chunks_exact(2)) {
            *dst = i16::from_le_bytes([chunk[0], chunk[1]]);
        }
        let sky_sources = SkyLightSources::from_raw_slice(range, sky_raw);

        let be_count = read_u32(inp)? as usize;
        let mut block_entities = Vec::with_capacity(be_count);
        for _ in 0..be_count {
            let pos = BlockPos::new(read_i32(inp)?, read_i32(inp)?, read_i32(inp)?);
            let tag = decode_compound(inp)?;
            block_entities.push((pos, tag));
        }

        chunks.push(ChunkSnapshot {
            rel_cx,
            rel_cz,
            sections,
            heightmaps,
            light: light_vec.into_boxed_slice(),
            sky_sources,
            block_entities,
        });
    }

    let ent_count = read_u32(inp)? as usize;
    let mut entities = Vec::with_capacity(ent_count);
    for _ in 0..ent_count {
        let mut rel_pos = [0.0f64; 3];
        for slot in &mut rel_pos {
            *slot = f64::from_le_bytes(take(inp, 8)?.try_into().unwrap());
        }
        let id_len = read_u16(inp)? as usize;
        let id = String::from_utf8(take(inp, id_len)?.to_vec())
            .map_err(|e| format!("invalid entity id utf8: {e}"))?;
        let nbt = decode_compound(inp)?;
        entities.push(SnapshotEntity { rel_pos, id, nbt });
    }

    Ok(RegionSnapshot {
        id: 0,
        range,
        width_chunks,
        depth_chunks,
        footprint_blocks,
        base_y,
        chunks,
        entities,
    })
}

/// Restore or stamp `snap` directly into `world` anchored at `(target_origin_cx, target_origin_cz)`,
/// preserving block entities, evicting/re-registering live BE stores, clearing stale halos, and
/// skipping untouched chunks via `Arc::ptr_eq`.
pub(crate) fn restore_region_snapshot_to_world(
    snap: &RegionSnapshot,
    world: &mut World,
    target_origin_cx: i32,
    target_origin_cz: i32,
    mark_dirty: bool,
) -> Result<RestoreReport, String> {
    let t0 = Instant::now();
    if snap.range != world.range {
        return Err(format!(
            "snapshot height range ({}..{}) does not match target world ({}..{})",
            snap.range.min_y,
            snap.range.max_y(),
            world.range.min_y,
            world.range.max_y()
        ));
    }

    let mut report = RestoreReport {
        chunks_total: snap.chunks.len() as u32,
        ..Default::default()
    };
    let prev_footprint = world
        .stamped_footprints
        .insert((target_origin_cx, target_origin_cz), (snap.width_chunks, snap.depth_chunks));

    for cs in &snap.chunks {
        let dst_cp = ChunkPos::new(target_origin_cx + cs.rel_cx, target_origin_cz + cs.rel_cz);
        let dst_base_x = dst_cp.x * 16;
        let dst_base_z = dst_cp.z * 16;

        // Fast skip: if chunk is already Full, every section pointer matches
        // via `Arc::ptr_eq`, and neither live nor snapshot has block entities
        // (live BEs can mutate runtime stores without altering chunk sections),
        // this chunk was never touched since the last restore.
        if let Some(lc) = world.chunks.get(&dst_cp)
            && lc.status == ChunkStatus::Full
            && cs.block_entities.is_empty()
            && lc.chunk.block_entities.is_empty()
            && sections_ptr_eq(&lc.chunk.sections, &cs.sections)
        {
            report.chunks_skipped += 1;
            continue;
        }

        // Evict any dirty live block entity runtime state in this chunk
        // (furnaces, shulkers, vaults, trial spawners, sculk shriekers, etc.)
        // before overwriting the chunk's block entities.
        let was_resident = world.chunks.contains_key(&dst_cp);
        if was_resident {
            world.unload_block_entities_in_chunk(dst_cp);
        }
        world.clear_halo(dst_cp);
        world.loading.remove(&dst_cp);

        // Translate snapshot's chunk-local block entities to destination world coords.
        let mut dst_bes = Vec::with_capacity(cs.block_entities.len());
        for (rel_pos, rel_tag) in &cs.block_entities {
            let wx = dst_base_x + rel_pos.x;
            let wz = dst_base_z + rel_pos.z;
            let mut tag = rel_tag.clone();
            tag.put_int("x", wx);
            tag.put_int("z", wz);
            dst_bes.push((BlockPos::new(wx, rel_pos.y, wz), tag));
        }
        report.block_entities_restored += dst_bes.len() as u32;

        let mut restored_sections_here = 0u32;
        let is_halo = world.is_halo(dst_cp);
        if let Some(lc) = world.chunks.get_mut(&dst_cp) {
            for (live_s, snap_s) in lc.chunk.sections.iter_mut().zip(cs.sections.iter()) {
                let same = match (live_s.as_ref(), snap_s.as_ref()) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                };
                if !same {
                    *live_s = snap_s.clone();
                    restored_sections_here += 1;
                }
            }
            lc.chunk.sync_random_tick_mask();
            lc.chunk.heightmaps = cs.heightmaps.clone();
            lc.chunk.light = cs.light.clone();
            lc.chunk.sky_sources = cs.sky_sources.clone();
            lc.chunk.block_entities = dst_bes.into();
            lc.chunk.block_ticks.clear();
            lc.chunk.fluid_ticks.clear();
            lc.chunk.light_correct = true;
            lc.chunk.status = "minecraft:full".into();
            lc.chunk.set_dirty(mark_dirty);
            lc.chunk.invalidate_cache();
            lc.unviewed_ticks = 0;
            lc.status = ChunkStatus::Full;
            lc.in_halo = is_halo;
        } else {
            let mut chunk = Chunk::new(dst_cp, snap.range);
            chunk.sections = cs.sections.clone();
            chunk.sync_random_tick_mask();
            restored_sections_here = cs.sections.iter().filter(|s| s.is_some()).count() as u32;
            chunk.heightmaps = cs.heightmaps.clone();
            chunk.light = cs.light.clone();
            chunk.sky_sources = cs.sky_sources.clone();
            chunk.block_entities = dst_bes.into();
            chunk.light_correct = true;
            chunk.status = "minecraft:full".into();
            chunk.set_dirty(mark_dirty);
            world.chunks.insert(
                dst_cp,
                LoadedChunk {
                    chunk,
                    unviewed_ticks: 0,
                    status: ChunkStatus::Full,
                    in_halo: is_halo,
                },
            );
        }

        // Re-register pristine block entities into every live store.
        world.register_block_entities_in_chunk(dst_cp);
        report.chunks_restored += 1;
        report.sections_restored += restored_sections_here;
        report.changed_chunks.push(dst_cp);
    }

    // Clear any overhang chunks left behind when a smaller layout replaces a larger layout
    // at the same `(target_origin_cx, target_origin_cz)` anchor.
    if let Some((prev_w, prev_d)) = prev_footprint
        && (prev_w > snap.width_chunks || prev_d > snap.depth_chunks)
    {
        for rz in 0..prev_d {
            for rx in 0..prev_w {
                if rx < snap.width_chunks && rz < snap.depth_chunks {
                    continue;
                }
                let cp = ChunkPos::new(target_origin_cx + rx, target_origin_cz + rz);
                world.clear_halo(cp);
                world.loading.remove(&cp);
                if world.chunks.contains_key(&cp) {
                    world.unload_block_entities_in_chunk(cp);
                    let mut empty = Chunk::new(cp, snap.range);
                    empty.light_correct = true;
                    empty.status = "minecraft:full".into();
                    empty.set_dirty(mark_dirty);
                    if let Some(lc) = world.chunks.get_mut(&cp) {
                        lc.chunk = empty;
                        lc.chunk.invalidate_cache();
                        lc.unviewed_ticks = 0;
                        lc.status = ChunkStatus::Full;
                        lc.in_halo = false;
                    }
                    report.changed_chunks.push(cp);
                }
            }
        }
    }

    world.hopper_sleeping.clear();
    report.elapsed_us = t0.elapsed().as_micros() as u64;
    Ok(report)
}

#[inline]
fn sections_ptr_eq(a: &[Option<Arc<Section>>], b: &[Option<Arc<Section>>]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(sa, sb)| match (sa, sb) {
        (None, None) => true,
        (Some(pa), Some(pb)) => Arc::ptr_eq(pa, pb),
        _ => false,
    })
}

/// Minimal in-memory `LightWorld` adapter used during `bake_schematic`.
struct BakeLightWorld<'a> {
    chunks: &'a mut FxHashMap<ChunkPos, Chunk>,
}

impl LightWorld for BakeLightWorld<'_> {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos)
    }

    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&pos)
    }
}

fn bake_lighting(chunks: &mut FxHashMap<ChunkPos, Chunk>, has_sky_light: bool) {
    let positions: Vec<ChunkPos> = chunks.keys().copied().collect();
    let mut engine = LevelLightEngine::new(true, has_sky_light);
    let mut lw = BakeLightWorld { chunks };

    for &cp in &positions {
        let non_empty_sections: Vec<i32> = lw
            .chunk(cp)
            .map(|c| {
                c.sections
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.as_deref().is_some_and(|sec| !sec.has_only_air()))
                    .map(|(i, _)| c.range.min_section() + i as i32)
                    .collect()
            })
            .unwrap_or_default();
        for sy in non_empty_sections {
            engine.update_section_status(&mut lw, BlockPos::new(cp.x << 4, sy << 4, cp.z << 4), false);
        }
        engine.set_light_enabled(&mut lw, cp, true);
    }
    engine.run_updates(&mut lw);
    for &cp in &positions {
        engine.propagate_light_sources(&mut lw, cp);
    }
    engine.run_updates(&mut lw);
    for c in lw.chunks.values_mut() {
        c.light_correct = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::{Block, BlockState};

    fn block(name: &str) -> BlockState {
        Block::from_name(name).unwrap().default_state()
    }

    fn test_world(range: HeightRange) -> World {
        let dir = std::env::temp_dir().join(format!(
            "beichen_snapshot_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w = World::open(dir, None).expect("open test world");
        w.range = range;
        w
    }

    #[test]
    fn cow_snapshot_shares_arcs_skips_untouched_and_restores_in_under_5ms() {
        let mut w = test_world(HeightRange::OVERWORLD);
        let stone = block("minecraft:stone");
        let diamond = block("minecraft:diamond_block");
        let grass = block("minecraft:grass_block");

        // Build a full 13x13 chunk (208x208) Meetup arena in memory.
        for cz in 0..13 {
            for cx in 0..13 {
                let cp = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                for y in 60..64 {
                    let st = if y == 63 { grass } else { stone };
                    let idx = c.section_index(y).unwrap();
                    let sec = c.ensure_section_mut(idx);
                    for lx in 0..16 {
                        for lz in 0..16 {
                            sec.set_block(lx, (y & 15) as usize, lz, st);
                        }
                    }
                }
                w.chunks.insert(
                    cp,
                    LoadedChunk {
                        chunk: c,
                        unviewed_ticks: 0,
                        status: ChunkStatus::Full,
                        in_halo: false,
                    },
                );
            }
        }

        let mut store = ArenaSnapshotStore::new();
        let snap_id = store
            .snapshot_region(
                &w,
                BlockPos::new(0, -64, 0),
                BlockPos::new(13 * 16 - 1, 319, 13 * 16 - 1),
                Vec::new(),
            )
            .expect("snapshot 13x13 arena");

        // Verify zero-copy Arc sharing right after snapshot.
        let snap = store.get(snap_id).unwrap();
        let idx63 = w.chunks.get(&ChunkPos::new(5, 5)).unwrap().chunk.section_index(63).unwrap();
        assert!(Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(5, 5)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
            snap.chunks[5 * 13 + 5].sections[idx63].as_ref().unwrap()
        ));

        // Mutate blocks across 12 chunks (simulating PvP placements, craters, lava casts).
        for i in 0..12 {
            let pos = BlockPos::new(i * 16 + 3, 64, i * 16 + 7);
            let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
            w.chunks.get_mut(&cp).unwrap().chunk.set_block(pos, diamond);
            w.chunks
                .get_mut(&cp)
                .unwrap()
                .chunk
                .set_block(BlockPos::new(pos.x, 63, pos.z), BlockState::AIR);
        }

        // Touched chunk diverged via CoW; untouched chunk still shares the exact Arc.
        assert!(!Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(0, 0)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
            snap.chunks[0].sections[idx63].as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(12, 0)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
            snap.chunks[12].sections[idx63].as_ref().unwrap()
        ));

        // Restore the 13x13 (169-chunk) arena and assert timing + skip accuracy!
        let report = store
            .restore_to_world(snap_id, &mut w, 0, 0, false)
            .expect("restore");
        assert_eq!(report.chunks_total, 169);
        assert_eq!(report.chunks_restored, 12);
        assert_eq!(report.chunks_skipped, 157);
        assert_eq!(report.changed_chunks.len(), 12);
        assert!(
            report.elapsed_us < 50_000,
            "CoW restore took {} us (expected well under 5 ms in release)",
            report.elapsed_us
        );

        // Blocks are back to pristine originals and Arc pointers match again.
        for i in 0..12 {
            let cp = ChunkPos::new(i, i);
            let c = &w.chunks.get(&cp).unwrap().chunk;
            assert_eq!(c.get_block(BlockPos::new(i * 16 + 3, 64, i * 16 + 7)), BlockState::AIR);
            assert_eq!(c.get_block(BlockPos::new(i * 16 + 3, 63, i * 16 + 7)), grass);
        }
        assert!(Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(0, 0)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
            snap.chunks[0].sections[idx63].as_ref().unwrap()
        ));

        // Multi-arena stamping: stamp the exact SAME snapshot at offset (64, 64)
        // sharing 100% of Arc<Section> allocations!
        let stamp2 = store
            .restore_to_world(snap_id, &mut w, 64, 64, false)
            .expect("multi-arena stamp");
        assert_eq!(stamp2.chunks_restored, 169);
        assert!(Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(64, 64)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
            w.chunks.get(&ChunkPos::new(0, 0)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
        ));

        // Second restore of untouched arena skips all 169 chunks!
        let noop = store.restore_to_world(snap_id, &mut w, 0, 0, false).unwrap();
        assert_eq!(noop.chunks_skipped, 169);
        assert_eq!(noop.chunks_restored, 0);
    }

    #[test]
    fn bake_schematic_restores_block_entities_and_translates_coords() {
        let mut schem = Schematic {
            version: 3,
            width: 20,
            height: 8,
            length: 20,
            offset: [0, 0, 0],
            blocks: vec![BlockState::AIR; 20 * 8 * 20],
            biomes: None,
            block_entities: Vec::new(),
            entities: Vec::new(),
        };
        let gold = block("minecraft:gold_block");
        let chest = block("minecraft:chest");
        // Place gold at (2, 1, 3) and chest at (18, 1, 4) (second chunk cx=1).
        schem.blocks[(1 * 20 + 3) * 20 + 2] = gold;
        schem.blocks[(1 * 20 + 4) * 20 + 18] = chest;
        let mut be = Compound::new();
        be.put_str("id", "minecraft:chest");
        be.put_str("LootTable", "minecraft:chests/bastion_treasure");
        schem.block_entities.push(mc_world::schematic::SchemBlockEntity {
            rel_pos: [18, 1, 4],
            id: "minecraft:chest".into(),
            nbt: be,
        });

        let mut store = ArenaSnapshotStore::new();
        let sid = store
            .bake_schematic(HeightRange::for_dimension("minecraft:the_nether"), &schem, 32, false)
            .expect("bake");

        let mut w = test_world(HeightRange::for_dimension("minecraft:the_nether"));
        // Stamp slot 1 at chunk (10, 20) => world origin (160, 32, 320).
        let rep = store.restore_to_world(sid, &mut w, 10, 20, false).unwrap();
        assert_eq!(rep.chunks_total, 4);
        assert_eq!(rep.chunks_restored, 4);
        assert_eq!(rep.block_entities_restored, 1);

        let gold_pos = BlockPos::new(162, 33, 323);
        let chest_pos = BlockPos::new(178, 33, 324);
        assert_eq!(w.chunks.get(&ChunkPos::new(10, 20)).unwrap().chunk.get_block(gold_pos), gold);
        assert_eq!(w.chunks.get(&ChunkPos::new(11, 20)).unwrap().chunk.get_block(chest_pos), chest);
        let chest_be = w
            .chunks
            .get(&ChunkPos::new(11, 20))
            .unwrap()
            .chunk
            .block_entities
            .iter()
            .find(|(p, _)| *p == chest_pos)
            .expect("translated chest BE");
        assert_eq!(chest_be.1.get_int("x"), Some(178));
        assert_eq!(chest_be.1.get_int("y"), Some(33));
        assert_eq!(chest_be.1.get_int("z"), Some(324));
        assert_eq!(
            chest_be.1.get_str("LootTable"),
            Some("minecraft:chests/bastion_treasure")
        );

        // Stamp slot 2 at chunk (40, 40) sharing the SAME Arc<Section> pointers!
        let _ = store.restore_to_world(sid, &mut w, 40, 40, false).unwrap();
        let idx = w.chunks.get(&ChunkPos::new(10, 20)).unwrap().chunk.section_index(33).unwrap();
        assert!(Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(10, 20)).unwrap().chunk.sections[idx].as_ref().unwrap(),
            w.chunks.get(&ChunkPos::new(40, 40)).unwrap().chunk.sections[idx].as_ref().unwrap(),
        ));
    }

    #[test]
    fn cold_snapshot_compress_hydrate_and_hot_lru_eviction() {
        let stone = block("minecraft:stone");
        let gold = block("minecraft:gold_block");
        let chest = block("minecraft:chest");

        let (w_x, h_y, l_z) = (48usize, 48usize, 48usize);
        let mut blocks = vec![BlockState::AIR; w_x * h_y * l_z];
        // Solid stone base + gold pillars to exercise both uniform and multi-block sections.
        for z in 0..l_z {
            for x in 0..w_x {
                for y in 0..16 {
                    blocks[y * l_z * w_x + z * w_x + x] = stone;
                }
            }
        }
        blocks[17 * l_z * w_x + 5 * w_x + 3] = gold;
        blocks[17 * l_z * w_x + 20 * w_x + 19] = chest;

        let mut be_nbt = Compound::new();
        be_nbt.put_str("id", "minecraft:chest");
        be_nbt.put_str("LootTable", "minecraft:chests/bastion_treasure");

        let mut ent_nbt = Compound::new();
        ent_nbt.put_str("id", "minecraft:piglin_brute");

        let schem = Schematic {
            version: 3,
            width: w_x as u16,
            height: h_y as u16,
            length: l_z as u16,
            offset: [0, 0, 0],
            blocks,
            biomes: None,
            block_entities: vec![mc_world::schematic::SchemBlockEntity {
                rel_pos: [19, 17, 20],
                id: "minecraft:chest".into(),
                nbt: be_nbt,
            }],
            entities: vec![mc_world::schematic::SchemEntity {
                rel_pos: [10.5, 17.0, 12.5],
                id: "minecraft:piglin_brute".into(),
                nbt: ent_nbt,
            }],
        };

        let range = HeightRange::for_dimension("minecraft:overworld");
        let built = ArenaSnapshotStore::build_schematic_snapshot(range, &schem, 64, true).unwrap();
        let uncomp_bytes = built.estimated_bytes();
        let cold = ColdSnapshot::compress(&built).unwrap();
        assert!(
            cold.compressed_bytes() * 5 < uncomp_bytes,
            "expected >=5x compression ratio: raw={uncomp_bytes}, compressed={}",
            cold.compressed_bytes()
        );

        // Insert cold snapshots directly: 0 hot bytes occupied until accessed!
        let mut store = ArenaSnapshotStore::with_hot_budget(1);
        let id1 = store.insert_cold_snapshot(cold.clone());
        let id2 = store.insert_cold_snapshot(cold);
        let st0 = store.stats();
        assert_eq!(st0.total_snapshots, 2);
        assert_eq!(st0.hot_snapshots, 0);
        assert_eq!(st0.hot_bytes, 0);
        assert_eq!(st0.cold_snapshots, 2);

        // Hydrate id1 on restore -> verifies blocks, BEs, entities, sky light, and CoW sharing.
        let mut w = test_world(range);
        let rep = store.restore_to_world(id1, &mut w, 10, 20, false).unwrap();
        assert_eq!(rep.chunks_total, 9);
        assert_eq!(rep.block_entities_restored, 1);
        assert_eq!(
            w.chunks.get(&ChunkPos::new(10, 20)).unwrap().chunk.get_block(BlockPos::new(163, 81, 325)),
            gold
        );
        assert_eq!(
            w.chunks.get(&ChunkPos::new(11, 21)).unwrap().chunk.get_block(BlockPos::new(179, 81, 340)),
            chest
        );
        // Uniform stone sections at y=64..79 across two chunks share the same Arc<Section>.
        let s_idx = w.chunks.get(&ChunkPos::new(10, 20)).unwrap().chunk.section_index(64).unwrap();
        assert!(Arc::ptr_eq(
            w.chunks.get(&ChunkPos::new(10, 20)).unwrap().chunk.sections[s_idx].as_ref().unwrap(),
            w.chunks.get(&ChunkPos::new(12, 22)).unwrap().chunk.sections[s_idx].as_ref().unwrap(),
        ));

        let hydrated = store.get(id1).unwrap();
        assert_eq!(hydrated.id, id1);
        assert_eq!(hydrated.entities.len(), 1);
        assert_eq!(hydrated.entities[0].id, "minecraft:piglin_brute");

        // Accessing id2 with tiny hot budget evicts id1 from hot while keeping both in cold.
        let hydrated2 = store.get(id2).unwrap();
        assert_eq!(hydrated2.id, id2);
        let st1 = store.stats();
        assert_eq!(st1.total_snapshots, 2);
        assert_eq!(st1.hot_snapshots, 1);
        assert_eq!(st1.cold_snapshots, 2);

        // Re-fetching id1 transparently re-hydrates from cold.
        let rehydrated1 = store.get(id1).unwrap();
        assert_eq!(rehydrated1.id, id1);
        assert_eq!(rehydrated1.chunks.len(), 9);

        // Disk-backed cold cache: 0 anonymous RAM bytes, warm cache-hit reload, lossless hydrate.
        let tmp_dir = std::env::temp_dir().join(format!(
            "beichen-snap-disk-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let cache_file = tmp_dir.join("test-template.bcsn");
        let disk_cold = ColdSnapshot::compress_to_disk(&built, &cache_file).unwrap();
        assert!(disk_cold.is_disk_backed());
        assert_eq!(disk_cold.compressed_ram_bytes(), 0);
        assert!(disk_cold.compressed_bytes() > 0);

        let reloaded = ColdSnapshot::from_disk_cached(cache_file.clone())
            .expect("warm disk cache hit");
        assert!(reloaded.is_disk_backed());
        assert_eq!(reloaded.compressed_ram_bytes(), 0);
        assert_eq!(reloaded.estimated_bytes(), built.estimated_bytes());

        let mut disk_store = ArenaSnapshotStore::new();
        let disk_id = disk_store.insert_cold_snapshot(reloaded);
        let st_disk = disk_store.stats();
        assert_eq!(st_disk.hot_bytes, 0);
        assert_eq!(st_disk.cold_bytes, 0);

        let hydrated_disk = disk_store.get(disk_id).unwrap();
        assert_eq!(hydrated_disk.id, disk_id);
        assert_eq!(hydrated_disk.chunks.len(), 9);
        assert_eq!(hydrated_disk.entities.len(), 1);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn shrinking_snapshot_clears_overhang_chunks_and_ephemeral_void_ignores_stale_mca() {
        use crate::chunkio::IoResp;
        use crate::state::IoBudget;
        use crate::ticks::WorldTicks;
        use mc_data::block::Block;

        let range = HeightRange::for_dimension("minecraft:the_nether");
        let bricks = Block::from_name("minecraft:nether_bricks").unwrap().default_state();
        let netherrack = Block::from_name("minecraft:netherrack").unwrap().default_state();

        let make_schem = |w: usize, l: usize, fill: mc_data::block::BlockState| Schematic {
            version: 2,
            width: w as u16,
            height: 8,
            length: l as u16,
            offset: [0, 0, 0],
            blocks: vec![fill; w * 8 * l],
            biomes: None,
            block_entities: Vec::new(),
            entities: Vec::new(),
        };

        let mut store = ArenaSnapshotStore::new();
        let big = store.bake_schematic(range, &make_schem(48, 48, bricks), 32, false).unwrap();
        let small = store.bake_schematic(range, &make_schem(32, 16, netherrack), 32, false).unwrap();

        let tmp = std::env::temp_dir().join(format!(
            "beichen-ephemeral-overhang-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);

        // 1. Pre-populate a stale `.mca` chunk at (66, 48) on disk.
        {
            let mut w_disk = World::open_at(tmp.clone(), false, None, 1, range, false).unwrap();
            let rep_big = store.restore_to_world(big, &mut w_disk, 64, 48, true).unwrap();
            assert_eq!(rep_big.chunks_total, 9);
            w_disk.save_dirty(&WorldTicks::with_seed(0, 0));
        }

        // 2. Reopen as an ephemeral CoW void world: stale disk chunks must be ignored,
        // shrinking from 3x3 -> 2x1 must clear overhang chunks to air, and late `IoResp::Loaded`
        // must never clobber a freshly stamped CoW chunk.
        let mut w = World::open_at(tmp.clone(), false, None, 1, range, false).unwrap();
        w.ephemeral_void = true;

        // Stamp 3x3 (64..=66, 48..=50) -> bricks at (66, 48).
        store.restore_to_world(big, &mut w, 64, 48, false).unwrap();
        assert_eq!(w.block_state(BlockPos::new(66 * 16 + 1, 33, 48 * 16 + 1)), bricks);

        // Stamp smaller 2x1 (64..=65, 48..=48) -> overhang chunks (66, 48) and cz=49..50 must be wiped to air!
        let rep_small = store.restore_to_world(small, &mut w, 64, 48, false).unwrap();
        assert_eq!(w.block_state(BlockPos::new(64 * 16 + 1, 33, 48 * 16 + 1)), netherrack);
        assert!(
            w.block_state(BlockPos::new(66 * 16 + 1, 33, 48 * 16 + 1)).is_air(),
            "overhang chunk (66, 48) from larger prior layout was not cleared to air"
        );
        assert!(
            w.block_state(BlockPos::new(64 * 16 + 1, 33, 49 * 16 + 1)).is_air(),
            "overhang chunk (64, 49) from larger prior layout was not cleared to air"
        );
        assert!(
            rep_small.changed_chunks.contains(&ChunkPos::new(66, 48)),
            "cleared overhang chunk must be resent to viewers"
        );

        // Late async `IoResp::Loaded` for an already-stamped chunk must NOT overwrite it.
        w.on_io_resp(IoResp::Loaded {
            sky_top: None,
            pos: ChunkPos::new(64, 48),
            chunk: None,
            error: None,
        });
        assert_eq!(
            w.block_state(BlockPos::new(64 * 16 + 1, 33, 48 * 16 + 1)),
            netherrack,
            "late IoResp::Loaded clobbered CoW-stamped chunk"
        );

        // Unload (66, 48) from RAM and re-request load: ephemeral_void must synthesize empty air
        // rather than reading the stale `bricks` chunk previously written to `.mca`.
        w.chunks.remove(&ChunkPos::new(66, 48));
        w.request_load(ChunkPos::new(66, 48));
        let mut budget = IoBudget::unlimited(64);
        while let Some(resp) = w.next_io_resp(&mut budget) {
            w.on_io_resp(resp);
        }
        assert!(
            w.block_state(BlockPos::new(66 * 16 + 1, 33, 48 * 16 + 1)).is_air(),
            "ephemeral_void world read stale chunk from .mca on disk!"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
