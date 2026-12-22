//! Live-generation cache: the proto-chunk store behind the generator's
//! per-status work (`ChunkMap`'s chunk holder map + `ChunkGenerationTask`
//! scheduling, reduced to a status-staircase per chunk).
//!
//! One [`GenEntry`] per chunk position:
//!
//! - `status`: the staircase (`ChunkStatusTasks`) — `New` → `Empty` → … →
//!   `Features`. A step body runs with the entry's own lock held, so exactly
//!   one worker computes a given status of a given chunk.
//! - `shell`: the structure starts, published as an `Arc` when
//!   `STRUCTURE_STARTS` completes. Other chunks clone the `Arc` under a brief
//!   lock and read it without holding this entry (`StructureManager`'s
//!   cross-chunk start lookups).
//! - `core`: the proto chunk, allocated at `BIOMES` (see [`CoreSlot`]).
//! - `noise`: the `NoiseChunk` built at `NOISE` and reused by the
//!   `SURFACE`/`CARVERS` steps (`ProtoChunk.getOrCreateNoiseChunk`); dropped
//!   when `CARVERS` completes (no later step reads it).
//! - `blender`: read by `NOISE` only; dropped when `NOISE` completes.
//!
//! The decoration passes (the `FEATURES` write radius is 1) are additionally
//! gated by [`GenCache::claim_decoration`]: each center's pass runs exactly
//! once, and a job that needs a neighbour's pass waits for it — so a
//! delivered chunk's block content is final.
//!
//! # Memory
//!
//! The live server never evicts an entry: a decoration pass writes into its
//! neighbours and the claim order is not canonical, so dropping information
//! would change terrain. Instead the cache bounds its *proto* memory in three
//! lossless steps, driven by [`GenCache::maintain`] from the generator's maintenance thread:
//!
//! 1. **Compress cold cores.** A core nobody touched for [`MemoryPolicy::cold_after`]
//!    maintenance epochs and not running a step is packed: its block and biome
//!    arrays, both heightmap sets, its carving mask, its pending ticks and its
//!    post-processing marks are deflated into one image. Only the block
//!    entities, entities and structure data stay as [`CoreResidue`]. Every
//!    access goes through [`CoreSlot::hot_mut`], which inflates under the
//!    entry lock.
//! 2. **Spill over budget.** Packed images beyond [`MemoryPolicy::budget_bytes`]
//!    are appended to a per-cache spill file (the in-memory index lives in the
//!    slot, [`CoreSlot::Spilled`]) and read back on access. Sparse spill files
//!    are compacted when most of their bytes are dead.
//! 3. **Retire finished cores.** See [`GenCache::note_delivered`]: a core whose
//!    whole [`DECO_READ_RADIUS`] neighbourhood is delivered can never be read
//!    or written again, so its proto chunk is dropped and the entry keeps only
//!    a stub (status, shell, refs).

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[cfg(test)]
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Compound;
use parking_lot::{Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::carver::CarvingMask;
use crate::chunk::ProtoChunkSections;
use crate::chunkgen::status::ChunkStatus;
use crate::feature::region::{FeatureChunk, LiveHeightmaps};
use crate::noise_chunk::NoiseChunk;
use crate::structure::world::GeneratedEntity;
use crate::structure::{GenStructureChunk, StructureStart};

/// Per-entry status (`ChunkMap`'s `GenerationChunkHolder.startedWork` +
/// futures, collapsed: the staircase only ever advances).
pub enum EntryStatus {
    /// No core yet; the first worker claims `EMPTY`.
    New,
    /// A step body with this target status is executing.
    Running(ChunkStatus),
    /// Every status up to and including this one is computed.
    Done(ChunkStatus),
    /// A step body panicked; waiters fail fast instead of hanging.
    Failed(String),
}

impl EntryStatus {
    /// Highest completed status index, `0` for `New` (only `EMPTY` is
    /// index 0), `None` for `Running`/`Failed`.
    pub fn done_index(&self) -> Option<u8> {
        match self {
            EntryStatus::New => None,
            EntryStatus::Done(s) => Some(s.index()),
            EntryStatus::Running(_) | EntryStatus::Failed(_) => None,
        }
    }
}

/// The structure starts of one chunk (`ChunkAccess.structureStarts`),
/// immutable once published (`STRUCTURE_STARTS` done).
pub struct GenShell {
    pub pos: ChunkPos,
    pub starts: FxHashMap<String, Arc<Mutex<StructureStart>>>,
}

/// The chunk-radius reach of the decoration passes into other chunks' proto
/// data: `CacheReads` answers the feature code's out-of-region reads and
/// writes (`OuterReads`), whose range is the FEATURES step's accumulated
/// dependency radius. That radius is 8: the step requires `STRUCTURE_STARTS`
/// at radius 8 (`status.rs`, `GENERATION_PYRAMID`), and vanilla's
/// `ChunkStatus.FEATURES` range is 8 too (`WorldGenRegion` reads beyond it
/// throw). The write radius is 1 (`blockStateWriteRadius`).
pub const DECO_READ_RADIUS: i32 = 8;

/// Number of chunk positions in one retirement neighbourhood.
const BALL_LEN: u16 = ((2 * DECO_READ_RADIUS + 1) * (2 * DECO_READ_RADIUS + 1)) as u16;

/// The proto chunk of one entry, in the form the cache currently holds it.
pub enum CoreSlot {
    /// No proto chunk (before `BIOMES`).
    None,
    /// Uncompressed. `touched` is the maintenance epoch of the last access.
    Hot { chunk: Box<FeatureChunk>, touched: u64 },
    /// Losslessly deflated image in memory: block and biome arrays, both heightmap sets, the carving mask,
    /// pending ticks and post-processing marks ([`encode_core`]).
    Packed { image: Vec<u8>, residue: Box<CoreResidue>, touched: u64 },
    /// The packed image lives in the spill file under `id` (its byte range is in the spill index).
    Spilled { id: u64, residue: Box<CoreResidue>, touched: u64 },
    /// Dropped: the position's whole [`DECO_READ_RADIUS`] neighbourhood is
    /// delivered, so no decoration pass can read or write this proto chunk
    /// again. Only the stub of the entry remains.
    Retired,
}

/// What the packed image does not cover, kept as it was: block entities,
/// entities and structure data. Their NBT and structure payloads are not
/// plain arrays, and they are usually empty or tiny for a chunk.
pub struct CoreResidue {
    block_entities: FxHashMap<BlockPos, Compound>,
    entities: Vec<GeneratedEntity>,
    structure: GenStructureChunk,
    /// [`CoreResidue::owned_bytes`], measured once when the residue is built.
    bytes: usize,
}

impl CoreResidue {
    /// Bytes this residue owns: its inline size (the `Box` allocation) plus
    /// the table, string and list capacities it holds. Nested NBT payloads and
    /// the `Arc`-shared structure starts are not walked, so this is a floor for
    /// a chunk that carries them. Measured once, at encode time, into [`CoreResidue::bytes`].
    fn owned_bytes(&self) -> usize {
        use std::mem::size_of;
        let table = |cap: usize, entry: usize| cap * (entry + 1);
        size_of::<Self>()
            + table(self.block_entities.capacity(), size_of::<(BlockPos, Compound)>())
            + self.entities.capacity() * size_of::<GeneratedEntity>()
            + self.entities.iter().map(|e| e.type_id.capacity()).sum::<usize>()
            + table(self.structure.starts.capacity(), size_of::<(String, Arc<Mutex<StructureStart>>)>())
            + self.structure.starts.keys().map(|k| k.capacity()).sum::<usize>()
            + table(self.structure.references.capacity(), size_of::<(String, Vec<i64>)>())
            + self
                .structure
                .references
                .iter()
                .map(|(k, v)| k.capacity() + v.capacity() * size_of::<i64>())
                .sum::<usize>()
    }
}

/// Which accounting bucket a slot belongs to, with the bytes it adds to the byte counters.
#[derive(Clone, Copy)]
enum Kind {
    Hot,
    /// A packed image and the residue beside it.
    Packed {
        image: u64,
        residue: u64,
    },
    /// A spilled image (its bytes live in the spill file) and the residue beside it.
    Spilled {
        residue: u64,
    },
    Other,
}

impl CoreSlot {
    fn kind(&self) -> Kind {
        match self {
            CoreSlot::Hot { .. } => Kind::Hot,
            CoreSlot::Packed { image, residue, .. } => Kind::Packed {
                image: image.len() as u64,
                residue: residue.bytes as u64,
            },
            CoreSlot::Spilled { residue, .. } => Kind::Spilled {
                residue: residue.bytes as u64,
            },
            CoreSlot::None | CoreSlot::Retired => Kind::Other,
        }
    }

    /// Holds a proto chunk (in any form).
    fn present(&self) -> bool {
        matches!(self, CoreSlot::Hot { .. } | CoreSlot::Packed { .. } | CoreSlot::Spilled { .. })
    }

    /// The position's core was retired (see [`GenCache::note_delivered`]).
    pub fn is_retired(&self) -> bool {
        matches!(self, CoreSlot::Retired)
    }

    /// The proto chunk when it is already hot. Readers that need a core call
    /// [`Self::hot_mut`] first; this is for code that has inflated it.
    pub fn hot(&self) -> Option<&FeatureChunk> {
        match self {
            CoreSlot::Hot { chunk, .. } => Some(chunk.as_ref()),
            _ => None,
        }
    }

    /// The proto chunk when it is hot, without touching the epoch.
    pub fn hot_loaded_mut(&mut self) -> Option<&mut FeatureChunk> {
        match self {
            CoreSlot::Hot { chunk, .. } => Some(chunk.as_mut()),
            _ => None,
        }
    }

    /// The proto chunk, inflated under the caller's entry lock. `None` before
    /// `BIOMES`. Panics on a retired core: the retirement invariant says no
    /// pass can reach one, so such an access is a bug, not a state to paper
    /// over.
    pub fn hot_mut(&mut self, acct: &CoreAccounting) -> Option<&mut FeatureChunk> {
        let needs_inflate = match self {
            CoreSlot::None => return None,
            CoreSlot::Retired => panic!(
                "generator cache: a retired proto chunk was accessed; a decoration pass reached a \
                 neighbourhood that was already delivered (retirement invariant violated)"
            ),
            CoreSlot::Hot { .. } => false,
            CoreSlot::Packed { .. } | CoreSlot::Spilled { .. } => true,
        };
        if needs_inflate {
            self.inflate(acct);
        }
        let epoch = acct.epoch();
        match self {
            CoreSlot::Hot { chunk, touched } => {
                *touched = epoch;
                Some(chunk.as_mut())
            }
            _ => None,
        }
    }

    /// Packed or spilled → hot. The image is decoded in full before the slot
    /// changes, so an error leaves the slot untouched.
    fn inflate(&mut self, acct: &CoreAccounting) {
        let old = std::mem::replace(self, CoreSlot::None);
        let (chunk, touched) = match old {
            CoreSlot::Packed { image, residue, touched } => {
                acct.count(
                    Kind::Packed {
                        image: image.len() as u64,
                        residue: residue.bytes as u64,
                    },
                    false,
                );
                (decode_core(&image, *residue), touched)
            }
            CoreSlot::Spilled { id, residue, touched } => {
                acct.count(
                    Kind::Spilled {
                        residue: residue.bytes as u64,
                    },
                    false,
                );
                let image = acct.take_spill(id);
                (decode_core(&image, *residue), touched)
            }
            other => {
                *self = other;
                return;
            }
        };
        acct.count(Kind::Hot, true);
        *self = CoreSlot::Hot { chunk: Box::new(chunk), touched };
    }

    /// Hot → packed (in memory). A no-op for any other slot.
    fn compress(&mut self, acct: &CoreAccounting) {
        let old = std::mem::replace(self, CoreSlot::None);
        let (chunk, touched) = match old {
            CoreSlot::Hot { chunk, touched } => (chunk, touched),
            other => {
                *self = other;
                return;
            }
        };
        acct.count(Kind::Hot, false);
        let (image, residue) = encode_core(*chunk);
        acct.count(
            Kind::Packed {
                image: image.len() as u64,
                residue: residue.bytes as u64,
            },
            true,
        );
        *self = CoreSlot::Packed { image, residue: Box::new(residue), touched };
    }

    /// Packed → spilled. On a write error the slot stays packed.
    fn spill(&mut self, acct: &CoreAccounting) -> io::Result<()> {
        let old = std::mem::replace(self, CoreSlot::None);
        match old {
            CoreSlot::Packed { image, residue, touched } => {
                let packed = Kind::Packed {
                    image: image.len() as u64,
                    residue: residue.bytes as u64,
                };
                let spilled = Kind::Spilled {
                    residue: residue.bytes as u64,
                };
                match acct.put_spill(&image) {
                    Ok(id) => {
                        acct.count(packed, false);
                        acct.count(spilled, true);
                        *self = CoreSlot::Spilled { id, residue, touched };
                        Ok(())
                    }
                    Err(e) => {
                        *self = CoreSlot::Packed { image, residue, touched };
                        Err(e)
                    }
                }
            }
            other => {
                *self = other;
                Ok(())
            }
        }
    }
}

/// One chunk's cache slot.
pub struct EntryState {
    pub status: EntryStatus,
    /// The proto chunk (`ProtoChunk`), allocated at `BIOMES`. Access through
    /// [`CoreSlot::hot_mut`] (or [`Self::feature_chunk_mut`]) under this lock.
    pub core: CoreSlot,
    /// The chunk's `NoiseChunk` (`ProtoChunk.getOrCreateNoiseChunk`),
    /// allocated at `NOISE` and reused by `SURFACE`/`CARVERS`.
    pub noise: Option<Box<NoiseChunk>>,
    /// The chunk's blender (`Blender.of` over the world's old chunks), computed at `BIOMES` and read by
    /// `NOISE`. `None` for a chunk with no old chunk in its blend radius, or when the driver has no source.
    pub blender: Option<Box<crate::blender::Blender>>,
}

impl EntryState {
    fn new() -> Self {
        Self {
            status: EntryStatus::New,
            core: CoreSlot::None,
            noise: None,
            blender: None,
        }
    }

    /// The proto chunk, inflated; panics when the status staircase has not
    /// reached `BIOMES` yet (callers ensure that through the pyramid).
    pub fn feature_chunk_mut(&mut self, acct: &CoreAccounting) -> &mut FeatureChunk {
        self.core
            .hot_mut(acct)
            .expect("proto chunk requested before the BIOMES status")
    }

    /// Shared-reference form of [`Self::feature_chunk_mut`].
    pub fn feature_chunk(&mut self, acct: &CoreAccounting) -> &FeatureChunk {
        self.feature_chunk_mut(acct)
    }

    /// Installs the proto chunk of this position (the `BIOMES` step, or an old chunk's stored content).
    pub fn set_core(&mut self, acct: &CoreAccounting, pos: ChunkPos, chunk: FeatureChunk) {
        let touched = acct.epoch();
        self.replace_core(acct, pos, CoreSlot::Hot { chunk: Box::new(chunk), touched });
    }

    /// Replaces the core slot, keeping the byte accounting, the spill index
    /// and the live set in step with it.
    fn replace_core(&mut self, acct: &CoreAccounting, pos: ChunkPos, new: CoreSlot) {
        let old = std::mem::replace(&mut self.core, CoreSlot::None);
        acct.count(old.kind(), false);
        if let CoreSlot::Spilled { id, .. } = &old {
            acct.discard_spill(*id);
        }
        {
            let key = pack(pos);
            let mut live = acct.live_shard(key).map.lock();
            if new.present() {
                live.insert(key);
            } else {
                live.remove(&key);
            }
        }
        acct.count(new.kind(), true);
        if new.is_retired() {
            acct.retired.fetch_add(1, Ordering::Relaxed);
        }
        self.core = new;
    }

    /// Retires the proto chunk and the step-only data (see [`GenCache::note_delivered`]). The entry's `shell` and `refs`
    /// stay: they are the chunk's structure record, and readers answer from them after delivery (`shell`,
    /// `with_references` and `generated_starts` for spawning, `/locate` and the structure queries of
    /// `structure_piece_at`). Releasing them would turn a recorded answer into "not computed", so they are kept.
    fn retire(&mut self, acct: &CoreAccounting, pos: ChunkPos) {
        self.noise = None;
        self.blender = None;
        self.replace_core(acct, pos, CoreSlot::Retired);
    }
}

/// One chunk's cache slot.
pub struct GenEntry {
    pub pos: ChunkPos,
    pub lock: Mutex<EntryState>,
    pub cond: Condvar,
    /// Earlier status futures stay complete while a later body holds `lock`.
    /// Zero means no completed body; otherwise the completed status index + 1.
    completed: AtomicU8,
    /// Immutable structure record, independent of the mutable terrain lock.
    pub(super) shell: OnceLock<Arc<GenShell>>,
    /// Immutable structure references (`STRUCTURE_REFERENCES`), independent of the
    /// mutable terrain lock so `NATURAL_SPAWN` probes never wait on a worker
    /// running `NOISE`/`SURFACE`/`CARVERS`/`FEATURES`. `Some(None)` = empty refs.
    pub(super) refs: OnceLock<Option<Arc<FxHashMap<String, Vec<i64>>>>>,
    /// Atomic once-flag for `note_delivered` deduplication (`EG1`).
    delivered: AtomicBool,
    /// Atomic delivered count inside this entry's `DECO_READ_RADIUS` ball (`EG1`).
    /// Only the final delivery (`prev + 1 == BALL_LEN`) takes `entry.lock` to retire.
    ball_delivered: AtomicU16,
    /// The decoration footprint lock (`GenCache::footprint`), held by a pass
    /// for its whole run over the 5×5 around its centre. A pass takes write
    /// locks on its inner 3×3 and read locks on its outer ring in ascending
    /// `(z, x)` order so equal-phase passes sharing only a read-only border
    /// execute concurrently without blocking each other.
    pub footprint: RwLock<()>,
}

impl GenEntry {
    fn new(pos: ChunkPos) -> Self {
        Self {
            pos,
            lock: Mutex::new(EntryState::new()),
            cond: Condvar::new(),
            completed: AtomicU8::new(0),
            shell: OnceLock::new(),
            refs: OnceLock::new(),
            delivered: AtomicBool::new(false),
            ball_delivered: AtomicU16::new(0),
            footprint: RwLock::new(()),
        }
    }

    /// `GenerationChunkHolder.scheduleChunkGenerationTask`
    /// (`GenerationChunkHolder`):
    /// a completed earlier future is readable without waiting for later work.
    pub(super) fn completed_at_least(&self, status: ChunkStatus) -> bool {
        self.completed.load(Ordering::Acquire) > status.index()
    }

    /// `GenerationChunkHolder.completeFuture`
    /// (`GenerationChunkHolder`):
    /// publish successful completion only, after the step's data is installed.
    pub(super) fn complete(&self, status: ChunkStatus) {
        self.completed.store(status.index() + 1, Ordering::Release);
    }

    /// Current status snapshot.
    pub fn observe(&self) -> StatusView {
        let st = self.lock.lock();
        match &st.status {
            EntryStatus::New => StatusView::New,
            EntryStatus::Running(s) => StatusView::Running(*s),
            EntryStatus::Done(s) => StatusView::Done(*s),
            EntryStatus::Failed(e) => StatusView::Failed(e.clone()),
        }
    }
}

#[cfg(test)]
mod completed_dependency_tests {
    use super::*;

    /// Vanilla keeps each earlier status future complete while a later body
    /// runs (`GenerationChunkHolder`). The held terrain
    /// lock models a long NOISE/SURFACE body; it must not gate earlier data.
    #[test]
    fn completed_dependency_does_not_wait_for_later_terrain() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let pos = ChunkPos::new(0, 0);
        let entry = cache.entry(pos);
        assert!(!entry.completed_at_least(ChunkStatus::StructureStarts));
        entry.complete(ChunkStatus::Biomes);
        assert!(!entry.completed_at_least(ChunkStatus::Noise));
        let mut terrain = entry.lock.lock();
        terrain.status = EntryStatus::Running(ChunkStatus::Noise);
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut driver = crate::chunkgen::GenDriver::new(cache, "overworld", None, -64, 384);
            let result = driver.ensure_complete(pos, ChunkStatus::StructureStarts)
                .and_then(|()| driver.ensure(pos, ChunkStatus::Biomes));
            tx.send(result).unwrap();
        });
        // Deadlock guard only: release the lock even on regression so the
        // reader can finish instead of leaking a permanently parked thread.
        let result = rx.recv_timeout(Duration::from_secs(120));
        drop(terrain);
        reader.join().unwrap();
        result.expect("completed dependencies waited on a later terrain body").unwrap();
    }

    #[test]
    fn published_shell_does_not_wait_for_later_terrain() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let pos = ChunkPos::new(-4, 7);
        let entry = cache.entry(pos);
        assert!(cache.shell(pos).is_none());
        let shell = Arc::new(GenShell { pos, starts: FxHashMap::default() });
        assert!(entry.shell.set(shell.clone()).is_ok());
        entry.complete(ChunkStatus::StructureStarts);
        let mut terrain = entry.lock.lock();
        terrain.status = EntryStatus::Running(ChunkStatus::Surface);
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let published = cache.shell(pos).expect("published structure record");
            assert!(Arc::ptr_eq(&published, &shell));
            assert_eq!(cache.generated_starts(pos), Some(Vec::new()));
            tx.send(()).unwrap();
        });
        let result = rx.recv_timeout(Duration::from_secs(120));
        drop(terrain);
        reader.join().unwrap();
        result.expect("published starts waited on a later terrain body");
    }

    #[test]
    fn published_refs_do_not_wait_for_later_terrain() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let pos = ChunkPos::new(5, -9);
        let entry = cache.entry(pos);
        assert!(cache.with_references(pos, |r| r.len()).is_none());
        let mut refs = FxHashMap::default();
        refs.insert("minecraft:fortress".to_string(), vec![pack(pos)]);
        assert!(cache.publish_refs(&entry, refs));
        entry.complete(ChunkStatus::StructureReferences);
        let mut terrain = entry.lock.lock();
        terrain.status = EntryStatus::Running(ChunkStatus::Noise);
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let count = cache
                .with_references(pos, |r| r.get("minecraft:fortress").map_or(0, Vec::len))
                .expect("published structure references");
            assert_eq!(count, 1);
            tx.send(()).unwrap();
        });
        let result = rx.recv_timeout(Duration::from_secs(120));
        drop(terrain);
        reader.join().unwrap();
        result.expect("published references waited on a later terrain body");
    }
}

