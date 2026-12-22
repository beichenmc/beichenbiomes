//! Async chunk I/O: a small pool of worker threads, each owning a private
//! `RegionFile` map. Requests are routed by *region key* (`chunk >> 5`) so
//! every `.mca` file has exactly one owner — this keeps read-after-write
//! coherent and avoids the aliasing hazard of two open `RegionFile`s on the
//! same file. (Role equivalent to `mc_world::ChunkStore`, but partitioned so
//! `&mut` access stays single-threaded per file.)
//!
//! Requests come from the tick thread over per-worker crossbeam channels;
//! responses come back through one shared channel. Saves carry a
//! pre-serialized NBT payload (the tick thread runs `mc_world::chunk_to_nbt`
//! so workers stay purely I/O).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, Sender};
use mc_data::math::ChunkPos;
use mc_world::chunk::HeightRange;
use mc_world::packet::PacketSnapshot;
use mc_world::anvil::{AnvilError, TerrainFailure};
use mc_world::{Chunk, ReadScratch, RegionCache};

/// Region-file path for `pos` under a worker's region `dir` (diagnostics
/// on typed read failures).
fn region_file_path(dir: &Path, pos: ChunkPos) -> PathBuf {
    let rk = region_key(pos);
    dir.join(format!("r.{}.{}.mca", rk.0, rk.1))
}

/// Scheduling priority for chunk disk reads and tick-thread installs.
///
/// Inner-ring chunks (`r <= 2`) and explicit/spawn/ticket loads preempt
/// outer-ring view fills so fast-moving players and spectators render their
/// immediate surroundings even when tens of thousands of outer-ring reads are
/// queued across the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum LoadPriority {
    /// Immediate surroundings (`r <= 2`), explicit `request_load`, spawn area, tickets.
    High = 0,
    /// Mid-range view rings (`3 <= r <= 5`).
    Mid = 1,
    /// Outer view rings (`r > 5`), halo ring support, and background probes.
    #[default]
    Low = 2,
}

impl LoadPriority {
    /// Priority tier by Chebyshev chunk distance from `center`.
    #[inline]
    pub const fn for_distance(center: ChunkPos, pos: ChunkPos) -> Self {
        let dx = (pos.x - center.x).abs();
        let dz = (pos.z - center.z).abs();
        let dist = if dx >= dz { dx } else { dz };
        if dist <= 2 {
            Self::High
        } else if dist <= 5 {
            Self::Mid
        } else {
            Self::Low
        }
    }

    #[inline]
    pub const fn as_index(self) -> usize {
        self as usize
    }
}

/// One unit of work for a worker.
pub enum IoReq {
    /// Load a chunk; `chunk: None` = not stored (fresh terrain goes through
    /// the worldgen seam — until then we synthesize an empty chunk).
    Load { pos: ChunkPos, prepare_sky: bool, priority: LoadPriority },
    /// Upgrade an already-queued [`IoReq::Load`] for `pos` to a higher priority
    /// tier (`O(1)` lazy promotion, no-op if already served or at `<= priority`).
    BoostLoad { pos: ChunkPos, priority: LoadPriority },
    /// Persist serialized chunk NBT (produced by `mc_world::chunk_to_nbt`).
    Save { pos: ChunkPos, nbt: Vec<u8> },
    /// Persist an already zlib-compressed chunk payload (produced off-worker by
    /// `mc_world::ChunkStore::encode_chunk_compressed` in parallel `World::save_dirty`).
    SaveCompressed { pos: ChunkPos, compressed: Vec<u8> },
    /// Persist a chunk snapshot, encoding it here (`mc_world::chunk_to_nbt`
    /// + `mc_nbt::write_named` on this worker). Pregeneration and the unload
    /// sweep queue one save per chunk, and the encode measured ~1-3 ms each
    /// on the test host — on the tick thread it serialized pregeneration saves.
    SaveOwned { pos: ChunkPos, chunk: Box<Chunk> },
    /// Frame a chunk's packet snapshot off the tick thread: encode the
    /// `LevelChunkWithLight` body + zlib for `threshold` and send the
    /// finished bytes back. Pure CPU — the region map is untouched.
    Frame {
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
    },
    /// Frame a chunk's packet snapshot directly into Bedrock Version 9
    /// `PKT_LEVEL_CHUNK` (`0x3A`) body bytes off the tick thread. Pure CPU —
    /// zero work unless requested for a Bedrock viewer.
    FrameBedrock {
        pos: ChunkPos,
        generation: u64,
        dimension: i32,
        snapshot: Box<PacketSnapshot>,
        mapper: Arc<dyn mc_world::BedrockWorldMapper>,
        obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>>,
    },
    /// Load one chunk's stored entities (`EntityStorage.loadEntities`): the
    /// region read *and* the NBT decode run here, so the tick thread only
    /// instantiates the decoded compounds.
    LoadEntities(ChunkPos),
    /// Read a not-yet-published shutdown save through the worker's usual
    /// quarantine gate, rather than waiting on the shutdown thread.
    LoadStagedEntities(ChunkPos, Option<mc_nbt::Compound>),
    /// Persist one chunk's entities (`EntityStorage.storeEntities`). `tag` is
    /// the chunk's entity compound, handed over by the tick thread; the NBT
    /// encode runs on this worker (`IOWorker.storeAsync`). `None` is vanilla
    /// `IOWorker.STORE_EMPTY` (delete the entry).
    SaveEntities { pos: ChunkPos, tag: Option<mc_nbt::Compound> },
    /// Committed group from the asynchronous redo writer.
    Checkpoint(crate::checkpoint::WorkerBatch),
    /// fsync open region files (autosave + shutdown).
    Flush,
    /// Run the fence's job once this worker has reached it: every write queued to it before the fence has completed
    /// (see [`ChunkIo::after_writes`]).
    Fence(Arc<Fence>),
    /// Stop the worker after draining its queue.
    Stop,
}

/// Work results pushed back to the tick thread.
pub enum IoResp {
    /// Typed read outcome: `chunk: None, error: None` is a clean miss (the
    /// chunk is not stored — generation is legitimate); `error: Some` is a
    /// present-but-unreadable entry that must never be generated over or
    /// saved over (see [`TerrainFailure`]).
    Loaded {
        pos: ChunkPos,
        chunk: Option<Chunk>,
        error: Option<TerrainFailure>,
        /// Highest source from these exact, already-lit blocks. No map is retained.
        sky_top: Option<i32>,
    },
    Saved { pos: ChunkPos, error: Option<String> },
    /// Finished frame (`generation` = the chunk's cache generation at
    /// snapshot time; the tick thread installs it only when still current).
    Framed {
        pos: ChunkPos,
        generation: u64,
        threshold: Option<usize>,
        framed: bytes::Bytes,
    },
    /// Finished Bedrock `PKT_LEVEL_CHUNK` (`0x3A`) body bytes (`generation` =
    /// the chunk's cache generation at snapshot time).
    FramedBedrock {
        pos: ChunkPos,
        generation: u64,
        framed: bytes::Bytes,
    },
    /// Decoded entity payload (`None` = no stored entry — `ChunkEntities`
    /// empty). Arrives independently of the chunk read.
    EntitiesLoaded { pos: ChunkPos, entities: Option<Vec<mc_nbt::Compound>>, error: Option<String> },
    EntitiesSaved { pos: ChunkPos, error: Option<String> },
    Flushed,
}

/// A job that runs once every worker of the pool has reached its [`IoReq::Fence`]. A worker reaches it after the writes queued to
/// it before the fence, so the last worker to arrive knows every earlier write of the pool has completed. A fence that a `Stop`
/// drops never runs its job: shutdown writes `level.dat` itself, after its flush, instead.
pub struct Fence {
    waiting: AtomicUsize,
    job: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Fence {
    /// One worker has reached the fence; the last one runs the job, on its own thread.
    pub(crate) fn arrive(&self) {
        if self.waiting.fetch_sub(1, Ordering::AcqRel) == 1 {
            let job = self.job.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(job) = job {
                job();
            }
        }
    }
}

/// Pure-CPU chunk framing job dispatched to the dedicated framing pool
/// (isolated from disk-bound region `Load`/`Save` workers).
enum FrameJob {
    Java {
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
    },
    Bedrock {
        pos: ChunkPos,
        generation: u64,
        dimension: i32,
        snapshot: Box<PacketSnapshot>,
        mapper: Arc<dyn mc_world::BedrockWorldMapper>,
        obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>>,
    },
}

/// Active worker channels + handles for [`ChunkIo`].
struct ChunkIoPool {
    reqs: Vec<Sender<IoReq>>,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// High-priority lane for inner-ring (`r <= 2`) join/teleport/scatter chunk frames.
    frame_hi_tx: Option<Sender<FrameJob>>,
    /// Normal-priority lane for outer-ring chunk frames.
    frame_lo_tx: Option<Sender<FrameJob>>,
    frame_workers: Vec<std::thread::JoinHandle<()>>,
}

struct LazyIoSpec {
    world_dir: PathBuf,
    workers: usize,
    range: HeightRange,
}

/// The pool handle.
pub struct ChunkIo {
    pool: std::sync::OnceLock<ChunkIoPool>,
    lazy_spec: Option<LazyIoSpec>,
    resp_tx: Sender<IoResp>,
    resp: Receiver<IoResp>,
    /// Sideband channel carrying off-thread pre-scanned POI candidates for each
    /// decoded chunk, sent strictly before the matching [`IoResp::Loaded`] so
    /// [`World::begin_io_tick`] can hand them to `PoiManager` without scanning
    /// 24 block sections on the tick thread.
    poi_scan_tx: Sender<(ChunkPos, crate::poi::ChunkPoiScan)>,
    poi_scan_rx: Receiver<(ChunkPos, crate::poi::ChunkPoiScan)>,
    /// Round-robin cursor for pure-CPU `Frame` / `FrameBedrock` jobs so framing
    /// spreads across all workers instead of serializing behind one region-keyed thread.
    #[allow(dead_code)]
    frame_rr: AtomicUsize,
    /// Count of queued `Save` / `SaveOwned` chunk writes not yet finished by workers.
    pending_saves: Arc<AtomicUsize>,
    /// Resolved chunk `region/` dir (same directory workers read and write).
    pub region_dir: PathBuf,
    /// Resolved `entities/` region dir (sibling of the chunk `region/` dir)
    /// — kept for logging/tests; workers own their own copy.
    pub entity_dir: PathBuf,
}

/// Cached per-region 1024-bit presence table built lazily from each region
/// file's 4 KiB Anvil offset header. Allows fresh-world `/pregen` probes and
/// generator-backed loads to skip `ChunkIo::Load` round-trips when a chunk is
/// provably absent from disk, while always failing closed on any unreadable or
/// partially written file and staying coherent with every queued save.
pub struct RegionPresenceIndex {
    region_dir: PathBuf,
    regions: rustc_hash::FxHashMap<(i32, i32), RegionSlots>,
}

enum RegionSlots {
    Empty,
    Slots([u64; 16]),
}

impl RegionPresenceIndex {
    pub fn new(region_dir: PathBuf) -> Self {
        Self { region_dir, regions: rustc_hash::FxHashMap::default() }
    }

    #[inline]
    fn slot_index(pos: ChunkPos) -> usize {
        (((pos.z & 31) as usize) << 5) | ((pos.x & 31) as usize)
    }