/// Snapshot of an entry's status (see [`GenEntry::observe`]).
pub enum StatusView {
    New,
    Running(ChunkStatus),
    Done(ChunkStatus),
    Failed(String),
}

/// Decoration-pass bookkeeping: one claim per center chunk.
pub enum DecoState {
    Running,
    Done,
}

/// The decoration passes that will ever run (see [`DecoOrder::PhaseOrdered`]):
/// an inclusive chunk-position box around the requested area, grown by one —
/// `decorate_neighbourhood` claims exactly `requested ⊕ 1`.
#[derive(Clone, Copy)]
pub struct DecoBounds {
    pub x0: i32,
    pub x1: i32,
    pub z0: i32,
    pub z1: i32,
}

impl DecoBounds {
    pub fn contains(self, pos: ChunkPos) -> bool {
        pos.x >= self.x0 && pos.x <= self.x1 && pos.z >= self.z0 && pos.z <= self.z1
    }
}

/// How decoration passes are ordered (see `GenDriver::run_pass_ordered`).
#[derive(Clone, Copy)]
pub enum DecoOrder {
    /// Claim-or-wait: whichever worker claims a pass runs it. This is
    /// vanilla's schedule semantics — vanilla orders no two neighbouring
    /// `FEATURES` tasks (`ChunkStatusTasks`) — and the live
    /// server keeps it (zero change to runtime chunk generation).
    ClaimOrWait,
    /// Deterministic phase order, clipped to `bounds`: reproducible output on
    /// demand (`beichen-pregen`). A pass runs its conflicting smaller-phase
    /// predecessors first, which is the cost of determinism — the recursion
    /// reaches every pass that shares read/write cells with it
    /// (`DECO_CONFLICT_RADIUS`) and their predecessors. `bounds` must cover
    /// every pass that will ever run (`requested ⊕ 1`): a predecessor outside
    /// it never runs and so never needs ordering, and pruning it keeps the
    /// export from decorating — and retaining proto chunks for — area it
    /// never writes (measured without the clip: 420 passes per fresh chunk,
    /// 2.7× over a 30×30 area).
    PhaseOrdered { bounds: DecoBounds },
}

/// Diagnostic counters (the acceptance report reads these).
#[derive(Default)]
pub struct GenStats {
    /// Chunks delivered to the server (the job's own `generate` completed).
    pub delivered: AtomicU64,
    /// Step bodies executed (one per claimed status).
    pub status_bodies: AtomicU64,
    /// Successfully completed step bodies by `ChunkStatus::index`, including
    /// support chunks. Unlike status wall time, these counts are not recursive.
    pub status_bodies_by_status: [AtomicU64; 12],
    /// Decoration passes executed.
    pub decoration_passes: AtomicU64,
    /// Entries ever created.
    pub entries: AtomicU64,
    /// Reads and entity insertions of a decoration pass outside its footprint
    /// (`DECO_FOOTPRINT_RADIUS`): not locked against the passes that write
    /// there. Zero on every walk and export checked.
    pub outer_reads_outside_footprint: AtomicU64,
    /// Wall time decoration passes spent waiting for their footprint locks (`GenCache::footprint`), summed over
    /// passes: the cost of the exclusion the 5×5 footprint imposes on overlapping passes.
    pub footprint_wait_ns: AtomicU64,
    /// Wall time per status body, indexed by `ChunkStatus::index`
    /// (per-worker attribution; the profiling probe reads it).
    pub status_ns: [AtomicU64; 12],
}

/// How the cache bounds its proto memory (see the module docs, "Memory").
#[derive(Clone, Debug)]
pub struct MemoryPolicy {
    /// Retire finished cores ([`GenCache::note_delivered`]).
    pub retire: bool,
    /// Compress cold cores ([`GenCache::maintain`]) and spill over budget.
    pub compress: bool,
    /// Bytes of packed images allowed in memory before the least recently
    /// used ones spill to disk.
    pub budget_bytes: u64,
    /// Maintenance rounds without an access before a hot core counts as cold (default: [`PRODUCTION_COLD_EPOCHS`]).
    pub cold_after: u64,
    /// Directory for the spill file (`None`: a `beichen-gen-cache` folder in the OS temp dir).
    pub spill_dir: Option<PathBuf>,
    /// Idle duration without generation activity after which `maintain` flushes resident cores down to
    /// [`Self::idle_budget_bytes`] (`None` disables idle eviction).
    pub idle_after: Option<Duration>,
    /// Packed-image floor retained in memory once the generator has been idle for [`Self::idle_after`].
    pub idle_budget_bytes: u64,
}

/// Default live-play packed-image budget: 32 MiB (`EM1`).
pub const DEFAULT_BUDGET_BYTES: u64 = 32 * 1024 * 1024;
/// Pregen-mode packed-image budget: 256 MiB (`EG1` + `EM1`).
pub const PREGEN_BUDGET_BYTES: u64 = 256 * 1024 * 1024;
/// Default idle window before resident proto-chunks are flushed to the spill file: 30 s.
pub const DEFAULT_IDLE_AFTER: Duration = Duration::from_secs(30);
/// Default packed-image floor once generation goes idle: 0 bytes (spill all packed cores losslessly).
pub const DEFAULT_IDLE_BUDGET_BYTES: u64 = 0;

/// The live server's maintenance cadence (`beichen-world`'s `gen-cache-maint` thread): one round, then a sleep of
/// [`MAINTAIN_PERIOD`], so rounds are at least this far apart on the wall clock.
pub const MAINTAIN_PERIOD: Duration = Duration::from_millis(50);
/// Reduced maintenance cadence during `/pregen` (`EG1`): 250 ms.
pub const PREGEN_MAINTAIN_PERIOD: Duration = Duration::from_millis(250);
/// Wall-clock packing budget of one round: cold cores are packed until it is spent (see [`GenCache::maintain`]).
pub const MAINTAIN_BUDGET: Duration = Duration::from_millis(20);
/// Rounds without an access before a hot core is cold in live play: 15 rounds × 50 ms = 0.75 s (`EM1`).
pub const PRODUCTION_COLD_EPOCHS: u64 = 15;
/// Rounds without an access before a packed core spills to disk in live play even while active: 300 × 50 ms = 15 s (`EM1`).
pub const PACKED_SPILL_AGE_EPOCHS: u64 = 300;

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            retire: true,
            compress: true,
            budget_bytes: DEFAULT_BUDGET_BYTES,
            cold_after: PRODUCTION_COLD_EPOCHS,
            spill_dir: None,
            idle_after: Some(DEFAULT_IDLE_AFTER),
            idle_budget_bytes: DEFAULT_IDLE_BUDGET_BYTES,
        }
    }
}

/// A snapshot of the cache's memory (see [`GenCache::memory_report`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    /// Entries in the map, retired stubs included.
    pub entries: u64,
    /// Entries whose proto chunk was retired.
    pub retired: u64,
    /// Uncompressed proto chunks.
    pub hot_cores: u64,
    /// Compressed proto chunks held in memory.
    pub packed_cores: u64,
    /// Bytes of those compressed images.
    pub packed_bytes: u64,
    /// Compressed proto chunks held in the spill file.
    pub spilled_cores: u64,
    /// Live bytes in the spill file.
    pub spilled_bytes: u64,
    /// Dead bytes in the spill file (reclaimed by compaction).
    pub spill_dead_bytes: u64,
    /// Live bytes of the residue the packed and spilled cores keep beside their images.
    pub residue_bytes: u64,
    /// Biome palettes held by the drivers' neighbour memos, summed over the workers.
    pub palette_entries: u64,
    /// Structure-start records held by the drivers' structure checks, summed over the workers.
    pub structure_checks: u64,
    /// POI sections resident across the levels (see [`GenCache::publish_poi_sections`]).
    pub poi_sections: u64,
    /// Chunks delivered to the server.
    pub delivered: u64,
    /// Carver plans held by the shared carver cache (pure memo; see
    /// `CarverCache::clear_and_shrink`).
    pub carver_plans: u64,
    /// Preliminary-surface entries held by the shared prelim cache (pure memo).
    pub prelim_entries: u64,
}

// ---------------------------------------------------------------------------
// Opt-in generation timing (stage / lock / cache counters)
//
// Off by default: every hook is one atomic load, and `Instant` sampling only
// happens while enabled. Enable with `BEICHEN_GEN_TIMING=1` (or
// `true`/`yes`) in the environment, or programmatically via
// [`set_timing_enabled`] (the `beichen-pregen --timing` flag does the
// latter). Counters are process-wide; a benchmark snapshots before/after
// and diffs — see `GenTimingSnapshot::diff`.
// ---------------------------------------------------------------------------

/// Process-wide timing counters. `AtomicU64` is const-constructible, so the
/// registry is a plain static with no lazy-lock tax on the hot path.
struct GenTimingCounters {
    indexed_carver_targets: AtomicU64,
    carver_source_positions: AtomicU64,
    carver_biome_queries: AtomicU64,
    reference_windows: AtomicU64,
    start_entry_lookups: AtomicU64,
    carver_stage_calls: AtomicU64,
    carver_stage_ns: AtomicU64,
    carver_local_hits: AtomicU64,
    carver_local_misses: AtomicU64,
    carver_shared_hits: AtomicU64,
    carver_shared_builds: AtomicU64,
    carver_shared_lock_ns: AtomicU64,
    prelim_page_lookups: AtomicU64,
    prelim_hits: AtomicU64,
    prelim_misses: AtomicU64,
    prelim_lock_ns: AtomicU64,
    maintain_calls: AtomicU64,
    maintain_ns: AtomicU64,
}

static GEN_TIMING: GenTimingCounters = GenTimingCounters {
    indexed_carver_targets: AtomicU64::new(0),
    carver_source_positions: AtomicU64::new(0),
    carver_biome_queries: AtomicU64::new(0),
    reference_windows: AtomicU64::new(0),
    start_entry_lookups: AtomicU64::new(0),
    carver_stage_calls: AtomicU64::new(0),
    carver_stage_ns: AtomicU64::new(0),
    carver_local_hits: AtomicU64::new(0),
    carver_local_misses: AtomicU64::new(0),
    carver_shared_hits: AtomicU64::new(0),
    carver_shared_builds: AtomicU64::new(0),
    carver_shared_lock_ns: AtomicU64::new(0),
    prelim_page_lookups: AtomicU64::new(0),
    prelim_hits: AtomicU64::new(0),
    prelim_misses: AtomicU64::new(0),
    prelim_lock_ns: AtomicU64::new(0),
    maintain_calls: AtomicU64::new(0),
    maintain_ns: AtomicU64::new(0),
};

static GEN_TIMING_ON: AtomicBool = AtomicBool::new(false);
static GEN_TIMING_ENV: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    matches!(
        std::env::var("BEICHEN_GEN_TIMING").ok().as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
});

fn timing_env_on() -> bool {
    *GEN_TIMING_ENV
}

/// Whether generation timing collection is on (see the module note above).
pub fn timing_enabled() -> bool {
    GEN_TIMING_ON.load(Ordering::Relaxed) || timing_env_on()
}

/// Turn timing collection on/off programmatically (the pregen CLI's
/// `--timing` flag). Enabling is sticky: there is no off-switch below the
/// process, matching the env-var opt-in.
pub fn set_timing_enabled(on: bool) {
    if on {
        GEN_TIMING_ON.store(true, Ordering::Relaxed);
    }
}

/// Zero every counter. Call at benchmark start so a snapshot diff covers
/// exactly the measured run (a diff also works without resetting).
pub fn reset_timing_counters() {
    GEN_TIMING.indexed_carver_targets.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_source_positions.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_biome_queries.store(0, Ordering::Relaxed);
    GEN_TIMING.reference_windows.store(0, Ordering::Relaxed);
    GEN_TIMING.start_entry_lookups.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_stage_calls.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_stage_ns.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_local_hits.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_local_misses.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_shared_hits.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_shared_builds.store(0, Ordering::Relaxed);
    GEN_TIMING.carver_shared_lock_ns.store(0, Ordering::Relaxed);
    GEN_TIMING.prelim_page_lookups.store(0, Ordering::Relaxed);
    GEN_TIMING.prelim_hits.store(0, Ordering::Relaxed);
    GEN_TIMING.prelim_misses.store(0, Ordering::Relaxed);
    GEN_TIMING.prelim_lock_ns.store(0, Ordering::Relaxed);
    GEN_TIMING.maintain_calls.store(0, Ordering::Relaxed);
    GEN_TIMING.maintain_ns.store(0, Ordering::Relaxed);
}

pub(crate) fn record_indexed_carvers(queries: usize) {
    GEN_TIMING.indexed_carver_targets.fetch_add(1, Ordering::Relaxed);
    GEN_TIMING.carver_biome_queries.fetch_add(queries as u64, Ordering::Relaxed);
}

pub(crate) fn record_source_page(sources: i32) {
    GEN_TIMING.carver_source_positions.fetch_add(sources as u64, Ordering::Relaxed);
}

pub(super) fn record_reference_window(lookups: u64) {
    GEN_TIMING.reference_windows.fetch_add(1, Ordering::Relaxed);
    GEN_TIMING.start_entry_lookups.fetch_add(lookups, Ordering::Relaxed);
}

pub(crate) fn record_carver_stage(elapsed_ns: u64) {
    GEN_TIMING.carver_stage_calls.fetch_add(1, Ordering::Relaxed);
    GEN_TIMING.carver_stage_ns.fetch_add(elapsed_ns, Ordering::Relaxed);
}

pub(crate) fn record_carver_local(hit: bool) {
    if hit {
        GEN_TIMING.carver_local_hits.fetch_add(1, Ordering::Relaxed);
    } else {
        GEN_TIMING.carver_local_misses.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn record_carver_shared(hit: bool, lock_ns: u64) {
    if hit {
        GEN_TIMING.carver_shared_hits.fetch_add(1, Ordering::Relaxed);
    } else {
        GEN_TIMING.carver_shared_builds.fetch_add(1, Ordering::Relaxed);
    }
    GEN_TIMING.carver_shared_lock_ns.fetch_add(lock_ns, Ordering::Relaxed);
}

pub(crate) fn record_prelim_page(lock_ns: u64) {
    GEN_TIMING.prelim_page_lookups.fetch_add(1, Ordering::Relaxed);
    GEN_TIMING.prelim_lock_ns.fetch_add(lock_ns, Ordering::Relaxed);
}

pub(crate) fn record_prelim(hit: bool, lock_ns: u64) {
    if hit {
        GEN_TIMING.prelim_hits.fetch_add(1, Ordering::Relaxed);
    } else {
        GEN_TIMING.prelim_misses.fetch_add(1, Ordering::Relaxed);
    }
    GEN_TIMING.prelim_lock_ns.fetch_add(lock_ns, Ordering::Relaxed);
}

pub(crate) fn record_maintain(elapsed_ns: u64) {
    GEN_TIMING.maintain_calls.fetch_add(1, Ordering::Relaxed);
    GEN_TIMING.maintain_ns.fetch_add(elapsed_ns, Ordering::Relaxed);
}

/// A point-in-time copy of the timing counters (see [`GenTimingSnapshot::diff`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GenTimingSnapshot {
    /// Compare positions (including page overfetch) and biome lookups
    /// independently to 289 × indexed targets. Traced scans are excluded.
    pub indexed_carver_targets: u64,
    pub carver_source_positions: u64,
    pub carver_biome_queries: u64,
    /// Compare cold cache-entry resolutions to 289 × reference windows,
    /// not to the number of live bounds checks, which are still required.
    pub reference_windows: u64,
    pub start_entry_lookups: u64,
    pub carver_stage_calls: u64,
    pub carver_stage_ns: u64,
    pub carver_local_hits: u64,
    pub carver_local_misses: u64,
    pub carver_shared_hits: u64,
    pub carver_shared_builds: u64,
    pub carver_shared_lock_ns: u64,
    /// Global preliminary-surface page resolutions, not individual samples.
    pub prelim_page_lookups: u64,
    pub prelim_hits: u64,
    pub prelim_misses: u64,
    pub prelim_lock_ns: u64,
    pub maintain_calls: u64,
    pub maintain_ns: u64,
}

impl GenTimingSnapshot {
    /// `after - before` per counter (saturating: a reset between snapshots
    /// yields 0 rather than wrapping).
    pub fn diff(&self, before: &GenTimingSnapshot) -> GenTimingSnapshot {
        let d = |a: u64, b: u64| a.saturating_sub(b);
        GenTimingSnapshot {
            indexed_carver_targets: d(self.indexed_carver_targets, before.indexed_carver_targets),
            carver_source_positions: d(self.carver_source_positions, before.carver_source_positions),
            carver_biome_queries: d(self.carver_biome_queries, before.carver_biome_queries),
            reference_windows: d(self.reference_windows, before.reference_windows),
            start_entry_lookups: d(self.start_entry_lookups, before.start_entry_lookups),
            carver_stage_calls: d(self.carver_stage_calls, before.carver_stage_calls),
            carver_stage_ns: d(self.carver_stage_ns, before.carver_stage_ns),
            carver_local_hits: d(self.carver_local_hits, before.carver_local_hits),
            carver_local_misses: d(self.carver_local_misses, before.carver_local_misses),
            carver_shared_hits: d(self.carver_shared_hits, before.carver_shared_hits),
            carver_shared_builds: d(self.carver_shared_builds, before.carver_shared_builds),
            carver_shared_lock_ns: d(
                self.carver_shared_lock_ns,
                before.carver_shared_lock_ns,
            ),
            prelim_page_lookups: d(self.prelim_page_lookups, before.prelim_page_lookups),
            prelim_hits: d(self.prelim_hits, before.prelim_hits),
            prelim_misses: d(self.prelim_misses, before.prelim_misses),
            prelim_lock_ns: d(self.prelim_lock_ns, before.prelim_lock_ns),
            maintain_calls: d(self.maintain_calls, before.maintain_calls),
            maintain_ns: d(self.maintain_ns, before.maintain_ns),
        }
    }

    /// Mean carver-stage duration over the generations in this snapshot
    /// (0 when no generation reached the carver stage).
    pub fn carver_stage_mean_ns(&self) -> u64 {
        if self.carver_stage_calls == 0 {
            0
        } else {
            self.carver_stage_ns / self.carver_stage_calls
        }
    }
}

/// The timing counters now.
pub fn timing_snapshot() -> GenTimingSnapshot {
    GenTimingSnapshot {
        indexed_carver_targets: GEN_TIMING.indexed_carver_targets.load(Ordering::Relaxed),
        carver_source_positions: GEN_TIMING.carver_source_positions.load(Ordering::Relaxed),
        carver_biome_queries: GEN_TIMING.carver_biome_queries.load(Ordering::Relaxed),
        reference_windows: GEN_TIMING.reference_windows.load(Ordering::Relaxed),
        start_entry_lookups: GEN_TIMING.start_entry_lookups.load(Ordering::Relaxed),
        carver_stage_calls: GEN_TIMING.carver_stage_calls.load(Ordering::Relaxed),
        carver_stage_ns: GEN_TIMING.carver_stage_ns.load(Ordering::Relaxed),
        carver_local_hits: GEN_TIMING.carver_local_hits.load(Ordering::Relaxed),
        carver_local_misses: GEN_TIMING.carver_local_misses.load(Ordering::Relaxed),
        carver_shared_hits: GEN_TIMING.carver_shared_hits.load(Ordering::Relaxed),
        carver_shared_builds: GEN_TIMING.carver_shared_builds.load(Ordering::Relaxed),
        carver_shared_lock_ns: GEN_TIMING.carver_shared_lock_ns.load(Ordering::Relaxed),
        prelim_page_lookups: GEN_TIMING.prelim_page_lookups.load(Ordering::Relaxed),
        prelim_hits: GEN_TIMING.prelim_hits.load(Ordering::Relaxed),
        prelim_misses: GEN_TIMING.prelim_misses.load(Ordering::Relaxed),
        prelim_lock_ns: GEN_TIMING.prelim_lock_ns.load(Ordering::Relaxed),
        maintain_calls: GEN_TIMING.maintain_calls.load(Ordering::Relaxed),
        maintain_ns: GEN_TIMING.maintain_ns.load(Ordering::Relaxed),
    }
}

/// The process's memory as the kernel and the allocator report it, for the generator's memory log. Read only when that
/// line is logged (once a minute), never per maintenance round.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    /// `VmRSS` from `/proc/self/status` (0 where unavailable).
    pub rss_bytes: u64,
    /// glibc `uordblks`: bytes `malloc` has handed out and not freed.
    pub heap_in_use: u64,
    /// glibc `fordblks`: free bytes the allocator keeps in its arenas instead of returning them to the OS.
    pub heap_free: u64,
    /// glibc `hblkhd`: bytes in blocks the allocator mapped with `mmap`.
    pub heap_mmapped: u64,
}

/// The process's memory now (see [`ProcessMemory`]).
pub fn process_memory() -> ProcessMemory {
    let (heap_in_use, heap_free, heap_mmapped) = heap_bytes();
    ProcessMemory {
        rss_bytes: vm_rss_bytes().unwrap_or(0),
        heap_in_use,
        heap_free,
        heap_mmapped,
    }
}

/// `VmRSS` of `/proc/self/status`, in bytes.
fn vm_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// glibc's `mallinfo2`: in-use, free-but-retained and mmapped bytes.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn heap_bytes() -> (u64, u64, u64) {
    // SAFETY: `mallinfo2` takes no arguments, reads the allocator's own counters and returns the struct by value.
    let info = unsafe { libc::mallinfo2() };
    (
        info.uordblks as u64,
        info.fordblks as u64,
        info.hblkhd as u64,
    )
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn heap_bytes() -> (u64, u64, u64) {
    (0, 0, 0)
}

/// Number of cache-line-padded shards for `GenCache::{entries, deco}` and `CoreAccounting::live`.
/// Power of two so shard selection is a single bitmask after mixing `(x, z)`.
const CACHE_SHARDS: usize = 64;

#[repr(align(64))]
struct EntryShard {
    map: RwLock<FxHashMap<i64, Arc<GenEntry>>>,
}

impl Default for EntryShard {
    fn default() -> Self {
        Self {
            map: RwLock::new(FxHashMap::default()),
        }
    }
}

#[repr(align(64))]
struct DecoShard {
    map: Mutex<FxHashMap<ChunkPos, DecoState>>,
    cond: Condvar,
}

impl Default for DecoShard {
    fn default() -> Self {
        Self {
            map: Mutex::new(FxHashMap::default()),
            cond: Condvar::new(),
        }
    }
}

#[repr(align(64))]
struct LiveShard {
    map: Mutex<FxHashSet<i64>>,
}

impl Default for LiveShard {
    fn default() -> Self {
        Self {
            map: Mutex::new(FxHashSet::default()),
        }
    }
}

#[inline]
fn pos_shard(pos: ChunkPos) -> usize {
    let h = (pos.x as u32)
        .wrapping_mul(0x9E37_79B1)
        ^ (pos.z as u32).wrapping_mul(0x85EB_CA77);
    ((h ^ (h >> 16)) as usize) & (CACHE_SHARDS - 1)
}

#[inline]
fn key_shard(key: i64) -> usize {
    pos_shard(unpack(key))
}

/// Process-wide canonical `Arc<WorldgenData::Vanilla>` so workers passing `None`
/// share a single allocation and hit the same [`SharedDriverInit`] slot.
static CANONICAL_VANILLA_DATA: OnceLock<Arc<crate::worldgen_data::WorldgenData>> = OnceLock::new();

pub(crate) fn canonical_vanilla_data() -> Arc<crate::worldgen_data::WorldgenData> {
    Arc::clone(CANONICAL_VANILLA_DATA.get_or_init(|| Arc::new(crate::worldgen_data::WorldgenData::vanilla())))
}

/// Immutable per-`(GenCache, preset, data)` initialization bundle built once by
/// the first worker and `Arc`-shared across all sibling workers. Eliminates N×
/// redundant router/AOT/surface compilation at pool boot and shrinks read-only
/// noise/rule L3 cache footprint by N×.
pub(crate) struct SharedDriverInit {
    pub(crate) settings: crate::chunk::NoiseGeneratorSettings,
    pub(crate) router: Arc<crate::random_state::NoiseRouter>,
    #[cfg(feature = "vanilla-aot")]
    pub(crate) aot_overworld: Option<Arc<crate::random_state::OverworldAotNoises>>,
    #[cfg(feature = "vanilla-aot")]
    pub(crate) aot_nether: Option<Arc<crate::random_state::NetherAotNoises>>,
    pub(crate) rule_source: Arc<crate::surface_rules::RuleSource>,
    pub(crate) surface_system: Arc<crate::surface_system::SurfaceSystem>,
    pub(crate) worldgen: crate::feature::WorldgenContext,
    pub(crate) noise263_seed_cache: FxHashMap<String, crate::synth263::NoiseStack>,
    pub(crate) positional_randoms_seed: FxHashMap<String, mc_random::PositionalRandomFactory>,
}