    /// Returns `true` only when `pos` is provably absent from disk and has not
    /// been queued for save during this session. Fails closed (`false`) on any
    /// I/O error or truncated header so damaged files still route through `ChunkIo`.
    pub fn is_definitely_absent(&mut self, pos: ChunkPos) -> bool {
        let rk = region_key(pos);
        if let Some(entry) = self.regions.get(&rk) {
            return match entry {
                RegionSlots::Empty => true,
                RegionSlots::Slots(bits) => {
                    let idx = Self::slot_index(pos);
                    (bits[idx >> 6] & (1u64 << (idx & 63))) == 0
                }
            };
        }
        let path = self.region_dir.join(format!("r.{}.{}.mca", rk.0, rk.1));
        let mut file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.regions.insert(rk, RegionSlots::Empty);
                return true;
            }
            Err(_) => return false,
        };
        // Both offset and timestamp tables must be present. Do not fast-path
        // a zero offset in a half-written 8 KiB header as a generation miss.
        if !matches!(file.metadata(), Ok(meta) if meta.len() >= 8192) {
            return false;
        }
        let mut header = [0u8; 4096];
        let mut got = 0usize;
        while got < header.len() {
            match std::io::Read::read(&mut file, &mut header[got..]) {
                Ok(0) => return false, // truncated or newly created empty file: fail closed
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        let mut bits = [0u64; 16];
        for i in 0..1024usize {
            let off = i * 4;
            let word = u32::from_be_bytes([
                header[off],
                header[off + 1],
                header[off + 2],
                header[off + 3],
            ]);
            if word != 0 {
                bits[i >> 6] |= 1u64 << (i & 63);
            }
        }
        let idx = Self::slot_index(pos);
        let absent = (bits[idx >> 6] & (1u64 << (idx & 63))) == 0;
        self.regions.insert(rk, RegionSlots::Slots(bits));
        absent
    }

    /// Record that `pos` has been queued for save so future probes/loads after
    /// eviction will read it from `ChunkIo` instead of treating it as absent.
    pub fn mark_present(&mut self, pos: ChunkPos) {
        let rk = region_key(pos);
        if !self.regions.contains_key(&rk) {
            // Load existing header if present; if unreadable, leave uncached (fails closed).
            let _ = self.is_definitely_absent(pos);
        }
        if let Some(entry) = self.regions.get_mut(&rk) {
            let idx = Self::slot_index(pos);
            match entry {
                RegionSlots::Empty => {
                    let mut bits = [0u64; 16];
                    bits[idx >> 6] |= 1u64 << (idx & 63);
                    *entry = RegionSlots::Slots(bits);
                }
                RegionSlots::Slots(bits) => {
                    bits[idx >> 6] |= 1u64 << (idx & 63);
                }
            }
        }
    }
}

/// Region directory resolution — mirrors `ChunkStore::open`'s candidates.
fn region_dir(world_dir: &Path) -> PathBuf {
    mc_world::anvil::storage_subdir(world_dir, "minecraft:overworld", "region")
}

/// Partition key: the region coordinate pair for a chunk.
fn region_key(pos: ChunkPos) -> (i32, i32) {
    (pos.x >> 5, pos.z >> 5)
}

fn worker_index(key: (i32, i32), n: usize) -> usize {
    let h = (key.0 as i64).wrapping_mul(31).wrapping_add(key.1 as i64);
    (h.unsigned_abs() % n as u64) as usize
}

impl ChunkIo {
    fn spawn_pool(
        dir: &Path,
        edir: &Path,
        workers: usize,
        range: HeightRange,
        resp_tx: &Sender<IoResp>,
        poi_scan_tx: &Sender<(ChunkPos, crate::poi::ChunkPoiScan)>,
        pending_saves: &Arc<AtomicUsize>,
    ) -> ChunkIoPool {
        std::fs::create_dir_all(dir).ok();
        std::fs::create_dir_all(edir).ok();
        let n = workers.clamp(1, 4);
        let mut reqs = Vec::with_capacity(n);
        let mut handles = Vec::with_capacity(n);
        for i in 0..n {
            let (tx, rx) = crossbeam_channel::unbounded::<IoReq>();
            reqs.push(tx);
            let tx_resp = resp_tx.clone();
            let tx_poi = poi_scan_tx.clone();
            let dir = dir.to_path_buf();
            let edir = edir.to_path_buf();
            let pending = Arc::clone(pending_saves);
            handles.push(
                std::thread::Builder::new()
                    .name(format!("chunk-io-{i}"))
                    .stack_size(mc_nbt::DECODE_THREAD_STACK)
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-io-{i}"));
                        worker(dir, edir, range, rx, tx_resp, tx_poi, pending)
                    })
                    .expect("spawn chunk-io"),
            );
        }
        let (frame_hi_tx, frame_hi_rx) = crossbeam_channel::unbounded::<FrameJob>();
        let (frame_lo_tx, frame_lo_rx) = crossbeam_channel::unbounded::<FrameJob>();
        let frame_n = n.clamp(1, 4);
        let mut frame_workers = Vec::with_capacity(frame_n);
        for i in 0..frame_n {
            let hi_rx = frame_hi_rx.clone();
            let lo_rx = frame_lo_rx.clone();
            let tx_resp = resp_tx.clone();
            frame_workers.push(
                std::thread::Builder::new()
                    .name(format!("chunk-frame-{i}"))
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-frame-{i}"));
                        frame_worker(hi_rx, lo_rx, tx_resp);
                    })
                    .expect("spawn chunk-frame"),
            );
        }
        ChunkIoPool {
            reqs,
            workers: handles,
            frame_hi_tx: Some(frame_hi_tx),
            frame_lo_tx: Some(frame_lo_tx),
            frame_workers,
        }
    }

    /// Spawn `workers` worker threads immediately (clamped 1..=4).
    pub fn spawn(
        world_dir: PathBuf,
        workers: usize,
        range: HeightRange,
    ) -> Self {
        let dir = region_dir(&world_dir);
        let edir = crate::entityio::entity_dir(&dir);
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<IoResp>();
        let (poi_scan_tx, poi_scan_rx) = crossbeam_channel::unbounded();
        let pending_saves = Arc::new(AtomicUsize::new(0));
        let pool = std::sync::OnceLock::new();
        let _ = pool.set(Self::spawn_pool(
            &dir,
            &edir,
            workers,
            range,
            &resp_tx,
            &poi_scan_tx,
            &pending_saves,
        ));
        Self {
            pool,
            lazy_spec: None,
            resp_tx,
            resp: resp_rx,
            poi_scan_tx,
            poi_scan_rx,
            frame_rr: AtomicUsize::new(0),
            pending_saves,
            region_dir: dir,
            entity_dir: edir,
        }
    }

    /// Lazily spawn `workers` worker threads on first I/O or framing request.
    /// Idle secondary dimensions (Nether/End with 0 players) hold zero OS threads
    /// and zero per-thread allocator heaps until first touched.
    pub fn spawn_lazy(
        world_dir: PathBuf,
        workers: usize,
        range: HeightRange,
    ) -> Self {
        let dir = region_dir(&world_dir);
        let edir = crate::entityio::entity_dir(&dir);
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<IoResp>();
        let (poi_scan_tx, poi_scan_rx) = crossbeam_channel::unbounded();
        let pending_saves = Arc::new(AtomicUsize::new(0));
        Self {
            pool: std::sync::OnceLock::new(),
            lazy_spec: Some(LazyIoSpec { world_dir, workers, range }),
            resp_tx,
            resp: resp_rx,
            poi_scan_tx,
            poi_scan_rx,
            frame_rr: AtomicUsize::new(0),
            pending_saves,
            region_dir: dir,
            entity_dir: edir,
        }
    }

    /// Inert I/O handle with zero worker threads and no directory creation,
    /// used by unloaded/tombstoned levels so unloading a dynamic world leaks no OS threads.
    pub fn noop(world_dir: PathBuf) -> Self {
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<IoResp>();
        let (poi_scan_tx, poi_scan_rx) = crossbeam_channel::unbounded();
        let rdir = world_dir.join("region");
        let edir = world_dir.join("entities");
        Self {
            pool: std::sync::OnceLock::new(),
            lazy_spec: None,
            resp_tx,
            resp: resp_rx,
            poi_scan_tx,
            poi_scan_rx,
            frame_rr: AtomicUsize::new(0),
            pending_saves: Arc::new(AtomicUsize::new(0)),
            region_dir: rdir,
            entity_dir: edir,
        }
    }

    #[inline]
    fn ensure_pool(&self) -> Option<&ChunkIoPool> {
        if let Some(p) = self.pool.get() {
            return Some(p);
        }
        let spec = self.lazy_spec.as_ref()?;
        let _ = &spec.world_dir;
        Some(self.pool.get_or_init(|| {
            Self::spawn_pool(
                &self.region_dir,
                &self.entity_dir,
                spec.workers,
                spec.range,
                &self.resp_tx,
                &self.poi_scan_tx,
                &self.pending_saves,
            )
        }))
    }

    /// Queued chunk saves (`Save` / `SaveOwned`) not yet written by storage workers.
    pub fn pending_saves(&self) -> usize {
        self.pending_saves.load(Ordering::Relaxed)
    }

    fn dispatch(&self, pos: ChunkPos) -> Option<&Sender<IoReq>> {
        let pool = self.ensure_pool()?;
        if pool.reqs.is_empty() {
            return None;
        }
        Some(&pool.reqs[worker_index(region_key(pos), pool.reqs.len())])
    }

    /// Round-robin dispatch for pure-CPU chunk framing jobs (`Frame` / `FrameBedrock`)
    /// so spawn-region join storms utilize all workers instead of one region-keyed thread.
    #[allow(dead_code)]
    fn dispatch_frame(&self) -> Option<&Sender<IoReq>> {
        let pool = self.ensure_pool()?;
        if pool.reqs.is_empty() {
            return None;
        }
        let idx = self.frame_rr.fetch_add(1, Ordering::Relaxed) % pool.reqs.len();
        Some(&pool.reqs[idx])
    }

    /// Only sky-enabled installs need the source scan; pure storage probes skip it.
    pub fn load(&self, pos: ChunkPos, prepare_sky: bool) {
        self.load_with_priority(pos, prepare_sky, LoadPriority::High);
    }

    /// Queue a region read at an explicit [`LoadPriority`] tier.
    pub fn load_with_priority(&self, pos: ChunkPos, prepare_sky: bool, priority: LoadPriority) {
        if let Some(tx) = self.dispatch(pos) {
            crate::checkpoint::ordered(tx, IoReq::Load { pos, prepare_sky, priority });
        }
    }

    /// Promote an in-flight region read for `pos` to `priority` if it is still queued.
    pub fn boost_load(&self, pos: ChunkPos, priority: LoadPriority) {
        if let Some(tx) = self.dispatch(pos) {
            crate::checkpoint::ordered(tx, IoReq::BoostLoad { pos, priority });
        }
    }

    /// Queue a chunk save (`nbt` = `mc_world::chunk_to_nbt` output serialized
    /// via `mc_nbt::write_named`).
    pub fn save(&self, pos: ChunkPos, nbt: Vec<u8>) {
        crate::savetrace::record(|| format!("queued chunk {} {}", pos.x, pos.z));
        if let Some(tx) = self.dispatch(pos) {
            crate::checkpoint::region(tx, &self.region_dir, &self.pending_saves, IoReq::Save { pos, nbt });
        }
    }

    /// Queue a chunk save whose NBT is encoded on the worker (see
    /// [`IoReq::SaveOwned`]). The chunk is cloned by the caller, so later
    /// edits never leak into the snapshot.
    pub fn save_owned(&self, pos: ChunkPos, chunk: Box<Chunk>) {
        crate::savetrace::record(|| format!("queued chunk {} {}", pos.x, pos.z));
        if let Some(tx) = self.dispatch(pos) {
            crate::checkpoint::region(tx, &self.region_dir, &self.pending_saves, IoReq::SaveOwned { pos, chunk });
        }
    }

    /// Queue a chunk save whose NBT + zlib compression already ran in parallel
    /// (used by synchronous [`crate::state::World::save_dirty`] to avoid cloning
    /// thousands of chunks and eliminate single-worker encode skew).
    pub fn save_compressed(&self, pos: ChunkPos, compressed: Vec<u8>) {
        crate::savetrace::record(|| format!("queued chunk {} {}", pos.x, pos.z));
        crate::checkpoint::publish();
        if let Some(tx) = self.dispatch(pos) {
            self.pending_saves.fetch_add(1, Ordering::Relaxed);
            if tx.send(IoReq::SaveCompressed { pos, compressed }).is_err() {
                self.pending_saves.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// Queue an off-thread frame of a chunk's packet snapshot on the dedicated CPU framing pool.
    pub fn frame(
        &self,
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
    ) {
        self.frame_priority(pos, generation, snapshot, threshold, section_encoder, false);
    }

    /// Queue an off-thread Java chunk frame with explicit priority (`high_priority = true`
    /// for inner-ring `r <= 2` landing/join/teleport chunks so they preempt outer-ring frames).
    pub fn frame_priority(
        &self,
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
        high_priority: bool,
    ) {
        let Some(pool) = self.ensure_pool() else {
            return;
        };
        let tx = if high_priority {
            pool.frame_hi_tx.as_ref()
        } else {
            pool.frame_lo_tx.as_ref()
        };
        if let Some(tx) = tx {
            let _ = tx.send(FrameJob::Java {
                pos,
                generation,
                snapshot,
                threshold,
                section_encoder,
            });
        }
    }

    /// Queue an off-thread Bedrock Version 9 `PKT_LEVEL_CHUNK` (`0x3A`) encode of
    /// a chunk's packet snapshot on the dedicated CPU framing pool.
    pub fn frame_bedrock(
        &self,
        pos: ChunkPos,
        generation: u64,
        dimension: i32,
        snapshot: Box<PacketSnapshot>,
        mapper: Arc<dyn mc_world::BedrockWorldMapper>,
        obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>>,
    ) {
        let Some(pool) = self.ensure_pool() else {
            return;
        };
        if let Some(tx) = pool.frame_lo_tx.as_ref() {
            let _ = tx.send(FrameJob::Bedrock {
                pos,
                generation,
                dimension,
                snapshot,
                mapper,
                obfuscator,
            });
        }
    }

    /// Queue an entity-chunk load (`EntityStorage.loadEntities`).
    pub fn load_entities(&self, pos: ChunkPos) {
        if let Some(tx) = self.dispatch(pos) {
            crate::checkpoint::ordered(tx, IoReq::LoadEntities(pos));
        }
    }

    /// Queue an entity-chunk save; `tag: None` deletes the stored entry
    /// (vanilla `IOWorker.STORE_EMPTY`). The encode runs on the worker.
    pub fn save_entities(&self, pos: ChunkPos, tag: Option<mc_nbt::Compound>) {
        crate::savetrace::record(|| format!("queued entity {} {}", pos.x, pos.z));
        if let Some(tx) = self.dispatch(pos) {
            crate::checkpoint::region(tx, &self.region_dir, &self.pending_saves, IoReq::SaveEntities { pos, tag });
        }
    }

    /// Run `job` once every write queued to the pool so far has completed, without waiting for it: the caller carries on, and the
    /// last worker to reach the fence runs the job. Each worker's queue is FIFO, so the fence follows that worker's earlier writes.
    /// A worker that is gone counts as arrived. Used for `level.dat`, which must not reach the disk before the chunks it follows.
    pub fn after_writes(&self, job: impl FnOnce() + Send + 'static) {
        let Some(pool) = self.pool.get() else {
            job();
            return;
        };
        if pool.reqs.is_empty() {
            job();
            return;
        }
        let fence = Arc::new(Fence { waiting: AtomicUsize::new(pool.reqs.len()), job: Mutex::new(Some(Box::new(job))) });
        for r in &pool.reqs {
            crate::checkpoint::ordered(r, IoReq::Fence(fence.clone()));
        }
    }

    /// fsync every worker's region files.
    pub fn flush(&self) {
        let Some(pool) = self.pool.get() else {
            return;
        };
        for r in &pool.reqs {
            crate::checkpoint::ordered(r, IoReq::Flush);
        }
    }

    /// fsync every worker's region files and wait until each one has done so (`save-all flush`, shutdown). Responses that arrive
    /// meanwhile (loads, saves) are returned for the caller to keep; the `Flushed` acks are consumed here. A worker that does not
    /// answer keeps this waiting, with an error logged every 10 s, rather than returning with data unsynced.
    pub fn flush_and_wait(&self) -> Vec<IoResp> {
        crate::checkpoint::publish();
        let Some(pool) = self.pool.get() else {
            return Vec::new();
        };
        for r in &pool.reqs {
            let _ = r.send(IoReq::Flush);
        }
        let mut waiting = pool.reqs.len();
        let mut kept = Vec::new();
        while waiting > 0 {
            match self.resp.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(IoResp::Flushed) => waiting -= 1,
                Ok(other) => kept.push(other),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    tracing::error!("chunk flush still waiting for {waiting} writer(s) after 10 s");
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    tracing::error!("chunk writers gone before their flush ack");
                    break;
                }
            }
        }
        kept
    }

    /// Drain results; call once per tick.
    pub fn drain(&self) -> Vec<IoResp> {
        self.resp.try_iter().collect()
    }

    /// Drain pre-scanned POI candidates produced by decode workers into `into`.
    /// Must be called after [`Self::drain`] so every [`IoResp::Loaded`] already
    /// drained has its matching scan present (workers send the scan strictly
    /// before sending `IoResp::Loaded`).
    pub fn drain_poi_scans(
        &self,
        into: &mut rustc_hash::FxHashMap<ChunkPos, crate::poi::ChunkPoiScan>,
    ) {
        for (pos, scan) in self.poi_scan_rx.try_iter() {
            into.insert(pos, scan);
        }
    }

    /// Stop all workers after flushing queued writes, then join.
    pub fn shutdown(mut self) {
        crate::checkpoint::publish();
        if let Some(pool) = self.pool.get_mut() {
            for r in &pool.reqs {
                let _ = r.send(IoReq::Stop);
            }
            for w in pool.workers.drain(..) {
                let _ = w.join();
            }
        }
    }
}

/// Dropping without `shutdown` still stops the workers (in-process test
/// servers own `Server` directly and drop it rather than calling
/// `world.io.shutdown()`).
impl Drop for ChunkIo {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.get_mut() {
            pool.frame_hi_tx.take();
            pool.frame_lo_tx.take();
            for r in &pool.reqs {
                let _ = r.send(IoReq::Stop);
            }
            for w in pool.frame_workers.drain(..) {
                let _ = w.join();
            }
            for w in pool.workers.drain(..) {
                let _ = w.join();
            }
        }
    }
}

/// Dedicated CPU-only chunk framing worker: drains `hi_rx` strictly before `lo_rx`
/// so inner-ring join/teleport chunks never stall behind outer-ring frames or disk saves.
fn frame_worker(hi_rx: Receiver<FrameJob>, lo_rx: Receiver<FrameJob>, resp: Sender<IoResp>) {
    loop {
        let job = match hi_rx.try_recv() {
            Ok(j) => j,
            Err(_) => match lo_rx.try_recv() {
                Ok(j) => j,
                Err(_) => {
                    let mut sel = crossbeam_channel::Select::new();
                    let hi_idx = sel.recv(&hi_rx);
                    let lo_idx = sel.recv(&lo_rx);
                    let oper = sel.select();
                    match oper.index() {
                        i if i == hi_idx => match oper.recv(&hi_rx) {
                            Ok(j) => j,
                            Err(_) => match lo_rx.recv() {
                                Ok(j) => j,
                                Err(_) => break,
                            },
                        },
                        i if i == lo_idx => match oper.recv(&lo_rx) {
                            Ok(j) => j,
                            Err(_) => match hi_rx.recv() {
                                Ok(j) => j,
                                Err(_) => break,
                            },
                        },
                        _ => break,
                    }
                }
            },
        };
        match job {
            FrameJob::Java { pos, generation, snapshot, threshold, section_encoder } => {
                let framed = mc_world::packet::frame_chunk_packet_with_encoder(
                    pos,
                    snapshot.parts(),
                    threshold,
                    section_encoder.as_deref(),
                );
                let _ = resp.send(IoResp::Framed { pos, generation, threshold, framed });
            }
            FrameJob::Bedrock { pos, generation, dimension, snapshot, mapper, obfuscator } => {
                let framed = mc_world::frame_bedrock_chunk_packet(
                    pos,
                    dimension,
                    snapshot.parts(),
                    mapper.as_ref(),
                    obfuscator.as_deref(),
                );
                let _ = resp.send(IoResp::FramedBedrock { pos, generation, framed });
            }
        }
    }
}


/// Priority-tiered foreground read queue for one region worker.
///
/// Order of service:
/// 1. `Frame` / `FrameBedrock` (unblocks already-resident client sends)
/// 2. `Load(High)` — inner rings (`r <= 2`), spawn, tickets, explicit loads
/// 3. `Load(Mid)` — mid rings (`3 <= r <= 5`)
/// 4. 1:1 alternation of `Load(Low)` and `LoadEntities` / `LoadStagedEntities`
///    so outer-ring terrain and entity loads never starve each other while
///    keeping quarantined `Load(High)` strictly ahead of its `LoadEntities`.
///
/// `BoostLoad` upgrades an already-queued `Load` in O(1) via lazy deletion:
/// promoting a `seq` pushes it into the higher tier's deque, and the stale
/// lower-tier slot is skipped in O(1) once popped. Duplicate explicit `Load`s
/// for the same `pos` each receive a distinct `seq` and both execute in order.
struct WorkerReadQueue {
    frames: VecDeque<IoReq>,
    loads: [VecDeque<u64>; 3],
    load_entries: rustc_hash::FxHashMap<u64, (ChunkPos, bool, LoadPriority)>,
    pos_to_seq: rustc_hash::FxHashMap<ChunkPos, u64>,
    entity_reads: VecDeque<IoReq>,
    next_seq: u64,
    entity_turn: bool,
}

impl WorkerReadQueue {
    fn new() -> Self {
        Self {
            frames: VecDeque::new(),
            loads: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
            load_entries: rustc_hash::FxHashMap::default(),
            pos_to_seq: rustc_hash::FxHashMap::default(),
            entity_reads: VecDeque::new(),
            next_seq: 0,
            entity_turn: false,
        }
    }