/// The shared cache, one per generator pool (per `World`).
pub struct GenCache {
    /// Effective worldgen seed (`config.effective_seed(public_seed)`).
    pub seed: i64,
    /// Public world seed before optional private `config.seed_salt` mixing.
    pub public_seed: i64,
    /// Explicit generation profile (`Vanilla` exact default vs `Turbo` experimental)
    /// and orthogonal optional private `seed_salt`.
    pub config: crate::WorldgenConfig,
    pub use_legacy_random: bool,
    entries: Box<[EntryShard; CACHE_SHARDS]>,
    deco: Box<[DecoShard; CACHE_SHARDS]>,
    /// How decoration passes are ordered — see [`DecoOrder`]. `ClaimOrWait`
    /// (the live server) adds no synchronization beyond the claim;
    /// `PhaseOrdered` is the batch export's reproducible mode.
    pub deco_order: DecoOrder,
    pub stats: GenStats,
    /// `ChunkGeneratorStructureState`, built once per pool: the concentric-ring
    /// positions are expensive (a biome search per ring) and identical for
    /// every worker, so the state is shared read-only
    /// (`is_structure_chunk_at_cached`).
    structure_state: std::sync::OnceLock<Arc<crate::structure::set::StructureState>>,
    /// Byte and count accounting of the proto cores, and the spill file.
    acct: CoreAccounting,
    policy: Mutex<MemoryPolicy>,
    /// Atomic mirror of `policy.retire` so `note_delivered` skips the policy mutex on every chunk.
    retire_enabled: AtomicBool,
    /// Dual-mode `/pregen` switch (`EG1` + `EM1`): expands budget to `PREGEN_BUDGET_BYTES`,
    /// gates hot-core deflate strictly on high memory pressure (`> 3/4` budget), and slows maintenance cadence.
    pregen_mode: AtomicBool,
    /// Current resident entries across all 64 shards (O(1) `entry_count()`).
    live_entries: AtomicU64,
    /// Sparse structure dependency pages shared by all workers of this world.
    pub(super) start_index: super::start_index::StartIndex,
    /// The last memory report written to the log, and when.
    last_log: Mutex<Option<(Instant, MemoryReport)>>,
    /// POI sections resident across the levels, published by the maintenance thread (see [`Self::publish_poi_sections`]).
    poi_sections: AtomicU64,
    /// The biome palettes of the chunks filled so far, shared by every generator thread of this cache.
    pub biome_palettes: Arc<crate::chunk::SharedBiomePalettes>,
    /// Shared 64-shard preliminary-surface cache across all worker `RandomState`s (`EG1` + `FG3`).
    pub prelim_cache: Arc<crate::random_state::PrelimCache>,
    /// Shared 64-shard carver plan cache across all worker `RandomState`s (`EG8`).
    pub carver_cache: Arc<crate::carver::CarverCache>,
    /// Shared 64-shard Overworld AOT border-column density cache across worker `RandomState`s.
    pub border_density_cache: Arc<crate::random_state::BorderDensityCache>,
    /// Shared 64-shard lock-free paged aquifer `FluidStatus` cache across worker `RandomState`s.
    pub aquifer_cache: Arc<crate::aquifer::SharedAquiferCache>,
    /// Immutable per-`(preset, data_key)` driver initialization shared across workers.
    driver_inits: Mutex<Vec<(String, usize, Arc<OnceLock<Arc<SharedDriverInit>>>)>>,
    /// Counter of actual `SharedDriverInit` constructions (for unit-test verification).
    driver_init_builds: AtomicU64,
    /// Monotonic origin for [`Self::last_activity_ms`].
    created: Instant,
    /// Milliseconds since [`Self::created`] of the last generation activity.
    last_activity_ms: AtomicU64,
    /// `true` once any chunk publishes a non-empty structure-references map.
    has_nonempty_refs: AtomicBool,
    /// Distinct structure IDs present in any published non-empty references map.
    published_ref_ids: RwLock<FxHashSet<String>>,
}

/// `ChunkPos.pack(x, z)` (`ChunkPos`): x in the low word, z in the high word.
#[inline]
pub fn pack(pos: ChunkPos) -> i64 {
    (pos.x as u32 as i64) | ((pos.z as u32 as i64) << 32)
}

/// `ChunkPos.unpack`.
#[inline]
pub fn unpack(key: i64) -> ChunkPos {
    ChunkPos::new(key as i32, (key >> 32) as i32)
}

/// How often the spill file is compacted at the earliest: once this many bytes are dead.
const COMPACT_MIN_DEAD: u64 = 64 << 20;

/// Process-wide sequence for spill file names.
static SPILL_SEQ: AtomicU64 = AtomicU64::new(0);

/// The default spill directory when [`MemoryPolicy::spill_dir`] is `None`.
fn default_spill_dir() -> PathBuf {
    std::env::temp_dir().join("beichen-gen-cache")
}

/// `gen-cache-<pid>-<seq>.spill`: the owner's pid lets a later start remove files of dead processes.
fn spill_file_name(seq: u64) -> String {
    format!("gen-cache-{}-{seq}.spill", std::process::id())
}

/// Removes spill files left behind by processes that no longer run (Linux only:
/// elsewhere liveness cannot be checked, so nothing is removed).
fn remove_stale_spill_files(dir: &Path) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let me = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("gen-cache-") else {
            continue;
        };
        if !name.ends_with(".spill") {
            continue;
        }
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me || Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// The spill file of the packed cores that exceed the budget. Append-only; the
/// index maps each live blob to its byte range, and dead ranges are reclaimed
/// by compaction once they outweigh the live bytes.
struct SpillFile {
    dir: PathBuf,
    path: Option<PathBuf>,
    file: Option<File>,
    /// Append offset.
    end: u64,
    live: u64,
    dead: u64,
    next_id: u64,
    index: FxHashMap<u64, (u64, u64)>,
    closed: bool,
}

impl SpillFile {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            path: None,
            file: None,
            end: 0,
            live: 0,
            dead: 0,
            next_id: 0,
            index: FxHashMap::default(),
            closed: false,
        }
    }

    /// The open file, created on first use.
    fn open(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            std::fs::create_dir_all(&self.dir)?;
            let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = self.dir.join(spill_file_name(seq));
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)?;
            self.path = Some(path);
            self.file = Some(file);
        }
        match self.file.as_mut() {
            Some(file) => Ok(file),
            None => Err(io::Error::other("spill file not open")),
        }
    }

    /// Appends `bytes`, returning the blob's id.
    fn put(&mut self, bytes: &[u8]) -> io::Result<u64> {
        if self.closed {
            return Err(io::Error::other("generator spill file is closed"));
        }
        let at = self.end;
        let file = self.open()?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(bytes)?;
        let len = bytes.len() as u64;
        let id = self.next_id;
        self.next_id += 1;
        self.index.insert(id, (at, len));
        self.end += len;
        self.live += len;
        Ok(id)
    }

    fn read_range(&mut self, at: u64, len: u64) -> io::Result<Vec<u8>> {
        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::other("spill file missing"));
        };
        file.seek(SeekFrom::Start(at))?;
        let mut buf = vec![0u8; len as usize];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Reads a blob back and frees its bytes (the core becomes hot again).
    fn take(&mut self, id: u64) -> Vec<u8> {
        let (at, len) = self
            .index
            .remove(&id)
            .expect("spilled core missing from the spill index");
        let bytes = self.read_range(at, len).expect("read a spilled core back");
        self.live -= len;
        self.dead += len;
        bytes
    }

    /// Frees a blob that is no longer needed (its entry was retired or evicted).
    fn discard(&mut self, id: u64) {
        if let Some((_, len)) = self.index.remove(&id) {
            self.live -= len;
            self.dead += len;
        }
    }

    /// Rewrites the live blobs into a fresh file when the dead bytes dominate.
    /// The old file is replaced only after the copy succeeded.
    fn compact_if_sparse(&mut self) -> io::Result<()> {
        if self.dead < COMPACT_MIN_DEAD || self.dead <= self.live {
            return Ok(());
        }
        let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
        let new_path = self.dir.join(spill_file_name(seq));
        let mut fresh = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&new_path)?;
        let mut order: Vec<(u64, u64, u64)> = self.index.iter().map(|(id, (at, len))| (*at, *id, *len)).collect();
        order.sort_unstable();
        let mut index = FxHashMap::default();
        let mut at = 0u64;
        for (old_at, id, len) in order {
            let bytes = match self.read_range(old_at, len) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let _ = std::fs::remove_file(&new_path);
                    return Err(e);
                }
            };
            if let Err(e) = fresh.write_all(&bytes) {
                let _ = std::fs::remove_file(&new_path);
                return Err(e);
            }
            index.insert(id, (at, len));
            at += len;
        }
        self.file = Some(fresh);
        if let Some(old) = self.path.replace(new_path) {
            let _ = std::fs::remove_file(old);
        }
        self.index = index;
        self.end = at;
        self.dead = 0;
        Ok(())
    }

    /// Removes the file and forgets every blob (world close).
    fn close(&mut self) {
        self.closed = true;
        self.file = None;
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
        self.index.clear();
        self.end = 0;
        self.live = 0;
        self.dead = 0;
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        self.close();
    }
}

/// Byte and count accounting of the proto cores, shared by every entry of one cache.
pub struct CoreAccounting {
    epoch: AtomicU64,
    hot: AtomicU64,
    packed: AtomicU64,
    packed_bytes: AtomicU64,
    spilled: AtomicU64,
    retired: AtomicU64,
    /// Positions whose core is hot, packed or spilled: sharded set maintenance scans.
    live: Box<[LiveShard; CACHE_SHARDS]>,
    spill: Mutex<SpillFile>,
    /// Live bytes of the residue (block entities, entities, structure data) the packed and spilled cores keep.
    residue_bytes: AtomicU64,
    /// Biome palettes held by the drivers' neighbour memos, summed over the workers (a gauge).
    palette_memos: AtomicU64,
    /// Structure-start records held by the drivers' structure checks, summed over the workers (a gauge).
    structure_memos: AtomicU64,
}

impl CoreAccounting {
    fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            hot: AtomicU64::new(0),
            packed: AtomicU64::new(0),
            packed_bytes: AtomicU64::new(0),
            spilled: AtomicU64::new(0),
            retired: AtomicU64::new(0),
            live: Box::new(std::array::from_fn(|_| LiveShard::default())),
            spill: Mutex::new(SpillFile::new(default_spill_dir())),
            residue_bytes: AtomicU64::new(0),
            palette_memos: AtomicU64::new(0),
            structure_memos: AtomicU64::new(0),
        }
    }

    #[inline]
    fn live_shard(&self, key: i64) -> &LiveShard {
        &self.live[key_shard(key)]
    }

    fn live_keys(&self) -> Vec<i64> {
        let mut keys = Vec::new();
        for shard in self.live.iter() {
            keys.extend(shard.map.lock().iter().copied());
        }
        keys
    }

    #[cfg(test)]
    fn live_contains(&self, key: i64) -> bool {
        self.live_shard(key).map.lock().contains(&key)
    }

    /// The current maintenance epoch (advanced by [`GenCache::maintain`]).
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    fn bump_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn count(&self, kind: Kind, add: bool) {
        match kind {
            Kind::Hot => bump(&self.hot, 1, add),
            Kind::Packed { image, residue } => {
                bump(&self.packed, 1, add);
                bump(&self.packed_bytes, image, add);
                bump(&self.residue_bytes, residue, add);
            }
            Kind::Spilled { residue } => {
                bump(&self.spilled, 1, add);
                bump(&self.residue_bytes, residue, add);
            }
            Kind::Other => {}
        }
    }

    fn packed_bytes(&self) -> u64 {
        self.packed_bytes.load(Ordering::Relaxed)
    }

    fn put_spill(&self, bytes: &[u8]) -> io::Result<u64> {
        self.spill.lock().put(bytes)
    }

    fn take_spill(&self, id: u64) -> Vec<u8> {
        self.spill.lock().take(id)
    }

    fn discard_spill(&self, id: u64) {
        self.spill.lock().discard(id);
    }
}

fn bump(counter: &AtomicU64, by: u64, add: bool) {
    if add {
        counter.fetch_add(by, Ordering::Relaxed);
    } else {
        counter.fetch_sub(by, Ordering::Relaxed);
    }
}

/// Moves a gauge from `before` to `after` (the drivers publish their memo sizes as deltas, see `GenDriver`).
fn gauge_adjust(counter: &AtomicU64, before: usize, after: usize) {
    bump(counter, after.abs_diff(before) as u64, after > before);
}

thread_local! {
    /// Reused per-thread raw serialization buffer for cold proto-chunk packing
    /// (avoids ~150 KiB allocation per packed chunk).
    static CORE_ENCODE_RAW_TLS: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(160 * 1024));
    /// Reused per-thread LZ4 output buffer (avoids ~165 KiB alloc + shrink_to_fit copy).
    static CORE_LZ4_OUT_TLS: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(170 * 1024));
}

/// Fast lossless LZ4 compression for in-memory / spill-file packed proto chunks.
/// Packed images are transient cache state (never written to `.mca` region files),
/// so LZ4 replaces slow deflate with ~30x faster pack/unpack while keeping high
/// compression ratios on repetitive 16-bit block-state sections.
fn compress_core_bytes(raw: &[u8]) -> Vec<u8> {
    let max_len = lz4_flex::block::get_maximum_output_size(raw.len());
    CORE_LZ4_OUT_TLS.with(|cell| {
        let mut scratch = cell.borrow_mut();
        if scratch.len() < 4 + max_len {
            scratch.resize(4 + max_len, 0);
        }
        scratch[..4].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        let written = lz4_flex::block::compress_into(raw, &mut scratch[4..4 + max_len])
            .expect("lz4_flex get_maximum_output_size is always sufficient");
        let out = scratch[..4 + written].to_vec();
        if scratch.capacity() > 1024 * 1024 {
            *scratch = Vec::with_capacity(170 * 1024);
        }
        out
    })
}

fn decompress_core_bytes(image: &[u8]) -> Vec<u8> {
    lz4_flex::block::decompress_size_prepended(image)
        .expect("decompress a packed proto chunk")
}