    fn push(&mut self, req: IoReq) {
        match req {
            IoReq::Frame { .. } | IoReq::FrameBedrock { .. } => self.frames.push_back(req),
            IoReq::Load { pos, prepare_sky, priority } => {
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1);
                self.load_entries.insert(seq, (pos, prepare_sky, priority));
                self.pos_to_seq.entry(pos).or_insert(seq);
                self.loads[priority.as_index()].push_back(seq);
            }
            IoReq::BoostLoad { pos, priority } => {
                if let Some(&seq) = self.pos_to_seq.get(&pos)
                    && let Some(entry) = self.load_entries.get_mut(&seq)
                    && priority < entry.2
                {
                    entry.2 = priority;
                    self.loads[priority.as_index()].push_back(seq);
                }
            }
            IoReq::LoadEntities(_) | IoReq::LoadStagedEntities(..) => {
                self.entity_reads.push_back(req);
            }
            _ => unreachable!("non-read pushed to WorkerReadQueue"),
        }
    }

    fn pop_load_tier(&mut self, tier: usize) -> Option<IoReq> {
        while let Some(seq) = self.loads[tier].pop_front() {
            if let Some((pos, prepare_sky, priority)) = self.load_entries.remove(&seq) {
                if self.pos_to_seq.get(&pos) == Some(&seq) {
                    self.pos_to_seq.remove(&pos);
                }
                return Some(IoReq::Load { pos, prepare_sky, priority });
            }
        }
        None
    }

    fn pop_next(&mut self) -> Option<IoReq> {
        if let Some(req) = self.frames.pop_front() {
            return Some(req);
        }
        if let Some(req) = self.pop_load_tier(LoadPriority::High.as_index()) {
            return Some(req);
        }
        if let Some(req) = self.pop_load_tier(LoadPriority::Mid.as_index()) {
            return Some(req);
        }
        if self.entity_turn {
            self.entity_turn = false;
            if let Some(req) = self.entity_reads.pop_front() {
                return Some(req);
            }
            return self.pop_load_tier(LoadPriority::Low.as_index());
        }
        self.entity_turn = true;
        if let Some(req) = self.pop_load_tier(LoadPriority::Low.as_index()) {
            return Some(req);
        }
        self.entity_reads.pop_front()
    }
}

/// Two priorities inside one worker (vanilla `IOWorker`'s
/// `Priority.FOREGROUND` for reads/frames vs the `tellStorePending`
/// BACKGROUND writes, `IOWorker`): while writes are queued,
/// every newly received `Load`/`LoadEntities`/`Frame` is served before the
/// next write runs, so a player load waits for the one write in flight —
/// never the whole autosave/pregen backlog — and writes and `Flush`es
/// still execute in exact queue order (the region file's bytes depend on
/// the sector allocator seeing saves in that order).
///
/// Read-after-write coherence is `pendingWrites`
/// (`IOWorker`): a read queued behind a write for the *same*
/// chunk is answered from that write's own payload — it never goes to
/// disk, so it trivially sees the data its queue position guarantees.
/// `Stop` ends the worker after every request queued *before* it ran;
/// anything behind it is dropped (the old `return`-on-`Stop` did the
/// same).
fn worker(
    dir: PathBuf,
    edir: PathBuf,
    range: HeightRange,
    rx: Receiver<IoReq>,
    resp: Sender<IoResp>,
    poi_scan_tx: Sender<(ChunkPos, crate::poi::ChunkPoiScan)>,
    pending_saves: Arc<AtomicUsize>,
) {
    let mut files = RegionCache::new(dir);
    // Entity region files are owned by the same worker as the chunk region
    // files of that region key (one `RegionFile` per file, per worker).
    let mut efiles = RegionCache::new(edir);
    // Reuse the same buffers and inflater for chunk and entity region reads.
    let mut scratch = ReadScratch::new();
    // Reusable named-NBT scratch for `SaveOwned` / `SaveEntities` encodes.
    let mut nbt_scratch: Vec<u8> = Vec::with_capacity(64 * 1024);
    // Reusable zlib compressor for batched `IoReq::Save` raw NBT payloads.
    let mut zlib_comp = flate2::Compress::new(
        flate2::Compression::new(mc_world::anvil::region_zlib_level()),
        true,
    );
    let mut zlib_level = mc_world::anvil::region_zlib_level();
    // Terrain entries this worker proved unreadable (permanent failure):
    // their saves are refused here so the stored bytes survive even if a
    // caller queues a save anyway. Loads and saves for one position route
    // to this same worker (region-key dispatch), so the set is coherent.
    // A new Load always re-reads the disk entry: success (the file was
    // repaired) clears the mark; failure refreshes it.
    let mut terrain_quarantine: rustc_hash::FxHashMap<ChunkPos, TerrainFailure> =
        rustc_hash::FxHashMap::default();
    // Positions whose entity read failed on this worker: entity writes are
    // refused until a re-read succeeds, mirroring the tick thread's
    // `entity_quarantine` (defense in depth — the stored entity entry must
    // not be overwritten over a payload nobody could read).
    let mut entity_quarantine: rustc_hash::FxHashSet<ChunkPos> = rustc_hash::FxHashSet::default();
    // Queued writes/flush/stop, in channel order — the BACKGROUND side.
    let mut writes: VecDeque<IoReq> = VecDeque::new();
    // Priority-tiered foreground reads: drains newly arrived messages from `rx`
    // before every single read so an urgent inner-ring `Load(High)` or
    // `BoostLoad` immediately preempts thousands of queued `Load(Low)` reads,
    // while never overtaking a queued `Checkpoint` barrier in `writes`.
    let mut read_queue = WorkerReadQueue::new();
    // Track only region files written since the last `Flush` so `save-all flush`
    // never issues hundreds of `fdatasync` syscalls on unmodified read-only `.mca` files.
    let mut dirty_regions: rustc_hash::FxHashSet<(i32, i32)> = rustc_hash::FxHashSet::default();
    let mut dirty_entity_regions: rustc_hash::FxHashSet<(i32, i32)> = rustc_hash::FxHashSet::default();
    let mut all_regions_dirty = false;
    let mut needs_trim = false;
    'outer: loop {
        // A queued checkpoint must be applied before any later read. It
        // cannot be decoded through the normal pending-write lookup.
        while !matches!(writes.back(), Some(IoReq::Checkpoint(_))) {
            let Ok(req) = rx.try_recv() else { break };
            match req {
                IoReq::Load { .. }
                | IoReq::BoostLoad { .. }
                | IoReq::LoadEntities(_)
                | IoReq::LoadStagedEntities(..)
                | IoReq::Frame { .. }
                | IoReq::FrameBedrock { .. } => read_queue.push(req),
                other => writes.push_back(other),
            }
        }
        if let Some(req) = read_queue.pop_next() {
            needs_trim = true;
            serve_read(
                req,
                &mut writes,
                &mut files,
                &mut efiles,
                &mut scratch,
                range,
                &resp,
                &poi_scan_tx,
                &mut terrain_quarantine,
                &mut entity_quarantine,
            );
            continue 'outer;
        }
        // Batch consecutive chunk saves (`Save` / `SaveOwned` / `SaveCompressed`) grouped by
        // region through `RegionFile::write_compressed_batch` so multi-chunk autosaves,
        // unloads, `save-all`, and `/pregen` flush headers once per region instead of 2×N.
        if writes.len() >= 2
            && matches!(
                writes.front(),
                Some(IoReq::Save { .. } | IoReq::SaveOwned { .. } | IoReq::SaveCompressed { .. })
            )
            && matches!(
                writes.get(1),
                Some(IoReq::Save { .. } | IoReq::SaveOwned { .. } | IoReq::SaveCompressed { .. })
            )
        {
            needs_trim = true;
            exec_save_batch(
                &mut writes,
                &mut files,
                &mut dirty_regions,
                &mut zlib_comp,
                &mut zlib_level,
                &resp,
                &pending_saves,
                &terrain_quarantine,
            );
            continue;
        }
        match writes.pop_front() {
            Some(req) => {
                needs_trim = true;
                if exec_write(
                    req,
                    &mut files,
                    &mut efiles,
                    &mut dirty_regions,
                    &mut dirty_entity_regions,
                    &mut all_regions_dirty,
                    &mut nbt_scratch,
                    &resp,
                    &pending_saves,
                    &terrain_quarantine,
                    &entity_quarantine,
                ) {
                    break 'outer;
                }
            }
            None => {
                // One-shot allocator trim after 2 s idle, then block indefinitely
                // on kernel futex (zero periodic idle wakeups, zero spin-yield).
                let recv_res = if needs_trim {
                    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                        Ok(req) => Ok(req),
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                            if nbt_scratch.capacity() > 256 * 1024 {
                                nbt_scratch = Vec::with_capacity(64 * 1024);
                            }
                            crate::trim_thread_allocator();
                            needs_trim = false;
                            continue 'outer;
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => Err(()),
                    }
                } else {
                    rx.recv().map_err(|_| ())
                };
                match recv_res {
                    Ok(req) => {
                        match req {
                            IoReq::Load { .. }
                            | IoReq::BoostLoad { .. }
                            | IoReq::LoadEntities(_)
                            | IoReq::LoadStagedEntities(..)
                            | IoReq::Frame { .. }
                            | IoReq::FrameBedrock { .. } => read_queue.push(req),
                            other => writes.push_back(other),
                        }
                        continue 'outer;
                    }
                    Err(()) => break 'outer,
                }
            }
        }
    }
    efiles.close_all();
    files.close_all();
}

/// Maximum consecutive chunk saves coalesced into a single per-region
/// `write_compressed_batch` pass before yielding back to foreground reads/frames.
const SAVE_BATCH_MAX: usize = 32;

/// Drain up to [`SAVE_BATCH_MAX`] consecutive `Save` / `SaveOwned` / `SaveCompressed`
/// requests from `writes`, compress their NBT payloads if needed, group by region key
/// in first-seen order, and persist each region with a single `write_compressed_batch` call.
fn exec_save_batch(
    writes: &mut VecDeque<IoReq>,
    files: &mut RegionCache,
    dirty_regions: &mut rustc_hash::FxHashSet<(i32, i32)>,
    zlib_comp: &mut flate2::Compress,
    zlib_level: &mut u32,
    resp: &Sender<IoResp>,
    pending_saves: &AtomicUsize,
    terrain_quarantine: &rustc_hash::FxHashMap<ChunkPos, TerrainFailure>,
) {
    let mut encoded: Vec<(ChunkPos, Vec<u8>)> = Vec::with_capacity(SAVE_BATCH_MAX);
    while encoded.len() < SAVE_BATCH_MAX
        && matches!(
            writes.front(),
            Some(IoReq::Save { .. } | IoReq::SaveOwned { .. } | IoReq::SaveCompressed { .. })
        )
    {
        match writes.pop_front().expect("checked front") {
            IoReq::SaveCompressed { pos, compressed } => {
                if terrain_quarantine.contains_key(&pos) {
                    let _ = resp.send(IoResp::Saved {
                        pos,
                        error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; save refused")),
                    });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                    continue;
                }
                encoded.push((pos, compressed));
            }
            IoReq::SaveOwned { pos, chunk } => {
                if terrain_quarantine.contains_key(&pos) {
                    let _ = resp.send(IoResp::Saved {
                        pos,
                        error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; save refused")),
                    });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                    continue;
                }
                match mc_world::ChunkStore::encode_chunk_compressed(&chunk) {
                    Ok(compressed) => encoded.push((pos, compressed)),
                    Err(e) => {
                        let _ = resp.send(IoResp::Saved { pos, error: Some(format!("encode: {e}")) });
                        let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                    }
                }
            }
            IoReq::Save { pos, nbt } => {
                if terrain_quarantine.contains_key(&pos) {
                    let _ = resp.send(IoResp::Saved {
                        pos,
                        error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; save refused")),
                    });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                    continue;
                }
                let want = mc_world::anvil::region_zlib_level();
                zlib_comp.reset();
                if want != *zlib_level {
                    if zlib_comp.set_level(flate2::Compression::new(want)).is_err() {
                        *zlib_comp = flate2::Compress::new(flate2::Compression::new(want), true);
                    }
                    *zlib_level = want;
                }
                let mut compressed = Vec::with_capacity((nbt.len() / 2).max(1024));
                loop {
                    let consumed = zlib_comp.total_in() as usize;
                    match zlib_comp.compress_vec(
                        &nbt[consumed..],
                        &mut compressed,
                        flate2::FlushCompress::Finish,
                    ) {
                        Ok(flate2::Status::StreamEnd) => break,
                        Ok(_) => compressed.reserve(compressed.capacity() / 2 + 1024),
                        Err(e) => {
                            let _ = resp.send(IoResp::Saved { pos, error: Some(format!("compress: {e}")) });
                            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                            compressed.clear();
                            break;
                        }
                    }
                }
                if !compressed.is_empty() {
                    encoded.push((pos, compressed));
                }
            }
            _ => unreachable!(),
        }
    }
    if encoded.is_empty() {
        return;
    }

    let mut region_order: Vec<(i32, i32)> = Vec::new();
    let mut by_region: rustc_hash::FxHashMap<(i32, i32), Vec<usize>> = rustc_hash::FxHashMap::default();
    for (idx, (pos, _)) in encoded.iter().enumerate() {
        let rk = region_key(*pos);
        by_region
            .entry(rk)
            .or_insert_with(|| {
                region_order.push(rk);
                Vec::new()
            })
            .push(idx);
    }

    for rk in region_order {
        let Some(indices) = by_region.remove(&rk) else {
            continue;
        };
        // `(is_preflight_malformed, message)`: only a preflight
        // `MalformedHeader` (nothing was written) may be retried
        // one-by-one below; any other failure keeps the whole-batch error.
        let batch_res: Result<(), (bool, String)> = (|| {
            let rf = files
                .get_or_open(rk, true)
                .map_err(|e| (false, format!("open {rk:?}: {e}")))?
                .ok_or_else(|| (false, format!("cannot create region {rk:?}")))?;
            let pairs: Vec<(ChunkPos, &[u8])> = indices
                .iter()
                .map(|&i| (encoded[i].0, encoded[i].1.as_slice()))
                .collect();
            rf.write_compressed_batch(&pairs).map_err(|e| {
                let malformed = matches!(e, AnvilError::MalformedHeader(_));
                (malformed, format!("write batch {rk:?}: {e}"))
            })
        })();
        match batch_res {
            Ok(()) => {
                dirty_regions.insert(rk);
                for &i in &indices {
                    let pos = encoded[i].0;
                    crate::savetrace::record(|| format!("written chunk {} {}", pos.x, pos.z));
                    let _ = resp.send(IoResp::Saved { pos, error: None });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                }
            }
            Err((true, _)) => {
                // One malformed slot failed the batch preflight before a
                // single sector was planned: retry each chunk on its own
                // so healthy siblings still land and only the malformed
                // position reports an error.
                for &i in &indices {
                    let pos = encoded[i].0;
                    let result = (|| -> Result<(), String> {
                        let rf = files
                            .get_or_open(rk, true)
                            .map_err(|e| format!("open {rk:?}: {e}"))?
                            .ok_or_else(|| format!("cannot create region {rk:?}"))?;
                        rf.write_compressed_chunk(pos, &encoded[i].1)
                            .map_err(|e| format!("write {pos:?}: {e}"))
                    })();
                    match result {
                        Ok(()) => {
                            dirty_regions.insert(rk);
                            crate::savetrace::record(|| format!("written chunk {} {}", pos.x, pos.z));
                            let _ = resp.send(IoResp::Saved { pos, error: None });
                        }
                        Err(err) => {
                            let _ = resp.send(IoResp::Saved { pos, error: Some(err) });
                        }
                    }
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                }
            }
            Err((false, err)) => {
                for &i in &indices {
                    let pos = encoded[i].0;
                    let _ = resp.send(IoResp::Saved { pos, error: Some(err.clone()) });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                }
            }
        }
    }
}

/// The FOREGROUND half of one request: a chunk/entity load or an
/// off-thread frame. `writes` is the not-yet-executed write backlog — the
/// only writes a read must see, since every earlier write already ran.
fn serve_read(
    req: IoReq,
    writes: &mut VecDeque<IoReq>,
    files: &mut RegionCache,
    efiles: &mut RegionCache,
    scratch: &mut ReadScratch,
    range: HeightRange,
    resp: &Sender<IoResp>,
    poi_scan_tx: &Sender<(ChunkPos, crate::poi::ChunkPoiScan)>,
    terrain_quarantine: &mut rustc_hash::FxHashMap<ChunkPos, TerrainFailure>,
    entity_quarantine: &mut rustc_hash::FxHashSet<ChunkPos>,
) {
    match req {
        IoReq::Load { pos, prepare_sky, .. } => {
            // A quarantined position never answers from a pending write
            // (that write will be refused when it runs): re-read the disk
            // entry so a repaired file clears the quarantine and a still
            // damaged one refreshes the failure record.
            let result = if terrain_quarantine.contains_key(&pos) {
                // The cached handle predates any in-place repair: its
                // sector offsets (and malformed-slot marks) describe the
                // damaged file, so a re-read through it returns void or a
                // neighbour's record even after the repair rewrote the
                // layout. Drop the handle so this re-read opens the
                // repaired file fresh.
                if let Err(e) = files.invalidate(pos) {
                    tracing::warn!("region invalidate for quarantined {pos:?} failed: {e}");
                }
                load_chunk(files, range, pos, scratch)
            } else {
                // Newest pending write for this pos = what the FIFO answer
                // would have been.
                let dep = writes.iter_mut().rev().find(|w| {
                    matches!(w,
                        IoReq::Save { pos: p, .. }
                            | IoReq::SaveOwned { pos: p, .. }
                            | IoReq::SaveCompressed { pos: p, .. }
                            if *p == pos)
                });
                match dep.and_then(save_payload) {
                    Some(nbt) => decode_chunk(nbt, range, pos, files.dir()),
                    None => load_chunk(files, range, pos, scratch),
                }
            };
            match &result {
                Ok(_) => {
                    terrain_quarantine.remove(&pos);
                }
                Err(failure) if failure.is_permanent() => {
                    terrain_quarantine.insert(pos, failure.clone());
                }
                Err(_) => {}
            }
            let (msg, poi_scan) = loaded_with_poi(pos, prepare_sky, result);
            if let Some(scan) = poi_scan {
                let _ = poi_scan_tx.send((pos, scan));
            }
            let _ = resp.send(msg);
        }
        IoReq::LoadEntities(pos) | IoReq::LoadStagedEntities(pos, _) => {
            // Region read + NBT decode both run here
            // (`EntityStorage.loadEntities` on the deserializer queue).
            // A terrain-quarantined position's entity payload is
            // suppressed: instantiating entities against an unreadable
            // terrain chunk (and later storing them back) must not happen.
            // The error answer also keeps the tick thread from retrying —
            // it checks the terrain quarantine first.
            if terrain_quarantine.contains_key(&pos) {
                let _ = resp.send(IoResp::EntitiesLoaded {
                    pos,
                    entities: None,
                    error: Some(format!(
                        "terrain-quarantined: chunk {pos:?} terrain entry is unreadable; entity read suppressed"
                    )),
                });
            } else {
                let dep = match &req {
                    IoReq::LoadStagedEntities(_, tag) => Some(tag),
                    _ => writes.iter().rev().find_map(|w| match w {
                        IoReq::SaveEntities { pos: p, tag } if *p == pos => Some(tag),
                        _ => None,
                    }),
                };
                let result = match dep {
                    Some(Some(tag)) => crate::entityio::parse_entities(tag, pos).map(Some),
                    Some(None) => Ok(None), // STORE_EMPTY
                    None => crate::entityio::load_entity_chunk(efiles, pos, scratch),
                };
                let resp_msg = match result {
                    Ok(entities) => {
                        entity_quarantine.remove(&pos);
                        IoResp::EntitiesLoaded { pos, entities, error: None }
                    }
                    Err(e) => {
                        entity_quarantine.insert(pos);
                        IoResp::EntitiesLoaded { pos, entities: None, error: Some(e) }
                    }
                };
                let _ = resp.send(resp_msg);
            }
        }
        IoReq::Frame { pos, generation, snapshot, threshold, section_encoder } => {
            // Pure CPU: encode + zlib on this worker; the tick thread
            // only ever enqueues the finished bytes. Skipping the wait
            // for the file map keeps frames unaffected by I/O stalls.
            let framed = mc_world::packet::frame_chunk_packet_with_encoder(
                pos,
                snapshot.parts(),
                threshold,
                section_encoder.as_deref(),
            );
            let _ = resp.send(IoResp::Framed { pos, generation, threshold, framed });
        }
        IoReq::FrameBedrock { pos, generation, dimension, snapshot, mapper, obfuscator } => {
            let framed = mc_world::frame_bedrock_chunk_packet(
                pos,
                dimension,
                snapshot.parts(),
                mapper.as_ref(),
                obfuscator.as_deref(),
            );
            let _ = resp.send(IoResp::FramedBedrock { pos, generation, framed });
        }
        _ => unreachable!("only reads reach serve_read"),
    }
}