/// Reads little-endian values back out of an uncompressed packed image.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> u8 {
        let b = self.bytes[self.at];
        self.at += 1;
        b
    }

    fn u16(&mut self) -> u16 {
        let b = &self.bytes[self.at..self.at + 2];
        self.at += 2;
        u16::from_le_bytes([b[0], b[1]])
    }

    fn i32(&mut self) -> i32 {
        let b = &self.bytes[self.at..self.at + 4];
        self.at += 4;
        i32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn u32(&mut self) -> u32 {
        let b = &self.bytes[self.at..self.at + 4];
        self.at += 4;
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn u64(&mut self) -> u64 {
        let b = &self.bytes[self.at..self.at + 8];
        self.at += 8;
        u64::from_le_bytes(b.try_into().expect("eight bytes"))
    }

    /// A `u32` count, then that many `(x, y, z)` triples of `i32`s.
    fn triples(&mut self) -> Vec<(i32, i32, i32)> {
        let n = self.u32() as usize;
        (0..n).map(|_| (self.i32(), self.i32(), self.i32())).collect()
    }
}

/// Appends a `u32` count, then each `(x, y, z)` triple as three `i32`s.
fn put_triples(raw: &mut Vec<u8>, triples: impl ExactSizeIterator<Item = (i32, i32, i32)>) {
    raw.extend_from_slice(&(triples.len() as u32).to_le_bytes());
    for (x, y, z) in triples {
        raw.extend_from_slice(&x.to_le_bytes());
        raw.extend_from_slice(&y.to_le_bytes());
        raw.extend_from_slice(&z.to_le_bytes());
    }
}

/// Appends a `u32` count, then each `i32`.
fn put_i32s(raw: &mut Vec<u8>, values: &[i32]) {
    raw.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for v in values {
        raw.extend_from_slice(&v.to_le_bytes());
    }
}

/// Lossless split of a proto chunk. Deflated into the image: the header, blocks,
/// biomes, both heightmap sets, the carving mask (with its trace log), pending
/// ticks and post-processing marks. The block entities, entities and structure
/// data move into the residue.
fn encode_core(chunk: FeatureChunk) -> (Vec<u8>, CoreResidue) {
    let FeatureChunk {
        mut sections,
        heightmaps,
        block_entities,
        entities,
        structure,
        pending_leaf_ticks,
        pending_fluid_ticks,
    } = chunk;
    let carving_mask = sections.carving_mask.take();
    let post_processing = std::mem::take(&mut sections.post_processing);

    let n = sections.section_count();
    let alloc_n = sections.allocated_section_count();
    let mask_bytes = carving_mask.as_ref().map_or(0, |m| m.words().len() * 8);
    let image = CORE_ENCODE_RAW_TLS.with(|cell| {
        let mut raw = cell.borrow_mut();
        raw.clear();
        let need = 6 * 4 + n + alloc_n * 8192 + n * 128 + 6 * 256 * 4 + mask_bytes;
        if raw.capacity() < need {
            raw.reserve(need);
        }
        for v in [
            sections.min_y,
            sections.height,
            sections.gen_min_y,
            sections.gen_depth,
            sections.chunk_x,
            sections.chunk_z,
        ] {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        for i in 0..n {
            if let Some(sec) = sections.raw_section_opt(i) {
                raw.push(1);
                #[cfg(target_endian = "little")]
                {
                    // SAFETY: `sec` is `&[u16; 4096]` on a little-endian target; viewing it as
                    // `&[u8]` is identical to writing each `u16::to_le_bytes()` in order.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(sec.as_ptr().cast::<u8>(), std::mem::size_of_val(sec))
                    };
                    raw.extend_from_slice(bytes);
                }
                #[cfg(not(target_endian = "little"))]
                for &id in sec.iter() {
                    raw.extend_from_slice(&id.to_le_bytes());
                }
            } else {
                raw.push(0);
            }
        }
        for i in 0..n {
            for y in 0..4usize {
                for z in 0..4usize {
                    for x in 0..4usize {
                        raw.extend_from_slice(&sections.biome_at(i, x, y, z).to_le_bytes());
                    }
                }
            }
        }
        for v in sections.world_surface_wg.iter().chain(sections.ocean_floor_wg.iter()) {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let (live_min_y, live_primed, live_data) = heightmaps.raw_parts();
        raw.extend_from_slice(&live_min_y.to_le_bytes());
        for primed in live_primed {
            raw.push(primed as u8);
        }
        for map in live_data {
            for v in map.iter() {
                raw.extend_from_slice(&v.to_le_bytes());
            }
        }
        put_triples(&mut raw, post_processing.iter().copied());
        put_triples(&mut raw, pending_leaf_ticks.iter().map(|p| (p.x, p.y, p.z)));
        put_triples(&mut raw, pending_fluid_ticks.iter().map(|p| (p.x, p.y, p.z)));
        match &carving_mask {
            None => raw.push(0),
            Some(mask) => {
                raw.push(1);
                raw.extend_from_slice(&mask.min_y().to_le_bytes());
                raw.extend_from_slice(&mask.max_y().to_le_bytes());
                let words = mask.words();
                raw.extend_from_slice(&(words.len() as u32).to_le_bytes());
                for w in words {
                    raw.extend_from_slice(&w.to_le_bytes());
                }
                match &mask.log {
                    None => raw.push(0),
                    Some(log) => {
                        raw.push(1);
                        put_i32s(&mut raw, log);
                    }
                }
            }
        }
        let img = compress_core_bytes(&raw);
        if raw.capacity() > 1024 * 1024 {
            *raw = Vec::with_capacity(160 * 1024);
        }
        img
    });
    let mut residue = CoreResidue { block_entities, entities, structure, bytes: 0 };
    residue.bytes = residue.owned_bytes();
    (image, residue)
}

/// The inverse of [`encode_core`]: rebuilds the proto chunk exactly.
fn decode_core(image: &[u8], residue: CoreResidue) -> FeatureChunk {
    let raw = decompress_core_bytes(image);
    let mut r = Reader { bytes: &raw, at: 0 };
    let min_y = r.i32();
    let height = r.i32();
    let gen_min_y = r.i32();
    let gen_depth = r.i32();
    let chunk_x = r.i32();
    let chunk_z = r.i32();
    debug_assert!(min_y.rem_euclid(16) == 0, "section layout needs a 16-aligned level bottom");
    let mut sections = ProtoChunkSections::new_with_gen(min_y, height, gen_min_y, gen_depth, chunk_x, chunk_z);
    let n = sections.section_count();
    for i in 0..n {
        if r.u8() != 0 {
            let sec = sections.section_mut(i);
            #[cfg(target_endian = "little")]
            {
                let byte_len = std::mem::size_of_val(sec);
                let src = &r.bytes[r.at..r.at + byte_len];
                r.at += byte_len;
                // SAFETY: `sec` is `&mut [u16; 4096]` on a little-endian target; copying
                // `byte_len` bytes directly is equivalent to reading `u16::from_le_bytes`.
                unsafe {
                    std::ptr::copy_nonoverlapping(src.as_ptr(), sec.as_mut_ptr().cast::<u8>(), byte_len);
                }
            }
            #[cfg(not(target_endian = "little"))]
            for slot in sec.iter_mut() {
                *slot = r.u16();
            }
        }
    }
    for i in 0..n {
        for y in 0..4usize {
            for z in 0..4usize {
                for x in 0..4usize {
                    sections.set_biome_quart(i, x, y, z, r.u16());
                }
            }
        }
    }
    sections.rebuild_present_biomes();
    for v in sections.world_surface_wg.iter_mut() {
        *v = r.i32();
    }
    for v in sections.ocean_floor_wg.iter_mut() {
        *v = r.i32();
    }
    let live_min_y = r.i32();
    let live_primed = [r.u8() != 0, r.u8() != 0, r.u8() != 0, r.u8() != 0];
    let mut live_data = [[0i32; 256]; 4];
    for map in live_data.iter_mut() {
        for v in map.iter_mut() {
            *v = r.i32();
        }
    }
    let heightmaps = LiveHeightmaps::from_raw_parts(live_min_y, live_primed, live_data);
    sections.post_processing = r.triples();
    let pending_leaf_ticks: Vec<BlockPos> =
        r.triples().into_iter().map(|(x, y, z)| BlockPos { x, y, z }).collect();
    let pending_fluid_ticks: Vec<BlockPos> =
        r.triples().into_iter().map(|(x, y, z)| BlockPos { x, y, z }).collect();
    sections.carving_mask = match r.u8() {
        0 => None,
        _ => {
            let mask_min_y = r.i32();
            let mask_max_y = r.i32();
            let words = r.u32() as usize;
            let bits: Vec<u64> = (0..words).map(|_| r.u64()).collect();
            let log: Option<Vec<i32>> = match r.u8() {
                0 => None,
                _ => {
                    let n = r.u32() as usize;
                    Some((0..n).map(|_| r.i32()).collect())
                }
            };
            Some(CarvingMask::from_raw_parts(mask_min_y, mask_max_y, bits, log))
        }
    };
    FeatureChunk {
        sections,
        heightmaps,
        block_entities: residue.block_entities,
        entities: residue.entities,
        structure: residue.structure,
        pending_leaf_ticks,
        pending_fluid_ticks,
    }
}

impl GenCache {
    pub fn new(seed: i64, use_legacy_random: bool) -> Self {
        Self::new_with(seed, use_legacy_random, DecoOrder::ClaimOrWait)
    }

    /// A fresh, independently evictable region of a level whose structure
    /// placements have already been computed. Use the same dimension and
    /// registry as `state`. No chunk bodies or decoration claims are shared.
    pub fn from_structure_state(
        state: Arc<crate::structure::set::StructureState>,
        use_legacy_random: bool,
    ) -> Self {
        Self::from_structure_state_with_config(state, use_legacy_random, crate::WorldgenConfig::vanilla())
    }

    pub fn from_structure_state_with_config(
        state: Arc<crate::structure::set::StructureState>,
        use_legacy_random: bool,
        config: crate::WorldgenConfig,
    ) -> Self {
        let effective_seed = state.level_seed;
        Self {
            seed: effective_seed,
            public_seed: effective_seed,
            config,
            structure_state: state.into(),
            ..Self::new_with_config(effective_seed, use_legacy_random, DecoOrder::ClaimOrWait, config)
        }
    }

    /// [`Self::new`] with an explicit pass [`DecoOrder`].
    pub fn new_with(seed: i64, use_legacy_random: bool, deco_order: DecoOrder) -> Self {
        Self::new_with_config(seed, use_legacy_random, deco_order, crate::WorldgenConfig::vanilla())
    }

    /// [`Self::new_with`] with an explicit [`crate::WorldgenConfig`] (profile + decoupled
    /// optional `seed_salt`).
    pub fn new_with_config(
        public_seed: i64,
        use_legacy_random: bool,
        deco_order: DecoOrder,
        config: crate::WorldgenConfig,
    ) -> Self {
        let default_policy = MemoryPolicy::default();
        let retire_enabled = default_policy.retire;
        let effective_seed = config.effective_seed(public_seed);
        Self {
            seed: effective_seed,
            public_seed,
            config,
            use_legacy_random,
            entries: Box::new(std::array::from_fn(|_| EntryShard::default())),
            deco: Box::new(std::array::from_fn(|_| DecoShard::default())),
            deco_order,
            stats: GenStats::default(),
            structure_state: std::sync::OnceLock::new(),
            acct: CoreAccounting::new(),
            policy: Mutex::new(default_policy),
            retire_enabled: AtomicBool::new(retire_enabled),
            pregen_mode: AtomicBool::new(false),
            live_entries: AtomicU64::new(0),
            start_index: super::start_index::StartIndex::default(),
            last_log: Mutex::new(None),
            poi_sections: AtomicU64::new(0),
            biome_palettes: Arc::default(),
            prelim_cache: Arc::new(crate::random_state::PrelimCache::new()),
            carver_cache: Arc::new(crate::carver::CarverCache::new()),
            border_density_cache: Arc::new(crate::random_state::BorderDensityCache::new()),
            aquifer_cache: Arc::new(crate::aquifer::SharedAquiferCache::new()),
            driver_inits: Mutex::new(Vec::new()),
            driver_init_builds: AtomicU64::new(0),
            created: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            has_nonempty_refs: AtomicBool::new(false),
            published_ref_ids: RwLock::new(FxHashSet::default()),
        }
    }

    /// Toggle pregen mode (`EG1` + `EM1`): when `true`, expands the memory budget to
    /// `PREGEN_BUDGET_BYTES` and skips speculative hot-core compression until pressure
    /// exceeds 75% of budget; when `false`, restores low-RSS live-play packing/age-spill.
    pub fn set_pregen_mode(&self, active: bool) {
        self.pregen_mode.store(active, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_pregen_mode(&self) -> bool {
        self.pregen_mode.load(Ordering::Relaxed)
    }

    /// Sets the memory policy. A spill directory is used for new spill files
    /// only while nothing is spilled; stale spill files of dead processes in it are removed.
    pub fn set_memory_policy(&self, policy: MemoryPolicy) {
        let dir = policy.spill_dir.clone().unwrap_or_else(default_spill_dir);
        {
            let mut spill = self.acct.spill.lock();
            if spill.index.is_empty() {
                spill.dir = dir.clone();
            }
            remove_stale_spill_files(&dir);
        }
        self.retire_enabled.store(policy.retire, Ordering::Relaxed);
        *self.policy.lock() = policy;
    }

    /// The memory policy in effect.
    pub fn memory_policy(&self) -> MemoryPolicy {
        self.policy.lock().clone()
    }

    /// Removes the spill file and disables spilling (world close). Spilled cores
    /// are lost with it, so call this only once generation has stopped.
    pub fn close_spill(&self) {
        self.acct.spill.lock().close();
    }

    /// Return the immutable [`SharedDriverInit`] for `(preset, data)`, building it
    /// exactly once on the first worker thread while sibling workers wait on the
    /// per-key `OnceLock` and then share `Arc` handles with zero redundant work.
    ///
    /// Stock [`WorldgenData::Vanilla`] maps to canonical key `0` regardless of
    /// `Arc` allocation address, so all Vanilla workers always share one bundle.
    pub(crate) fn shared_driver_init(
        &self,
        preset: &str,
        data: &Arc<crate::worldgen_data::WorldgenData>,
        build: impl FnOnce() -> SharedDriverInit,
    ) -> Arc<SharedDriverInit> {
        let data_key = match data.as_ref() {
            crate::worldgen_data::WorldgenData::Vanilla => 0,
            crate::worldgen_data::WorldgenData::Overlaid(_) => Arc::as_ptr(data) as usize,
        };
        let cell = {
            let mut list = self.driver_inits.lock();
            if let Some((_, _, existing)) = list
                .iter()
                .find(|(p, dk, _)| *dk == data_key && p == preset)
            {
                Arc::clone(existing)
            } else {
                let fresh = Arc::new(OnceLock::new());
                list.push((preset.to_string(), data_key, Arc::clone(&fresh)));
                fresh
            }
        };
        Arc::clone(cell.get_or_init(|| {
            self.driver_init_builds.fetch_add(1, Ordering::Relaxed);
            Arc::new(build())
        }))
    }

    #[cfg(test)]
    pub(crate) fn driver_init_builds(&self) -> u64 {
        self.driver_init_builds.load(Ordering::Relaxed)
    }

    /// The pool's shared `StructureState` (`ChunkGeneratorStructureState`), built once per level.
    /// Vanilla runs `ensureStructuresGenerated` when the level is constructed (`ServerLevel`);
    /// `ChunkGeneratorStructureState.getRingPositionsFor` (`ChunkGeneratorStructureState`)
    /// then joins the ring futures. Here the first caller computes every ring serially (about 2.7 s on
    /// the bench host, measured 2026-11-22) and the others block until it is ready. `BiomeSource`'s
    /// `RTree` warm start is part of the search result on ties (`climate.rs`), so the searches stay in
    /// their sequential order. `GenerateSpec::spawn` calls this at level construction, before any tick
    /// or pregen request, so the search is outside every timed generation run.
    pub fn structure_state(
        &self,
        data: &crate::worldgen_data::WorldgenData,
        biome_source: &crate::biome_source::BiomeSource,
        _sampler: &crate::climate::Sampler,
    ) -> Arc<crate::structure::set::StructureState> {
        self.structure_state
            .get_or_init(|| {
                let registry = data.structure_registry();
                let mut state = crate::structure::set::StructureState::create_for_normal_with(
                    Some(data),
                    &registry.sets,
                    &|id| registry.structure_biomes(id),
                    biome_source,
                    self.seed,
                );
                state.prepare_lazy_rings(biome_source);
                Arc::new(state)
            })
            .clone()
    }

    /// The already-built `StructureState`, without needing the biome
    /// source/sampler: the first generator thread populates the `OnceLock`
    /// during driver construction (`GenDriver::new`), so any later
    /// server-side structure query (vanilla's
    /// `ChunkGenerator.findNearestMapStructure`, e.g. the eye of ender)
    /// can read it. `None` before any driver was built.
    pub fn cached_structure_state(
        &self,
    ) -> Option<Arc<crate::structure::set::StructureState>> {
        self.structure_state.get().cloned()
    }

    /// The entry for `pos`, created on first touch (`ChunkMap.acquireGeneration`).
    pub fn entry(&self, pos: ChunkPos) -> Arc<GenEntry> {
        let key = pack(pos);
        let shard = &self.entries[pos_shard(pos)];
        if let Some(e) = shard.map.read().get(&key) {
            return e.clone();
        }
        let mut map = shard.map.write();
        if let Some(e) = map.get(&key) {
            return e.clone();
        }
        let entry = Arc::new(GenEntry::new(pos));
        map.insert(key, entry.clone());
        self.stats.entries.fetch_add(1, Ordering::Relaxed);
        self.live_entries.fetch_add(1, Ordering::Relaxed);
        entry
    }

    /// The structure starts of `pos` as `(structure id, references)` when its chunk cache entry
    /// has run STRUCTURE_STARTS (`GenShell.starts`). Creates no entry, and never waits on a
    /// status that is running (`None`, the caller computes the starts instead).
    pub fn generated_starts(&self, pos: ChunkPos) -> Option<Vec<(String, i32)>> {
        let map = self.entries[pos_shard(pos)].map.read();
        let shell = map.get(&pack(pos))?.shell.get()?.clone();
        drop(map);
        Some(shell.starts.iter().map(|(id, start)| (id.clone(), start.lock().references)).collect())
    }

    /// Number of cached entries (O(1) atomic read, zero shard locks).
    #[inline]
    pub fn entry_count(&self) -> usize {
        self.live_entries.load(Ordering::Relaxed) as usize
    }

    /// Publish `refs` onto `entry` and record any structure IDs so spawn probes
    /// can skip `with_references` when no structure references exist.
    pub fn publish_refs(&self, entry: &GenEntry, refs: FxHashMap<String, Vec<i64>>) -> bool {
        if refs.is_empty() {
            return entry.refs.set(None).is_ok();
        }
        {
            let read = self.published_ref_ids.read();
            let missing = refs.keys().any(|k| !read.contains(k));
            drop(read);
            if missing {
                let mut write = self.published_ref_ids.write();
                for k in refs.keys() {
                    if !write.contains(k) {
                        write.insert(k.clone());
                    }
                }
            }
        }
        self.has_nonempty_refs.store(true, Ordering::Release);
        entry.refs.set(Some(Arc::new(refs))).is_ok()
    }

    /// O(1) check for whether any cached chunk has published non-empty structure references.
    #[inline]
    pub fn has_nonempty_refs(&self) -> bool {
        self.has_nonempty_refs.load(Ordering::Acquire)
    }

    /// Inspect the set of structure IDs that have appeared in any published reference map.
    pub fn with_published_ref_ids<R>(&self, f: impl FnOnce(&FxHashSet<String>) -> R) -> R {
        let read = self.published_ref_ids.read();
        f(&read)
    }

    /// Evict positions outside the offline bank's remaining generation
    /// footprint, including their decoration claims. Only call with no
    /// generation in flight; an evicted position must not be touched again.
    /// The live generator never evicts (see the module's "Memory" section).
    pub fn evict_outside(&self, keep: impl Fn(ChunkPos) -> bool) -> usize {
        self.evict_outside_split(&keep, &keep)
    }

    /// Like [`Self::evict_outside`], with independent retention predicates for
    /// chunk entries (`keep_entry`) and decoration claims (`keep_deco`).
    ///
    /// Keeping decoration claims over a wider frontier than heavy proto-chunk
    /// entries allows tile-streamed `PhaseOrdered` exports to drop already-delivered
    /// proto chunks outside the immediate dependency halo while still stopping
    /// predecessor recursion at completed neighbours.
    pub fn evict_outside_split(
        &self,
        keep_entry: impl Fn(ChunkPos) -> bool,
        keep_deco: impl Fn(ChunkPos) -> bool,
    ) -> usize {
        self.evict_and_pack_outside(keep_entry, keep_deco, |_, _| true).0
    }

    /// Like [`Self::evict_outside_split`], and additionally compresses remaining
    /// `Hot` proto cores for which `keep_hot(pos, delivered)` returns `false` into
    /// `CoreSlot::Packed` (~10× smaller). Only call with no generation in flight.
    /// Returns `(evicted_entries, packed_cores)`.
    pub fn evict_and_pack_outside(
        &self,
        keep_entry: impl Fn(ChunkPos) -> bool,
        keep_deco: impl Fn(ChunkPos) -> bool,
        keep_hot: impl Fn(ChunkPos, bool) -> bool,
    ) -> (usize, usize) {
        self.evict_and_pack_outside_budgeted(keep_entry, keep_deco, keep_hot, 0, 4)
    }

    /// Like [`Self::evict_and_pack_outside`], skipping cold-core LZ4 packing
    /// whenever post-eviction hot cores are already at or below `max_hot_cores`,
    /// and using up to `pack_threads` workers when packing or dropping large batches.
    pub fn evict_and_pack_outside_budgeted(
        &self,
        keep_entry: impl Fn(ChunkPos) -> bool,
        keep_deco: impl Fn(ChunkPos) -> bool,
        keep_hot: impl Fn(ChunkPos, bool) -> bool,
        max_hot_cores: u64,
        pack_threads: usize,
    ) -> (usize, usize) {
        let mut removed: Vec<Arc<GenEntry>> = Vec::new();
        for shard in self.entries.iter() {
            let mut map = shard.map.write();
            removed.extend(map.extract_if(|k, _| !keep_entry(unpack(*k))).map(|(_, entry)| entry));
        }
        let evicted = removed.len();
        self.live_entries.fetch_sub(evicted as u64, Ordering::Relaxed);
        self.start_index.invalidate(&removed);
        let workers_max = pack_threads.max(1).min(16);
        if removed.len() >= 128 && workers_max > 1 {
            let workers = workers_max.min(removed.len() / 64).max(1);
            let chunk_sz = removed.len().div_ceil(workers);
            std::thread::scope(|s| {
                for slice in removed.chunks(chunk_sz) {
                    let acct = &self.acct;
                    s.spawn(move || {
                        for entry in slice {
                            let mut st = entry.lock.lock();
                            st.replace_core(acct, entry.pos, CoreSlot::None);
                        }
                    });
                }
            });
            drop(removed);
        } else {
            for entry in removed {
                let mut st = entry.lock.lock();
                st.replace_core(&self.acct, entry.pos, CoreSlot::None);
            }
        }
        let cur_hot = self.acct.hot.load(Ordering::Relaxed);
        let packed = if max_hot_cores > 0 && cur_hot <= max_hot_cores {
            0
        } else {
            let pack_limit = if max_hot_cores > 0 {
                cur_hot.saturating_sub(max_hot_cores) as usize
            } else {
                usize::MAX
            };
            let mut delivered_hot: Vec<Arc<GenEntry>> = Vec::new();
            let mut undelivered_hot: Vec<Arc<GenEntry>> = Vec::new();
            'scan: for shard in self.entries.iter() {
                let map = shard.map.read();
                for entry in map.values() {
                    let delivered = entry.delivered.load(Ordering::Acquire);
                    if !keep_hot(entry.pos, delivered) {
                        let is_hot = {
                            let st = entry.lock.lock();
                            matches!(st.core, CoreSlot::Hot { .. })
                        };
                        if is_hot {
                            if delivered {
                                delivered_hot.push(Arc::clone(entry));
                                if delivered_hot.len() >= pack_limit {
                                    break 'scan;
                                }
                            } else if delivered_hot.len() + undelivered_hot.len() < pack_limit {
                                undelivered_hot.push(Arc::clone(entry));
                            }
                        }
                    }
                }
            }
            let mut to_pack = delivered_hot;
            if to_pack.len() < pack_limit && !undelivered_hot.is_empty() {
                let need = pack_limit - to_pack.len();
                to_pack.extend(undelivered_hot.into_iter().take(need));
            }
            if to_pack.len() >= 64 && workers_max > 1 {
                let workers = workers_max.min(to_pack.len() / 16).max(1);
                let chunk_sz = to_pack.len().div_ceil(workers);
                let packed_total = std::sync::atomic::AtomicUsize::new(0);
                std::thread::scope(|s| {
                    for slice in to_pack.chunks(chunk_sz) {
                        let acct = &self.acct;
                        let packed_total = &packed_total;
                        s.spawn(move || {
                            let mut local = 0usize;
                            for entry in slice {
                                let mut st = entry.lock.lock();
                                if matches!(st.core, CoreSlot::Hot { .. }) {
                                    st.core.compress(acct);
                                    local += 1;
                                }
                            }
                            packed_total.fetch_add(local, Ordering::Relaxed);
                        });
                    }
                });
                packed_total.load(Ordering::Relaxed)
            } else {
                let mut count = 0usize;
                for entry in to_pack {
                    let mut st = entry.lock.lock();
                    if matches!(st.core, CoreSlot::Hot { .. }) {
                        st.core.compress(&self.acct);
                        count += 1;
                    }
                }
                count
            }
        };
        for shard in self.deco.iter() {
            shard.map.lock().retain(|p, _| keep_deco(*p));
        }
        (evicted, packed)
    }

    /// Fast-path pregen delivery: when `pos` already reached `Carvers` and all 9
    /// decoration passes in its 3×3 neighborhood completed (guaranteed right after
    /// `dispatch_carvers` + `dispatch_decorate_dag`), promote `pos` to `Done(Features)`,
    /// run `convert(proto, shell, refs)` directly under `entry.lock` without worker
    /// queue round-trips or `spawn_biome` climate noise, and record delivery.
    /// Returns `None` if any precondition is not met so the caller can fall back to
    /// the general worker pipeline.
    pub fn convert_pregen_ready<T>(
        &self,
        pos: ChunkPos,
        convert: impl FnOnce(&FeatureChunk, &GenShell, &FxHashMap<String, Vec<i64>>) -> T,
    ) -> Option<Result<T, String>> {
        let entry = {
            let map = self.entries[pos_shard(pos)].map.read();
            Arc::clone(map.get(&pack(pos))?)
        };
        if !entry.completed_at_least(ChunkStatus::Carvers) {
            return None;
        }
        // Verify all 9 3×3 decoration passes finished.
        for dz in -1..=1 {
            for dx in -1..=1 {
                let nb = ChunkPos::new(pos.x + dx, pos.z + dz);
                if !matches!(self.deco[pos_shard(nb)].map.lock().get(&nb), Some(DecoState::Done)) {
                    return None;
                }
            }
        }
        let shell = entry.shell.get()?;
        let empty_refs = FxHashMap::default();
        let refs = entry
            .refs
            .get()
            .and_then(|opt| opt.as_deref())
            .unwrap_or(&empty_refs);
        let output = {
            let mut st = entry.lock.lock();
            if st.core.is_retired() {
                return Some(Err(format!(
                    "chunk {pos:?} was retired from the generator cache"
                )));
            }
            if !entry.completed_at_least(ChunkStatus::Features) {
                match &st.status {
                    EntryStatus::Failed(e) => return Some(Err(e.clone())),
                    EntryStatus::Running(_) => return None,
                    _ => {
                        st.status = EntryStatus::Done(ChunkStatus::Features);
                        entry.complete(ChunkStatus::Features);
                        entry.cond.notify_all();
                        self.stats.status_bodies.fetch_add(1, Ordering::Relaxed);
                        self.stats.status_bodies_by_status[ChunkStatus::Features.index() as usize]
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            let proto = st.core.hot_mut(&self.acct)?;
            convert(proto, shell, refs)
        };
        self.note_delivered(pos);
        self.stats.delivered.fetch_add(1, Ordering::Relaxed);
        Some(Ok(output))
    }

    /// `StructureManager`'s cross-chunk start lookup: the published starts of
    /// `pos`, or `None` before its `STRUCTURE_STARTS` completed.
    pub fn shell(&self, pos: ChunkPos) -> Option<Arc<GenShell>> {
        let map = self.entries[pos_shard(pos)].map.read();
        map.get(&pack(pos))?.shell.get().cloned()
    }

    /// Fast-path cross-chunk start lookup (`FG7`): returns `None` without cloning any `Arc`
    /// when `pos` has no structure starts (~97% of chunks).
    pub fn shell_if_non_empty(&self, pos: ChunkPos) -> Option<Arc<GenShell>> {
        let map = self.entries[pos_shard(pos)].map.read();
        let shell = map.get(&pack(pos))?.shell.get()?;
        if shell.starts.is_empty() {
            return None;
        }
        Some(Arc::clone(shell))
    }

    /// `ChunkAccess.getAllReferences` / `getReferencesForStructure`: `pos`'s
    /// published `structuresReferences` map, read through `f` without taking
    /// `entry.lock` (so spawn probes never wait on a worldgen worker running
    /// `NOISE`/`SURFACE`/`CARVERS`/`FEATURES`). Returns `None` before
    /// `STRUCTURE_REFERENCES` completes or when the chunk has no references.
    /// Creates no entry, so it is safe on the spawn path.
    pub fn with_references<R>(
        &self,
        pos: ChunkPos,
        f: impl FnOnce(&FxHashMap<String, Vec<i64>>) -> R,
    ) -> Option<R> {
        let refs = {
            let map = self.entries[pos_shard(pos)].map.read();
            let published = map.get(&pack(pos))?.refs.get()?;
            Arc::clone(published.as_ref()?)
        };
        Some(f(&refs))
    }

    /// Claim the decoration pass for `center`. `true` = this caller runs it;
    /// `false` = another worker runs it (call [`Self::wait_decoration`]).
    /// Record recent generation activity so idle eviction stays dormant while work is active.
    #[inline]
    pub fn note_activity(&self) {
        let ms = self.created.elapsed().as_millis() as u64;
        if self.last_activity_ms.load(Ordering::Relaxed) != ms {
            self.last_activity_ms.store(ms, Ordering::Relaxed);
        }
    }

    /// Time elapsed since the last recorded generation activity.
    #[inline]
    pub fn idle_for(&self) -> Duration {
        let now_ms = self.created.elapsed().as_millis() as u64;
        let last_ms = self.last_activity_ms.load(Ordering::Relaxed);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }

    pub fn claim_decoration(&self, center: ChunkPos) -> bool {
        self.note_activity();
        let mut deco = self.deco[pos_shard(center)].map.lock();
        match deco.get(&center) {
            Some(_) => false,
            None => {
                deco.insert(center, DecoState::Running);
                true
            }
        }
    }

    /// Wait until the decoration pass for `center` completes (or fails).
    pub fn wait_decoration(&self, center: ChunkPos) {
        let shard = &self.deco[pos_shard(center)];
        let mut deco = shard.map.lock();
        while let Some(DecoState::Running) = deco.get(&center) {
            shard.cond.wait(&mut deco);
        }
    }

    /// Publish a finished decoration pass and wake waiters on its shard.
    pub fn finish_decoration(&self, center: ChunkPos) {
        let shard = &self.deco[pos_shard(center)];
        let mut deco = shard.map.lock();
        deco.insert(center, DecoState::Done);
        shard.cond.notify_all();
    }

    /// The 3×3 chunks around `center` (not `center`) whose decoration pass has finished,
    /// encoded as a 9-bit mask (`bit (dz + 1) * 3 + (dx + 1)`). Zero heap allocation.
    pub fn decorated_neighbours(&self, center: ChunkPos) -> u16 {
        let mut mask = 0u16;
        for dz in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let p = ChunkPos::new(center.x + dx, center.z + dz);
                if matches!(self.deco[pos_shard(p)].map.lock().get(&p), Some(DecoState::Done)) {
                    mask |= 1u16 << ((dz + 1) * 3 + (dx + 1));
                }
            }
        }
        mask
    }

    /// Mark a failed decoration pass (a step body panicked) so waiters do not
    /// hang; the entry status carries the failure.
    pub fn fail_decoration(&self, center: ChunkPos) {
        let shard = &self.deco[pos_shard(center)];
        let mut deco = shard.map.lock();
        deco.insert(center, DecoState::Done);
        shard.cond.notify_all();
    }

    /// Records that `pos`'s chunk was delivered to the server (its `generate`
    /// completed) and retires every core whose neighbourhood is now complete.
    ///
    /// **Why retirement is sound.** Let `E` be a position whose
    /// [`DECO_READ_RADIUS`] ball `B(E)` (Chebyshev) is entirely delivered.
    /// (1) A decoration pass with centre `C` touches `E`'s proto chunk only if
    /// `|C − E| ≤ DECO_READ_RADIUS` (3×3 writes need ≤ 1; `CacheReads` reads and
    /// `add_entity` need ≤ the read radius). (2) Every such `C` lies in `B(E)`,
    /// hence is delivered. (3) A delivered `C` ran `decorate_neighbourhood(C)`,
    /// which claims and completes the pass of every centre in `C ± 1`, including
    /// `C` itself, before `C` can be delivered (`ensure_complete` waits for
    /// `run_features`, which waits for each claimed pass). So every pass that
    /// could touch `E` is complete, and none is claimed later: a pass is claimed
    /// only by a job whose position is within 1 of its centre, and those jobs
    /// have all delivered. (4) Step bodies touch only their own entry's core, and
    /// entries that are `Done(FEATURES)` never run a step again, so no other path
    /// reaches `E`'s core: `ensure` returns early for `Done`, `shell`/`refs`/
    /// `structure_piece_at` read the stub, and `generate` on a retired position
    /// returns an error (see `GenDriver::generate`). The core is therefore final
    /// and unreachable, and dropping it changes no later output.
    ///
    /// The per-entry count `ball_delivered` makes this O(`BALL_LEN`) per
    /// delivery: each entry is retired by the delivery that completes its ball.
    pub fn note_delivered(&self, pos: ChunkPos) {
        self.note_activity();
        if !self.retire_enabled.load(Ordering::Relaxed) {
            return;
        }
        let own = self.entry(pos);
        if own.delivered.swap(true, Ordering::AcqRel) {
            return;
        }
        // Atomic `ball_delivered` (`EG1`): 288 of 289 entries take zero entry mutex locks;
        // only the final delivery (`prev + 1 == BALL_LEN`) locks `entry.lock` to retire.
        for dz in -DECO_READ_RADIUS..=DECO_READ_RADIUS {
            for dx in -DECO_READ_RADIUS..=DECO_READ_RADIUS {
                let p = ChunkPos::new(pos.x + dx, pos.z + dz);
                let entry = if dx == 0 && dz == 0 { own.clone() } else { self.entry(p) };
                let prev = entry.ball_delivered.fetch_add(1, Ordering::AcqRel);
                if prev + 1 == BALL_LEN {
                    let mut st = entry.lock.lock();
                    if st.core.present() {
                        st.retire(&self.acct, p);
                    }
                }
            }
        }
    }

    /// One maintenance round. Advances the epoch (so a core is cold after `cold_after` rounds), then compresses cold
    /// hot cores until `max_pack` packings or `budget` of wall time (from this call; `None`: unbounded) is spent,
    /// spills the least recently used packed cores while the packed bytes exceed the budget (or exceed live-play age),
    /// and compacts a sparse spill file.
    pub fn maintain(&self, max_pack: usize, budget: Option<Duration>) -> MemoryReport {
        let timing_start = timing_enabled().then(Instant::now);
        let policy = self.memory_policy();
        let epoch = self.acct.bump_epoch();
        let pregen = self.is_pregen_mode();
        let is_idle = !pregen && policy.idle_after.is_some_and(|after| self.idle_for() >= after);
        let effective_cold_after = if is_idle { 0 } else { policy.cold_after };
        let active_budget = if pregen {
            policy.budget_bytes.max(PREGEN_BUDGET_BYTES)
        } else {
            policy.budget_bytes
        };
        let effective_budget = if is_idle {
            active_budget.min(policy.idle_budget_bytes)
        } else {
            active_budget
        };
        let hot_count = self.acct.hot.load(Ordering::Relaxed);
        let packed_count = self.acct.packed.load(Ordering::Relaxed);
        let packed_bytes = self.acct.packed_bytes();
        // In pregen mode (`EG1`), skip hot-core deflate unless estimated resident bytes
        // exceed 75% of budget (avoids burning zlib CPU on hot chunks about to be retired).
        let est_resident_bytes = hot_count.saturating_mul(96 * 1024).saturating_add(packed_bytes);
        let allow_compress = !pregen || est_resident_bytes > (effective_budget / 4) * 3;
        let need_compress = policy.compress && allow_compress && hot_count > 0;
        let need_age_spill = policy.compress && !pregen && !is_idle && packed_count > 0;
        let need_spill = policy.compress && (packed_bytes > effective_budget || need_age_spill);
        if need_compress || need_spill {
            let deadline = budget.map(|b| Instant::now() + b);
            let keys: Vec<i64> = self.acct.live_keys();
            if need_compress {
                let mut packed = 0usize;
                for key in &keys {
                    if packed >= max_pack || deadline.is_some_and(|d| Instant::now() >= d) {
                        break;
                    }
                    let Some(entry) = self.entries[key_shard(*key)].map.read().get(key).cloned() else {
                        continue;
                    };
                    let Some(mut st) = entry.lock.try_lock() else {
                        continue;
                    };
                    let cold = matches!(
                        st.core,
                        CoreSlot::Hot { touched, .. } if epoch.saturating_sub(touched) >= effective_cold_after
                    ) && !matches!(st.status, EntryStatus::Running(_));
                    if cold {
                        st.core.compress(&self.acct);
                        packed += 1;
                    }
                }
            }
            let over_budget = self.acct.packed_bytes() > effective_budget;
            if over_budget || need_age_spill {
                let mut oldest: Vec<(u64, i64)> = Vec::new();
                for key in &keys {
                    let Some(entry) = self.entries[key_shard(*key)].map.read().get(key).cloned() else {
                        continue;
                    };
                    let Some(st) = entry.lock.try_lock() else {
                        continue;
                    };
                    if let CoreSlot::Packed { touched, .. } = &st.core {
                        if over_budget || epoch.saturating_sub(*touched) >= PACKED_SPILL_AGE_EPOCHS {
                            oldest.push((*touched, *key));
                        }
                    }
                }
                oldest.sort_unstable();
                for (touched, key) in oldest {
                    let aged_out =
                        need_age_spill && epoch.saturating_sub(touched) >= PACKED_SPILL_AGE_EPOCHS;
                    if !aged_out && self.acct.packed_bytes() <= effective_budget {
                        break;
                    }
                    let Some(entry) = self.entries[key_shard(key)].map.read().get(&key).cloned() else {
                        continue;
                    };
                    let Some(mut st) = entry.lock.try_lock() else {
                        continue;
                    };
                    if let Err(e) = st.core.spill(&self.acct) {
                        tracing::warn!("generator cache: spilling a packed core failed, keeping it in memory: {e}");
                        break;
                    }
                }
            }
        }
        // Give shared memo memory back after a burst: the shared carver
        // and prelim caches — pure memos, recomputed on demand — are
        // dropped wholesale and their epochs bumped, which also invalidates
        // every worker-local carver front entry in one step. Triggers:
        // idle (post-burst quiet), or still over budget after the
        // compress/spill work above (the memos are the next-largest
        // resident after the packed cores).
        if is_idle || self.acct.packed_bytes() > effective_budget {
            self.release_shared_caches();
        }
        if is_idle {
            for shard in self.acct.live.iter() {
                let mut live = shard.map.lock();
                if live.capacity() > live.len().saturating_mul(2).saturating_add(16) {
                    live.shrink_to_fit();
                }
            }
            for shard in self.entries.iter() {
                let mut entries = shard.map.write();
                if entries.capacity() > entries.len().saturating_mul(2).saturating_add(16) {
                    entries.shrink_to_fit();
                }
            }
            for shard in self.deco.iter() {
                let mut deco = shard.map.lock();
                if deco.capacity() > deco.len().saturating_mul(2).saturating_add(16) {
                    deco.shrink_to_fit();
                }
            }
        }
        if let Err(e) = self.acct.spill.lock().compact_if_sparse() {
            tracing::warn!("generator cache: compacting the spill file failed: {e}");
        }
        let report = self.memory_report();
        self.log_if_changed(report);
        if let Some(t0) = timing_start {
            record_maintain(t0.elapsed().as_nanos() as u64);
        }
        report
    }

    /// Drops the shared carver-plan and preliminary-surface memos wholesale
    /// (pure functions of seed/column/config, so a later lookup recomputes
    /// the same value) and bumps both cache epochs, invalidating all
    /// worker-local front entries. Returns `(carver plans dropped,
    /// prelim entries dropped)`. Called by [`Self::maintain`] after bursts;
    /// also safe to call explicitly at the end of a batch/pregen run.
    pub fn release_shared_caches(&self) -> (u64, u64) {
        // Skip the epoch bumps when both memos are already empty: maintain
        // may call this every round while over budget, and bumping an empty
        // cache's epoch would only evict workers' local front entries.
        self.border_density_cache.clear_and_shrink();
        self.aquifer_cache.clear_and_shrink();
        if self.carver_cache.len() == 0 && self.prelim_cache.len() == 0 {
            return (0, 0);
        }
        let carvers = self.carver_cache.clear_and_shrink() as u64;
        let prelim = self.prelim_cache.clear_and_shrink() as u64;
        (carvers, prelim)
    }

    fn log_if_changed(&self, report: MemoryReport) {
        let mut last = self.last_log.lock();
        let due = match &*last {
            None => report != MemoryReport::default(),
            Some((at, prev)) => *prev != report && at.elapsed() >= Duration::from_secs(60),
        };
        if due {
            // The process figures cost a `/proc` read and a `mallinfo2` call: taken only for the line that is logged.
            let process = process_memory();
            let mb = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
            // DEBUG: a multi-line memory dump every minute buried the panel's
            // INFO stream (plan item 7); `RUST_LOG=debug` or the file log with a
            // debug filter brings it back.
            tracing::debug!(
                entries = report.entries,
                retired = report.retired,
                hot_cores = report.hot_cores,
                packed_cores = report.packed_cores,
                packed_mb = mb(report.packed_bytes),
                spilled_cores = report.spilled_cores,
                spilled_mb = mb(report.spilled_bytes),
                spill_dead_mb = mb(report.spill_dead_bytes),
                residue_mb = mb(report.residue_bytes),
                palette_entries = report.palette_entries,
                structure_checks = report.structure_checks,
                poi_sections = report.poi_sections,
                delivered = report.delivered,
                carver_plans = report.carver_plans,
                prelim_entries = report.prelim_entries,
                rss_mb = mb(process.rss_bytes),
                heap_in_use_mb = mb(process.heap_in_use),
                heap_free_mb = mb(process.heap_free),
                heap_mmapped_mb = mb(process.heap_mmapped),
                "generator cache memory"
            );
            *last = Some((Instant::now(), report));
        }
    }

    /// The cache's memory counters, read without touching the entries.
    pub fn memory_report(&self) -> MemoryReport {
        let (spilled_bytes, spill_dead_bytes) = {
            let spill = self.acct.spill.lock();
            (spill.live, spill.dead)
        };
        MemoryReport {
            entries: self.entry_count() as u64,
            retired: self.acct.retired.load(Ordering::Relaxed),
            hot_cores: self.acct.hot.load(Ordering::Relaxed),
            packed_cores: self.acct.packed.load(Ordering::Relaxed),
            packed_bytes: self.acct.packed_bytes.load(Ordering::Relaxed),
            spilled_cores: self.acct.spilled.load(Ordering::Relaxed),
            spilled_bytes,
            spill_dead_bytes,
            residue_bytes: self.acct.residue_bytes.load(Ordering::Relaxed),
            palette_entries: self.acct.palette_memos.load(Ordering::Relaxed),
            structure_checks: self.acct.structure_memos.load(Ordering::Relaxed),
            poi_sections: self.poi_sections.load(Ordering::Relaxed),
            delivered: self.stats.delivered.load(Ordering::Relaxed),
            carver_plans: self.carver_cache.len() as u64,
            prelim_entries: self.prelim_cache.len() as u64,
        }
    }

    /// Records the POI sections resident across the levels, for the memory log. The owner of the POI stores (the
    /// maintenance thread) publishes it before each round; the report and the log only read it.
    pub fn publish_poi_sections(&self, sections: u64) {
        self.poi_sections.store(sections, Ordering::Relaxed);
    }

    /// Moves the drivers' memo gauges from one driver's previously published sizes `before` to `now` (biome palettes,
    /// structure checks). Each `GenDriver` calls it with its own change; the report shows the sum over the workers.
    pub(crate) fn adjust_memo_gauges(&self, before: (usize, usize), now: (usize, usize)) {
        gauge_adjust(&self.acct.palette_memos, before.0, now.0);
        gauge_adjust(&self.acct.structure_memos, before.1, now.1);
    }

    /// The accounting, for the driver's core access.
    pub(crate) fn acct(&self) -> &CoreAccounting {
        &self.acct
    }
}

/// Chunk radius of a decoration pass's footprint ([`GenCache::footprint`]):
/// the 3×3 it writes (`blockStateWriteRadius` 1) and the ring of 2 it reads
/// (`CacheReads`) and adds entities to. Its features reach two chunks from
/// the centre (`DECO_CONFLICT_RADIUS`, `driver.rs`).
pub const DECO_FOOTPRINT_RADIUS: i32 = 2;

impl GenCache {
    /// The footprint of a decoration pass centred at `center`: the entries of
    /// the 5×5 around it, ascending by `(z, x)`. A pass takes every lock of its
    /// footprint before any other, in this order, and holds them until it ends.
    /// Two passes whose footprints overlap (centres at most 4 apart on both
    /// axes) never run together; passes whose footprints are disjoint cannot
    /// meet in a write or a footprint read.
    pub fn footprint(&self, center: ChunkPos) -> Vec<Arc<GenEntry>> {
        let r = DECO_FOOTPRINT_RADIUS;
        let mut out = Vec::with_capacity(((2 * r + 1) * (2 * r + 1)) as usize);
        for dz in -r..=r {
            for dx in -r..=r {
                out.push(self.entry(ChunkPos::new(center.x + dx, center.z + dz)));
            }
        }
        out.sort_by_key(|e| (e.pos.z, e.pos.x));
        out
    }
}

/// Guard held for one chunk of a decoration pass's 5×5 footprint:
/// `Write` on the inner 3×3 where blocks are written, `Read` on the outer ring.
pub enum FootprintGuard<'a> {
    Read(RwLockReadGuard<'a, ()>),
    Write(RwLockWriteGuard<'a, ()>),
}

/// Locks the footprint `entries` (from [`GenCache::footprint`], in ascending `(z, x)` order)
/// exclusively on every entry.
pub fn lock_footprint(entries: &[Arc<GenEntry>]) -> Vec<FootprintGuard<'_>> {
    entries.iter().map(|e| FootprintGuard::Write(e.footprint.write())).collect()
}

/// Locks the 5×5 footprint around `center` in ascending `(z, x)` order: write-locks the inner
/// 3×3 (`|dx| <= 1 && |dz| <= 1`) and read-locks the outer ring (`|dx| == 2 || |dz| == 2`).
/// Acquiring locks in global ascending `(z, x)` order keeps mixed read/write locking deadlock-free
/// while letting equal-phase passes (4 chunks apart, sharing only read-only outer border chunks)
/// run concurrently with zero footprint contention.
pub fn lock_footprint_for<'a>(
    center: ChunkPos,
    entries: &'a [Arc<GenEntry>],
) -> Vec<FootprintGuard<'a>> {
    entries
        .iter()
        .map(|e| {
            if (e.pos.x - center.x).abs() <= 1 && (e.pos.z - center.z).abs() <= 1 {
                FootprintGuard::Write(e.footprint.write())
            } else {
                FootprintGuard::Read(e.footprint.read())
            }
        })
        .collect()
}

/// Lock a set of entries in ascending key order (deadlock-free:
/// every multi-lock acquisition in the generator uses this order, and no
/// caller acquires a second lock while holding one of these).
pub fn lock_all<'a>(entries: &'a [Arc<GenEntry>]) -> Vec<MutexGuard<'a, EntryState>> {
    entries.iter().map(|e| e.lock.lock()).collect()
}