/// Sync a region directory (and its parent) so newly created `.mca` / `.mcc`
/// entries are durable on POSIX filesystems.
fn sync_region_dirs(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(f) = std::fs::File::open(dir) {
            let _ = f.sync_all();
        }
        if let Some(parent) = dir.parent()
            && !parent.as_os_str().is_empty()
            && let Ok(f) = std::fs::File::open(parent)
        {
            let _ = f.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// The BACKGROUND half: one write or `Flush`, in queue order. Returns
/// `true` on `Stop` (everything queued behind it is dropped).
#[allow(clippy::too_many_arguments)]
fn exec_write(
    req: IoReq,
    files: &mut RegionCache,
    efiles: &mut RegionCache,
    dirty_regions: &mut rustc_hash::FxHashSet<(i32, i32)>,
    dirty_entity_regions: &mut rustc_hash::FxHashSet<(i32, i32)>,
    all_regions_dirty: &mut bool,
    nbt_scratch: &mut Vec<u8>,
    resp: &Sender<IoResp>,
    pending_saves: &AtomicUsize,
    terrain_quarantine: &rustc_hash::FxHashMap<ChunkPos, TerrainFailure>,
    entity_quarantine: &rustc_hash::FxHashSet<ChunkPos>,
) -> bool {
    match req {
        IoReq::Save { pos, nbt } => {
            if terrain_quarantine.contains_key(&pos) {
                let _ = resp.send(IoResp::Saved {
                    pos,
                    error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; save refused")),
                });
            } else {
                let r = save_chunk(files, pos, &nbt);
                if matches!(r, IoResp::Saved { error: None, .. }) {
                    dirty_regions.insert(region_key(pos));
                }
                let _ = resp.send(r);
            }
            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
        }
        IoReq::SaveCompressed { pos, compressed } => {
            if terrain_quarantine.contains_key(&pos) {
                let _ = resp.send(IoResp::Saved {
                    pos,
                    error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; save refused")),
                });
            } else {
                let key = region_key(pos);
                let result = (|| -> Result<(), String> {
                    let rf = files
                        .get_or_open(key, true)
                        .map_err(|e| format!("open {key:?}: {e}"))?
                        .ok_or_else(|| format!("cannot create region {key:?}"))?;
                    rf.write_compressed_chunk(pos, &compressed)
                        .map_err(|e| format!("write {pos:?}: {e}"))
                })();
                match result {
                    Ok(()) => {
                        dirty_regions.insert(key);
                        crate::savetrace::record(|| format!("written chunk {} {}", pos.x, pos.z));
                        let _ = resp.send(IoResp::Saved { pos, error: None });
                    }
                    Err(e) => {
                        let _ = resp.send(IoResp::Saved { pos, error: Some(e) });
                    }
                }
            }
            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
        }
        IoReq::SaveOwned { pos, chunk } => {
            if terrain_quarantine.contains_key(&pos) {
                let _ = resp.send(IoResp::Saved {
                    pos,
                    error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; save refused")),
                });
            } else if let Err(e) = mc_world::write_chunk_nbt_bytes(&chunk, nbt_scratch) {
                // Stream directly into the worker's reusable NBT buffer without
                // allocating an intermediate Compound DOM tree.
                let _ = resp.send(IoResp::Saved { pos, error: Some(format!("encode: {e}")) });
            } else {
                let r = save_chunk(files, pos, nbt_scratch);
                if matches!(r, IoResp::Saved { error: None, .. }) {
                    dirty_regions.insert(region_key(pos));
                }
                let _ = resp.send(r);
            }
            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
        }
        IoReq::SaveEntities { pos, tag } => {
            // Worker-side quarantine gate (defense in depth behind the
            // tick thread's own marks): refuse entity writes for a
            // terrain-quarantined position, and for one whose entity read
            // failed on this worker and has not since succeeded.
            if terrain_quarantine.contains_key(&pos) || entity_quarantine.contains(&pos) {
                let _ = resp.send(IoResp::EntitiesSaved {
                    pos,
                    error: Some(format!("terrain-quarantined: chunk {pos:?} stored entry is unreadable; entity save refused")),
                });
                return false;
            }
            // The NBT encode runs here, off the tick thread.
            let has_tag = if let Some(tag) = tag {
                nbt_scratch.clear();
                // A failed encode must refuse the write, not store the
                // partial bytes: an empty/partial entity chunk would
                // silently replace the stored entities with nothing.
                if let Err(e) = mc_nbt::write_named("", &tag, nbt_scratch) {
                    let _ = resp.send(IoResp::EntitiesSaved {
                        pos,
                        error: Some(format!("entity chunk {pos:?} encode failed, stored entry untouched: {e}")),
                    });
                    return false;
                }
                true
            } else {
                false
            };
            let result = crate::entityio::save_entity_chunk(
                efiles,
                pos,
                has_tag.then_some(nbt_scratch.as_slice()),
                // Live saves stamp the wall clock, as vanilla.
                None,
            );
            if result.is_ok() {
                dirty_entity_regions.insert(region_key(pos));
                crate::savetrace::record(|| format!("written entity {} {}", pos.x, pos.z));
            }
            let _ = resp.send(IoResp::EntitiesSaved { pos, error: result.err() });
        }
        IoReq::Flush => {
            // `RegionFileStorage.flush` (`RegionFileStorage`):
            // `sync_data` only region handles that received writes since the last
            // flush (skipping hundreds of unmodified read-only `.mca` handles open
            // in `RegionCache`), keeping files open for subsequent reads.
            if *all_regions_dirty {
                for cache in [&mut *efiles, &mut *files] {
                    if let Err(e) = cache.sync_all() {
                        tracing::warn!("region flush failed: {e}");
                    }
                }
                dirty_regions.clear();
                dirty_entity_regions.clear();
                *all_regions_dirty = false;
            } else {
                if !dirty_entity_regions.is_empty() {
                    for rk in dirty_entity_regions.drain() {
                        match efiles.get_or_open(rk, false) {
                            Ok(Some(rf)) => {
                                if let Err(e) = rf.sync() {
                                    tracing::warn!("entity region flush {rk:?} failed: {e}");
                                }
                            }
                            Ok(None) => {}
                            Err(e) => tracing::warn!("entity region flush open {rk:?} failed: {e}"),
                        }
                    }
                    sync_region_dirs(efiles.dir());
                }
                if !dirty_regions.is_empty() {
                    for rk in dirty_regions.drain() {
                        match files.get_or_open(rk, false) {
                            Ok(Some(rf)) => {
                                if let Err(e) = rf.sync() {
                                    tracing::warn!("region flush {rk:?} failed: {e}");
                                }
                            }
                            Ok(None) => {}
                            Err(e) => tracing::warn!("region flush open {rk:?} failed: {e}"),
                        }
                    }
                    sync_region_dirs(files.dir());
                }
            }
            let _ = resp.send(IoResp::Flushed);
        }
        IoReq::Checkpoint(batch) => {
            *all_regions_dirty = true;
            batch.run(files, efiles, pending_saves, resp, |pos, entity| {
                terrain_quarantine.contains_key(&pos) || (entity && entity_quarantine.contains(&pos))
            });
        }
        IoReq::Fence(fence) => fence.arrive(),
        IoReq::Stop => return true,
        IoReq::Load { .. }
        | IoReq::BoostLoad { .. }
        | IoReq::LoadEntities(_)
        | IoReq::LoadStagedEntities(..)
        | IoReq::Frame { .. }
        | IoReq::FrameBedrock { .. } => {
            unreachable!("reads never enter the write backlog")
        }
    }
    false
}

/// The serialized named-NBT a queued chunk write carries — the byte source
/// a read-after-write answer needs (`IOWorker.PendingStore.data`,
/// `IOWorker`). `Save` owns its bytes already; `SaveOwned`
/// encodes here (once — the request is upgraded to `Save` so the eventual
/// write stores the same bytes without encoding twice). `None` = not
/// usable (encode failure): the caller falls back to the disk path and the
/// write reports its encode error when it runs.
fn save_payload(req: &mut IoReq) -> Option<&[u8]> {
    match req {
        IoReq::SaveOwned { pos, chunk } => {
            let mut nbt = Vec::with_capacity(64 * 1024);
            mc_world::write_chunk_nbt_bytes(chunk, &mut nbt).ok()?;
            *req = IoReq::Save { pos: *pos, nbt };
        }
        IoReq::SaveCompressed { pos, compressed } => {
            use std::io::Read as _;
            let mut dec = flate2::read::ZlibDecoder::new(compressed.as_slice());
            let mut nbt = Vec::with_capacity(compressed.len().saturating_mul(3).max(4096));
            dec.read_to_end(&mut nbt).ok()?;
            *req = IoReq::Save { pos: *pos, nbt };
        }
        _ => {}
    }
    match req {
        IoReq::Save { nbt, .. } => Some(nbt),
        _ => None,
    }
}

/// Shared by the region read and the pending-write answer to `loadAsync`
/// (`IOWorker`). Fails closed with a typed [`TerrainFailure`]: invalid
/// NBT, conversion errors, and a `DataVersion` newer than this build are
/// permanent — the caller quarantines the position instead of generating
/// over the stored entry.
fn decode_chunk(
    nbt: &[u8],
    range: HeightRange,
    pos: ChunkPos,
    dir: &Path,
) -> Result<Option<Chunk>, TerrainFailure> {
    mc_world::anvil::decode_stored_chunk(nbt, range, pos).map(Some).map_err(|e| {
        TerrainFailure::new(pos, e.terrain_category(), e.to_string(), region_file_path(dir, pos))
    })
}

fn loaded_with_poi(
    pos: ChunkPos,
    prepare_sky: bool,
    result: Result<Option<Chunk>, TerrainFailure>,
) -> (IoResp, Option<crate::poi::ChunkPoiScan>) {
    match result {
        Ok(mut chunk) => {
            // Stored light needs only the highest column for setLightEnabled.
            // Unlit chunks already built their map in the decoder. Never send
            // a 512-byte temporary map down a large completion backlog.
            let sky_top = chunk.as_ref().filter(|c| prepare_sky && c.light_correct)
                .map(|c| mc_world::light::SkyLightSources::fill_from_new(c).highest_lowest_source_y());
            // Move section/light compaction and POI block scanning onto the
            // decode worker so the tick thread avoids both per-chunk sweeps.
            let poi_scan = chunk.as_mut().map(|c| {
                c.compact();
                crate::poi::scan_chunk_pois(c)
            });
            (IoResp::Loaded { pos, chunk, error: None, sky_top }, poi_scan)
        }
        Err(failure) => (
            IoResp::Loaded { pos, chunk: None, error: Some(failure), sky_top: None },
            None,
        ),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn loaded(pos: ChunkPos, prepare_sky: bool, result: Result<Option<Chunk>, TerrainFailure>) -> IoResp {
    loaded_with_poi(pos, prepare_sky, result).0
}

fn load_chunk(
    files: &mut RegionCache,
    range: HeightRange,
    pos: ChunkPos,
    scratch: &mut ReadScratch,
) -> Result<Option<Chunk>, TerrainFailure> {
    let key = region_key(pos);
    let result = files.get_or_open(key, false).and_then(|rf| match rf {
        Some(file) => file.read_chunk(pos, scratch),
        None => Ok(None),
    });
    match result {
        Ok(Some(bytes)) => decode_chunk(bytes, range, pos, files.dir()),
        Ok(None) => Ok(None),
        Err(e) => Err(TerrainFailure::new(pos, e.terrain_category(), e.to_string(), region_file_path(files.dir(), pos))),
    }
}

fn save_chunk(
    files: &mut RegionCache,
    pos: ChunkPos,
    nbt: &[u8],
) -> IoResp {
    let key = region_key(pos);
    let result = (|| -> Result<(), String> {
        let rf = files
            .get_or_open(key, true)
            .map_err(|e| format!("open {key:?}: {e}"))?
            .ok_or_else(|| format!("cannot create region {key:?}"))?;
        rf.write_chunk(pos, nbt).map_err(|e| format!("write {pos:?}: {e}"))
    })();
    match result {
        Ok(()) => {
            crate::savetrace::record(|| format!("written chunk {} {}", pos.x, pos.z));
            IoResp::Saved { pos, error: None }
        }
        Err(e) => IoResp::Saved { pos, error: Some(e) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;
    use mc_nbt::{Compound, Tag};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "beichen-chunkio-{}-{tag}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("entities")).unwrap();
        dir
    }

    #[test]
    fn stored_sky_preparation_is_scoped_to_the_decoded_column_data() {
        let pos = ChunkPos::new(3, -2);
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        chunk.set_block(BlockPos::new(49, 80, -31), mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state());
        for (lit, sky, expected) in [(true, true, Some(81)), (true, false, None), (false, true, None)] {
            chunk.light_correct = lit;
            let IoResp::Loaded { chunk: Some(c), sky_top, .. } = loaded(pos, sky, Ok(Some(chunk.clone()))) else {
                panic!("lost stored chunk");
            };
            assert_eq!(sky_top, expected);
            assert!(!c.sky_sources.is_populated());
        }
    }

    #[test]
    fn pending_writes_update_worker_sky_top_before_disk_flush() {
        let dir = temp_dir("pending_sky_top");
        let mut files = RegionCache::new(dir.join("region"));
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(1, -1);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();

        // Write an older lit chunk with stone at y=70 to disk.
        let mut disk_chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        disk_chunk.set_block(BlockPos::new(pos.x * 16 + 2, 70, pos.z * 16 + 2), stone);
        disk_chunk.light_correct = true;
        let mut disk_nbt = Vec::new();
        mc_world::write_chunk_nbt_bytes(&disk_chunk, &mut disk_nbt).unwrap();
        let sink = Sink::new();
        run_script(vec![IoReq::Save { pos, nbt: disk_nbt }], &mut files, &mut efiles, &sink.tx);
        sink.take();

        // Pending SaveOwned raises the highest occluding block to y=130 before flush.
        let mut owned_chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        owned_chunk.set_block(BlockPos::new(pos.x * 16 + 4, 130, pos.z * 16 + 4), stone);
        owned_chunk.light_correct = true;
        run_script(
            vec![
                IoReq::SaveOwned { pos, chunk: Box::new(owned_chunk) },
                IoReq::Load { pos, prepare_sky: true, priority: LoadPriority::High },
                IoReq::Load { pos, prepare_sky: false, priority: LoadPriority::High },
            ],
            &mut files,
            &mut efiles,
            &sink.tx,
        );
        let resps = sink.take();
        let IoResp::Loaded { chunk: Some(c1), sky_top: top1, .. } = &resps[0] else {
            panic!("expected Loaded from SaveOwned");
        };
        assert_eq!(*top1, Some(131), "sky_top must reflect pending SaveOwned block, not disk y=70");
        assert!(!c1.sky_sources.is_populated());
        let IoResp::Loaded { sky_top: top2, .. } = &resps[1] else {
            panic!("expected Loaded with prepare_sky=false");
        };
        assert_eq!(*top2, None, "skyless / storage-only probe must skip sky_top scan");

        // Pending encoded Save raises highest occluding block further to y=200 before flush.
        let mut encoded_chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        encoded_chunk.set_block(BlockPos::new(pos.x * 16 + 5, 200, pos.z * 16 + 5), stone);
        encoded_chunk.light_correct = true;
        let mut encoded_nbt = Vec::new();
        mc_world::write_chunk_nbt_bytes(&encoded_chunk, &mut encoded_nbt).unwrap();
        run_script(
            vec![
                IoReq::Save { pos, nbt: encoded_nbt },
                IoReq::Load { pos, prepare_sky: true, priority: LoadPriority::High },
            ],
            &mut files,
            &mut efiles,
            &sink.tx,
        );
        let resps = sink.take();
        let IoResp::Loaded { sky_top: top3, .. } = &resps[0] else {
            panic!("expected Loaded from pending Save");
        };
        assert_eq!(*top3, Some(201), "sky_top must reflect pending Save NBT");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Serialized named-NBT for a chunk with one stone block.
    fn chunk_nbt(pos: ChunkPos, y: i32) -> (Chunk, Vec<u8>) {
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        chunk.set_block(
            BlockPos { x: pos.x * 16 + 3, y, z: pos.z * 16 + 3 },
            BlockState::from_id(1).unwrap(),
        );
        let tag = mc_world::chunk_to_nbt(&chunk);
        let mut buf = Vec::new();
        mc_nbt::write_named("", &tag, &mut buf).unwrap();
        (chunk, buf)
    }

    fn block_at(chunk: &Chunk, pos: ChunkPos, y: i32) -> BlockState {
        chunk.get_block(BlockPos { x: pos.x * 16 + 3, y, z: pos.z * 16 + 3 })
    }

    struct Sink {
        tx: Sender<IoResp>,
        rx: Receiver<IoResp>,
    }
    impl Sink {
        fn new() -> Self {
            let (tx, rx) = crossbeam_channel::unbounded();
            Self { tx, rx }
        }
        fn take(&self) -> Vec<IoResp> {
            self.rx.try_iter().collect()
        }
    }

    /// The worker loop scripted with `reqs` already queued: reads/frames
    /// are served in queue order while writes land in the backlog, which
    /// drains afterward — exactly what `worker` does for the same input.
    fn run_script(
        reqs: Vec<IoReq>,
        files: &mut RegionCache,
        efiles: &mut RegionCache,
        resp: &Sender<IoResp>,
    ) {
        let mut scratch = ReadScratch::new();
        let mut writes: VecDeque<IoReq> = VecDeque::new();
        let mut terrain = rustc_hash::FxHashMap::default();
        let mut entities = rustc_hash::FxHashSet::default();
        let (poi_tx, _poi_rx) = crossbeam_channel::unbounded();
        for req in reqs {
            match req {
                IoReq::Load { .. } | IoReq::LoadEntities(_) | IoReq::LoadStagedEntities(..) | IoReq::Frame { .. } => {
                    serve_read(req, &mut writes, files, efiles, &mut scratch, HeightRange::OVERWORLD, resp, &poi_tx, &mut terrain, &mut entities);
                }
                other => writes.push_back(other),
            }
        }
        let pending = AtomicUsize::new(0);
        let mut dirty_regions = rustc_hash::FxHashSet::default();
        let mut dirty_entity_regions = rustc_hash::FxHashSet::default();
        let mut all_regions_dirty = false;
        while let Some(req) = writes.pop_front() {
            exec_write(
                req,
                files,
                efiles,
                &mut dirty_regions,
                &mut dirty_entity_regions,
                &mut all_regions_dirty,
                &mut Vec::new(),
                resp,
                &pending,
                &terrain,
                &entities,
            );
        }
    }

    /// A `Load` sitting behind queued saves for the same chunk must be
    /// answered with the *saved* data and before the saves run
    /// (`IOWorker.loadAsync` reads `pendingWrites`).
    #[test]
    fn load_ahead_of_queued_save_sees_pending_bytes() {
        let dir = temp_dir("dep-load");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(1, 1);
        // One stored version already on disk (the stale answer a naive
        // priority queue would return if it skipped the save).
        let (_, old_nbt) = chunk_nbt(pos, 60);
        {
            let batch = vec![IoReq::Save { pos, nbt: old_nbt }, IoReq::Flush];
            let sink = Sink::new();
            run_script(batch, &mut files, &mut efiles, &sink.tx);
            sink.take();
        }
        let (_, new_nbt) = chunk_nbt(pos, 120);
        let other = ChunkPos::new(2, 2);
        let (_, other_nbt) = chunk_nbt(other, 61);
        let batch = vec![
            IoReq::Save { pos: other, nbt: other_nbt }, // unrelated write ahead
            IoReq::Save { pos, nbt: new_nbt },          // the queued rewrite
            IoReq::Load { pos, prepare_sky: false, priority: LoadPriority::High },
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        // Priority proof: the load's response is emitted before either save.
        assert!(matches!(resps[0], IoResp::Loaded { pos: p, .. } if p == pos));
        let IoResp::Loaded { chunk: Some(chunk), error: None, .. } = &resps[0] else {
            panic!("expected a successful load, got {:?}", resps.len());
        };
        assert_eq!(block_at(chunk, pos, 120), BlockState::from_id(1).unwrap());
        assert_eq!(
            block_at(chunk, pos, 60),
            BlockState::AIR,
            "the load must see the queued rewrite, not the stored bytes"
        );
        assert!(matches!(resps[1], IoResp::Saved { pos: p, .. } if p == other));
        assert!(matches!(resps[2], IoResp::Saved { pos: p, .. } if p == pos));
        // And the pending save still landed on disk in queue order.
        let mut files2 = RegionCache::new(&dir);
        let Some(on_disk) =
            load_chunk(&mut files2, HeightRange::OVERWORLD, pos, &mut ReadScratch::new()).unwrap()
        else {
            panic!("saved chunk must be on disk")
        };
        assert_eq!(block_at(&on_disk, pos, 120), BlockState::from_id(1).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Same coherence for a `SaveOwned` snapshot: the load decodes the
    /// snapshot's NBT and the write upgrades to the same bytes once.
    #[test]
    fn load_ahead_of_queued_save_owned_sees_snapshot() {
        let dir = temp_dir("dep-owned");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(4, 4);
        let (chunk, _) = chunk_nbt(pos, 150);
        let batch = vec![
            IoReq::SaveOwned { pos, chunk: Box::new(chunk) },
            IoReq::Load { pos, prepare_sky: false, priority: LoadPriority::High },
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        assert!(matches!(resps[0], IoResp::Loaded { pos: p, .. } if p == pos));
        let IoResp::Loaded { chunk: Some(chunk), .. } = &resps[0] else {
            panic!("expected a successful load")
        };
        assert_eq!(block_at(chunk, pos, 150), BlockState::from_id(1).unwrap());
        assert!(matches!(resps[1], IoResp::Saved { pos: p, error: None } if p == pos));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A load with no queued write for its position still reads disk.
    #[test]
    fn load_without_pending_write_reads_disk() {
        let dir = temp_dir("dep-none");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(5, 5);
        let (_, nbt) = chunk_nbt(pos, 70);
        let batch = vec![IoReq::Save { pos, nbt }];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        sink.take();
        let batch = vec![IoReq::Load { pos, prepare_sky: false, priority: LoadPriority::High }];
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        let IoResp::Loaded { chunk: Some(chunk), .. } = &resps[0] else {
            panic!("expected a successful load")
        };
        assert_eq!(block_at(chunk, pos, 70), BlockState::from_id(1).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `LoadEntities` sees a queued `SaveEntities` tag the same way, and a
    /// queued `STORE_EMPTY` (`None`) reads back as no stored entities.
    #[test]
    fn entity_load_ahead_of_queued_save_sees_pending_tag() {
        let dir = temp_dir("dep-entity");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(6, 6);
        let mut compound = Compound::new();
        compound.put_str("id", "minecraft:chicken");
        let tag = crate::entityio::chunk_entities_nbt(pos, vec![compound]);
        let batch = vec![
            IoReq::SaveEntities { pos, tag: Some(tag) },
            IoReq::LoadEntities(pos),
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        let IoResp::EntitiesLoaded { entities: Some(entities), error: None, .. } = &resps[0] else {
            panic!("expected stored entities")
        };
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].get("id"), Some(&Tag::String("minecraft:chicken".into())));
        assert!(matches!(resps[1], IoResp::EntitiesSaved { pos: p, .. } if p == pos));
        // STORE_EMPTY queued in front of the load → empty chunk.
        let batch = vec![
            IoReq::SaveEntities { pos, tag: None },
            IoReq::LoadEntities(pos),
        ];
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        assert!(matches!(
            resps[0],
            IoResp::EntitiesLoaded { entities: None, error: None, .. }
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `Flush` must not close handles (and must not drop the data): a
    /// flush in the middle of the batch keeps the cache populated, and a
    /// subsequent write+load still works on the open handle.
    #[test]
    fn region_presence_index_tracks_absent_present_and_corrupt() {
        let dir = temp_dir("presence");
        let region_dir = dir.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let mut idx = RegionPresenceIndex::new(region_dir.clone());

        let p0 = ChunkPos::new(0, 0);
        let p1 = ChunkPos::new(5, 7);
        assert!(idx.is_definitely_absent(p0));
        assert!(idx.is_definitely_absent(p1));
        idx.mark_present(p0);
        assert!(!idx.is_definitely_absent(p0));
        assert!(idx.is_definitely_absent(p1));

        // Write a real region file with one chunk and open a fresh index.
        let (chunk, nbt) = chunk_nbt(ChunkPos::new(33, 2), 64);
        let mut rf = mc_world::RegionFile::open(
            &region_dir.join("r.1.0.mca"),
            &region_dir,
            true,
        )
        .unwrap();
        rf.write_chunk(chunk.pos, &nbt).unwrap();
        drop(rf);
        let mut idx2 = RegionPresenceIndex::new(region_dir.clone());
        assert!(!idx2.is_definitely_absent(ChunkPos::new(33, 2)));
        assert!(idx2.is_definitely_absent(ChunkPos::new(34, 2)));

        // Truncated/corrupt header must fail closed (never report definitely absent).
        std::fs::write(region_dir.join("r.-1.-1.mca"), [0u8; 512]).unwrap();
        assert!(!idx2.is_definitely_absent(ChunkPos::new(-1, -1)));
        std::fs::write(region_dir.join("r.-1.-1.mca"), [0u8; 4096]).unwrap();
        assert!(!idx2.is_definitely_absent(ChunkPos::new(-1, -1)));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A malformed header slot fails the whole batch preflight before
    /// any sector is planned: the batch must retry each chunk singly so
    /// healthy siblings land and only the malformed position errors.
    #[test]
    fn save_batch_malformed_slot_retries_healthy_siblings() {
        let dir = temp_dir("batch-malformed");
        let bad = ChunkPos::new(0, 0);
        let good = ChunkPos::new(1, 0);
        // Seed the region with the bad chunk, then corrupt its header
        // word to claim header sector 1 (malformed at open).
        {
            let (_, nbt) = chunk_nbt(bad, 64);
            let mut rf =
                mc_world::RegionFile::open(&dir.join("r.0.0.mca"), &dir, true).unwrap();
            rf.write_chunk(bad, &nbt).unwrap();
            rf.close().unwrap();
        }
        let path = dir.join("r.0.0.mca");
        let mut bytes = std::fs::read(&path).unwrap();
        let idx = ((bad.x & 31) as usize) + ((bad.z & 31) as usize) * 32;
        let bad_word: u32 = (1 << 8) | 1;
        bytes[idx * 4..idx * 4 + 4].copy_from_slice(&bad_word.to_be_bytes());
        std::fs::write(&path, &bytes).unwrap();

        let (_, good_nbt) = chunk_nbt(good, 70);
        let (_, bad_nbt) = chunk_nbt(bad, 71);
        let mut writes: VecDeque<IoReq> = VecDeque::from([
            IoReq::Save { pos: bad, nbt: bad_nbt },
            IoReq::Save { pos: good, nbt: good_nbt },
        ]);
        let mut files = RegionCache::new(&dir);
        let mut comp = flate2::Compress::new(
            flate2::Compression::new(mc_world::anvil::region_zlib_level()),
            true,
        );
        let mut level = mc_world::anvil::region_zlib_level();
        let terrain: rustc_hash::FxHashMap<ChunkPos, TerrainFailure> =
            rustc_hash::FxHashMap::default();
        let sink = Sink::new();
        let pending = AtomicUsize::new(2);
        let mut dirty_regions = rustc_hash::FxHashSet::default();
        exec_save_batch(&mut writes, &mut files, &mut dirty_regions, &mut comp, &mut level, &sink.tx, &pending, &terrain);
        let resps = sink.take();
        let saved = |p: ChunkPos| {
            resps
                .iter()
                .find_map(|r| match r {
                    IoResp::Saved { pos, error } if *pos == p => Some(error.clone()),
                    _ => None,
                })
                .expect("saved answer per chunk")
        };
        let bad_err = saved(bad).expect("malformed slot must error");
        assert!(bad_err.contains("malformed"), "bad error: {bad_err}");
        assert_eq!(saved(good), None, "healthy sibling must land");
        assert_eq!(pending.load(Ordering::Relaxed), 0);
        // The healthy sibling is readable from a fresh cache, and the
        // malformed header word is untouched on disk.
        let mut verify = RegionCache::new(&dir);
        let mut scratch = ReadScratch::new();
        let chunk = load_chunk(&mut verify, HeightRange::OVERWORLD, good, &mut scratch)
            .unwrap()
            .expect("healthy sibling stored");
        assert_eq!(block_at(&chunk, good, 70), BlockState::from_id(1).unwrap());
        let on_disk = std::fs::read(&path).unwrap();
        assert_eq!(
            u32::from_be_bytes(on_disk[idx * 4..idx * 4 + 4].try_into().unwrap()),
            bad_word,
            "malformed slot bytes preserved"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn flush_keeps_handles_and_data() {
        let dir = temp_dir("flush-open");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(7, 7);
        let (_, nbt) = chunk_nbt(pos, 80);
        let (_, nbt2) = chunk_nbt(ChunkPos::new(8, 8), 90);
        let batch = vec![
            IoReq::Save { pos, nbt },
            IoReq::Flush,
            IoReq::Save { pos: ChunkPos::new(8, 8), nbt: nbt2 },
            IoReq::Flush,
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        assert!(matches!(resps[0], IoResp::Saved { .. }));
        assert!(matches!(resps[1], IoResp::Flushed));
        assert!(matches!(resps[2], IoResp::Saved { .. }));
        assert!(matches!(resps[3], IoResp::Flushed));
        // The handle stayed open across both flushes (LRU still holds it)
        // and the data is on disk: a fresh store reads both chunks.
        assert_eq!(files.len(), 1, "one region handle still cached");
        let mut verify = RegionCache::new(&dir);
        let mut scratch = ReadScratch::new();
        for (p, y) in [(pos, 80), (ChunkPos::new(8, 8), 90)] {
            let Some(chunk) = load_chunk(&mut verify, HeightRange::OVERWORLD, p, &mut scratch).unwrap()
            else {
                panic!("chunk {p:?} missing")
            };
            assert_eq!(block_at(&chunk, p, y), BlockState::from_id(1).unwrap());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_priority_distance_tiers() {
        let c = ChunkPos::new(10, -10);
        assert_eq!(LoadPriority::for_distance(c, ChunkPos::new(10, -10)), LoadPriority::High);
        assert_eq!(LoadPriority::for_distance(c, ChunkPos::new(12, -8)), LoadPriority::High);
        assert_eq!(LoadPriority::for_distance(c, ChunkPos::new(13, -10)), LoadPriority::Mid);
        assert_eq!(LoadPriority::for_distance(c, ChunkPos::new(15, -5)), LoadPriority::Mid);
        assert_eq!(LoadPriority::for_distance(c, ChunkPos::new(16, -10)), LoadPriority::Low);
        assert_eq!(LoadPriority::for_distance(c, ChunkPos::new(10, -19)), LoadPriority::Low);
    }

    #[test]
    fn worker_read_queue_preempts_outer_rings_and_boosts_without_duplicating() {
        let mut q = WorkerReadQueue::new();
        // Queue 100 outer-ring loads first.
        for x in 0..100 {
            q.push(IoReq::Load {
                pos: ChunkPos::new(x, 0),
                prepare_sky: false,
                priority: LoadPriority::Low,
            });
        }
        // Queue one mid-ring load and one high-ring load after all 100 outer-ring loads.
        let mid_pos = ChunkPos::new(500, 0);
        let hi_pos = ChunkPos::new(600, 0);
        q.push(IoReq::Load { pos: mid_pos, prepare_sky: false, priority: LoadPriority::Mid });
        q.push(IoReq::Load { pos: hi_pos, prepare_sky: false, priority: LoadPriority::High });
        // Boost chunk x=80 (already deep in Low queue) to High (fast spectator moving into it).
        let boosted_pos = ChunkPos::new(80, 0);
        q.push(IoReq::BoostLoad { pos: boosted_pos, priority: LoadPriority::High });

        let mut served = Vec::new();
        while let Some(req) = q.pop_next() {
            let IoReq::Load { pos, .. } = req else { panic!("expected Load") };
            served.push(pos);
        }
        // High tier served first (hi_pos, then boosted_pos), then Mid (mid_pos), then remaining 99 Low.
        assert_eq!(served[0], hi_pos);
        assert_eq!(served[1], boosted_pos);
        assert_eq!(served[2], mid_pos);
        assert_eq!(served.len(), 102, "boosted chunk must not be read twice");
        assert_eq!(
            served.iter().filter(|&&p| p == boosted_pos).count(),
            1,
            "boosted chunk served exactly once"
        );
    }

    #[test]
    fn chunkio_worker_produces_prescanned_poi_sideband_on_load() {
        let dir = temp_dir("poi-sideband");
        let io = ChunkIo::spawn(dir.clone(), 2, HeightRange::OVERWORLD);
        let pos_poi = ChunkPos::new(1, 0);
        let pos_plain = ChunkPos::new(2, 0);

        let mut c_poi = Chunk::new(pos_poi, HeightRange::OVERWORLD);
        let bell = mc_data::block::Block::from_name("minecraft:bell").unwrap().default_state();
        let furnace = mc_data::block::Block::from_name("minecraft:blast_furnace").unwrap().default_state();
        c_poi.set_block(BlockPos::new(16 + 3, 64, 5), bell);
        c_poi.set_block(BlockPos::new(16 + 7, 80, 9), furnace);
        c_poi.light_correct = true;

        let mut c_plain = Chunk::new(pos_plain, HeightRange::OVERWORLD);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        c_plain.set_block(BlockPos::new(32 + 1, 64, 1), stone);
        c_plain.light_correct = true;

        io.save_owned(pos_poi, Box::new(c_poi));
        io.save_owned(pos_plain, Box::new(c_plain));
        let _ = io.flush_and_wait();

        io.load(pos_poi, true);
        io.load(pos_plain, true);
        let mut loaded_count = 0usize;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while loaded_count < 2 && std::time::Instant::now() < deadline {
            for r in io.drain() {
                if matches!(r, IoResp::Loaded { chunk: Some(_), .. }) {
                    loaded_count += 1;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(loaded_count, 2);

        let mut scans = rustc_hash::FxHashMap::default();
        io.drain_poi_scans(&mut scans);
        let scan_poi = scans.get(&pos_poi).expect("POI chunk scan present");
        assert!(!scan_poi.is_empty());
        let total_pois: usize = scan_poi.sections().iter().map(|(_, v)| v.len()).sum();
        assert_eq!(total_pois, 2);

        let scan_plain = scans.get(&pos_plain).expect("plain chunk scan present");
        assert!(scan_plain.is_empty(), "non-POI chunk must produce empty zero-alloc scan");

        io.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A `Load` queued behind `IoReq::SaveCompressed` for the same chunk must
    /// decompress and return the pending compressed payload without touching disk,
    /// and a subsequent dirty-only `Flush` must persist the saved region to disk.
    #[test]
    fn load_ahead_of_queued_save_compressed_sees_pending_bytes() {
        let dir = temp_dir("dep-save-compressed");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(2, 3);
        let (_, old_nbt) = chunk_nbt(pos, 50);
        {
            let batch = vec![IoReq::Save { pos, nbt: old_nbt }, IoReq::Flush];
            let sink = Sink::new();
            run_script(batch, &mut files, &mut efiles, &sink.tx);
            sink.take();
        }
        let (new_chunk, _) = chunk_nbt(pos, 72);
        let compressed = mc_world::anvil::ChunkStore::encode_chunk_compressed(&new_chunk).unwrap();
        let sink = Sink::new();
        run_script(
            vec![
                IoReq::SaveCompressed { pos, compressed },
                IoReq::Load { pos, prepare_sky: false, priority: LoadPriority::High },
            ],
            &mut files,
            &mut efiles,
            &sink.tx,
        );
        let resps = sink.take();
        let loaded = resps.iter().find_map(|r| match r {
            IoResp::Loaded { pos: p, chunk, .. } if *p == pos => chunk.as_ref(),
            _ => None,
        }).expect("load answered from queued SaveCompressed");
        assert_eq!(
            block_at(loaded, pos, 72),
            BlockState::from_id(1).unwrap(),
            "read-after-write must see compressed pending chunk"
        );
        assert_eq!(block_at(loaded, pos, 50), BlockState::AIR);
        // Verify dirty-only flush persists `SaveCompressed` to disk.
        let io = ChunkIo::spawn(dir.clone(), 1, HeightRange::OVERWORLD);
        let pos2 = ChunkPos::new(4, 5);
        let (chunk2, _) = chunk_nbt(pos2, 84);
        let comp2 = mc_world::anvil::ChunkStore::encode_chunk_compressed(&chunk2).unwrap();
        io.save_compressed(pos2, comp2);
        let _ = io.flush_and_wait();
        io.shutdown();

        let mut store = mc_world::anvil::ChunkStore::open(&dir, HeightRange::OVERWORLD).unwrap();
        let disk_chunk = store.load(pos2).unwrap().expect("chunk on disk");
        assert_eq!(
            block_at(&disk_chunk, pos2, 84),
            BlockState::from_id(1).unwrap(),
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