/// The chunk positions of `entries`, in the same order as [`lock_all`]'s guards.
pub fn positions_of(entries: &[Arc<GenEntry>]) -> Vec<ChunkPos> {
    entries.iter().map(|e| e.pos).collect()
}

#[cfg(test)]
mod evict_tests {
    use super::*;

    /// The keep predicate sees the unpacked coordinates in their correct
    /// order, and applies to decoration claims as well as cache entries.
    #[test]
    fn evict_outside_keeps_entries_and_claims_inside_the_2d_footprint() {
        let cache = GenCache::new(0, false);
        let keep = |p: ChunkPos| p.x >= 4 && p.z <= 32;
        for x in [3, 4, 5] {
            for z in [31, 32, 33] {
                let pos = ChunkPos::new(x, z);
                cache.entry(pos);
                assert!(cache.claim_decoration(pos));
                cache.finish_decoration(pos);
            }
        }
        assert_eq!(cache.evict_outside(keep), 5);
        assert_eq!(cache.entry_count(), 4);
        for x in [3, 4, 5] {
            for z in [31, 32, 33] {
                let pos = ChunkPos::new(x, z);
                assert_eq!(
                    cache.entries[pos_shard(pos)].map.read().contains_key(&pack(pos)),
                    keep(pos),
                    "{pos:?}"
                );
                assert_eq!(cache.claim_decoration(pos), !keep(pos), "{pos:?}");
            }
        }
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;
    use crate::feature::blocks::HeightmapType;

    fn test_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("worldgen-cache-{}-{name}", std::process::id()))
    }

    /// A proto chunk with every kind of content the packing has to carry.
    fn sample_chunk() -> FeatureChunk {
        let mut sections = ProtoChunkSections::new_with_gen(-64, 384, -64, 384, 3, -2);
        for y in -64i32..320 {
            for z in 0..16usize {
                for x in 0..16usize {
                    if (x * 3 + z * 5 + (y.rem_euclid(7)) as usize) % 4 != 0 {
                        sections.set(x, y, z, BlockState(1 + ((x + z + y.rem_euclid(5) as usize) % 9) as u16));
                    }
                }
            }
        }
        for i in 0..sections.section_count() {
            sections.set_biome_quart(i, 1, 2, 3, 40 + i as u16);
        }
        sections.world_surface_wg[17] = 70;
        sections.ocean_floor_wg[200] = -12;
        sections.post_processing.push((1, 2, 3));
        let mut mask = CarvingMask::new(-64, 320);
        mask.log = Some(Vec::new());
        mask.carve(4, 10, 6);
        mask.carve(15, -64, 0);
        sections.carving_mask = Some(mask);
        let mut chunk = FeatureChunk::new(sections);
        chunk.heightmaps.prime_all(&chunk.sections);
        chunk.block_entities.insert(BlockPos { x: 50, y: 70, z: -30 }, Compound::default());
        chunk.entities.push(GeneratedEntity {
            type_id: "minecraft:zombie".into(),
            x: 1.5,
            y: 66.0,
            z: -2.25,
            nbt: None,
        });
        chunk.pending_leaf_ticks.push(BlockPos { x: 3, y: 80, z: 4 });
        chunk.pending_fluid_ticks.push(BlockPos { x: 5, y: 60, z: 6 });
        chunk
    }

    fn assert_same(a: &FeatureChunk, b: &FeatureChunk) {
        assert_eq!(a.sections.section_count(), b.sections.section_count());
        for i in 0..a.sections.section_count() {
            assert!(a.sections.section(i) == b.sections.section(i), "blocks of section {i}");
            assert!(a.sections.biome_section(i) == b.sections.biome_section(i), "biomes of section {i}");
        }
        assert!(a.sections.world_surface_wg == b.sections.world_surface_wg);
        assert!(a.sections.ocean_floor_wg == b.sections.ocean_floor_wg);
        assert_eq!(a.sections.post_processing, b.sections.post_processing);
        assert_eq!(
            a.sections.carving_mask.as_ref().map(|m| (m.min_y(), m.max_y(), m.to_array(), m.log.clone())),
            b.sections.carving_mask.as_ref().map(|m| (m.min_y(), m.max_y(), m.to_array(), m.log.clone())),
            "carving mask"
        );
        for map in [
            HeightmapType::OceanFloor,
            HeightmapType::WorldSurface,
            HeightmapType::MotionBlocking,
            HeightmapType::MotionBlockingNoLeaves,
        ] {
            assert_eq!(a.heightmaps.primed_values(map), b.heightmaps.primed_values(map), "{map:?}");
        }
        assert_eq!(a.block_entities, b.block_entities);
        assert_eq!(format!("{:?}", a.entities), format!("{:?}", b.entities));
        assert_eq!(a.pending_leaf_ticks, b.pending_leaf_ticks);
        assert_eq!(a.pending_fluid_ticks, b.pending_fluid_ticks);
    }

    #[test]
    fn packing_round_trips_every_field() {
        let chunk = sample_chunk();
        let (image, residue) = encode_core(chunk.clone());
        assert!(image.len() < 192 * 1024, "the image must be smaller than the raw blocks");
        let back = decode_core(&image, residue);
        assert_same(&chunk, &back);
    }

    #[test]
    fn packing_round_trips_absent_optional_fields() {
        let mut sections = ProtoChunkSections::new_with_gen(-64, 384, -64, 384, 3, -2);
        sections.set(1, 0, 1, BlockState(7));
        let chunk = FeatureChunk::new(sections);
        let (image, residue) = encode_core(chunk.clone());
        let back = decode_core(&image, residue);
        assert_same(&chunk, &back);
        assert!(back.sections.carving_mask.is_none(), "no mask stays no mask");
        assert!(back.heightmaps.primed_values(HeightmapType::OceanFloor).is_none(), "unprimed stays unprimed");
    }

    /// A cold generated chunk: solid terrain up to y 60, primed heightmaps and a carved band,
    /// with no block entities and no entities.
    fn realistic_chunk() -> FeatureChunk {
        let mut sections = ProtoChunkSections::new_with_gen(-64, 384, -64, 384, 3, -2);
        for y in -64i32..=60 {
            for z in 0..16usize {
                for x in 0..16usize {
                    sections.set(x, y, z, BlockState(1 + ((x + z) % 3) as u16));
                }
            }
        }
        let mut mask = CarvingMask::new(-64, 320);
        for y in -60i32..40 {
            for z in 0..16i32 {
                for x in 0..16i32 {
                    if (x * 7 + z * 3 + y) % 5 == 0 {
                        mask.carve(x, y, z);
                    }
                }
            }
        }
        sections.carving_mask = Some(mask);
        let mut chunk = FeatureChunk::new(sections);
        chunk.heightmaps.prime_all(&chunk.sections);
        chunk
    }

    /// The in-memory residue of a packed core holds only what the packed image does not cover: heightmaps
    /// and the carving mask are inside the image, so a realistic chunk's residue is a few hundred bytes.
    #[test]
    fn packed_residue_stays_under_a_kib() {
        let acct = CoreAccounting::new();
        let mut slot = CoreSlot::Hot { chunk: Box::new(realistic_chunk()), touched: 0 };
        acct.count(Kind::Hot, true);
        slot.compress(&acct);
        let CoreSlot::Packed { image, residue, .. } = &slot else {
            panic!("a compressed core is packed");
        };
        let bytes = residue.owned_bytes();
        eprintln!("packed realistic chunk: image {} bytes, residue {bytes} bytes", image.len());
        assert!(bytes < 1024, "packed residue is {bytes} bytes, expected under 1 KiB");
    }

    /// A packed image owns exactly the bytes the accounting counts for it: the spill budget is compared with
    /// `image.len()`, so spare capacity is memory the budget cannot bound.
    #[test]
    fn packed_image_keeps_no_spare_capacity() {
        let acct = CoreAccounting::new();
        let mut slot = CoreSlot::Hot { chunk: Box::new(realistic_chunk()), touched: 0 };
        acct.count(Kind::Hot, true);
        slot.compress(&acct);
        let CoreSlot::Packed { image, .. } = &slot else {
            panic!("a compressed core is packed");
        };
        assert_eq!(image.capacity(), image.len(), "a packed image is cut to its length");
    }

    #[test]
    fn packed_and_spilled_cores_inflate_to_the_same_chunk() {
        let acct = CoreAccounting::new();
        *acct.spill.lock() = SpillFile::new(test_dir("roundtrip"));
        let chunk = sample_chunk();
        let mut slot = CoreSlot::Hot { chunk: Box::new(chunk.clone()), touched: 0 };
        acct.count(Kind::Hot, true);

        slot.compress(&acct);
        assert!(matches!(slot, CoreSlot::Packed { .. }));
        slot.spill(&acct).expect("spill");
        assert!(matches!(slot, CoreSlot::Spilled { .. }));
        assert_eq!(acct.spilled.load(Ordering::Relaxed), 1);

        let back = slot.hot_mut(&acct).expect("inflate from the spill file");
        assert_same(&chunk, back);
        assert_eq!(acct.hot.load(Ordering::Relaxed), 1);
        assert_eq!(acct.spilled.load(Ordering::Relaxed), 0);
        assert_eq!(acct.packed_bytes(), 0);

        let mut spill = acct.spill.lock();
        assert_eq!(spill.live, 0, "reading a blob back frees it");
        assert!(spill.dead > 0);
        spill.close();
        let dir = test_dir("roundtrip");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn spill_file_keeps_each_blob_until_taken() {
        let dir = test_dir("blobs");
        let mut spill = SpillFile::new(dir.clone());
        let a = spill.put(&[1u8; 100]).expect("put a");
        let b = spill.put(&[2u8; 50]).expect("put b");
        let c = spill.put(&[3u8; 10]).expect("put c");
        spill.discard(b);
        assert_eq!(spill.take(c), vec![3u8; 10]);
        assert_eq!(spill.take(a), vec![1u8; 100]);
        assert_eq!(spill.live, 0);
        assert_eq!(spill.dead, 160);
        let path = spill.path.clone().expect("the file was created by the first put");
        spill.close();
        assert!(!path.exists(), "close removes the spill file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn retired_core_is_dropped_and_its_stub_remains() {
        let acct = CoreAccounting::new();
        let pos = ChunkPos::new(0, 0);
        let mut st = EntryState::new();
        st.set_core(&acct, pos, sample_chunk());
        assert_eq!(acct.hot.load(Ordering::Relaxed), 1);
        st.retire(&acct, pos);
        assert!(st.core.is_retired());
        assert_eq!(acct.hot.load(Ordering::Relaxed), 0);
        assert_eq!(acct.retired.load(Ordering::Relaxed), 1);
        assert!(!acct.live_contains(pack(pos)));
    }

    /// Maintenance gives the shared memo memory back after a burst: with an
    /// immediately-idle policy, one `maintain` round empties both the
    /// prelim and carver shared caches (epoch bumped, lengths zero), and
    /// `release_shared_caches` on already-empty caches is a no-op that
    /// does not bump the epochs again.
    #[test]
    fn maintain_releases_shared_caches_when_idle() {
        let cache = GenCache::new(7, false);
        cache.prelim_cache.insert(0, 0, 42, 63);
        cache.prelim_cache.insert(16, 16, 43, 64);
        assert_eq!(cache.prelim_cache.len(), 2);
        let epoch_before = cache.prelim_cache.epoch();

        let mut policy = MemoryPolicy::default();
        policy.idle_after = Some(Duration::ZERO);
        cache.set_memory_policy(policy);
        let report = cache.maintain(0, None);
        assert_eq!(report.prelim_entries, 0, "idle maintain drops prelim entries");
        assert_eq!(report.carver_plans, 0);
        assert_eq!(cache.prelim_cache.len(), 0);
        assert!(cache.prelim_cache.epoch() > epoch_before, "clear bumps the epoch");

        // Second release on empty caches: no drops, no epoch bump (so
        // worker-local fronts built since are not needlessly evicted).
        let epoch_after = cache.prelim_cache.epoch();
        let carver_epoch_after = cache.carver_cache.epoch();
        assert_eq!(cache.release_shared_caches(), (0, 0));
        assert_eq!(cache.prelim_cache.epoch(), epoch_after);
        assert_eq!(cache.carver_cache.epoch(), carver_epoch_after);
    }

    /// Explicit release drops exactly what is resident and reports counts.
    #[test]
    fn release_shared_caches_reports_dropped_counts() {
        let cache = GenCache::new(7, false);
        cache.prelim_cache.insert(0, 0, 1, 10);
        cache.prelim_cache.insert(0, 0, 2, 20);
        assert_eq!(cache.release_shared_caches(), (0, 2));
        assert!(cache.prelim_cache.is_empty());
        let report = cache.memory_report();
        assert_eq!(report.prelim_entries, 0);
        assert_eq!(report.carver_plans, 0);
    }

    /// Timing snapshot diffs are per-counter saturating subtractions, and
    /// the mean-stage helper divides by calls (0 calls -> 0).
    #[test]
    fn timing_snapshot_diff_and_mean() {
        let before = GenTimingSnapshot {
            indexed_carver_targets: 1,
            carver_source_positions: 32,
            carver_biome_queries: 7,
            reference_windows: 2,
            start_entry_lookups: 34,
            carver_stage_calls: 10,
            carver_stage_ns: 1_000,
            carver_local_hits: 5,
            carver_local_misses: 5,
            carver_shared_hits: 3,
            carver_shared_builds: 2,
            carver_shared_lock_ns: 700,
            prelim_hits: 8,
            prelim_misses: 2,
            prelim_lock_ns: 90,
            prelim_page_lookups: 1,
            maintain_calls: 4,
            maintain_ns: 400,
        };
        let after = GenTimingSnapshot {
            indexed_carver_targets: 6,
            carver_source_positions: 48,
            carver_biome_queries: 12,
            reference_windows: 4,
            start_entry_lookups: 80,
            carver_stage_calls: 25,
            carver_stage_ns: 4_000,
            carver_local_hits: 20,
            carver_local_misses: 5,
            carver_shared_hits: 3,
            carver_shared_builds: 9,
            carver_shared_lock_ns: 700,
            prelim_hits: 8,
            prelim_misses: 12,
            prelim_lock_ns: 190,
            prelim_page_lookups: 4,
            maintain_calls: 4,
            maintain_ns: 400,
        };
        let d = after.diff(&before);
        assert_eq!(d.indexed_carver_targets, 5);
        assert_eq!(d.carver_source_positions, 16);
        assert_eq!(d.carver_biome_queries, 5);
        assert_eq!(d.reference_windows, 2);
        assert_eq!(d.start_entry_lookups, 46);
        assert_eq!(d.carver_stage_calls, 15);
        assert_eq!(d.carver_stage_ns, 3_000);
        assert_eq!(d.carver_local_hits, 15);
        assert_eq!(d.carver_local_misses, 0);
        assert_eq!(d.carver_shared_builds, 7);
        assert_eq!(d.prelim_misses, 10);
        assert_eq!(d.prelim_page_lookups, 3);
        assert_eq!(d.maintain_ns, 0);
        assert_eq!(d.carver_stage_mean_ns(), 200);
        assert_eq!(GenTimingSnapshot::default().carver_stage_mean_ns(), 0);
        // Saturation: a reset between snapshots never wraps.
        let backwards = before.diff(&after);
        assert_eq!(backwards.carver_stage_ns, 0);
    }

    /// The record hooks land in the snapshot (asserted with `>=` because
    /// counters are process-global and sibling tests may record too).
    #[test]
    fn timing_records_reach_snapshot() {
        set_timing_enabled(true);
        let before = timing_snapshot();
        record_carver_stage(123);
        record_carver_stage(77);
        record_carver_local(true);
        record_carver_shared(false, 55);
        record_prelim(true, 66);
        record_prelim_page(23);
        record_maintain(99);
        let d = timing_snapshot().diff(&before);
        assert!(d.carver_stage_calls >= 2 && d.carver_stage_ns >= 200, "{d:?}");
        assert!(d.carver_local_hits >= 1);
        assert!(d.carver_shared_builds >= 1 && d.carver_shared_lock_ns >= 55);
        assert!(d.prelim_hits >= 1 && d.prelim_page_lookups >= 1 && d.prelim_lock_ns >= 89);
        assert!(d.maintain_calls >= 1 && d.maintain_ns >= 99);
    }

    #[test]
    fn stub_size_is_reported() {
        eprintln!(
            "generator cache stub: GenEntry {} bytes + EntryState {} bytes; a hot core is ~{} KiB of arrays",
            std::mem::size_of::<GenEntry>(),
            std::mem::size_of::<EntryState>(),
            (24 * 8192 + 24 * 128 + 4 * 256 * 4) / 1024
        );
    }
}

#[cfg(test)]
mod structure_lock_tests {
    use super::*;
    use crate::structure::{PiecesContainer, StructureRef, StructureStart, TerrainAdjustment};
    use std::time::Duration;

    /// A `StructureReferences` body reads the starts of its r8 source ring. A decoration pass holds a start while
    /// its `CacheReads` wait on the entries of its ring, so a body that held its own entry while it waited for a
    /// start would close a cycle with that pass. Here another thread holds the source start while the step runs:
    /// the target's entry must stay free during the wait, and the step must finish once the start is released.
    /// The pre-fix body locked the start under the entry, so the entry is held and this fails.
    #[test]
    fn structure_references_do_not_hold_their_entry_while_waiting_for_a_start() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let target = ChunkPos::new(0, 0);
        let source = ChunkPos::new(2, 0);
        let start = Arc::new(parking_lot::Mutex::new(StructureStart {
            structure: Some(StructureRef {
                id: "test:village".to_string(),
                terrain_adaptation: TerrainAdjustment::None,
            }),
            piece_container: PiecesContainer::default(),
            chunk_pos: source,
            references: 1,
        }));
        let mut starts = FxHashMap::default();
        starts.insert("test:village".to_string(), start.clone());
        assert!(cache.entry(source).shell.set(Arc::new(GenShell { pos: source, starts })).is_ok());
        // The r8 ring is already at STRUCTURE_STARTS, so ensure runs only the references step of `target`.
        for dz in -8..=8 {
            for dx in -8..=8 {
                cache.entry(ChunkPos::new(dx, dz)).complete(ChunkStatus::StructureStarts);
            }
        }
        cache.entry(target).lock.lock().status = EntryStatus::Done(ChunkStatus::StructureStarts);

        let blocker = start.lock();
        let mut driver = crate::chunkgen::GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(driver.ensure(target, ChunkStatus::StructureReferences)).unwrap();
        });
        // Sample the target's entry while the body waits for the start. A body that holds its entry for that wait
        // holds it in every sample; a free entry is held only for the brief locks of `ensure`.
        let held = (0..50)
            .filter(|_| {
                std::thread::sleep(Duration::from_millis(5));
                cache.entry(target).lock.try_lock().is_none()
            })
            .count();
        drop(blocker);
        let result = rx.recv_timeout(Duration::from_secs(60));
        worker.join().unwrap();
        assert!(
            held < 25,
            "the StructureReferences body held its entry while it waited for a start ({held} of 50 samples)"
        );
        result
            .expect("the references step did not finish after the start was released")
            .expect("references step failed");
        assert!(cache.entry(target).completed_at_least(ChunkStatus::StructureReferences));
    }
}
