//! World state owned by the tick thread: loaded chunks, block access,
//! level.dat, save scheduling. Chunk packet bodies are cached inside
//! `mc_world::Chunk` itself (`Chunk::packet_body`).

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_world::Chunk;
use mc_worldgen::mth;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::chunk_map::ChunkMap;
pub use crate::chunk_map::CachedWorld4x4;
use crate::chunkio::{ChunkIo, IoResp};
pub use mc_world::anvil::TerrainFailureCategory;
use mc_world::anvil::TerrainFailure;
use crate::ticks::{PendingTickKeys, WorldTicks};

#[cfg(feature = "fleet-profile")]
static FRAMES_BUILT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static FRAME_INVALIDATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Lookup table indexed by `Block(u16)` for blocks whose same-block property
/// transitions (leaf `distance`/`persistent`, fire/crop/plant `age`, farmland
/// `moisture`, sapling `stage`, redstone-ore `lit`, etc.) produce zero visual
/// change in 3D replays. Built once on first use; O(1) slice lookup per write.
static REPLAY_VISUAL_INVARIANT: LazyLock<Vec<bool>> = LazyLock::new(|| {
    let count = mc_data::block::Block::count();
    let mut flags = vec![false; count];
    for id in 0..count {
        let name = mc_data::block::Block(id as u16).name();
        let short = name.strip_prefix("minecraft:").unwrap_or(name);
        flags[id] = short.ends_with("_leaves")
            || short.ends_with("_sapling")
            || short.ends_with("_stem")
            || matches!(
                short,
                "fire"
                    | "soul_fire"
                    | "farmland"
                    | "sugar_cane"
                    | "cactus"
                    | "bamboo"
                    | "bamboo_sapling"
                    | "kelp"
                    | "kelp_plant"
                    | "vine"
                    | "cave_vines"
                    | "cave_vines_plant"
                    | "twisting_vines"
                    | "twisting_vines_plant"
                    | "weeping_vines"
                    | "weeping_vines_plant"
                    | "wheat"
                    | "carrots"
                    | "potatoes"
                    | "beetroots"
                    | "nether_wart"
                    | "cocoa"
                    | "sweet_berry_bush"
                    | "torchflower_crop"
                    | "pitcher_crop"
                    | "mangrove_propagule"
                    | "chorus_flower"
                    | "chorus_plant"
                    | "redstone_ore"
                    | "deepslate_redstone_ore"
                    | "sculk_sensor"
                    | "calibrated_sculk_sensor"
                    | "sculk_shrieker"
                    | "note_block"
                    | "tripwire"
                    | "jukebox"
                    | "tnt"
            );
    }
    flags
});

/// True if same-block property changes (preserving waterlogged state) on
/// `block` are visually invisible in 3D replays.
#[inline]
pub fn is_replay_visual_invariant_block(block: mc_data::block::Block) -> bool {
    REPLAY_VISUAL_INVARIANT
        .get(block.0 as usize)
        .copied()
        .unwrap_or(false)
}

/// Fast tick-thread guard before `BlockDeltaSink::record`: drops visually
/// invariant same-block property transitions (Timber leaf-distance cascades,
/// fire/plant age ticks, farmland moisture, caving redstone-ore `lit` flips)
/// while always preserving real block changes and waterlogging toggles.
#[inline]
fn is_replay_visual_noop(old: BlockState, new: BlockState) -> bool {
    let ob = old.block();
    if ob != new.block() {
        return false;
    }
    is_replay_visual_invariant_block(ob)
        && old.physics().waterlogged == new.physics().waterlogged
}

/// `DayTime`/`RandomSeed`/spawn read from `level.dat`.
#[derive(Clone, Debug)]
pub struct LevelDat {
    /// `LevelData.RespawnData.pos` of the world spawn. A `level.dat` without
    /// one reads as `RespawnData.DEFAULT`, `BlockPos.ZERO`
    /// (`LevelData`, `PrimaryLevelData.parse`).
    pub spawn: BlockPos,
    /// `LevelData.RespawnData.yaw` of the world spawn (`spawn.yaw`, wrapped to [-180, 180]).
    pub spawn_yaw: f32,
    /// `LevelData.RespawnData.pitch` of the world spawn (`spawn.pitch`, clamped to [-90, 90]).
    pub spawn_pitch: f32,
    /// `RandomSeed` hashed for the login packet
    /// (`BiomeManager.obfuscateSeed` → `Hashing.sha256().hashLong(seed)`).
    pub seed_hash: i64,
    /// `WorldGenSettings.seed` raw value.
    pub seed: i64,
    /// Monotonic simulation age saved as `Data.Time`, independent of sky clocks.
    pub game_time: i64,
    /// `WorldClocks.OVERWORLD`'s `total_ticks` (the day clock), stored in
    /// `world_clocks.dat` (see `saved_data`).
    pub time_of_day: i64,
    /// `WorldClocks.THE_END`'s `total_ticks`: vanilla ticks and saves every registered clock
    /// (`ServerClockManager.tick`), so it is kept and written back.
    pub end_clock_ticks: i64,
    /// The advance state (`partialTick`, `rate`, `paused`) of the overworld clock
    /// (`ServerClockManager.ServerClockInstance`), kept with `time_of_day`.
    pub overworld_run: crate::saved_data::ClockRun,
    /// The advance state of the `the_end` clock, kept with `end_clock_ticks`.
    pub end_run: crate::saved_data::ClockRun,
    pub hardcore: bool,
    /// `PrimaryLevelData.initialized`: false for a world that has no
    /// `level.dat` yet (`Main.createNewWorldData` builds it uninitialized) or
    /// whose `initialized` byte is 0. `MinecraftServer.createLevels` runs
    /// `setInitialSpawn` for such a world and then sets it
    /// (`MinecraftServer`). A `level.dat` without the key reads
    /// as initialized (`input.get("initialized").asBoolean(true)`,
    /// `PrimaryLevelData`).
    pub initialized: bool,
}

impl Default for LevelDat {
    /// Sub-dimension defaults (no `level.dat` in the 26.1 layout) and a world
    /// without `level.dat`: `read_level_dat`'s fallback values. The server
    /// copies the overworld's seed + hardcore onto every sub-level after
    /// `open_at`.
    fn default() -> Self {
        Self {
            spawn: BlockPos::new(0, 0, 0),
            spawn_yaw: 0.0,
            spawn_pitch: 0.0,
            seed_hash: 0,
            seed: 0,
            game_time: 0,
            time_of_day: 6000,
            end_clock_ticks: 0,
            overworld_run: Default::default(),
            end_run: Default::default(),
            hardcore: false,
            initialized: false,
        }
    }
}

/// Promotion stage of a resident chunk. Every resident chunk has reached
/// generation status `FULL` (installing it is the `ChunkStatus.FULL` step);
/// this tracks `ChunkMap.prepareTickingChunk` (ChunkMap).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkStatus {
    /// Installed and decorated, but its post-processing replay has not run:
    /// not ticking, not sent to clients.
    Decorated,
    /// Replay finished (or not needed) and queued in `World::promoted_pending`,
    /// waiting for `World::on_promoted` to unpack saved ticks, register block
    /// entities, hand over held entities and start framing: not ticking and
    /// not sent to clients yet.
    Promoting,
    /// Promoted: the replay has run (or had nothing to replay) and the ticking
    /// half (`on_promoted` / `promote_subject`) has committed. Ticking (unless
    /// `in_halo`), sendable.
    Full,
}

/// How many "not stored" gate-probe answers [`World`] remembers before it forgets them all.
const POI_PROBE_MISS_CAP: usize = 4096;

/// A chunk resident in memory plus server bookkeeping.
pub struct LoadedChunk {
    pub chunk: Chunk,
    /// Ticks since no player has this chunk in view (unload grace period —
    /// vanilla keeps entity-loaded chunks resident; our window is a simple
    /// timeout).
    pub unviewed_ticks: u32,
    /// Promotion stage (see [`ChunkStatus`]).
    pub status: ChunkStatus,
    /// Cached mirror of `world.halo.contains(&pos)` so [`World::is_ticking`]
    /// and [`World::framed_probe`] resolve in a single chunk-map lookup with
    /// zero secondary `halo` hash probe, while remaining automatically coherent
    /// whenever `self.status` is mutated directly.
    pub in_halo: bool,
}

impl LoadedChunk {
    /// True iff this chunk is promoted (`ChunkStatus::Full`) and not ring support (`!in_halo`).
    #[inline(always)]
    pub fn is_ticking(&self) -> bool {
        self.status == ChunkStatus::Full && !self.in_halo
    }
}

/// Adapter so `mc_world`'s light engine can read/mutate loaded chunks
/// (`mc_world::light::LightWorld` — overworld, block+sky light).
struct EngineWorld<'w> {
    chunks: &'w mut ChunkMap<LoadedChunk>,
}

impl mc_world::light::LightWorld for EngineWorld<'_> {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos).map(|lc| &lc.chunk)
    }

    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&pos).map(|lc| &mut lc.chunk)
    }
}

/// Read-only chunk map view for the light *reads* ([`World::sky_light_at`],
/// [`World::block_light_at`]). Vanilla's `getLightValue` reads the storage
/// through `&self` (`LayerLightSectionStorage.getDataLayer`); only the
/// propagation tasks need [`EngineWorld`]'s `&mut`.
struct EngineWorldRef<'w> {
    chunks: &'w ChunkMap<LoadedChunk>,
}

impl mc_world::light::LightChunkView for EngineWorldRef<'_> {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos).map(|lc| &lc.chunk)
    }
}

/// `WeatherData` (`world/level/saveddata/WeatherData`): the five fields
/// the weather cycle persists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeatherData {
    pub clear_weather_time: i32,
    pub rain_time: i32,
    pub thunder_time: i32,
    pub raining: bool,
    pub thundering: bool,
}

impl WeatherData {
    /// The all-zero default a freshly generated world starts in.
    pub fn new() -> Self {
        Self::default()
    }
}

/// The loaded world (overworld only).
/// Default maximum number of framed chunk packets retained per `World` LRU
/// (~12 MiB typical at ~12 KiB/chunk vs unbounded per-chunk retention).
pub const DEFAULT_FRAMED_CHUNK_CACHE_CAP: usize = 1024;
/// Upper cap for automatic player-scaled framed-chunk LRU growth (~32–48 MiB).
const MAX_AUTO_FRAMED_CHUNK_CACHE_CAP: usize = 4096;

struct FramedLruNode {
    pos: ChunkPos,
    threshold: Option<usize>,
    generation: u64,
    bytes: bytes::Bytes,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Bounded O(1) LRU cache of framed `ClientboundLevelChunkWithLightPacket`
/// bytes keyed by `ChunkPos` and guarded by `(threshold, cache_generation)`.
/// Preserves full fan-out sharing during join storms while bounding memory.
struct FramedChunkCache {
    cap: usize,
    map: FxHashMap<ChunkPos, usize>,
    nodes: Vec<FramedLruNode>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl FramedChunkCache {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            map: FxHashMap::default(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
        }
    }

    fn from_env() -> Self {
        let cap = std::env::var("BEICHEN_FRAMED_CHUNK_CACHE_CAP")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(DEFAULT_FRAMED_CHUNK_CACHE_CAP);
        Self::new(cap)
    }

    /// Grow the LRU capacity up to `min_cap` (clamped to [`MAX_AUTO_FRAMED_CHUNK_CACHE_CAP`])
    /// unless the user explicitly pinned `BEICHEN_FRAMED_CHUNK_CACHE_CAP` to 0.
    fn ensure_cap(&mut self, min_cap: usize) {
        if self.cap == 0 {
            return;
        }
        let target = min_cap.min(MAX_AUTO_FRAMED_CHUNK_CACHE_CAP);
        if target > self.cap {
            self.cap = target;
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.map.len()
    }

    fn clear(&mut self) {
        self.map.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = None;
        self.tail = None;
    }

    fn contains_current(&self, pos: ChunkPos, threshold: Option<usize>, generation: u64) -> bool {
        self.map.get(&pos).is_some_and(|&idx| {
            let n = &self.nodes[idx];
            n.threshold == threshold && n.generation == generation
        })
    }

    fn get(&mut self, pos: ChunkPos, threshold: Option<usize>, generation: u64) -> Option<bytes::Bytes> {
        let &idx = self.map.get(&pos)?;
        if self.nodes[idx].threshold != threshold || self.nodes[idx].generation != generation {
            self.remove(pos);
            return None;
        }
        self.move_to_front(idx);
        Some(self.nodes[idx].bytes.clone())
    }

    fn insert(&mut self, pos: ChunkPos, threshold: Option<usize>, generation: u64, bytes: bytes::Bytes) {
        if self.cap == 0 {
            return;
        }
        if let Some(&idx) = self.map.get(&pos) {
            let n = &mut self.nodes[idx];
            n.threshold = threshold;
            n.generation = generation;
            n.bytes = bytes;
            self.move_to_front(idx);
            return;
        }
        if self.map.len() >= self.cap
            && let Some(evict_idx) = self.tail
        {
            let evict_pos = self.nodes[evict_idx].pos;
            self.unlink(evict_idx);
            self.map.remove(&evict_pos);
            self.nodes[evict_idx] = FramedLruNode {
                pos,
                threshold,
                generation,
                bytes,
                prev: None,
                next: None,
            };
            self.push_front(evict_idx);
            self.map.insert(pos, evict_idx);
            return;
        }
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = FramedLruNode {
                pos,
                threshold,
                generation,
                bytes,
                prev: None,
                next: None,
            };
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(FramedLruNode {
                pos,
                threshold,
                generation,
                bytes,
                prev: None,
                next: None,
            });
            slot
        };
        self.push_front(idx);
        self.map.insert(pos, idx);
    }

    fn remove(&mut self, pos: ChunkPos) {
        let Some(idx) = self.map.remove(&pos) else {
            return;
        };
        self.unlink(idx);
        // Release the `Bytes` refcount promptly.
        self.nodes[idx].bytes = bytes::Bytes::new();
        self.free.push(idx);
    }

    fn unlink(&mut self, idx: usize) {
        let prev = self.nodes[idx].prev;
        let next = self.nodes[idx].next;
        match prev {
            Some(p) => self.nodes[p].next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].prev = prev,
            None => self.tail = prev,
        }
        self.nodes[idx].prev = None;
        self.nodes[idx].next = None;
    }

    fn push_front(&mut self, idx: usize) {
        self.nodes[idx].prev = None;
        self.nodes[idx].next = self.head;
        match self.head {
            Some(h) => self.nodes[h].prev = Some(idx),
            None => self.tail = Some(idx),
        }
        self.head = Some(idx);
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.unlink(idx);
        self.push_front(idx);
    }
}

/// Summary of how many chunks inside a square block region already exist
/// (either resident in memory or recorded in an on-disk Anvil `.mca` header).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PregenCoverage {
    /// Total chunks covering `[center - radius, center + radius)` on both axes.
    pub total_chunks: u64,
    /// Chunks within that square that are resident or present in `.mca` headers.
    pub present_chunks: u64,
    /// `true` iff every chunk in the square is already present (`present == total`).
    pub complete: bool,
}

/// Diagnostic recovery record for a terrain chunk whose stored entry is
/// unreadable (permanent failure): enough to locate and repair the entry
/// in place — dimension, coordinates, failure category, detection time
/// and the region file. While a record exists the position is
/// quarantined: no generation, no save (terrain or entities), no POI
/// rebuild, no pregen claim. Query via [`World::terrain_quarantined`],
/// [`World::terrain_quarantine_record`] and
/// [`World::terrain_quarantined_positions`]; clear after an in-place
/// repair with [`World::clear_terrain_quarantine`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerrainQuarantineRecord {
    pub dimension: String,
    pub pos: ChunkPos,
    pub category: TerrainFailureCategory,
    pub detail: String,
    pub file: PathBuf,
    pub detected_unix_seconds: u64,
}

impl TerrainQuarantineRecord {
    pub fn new(dimension: String, failure: TerrainFailure) -> Self {
        Self {
            dimension,
            pos: failure.pos,
            category: failure.category,
            detail: failure.detail,
            file: failure.file,
            detected_unix_seconds: failure.detected_unix_seconds,
        }
    }
}

pub struct World {
    pub dir: PathBuf,
    pub chunks: ChunkMap<LoadedChunk>,
    /// Vanilla's saved `ticksPerPosition` half for resident chunks that have
    /// not started ticking. Removed at promotion, when the live scheduler's
    /// per-chunk set takes over (`LevelChunkTicks`).
    pub(crate) pending_tick_keys: FxHashMap<ChunkPos, PendingTickKeys>,
    /// Chunks requested from the pool, not yet back.
    pub loading: FxHashSet<ChunkPos>,
    /// Loads originally requested only by a view. Any explicit request
    /// upgrades the claim; only still-queued view jobs are cancellable.
    view_loads: FxHashSet<ChunkPos>,
    pub io: ChunkIo,
    /// Cached region header presence index for zero-roundtrip fresh-world
    /// `/pregen` probes and generator-backed chunk loads.
    region_presence: crate::chunkio::RegionPresenceIndex,
    pub level_dat: LevelDat,
    /// Active worldgen profile + decoupled private salt for this level (honored by
    /// initial spawn, unloaded biome probes, `/locate`, and `/place` even on `region` worlds).
    pub worldgen_config: mc_worldgen::WorldgenConfig,
    /// `ServerLevel`'s saved `WeatherData` plus the two smoothed levels
    /// (`rainLevel`/`oRainLevel`, `thunderLevel`/`oThunderLevel`).
    pub weather: WeatherData,
    pub rain_level: f32,
    pub o_rain_level: f32,
    pub thunder_level: f32,
    pub o_thunder_level: f32,
    /// `Level.canHaveWeather` (`Level`): the level's dimension type has sky light
    /// and no ceiling, and the level is not `minecraft:the_end`. `ServerLevel
    /// .advanceWeatherCycle` eases the rain/thunder levels only inside that gate
    /// (`ServerLevel`), and `EnvironmentAttributeSystem.addDynamicLayers` adds the
    /// rain and thunder layers of `SKY_LIGHT_LEVEL` only there
    /// (`EnvironmentAttributeSystem`), so a dimension without weather always reads
    /// the clear-sky attribute.
    ///
    /// Resolved once at [`World::open_at`] from the level folder's dimension key
    /// ([`World::can_have_weather_of`]) because `World` carries no `DimensionSpec` of its own
    /// (the host's `Level` does). A runtime level whose dimension *type* was overridden at load
    /// (`Server::add_level_typed`) keeps this folder-key answer; that can only differ from
    /// vanilla's gate for a type with no sky light or a ceiling, and such a sub-level never
    /// eases its rain/thunder levels (the weather cycle only touches the overworld), so the
    /// number `sky_darken` returns is the same either way. Never changes per tick.
    pub can_have_weather: bool,
    /// `DimensionType.ambientLight` of this level (`LevelReader.getLightLevelDependentMagicValue`, `LevelReader`):
    /// the floor every light magic value is lifted to (the Nether's 0.1). Resolved at open from the folder's dimension
    /// key like `can_have_weather`; a typed runtime level overrides it (`level.rs`, `add_level_typed`).
    pub ambient_light: f32,
    /// The host's world border as entity collision (`WorldBorder.getCollisionShape`, `Entity`): the
    /// border's `bounds()` at partial 0, mirrored by the host (`world::border::sync_collision`) whenever the border
    /// changes. `None` until the host sets one. [`PhysicsWorld`] reports it to `mc_physics::collide`.
    pub collision_border: Option<mc_physics::BorderBox>,
    /// Ticks until the next autosave (`MinecraftServer.autosavePeriod` =
    /// 6000 ticks default; `BEICHEN_AUTOSAVE_TICKS` overrides for save-path
    /// measurements, same role as `autosavePeriod`).
    pub autosave_ticks: u32,
    /// Wall time of the last `begin_autosave` call (ns) — the autosave
    /// tick's block-entity queue build + dirty-chunk scan. Read by the host's
    /// housekeeping report.
    pub last_begin_autosave_ns: u64,
    /// Inside `begin_autosave`: the block-entity queue build and the
    /// dirty-chunk scan halves (ns), same probe role as `last_begin_autosave_ns`.
    pub last_begin_queue_ns: u64,
    pub last_begin_scan_ns: u64,
    /// Wall time of the last `drain_autosave` call (ns) — the per-tick
    /// chunk-clone saves. Read by the host's housekeeping report.
    pub last_drain_autosave_ns: u64,
    /// Chunks saved by the autosave sweep currently draining (reset by
    /// `begin_autosave`); for the sweep-complete report line.
    sweep_saved: u32,
    /// Worst single-tick `drain_autosave` time (ns) of the current sweep.
    sweep_max_drain_ns: u64,
    /// Ticks the current sweep has taken so far (for the same line).
    sweep_ticks: u32,
    /// The report of the last finished autosave sweep `(chunks saved, ticks
    /// taken, worst single-tick drain ns)`, set by `drain_autosave` the tick
    /// both queues empty (also set by `begin_autosave` when an autosave fires
    /// with nothing dirty); taken by the host's housekeeping, which folds it
    /// into the one console line the whole cycle prints.
    pub sweep_done: Option<(u32, u32, u64)>,
    /// `/forceload` chunks — vanilla `TicketType.FORCED` (`ServerLevel
    /// .setChunkForced`, `TicketStorage.updateChunkForced`). FORCED carries
    /// `FLAG_KEEP_DIMENSION_ACTIVE` (`TicketType`), so a non-empty set
    /// keeps the level's entity loop running (`Level::keeps_dimension_active`).
    /// Pinned chunks skip the unload sweep but still autosave.
    pub force_loaded: FxHashSet<ChunkPos>,
    /// The `force_loaded` snapshot `chunk_tickets.dat` last wrote
    /// (`SavedData.isDirty`, `SavedDataStorage`): the save only
    /// re-encodes when the live set differs. Updated by
    /// `Level::save_chunk_tickets`/`load_chunk_tickets` — never mutated by
    /// the ticket commands themselves.
    pub saved_forced: FxHashSet<ChunkPos>,
    /// Game-mode residency pins: Meetups lobby and round cells, duel domes,
    /// UHC match chunks, worldedit job chunks. Production loads them with
    /// `getChunkAtAsync` and no persistent ticket (arena pregeneration
    /// `LobbyManager`, `ArenaPreparer`), or with a
    /// `PLUGIN_TICKET` (`ArenaPreparer`), whose flags carry no
    /// keep-active bit (Paper `TicketType`). So these keep chunks
    /// resident and never keep the dimension active. Kept apart from
    /// `force_loaded` so `/forceload clear` and `/forceload remove` never unpin
    /// a live round; skipped by the unload sweeps like `force_loaded`. Only the
    /// owning mode inserts and removes these.
    pub force_loaded_mode: FxHashSet<ChunkPos>,
    /// Chunks the journal restore force-loaded while a queued original waited for them (`journal_restore_step`). Released when the
    /// queue drains; a chunk already force-loaded by someone else is not in this set and is left alone.
    journal_restore_pinned: FxHashSet<ChunkPos>,
    /// `LevelLightEngine` (block + sky) — vanilla's lighting state lives in
    /// `ThreadedLevelLightEngine`; here it's tick-thread state fed by
    /// `initialize_chunk` on load and `on_block_change`/status updates on
    /// writes (vanilla `LevelChunk`, `ThreadedLevelLightEngine.
    /// initializeLight/lightChunk`).
    light: mc_world::light::LevelLightEngine,
    /// `dimensionType().hasSkyLight` (`ChunkMap`) — the flag the
    /// sky half of `light` was built with; `initialize_offline_light`
    /// rebuilds the engine without touching this (its own `has_sky` is the
    /// replay's rule). Read by `light_glue` to keep sky bits off the wire.
    has_skylight: bool,
    /// Server-wide play compression threshold recorded for callers
    /// (`Config.compression_threshold`; conns carry the same value). Chunk
    /// framing is driven lazily by `framed_probe_with_priority` using the
    /// caller's threshold.
    #[allow(dead_code)]
    frame_threshold: Option<usize>,
    /// In-flight/lazy off-thread frame jobs, one slot per `(chunk,
    /// threshold)`. Owned strictly by this World: every `World` (level)
    /// owns its own `ChunkIo` pool and response channel, so several Worlds
    /// in one process never share or cross-wire frame jobs/responses.
    frame_jobs: FxHashMap<(ChunkPos, Option<usize>), FrameSlot>,
    /// Bounded LRU of framed chunk packets keyed by `ChunkPos` (replaces unbounded per-chunk retention).
    framed_cache: FramedChunkCache,
    /// Optional custom section wire encoder (e.g. zero-copy inline Anti-Xray obfuscation).
    section_encoder: Option<std::sync::Arc<mc_world::packet::SectionWireEncoder>>,
    /// Lazy in-flight off-thread Bedrock chunk frame jobs (empty when 0 Bedrock viewers).
    bedrock_frame_jobs: FxHashMap<ChunkPos, FrameSlot>,
    /// Lazy bounded LRU of Bedrock `PKT_LEVEL_CHUNK` (`0x3A`) body bytes keyed by `ChunkPos`
    /// and guarded by `cache_generation` (empty when 0 Bedrock viewers).
    bedrock_framed_cache: FramedChunkCache,
    /// Optional block-state-level section obfuscator for Bedrock chunks (e.g. Anti-Xray).
    bedrock_obfuscator: Option<std::sync::Arc<mc_world::SectionBlockObfuscator>>,
    /// Ticks seen by [`World::drain_io`] (one call per tick per level): the clock
    /// the frame fail-safe counts misses in.
    io_epoch: u64,
    /// Monotonic per-install upper-32-bit epoch assigned to every newly installed
    /// chunk's `cache_generation` so stale in-flight frame responses from a prior
    /// residency can never alias a reloaded chunk even after edits.
    next_cache_instance: u64,
    /// Chunks held by an unresolved `NetEvent::SpawnPrepare` — they are not
    /// aged and not evicted until the spawn area is resident AND the joining
    /// conn's own view has requested its chunks (vanilla's `PLAYER_SPAWN`
    /// ticket keeps `Ready.keepAlive`-ing itself until `DistanceManager
    /// .addPlayer`'s `PLAYER_SIMULATION` takes over, `TicketType`,
    /// `PrepareSpawnTask`, `DistanceManager`).
    /// Without the hold, a joining client whose
    /// 25-chunk spawn area loads slower than the 200-tick unload grace
    /// loses evicted chunks mid-load; `queue_spawn_area` requests each
    /// position once, so the set never completes and `SpawnPrepare` never
    /// resolves (framefix 2026-10-05: worker starvation evicted chunks
    /// before the set coexisted). Releasing it at the reply instead of the
    /// joiner's view left an un-ticketed window in which aged spawn chunks
    /// evicted and re-read mid-join (the spawn-hold gap, 2026-11-22).
    spawn_hold: FxHashSet<ChunkPos>,
    /// Positions of the last chunk evictions (`tick`'s unload sweep), capped
    /// at [`UNLOAD_JOURNAL_CAP`]. Testkit/debug observability: a join test can
    /// clear it, join a client, and assert no view chunk was evicted and
    /// re-read mid-join (the spawn-hold gap). One push per evicted chunk.
    pub unload_journal: VecDeque<ChunkPos>,
    /// `TicketType.DRAGON` (`EnderDragonFight`,
    /// `addTicketWithRadius(DRAGON, ChunkPos(0, 0), 9)`): the End arena
    /// chunks the fight keeps loaded while players are in it, so the dragon
    /// is never evicted with a chunk no player views. Separate from
    /// `force_loaded` so `/forceload` and the fight never clear each other.
    dragon_ticket: FxHashSet<ChunkPos>,
    /// The `addTicketWithRadius` centre of the live dragon ticket (the fight's
    /// arena origin). `TicketType.DRAGON` is placed at
    /// `FULL − radius` (`TicketStorage`) and rises one level per
    /// chunk outwards, so the distance to this centre decides which arena
    /// chunks tick entities ([`crate::tickets`]).
    dragon_center: Option<ChunkPos>,
    /// `TicketType.PORTAL` (`TicketType`): level 30, radius 3,
    /// timeout 300. Placed by `Entity.placePortalTicket` (`Entity`)
    /// on portal arrival, so the destination stays simulated while the
    /// traveller is still loading in and after they leave. `FLAG_KEEP_DIMENSION_ACTIVE`
    /// is set, so a non-empty map keeps the level's entity loop running
    /// ([`crate::state::World::keeps_dimension_active`]).
    portal_tickets: crate::tickets::TimedTickets,
    /// `TicketType.ENDER_PEARL` (`TicketType`): level 31, radius 2,
    /// timeout 40, re-armed at the pearl's chunk every few ticks
    /// (`ThrownEnderpearl.tick`, → `ServerPlayer.placeEnderPearlTicket`,
    /// `ServerPlayer`). Keeps a pearl's chunk loaded while it
    /// flies over terrain nobody is otherwise loading, and keeps the level
    /// active.
    ender_pearl_tickets: crate::tickets::TimedTickets,
    /// Paper `delay-chunk-unloads-by` quit-grace simulation tickets.
    unload_delay_tickets: crate::tickets::UnloadDelayTickets,
    /// Resident chunks that carry post-processing marks and have not been
    /// promoted yet (`LevelChunk.postProcessGeneration` has not run).
    post_process_pending: std::collections::BTreeSet<ChunkPos>,
    /// Event-driven ready-to-replay queues (`[High, Mid, Low]` by load priority,
    /// deterministic `ChunkPos` order within each tier). Holds only eligible
    /// (`!halo || pregen_generated`) pending chunks whose 3×3 neighborhood is
    /// resident, eliminating O(N) per-tick scans over blocked chunks.
    post_process_ready: [std::collections::BTreeSet<ChunkPos>; 3],
    /// Assigned priority tier for every chunk tracked in `post_process_pending`.
    post_process_priority: FxHashMap<ChunkPos, crate::chunkio::LoadPriority>,
    /// Pending chunks whose missing 3×3 ring has already been requested once,
    /// avoiding redundant 9-neighbor checks on every tick.
    post_process_ring_requested: FxHashSet<ChunkPos>,
    /// Pending chunks whose 3×3 ring still needs a one-time missing-neighbor
    /// check on the next promotion pass (deferred out of `install_resident` so
    /// co-installed chunks in the same tick/batch are never prematurely marked
    /// as halo ring support before they install).
    post_process_needs_ring: Vec<ChunkPos>,
    #[cfg(test)]
    last_chunks_len_for_test: usize,
    /// Generator-pool responses drained but not installed yet (the chunk-IO
    /// budget ran out). [`World::on_gen_resp`] serves these before asking the
    /// pool, so a budgeted host never drops a generated chunk.
    gen_backlog: VecDeque<crate::chunkgen::GenResp>,
    /// Chunks promoted by [`World::take_post_process_ready`] whose ticking
    /// half (packet body, frame, block-entity registration, held entity
    /// payload) has not been handed to the host yet. Drained by
    /// [`World::finish_promotions`] once the replay has run (`VecDeque`
    /// for O(1) front pop during join storms and `/pregen`).
    promoted_pending: VecDeque<ChunkPos>,
    /// Last active player chunk positions + simulation distance observed by
    /// [`World::refresh_tickets`] (kept sorted by `(x, z)` for O(log P) proximity
    /// checks), used by the budgeted `ColdChunkStore` sweep to freeze clean chunks
    /// strictly outside Chebyshev `sd + 3`.
    cold_guard_players: Vec<ChunkPos>,
    cold_guard_sim_dist: i32,
    /// Rotating candidate queue for bounded incremental cold-chunk sweeps so
    /// housekeeping never scans all 40k+ chunks × P players on a single tick.
    cold_sweep_queue: Vec<ChunkPos>,
    /// Cooldown ticks after a full cold-sweep pass finds zero freeze-eligible chunks.
    cold_sweep_cooldown: u16,
    /// Number of chunks frozen so far in the current `cold_sweep_queue` pass.
    cold_sweep_pass_frozen: usize,
    /// Ring support only: chunks loaded because a ticking chunk's 3×3 needs
    /// them (vanilla's holders beyond the ticket radius, which exist at
    /// generation status `FULL` but never tick). A halo chunk is resident and
    /// decorated, but it is never promoted or sent until a view or ticket
    /// requests it ([`World::request_load`] clears the mark).
    halo: FxHashSet<ChunkPos>,
    /// Lossless LZ4-compressed cold-chunk tier (M8) for frozen non-ticking
    /// halo/view-only chunks.
    pub cold_chunks: crate::cold_chunk::ColdChunkStore,
    /// `/pregen` pregeneration probes ([`World::pregen_probe`]) whose region read is still in flight. Their answer
    /// is never installed as a resident chunk, and the POI reads skip them (`backlog_loaded_positions`).
    pregen_probes: FxHashSet<ChunkPos>,
    /// POI-gate probes ([`World::request_stored_load`]) whose region read is in flight: a miss is dropped, not generated.
    poi_probes: FxHashSet<ChunkPos>,
    /// Chunks whose gate probe found nothing stored; remembered so the portal delay's prefetch does not repeat their
    /// region reads. Dropped when the chunk installs; bounded by [`POI_PROBE_MISS_CAP`].
    poi_probe_misses: FxHashSet<ChunkPos>,
    /// Empty-server pregen targets and their loading support ring: their generation is queued on the pregeneration
    /// dispatch ([`ChunkGenerator::request_pregen`]). Targets live until replay/eviction; support until install.
    pregen_targets: FxHashSet<ChunkPos>,
    /// Chunks the `/pregen` walk asked for and that still owe their
    /// post-processing replay. A pregenerated chunk is installed as ring
    /// support (`halo`), but unlike plain ring support it is *its own
    /// pregeneration target*: `take_post_process_ready_up_to` walks it,
    /// requests its missing 3×3 ring and returns it for the replay, after
    /// which it stays halo (Full, saved, never ticking — vanilla's
    /// `prepareTickingChunk` replay, `ChunkMap`, minus
    /// `startTickingChunk`). Cleared on replay, on a stored probe answer
    /// and on eviction.
    pregen_generated: FxHashSet<ChunkPos>,
    /// Pregeneration probes answered with a stored chunk (left on disk, not installed); drained by
    /// [`World::take_pregen_stored`].
    pregen_stored: Vec<ChunkPos>,
    /// `DistanceManager`'s simulation ticket levels for this level: which
    /// chunks are entity-ticking (`ChunkLevel`) and block-ticking
    /// . Built from the players' `PLAYER_SIMULATION` tickets, the
    /// level's `/forceload`/plugin pins and the dragon ticket — see
    /// [`crate::tickets`] and [`World::refresh_tickets`].
    tickets: crate::tickets::TicketLevels,
    /// Scratch for [`crate::ticks::tick_level_random`]'s per-tick chunk walk:
    /// the entity-ticking set, filtered to resident chunks and sorted once per
    /// tick. Kept on the world so its allocation survives the tick (a fresh
    /// `Vec` per level per tick was pure allocator traffic; on the walk50
    /// profile `random-ticks` measured 21.9% of the tick at 50 players with
    /// filters running over ~2.5k candidate positions).
    pub random_tick_chunks: Vec<ChunkPos>,
    /// True when `random_tick_chunks` must be rebuilt from `tickets.entity_ticking()`
    /// (invalidated on ticket refresh, chunk install/promote/unload, or halo flip).
    pub random_tick_chunks_dirty: bool,
    /// Monotone counter incremented whenever the set of block-tickable chunks
    /// (`is_ticking(cp) && should_tick_blocks_at(cp)`) may have changed.
    /// Used by [`crate::ticks::TickQueues`] to park untickable view-only chunks
    /// with past scheduled ticks out of `due_heap` until residency or tickets change.
    pub tickable_epoch: u64,
    /// Deferred unviewed-chunk aging ticks accumulated by `tick_fast` and flushed
    /// every 20 ticks (or on full housekeeping pass) so quiet ticks stay O(1).
    housekeeping_age_accum: u32,
    /// Upper bound on `unviewed_ticks` across non-pinned chunks from the last sweep.
    max_unviewed_ticks: u32,
    /// Per-level ticking brewing-stand list (`BrewingStandBlockEntity`).
    /// Insertion order matches vanilla's ticking-BE iteration.
    pub brewing_stands: Vec<(BlockPos, crate::brewing::BrewingStand)>,
    /// Per-level ticking furnace-family list (`AbstractFurnaceBlockEntity`).
    pub furnaces: Vec<(BlockPos, crate::furnace::Furnace)>,
    /// Per-level ticking campfire list (`CampfireBlockEntity`).
    pub campfires: Vec<(BlockPos, crate::campfire::Campfire)>,
    /// Per-level ticking shulker-box list (`ShulkerBoxBlockEntity`).
    pub shulker_boxes: Vec<(BlockPos, crate::shulker::ShulkerBox)>,
    /// Per-level ticking moving-piston list (`PistonMovingBlockEntity`, `piston_moving.rs`).
    pub(crate) moving_pistons: Vec<(BlockPos, crate::piston_moving::MovingPiston)>,
    /// O(1) position index into [`Self::moving_pistons`].
    pub(crate) moving_piston_index: FxHashMap<BlockPos, usize>,
    /// Per-entity `pistonDeltas` (`Entity`), keyed by eid; a stale game time
    /// reads as zero (`limitPistonMovement`), and entries are pruned each piston tick.
    pub piston_deltas: FxHashMap<crate::update::EntityId, crate::piston_push::PistonDeltas>,
    /// Queued block events (`ServerLevel.blockEvents`, `block_event.rs`).
    pub(crate) block_event_queue: VecDeque<crate::block_event::BlockEvent>,
    /// O(1) deduplication set mirroring [`Self::block_event_queue`].
    pub(crate) block_event_set: FxHashSet<crate::block_event::BlockEvent>,
    /// Positions where a direct [`World::set_block`]/[`World::set_blocks`] write replaced a block
    /// entity (the identity in [`Chunk::block_entity_id`] changed). The host drains this at the next
    /// `level_ctx`/container operation and forgets the position's `ContainerOpenersCounter` state;
    /// the world crate cannot reach the host's counter maps itself.
    replaced_block_entities: Vec<BlockPos>,
    /// `ServerLevel.handlingTick` (`ServerLevel`): set while block ticks and block events run.
    pub(crate) handling_tick: bool,
    /// Per-level ticking mob-spawner list (`SpawnerBlockEntity` /
    /// `BaseSpawner`, `world/level/spawner.rs`).
    pub spawners: Vec<(BlockPos, crate::spawner::Spawner)>,
    /// Per-level ticking trial-spawner list (`TrialSpawnerBlockEntity` / `TrialSpawner`).
    pub trial_spawners: Vec<(BlockPos, crate::trial_spawner::TrialSpawner)>,
    /// Per-level vault list (`VaultBlockEntity`, `vault.rs`), registered like the trial spawners.
    pub vaults: Vec<(BlockPos, crate::vault::VaultBlockEntity)>,
    /// Per-level creaking-heart list (`CreakingHeartBlockEntity`,
    /// `creaking_heart.rs`), registered like the vaults.
    pub creaking_hearts: Vec<(BlockPos, crate::creaking_heart::CreakingHeart)>,
    /// Per-level beehive / bee-nest list (`BeehiveBlockEntity`, `beehive.rs`).
    pub beehives: Vec<(BlockPos, crate::beehive::Beehive)>,
    /// Per-level beacon list (`BeaconBlockEntity`, `beacon.rs`).
    pub beacons: Vec<(BlockPos, crate::beacon::Beacon)>,
    /// Pending `setRemoved` beacon sounds (`beacon::World::remove_beacon`).
    pub beacons_removed: Vec<BlockPos>,
    /// Per-level conduit list (`ConduitBlockEntity`, `conduit.rs`).
    pub conduits: Vec<(BlockPos, crate::conduit::Conduit)>,
    /// Per-level daylight detector positions (`DaylightDetectorBlockEntity`, which has no state; `daylight_detector.rs`).
    pub daylight_detectors: Vec<BlockPos>,
    /// Per-level hopper positions (`HopperBlockEntity`, backed by chunk BE NBT).
    pub hoppers: Vec<BlockPos>,
    /// Idle hoppers currently asleep (cooldown 0, no transfer on last tick,
    /// woken immediately on any adjacent block/container/entity change).
    pub hopper_sleeping: FxHashSet<BlockPos>,
    /// Per-chunk count of sleeping hoppers so `wake_hoppers_for_entities` skips
    /// item/cart entities in chunks with zero sleeping hoppers in O(1).
    pub hopper_sleeping_chunks: FxHashMap<ChunkPos, u32>,
    /// In-memory `HopperBlockEntity.tickedGameTime` (never serialized into NBT
    /// on idle ticks, avoiding per-tick chunk dirtying and compound clones).
    pub hopper_ticked_time: FxHashMap<BlockPos, i64>,
    /// Per-level crafter positions (`CrafterBlockEntity`, backed by chunk BE NBT).
    pub crafters: Vec<BlockPos>,
    /// Per-level command-block list (`CommandBlockEntity`, `command_block.rs`).
    pub command_blocks: Vec<(BlockPos, crate::command_block::CommandBlock)>,
    /// Per-level `TheEndGatewayBlockEntity` list (`end_gateway.rs`). Every
    /// `end_gateway` block carries one (`blocks.json` `has_block_entity`).
    pub end_gateways: Vec<(BlockPos, crate::end_gateway::EndGateway)>,
    /// Per-level jukebox list (`JukeboxBlockEntity`, `jukebox.rs`).
    pub jukeboxes: Vec<(BlockPos, crate::jukebox::Jukebox)>,
    /// Per-level lectern list (`LecternBlockEntity`, `lectern.rs`).
    pub lecterns: Vec<(BlockPos, crate::lectern::Lectern)>,
    /// Per-level chiseled bookshelf list (`ChiseledBookShelfBlockEntity`, `chiseled_bookshelf.rs`).
    pub chiseled_bookshelves: Vec<(BlockPos, crate::chiseled_bookshelf::ChiseledBookShelf)>,
    /// Per-level brushable list (`BrushableBlockEntity`, `brushable.rs`).
    pub brushables: Vec<(BlockPos, crate::brushable::Brushable)>,
    /// Per-level decorated pot list (`DecoratedPotBlockEntity`, `decorated_pot.rs`).
    pub decorated_pots: Vec<(BlockPos, crate::decorated_pot::DecoratedPot)>,
    /// Per-level shelf list (`ShelfBlockEntity`, `shelf.rs`).
    pub shelves: Vec<(BlockPos, crate::shelf::ShelfBlockEntity)>,
    /// Per-level potent-sulfur list (`PotentSulfurBlockEntity`, `potent_sulfur.rs`).
    pub potent_sulfurs: Vec<(BlockPos, crate::potent_sulfur::PotentSulfur)>,
    /// Per-level redstone-torch toggle history (`RedstoneTorchBlock.RECENT_TOGGLES`),
    /// oldest first: `(pos, game time)` for each flip that counts toward burnout.
    pub torch_toggles: Vec<(BlockPos, i64)>,
    /// Per-chunk-section game-event listener registries
    /// (`LevelChunk.gameEventListenerRegistrySections`,
    /// `LevelChunk` — `EuclideanGameEventListenerRegistry`
    /// per section Y, created on first register, dropped when empty).
    /// Parked off `self` while `game_event::post` visits (see
    /// [`crate::game_event::SectionListeners`]).
    pub game_event_listeners: FxHashMap<(ChunkPos, i32), crate::game_event::SectionListeners>,
    /// Per-level ticking sculk-sensor list (`SculkSensorBlockEntity`,
    /// `sculk_sensor.rs`). Insertion order matches vanilla's ticking-BE iteration.
    pub sculk_sensors: Vec<(BlockPos, crate::sculk_sensor::SculkSensor)>,
    /// Per-level ticking sculk-shrieker list (`SculkShriekerBlockEntity`, `sculk_shrieker.rs`).
    pub sculk_shriekers: Vec<(BlockPos, crate::sculk_shrieker::Shrieker)>,
    /// Pending `SculkShriekerBlockEntity.tryRespond` runs
    /// (`SculkShriekerBlockEntity`) — the response's warden spawn
    /// attempt, reply sound and `Warden.applyDarknessAround` need the host's
    /// entity and player stores, so the world crate queues them and the host
    /// drains (the `beacons_removed` convention). Drained by
    /// [`World::take_shrieker_responses`].
    pub shrieker_responses: Vec<crate::sculk_shrieker::ShriekerResponse>,
    /// Per-level ticking sculk-catalyst list (`SculkCatalystBlockEntity`, `sculk_catalyst.rs`).
    pub sculk_catalysts: Vec<(BlockPos, crate::sculk_catalyst::SculkCatalyst)>,
    /// Catalyst hits of the `game_event` post in flight, drained by
    /// `sculk_catalyst::post_collect` right after the post returns.
    pub catalyst_hit_scratch: Vec<crate::sculk_catalyst::CatalystHit>,
    /// Warden vibration listeners registered in [`World::game_event_listeners`], by
    /// entity id (`Warden.dynamicGameEventListener`, `Warden`).
    pub entity_game_event_listeners: FxHashMap<crate::update::EntityId, crate::game_event::Listener>,
    /// Game events a warden listener accepted at post time; the warden's delivery
    /// pass (`warden::pre_tick`) runs the rest once the warden's live state is reachable.
    pub warden_vibrations: Vec<crate::warden_vibration::PendingWardenVibration>,
    /// `Warden.VibrationUser.onReceiveVibration` calls raised by `vibration::tick`,
    /// applied by the host (`warden::on_receive_vibration`).
    pub warden_receives: Vec<crate::warden_vibration::WardenReceive>,
    /// Game events an allay listener accepted at post time; the allay's delivery pass
    /// (`allay::pre_tick`) runs the rest once the allay's live state is reachable.
    pub allay_vibrations: Vec<crate::allay_vibration::PendingAllayVibration>,
    /// `Allay.VibrationUser.onReceiveVibration` calls raised by `vibration::tick`,
    /// applied by the host (`allay::pre_tick`).
    pub allay_receives: Vec<crate::allay_vibration::AllayReceive>,
    /// Players whose sneak suppressed a vibration listener that can trigger
    /// `AVOID_VIBRATION` (`VibrationSystem`): `isValidVibration`
    /// queues the source entity here; the host drains it per level and fires
    /// the advancement trigger (`gameplay::sculk_sensor::tick`).
    pub avoid_vibration_sources: Vec<crate::update::EntityId>,
    /// `PersistentEntitySectionManager.chunkLoadStatuses` + the loaded
    /// payload: `pos → decoded entity compounds` once the off-thread read
    /// has landed, `Pending` while it is in flight. Absent = vanilla
    /// `ChunkLoadStatus.FRESH`.
    pub entity_chunks: FxHashMap<ChunkPos, EntityChunkState>,
    /// `EntityStorage.emptyChunks` — chunks known to have no stored entity
    /// entry. Skips the region read and the repeated empty write.
    pub entity_empty: FxHashSet<ChunkPos>,
    /// Failed entity-region reads per position (`on_io_resp`'s bounded retry).
    entity_read_attempts: FxHashMap<ChunkPos, u8>,
    /// Positions whose stored entity entry failed every read in this session. `save_entities` writes nothing for them, so the
    /// unreadable region entry survives; a successful read clears the mark.
    entity_quarantine: FxHashSet<ChunkPos>,
    /// Positions whose stored terrain entry failed its region read
    /// permanently this session (corrupt/unsupported — see
    /// [`TerrainQuarantineRecord`]). Quarantine blocks generation and
    /// every save path (autosave, explicit save, unload, pregen) so the
    /// unreadable bytes survive for repair; the chunk may still be
    /// resident as a never-written stand-in.
    terrain_quarantine: FxHashMap<ChunkPos, TerrainQuarantineRecord>,
    /// Chunk saves this world queued (`queue_save`, the unload sweep)
    /// whose `IoResp::Saved` has not landed yet, per position. The dirty
    /// flag clears at queue time, so while a save is in flight neither
    /// eviction nor cold-freeze may drop the chunk: a failed save must
    /// still find its chunk resident to re-dirty (see `on_io_resp`).
    saves_in_flight: FxHashMap<ChunkPos, u32>,
    /// This level's dimension key (`dimensions/<ns>/<path>` folder key or
    /// `minecraft:overworld`), stamped on quarantine records.
    dimension_key: String,
    /// Count of in-flight pre-purge `IoResp::EntitiesLoaded` responses to drop per chunk
    /// (incremented by [`World::purge_entity_chunk`] when a read is already `Pending`).
    entity_drop_pending_loads: FxHashMap<ChunkPos, u32>,
    /// Set when the autosave countdown fires, cleared by
    /// [`World::take_autosave_due`] — the host persists entity chunks
    /// (`PersistentEntitySectionManager.autoSave`) alongside the chunk save.
    pub autosave_due: bool,
    /// `Level.noSave` (`/save-off`): the autosave cadence stays off. Explicit saves
    /// (`save_dirty`, `/save-all`) still write.
    pub no_save: bool,
    /// Ephemeral CoW-stamped void world: never reads stale chunks/entities from `.mca`
    /// region files and never persists mutated chunks/entities back to disk on autosave,
    /// unload, or shutdown.
    pub ephemeral_void: bool,
    /// Last CoW snapshot chunk footprint `(width_chunks, depth_chunks)` stamped at each
    /// `(target_origin_cx, target_origin_cz)` anchor, so shrinking layouts wipe overhang chunks.
    pub stamped_footprints: FxHashMap<(i32, i32), (i32, i32)>,
    /// Dirty chunks queued for the amortized autosave writer, drained a few per
    /// tick by `World::drain_autosave`. Positions only: a chunk that was saved or
    /// unloaded before its turn is skipped when it comes up.
    pub autosave_backlog: VecDeque<ChunkPos>,
    /// Maximum dirty chunks drained per tick during an autosave sweep
    /// (Paper `chunks.max-auto-save-chunks-per-tick`). Defaults to
    /// [`AUTOSAVE_CHUNKS_PER_TICK`].
    pub max_auto_save_chunks_per_tick: usize,
    /// Periodic chunk-GC cadence in ticks (`bukkit.chunk-gc.period-in-ticks`).
    /// `<= 0` disables periodic GC trimming; default `600`.
    pub chunk_gc_period_in_ticks: i32,
    /// Block-entity persists queued by `begin_autosave`, drained a few per tick
    /// alongside `autosave_backlog` (`SerializableChunkData.copyOf` runs the
    /// `BlockEntity.saveWithoutMetadata` encode on the tick thread per saved
    /// chunk — the same work, but vanilla only runs it for the chunks it
    /// saves). The sweep over every live entry in one tick measured 21-26 ms
    /// on the UHC lobby (row 43).
    pub autosave_be_backlog: VecDeque<BePersist>,
    /// The current autosave sweep still has work (chunks or block-entity
    /// persists left): `drain_autosave` fsyncs and reports when it empties.
    sweep_active: bool,
    /// Held while the host's player saves of the current autosave cycle are not yet on disk (`PlayerList.saveAll` runs before the
    /// chunks, `MinecraftServer`): `drain_autosave` stores nothing while it is set, so no chunk is written before a
    /// player whose items it may hold. The host sets it from the queued player saves and `playerdata::writes_in_flight`.
    pub autosave_hold: bool,
    /// `level.dat` is due: the autosave cycle queues it, and it is written once this level's chunk sweep has finished
    /// (`MinecraftServer.saveAllChunks` writes the level data after the chunks, `MinecraftServer`).
    pub level_dat_due: bool,
    /// Region-read completions (`IoResp`) drained from the IO pool but not yet
    /// applied: saves, flushes, and direct-pushed test responses wait here behind
    /// [`World::next_io_resp`].
    io_backlog: VecDeque<IoResp>,
    /// Decoded `IoResp::EntitiesLoaded` completions kept separate from `io_backlog`
    /// so `pass_blocked_install` never scans tens of thousands of pending entity loads
    /// and live ticks drain entity loads within a bounded budget.
    io_entities_backlog: VecDeque<IoResp>,
    /// Count of `IoResp::EntitiesLoaded` completions handed out during the current tick.
    entity_loads_this_tick: usize,
    /// Count of fail-safe inline chunk framings executed on the tick thread during
    /// the current tick (bounded by [`MAX_INLINE_FRAMES_PER_TICK`]).
    inline_frames_this_tick: u32,
    /// Responses that may pass a blocked install (see [`World::next_io_resp`]), handed out before `io_backlog`.
    io_pass: VecDeque<IoResp>,
    /// Desired load priority for each in-flight or backlogged chunk position.
    load_priority: FxHashMap<ChunkPos, crate::chunkio::LoadPriority>,
    /// Completed `IoResp::Loaded` payloads drained from the IO pool, indexed by
    /// chunk position alongside their active priority tier so `boost_load_priority`
    /// promotes backlogged outer-ring chunks in O(1) without queue scans or duplicates.
    io_loaded_payloads: FxHashMap<ChunkPos, (IoResp, crate::chunkio::LoadPriority)>,
    /// Priority-tiered FIFO queues (`[High, Mid, Low]`) indexing into `io_loaded_payloads`.
    io_loaded_queues: [VecDeque<ChunkPos>; 3],
    /// `Loaded` positions deferred during the current tick because their POI
    /// wasn't resident yet, restored to the front of `io_loaded_queues` at the
    /// end of the install loop without head-of-line blocking ready chunks behind them.
    io_poi_deferred: [Vec<ChunkPos>; 3],
    /// Legacy `io_backlog` `Loaded` responses deferred for POI readiness during
    /// the current tick, restored at the end of the install loop.
    io_backlog_poi_deferred: Vec<IoResp>,
    /// Newly requested chunk positions drained into `PoiManager::request_chunk`
    /// so POI prefetch starts at load-request time rather than after terrain lands.
    poi_prefetch_queue: Vec<ChunkPos>,
    /// Pre-scanned POI block candidates delivered off-thread by `ChunkIo` workers.
    precomputed_poi_scans: FxHashMap<ChunkPos, crate::poi::ChunkPoiScan>,
    /// Always-on pipeline counters exposed via [`World::chunk_pipeline_stats`].
    poi_held_skips: u64,
    installs_total: u64,
    promotions_total: u64,
    /// Whether this level owns a `level.dat` (overworld only). Sub-dimensions
    /// (`dimensions/<ns>/<path>/`) carry no `level.dat` in the 26.1 layout —
    /// `save_level_dat` is a no-op for them and `open_at` starts from
    /// `LevelDat` defaults (the seed comes from the overworld).
    pub persist_level_dat: bool,
    /// The live generator pool (`[world] source = "generate"`); `None` for
    /// region-backed worlds (missing chunks keep the empty-chunk fallback).
    pub generator: Option<crate::chunkgen::ChunkGenerator>,
    /// This level's height range (its `DimensionType.minY`/`height`):
    /// the overworld -64..320, the_nether/the_end 0..256. Every
    /// chunk built here — loaded, generated, or synthesized — is
    /// constructed at this range, so section/light arrays and every
    /// bounds check match the dimension.
    pub range: mc_world::chunk::HeightRange,
    /// Positions whose entity read predates their generation: the read's
    /// payload (from a file that did not exist yet) is stale and ignored
    /// (`IoResp::EntitiesLoaded`). Cleared once the chunk is saved — from
    /// then on the file is authoritative again.
    pub generated_fresh: FxHashSet<ChunkPos>,
    /// Arena block journal — first-write originals for a mode-declared
    /// region (meetups arena cells; see [`crate::journal`]). Inactive
    /// everywhere else, so the hook is one `Option` test + a box check per
    /// block write.
    pub journal: crate::journal::BlockJournal,
    /// Multi-slot 3D replay block-delta sink (0-cost when idle).
    pub replay_deltas: beichen_replay::BlockDeltaSink,
    /// Chunks mutated while no replay was active (e.g., pre-match `(0, 0)` water
    /// fill or spawn edits) so seed-only 3D replays diff only these chunks into
    /// `tick = 0` deltas.
    pub pre_match_modified_chunks: FxHashSet<ChunkPos>,
    /// Originals a journal restore has taken but not yet written back, in
    /// record order. [`Self::journal_restore_step`] writes them a bounded batch
    /// per server tick, so a reset of a full journal (65 536 entries) never
    /// lands as one multi-hundred-millisecond tick.
    pub journal_restore_queue: VecDeque<(BlockPos, crate::journal::JournalEntry)>,
    /// Structure references this process recorded (`StructureManager.addReference`), per start
    /// chunk and structure id. Reads answer from here before the chunk: a save of an unloaded chunk
    /// may still be queued in the IO pool, so the region file can lag the reference.
    recorded_structure_refs: FxHashMap<ChunkPos, Vec<String>>,
    /// References recorded on chunks that are not resident yet; applied when the chunk installs
    /// (`install_resident`), which marks it unsaved so the reference is written with it.
    unapplied_structure_refs: FxHashMap<ChunkPos, Vec<String>>,
    /// Saved ticks handed off by ticking promotions since the last drain (`take_installed_ticks`).
    /// Before promotion the delays live unchanged in the resident chunk.
    installed_ticks: Vec<(ChunkPos, Vec<mc_world::chunk::SavedTick>, Vec<mc_world::chunk::SavedTick>)>,
}

const _: () = {
    fn assert_sync<T: Sync>() {}
    let _ = assert_sync::<World>;
};

/// Merge an on-disk entity payload into the generator's one for the same
/// chunk, as `PersistentEntitySectionManager.addEntity`/`addEntityUuid` do when
/// a load answer and a freshly generated chunk meet: the union
/// keyed by `UUID`, first writer wins.
///
/// `generated` keeps its copies on a collision — those entities are the live
/// incarnation the chunk was generated with (`addEntityUuid` refuses the second
/// add of a known UUID), and a stored compound that lost the race must not
/// resurrect a second body with the same identity.
fn merge_entity_payloads(generated: &mut Vec<mc_nbt::Compound>, stored: Vec<mc_nbt::Compound>) -> Vec<mc_nbt::Compound> {
    if stored.is_empty() {
        return std::mem::take(generated);
    }
    let mut seen: FxHashSet<[u32; 4]> = generated.iter().filter_map(compound_uuid).collect();
    let mut out = std::mem::take(generated);
    for tag in stored {
        match compound_uuid(&tag) {
            // A compound with no `UUID` cannot be deduped; keep it (vanilla
            // gives it a random UUID on load, so it is a distinct entity).
            None => out.push(tag),
            Some(uuid) => {
                if seen.insert(uuid) {
                    out.push(tag);
                }
            }
        }
    }
    out
}

/// `UUIDUtil.CODEC` — the entity's `UUID` as four big-endian ints
/// (`beichen_player::entity::nbt::read_uuid` reads the same shape). `None`
/// when the compound has no usable `UUID` tag.
fn compound_uuid(tag: &mc_nbt::Compound) -> Option<[u32; 4]> {
    match tag.get("UUID") {
        Some(mc_nbt::Tag::IntArray(v)) if v.len() == 4 => {
            Some([v[0] as u32, v[1] as u32, v[2] as u32, v[3] as u32])
        }
        // `UUIDUtil.CODEC` also accepts the string form.
        Some(mc_nbt::Tag::String(s)) => uuid::Uuid::parse_str(s).ok().map(|u| {
            let v = u.as_u128();
            [(v >> 96) as u32, (v >> 64) as u32, (v >> 32) as u32, v as u32]
        }),
        _ => None,
    }
}

/// `PersistentEntitySectionManager.ChunkLoadStatus` for one chunk's entity
/// data, plus the decoded payload once the read lands.
#[derive(Debug)]
pub enum EntityChunkState {
    /// `ChunkLoadStatus.PENDING` — the region read is in flight.
    Pending,
    /// `ChunkLoadStatus.LOADED` — payload decoded (possibly empty).
    Loaded(Vec<mc_nbt::Compound>),
}

/// Total reads tried for one entity region before its position is quarantined (`World::on_io_resp`).
pub const ENTITY_READ_ATTEMPTS: u8 = 3;

/// Always-on snapshot of chunk pipeline queue occupancy and cumulative throughput
/// counters, returned by [`World::chunk_pipeline_stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChunkPipelineStats {
    pub loaded: usize,
    pub ticking: usize,
    pub loading: usize,
    pub io_backlog: usize,
    pub gen_backlog: usize,
    pub post_process_pending: usize,
    pub post_process_ready: usize,
    pub promoted_pending: usize,
    pub frame_jobs: usize,
    pub framed_cache: usize,
    pub poi_held_skips: u64,
    pub installs_total: u64,
    pub promotions_total: u64,
}

/// One chunk result from [`World::on_io_resp`]: a freshly resident chunk
/// (promoted to ticking or not) and/or an entity payload the host must instantiate
/// (`PersistentEntitySectionManager.processPendingLoads`).
pub struct ReadyChunk {
    pub pos: ChunkPos,
    /// `true` when the chunk just became ticking: its packet frame is queued on
    /// the IO pool, and the viewers that track it are marked pending.
    pub promoted: bool,
    /// Decoded entity compounds to instantiate now (the chunk is resident
    /// and the payload has arrived). `Some(vec![])` = arrived, empty.
    pub entities: Option<Vec<mc_nbt::Compound>>,
    /// `Some(biome)` for a freshly *generated* chunk: the SPAWN-step biome
    /// the host feeds to `NaturalSpawner.spawnMobsForChunkGeneration`
    /// (`NoiseBasedChunkGenerator.spawnOriginalMobs`). `None` for chunks
    /// loaded from disk (they were spawned when they were generated).
    pub spawn_biome: Option<u16>,
    /// Off-thread pre-scanned POI block candidates from the `ChunkIo` decode
    /// worker (`Some` for disk-loaded chunks, `None` for generated/synthetic chunks).
    pub poi_scan: Option<crate::poi::ChunkPoiScan>,
    /// `true` when POI block consistency was already run for this chunk (e.g.
    /// promotion after install or late `EntitiesLoaded` on an already-ticking chunk),
    /// so `handle_ready_chunk` can skip a redundant 24-section scan unless
    /// `poi.chunk_needs_rescan(pos)` reports an invalid/unloaded POI.
    pub poi_checked: bool,
}

/// One evicted chunk from [`World::tick`]: the host stores its entities
/// (`storeChunkSections`) and unloads them (`unloadEntity`).
pub struct UnloadedChunk {
    pub pos: ChunkPos,
    /// Entity payload that never reached the host — `None` when it was
    /// already taken (`Some` here means the host must not re-instantiate,
    /// it must re-store the compounds verbatim) or when the read was still
    /// in flight (the stored file stays authoritative).
    pub entities: Option<Vec<mc_nbt::Compound>>,
}

/// One frame-request slot, keyed by `(chunk, threshold)`: a request for a
/// second threshold gets its own job instead of being skipped behind
/// another threshold's in-flight frame.
#[derive(Default)]
struct FrameSlot {
    /// In-flight off-thread job: the cache generation its snapshot was
    /// taken at. `None` = no job; the next miss starts one.
    job: Option<u64>,
    /// Consecutive probing ticks with a job in flight; drives the bounded
    /// inline fail-safe in [`World::framed_probe`]. Reset when a job starts
    /// and when the fail-safe fires — deliberately NOT when a superseded
    /// job's answer is re-requested, or a chunk edited every tick starves
    /// its viewers forever.
    misses: u8,
    /// `io_epoch` of the last miss counted into `misses`.
    miss_epoch: u64,
    /// A caller asked for this `(chunk, threshold)` and has not been served
    /// yet — a dropped/superseded job must be re-requested for it.
    wanted: bool,
}

/// What [`World::framed_probe`] learned about one chunk: the tri-state the
/// chunk sender's `Probe` needs — sendable-but-unframed (`InFlight`, an
/// off-thread frame job is queued or running) vs. not sendable at all
/// (`Unsendable`: unloaded, halo, or still `Decorated`).
pub enum FrameProbe {
    /// The framed `LevelChunkWithLight` bytes, ready to write.
    Ready(Bytes),
    /// Sendable once the frame job lands or the inline fail-safe fires.
    /// The sender retries it without holding up other ready frames.
    InFlight,
    /// Cannot be sent now for a reason a frame job will not fix; the
    /// sender skips it like vanilla's stale `pendingChunks` entries.
    Unsendable,
}

/// Consecutive misses (≈ ticks) before [`World::framed_chunk`] stops
/// waiting on the off-thread job and frames inline on the tick thread.
/// Bounded last resort: a superseded or backed-up job must never leave a
/// client without its chunk (`debug!` logs every firing).
const FRAME_FAILSAFE_MISSES: u8 = 4;

/// Maximum fail-safe inline chunk framings executed on the tick thread per tick
/// across all players so a backed-up framing pool during 100-player join storms
/// cannot stall `player_tick` with hundreds of synchronous zlib encodes.
const MAX_INLINE_FRAMES_PER_TICK: u32 = 4;

/// Maximum `IoResp::EntitiesLoaded` completions drained per paced live tick so
/// 40,000 queued entity loads during scatter join never overrun `chunk_io_tick`.
const MAX_ENTITY_LOADS_PER_TICK: usize = 256;

/// Maximum consecutive POI-not-yet-resident skips per priority tier per call in
/// `pop_installable_tier` on paced live ticks, preventing O(backlog) pop/re-push
/// churn when tens of thousands of outer-ring chunks await POI prefetch.
const MAX_POI_DEFERS_PER_TIER: usize = 64;

/// O(log P) Chebyshev-radius proximity test against `players` sorted by `(x, z)`.
#[inline]
fn is_near_sorted_players(players: &[ChunkPos], pos: ChunkPos, radius: i32) -> bool {
    if players.is_empty() {
        return false;
    }
    let min_x = pos.x.saturating_sub(radius);
    let max_x = pos.x.saturating_add(radius);
    let start = players.partition_point(|p| p.x < min_x);
    for p in &players[start..] {
        if p.x > max_x {
            break;
        }
        if (pos.z - p.z).abs() <= radius {
            return true;
        }
    }
    false
}

/// How a block-entity compound reaches its runtime object.
///
/// - `InPlace`: `BlockEntity.loadWithComponents` on the block entity that already lives at the
///   position (`/data merge|modify|remove block`, `BlockDataAccessor.setData`,
///   `BlockDataAccessor`). Runtime fields the family's
///   `loadAdditional` does not read survive (shulker lids, beacon beam, gateway cooldown, sulfur
///   eruption phase, brush progress, pot wobble, piston tick stamp); fields it reads are
///   overwritten, an absent key giving what `loadAdditional` gives.
/// - `Fresh`: a newly created block entity loaded from the compound
///   (`LevelChunk.setBlockEntity` installs it, `BlockEntity.loadStatic` loads it:
///   `LevelChunk`,
///   `BlockEntity`). Used by `/clone`
///   (`CloneCommands` places a barrier, then the block, then `setBlockEntity`), `/setblock`, the
///   region paste/undo/redo and the journal restore: no runtime state of the replaced object carries over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockEntityLoad {
    InPlace,
    Fresh,
}

/// The runtime entry for `pos`, searched from the back: a block write that just created the
/// block entity's skeleton pushed its entry last, so a bulk writer finds it in O(1).
fn find_runtime_entry<T>(entries: &mut [(BlockPos, T)], pos: BlockPos) -> Option<&mut T> {
    entries.iter_mut().rev().find(|(p, _)| *p == pos).map(|(_, entry)| entry)
}

/// The ONE place the block-entity reload path registers a new typed runtime entry in a per-level
/// list. Every `replace_runtime_entry` / `load_runtime_entry` push goes through it, so a policy
/// for entries of chunks that are not block-ticking yet applies in a single spot.
fn register_runtime_entry<T>(entries: &mut Vec<(BlockPos, T)>, pos: BlockPos, entry: T) {
    entries.push((pos, entry));
}

/// Move a freshly decoded runtime entry into its per-level list, replacing
/// the copy at `pos` or registering a new one.
fn replace_runtime_entry<T>(entries: &mut Vec<(BlockPos, T)>, pos: BlockPos, loaded: T) {
    match find_runtime_entry(entries, pos) {
        Some(slot) => *slot = loaded,
        None => register_runtime_entry(entries, pos, loaded),
    }
}

/// Load a written compound into the runtime entry at `pos`. `InPlace` loads into the existing
/// object (fields `load` leaves alone survive); `Fresh`, or a missing entry, loads into a new
/// `Default` object that replaces it.
fn load_runtime_entry<T: Default>(
    entries: &mut Vec<(BlockPos, T)>,
    pos: BlockPos,
    tag: &mc_nbt::Compound,
    mode: BlockEntityLoad,
    load: impl FnOnce(&mut T, &mc_nbt::Compound),
) {
    match find_runtime_entry(entries, pos) {
        Some(slot) if mode == BlockEntityLoad::InPlace => load(slot, tag),
        Some(slot) => {
            let mut entry = T::default();
            load(&mut entry, tag);
            *slot = entry;
        }
        None => {
            let mut entry = T::default();
            load(&mut entry, tag);
            register_runtime_entry(entries, pos, entry);
        }
    }
}

/// The block-entity families that keep a typed runtime projection next to the chunk's compound.
/// `of` is the single classification the reload paths share, so deciding whether a block has a
/// runtime entry costs a name match and no compound clone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeBe {
    BrewingStand,
    Furnace,
    Campfire,
    Shulker,
    MovingPiston,
    Spawner,
    TrialSpawner,
    Vault,
    CreakingHeart,
    Beehive,
    Beacon,
    Conduit,
    DaylightDetector,
    Hopper,
    Crafter,
    CommandBlock,
    EndGateway,
    Jukebox,
    Lectern,
    ChiseledBookshelf,
    Brushable,
    DecoratedPot,
    Shelf,
    PotentSulfur,
    SculkSensor,
    SculkShrieker,
    SculkCatalyst,
}

impl RuntimeBe {
    fn of(state: BlockState) -> Option<Self> {
        let name = state.block().name();
        Some(match name {
            "minecraft:brewing_stand" => Self::BrewingStand,
            "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => Self::Furnace,
            "minecraft:campfire" | "minecraft:soul_campfire" => Self::Campfire,
            "minecraft:spawner" => Self::Spawner,
            "minecraft:trial_spawner" => Self::TrialSpawner,
            "minecraft:vault" => Self::Vault,
            "minecraft:creaking_heart" => Self::CreakingHeart,
            "minecraft:beehive" | "minecraft:bee_nest" => Self::Beehive,
            "minecraft:beacon" => Self::Beacon,
            "minecraft:conduit" => Self::Conduit,
            "minecraft:daylight_detector" => Self::DaylightDetector,
            "minecraft:hopper" => Self::Hopper,
            "minecraft:crafter" => Self::Crafter,
            "minecraft:end_gateway" => Self::EndGateway,
            "minecraft:jukebox" => Self::Jukebox,
            "minecraft:lectern" => Self::Lectern,
            "minecraft:chiseled_bookshelf" => Self::ChiseledBookshelf,
            "minecraft:potent_sulfur" => Self::PotentSulfur,
            "minecraft:sculk_sensor" | "minecraft:calibrated_sculk_sensor" => Self::SculkSensor,
            "minecraft:sculk_shrieker" => Self::SculkShrieker,
            "minecraft:sculk_catalyst" => Self::SculkCatalyst,
            _ if crate::shulker::is_shulker_box(name) => Self::Shulker,
            _ if crate::blocks::piston::is_moving(state) => Self::MovingPiston,
            _ if crate::command_block::is_command_block_name(name) => Self::CommandBlock,
            _ if crate::brushable::is_brushable(name) => Self::Brushable,
            _ if crate::decorated_pot::is_decorated_pot(name) => Self::DecoratedPot,
            _ if crate::shelf::is_shelf(name) => Self::Shelf,
            _ => return None,
        })
    }
}

impl World {
    /// Open the overworld (its own `level.dat`). `generate` is the
    /// profile's `[world]` generation spec (`Some` only for
    /// `source = "generate"`): it overrides `level.dat`'s seed with the
    /// profile seed (the generator and the login-packet `seed_hash` must
    /// agree) and spawns the generator pool.
    pub fn open(dir: PathBuf, generate: Option<crate::chunkgen::GenerateSpec>) -> anyhow::Result<Self> {
        // `ChunkMap`'s light engine takes `dimensionType().hasSkyLight()`
        // (ChunkMap); `open` is the overworld convenience path.
        Self::open_at(dir, true, generate, 4, mc_world::chunk::HeightRange::OVERWORLD, true)
    }

    /// Open a level whose region files live under `dir` (the level's own
    /// directory: the overworld root, or `dimensions/<ns>/<path>/` for a
    /// sub-dimension — the 26.1 layout the oracle world uses).
    /// `load_level_dat = false` for sub-dimensions: no `level.dat` exists,
    /// day-time/seed stay at defaults (the server copies the overworld seed)
    /// and `save_level_dat` is a no-op.
    /// `io_threads` = the region IO worker count (`[world] io_threads`).
    /// `range` = the level's `HeightRange`, `has_skylight` the
    /// `DimensionType.hasSkyLight` flag — `new ThreadedLevelLightEngine(…,
    /// hasSkyLight, …)` (`ChunkMap`): the Nether gets no sky
    /// engine, the End does (dimension_type `the_end` has
    /// `has_skylight: true` in 26.3).
    pub fn open_at(
        dir: PathBuf,
        load_level_dat: bool,
        mut generate: Option<crate::chunkgen::GenerateSpec>,
        io_threads: usize,
        range: mc_world::chunk::HeightRange,
        has_skylight: bool,
    ) -> anyhow::Result<Self> {
        let mut level_dat = if load_level_dat { read_level_dat(&dir) } else { LevelDat::default() };
        // `GenerateSpec.seed` is the CONFIGURED seed — vanilla's
        // `DedicatedServerProperties.worldOptions`, which
        // `Main.createNewWorldData` uses only when it is CREATING a world
        // (`Main`). An existing world keeps the seed its
        // `world_gen_settings.dat` / `level.dat` already carries:
        // `Main.loadOrCreateConfig` takes the init branch only when `level.dat`
        // has no `Data`. Propagating `level_dat.seed` back into `spec.seed`
        // guarantees the chunk generator NEVER mixes a new config `level-seed`
        // into an existing world's terrain.
        if let Some(spec) = &mut generate {
            if load_level_dat && world_has_recorded_seed(&dir) {
                if spec.seed != level_dat.seed {
                    tracing::warn!(
                        "world {} already records seed {}; overriding configured seed {} to prevent terrain seams",
                        dir.display(),
                        level_dat.seed,
                        spec.seed
                    );
                    spec.seed = level_dat.seed;
                }
            } else {
                level_dat.seed = spec.seed;
                level_dat.seed_hash = obfuscate_seed(spec.seed);
            }
        }
        let io = if load_level_dat {
            ChunkIo::spawn(dir.clone(), io_threads.max(1), range)
        } else {
            ChunkIo::spawn_lazy(dir.clone(), io_threads.max(1), range)
        };
        let region_presence = crate::chunkio::RegionPresenceIndex::new(io.region_dir.clone());
        let worldgen_config = generate
            .as_ref()
            .map(|spec| spec.worldgen_config)
            .unwrap_or_default();
        if load_level_dat {
            let is_flat = generate.as_ref().is_some_and(|spec| spec.flat.is_some());
            if !is_flat && generate.is_some() {
                let effective_public_seed = generate.as_ref().map(|spec| spec.seed);
                validate_or_record_worldgen_identity_with_seed(
                    &dir,
                    worldgen_config,
                    effective_public_seed,
                    allow_worldgen_mismatch_from_env(),
                )?;
            }
        }
        let generator = generate.map(crate::chunkgen::ChunkGenerator::spawn);
        // `Level.canHaveWeather` before the world opens (the field is set here and never
        // changes): the folder's dimension key, `dimensions/<ns>/<path>` or the world root.
        let dimension_key = Self::dimension_key_of(&dir);
        let can_have_weather = Self::can_have_weather_of(&dimension_key);
        let ambient_light = crate::dimension::DimensionSpec::for_dimension(&dimension_key).ambient_light;
        Ok(Self {
            dir,
            chunks: ChunkMap::default(),
            pending_tick_keys: FxHashMap::default(),
            loading: FxHashSet::default(),
            view_loads: FxHashSet::default(),
            io,
            region_presence,
            level_dat,
            worldgen_config,
            // `new ThreadedLevelLightEngine(…, hasSkyLight, …)` (ChunkMap).
            has_skylight,
            weather: WeatherData::new(),
            rain_level: 0.0,
            o_rain_level: 0.0,
            thunder_level: 0.0,
            o_thunder_level: 0.0,
            can_have_weather,
            ambient_light,
            collision_border: None,
            autosave_ticks: autosave_period(),
            last_begin_autosave_ns: 0,
            last_begin_queue_ns: 0,
            last_begin_scan_ns: 0,
            last_drain_autosave_ns: 0,
            sweep_saved: 0,
            sweep_max_drain_ns: 0,
            sweep_ticks: 0,
            sweep_done: None,
            light: {
                let mut l = mc_world::light::LevelLightEngine::new(true, has_skylight);
                l.set_track_affected(false);
                l
            },
            force_loaded: FxHashSet::default(),
            saved_forced: FxHashSet::default(),
            force_loaded_mode: FxHashSet::default(),
            journal_restore_pinned: FxHashSet::default(),
            frame_threshold: None,
            frame_jobs: FxHashMap::default(),
            framed_cache: FramedChunkCache::from_env(),
            section_encoder: None,
            bedrock_frame_jobs: FxHashMap::default(),
            bedrock_framed_cache: FramedChunkCache::from_env(),
            bedrock_obfuscator: None,
            io_epoch: 0,
            next_cache_instance: 1,
            spawn_hold: FxHashSet::default(),
            unload_journal: VecDeque::new(),
            dragon_ticket: FxHashSet::default(),
            dragon_center: None,
            portal_tickets: crate::tickets::TimedTickets::portal(),
            ender_pearl_tickets: crate::tickets::TimedTickets::ender_pearl(),
            unload_delay_tickets: crate::tickets::UnloadDelayTickets::default(),
            halo: FxHashSet::default(),
            cold_chunks: crate::cold_chunk::ColdChunkStore::new(),
            pregen_probes: FxHashSet::default(),
            poi_probes: FxHashSet::default(),
            poi_probe_misses: FxHashSet::default(),
            pregen_targets: FxHashSet::default(),
            pregen_generated: FxHashSet::default(),
            pregen_stored: Vec::new(),
            tickets: crate::tickets::TicketLevels::default(),
            random_tick_chunks: Vec::new(),
            random_tick_chunks_dirty: true,
            tickable_epoch: 1,
            housekeeping_age_accum: 0,
            max_unviewed_ticks: 0,
            post_process_pending: std::collections::BTreeSet::new(),
            post_process_ready: [
                std::collections::BTreeSet::new(),
                std::collections::BTreeSet::new(),
                std::collections::BTreeSet::new(),
            ],
            post_process_priority: FxHashMap::default(),
            post_process_ring_requested: FxHashSet::default(),
            post_process_needs_ring: Vec::new(),
            #[cfg(test)]
            last_chunks_len_for_test: 0,
            gen_backlog: VecDeque::new(),
            promoted_pending: VecDeque::new(),
            cold_guard_players: Vec::new(),
            cold_guard_sim_dist: 10,
            cold_sweep_queue: Vec::new(),
            cold_sweep_cooldown: 0,
            cold_sweep_pass_frozen: 0,
            brewing_stands: Vec::new(),
            furnaces: Vec::new(),
            campfires: Vec::new(),
            shulker_boxes: Vec::new(),
            moving_pistons: Vec::new(),
            moving_piston_index: FxHashMap::default(),
            piston_deltas: FxHashMap::default(),
            block_event_queue: VecDeque::new(),
            block_event_set: FxHashSet::default(),
            replaced_block_entities: Vec::new(),
            handling_tick: false,
            spawners: Vec::new(),
            trial_spawners: Vec::new(),
            vaults: Vec::new(),
            creaking_hearts: Vec::new(),
            beehives: Vec::new(),
            beacons: Vec::new(),
            beacons_removed: Vec::new(),
            conduits: Vec::new(),
            daylight_detectors: Vec::new(),
            hoppers: Vec::new(),
            hopper_sleeping: FxHashSet::default(),
            hopper_sleeping_chunks: FxHashMap::default(),
            hopper_ticked_time: FxHashMap::default(),
            crafters: Vec::new(),
            command_blocks: Vec::new(),
            end_gateways: Vec::new(),
            jukeboxes: Vec::new(),
            lecterns: Vec::new(),
            chiseled_bookshelves: Vec::new(),
            brushables: Vec::new(),
            decorated_pots: Vec::new(),
            shelves: Vec::new(),
            potent_sulfurs: Vec::new(),
            torch_toggles: Vec::new(),
            game_event_listeners: FxHashMap::default(),
            sculk_sensors: Vec::new(),
            sculk_shriekers: Vec::new(),
            shrieker_responses: Vec::new(),
            sculk_catalysts: Vec::new(),
            catalyst_hit_scratch: Vec::new(),
            entity_game_event_listeners: FxHashMap::default(),
            warden_vibrations: Vec::new(),
            warden_receives: Vec::new(),
            allay_vibrations: Vec::new(),
            allay_receives: Vec::new(),
            avoid_vibration_sources: Vec::new(),
            entity_chunks: FxHashMap::default(),
            entity_empty: FxHashSet::default(),
            entity_read_attempts: FxHashMap::default(),
            entity_quarantine: FxHashSet::default(),
            terrain_quarantine: FxHashMap::default(),
            saves_in_flight: FxHashMap::default(),
            dimension_key: dimension_key.clone(),
            entity_drop_pending_loads: FxHashMap::default(),
            autosave_due: false,
            no_save: false,
            ephemeral_void: false,
            stamped_footprints: FxHashMap::default(),
            autosave_backlog: VecDeque::new(),
            max_auto_save_chunks_per_tick: AUTOSAVE_CHUNKS_PER_TICK,
            chunk_gc_period_in_ticks: 600,
            autosave_be_backlog: VecDeque::new(),
            sweep_active: false,
            autosave_hold: false,
            level_dat_due: false,
            io_backlog: VecDeque::new(),
            io_entities_backlog: VecDeque::new(),
            entity_loads_this_tick: 0,
            inline_frames_this_tick: 0,
            io_pass: VecDeque::new(),
            load_priority: FxHashMap::default(),
            io_loaded_payloads: FxHashMap::default(),
            io_loaded_queues: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
            io_poi_deferred: [Vec::new(), Vec::new(), Vec::new()],
            io_backlog_poi_deferred: Vec::new(),
            poi_prefetch_queue: Vec::new(),
            precomputed_poi_scans: FxHashMap::default(),
            poi_held_skips: 0,
            installs_total: 0,
            promotions_total: 0,
            persist_level_dat: load_level_dat,
            generator,
            generated_fresh: FxHashSet::default(),
            journal: crate::journal::BlockJournal::default(),
            replay_deltas: beichen_replay::BlockDeltaSink::default(),
            pre_match_modified_chunks: FxHashSet::default(),
            journal_restore_queue: VecDeque::new(),
            recorded_structure_refs: FxHashMap::default(),
            unapplied_structure_refs: FxHashMap::default(),
            installed_ticks: Vec::new(),
            range,
        })
    }

    /// Inert tombstoned world with zero background I/O threads and `no_save = true`,
    /// used when unloading a runtime level so dynamic world cycling leaks no OS threads.
    pub fn tombstone(dir: PathBuf, range: mc_world::chunk::HeightRange, has_skylight: bool) -> Self {
        let dimension_key = Self::dimension_key_of(&dir);
        let io = ChunkIo::noop(dir.clone());
        let region_presence = crate::chunkio::RegionPresenceIndex::new(io.region_dir.clone());
        Self {
            dir,
            chunks: ChunkMap::default(),
            pending_tick_keys: FxHashMap::default(),
            loading: FxHashSet::default(),
            view_loads: FxHashSet::default(),
            io,
            region_presence,
            level_dat: LevelDat::default(),
            worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
            has_skylight,
            weather: WeatherData::new(),
            rain_level: 0.0,
            o_rain_level: 0.0,
            thunder_level: 0.0,
            o_thunder_level: 0.0,
            can_have_weather: false,
            ambient_light: 0.0,
            collision_border: None,
            autosave_ticks: autosave_period(),
            last_begin_autosave_ns: 0,
            last_begin_queue_ns: 0,
            last_begin_scan_ns: 0,
            last_drain_autosave_ns: 0,
            sweep_saved: 0,
            sweep_max_drain_ns: 0,
            sweep_ticks: 0,
            sweep_done: None,
            light: {
                let mut l = mc_world::light::LevelLightEngine::new(true, has_skylight);
                l.set_track_affected(false);
                l
            },
            force_loaded: FxHashSet::default(),
            saved_forced: FxHashSet::default(),
            force_loaded_mode: FxHashSet::default(),
            journal_restore_pinned: FxHashSet::default(),
            frame_threshold: None,
            frame_jobs: FxHashMap::default(),
            framed_cache: FramedChunkCache::from_env(),
            section_encoder: None,
            bedrock_frame_jobs: FxHashMap::default(),
            bedrock_framed_cache: FramedChunkCache::from_env(),
            bedrock_obfuscator: None,
            io_epoch: 0,
            next_cache_instance: 1,
            spawn_hold: FxHashSet::default(),
            unload_journal: VecDeque::new(),
            dragon_ticket: FxHashSet::default(),
            dragon_center: None,
            portal_tickets: crate::tickets::TimedTickets::portal(),
            ender_pearl_tickets: crate::tickets::TimedTickets::ender_pearl(),
            unload_delay_tickets: crate::tickets::UnloadDelayTickets::default(),
            halo: FxHashSet::default(),
            cold_chunks: crate::cold_chunk::ColdChunkStore::new(),
            pregen_probes: FxHashSet::default(),
            poi_probes: FxHashSet::default(),
            poi_probe_misses: FxHashSet::default(),
            pregen_targets: FxHashSet::default(),
            pregen_generated: FxHashSet::default(),
            pregen_stored: Vec::new(),
            tickets: crate::tickets::TicketLevels::default(),
            random_tick_chunks: Vec::new(),
            random_tick_chunks_dirty: true,
            tickable_epoch: 1,
            housekeeping_age_accum: 0,
            max_unviewed_ticks: 0,
            post_process_pending: std::collections::BTreeSet::new(),
            post_process_ready: [
                std::collections::BTreeSet::new(),
                std::collections::BTreeSet::new(),
                std::collections::BTreeSet::new(),
            ],
            post_process_priority: FxHashMap::default(),
            post_process_ring_requested: FxHashSet::default(),
            post_process_needs_ring: Vec::new(),
            #[cfg(test)]
            last_chunks_len_for_test: 0,
            gen_backlog: VecDeque::new(),
            promoted_pending: VecDeque::new(),
            cold_guard_players: Vec::new(),
            cold_guard_sim_dist: 10,
            cold_sweep_queue: Vec::new(),
            cold_sweep_cooldown: 0,
            cold_sweep_pass_frozen: 0,
            brewing_stands: Vec::new(),
            furnaces: Vec::new(),
            campfires: Vec::new(),
            shulker_boxes: Vec::new(),
            moving_pistons: Vec::new(),
            moving_piston_index: FxHashMap::default(),
            piston_deltas: FxHashMap::default(),
            block_event_queue: VecDeque::new(),
            block_event_set: FxHashSet::default(),
            replaced_block_entities: Vec::new(),
            handling_tick: false,
            spawners: Vec::new(),
            trial_spawners: Vec::new(),
            vaults: Vec::new(),
            creaking_hearts: Vec::new(),
            beehives: Vec::new(),
            beacons: Vec::new(),
            beacons_removed: Vec::new(),
            conduits: Vec::new(),
            daylight_detectors: Vec::new(),
            hoppers: Vec::new(),
            hopper_sleeping: FxHashSet::default(),
            hopper_sleeping_chunks: FxHashMap::default(),
            hopper_ticked_time: FxHashMap::default(),
            crafters: Vec::new(),
            command_blocks: Vec::new(),
            end_gateways: Vec::new(),
            jukeboxes: Vec::new(),
            lecterns: Vec::new(),
            chiseled_bookshelves: Vec::new(),
            brushables: Vec::new(),
            decorated_pots: Vec::new(),
            shelves: Vec::new(),
            potent_sulfurs: Vec::new(),
            torch_toggles: Vec::new(),
            game_event_listeners: FxHashMap::default(),
            sculk_sensors: Vec::new(),
            sculk_shriekers: Vec::new(),
            shrieker_responses: Vec::new(),
            sculk_catalysts: Vec::new(),
            catalyst_hit_scratch: Vec::new(),
            entity_game_event_listeners: FxHashMap::default(),
            warden_vibrations: Vec::new(),
            warden_receives: Vec::new(),
            allay_vibrations: Vec::new(),
            allay_receives: Vec::new(),
            avoid_vibration_sources: Vec::new(),
            entity_chunks: FxHashMap::default(),
            entity_empty: FxHashSet::default(),
            entity_read_attempts: FxHashMap::default(),
            entity_quarantine: FxHashSet::default(),
            terrain_quarantine: FxHashMap::default(),
            saves_in_flight: FxHashMap::default(),
            dimension_key: dimension_key.clone(),
            entity_drop_pending_loads: FxHashMap::default(),
            autosave_due: false,
            no_save: true,
            ephemeral_void: true,
            stamped_footprints: FxHashMap::default(),
            autosave_backlog: VecDeque::new(),
            max_auto_save_chunks_per_tick: AUTOSAVE_CHUNKS_PER_TICK,
            chunk_gc_period_in_ticks: 600,
            autosave_be_backlog: VecDeque::new(),
            sweep_active: false,
            autosave_hold: false,
            level_dat_due: false,
            io_backlog: VecDeque::new(),
            io_entities_backlog: VecDeque::new(),
            entity_loads_this_tick: 0,
            inline_frames_this_tick: 0,
            io_pass: VecDeque::new(),
            load_priority: FxHashMap::default(),
            io_loaded_payloads: FxHashMap::default(),
            io_loaded_queues: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
            io_poi_deferred: [Vec::new(), Vec::new(), Vec::new()],
            io_backlog_poi_deferred: Vec::new(),
            poi_prefetch_queue: Vec::new(),
            precomputed_poi_scans: FxHashMap::default(),
            poi_held_skips: 0,
            installs_total: 0,
            promotions_total: 0,
            persist_level_dat: false,
            generator: None,
            generated_fresh: FxHashSet::default(),
            journal: crate::journal::BlockJournal::default(),
            replay_deltas: beichen_replay::BlockDeltaSink::default(),
            pre_match_modified_chunks: FxHashSet::default(),
            journal_restore_queue: VecDeque::new(),
            recorded_structure_refs: FxHashMap::default(),
            unapplied_structure_refs: FxHashMap::default(),
            installed_ticks: Vec::new(),
            range,
        }
    }

    /// Set the play threshold used when prebuilding frames for freshly
    /// loaded chunks (mirrors `ConnHandle::threshold()`: `>= 0` → `Some`).
    pub fn set_frame_threshold(&mut self, threshold: Option<usize>) {
        self.frame_threshold = threshold;
    }

    /// Hold `positions` for an unresolved spawn prepare: they skip the
    /// unload sweep until [`World::clear_spawn_hold`] — which the server calls
    /// after the joiner's own view requested its chunks, not when the
    /// `SpawnPrepare` reply goes out (vanilla's `PLAYER_SPAWN` ticket is still
    /// `keepAlive`-d while `DistanceManager.addPlayer` installs the player's
    /// `PLAYER_SIMULATION`, `PrepareSpawnTask`,
    /// `DistanceManager`).
    ///
    /// This is residency bookkeeping only — it is **not** a simulation
    /// ticket. Vanilla's `SpawnPrepare` needs none: the joining player's
    /// `PLAYER_SIMULATION` ticket covers the spawn area as soon as the player
    /// is added (`DistanceManager.addPlayer`, `DistanceManager`),
    /// and the `PLAYER_LOADING` ticket at the same chunk is `FLAG_LOADING`
    /// only (`TicketType`, `DistanceManager`). The read of
    /// the sim range in [`World::refresh_tickets`] therefore ignores this set,
    /// which is why a held, un-viewed chunk past the simulation distance stays
    /// frozen like any other loaded-but-out-of-range chunk.
    pub fn set_spawn_hold(&mut self, positions: impl IntoIterator<Item = ChunkPos>) {
        self.spawn_hold = positions.into_iter().collect();
    }

    /// Release the spawn-prepare hold (see [`World::set_spawn_hold`]).
    pub fn clear_spawn_hold(&mut self) {
        self.spawn_hold.clear();
    }

    /// Whether a spawn-prepare hold is currently installed.
    #[inline]
    pub fn has_spawn_hold(&self) -> bool {
        !self.spawn_hold.is_empty()
    }

    /// `addTicketWithRadius(TicketType.DRAGON, center, radius)`: every chunk
    /// within Chebyshev `radius` of `center` stays resident (requested now,
    /// skipped by the unload sweep) until [`World::remove_dragon_ticket`].
    /// Idempotent — the fight re-adds it every tick, vanilla-style.
    pub fn add_dragon_ticket(&mut self, center: ChunkPos, radius: i32) {
        if !self.dragon_ticket.is_empty() {
            return;
        }
        self.dragon_center = Some(center);
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let pos = ChunkPos::new(center.x + dx, center.z + dz);
                self.dragon_ticket.insert(pos);
                self.request_load(pos);
            }
        }
    }

    /// `removeTicketWithRadius(TicketType.DRAGON, …)`: the arena chunks age
    /// normally again.
    pub fn remove_dragon_ticket(&mut self) {
        self.dragon_ticket.clear();
        self.dragon_center = None;
    }

    /// The `addTicketWithRadius` centre of the live dragon ticket, if any —
    /// the distance fall-off of `TicketType.DRAGON` is measured from it
    /// ([`crate::tickets`]).
    #[inline]
    pub fn dragon_ticket_center(&self) -> Option<ChunkPos> {
        self.dragon_center
    }

    /// The live dragon ticket's chunk set (`EnderDragonFight`).
    #[inline]
    pub fn dragon_ticket_chunks(&self) -> &FxHashSet<ChunkPos> {
        &self.dragon_ticket
    }

    /// `Entity.placePortalTicket` (`Entity`):
    /// `addTicketWithRadius(TicketType.PORTAL, ChunkPos.containing(pos), 3)`.
    /// Vanilla's `addTicketWithRadius` only registers the ticket — the chunks
    /// it covers are loaded through `ChunkMap.updateChunkScheduling`, which
    /// this port answers with an explicit [`World::request_load`] per chunk
    /// (a ticket-only load would leave the destination cold).
    ///
    /// A re-place on the same chunk only refreshes `ticksLeft`
    /// (`TicketStorage.addTicket` → `resetTicksLeft`, `TicketStorage`).
    pub fn place_portal_ticket(&mut self, center: ChunkPos) {
        if !self.portal_tickets.place(center) {
            // Same `(type, chunk, level)` ticket already live: vanilla only
            // resets `ticksLeft` (`TicketStorage`) and the chunks
            // it covers are already scheduled.
            return;
        }
        let r = crate::tickets::PORTAL_TICKET_RADIUS;
        for dx in -r..=r {
            for dz in -r..=r {
                self.request_load(ChunkPos::new(center.x + dx, center.z + dz));
            }
        }
    }

    /// `ServerPlayer.placeEnderPearlTicket` (`ServerPlayer`):
    /// `addTicketWithRadius(TicketType.ENDER_PEARL, chunk, 2)`.
    pub fn place_ender_pearl_ticket(&mut self, center: ChunkPos) {
        if !self.ender_pearl_tickets.place(center) {
            return;
        }
        let r = crate::tickets::ENDER_PEARL_TICKET_RADIUS;
        for dx in -r..=r {
            for dz in -r..=r {
                self.request_load(ChunkPos::new(center.x + dx, center.z + dz));
            }
        }
    }

    /// Place a Paper `delay-chunk-unloads-by` quit-grace ticket at a departing
    /// player's chunk centre so their simulation radius stays `ENTITY_TICKING`
    /// (and chunks remain resident) for `timeout_ticks` ticks after disconnect.
    /// Does not trigger new chunk loads for already-unloaded chunks.
    pub fn place_unload_delay_ticket(
        &mut self,
        center: ChunkPos,
        simulation_distance: i32,
        timeout_ticks: i32,
    ) {
        if timeout_ticks <= 0 {
            return;
        }
        let level = crate::tickets::player_ticket_level(simulation_distance);
        self.unload_delay_tickets.place(center, level, timeout_ticks);
    }

    /// `TicketStorage.purgeStaleTickets`, run inside
    /// `ServerChunkCache.tick`'s `purge` section (`ServerChunkCache`):
    /// every live timed ticket loses one tick and expires at `ticksLeft < 0`
    /// (`Ticket`).
    pub fn purge_stale_tickets(&mut self) {
        self.portal_tickets.purge();
        self.ender_pearl_tickets.purge();
        self.unload_delay_tickets.purge();
    }

    /// The live `PORTAL` tickets (`TicketType.PORTAL`).
    #[inline]
    pub fn portal_tickets(&self) -> &crate::tickets::TimedTickets {
        &self.portal_tickets
    }

    /// The live `ENDER_PEARL` tickets (`TicketType.ENDER_PEARL`).
    #[inline]
    pub fn ender_pearl_tickets(&self) -> &crate::tickets::TimedTickets {
        &self.ender_pearl_tickets
    }

    /// The live Paper `delay-chunk-unloads-by` quit-grace tickets.
    #[inline]
    pub fn unload_delay_tickets(&self) -> &crate::tickets::UnloadDelayTickets {
        &self.unload_delay_tickets
    }

    /// `ChunkMap.getDistanceManager().inBlockTickingRange` for a chunk a
    /// ticket loads but no player is near: `PORTAL` and `ENDER_PEARL` cover
    /// `FULL − level` chunks around their ticket chunk
    /// (`TicketStorage.addTicketWithRadius`). Used by the unload
    /// sweep so a ticket's chunks stay resident for the ticket's lifetime.
    fn timed_tickets_cover(&self, pos: ChunkPos) -> bool {
        self.portal_tickets.covers(pos)
            || self.ender_pearl_tickets.covers(pos)
            || self.unload_delay_tickets.covers(pos)
    }

    /// The level's simulation ticket snapshot — which chunks are
    /// entity-ticking and block-ticking (`chunk_in_sim_range` is not used per
    /// entity: this is the whole per-tick answer).
    #[inline]
    pub fn tickets(&self) -> &crate::tickets::TicketLevels {
        &self.tickets
    }

    /// `DistanceManager.inEntityTickingRange(chunkPos)` —
    /// `ChunkLevel.isEntityTicking` (`DistanceManager`,
    /// `ChunkLevel`).
    #[inline]
    pub fn is_entity_ticking(&self, pos: ChunkPos) -> bool {
        self.tickets.is_entity_ticking(pos)
    }

    /// `Level.shouldTickBlocksAt` — `DistanceManager.inBlockTickingRange`
    /// (`ServerLevel`, `DistanceManager`).
    #[inline]
    pub fn should_tick_blocks_at(&self, pos: ChunkPos) -> bool {
        self.tickets.is_block_ticking(pos)
    }

    /// The `Level.tickBlockEntities` eligibility test for one block entity: its chunk must be
    /// ticking (`ChunkLevel.FullChunkStatus.ENTITY_TICKING`, `ChunkLevel`) and inside
    /// block-ticking range (`Level`, `ServerLevel`). An installed but
    /// unpromoted (`Decorated`/ring) chunk fails the first test; a ticking chunk whose simulation
    /// ticket moved away fails the second.
    #[inline]
    pub fn should_tick_block_entity_at(&self, pos: BlockPos) -> bool {
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        self.is_ticking(cp) && self.should_tick_blocks_at(cp)
    }

    /// Recompute the simulation ticket snapshot from the level's ticket
    /// sources and the players standing in it.
    ///
    /// Called once per level per tick, before anything reads
    /// [`World::is_entity_ticking`]. The work is a fingerprint pass when
    /// nothing changed (no allocation, no map rebuild), so the cost is the
    /// same shape as vanilla's `ChunkTracker.runAllUpdates` early-out.
    ///
    /// `spawn_hold` deliberately does not feed this: it is the port's
    /// bookkeeping for an in-flight `SpawnPrepare`, which in vanilla needs no
    /// ticket at all (the joining player's own `PLAYER_SIMULATION` ticket
    /// already covers the spawn area, and `PLAYER_LOADING` at the same chunk is
    /// `FLAG_LOADING` only — `TicketType`, `DistanceManager`).
    pub fn refresh_tickets(
        &mut self,
        players: impl Iterator<Item = ChunkPos>,
        simulation_distance: i32,
    ) {
        self.cold_guard_players.clear();
        self.cold_guard_players.extend(players);
        self.cold_guard_players.sort_unstable_by_key(|p| (p.x, p.z));
        self.cold_guard_sim_dist = simulation_distance;
        let prev_gen = self.tickets.generation();
        let src = crate::tickets::TicketSources {
            forced: &self.force_loaded,
            plugin: &self.force_loaded_mode,
            dragon: &self.dragon_ticket,
            dragon_center: self.dragon_center,
            portal: &self.portal_tickets,
            ender_pearl: &self.ender_pearl_tickets,
            unload_delay: &self.unload_delay_tickets,
        };
        self.tickets
            .refresh(&src, self.cold_guard_players.iter().copied(), simulation_distance);
        if self.tickets.generation() != prev_gen {
            self.invalidate_ticking_chunks();
        }
        // A `/forceload`ed chunk holds a FORCED simulation ticket at its own
        // chunk (level 31), so it is never ring support: a neighbour's
        // `request_missing_ring` (or a POI probe) can mark it halo while a
        // multi-chunk `/forceload add` is still loading its rectangle, and
        // the blocking load then short-circuits on residency without ever
        // claiming it — the chunk stays installed but unpromoted forever.
        // Re-claim any forced chunk still marked halo, exactly as a view
        // request would (`request_visible_with_priority`): unmarking a
        // decorated chunk re-checks its promotion readiness, and a Full
        // halo chunk enters `promoted_pending` for `finish_promotions`.
        if !self.halo.is_empty() && !self.force_loaded.is_empty() {
            let claimed: Vec<ChunkPos> = self
                .force_loaded
                .iter()
                .copied()
                .filter(|cp| self.halo.contains(cp))
                .collect();
            for pos in claimed {
                self.request_visible_with_priority(pos, crate::chunkio::LoadPriority::High);
            }
        }
        // Proactive thaw barrier (EM3): ensure every chunk within Chebyshev
        // `sd + 2` of any player, or covered by any residency/simulation ticket,
        // is hot in `self.chunks` before `&self` physics/mob/random-tick readers run.
        if !self.cold_chunks.is_empty() {
            let thaw_r = simulation_distance.max(0) + 2;
            let to_thaw: Vec<ChunkPos> = self
                .cold_chunks
                .positions()
                .filter(|&pos| {
                    self.tickets.holds(pos)
                        || self.force_loaded.contains(&pos)
                        || self.force_loaded_mode.contains(&pos)
                        || self.spawn_hold.contains(&pos)
                        || self.dragon_ticket.contains(&pos)
                        || self.timed_tickets_cover(pos)
                        || is_near_sorted_players(&self.cold_guard_players, pos, thaw_r)
                })
                .collect();
            for pos in to_thaw {
                self.thaw_cold_chunk(pos);
            }
        }
    }

    #[inline]
    fn invalidate_ticking_chunks(&mut self) {
        self.random_tick_chunks_dirty = true;
        self.tickable_epoch = self.tickable_epoch.wrapping_add(1);
    }

    /// Queue a chunk load if neither resident nor already in-flight. The
    /// chunk's entity payload is queued with it
    /// (`PersistentEntitySectionManager.updateChunkStatus` →
    /// `ensureChunkQueuedForLoad`, which fires as soon as a chunk becomes
    /// visible); known-empty chunks skip the entity read
    /// (`EntityStorage.emptyChunks`).
    /// Mark `pos` as ring support (`halo`) and set `LoadedChunk::in_halo` if resident.
    #[inline]
    fn mark_halo(&mut self, pos: ChunkPos) {
        if self.halo.insert(pos) {
            self.invalidate_ticking_chunks();
        }
        if let Some(lc) = self.chunks.get_mut(&pos) {
            lc.in_halo = true;
        } else if let Some(cold) = self.cold_chunks.get_mut(pos) {
            cold.in_halo = true;
        }
        if self.post_process_pending.contains(&pos) && !self.pregen_generated.contains(&pos) {
            self.remove_from_post_process_ready(pos);
        }
    }

    /// Clear ring-support (`halo`) tracking for `pos` and clear `LoadedChunk::in_halo`.
    #[inline]
    fn unmark_halo(&mut self, pos: ChunkPos) -> bool {
        let was_halo = self.halo.remove(&pos);
        if was_halo {
            self.invalidate_ticking_chunks();
            if let Some(lc) = self.chunks.get_mut(&pos) {
                lc.in_halo = false;
            } else if let Some(cold) = self.cold_chunks.get_mut(pos) {
                cold.in_halo = false;
            }
            if self.post_process_pending.contains(&pos) {
                self.check_post_process_readiness(pos);
            }
        }
        was_halo
    }

    pub fn request_load(&mut self, pos: ChunkPos) {
        self.request_load_with_priority(pos, crate::chunkio::LoadPriority::High);
    }

    /// Explicit load request at a specific [`crate::chunkio::LoadPriority`] tier.
    pub fn request_load_with_priority(&mut self, pos: ChunkPos, priority: crate::chunkio::LoadPriority) {
        self.view_loads.remove(&pos);
        self.request_visible_with_priority(pos, priority);
    }

    /// Unlike an explicit load, this claim expires with the last viewer.
    pub fn request_view_load(&mut self, pos: ChunkPos) {
        self.request_view_load_with_priority(pos, crate::chunkio::LoadPriority::High);
    }

    /// View-owned load request with explicit [`crate::chunkio::LoadPriority`].
    pub fn request_view_load_with_priority(&mut self, pos: ChunkPos, priority: crate::chunkio::LoadPriority) {
        let new_request = self.generator.is_some() && !self.loading.contains(&pos);
        self.request_visible_with_priority(pos, priority);
        if new_request && self.loading.contains(&pos) {
            self.view_loads.insert(pos);
        }
    }

    /// Drain chunk positions newly queued for loading so the host can start
    /// `PoiManager::request_chunk` immediately alongside terrain disk reads.
    #[inline]
    pub fn drain_poi_prefetch(&mut self) -> std::vec::Drain<'_, ChunkPos> {
        self.poi_prefetch_queue.drain(..)
    }

    /// Promote an in-flight, backlogged, or post-process-pending chunk load to a
    /// higher priority tier in O(1) / O(log R). Used when a fast-moving player or
    /// spectator moves within `r <= 2` of a chunk that was originally queued at `r = vd` (`Low`).
    pub fn boost_load_priority(&mut self, pos: ChunkPos, priority: crate::chunkio::LoadPriority) {
        if self.post_process_pending.contains(&pos) {
            self.boost_post_process_priority(pos, priority);
        }
        if self.load_priority.get(&pos).is_some_and(|&existing| existing <= priority) {
            return;
        }
        if let Some((_, cur_prio)) = self.io_loaded_payloads.get_mut(&pos) {
            if priority < *cur_prio {
                *cur_prio = priority;
                self.load_priority.insert(pos, priority);
                self.io_loaded_queues[priority.as_index()].push_back(pos);
            }
            return;
        }
        if self.loading.contains(&pos) {
            self.load_priority.insert(pos, priority);
            self.io.boost_load(pos, priority);
        }
    }

    fn request_visible_with_priority(&mut self, pos: ChunkPos, priority: crate::chunkio::LoadPriority) {
        // Upgrade an in-flight pregen probe to a real view load. Otherwise a
        // stored reply is consumed without installation, or newly generated
        // terrain becomes halo-only and the viewer gets no ready notification.
        // Keep the walk's claim: it will settle through the resident path.
        if !self.pregen_probes.is_empty() && self.pregen_probes.remove(&pos) {
            self.poi_prefetch_queue.push(pos);
        }
        // A view, ticket or spawn-area request makes the chunk ticking, not
        // ring support (see [`World::halo`]).
        if self.post_process_pending.contains(&pos) {
            self.boost_post_process_priority(pos, priority);
        }
        let was_halo = self.unmark_halo(pos);
        if self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
        }
        // A chunk installed as ring support at `Full` status never took the
        // ticking half (no packet body, no frame, block entities not
        // registered, entity payload held back). Keep it non-ticking
        // (`ChunkStatus::Promoting`) until `finish_promotions` commits its
        // ticking half. (A decorated halo chunk takes it when its replay
        // promotes it.)
        if was_halo
            && let Some(lc) = self.chunks.get_mut(&pos)
            && lc.status == ChunkStatus::Full
        {
            lc.status = ChunkStatus::Promoting;
            self.invalidate_ticking_chunks();
            self.promoted_pending.push_back(pos);
        }
        self.load_chunk_with_priority(pos, priority);
    }

    /// `PoiManager.ensureLoadedAndValid`'s `reader.getChunk(x, z, ChunkStatus.EMPTY)` (`PoiManager`):
    /// load `pos` if it is stored, without generating it and without making it ticking. A stored chunk installs as
    /// ring support ([`World::halo`]) and its POI consistency pass rebuilds the missing records; a chunk that is not
    /// stored installs nothing. A chunk that is resident or already loading is left alone. The caller tells the
    /// outcomes apart with [`Self::chunk`] and [`Self::is_loading`].
    pub fn request_stored_load(&mut self, pos: ChunkPos) {
        if self.terrain_quarantine.contains_key(&pos) {
            // Quarantined terrain has no blocks to rebuild POI from, and a
            // probe must not resurrect loading/POI side effects for it.
            return;
        }
        if self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
            return;
        }
        // A chunk whose probe already missed is not stored: asking again would only repeat the region read.
        if self.chunks.contains_key(&pos) || self.poi_probe_misses.contains(&pos) || !self.loading.insert(pos) {
            return;
        }
        self.poi_probes.insert(pos);
        self.mark_halo(pos);
        self.load_priority.insert(pos, crate::chunkio::LoadPriority::Low);
        self.poi_prefetch_queue.push(pos);
        self.io.load_with_priority(pos, self.has_sky_light(), crate::chunkio::LoadPriority::Low);
    }

    /// Whether a load or generation for `pos` is still in flight.
    pub fn is_loading(&self, pos: ChunkPos) -> bool {
        self.loading.contains(&pos)
    }

    /// Restart the unload grace of a resident chunk (the unload sweep evicts one unviewed for more than 200 ticks, and
    /// eviction drops its POI readiness): a POI gate waiting on the rest of its square holds the chunks that landed.
    pub fn hold_unviewed(&mut self, pos: ChunkPos) {
        if let Some(lc) = self.chunks.get_mut(&pos) {
            lc.unviewed_ticks = 0;
        } else if let Some(cold) = self.cold_chunks.get_mut(pos) {
            cold.unviewed_ticks = 0;
        }
    }

    /// Queue the chunk load and its entity read without making the chunk
    /// ticking (the ring request of [`World::take_post_process_ready`]).
    fn load_chunk_with_priority(&mut self, pos: ChunkPos, priority: crate::chunkio::LoadPriority) {
        // A real request (view, ticket, ring support) upgrades an in-flight
        // POI-gate or `/pregen` probe to a normal load, so a stored chunk
        // installs instead of being swallowed by `pregen_stored` and a miss
        // generates without re-marking a viewer's chunk as halo.
        self.poi_probes.remove(&pos);
        self.pregen_probes.remove(&pos);
        if self.terrain_quarantine.contains_key(&pos) {
            if self.chunks.contains_key(&pos)
                || self.cold_chunks.contains(pos)
                || self.loading.contains(&pos)
            {
                if self.loading.contains(&pos) {
                    self.boost_load_priority(pos, priority);
                }
                // Fail closed while the stand-in is resident: never
                // generate over the unreadable stored entry (repair +
                // `clear_terrain_quarantine` first).
                return;
            }
            // The stand-in was evicted: a revisit re-reads the stored
            // entry instead of leaving the position void. The worker
            // invalidates its cached region handle and re-opens the
            // file, so an in-place repair is seen; a still-damaged entry
            // answers with a typed failure that re-quarantines and
            // re-installs the stand-in. Terrain first, entities after
            // (the worker answers in channel order, so a repaired entry
            // is unquarantined before its entity read is served).
            self.forget_entities(pos);
            self.loading.insert(pos);
            self.load_priority.insert(pos, crate::chunkio::LoadPriority::High);
            self.poi_prefetch_queue.push(pos);
            self.io.load_with_priority(pos, self.has_sky_light(), crate::chunkio::LoadPriority::High);
            self.request_entities(pos);
            return;
        }
        self.request_entities(pos);
        if self.chunks.contains_key(&pos) || self.cold_chunks.contains(pos) {
            return;
        }
        if !self.loading.insert(pos) {
            self.boost_load_priority(pos, priority);
            return;
        }
        self.load_priority.insert(pos, priority);
        self.poi_prefetch_queue.push(pos);
        if self.ephemeral_void {
            // Ephemeral CoW void worlds synthesize clean empty void chunks without touching
            // on-disk region files (ignoring any stale `.mca` chunks left over from earlier runs).
            self.enqueue_io_resp(IoResp::Loaded {
                sky_top: None,
                pos,
                chunk: None,
                error: None,
            });
            return;
        }
        if let Some(generator) = &self.generator
            && self.region_presence.is_definitely_absent(pos)
        {
            if self.pregen_targets.contains(&pos) {
                generator.request_pregen(pos);
            } else {
                generator.request(pos);
            }
            self.generated_fresh.insert(pos);
            return;
        }
        self.io.load_with_priority(pos, self.has_sky_light(), priority);
    }

    /// Queue a `/pregen` pregeneration probe for `pos` (no entity read, no ticking, no ticket): a stored chunk is
    /// reported by [`Self::take_pregen_stored`] and never installed, a missing one goes through the generator like
    /// any fresh chunk. `fast` (empty-server mode) queues that generation on the pregeneration dispatch. Returns
    /// `false` (nothing queued) when the chunk is resident or its load is already in flight.
    pub fn pregen_probe(&mut self, pos: ChunkPos, fast: bool) -> bool {
        self.probe_for_batch(pos, fast, None)
    }

    /// Empty-server walks can enqueue all known misses with one lock and
    /// wakeup. Disk probes and occupied-server requests keep FIFO priority.
    pub fn pregen_batch(&mut self, positions: &[ChunkPos], fast: bool) {
        let mut misses = Vec::new();
        for &pos in positions {
            self.probe_for_batch(pos, fast, Some(&mut misses));
        }
        if !misses.is_empty() && let Some(generator) = &self.generator {
            generator.request_pregen_tile(&misses);
        }
    }

    fn probe_for_batch(&mut self, pos: ChunkPos, fast: bool, misses: Option<&mut Vec<ChunkPos>>) -> bool {
        self.view_loads.remove(&pos);
        if self.terrain_quarantine.contains_key(&pos) {
            // Quarantined: generation would overwrite the unreadable entry.
            // Report nothing queued; the walk treats the position as
            // settled/skipped via `terrain_quarantined`.
            return false;
        }
        // The walk asked for this chunk: it is owed the post-processing
        // replay and its own 3×3 ring (see [`World::pregen_generated`]),
        // whether it is resident already, loading or a fresh miss. Keep a
        // resident halo chunk in ring support instead of promoting it to
        // ticking/framing with zero viewers (`advance` saves once `Full`).
        self.pregen_keep(pos, fast);
        if self.chunks.contains_key(&pos) || !self.loading.insert(pos) {
            return false;
        }
        self.pregen_probes.insert(pos);
        if let Some(generator) = &self.generator
            && self.region_presence.is_definitely_absent(pos)
        {
            if self.pregen_targets.contains(&pos) {
                if let Some(misses) = misses {
                    misses.push(pos);
                } else {
                    generator.request_pregen(pos);
                }
            } else {
                generator.request(pos);
            }
            self.generated_fresh.insert(pos);
            return true;
        }
        self.load_priority.insert(pos, crate::chunkio::LoadPriority::Low);
        self.io.load_with_priority(pos, false, crate::chunkio::LoadPriority::Low);
        true
    }

    /// `/pregen` claims `pos` for its walk until the walk settles it: the chunk is owed its post-processing replay and
    /// its 3×3 ring ([`World::pregen_generated`]), and in empty-server mode its generation and ring go through the
    /// dispatch ([`World::pregen_targets`]). It is also kept resident: the unload sweep evicts a chunk unviewed for
    /// more than 200 ticks, and eviction drops this claim (`take_post_process_ready` then never replays the chunk).
    /// [`Self::pregen_probe`] claims on the request, and `pregen_cmds::advance` re-claims every resident in-flight
    /// chunk each tick, so a claim that a later eviction or request drops is restored while the walk still waits.
    pub fn pregen_keep(&mut self, pos: ChunkPos, fast: bool) {
        if self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
        }
        if let Some(lc) = self.chunks.get_mut(&pos) {
            lc.unviewed_ticks = 0;
        }
        self.pregen_generated.insert(pos);
        if fast {
            self.pregen_targets.insert(pos);
        }
        if self.post_process_pending.contains(&pos) {
            self.check_post_process_readiness(pos);
        }
    }

    /// The chunks whose pregeneration probe found them stored since the last call (see [`Self::pregen_probe`]).
    pub fn take_pregen_stored(&mut self) -> Vec<ChunkPos> {
        let stored = std::mem::take(&mut self.pregen_stored);
        for pos in &stored {
            self.pregen_generated.remove(pos);
            self.pregen_targets.remove(pos);
        }
        stored
    }

    /// Queued chunk saves (`Save` / `SaveOwned`) not yet written by storage workers.
    pub fn pending_chunk_saves(&self) -> usize {
        self.io.pending_saves()
    }

    /// Measure pregeneration coverage across the square block area
    /// `[center_x - radius, center_x + radius)` × `[center_z - radius, center_z + radius)`
    /// without loading or generating any chunks.
    ///
    /// Uses resident chunks + [`crate::chunkio::RegionPresenceIndex`] (4 KiB `.mca`
    /// region headers cached per region file), so checking a 7000×7000 square scans
    /// only ~196 region headers in a few milliseconds. `radius_blocks` is clamped to
    /// `1..=30_000`.
    pub fn pregen_coverage(
        &mut self,
        center_x: i32,
        center_z: i32,
        radius_blocks: i32,
    ) -> PregenCoverage {
        let radius = radius_blocks.clamp(1, 30_000);
        let min_cx = center_x.saturating_sub(radius).div_euclid(16);
        let max_cx = center_x.saturating_add(radius - 1).div_euclid(16);
        let min_cz = center_z.saturating_sub(radius).div_euclid(16);
        let max_cz = center_z.saturating_add(radius - 1).div_euclid(16);
        let mut total_chunks = 0u64;
        let mut present_chunks = 0u64;
        for cx in min_cx..=max_cx {
            for cz in min_cz..=max_cz {
                total_chunks += 1;
                let pos = ChunkPos::new(cx, cz);
                if self.is_loaded(pos) || !self.region_presence.is_definitely_absent(pos) {
                    present_chunks += 1;
                }
            }
        }
        PregenCoverage {
            total_chunks,
            present_chunks,
            complete: total_chunks > 0 && present_chunks == total_chunks,
        }
    }

    /// Upper-bound count of chunks currently pinned against eviction by force-loads,
    /// join spawn holds, or dragon tickets (O(1) lookup for pregen backpressure).
    pub fn pinned_chunks_approx(&self) -> usize {
        self.force_loaded.len()
            + self.force_loaded_mode.len()
            + self.spawn_hold.len()
            + self.dragon_ticket.len()
    }

    fn note_save_queued(&mut self, pos: ChunkPos) {
        *self.saves_in_flight.entry(pos).or_default() += 1;
    }

    fn note_save_completed(&mut self, pos: ChunkPos) {
        match self.saves_in_flight.get_mut(&pos) {
            Some(1) | Some(0) => {
                self.saves_in_flight.remove(&pos);
            }
            Some(n) => *n -= 1,
            None => {}
        }
    }

    /// Whether a save queued by this world for `pos` has not completed yet.
    pub fn save_in_flight(&self, pos: ChunkPos) -> bool {
        self.saves_in_flight.contains_key(&pos)
    }

    /// Queue the save of resident chunk `pos`, clean or not, and mark it clean (`queue_save`). Pregeneration uses
    /// this to write every chunk it generated: a chunk that was never modified after generation is not dirty, so
    /// the unload sweep would not write it. Returns `false` when the chunk is not resident.
    pub fn save_chunk(&mut self, pos: ChunkPos, ticks: &WorldTicks) -> bool {
        if self.terrain_quarantine.contains_key(&pos) {
            tracing::warn!("chunk {pos:?} not saved: terrain entry is quarantined (unreadable)");
            return false;
        }
        if self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
        }
        let Some(lc) = self.chunks.get_mut(&pos) else { return false };
        if queue_save(&self.io, &mut self.region_presence, &mut lc.chunk, ticks) {
            self.note_save_queued(pos);
        }
        self.generated_fresh.remove(&pos);
        true
    }

    /// `ServerLevel.getBiome(pos)` (`LocationPredicate` reads it):
    /// the `minecraft:worldgen/biome` synced id from the loaded chunk's 16×16×16
    /// biome palette (MC 26.4 block-resolution biomes). `None` when the chunk is
    /// unloaded or `pos.y` is outside the level's vertical bounds.
    pub fn biome_at(&self, pos: BlockPos) -> Option<u16> {
        let loaded = self.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))?;
        let chunk = &loaded.chunk;
        let idx = chunk.section_index(pos.y)?;
        let Some(section) = chunk.sections.get(idx)?.as_ref() else {
            return Some(mc_world::biome_plains());
        };
        Some(section.biomes.get(
            (pos.x & 15) as usize,
            (pos.y & 15) as usize,
            (pos.z & 15) as usize,
        ))
    }

    /// Set the biome at one block position inside a loaded chunk (MC 26.4
    /// block-accurate 16×16×16 biome storage). Returns `false` when the chunk or
    /// Y coordinate is outside the loaded level.
    pub fn set_biome(&mut self, pos: BlockPos, biome: u16) -> bool {
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        if self.cold_chunks.contains(cp) {
            self.thaw_cold_chunk(cp);
        }
        let Some(lc) = self.chunks.get_mut(&cp) else { return false };
        let chunk = &mut lc.chunk;
        let Some(idx) = chunk.section_index(pos.y) else { return false };
        let (bx, by, bz) = (
            (pos.x & 15) as usize,
            (pos.y & 15) as usize,
            (pos.z & 15) as usize,
        );
        if chunk
            .section(idx)
            .is_some_and(|s| s.biomes.get(bx, by, bz) == biome)
        {
            return true;
        }
        let section = chunk.ensure_section_mut(idx);
        section.biomes.set(bx, by, bz, biome);
        // `chunk.markUnsaved()` (`FillBiomeCommand`).
        chunk.set_dirty(true);
        chunk.invalidate_cache();
        true
    }

    /// Set an entire 4×4×4 quart biome cell (`qx, qy, qz` in quart coordinates,
    /// covering block coordinates `(qx<<2..+4, qy<<2..+4, qz<<2..+4)`). Preserves
    /// quart-granular callers such as the frozen WIT `set_biomes` host API.
    pub fn set_biome_quart(&mut self, qx: i32, qy: i32, qz: i32, biome: u16) -> bool {
        let cp = ChunkPos::new(qx >> 2, qz >> 2);
        let Some(lc) = self.chunks.get_mut(&cp) else { return false };
        let chunk = &mut lc.chunk;
        let Some(idx) = chunk.section_index(qy << 2) else { return false };
        let x0 = ((qx & 3) * 4) as usize;
        let y0 = ((qy & 3) * 4) as usize;
        let z0 = ((qz & 3) * 4) as usize;
        if let Some(sec) = chunk.section(idx) {
            if sec.biomes.single_value() == Some(biome) {
                return true;
            }
        }
        let section = chunk.ensure_section_mut(idx);
        let mut changed = false;
        for dy in 0..4usize {
            for dz in 0..4usize {
                for dx in 0..4usize {
                    if section.biomes.get(x0 + dx, y0 + dy, z0 + dz) != biome {
                        section.biomes.set(x0 + dx, y0 + dy, z0 + dz, biome);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            chunk.set_dirty(true);
            chunk.invalidate_cache();
        }
        true
    }

    /// The biome container payload of one chunk for
    /// `ClientboundChunksBiomesPacket` (`ClientboundChunksBiomesPacket.
    /// ChunkBiomeData.extractChunkData`): every section's biome palette in
    /// order, already network-encoded. Absent sections serialize as single-value
    /// plains so the client always receives one container per dimension section.
    pub fn biome_payload(&self, pos: ChunkPos) -> Option<Vec<u8>> {
        let lc = self.chunks.get(&pos)?;
        let empty = mc_world::PalettedContainer::new(
            mc_world::ContainerKind::Biomes,
            mc_world::biome_plains(),
        );
        let mut out = Vec::new();
        for section in lc.chunk.sections.iter() {
            match section {
                Some(section) => section.biomes.write_network(&mut out, |v| v as i32),
                None => empty.write_network(&mut out, |v| v as i32),
            }
        }
        Some(out)
    }

    /// `ChunkGenerator.getStructureGeneratingAt`'s reference test (`ChunkGenerator`)
    /// for `structure`'s start in chunk `pos`: true once a map was handed that start, by this
    /// process or by a save of the chunk's file. A resident chunk answers from its record.
    pub fn structure_referenced(&self, pos: ChunkPos, structure: &str) -> bool {
        if self
            .recorded_structure_refs
            .get(&pos)
            .is_some_and(|ids| ids.iter().any(|id| id == structure))
        {
            return true;
        }
        match self.chunks.get(&pos) {
            Some(loaded) => loaded.chunk.structure_references(structure) > 0,
            None => self.stored_structure_references(pos, structure) > 0,
        }
    }

    /// The references in chunk `pos`'s file for `structure` (`StructureCheck.tryLoadFromStorage`
    /// reads the same `structures.starts.<id>.references`, `StructureCheck`). A chunk
    /// with no file has none; an unreadable file is logged and counts as none.
    fn stored_structure_references(&self, pos: ChunkPos, structure: &str) -> i32 {
        let mut store = match mc_world::ChunkStore::open(&self.dir, self.range) {
            Ok(store) => store,
            Err(e) => {
                tracing::warn!("structure references {pos:?}: open region store: {e}");
                return 0;
            }
        };
        match store.load(pos) {
            Ok(Some(chunk)) => chunk.structure_references(structure),
            Ok(None) => 0,
            Err(e) => {
                tracing::warn!("structure references {pos:?}: read chunk: {e}");
                0
            }
        }
    }

    /// Snapshot the session's recorded structure references plus the world's region
    /// store coordinates (`dir`, `range`) so a background explorer-map worker can check
    /// `structure_referenced` off the tick thread without blocking gameplay.
    pub fn structure_ref_snapshot(
        &self,
    ) -> (
        FxHashMap<ChunkPos, Vec<String>>,
        std::path::PathBuf,
        mc_world::chunk::HeightRange,
    ) {
        (self.recorded_structure_refs.clone(), self.dir.clone(), self.range)
    }

    /// `StructureManager.addReference` (`StructureManager`): one more map was handed
    /// the start of `structure` in chunk `pos`. A resident chunk records it at once (and is marked
    /// unsaved); otherwise the chunk is requested and the reference is applied when it installs.
    pub fn add_structure_reference(&mut self, pos: ChunkPos, structure: &str) {
        self.recorded_structure_refs.entry(pos).or_default().push(structure.to_string());
        match self.chunks.get_mut(&pos) {
            Some(loaded) => loaded.chunk.add_structure_reference(structure),
            None => {
                self.unapplied_structure_refs.entry(pos).or_default().push(structure.to_string());
                self.request_load(pos);
            }
        }
    }

    /// `PersistentEntitySectionManager.ensureChunkQueuedForLoad` →
    /// `requestChunkLoad`: queue one chunk's entity read unless
    /// this session already read it (in flight or LOADED).
    ///
    /// The `entity_empty` hint deliberately does **not** short-circuit here.
    /// Vanilla keeps `emptyChunks` (the *stored file* state, used to skip an
    /// empty write) apart from `chunkLoadStatuses` (this session's load
    /// state): an eviction removes the status entry
    /// (`processChunkUnload`), so the next load sees FRESH and
    /// re-reads. Letting the hint stand in for the status leaves a re-loaded
    /// chunk looking LOADED with no file ever read, and the host's
    /// `storeChunkSections` then defers the eviction for ever — the
    /// "entity store still deferred after 600 retries" warning.
    pub fn request_entities(&mut self, pos: ChunkPos) {
        if self.entity_chunks.contains_key(&pos) {
            return;
        }
        if self.ephemeral_void {
            self.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
            return;
        }
        self.entity_chunks.insert(pos, EntityChunkState::Pending);
        self.io.load_entities(pos);
    }

    /// Number of entity reads still in flight (`ChunkLoadStatus.PENDING`) —
    /// the shutdown path waits for these so no chunk is stored unstored
    /// (`PersistentEntitySectionManager.saveAll`'s loop).
    pub fn entity_loads_pending(&self) -> usize {
        self.entity_chunks
            .values()
            .filter(|s| matches!(s, EntityChunkState::Pending))
            .count()
    }

    /// True when the chunk's stored entities have been read into memory
    /// (`ChunkLoadStatus.LOADED`) — a save of this chunk may therefore
    /// replace the stored entry (`storeChunkSections` writes the empty
    /// marker instead of overwriting a file it never read).
    ///
    /// Only a LOADED slot answers true. `entity_empty` is the `emptyChunks`
    /// *write* hint (`EntityStorage.storeEntities`) and says nothing about
    /// whether this session read the file, so it must not stand in for a
    /// `ChunkLoadStatus` — doing so was what turned a re-loaded chunk into a
    /// permanently deferred store (`request_entities` now always re-reads
    /// after an eviction, see its doc).
    pub fn entities_loaded(&self, pos: ChunkPos) -> bool {
        matches!(self.entity_chunks.get(&pos), Some(EntityChunkState::Loaded(_)))
    }

    /// Take the decoded payload for `pos` (the host instantiates it).
    /// `None` when the read is still in flight or the payload was already
    /// taken.
    pub fn take_entities(&mut self, pos: ChunkPos) -> Option<Vec<mc_nbt::Compound>> {
        let slot = self.entity_chunks.get_mut(&pos)?;
        match slot {
            EntityChunkState::Loaded(payload) => Some(std::mem::take(payload)),
            EntityChunkState::Pending => None,
        }
    }

    /// Drop the entity IO bookkeeping for an unloaded chunk (vanilla
    /// `processChunkUnload` removes the `chunkLoadStatuses` entry, so the
    /// next load re-reads the freshly written file).
    ///
    /// A `Pending` (read in flight) entry survives: the deferred unload store
    /// needs `entities_loaded` to stay false until the read lands
    /// (`save_entity_chunk` must not overwrite a file it has not read while
    /// the deferred retry loop runs), and dropping it would let the next
    /// `request_entities` issue a second read for the same file — the first
    /// response then re-instantiates UUIDs the first incarnation still holds
    /// live (`addEntityUuid` duplicate drops).
    pub fn forget_entities(&mut self, pos: ChunkPos) {
        if matches!(self.entity_chunks.get(&pos), Some(EntityChunkState::Pending)) {
            return;
        }
        self.entity_chunks.remove(&pos);
    }

    /// Queue one entity-chunk write; `tag: None` clears the stored entry
    /// (vanilla `IOWorker.STORE_EMPTY`). The encode runs on the worker.
    pub fn save_entities(&self, pos: ChunkPos, tag: Option<mc_nbt::Compound>) {
        if self.ephemeral_void {
            return;
        }
        if self.entity_quarantine.contains(&pos) || self.terrain_quarantine.contains_key(&pos) {
            if tag.is_some() {
                tracing::warn!("entity chunk {pos:?} not stored: its stored entries are unreadable (quarantined)");
            }
            return;
        }
        self.io.save_entities(pos, tag);
    }

    /// Purge any saved on-disk entities for `pos` and suppress any in-flight
    /// entity read so snapshot resets (`restore_snapshot`) never resurrect
    /// stale entities from `entities/r.X.Z.mca` when the chunk is revisited.
    pub fn purge_entity_chunk(&mut self, pos: ChunkPos) {
        if matches!(self.entity_chunks.get(&pos), Some(EntityChunkState::Pending)) {
            *self.entity_drop_pending_loads.entry(pos).or_insert(0) += 1;
        }
        self.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
        self.entity_read_attempts.remove(&pos);
        self.entity_quarantine.remove(&pos);
        self.save_entities(pos, None);
        self.mark_entities_empty(pos);
    }

    /// Whether `pos`'s stored entity entry failed every read this session (see `entity_quarantine`).
    pub fn entity_read_quarantined(&self, pos: ChunkPos) -> bool {
        self.entity_quarantine.contains(&pos)
    }

    /// Whether `pos`'s stored terrain entry is unreadable and quarantined
    /// this session: generation and every save path (terrain and
    /// entities) refuse the position until [`Self::clear_terrain_quarantine`].
    /// This is the query pregen walks, snapshot restores and diagnostics
    /// use to treat the chunk as settled-but-unavailable instead of
    /// missing.
    pub fn terrain_quarantined(&self, pos: ChunkPos) -> bool {
        self.terrain_quarantine.contains_key(&pos)
    }

    /// The diagnostic record for a quarantined terrain chunk (dimension,
    /// coordinates, category, detail, region file, detection time), or
    /// `None` when the position is not quarantined.
    pub fn terrain_quarantine_record(&self, pos: ChunkPos) -> Option<&TerrainQuarantineRecord> {
        self.terrain_quarantine.get(&pos)
    }

    /// Every terrain-quarantined position this session, in position order.
    pub fn terrain_quarantined_positions(&self) -> Vec<ChunkPos> {
        let mut positions: Vec<ChunkPos> = self.terrain_quarantine.keys().copied().collect();
        positions.sort_by_key(|p| (p.x, p.z));
        positions
    }

    /// Revalidate a position after an in-place repair. A resident
    /// quarantined stand-in is dropped (never promoted to saveable
    /// terrain) so the repaired slot can load in its place; a resident
    /// real chunk is left alone and the call fails. Read the repaired
    /// slot before its entity payload on the same worker — the worker
    /// invalidates its cached region handle for the re-read, so a
    /// repair that rewrote the region layout is seen fresh.
    pub fn clear_terrain_quarantine(&mut self, pos: ChunkPos) -> bool {
        if !self.terrain_quarantine.contains_key(&pos) || self.loading.contains(&pos) {
            return false;
        }
        if self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
        }
        if let Some(lc) = self.chunks.get(&pos) {
            if !lc.chunk.replaceable {
                return false;
            }
            // Drop the never-written stand-in (mirrors the unload
            // sweep's cleanup, minus the save: a stand-in is never
            // saved) so the repaired entry loads instead of the void
            // stand-in shadowing it for ever.
            self.unload_block_entities_in_chunk(pos);
            {
                let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
                let mut world = EngineWorld { chunks };
                light.unload_chunk(&mut world, pos);
            }
            self.chunks.remove(&pos);
            self.notify_chunk_evicted_for_post_process(pos);
            self.promoted_pending.retain(|p| *p != pos);
            self.pending_tick_keys.remove(&pos);
            self.generated_fresh.remove(&pos);
            self.frame_jobs.retain(|(p, _), _| *p != pos);
            self.framed_cache.remove(pos);
            self.bedrock_frame_jobs.remove(&pos);
            self.bedrock_framed_cache.remove(pos);
            self.invalidate_ticking_chunks();
        }
        self.terrain_quarantine.remove(&pos);
        self.forget_entities(pos);
        self.loading.insert(pos);
        self.load_priority.insert(pos, crate::chunkio::LoadPriority::High);
        self.poi_prefetch_queue.push(pos);
        self.io.load_with_priority(pos, self.has_sky_light(), crate::chunkio::LoadPriority::High);
        self.request_entities(pos);
        true
    }

    /// Record a permanent terrain read failure: quarantine the position,
    /// and with it its entity entry (`save_entities` refuses writes, the
    /// entity payload is suppressed) and any fresh-generation claim.
    fn quarantine_terrain(&mut self, failure: TerrainFailure) {
        let pos = failure.pos;
        self.terrain_quarantine
            .insert(pos, TerrainQuarantineRecord::new(self.dimension_key.clone(), failure));
        self.entity_quarantine.insert(pos);
        self.generated_fresh.remove(&pos);
        self.poi_probe_misses.remove(&pos);
    }

    /// Apply a typed terrain read failure (`IoResp::Loaded` with
    /// `error: Some`): permanent failures quarantine the position and
    /// never generate; transient I/O failures keep the historical
    /// replaceable-stand-in behaviour. POI and pregen probes settle
    /// exactly as an unreadable entry settled before typing — except a
    /// permanent failure records no POI probe miss, so a repaired entry
    /// can be probed again after `clear_terrain_quarantine`.
    fn handle_terrain_load_failure(
        &mut self,
        pos: ChunkPos,
        failure: TerrainFailure,
        ready: &mut Vec<ReadyChunk>,
    ) {
        let permanent = failure.is_permanent();
        if self.poi_probes.remove(&pos) {
            tracing::warn!("POI gate probe {pos:?}: {failure}; nothing to rebuild from");
            self.loading.remove(&pos);
            self.load_priority.remove(&pos);
            self.unmark_halo(pos);
            if permanent {
                self.quarantine_terrain(failure);
            } else if self.poi_probe_misses.len() >= POI_PROBE_MISS_CAP {
                self.poi_probe_misses.clear();
                self.poi_probe_misses.insert(pos);
            } else {
                self.poi_probe_misses.insert(pos);
            }
            return;
        }
        if self.pregen_probes.contains(&pos) {
            self.pregen_probes.remove(&pos);
            self.pregen_targets.remove(&pos);
            self.loading.remove(&pos);
            self.load_priority.remove(&pos);
            tracing::warn!("pregeneration probe {pos:?}: {failure}; left unchanged on disk");
            if permanent {
                self.quarantine_terrain(failure);
            }
            // The walk counts the position settled (unchanged on disk), so
            // it never wedges waiting on a chunk it must not generate.
            self.pregen_stored.push(pos);
            return;
        }
        if self.chunks.contains_key(&pos) {
            // Late read against a chunk already installed in place: the
            // live chunk wins (existing guard) and is not quarantined.
            self.loading.remove(&pos);
            self.load_priority.remove(&pos);
            self.pregen_targets.remove(&pos);
            return;
        }
        if permanent {
            tracing::error!("chunk load {pos:?}: {failure}; quarantined — refusing to generate or overwrite the stored entry");
            self.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
            self.quarantine_terrain(failure);
        } else {
            tracing::error!("chunk load {pos:?}: {failure}; refusing to overwrite existing disk chunk");
        }
        self.loading.remove(&pos);
        self.load_priority.remove(&pos);
        self.pregen_targets.remove(&pos);
        // Stand-in that is never written (`Chunk::replaceable`, and the
        // quarantine above blocks every save path for permanent
        // failures): the damaged entry stays on disk for repair.
        let mut chunk = Chunk::new(pos, self.range);
        chunk.replaceable = true;
        self.install_resident(pos, chunk, false, None, None, ready);
    }

    /// Record that `pos` has no stored entity entry (skips later reads and
    /// empty writes — `EntityStorage.storeEntities`'s `emptyChunks.add`).
    pub fn mark_entities_empty(&mut self, pos: ChunkPos) {
        self.entity_empty.insert(pos);
    }

    /// Record that `pos` now has (or is about to have) a stored entry, so
    /// the empty-chunk fast paths must not skip it.
    pub fn mark_entities_present(&mut self, pos: ChunkPos) {
        self.entity_empty.remove(&pos);
    }

    /// Autosave flag: `PersistentEntitySectionManager.tick`'s `autoSave()`
    /// fires on the same 6000-tick cadence as the chunk autosave. Read (and
    /// clear) once per tick by the host's housekeeping.
    pub fn take_autosave_due(&mut self) -> bool {
        std::mem::take(&mut self.autosave_due)
    }

    /// Whether the autosave countdown fires on the next `tick_fast`/`tick` (the decrement reaches zero). The host queues the
    /// players of the cycle before any chunk of it is drained.
    pub fn autosave_fires_this_tick(&self) -> bool {
        self.autosave_ticks <= 1 && !self.no_save && !self.ephemeral_void
    }

    /// Whether `level.dat` is due and this level's chunk sweep has finished: true once, and clears the flag.
    pub fn take_level_dat_after_sweep(&mut self) -> bool {
        if self.level_dat_due && !self.sweep_active {
            self.level_dat_due = false;
            return true;
        }
        false
    }

    /// Apply one worker result; returns the chunks whose state changed: a
    /// chunk that just became resident (with its packet body) and/or an
    /// entity payload that landed for a resident chunk (the host
    /// instantiates it — vanilla `processPendingLoads`).
    pub fn on_io_resp(&mut self, resp: IoResp) -> Vec<ReadyChunk> {
        let mut ready = Vec::new();
        match resp {
            IoResp::Loaded { pos, chunk, error, sky_top } => {
                // A typed failure is a present-but-unreadable entry, never a
                // miss: permanent failures quarantine the position (no
                // generation, no save — see `handle_terrain_load_failure`),
                // transient I/O keeps the replaceable stand-in. Either way
                // the generator is never handed the position.
                if let Some(failure) = error {
                    self.handle_terrain_load_failure(pos, failure, &mut ready);
                    return ready;
                }
                // A POI-gate probe ([`World::request_stored_load`]) is `getChunk(.., ChunkStatus.EMPTY)`: it
                // loads a stored chunk and never generates one. A miss installs nothing:
                // the chunk does not exist, so there are no blocks to rebuild POI records from. A stored chunk
                // falls through to a normal install as ring support (`halo`), which runs its POI consistency pass.
                if self.poi_probes.remove(&pos) {
                    if chunk.is_none() {
                        self.loading.remove(&pos);
                        self.load_priority.remove(&pos);
                        self.unmark_halo(pos);
                        if self.poi_probe_misses.len() >= POI_PROBE_MISS_CAP {
                            self.poi_probe_misses.clear();
                        }
                        self.poi_probe_misses.insert(pos);
                        return ready;
                    }
                    self.request_entities(pos);
                }
                // A `/pregen` probe (`pregen_probe`) that finds the chunk stored is done: the stored chunk stays on
                // disk and is not installed. A miss falls through to generation below — the probe mark
                // stays so `on_gen_resp` can install that chunk as ring support (`halo`), never ticking.
                if self.pregen_probes.contains(&pos) && chunk.is_some() {
                    self.pregen_probes.remove(&pos);
                    self.pregen_targets.remove(&pos);
                    self.loading.remove(&pos);
                    self.load_priority.remove(&pos);
                    self.pregen_stored.push(pos);
                    return ready;
                }
                // Guard against late async disk reads clobbering a chunk that was already
                // installed in-place (e.g. via CoW `restore_snapshot`) while the read was in flight.
                if self.chunks.contains_key(&pos) {
                    self.loading.remove(&pos);
                    self.load_priority.remove(&pos);
                    self.pregen_targets.remove(&pos);
                    return ready;
                }
                // A stored entry that just read successfully is repaired
                // (or was re-read after the stand-in's eviction): lift
                // the quarantine on both threads' books before the
                // generation/install decision below, so the chunk
                // installs as saveable terrain, not a stand-in. A clean
                // miss keeps the quarantine (fail closed).
                if chunk.is_some() {
                    self.terrain_quarantine.remove(&pos);
                    self.entity_quarantine.remove(&pos);
                }
                let chunk = if self.ephemeral_void { None } else { chunk };
                // A clean miss on a `source = "generate"` world is fresh
                // terrain: hand it to the generator pool instead of
                // synthesizing an empty chunk. The position stays in
                // `loading` (so `request_load` does not re-queue the region
                // read) until the generator delivers it. This is the ONLY
                // path from a read outcome to generation — failures and
                // quarantines above never reach it.
                if chunk.is_none()
                    && !self.terrain_quarantine.contains_key(&pos)
                    && let Some(generator) = &self.generator
                {
                    if self.pregen_targets.contains(&pos) {
                        generator.request_pregen(pos);
                    } else {
                        generator.request(pos);
                    }
                    self.generated_fresh.insert(pos);
                    return ready;
                }
                self.loading.remove(&pos);
                let install_prio = self
                    .load_priority
                    .remove(&pos)
                    .unwrap_or(crate::chunkio::LoadPriority::Low);
                self.pregen_targets.remove(&pos);
                let poi_scan = self.precomputed_poi_scans.remove(&pos);
                // A missing region row means fresh (unlit) territory
                // (`lighted == false` in vanilla `initializeLight`); stored
                // light comes from the section NBT rows instead.
                let had_stored = chunk.is_some();
                let precompacted = had_stored && poi_scan.is_some();
                let mut chunk = chunk.unwrap_or_else(|| Chunk::new(pos, self.range));
                // A stale clean-miss answer for a quarantined position
                // installs a stand-in, never a saveable empty chunk.
                chunk.replaceable = self.terrain_quarantine.contains_key(&pos);
                let lit = had_stored && chunk.light_correct;
                self.install_resident_prepared(
                    pos,
                    chunk,
                    lit,
                    sky_top,
                    None,
                    poi_scan,
                    precompacted,
                    install_prio,
                    &mut ready,
                );
            }
            IoResp::Saved { pos, error } => {
                self.note_save_completed(pos);
                if let Some(e) = error {
                    tracing::warn!("chunk save {pos:?}: {e}");
                    // The dirty flag cleared when the save queued; a
                    // failed save must not silently drop those edits.
                    // Re-dirty the resident chunk so the next autosave
                    // (or the unload sweep's save) retries it. An
                    // intentional quarantine refusal (tick-thread mark,
                    // worker mark, or a vetoed checkpoint batch whose
                    // error names the quarantine) never re-dirties: the
                    // entry stays unreadable until repair + clear, and
                    // the resident chunk is a never-saved stand-in.
                    if !self.terrain_quarantine.contains_key(&pos)
                        && !e.contains("quarantined")
                    {
                        if self.cold_chunks.contains(pos) {
                            self.thaw_cold_chunk(pos);
                        }
                        if let Some(lc) = self.chunks.get_mut(&pos)
                            && !lc.chunk.replaceable
                        {
                            lc.chunk.set_dirty(true);
                        }
                    }
                }
            }
            IoResp::Framed { pos, generation, threshold, framed } => {
                let key = (pos, threshold);
                let wanted = self.frame_jobs.get(&key).is_some_and(|s| s.wanted);
                match self.chunks.get(&pos).map(|lc| lc.chunk.cache_generation()) {
                    // Chunk unloaded while the job ran: nothing to install,
                    // drop the slot (a stale cross-instance install is
                    // impossible once the slot is gone).
                    None => {
                        self.frame_jobs.remove(&key);
                    }
                    // Generation guard: install only the frame built from the
                    // chunk's current state (the node may have been edited
                    // while the job was in flight).
                    Some(current) if current == generation => {
                        self.framed_cache.insert(pos, threshold, current, framed);
                        self.frame_jobs.remove(&key);
                    }
                    // Superseded (edited while the job was in flight). A
                    // caller still waits for this key → re-request at once
                    // instead of hoping it asks again; otherwise drop it.
                    // The miss count survives: a chunk edited every tick
                    // (fluids, fire, redstone, crops) supersedes its job
                    // before every answer lands, and resetting the count
                    // here kept the inline fail-safe in `framed_probe` from
                    // ever firing — the probing viewer starved until the
                    // edits stopped (review finding F1).
                    Some(current) => {
                        #[cfg(feature = "fleet-profile")]
                        FRAME_INVALIDATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if wanted {
                            if let Some(slot) = self.frame_jobs.get_mut(&key) {
                                slot.job = Some(current);
                            }
                            let snap = Box::new(self.chunks.get(&pos).unwrap().chunk.packet_snapshot());
                            #[cfg(feature = "fleet-profile")]
                            FRAMES_BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            self.io.frame(pos, current, snap, threshold, self.section_encoder.clone());
                        } else {
                            self.frame_jobs.remove(&key);
                        }
                    }
                }
            }
            IoResp::FramedBedrock { pos, generation, framed } => {
                match self.chunks.get(&pos).map(|lc| lc.chunk.cache_generation()) {
                    None => {
                        self.bedrock_frame_jobs.remove(&pos);
                    }
                    Some(current) if current == generation => {
                        self.bedrock_framed_cache.insert(pos, None, current, framed);
                        self.bedrock_frame_jobs.remove(&pos);
                    }
                    Some(_) => {
                        // Superseded while in flight: clear `job` so the next probe
                        // re-dispatches with the caller's mapper while keeping `misses`
                        // intact for the bounded inline fail-safe.
                        if let Some(slot) = self.bedrock_frame_jobs.get_mut(&pos) {
                            if slot.wanted {
                                slot.job = None;
                            } else {
                                self.bedrock_frame_jobs.remove(&pos);
                            }
                        }
                    }
                }
            }
            IoResp::Flushed => {}
            IoResp::EntitiesLoaded { pos, entities, error } => {
                // Vanilla `processPendingLoads` promotes EVERY answered read
                // to LOADED (`PersistentEntitySectionManager`)
                // and merges its entities through `addEntity`/`addEntityUuid`
                // (dedupe by UUID) — there is no
                // "the generator owns this chunk, drop the response" branch.
                //
                // The port had one (`if generated_fresh.contains(&pos) {
                // return }`), on the premise that a chunk which generated
                // fresh held nothing on disk when its read was issued. Ring
                // support breaks that premise (`request_missing_ring` →
                // `load_chunk` issues the entity read before the region read
                // is known to miss), and the early return was doubly wrong:
                // the stored entity file was thrown away, and the slot stayed
                // `EntityChunkState::Pending` for ever. A permanently PENDING
                // slot makes `entities_loaded` false, so every eviction of the
                // chunk defers its store (`storeChunkSections`'
                // `PENDING → return false`) and
                // `retry_deferred_unloads` retries it every tick — the
                // "entity store still deferred after 600 retries" warning.
                //
                // Keep the generator's payload when there is one: a fresh
                // chunk's structure entities come from the generator
                // (`on_gen_resp` stores them at `Loaded`), and overwriting the
                // slot with a stale on-disk list would drop them. Vanilla's
                // union happens in the section storage keyed by UUID; the port
                // merges the same way here, on the payload lists.
                // A failed read is not "no stored entities": keeping the slot
                // Pending means no store can overwrite the region entry while
                // the read is retried (bounded, `ENTITY_READ_ATTEMPTS`).
                if let Some(remaining) = self.entity_drop_pending_loads.get_mut(&pos) {
                    *remaining -= 1;
                    if *remaining == 0 {
                        self.entity_drop_pending_loads.remove(&pos);
                    }
                    self.entity_read_attempts.remove(&pos);
                    return ready;
                }
                // Terrain-quarantined: the entity payload is suppressed
                // (no instantiation against the stand-in, no retry — the
                // worker answers every read for this position with the
                // quarantine error) and the slot is parked LOADED-empty
                // behind `entity_quarantine`, so no store can overwrite
                // the stored entity entry either.
                if self.terrain_quarantine.contains_key(&pos) {
                    if let Some(e) = &error {
                        tracing::warn!(
                            "entity chunk load {pos:?} suppressed for a terrain-quarantined chunk, stored entities stay on disk untouched: {e}"
                        );
                    }
                    self.entity_read_attempts.remove(&pos);
                    self.entity_quarantine.insert(pos);
                    self.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
                    return ready;
                }
                if let Some(e) = &error {
                    let attempt = {
                        let n = self.entity_read_attempts.entry(pos).or_insert(0);
                        *n += 1;
                        *n
                    };
                    if attempt < ENTITY_READ_ATTEMPTS {
                        tracing::warn!(
                            "entity chunk load {pos:?} failed (attempt {attempt} of {ENTITY_READ_ATTEMPTS}), retrying: {e}"
                        );
                        self.io.load_entities(pos);
                        return ready;
                    }
                    // Unreadable after every attempt: the stored entries stay on disk
                    // untouched. `save_entities` writes nothing for a quarantined
                    // position, so the unloaded chunk's live entities are not
                    // stored either (the lesser loss; vanilla keeps the chunk pending).
                    tracing::error!(
                        "entity chunk {pos:?} unreadable after {ENTITY_READ_ATTEMPTS} attempts, quarantined: {e}"
                    );
                    self.entity_read_attempts.remove(&pos);
                    self.entity_quarantine.insert(pos);
                } else {
                    self.entity_read_attempts.remove(&pos);
                    self.entity_quarantine.remove(&pos);
                }
                let stored = match (entities, error) {
                    // Quarantined: the entries are unknown, and the position is
                    // not marked empty, so no empty-chunk write can clear them.
                    (_, Some(_)) => Vec::new(),
                    // `EntityStorage.loadEntities`: no stored entry →
                    // `emptyChunk` + `emptyChunks.add(pos.pack())`.
                    (None, None) => {
                        self.entity_empty.insert(pos);
                        Vec::new()
                    }
                    (Some(list), None) => {
                        self.entity_empty.remove(&pos);
                        list
                    }
                };
                let list = match self.entity_chunks.get_mut(&pos) {
                    // A generated-fresh chunk already carries the generator's
                    // structure entities: merge, keeping the generator's copy
                    // on a UUID collision (`addEntityUuid` refuses the second
                    // add, and the generator's entity is the live one).
                    Some(EntityChunkState::Loaded(generated)) => {
                        merge_entity_payloads(generated, stored)
                    }
                    // No generator payload in the slot: the stored one is it.
                    _ => stored,
                };
                self.entity_chunks.insert(pos, EntityChunkState::Loaded(list));
                // Only hand the payload over once the chunk is *ticking*
                // (`processPendingLoads` instantiates into the level, and
                // vanilla's `EntityTickList` holds only entities of
                // ENTITY_TICKING chunks — `PersistentEntitySectionManager.
                // `); otherwise it waits in `entity_chunks` for
                // [`World::on_promoted`].
                if self.is_ticking(pos) {
                    let entities = self.take_entities(pos);
                    ready.push(ReadyChunk {
                        pos,
                        promoted: false,
                        entities,
                        spawn_biome: None,
                        poi_scan: None,
                        poi_checked: true,
                    });
                }
            }
            IoResp::EntitiesSaved { pos, error } => {
                if let Some(e) = error {
                    // A rejected tombstone did not remove the stored entry.
                    self.entity_empty.remove(&pos);
                    tracing::warn!("entity chunk save {pos:?}: {e}");
                }
            }
        }
        ready
    }

    #[inline]
    pub fn chunk(&self, pos: ChunkPos) -> Option<&LoadedChunk> {
        self.chunks.get(&pos)
    }

    /// True if `pos` is currently resident in either the hot map or [`Self::cold_chunks`].
    #[inline]
    pub fn is_loaded(&self, pos: ChunkPos) -> bool {
        self.chunks.contains_key(&pos) || self.cold_chunks.contains(pos)
    }

    /// A frozen full column is not ticking, but can be sent straight from the
    /// frame cache. Thawing it does not produce a new promotion notification.
    #[inline]
    pub fn is_sendable(&self, pos: ChunkPos) -> bool {
        match self.chunks.get(&pos) {
            Some(chunk) => chunk.is_ticking(),
            None => self.cold_chunks.get(pos).is_some_and(|c| c.status == ChunkStatus::Full && !c.in_halo),
        }
    }

    /// Total loaded chunk count across both hot [`Self::chunks`] and LZ4 [`Self::cold_chunks`].
    #[inline]
    pub fn loaded_count(&self) -> usize {
        self.chunks.len() + self.cold_chunks.len()
    }

    /// Always-on snapshot of chunk pipeline queue occupancy and throughput counters
    /// (available without any special cargo feature).
    pub fn chunk_pipeline_stats(&self) -> ChunkPipelineStats {
        let ticking = self.chunks.values().filter(|lc| lc.is_ticking()).count();
        ChunkPipelineStats {
            loaded: self.loaded_count(),
            ticking,
            loading: self.loading.len(),
            io_backlog: self.io_backlog_len(),
            gen_backlog: self.gen_backlog.len(),
            post_process_pending: self.post_process_pending.len(),
            post_process_ready: self.post_process_ready_len(),
            promoted_pending: self.promoted_pending.len(),
            frame_jobs: self.frame_jobs.len(),
            framed_cache: self.framed_cache.len(),
            poi_held_skips: self.poi_held_skips,
            installs_total: self.installs_total,
            promotions_total: self.promotions_total,
        }
    }

    /// Queue depths & active-set counts for the opt-in fleet working-set trace.
    #[cfg(feature = "fleet-profile")]
    pub fn fleet_queues(&self) -> [usize; 14] {
        let ticking_chunks = self.chunks.values().filter(|lc| lc.is_ticking()).count();
        let non_halo_post_pending = self
            .post_process_pending
            .iter()
            .filter(|pos| !self.halo.contains(pos))
            .count();
        [
            self.loaded_count(),
            self.loading.len(),
            self.io_backlog.len(),
            self.gen_backlog.len(),
            self.post_process_pending.len(),
            self.promoted_pending.len(),
            self.frame_jobs.len(),
            self.framed_cache.len(),
            self.autosave_backlog.len(),
            self.pending_chunk_saves(),
            ticking_chunks,
            non_halo_post_pending,
            self.halo.len(),
            self.io_pass.len(),
        ]
    }

    /// Drain opt-in `fleet-profile` chunk frame build & invalidation counters:
    /// `(frames_built, frame_invalidations)`.
    #[cfg(feature = "fleet-profile")]
    pub fn take_frame_stats() -> (u64, u64) {
        (
            FRAMES_BUILT.swap(0, std::sync::atomic::Ordering::Relaxed),
            FRAME_INVALIDATIONS.swap(0, std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// `LevelChunkTicks.hasScheduledTick` includes saved ticks before unpack
    /// (`LevelChunkTicks`).
    pub fn has_saved_block_tick(&self, pos: BlockPos, block: mc_data::block::Block) -> bool {
        self.pending_tick_keys
            .get(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
            .is_some_and(|keys| keys.has_block(pos, block))
    }

    /// The fluid half of [`Self::has_saved_block_tick`].
    pub fn has_saved_fluid_tick(&self, pos: BlockPos, fluid: crate::fluid::FluidKind) -> bool {
        self.pending_tick_keys
            .get(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
            .is_some_and(|keys| keys.has_fluid(pos, fluid))
    }

    /// Build the saved-key set once at residency, after generation has filled
    /// the lists and before replay can schedule against them
    /// (`LevelChunkTicks`).
    fn index_pending_tick_keys(&mut self, pos: ChunkPos, chunk: &Chunk) {
        let keys = PendingTickKeys::from_saved(&chunk.block_ticks, &chunk.fluid_ticks);
        if keys.is_empty() {
            self.pending_tick_keys.remove(&pos);
        } else {
            self.pending_tick_keys.insert(pos, keys);
        }
    }

    /// One line on where `/pregen` request `pos` is stuck, for the stall dump (`pregen_cmds::stall_report`): its
    /// state, its pregeneration marks, and the state of its 3×3 ring, which `take_post_process_ready` waits on.
    pub fn pregen_stall_report(&self, pos: ChunkPos) -> String {
        let state = match self.chunks.get(&pos) {
            Some(lc) => format!("resident {:?}", lc.status),
            None => "absent".to_string(),
        };
        let mut ring = Vec::new();
        for dx in -1..=1 {
            for dz in -1..=1 {
                let n = ChunkPos::new(pos.x + dx, pos.z + dz);
                if n == pos {
                    continue;
                }
                let s = match self.chunks.get(&n) {
                    Some(lc) => format!("{:?}{}", lc.status, if self.halo.contains(&n) { "/halo" } else { "" }),
                    None if self.loading.contains(&n) => "loading".to_string(),
                    None => "absent".to_string(),
                };
                ring.push(format!("({},{})={s}", n.x, n.z));
            }
        }
        format!(
            "{pos:?} {state} halo={} loading={} probe={} target={} generated={} post_pending={} promoted={} terrain_quarantined={} ring=[{}]",
            self.halo.contains(&pos),
            self.loading.contains(&pos),
            self.pregen_probes.contains(&pos),
            self.pregen_targets.contains(&pos),
            self.pregen_generated.contains(&pos),
            self.post_process_pending.contains(&pos),
            self.promoted_pending.contains(&pos),
            self.terrain_quarantine.contains_key(&pos),
            ring.join(" "),
        )
    }

    /// Shared residency install (`ChunkMap`'s chunk load completion): insert
    /// the chunk, run the light init, hand over the entity payload that is
    /// ready. Framing happens lazily when a viewer probes via
    /// `framed_probe_with_priority`. `generated` is the generator's
    /// `spawn_biome` (`Some` only for generated chunks).
    fn install_resident(
        &mut self,
        pos: ChunkPos,
        chunk: Chunk,
        lit: bool,
        sky_top: Option<i32>,
        generated: Option<u16>,
        ready: &mut Vec<ReadyChunk>,
    ) {
        self.install_resident_prepared(
            pos,
            chunk,
            lit,
            sky_top,
            generated,
            None,
            false,
            crate::chunkio::LoadPriority::Low,
            ready,
        );
    }

    /// Assign a world-unique upper-32-bit instance epoch to a newly installed
    /// chunk so stale in-flight `IoResp::Framed` / `IoResp::FramedBedrock`
    /// jobs from a prior residency can never match after unload/reload.
    #[inline]
    fn assign_cache_instance(&mut self, chunk: &mut Chunk) {
        let instance = self.next_cache_instance;
        self.next_cache_instance = self.next_cache_instance.wrapping_add(1);
        if self.next_cache_instance == 0 {
            self.next_cache_instance = 1;
        }
        chunk.set_cache_generation(instance << 32);
    }

    #[allow(clippy::too_many_arguments)]
    fn install_resident_prepared(
        &mut self,
        pos: ChunkPos,
        mut chunk: Chunk,
        lit: bool,
        sky_top: Option<i32>,
        generated: Option<u16>,
        poi_scan: Option<crate::poi::ChunkPoiScan>,
        precompacted: bool,
        install_prio: crate::chunkio::LoadPriority,
        ready: &mut Vec<ReadyChunk>,
    ) {
        #[cfg(feature = "fleet-profile")]
        let _install = crate::tick_profile::Guard::new(crate::tick_profile::Phase::Install);
        self.view_loads.remove(&pos);
        if chunk.range != self.range || chunk.sections.len() != self.range.section_count() {
            tracing::error!(
                "refusing chunk {pos:?} with mismatched height range {:?} (sections {}) for world range {:?} (expected {} sections)",
                chunk.range,
                chunk.sections.len(),
                self.range,
                self.range.section_count(),
            );
            return;
        }
        self.poi_probe_misses.remove(&pos);
        // References recorded while this chunk was not resident (`add_structure_reference`).
        if let Some(starts) = self.unapplied_structure_refs.remove(&pos) {
            for structure in &starts {
                chunk.add_structure_reference(structure);
            }
        }
        let has_pp = chunk.has_post_processing();
        let status = if has_pp {
            ChunkStatus::Decorated
        } else {
            ChunkStatus::Full
        };
        self.index_pending_tick_keys(pos, &chunk);
        self.assign_cache_instance(&mut chunk);
        let in_halo = self.halo.contains(&pos);
        self.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 0, status, in_halo });
        #[cfg(test)]
        {
            self.last_chunks_len_for_test = self.chunks.len();
        }
        self.installs_total += 1;
        if has_pp {
            self.register_post_process_pending(pos, install_prio);
        }
        self.notify_chunk_installed_for_post_process(pos);
        self.invalidate_ticking_chunks();
        self.register_moving_pistons_in_chunk(pos);
        // `ThreadedLevelLightEngine.initializeLight/lightChunk` +
        // `runLightUpdates`: seed engine layers (creating `Empty` rows where
        // the update bumps reach), flood unlit chunks, then encode the packet
        // body from the settled state.
        self.run_light_init(pos, lit, sky_top);
        // `ThreadedLevelLightEngine.lightChunk` sets `isLightCorrect` once its light task has run
        // (ThreadedLevelLightEngine). The layers are settled here, so the chunk is light-correct:
        // saved as `isLightOn` (SerializableChunkData) and trusted on the next load.
        let defer_promote = status == ChunkStatus::Decorated || self.halo.contains(&pos);
        let need_compact = !(precompacted && lit);
        if let Some(loaded) = self.chunks.get_mut(&pos) {
            loaded.chunk.light_correct = true;
            // Only compact here for deferred/halo chunks that were not already
            // compacted off-thread; non-halo `Full` chunks run `promote_subject` below.
            if defer_promote && need_compact {
                loaded.chunk.compact();
            }
        }
        if defer_promote {
            let entities = self.take_entities(pos);
            ready.push(ReadyChunk {
                pos,
                promoted: false,
                entities,
                spawn_biome: generated,
                poi_scan,
                poi_checked: false,
            });
            return;
        }
        ready.push(self.promote_subject(pos, generated, poi_scan, false, need_compact));
    }

    /// Install a live chunk transferred in-memory during a Tier 2 hot-restart handoff.
    ///
    /// Preserves `was_dirty` (so Worker B's post-resume async `queue_dirty` flushes it
    /// to Anvil off the freeze path), restores ring/halo status, unpacks scheduled block
    /// and fluid ticks directly into `ticks`, registers block entities & moving pistons,
    /// and marks `entity_chunks` as already loaded so Worker B never re-reads stale
    /// `entities/*.mca` on top of live handed-off entities.
    #[allow(clippy::too_many_arguments)]
    pub fn install_handoff_chunk(
        &mut self,
        mut chunk: Chunk,
        was_dirty: bool,
        in_halo: bool,
        unviewed_ticks: u32,
        entities_loaded: bool,
        entity_empty: bool,
        ticks: &mut WorldTicks,
    ) {
        let pos = chunk.pos;
        if chunk.range != self.range || chunk.sections.len() != self.range.section_count() {
            tracing::warn!(
                "skipping handoff chunk {pos:?} with mismatched height range {:?}",
                chunk.range
            );
            return;
        }
        self.loading.remove(&pos);
        self.load_priority.remove(&pos);
        self.poi_probe_misses.remove(&pos);
        chunk.set_dirty(was_dirty);
        let has_pp = chunk.has_post_processing();
        let status = if has_pp {
            ChunkStatus::Decorated
        } else {
            ChunkStatus::Full
        };
        if in_halo {
            self.halo.insert(pos);
        } else {
            self.halo.remove(&pos);
        }
        let lit = chunk.light_correct;
        let saved_blocks = if !in_halo && status == ChunkStatus::Full {
            std::mem::take(&mut chunk.block_ticks)
        } else {
            Vec::new()
        };
        let saved_fluids = if !in_halo && status == ChunkStatus::Full {
            std::mem::take(&mut chunk.fluid_ticks)
        } else {
            Vec::new()
        };
        if in_halo || status != ChunkStatus::Full {
            self.index_pending_tick_keys(pos, &chunk);
        } else {
            chunk.compact();
            self.pending_tick_keys.remove(&pos);
        }
        self.assign_cache_instance(&mut chunk);
        self.chunks.insert(
            pos,
            LoadedChunk {
                chunk,
                unviewed_ticks,
                status,
                in_halo,
            },
        );
        self.max_unviewed_ticks = self.max_unviewed_ticks.max(unviewed_ticks);
        #[cfg(test)]
        {
            self.last_chunks_len_for_test = self.chunks.len();
        }
        if has_pp {
            self.register_post_process_pending(pos, crate::chunkio::LoadPriority::Low);
        }
        self.notify_chunk_installed_for_post_process(pos);
        self.register_moving_pistons_in_chunk(pos);
        if !lit {
            self.run_light_init(pos, false, None);
        }
        if !in_halo && status == ChunkStatus::Full {
            if !saved_blocks.is_empty() || !saved_fluids.is_empty() {
                ticks.install_saved_ticks(&saved_blocks, &saved_fluids);
            }
            self.register_block_entities_in_chunk(pos);
        }
        if entities_loaded {
            self.entity_chunks
                .insert(pos, EntityChunkState::Loaded(Vec::new()));
            if entity_empty {
                self.entity_empty.insert(pos);
            } else {
                self.entity_empty.remove(&pos);
            }
        }
    }

    /// `ChunkMap.prepareTickingChunk`'s second half, run right after the
    /// post-processing replay: encode the packet body from the settled state,
    /// hand the zlib frame to the IO pool (never the tick thread), register
    /// the chunk's block entities in the per-level ticking lists and hand
    /// over its entity payload. A send attempt that arrives before the frame
    /// lands just stays pending.
    pub fn on_promoted(&mut self, pos: ChunkPos) -> Option<ReadyChunk> {
        if self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
        }
        {
            let lc = self.chunks.get_mut(&pos)?;
            if lc.status != ChunkStatus::Full {
                lc.status = ChunkStatus::Full;
                self.invalidate_ticking_chunks();
            }
        }
        Some(self.promote_subject(pos, None, None, true, true))
    }

    /// Shared second half of the residency into ticking: compact transient
    /// generation tables + unpack saved ticks + block entities + entity
    /// hand-over. Chunk packet framing is deferred to `framed_probe_with_priority`
    /// so `PlayerChunkSender` drives off-thread framing lazily in nearest-first
    /// order after the tick's scheduled ticks and light flush have settled.
    /// Vanilla restores saved block entities (`SerializableChunkData`)
    /// before `ChunkStatusTasks.full` registers every one of their tickers
    /// (`ChunkStatusTasks`,
    /// `LevelChunk`).
    /// `ChunkMap` replays generation marks before
    /// `ServerLevel` unpacks the saved ticks at the current game time.
    fn promote_subject(
        &mut self,
        pos: ChunkPos,
        spawn_biome: Option<u16>,
        poi_scan: Option<crate::poi::ChunkPoiScan>,
        poi_checked: bool,
        need_compact: bool,
    ) -> ReadyChunk {
        let chunk = &mut self.chunks.get_mut(&pos).unwrap().chunk;
        // Release any transient palette maps or post-processing tables allocated
        // during generation/replay before the chunk enters steady-state residency.
        if need_compact {
            chunk.compact();
        }
        if !chunk.block_ticks.is_empty() || !chunk.fluid_ticks.is_empty() {
            self.installed_ticks.push((
                pos,
                std::mem::take(&mut chunk.block_ticks),
                std::mem::take(&mut chunk.fluid_ticks),
            ));
        }
        // The live `ChunkTicks::scheduled` set now owns these keys.
        self.pending_tick_keys.remove(&pos);
        self.pregen_generated.remove(&pos);
        self.pregen_targets.remove(&pos);
        self.promotions_total += 1;
        // Entity payload that landed before the chunk: hand it over with the
        // residency event (the host instantiates both in the same tick,
        // `processPendingLoads` order included).
        let entities = match self.entity_chunks.get(&pos) {
            Some(EntityChunkState::Loaded(_)) => self.take_entities(pos),
            _ => None,
        };
        let rc = ReadyChunk {
            pos,
            promoted: true,
            entities,
            spawn_biome,
            poi_scan,
            poi_checked,
        };
        self.register_block_entities_in_chunk(pos);
        rc
    }

    /// Register every live block entity store for resident chunk `pos`.
    pub fn register_block_entities_in_chunk(&mut self, pos: ChunkPos) {
        if self.chunks.get(&pos).is_none_or(|lc| lc.chunk.block_entities.is_empty()) {
            return;
        }
        self.register_brewing_in_chunk(pos);
        self.register_furnaces_in_chunk(pos);
        self.register_campfires_in_chunk(pos);
        self.register_shulkers_in_chunk(pos);
        self.register_spawners_in_chunk(pos);
        self.register_trial_spawners_in_chunk(pos);
        self.register_vaults_in_chunk(pos);
        self.register_creaking_hearts_in_chunk(pos);
        self.register_beehives_in_chunk(pos);
        self.register_beacons_in_chunk(pos);
        self.register_conduits_in_chunk(pos);
        self.register_daylight_detectors_in_chunk(pos);
        self.register_hoppers_and_crafters_in_chunk(pos);
        self.register_command_blocks_in_chunk(pos);
        self.register_end_gateways_in_chunk(pos);
        self.register_jukeboxes_in_chunk(pos);
        self.register_lecterns_in_chunk(pos);
        self.register_chiseled_bookshelves_in_chunk(pos);
        self.register_brushables_in_chunk(pos);
        self.register_shelves_in_chunk(pos);
        self.register_potent_sulfurs_in_chunk(pos);
        self.register_decorated_pots_in_chunk(pos);
        self.register_sculk_sensors_in_chunk(pos);
        self.register_sculk_shriekers_in_chunk(pos);
        self.register_sculk_catalysts_in_chunk(pos);
    }

    /// Persist and evict every live block entity store (plus per-section game
    /// event listeners) for chunk `pos`.
    pub fn unload_block_entities_in_chunk(&mut self, pos: ChunkPos) {
        self.unload_live_bes_in_chunk_masked(pos, u32::MAX);
        if !self.game_event_listeners.is_empty() {
            self.game_event_listeners.retain(|(cp, _), _| *cp != pos);
        }
    }

    /// Build a per-chunk bitmask of which live block-entity stores have at least one
    /// entry inside `candidates`, in a single pass over only the non-empty stores.
    /// Avoids `O(U * total_live_BEs)` scans during mass chunk eviction.
    fn collect_be_unload_masks(&self, candidates: &FxHashSet<ChunkPos>) -> FxHashMap<ChunkPos, u32> {
        let mut masks: FxHashMap<ChunkPos, u32> = FxHashMap::default();
        if candidates.is_empty() {
            return masks;
        }
        #[inline]
        fn mark_pairs<T>(
            list: &[(BlockPos, T)],
            bit: u32,
            candidates: &FxHashSet<ChunkPos>,
            masks: &mut FxHashMap<ChunkPos, u32>,
        ) {
            for (p, _) in list {
                let cp = ChunkPos::new(p.x >> 4, p.z >> 4);
                if candidates.contains(&cp) {
                    *masks.entry(cp).or_insert(0) |= bit;
                }
            }
        }
        #[inline]
        fn mark_positions(
            list: &[BlockPos],
            bit: u32,
            candidates: &FxHashSet<ChunkPos>,
            masks: &mut FxHashMap<ChunkPos, u32>,
        ) {
            for p in list {
                let cp = ChunkPos::new(p.x >> 4, p.z >> 4);
                if candidates.contains(&cp) {
                    *masks.entry(cp).or_insert(0) |= bit;
                }
            }
        }
        mark_pairs(&self.brewing_stands, 1 << 0, candidates, &mut masks);
        mark_pairs(&self.furnaces, 1 << 1, candidates, &mut masks);
        mark_pairs(&self.campfires, 1 << 2, candidates, &mut masks);
        mark_pairs(&self.shulker_boxes, 1 << 3, candidates, &mut masks);
        mark_pairs(&self.moving_pistons, 1 << 4, candidates, &mut masks);
        mark_pairs(&self.spawners, 1 << 5, candidates, &mut masks);
        mark_pairs(&self.trial_spawners, 1 << 6, candidates, &mut masks);
        mark_pairs(&self.vaults, 1 << 7, candidates, &mut masks);
        mark_pairs(&self.creaking_hearts, 1 << 8, candidates, &mut masks);
        mark_pairs(&self.beehives, 1 << 9, candidates, &mut masks);
        mark_pairs(&self.beacons, 1 << 10, candidates, &mut masks);
        mark_pairs(&self.conduits, 1 << 11, candidates, &mut masks);
        mark_positions(&self.daylight_detectors, 1 << 12, candidates, &mut masks);
        mark_positions(&self.hoppers, 1 << 13, candidates, &mut masks);
        mark_positions(&self.crafters, 1 << 13, candidates, &mut masks);
        for p in &self.hopper_sleeping {
            let cp = ChunkPos::new(p.x >> 4, p.z >> 4);
            if candidates.contains(&cp) {
                *masks.entry(cp).or_insert(0) |= 1 << 13;
            }
        }
        for cp in self.hopper_sleeping_chunks.keys() {
            if candidates.contains(cp) {
                *masks.entry(*cp).or_insert(0) |= 1 << 13;
            }
        }
        for p in self.hopper_ticked_time.keys() {
            let cp = ChunkPos::new(p.x >> 4, p.z >> 4);
            if candidates.contains(&cp) {
                *masks.entry(cp).or_insert(0) |= 1 << 13;
            }
        }
        mark_pairs(&self.command_blocks, 1 << 14, candidates, &mut masks);
        mark_pairs(&self.end_gateways, 1 << 15, candidates, &mut masks);
        mark_pairs(&self.jukeboxes, 1 << 16, candidates, &mut masks);
        mark_pairs(&self.lecterns, 1 << 17, candidates, &mut masks);
        mark_pairs(&self.chiseled_bookshelves, 1 << 18, candidates, &mut masks);
        mark_pairs(&self.brushables, 1 << 19, candidates, &mut masks);
        mark_pairs(&self.decorated_pots, 1 << 20, candidates, &mut masks);
        mark_pairs(&self.shelves, 1 << 21, candidates, &mut masks);
        mark_pairs(&self.potent_sulfurs, 1 << 22, candidates, &mut masks);
        mark_pairs(&self.sculk_sensors, 1 << 23, candidates, &mut masks);
        mark_pairs(&self.sculk_shriekers, 1 << 24, candidates, &mut masks);
        mark_pairs(&self.sculk_catalysts, 1 << 25, candidates, &mut masks);
        masks
    }

    fn unload_live_bes_in_chunk_masked(&mut self, pos: ChunkPos, mask: u32) {
        if mask & (1 << 0) != 0 && !self.brewing_stands.is_empty() { self.unload_brewing_in_chunk(pos); }
        if mask & (1 << 1) != 0 && !self.furnaces.is_empty() { self.unload_furnaces_in_chunk(pos); }
        if mask & (1 << 2) != 0 && !self.campfires.is_empty() { self.unload_campfires_in_chunk(pos); }
        if mask & (1 << 3) != 0 && !self.shulker_boxes.is_empty() { self.unload_shulkers_in_chunk(pos); }
        if mask & (1 << 4) != 0 && !self.moving_pistons.is_empty() { self.unload_moving_pistons_in_chunk(pos); }
        if mask & (1 << 5) != 0 && !self.spawners.is_empty() { self.unload_spawners_in_chunk(pos); }
        if mask & (1 << 6) != 0 && !self.trial_spawners.is_empty() { self.unload_trial_spawners_in_chunk(pos); }
        if mask & (1 << 7) != 0 && !self.vaults.is_empty() { self.unload_vaults_in_chunk(pos); }
        if mask & (1 << 8) != 0 && !self.creaking_hearts.is_empty() { self.unload_creaking_hearts_in_chunk(pos); }
        if mask & (1 << 9) != 0 && !self.beehives.is_empty() { self.unload_beehives_in_chunk(pos); }
        if mask & (1 << 10) != 0 && !self.beacons.is_empty() { self.unload_beacons_in_chunk(pos); }
        if mask & (1 << 11) != 0 && !self.conduits.is_empty() { self.unload_conduits_in_chunk(pos); }
        if mask & (1 << 12) != 0 && !self.daylight_detectors.is_empty() { self.unload_daylight_detectors_in_chunk(pos); }
        if mask & (1 << 13) != 0
            && (!self.hoppers.is_empty()
                || !self.crafters.is_empty()
                || !self.hopper_sleeping.is_empty()
                || !self.hopper_sleeping_chunks.is_empty()
                || !self.hopper_ticked_time.is_empty())
        {
            self.unload_hoppers_and_crafters_in_chunk(pos);
        }
        if mask & (1 << 14) != 0 && !self.command_blocks.is_empty() { self.unload_command_blocks_in_chunk(pos); }
        if mask & (1 << 15) != 0 && !self.end_gateways.is_empty() { self.unload_end_gateways_in_chunk(pos); }
        if mask & (1 << 16) != 0 && !self.jukeboxes.is_empty() { self.unload_jukeboxes_in_chunk(pos); }
        if mask & (1 << 17) != 0 && !self.lecterns.is_empty() { self.unload_lecterns_in_chunk(pos); }
        if mask & (1 << 18) != 0 && !self.chiseled_bookshelves.is_empty() { self.unload_chiseled_bookshelves_in_chunk(pos); }
        if mask & (1 << 19) != 0 && !self.brushables.is_empty() { self.unload_brushables_in_chunk(pos); }
        if mask & (1 << 20) != 0 && !self.decorated_pots.is_empty() { self.unload_decorated_pots_in_chunk(pos); }
        if mask & (1 << 21) != 0 && !self.shelves.is_empty() { self.unload_shelves_in_chunk(pos); }
        if mask & (1 << 22) != 0 && !self.potent_sulfurs.is_empty() { self.unload_potent_sulfurs_in_chunk(pos); }
        if mask & (1 << 23) != 0 && !self.sculk_sensors.is_empty() { self.unload_sculk_sensors_in_chunk(pos); }
        if mask & (1 << 24) != 0 && !self.sculk_shriekers.is_empty() { self.unload_sculk_shriekers_in_chunk(pos); }
        if mask & (1 << 25) != 0 && !self.sculk_catalysts.is_empty() { self.unload_sculk_catalysts_in_chunk(pos); }
    }

    /// Remove `pos` from ring-support (`halo`) tracking when promoting or
    /// stamping a Full chunk directly (e.g. via CoW snapshot restore).
    #[inline]
    pub fn clear_halo(&mut self, pos: ChunkPos) {
        self.unmark_halo(pos);
    }

    /// Whether `pos` is resident only as ring support ([`World::halo`]).
    #[inline]
    pub fn is_halo(&self, pos: ChunkPos) -> bool {
        self.halo.contains(&pos)
    }

    /// Freeze a clean, settled, block-entity-free resident chunk into
    /// [`Self::cold_chunks`] (EM3 LZ4 cold tier), releasing its uncompressed
    /// sections/light/heightmaps. Returns `true` if the chunk was frozen.
    pub fn freeze_cold_chunk(&mut self, pos: ChunkPos) -> bool {
        let can_freeze = self.chunks.get(&pos).is_some_and(|lc| {
            !lc.chunk.is_dirty() && !self.saves_in_flight.contains_key(&pos)
                && lc.chunk.light_correct
                && lc.status == ChunkStatus::Full
                && !lc.chunk.has_post_processing()
                && lc.chunk.block_entities.is_empty()
        });
        if !can_freeze {
            return false;
        }
        let Some(lc) = self.chunks.remove(&pos) else {
            return false;
        };
        if self.cold_chunks.insert_frozen(&lc).is_err() {
            // Re-insert on unexpected codec error so no chunk is ever lost.
            self.chunks.insert(pos, lc);
            return false;
        }
        self.invalidate_ticking_chunks();
        true
    }

    /// Transparently rehydrate a frozen chunk from [`Self::cold_chunks`] back
    /// into [`Self::chunks`]. Returns `true` if a frozen chunk was thawed.
    pub fn thaw_cold_chunk(&mut self, pos: ChunkPos) -> bool {
        let Ok(Some(lc)) = self.cold_chunks.take_thawed(pos) else {
            return false;
        };
        self.chunks.insert(pos, lc);
        self.invalidate_ticking_chunks();
        true
    }

    /// Thaw any cold chunk in the 3×3 neighborhood of `pos` (light init / border write barrier).
    fn thaw_cold_3x3(&mut self, pos: ChunkPos) {
        if self.cold_chunks.is_empty() {
            return;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                let n = ChunkPos::new(pos.x + dx, pos.z + dz);
                if self.cold_chunks.contains(n) {
                    self.thaw_cold_chunk(n);
                }
            }
        }
    }

    #[inline]
    fn is_cold_freeze_candidate(&self, pos: ChunkPos, lc: &LoadedChunk, guard_r: i32) -> bool {
        if lc.chunk.is_dirty()
            || !lc.chunk.light_correct
            || lc.status != ChunkStatus::Full
            || lc.chunk.has_post_processing()
            || !lc.chunk.block_entities.is_empty()
            || (!self.saves_in_flight.is_empty() && self.saves_in_flight.contains_key(&pos))
            || (!self.force_loaded.is_empty() && self.force_loaded.contains(&pos))
            || (!self.force_loaded_mode.is_empty() && self.force_loaded_mode.contains(&pos))
            || (!self.spawn_hold.is_empty() && self.spawn_hold.contains(&pos))
            || (!self.dragon_ticket.is_empty() && self.dragon_ticket.contains(&pos))
            || self.tickets.holds(pos)
            || self.timed_tickets_cover(pos)
            || (!self.pregen_generated.is_empty() && self.pregen_generated.contains(&pos))
            || (!self.pregen_targets.is_empty() && self.pregen_targets.contains(&pos))
            || (!self.terrain_quarantine.is_empty() && self.terrain_quarantine.contains_key(&pos))
        {
            return false;
        }
        if is_near_sorted_players(&self.cold_guard_players, pos, guard_r) {
            return false;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let n = ChunkPos::new(pos.x + dx, pos.z + dz);
                if self.loading.contains(&n) {
                    return false;
                }
                if let Some(nlc) = self.chunks.get(&n)
                    && (nlc.status != ChunkStatus::Full || !nlc.chunk.light_correct)
                {
                    return false;
                }
            }
        }
        true
    }

    /// Sweep up to `max_count` clean, settled, unpinned chunks strictly outside
    /// Chebyshev `sim_dist + 3` of every active player into [`Self::cold_chunks`].
    /// Returns the number of chunks frozen.
    pub fn sweep_cold_chunks(&mut self, max_count: usize) -> usize {
        if max_count == 0 || self.chunks.is_empty() || self.light.has_light_work() {
            return 0;
        }
        let guard_r = self.cold_guard_sim_dist.max(0) + 3;
        let mut candidates: Vec<ChunkPos> = Vec::with_capacity(max_count);
        for (&pos, lc) in self.chunks.iter() {
            if candidates.len() >= max_count {
                break;
            }
            if self.is_cold_freeze_candidate(pos, lc, guard_r) {
                candidates.push(pos);
            }
        }
        let mut frozen = 0usize;
        for pos in candidates {
            if self.freeze_cold_chunk(pos) {
                frozen += 1;
            }
        }
        frozen
    }

    /// Bounded live-tick cold-chunk sweep: inspects at most `max_scan` chunks from
    /// a rotating snapshot queue per tick (with a 200-tick backoff whenever a full
    /// pass finds zero freeze-eligible chunks, e.g. when `view_distance <= sim_dist + 3`).
    /// Keeps worst-case housekeeping work `< 0.05 ms` even with 40k+ chunks and 100 players.
    fn sweep_cold_chunks_bounded(&mut self, max_count: usize, max_scan: usize) -> usize {
        if max_count == 0 || max_scan == 0 || self.chunks.is_empty() || self.light.has_light_work() {
            return 0;
        }
        if self.cold_sweep_queue.is_empty() {
            if self.cold_sweep_cooldown > 0 {
                self.cold_sweep_cooldown -= 1;
                return 0;
            }
            self.cold_sweep_queue.extend(self.chunks.keys().copied());
            self.cold_sweep_pass_frozen = 0;
        }
        let guard_r = self.cold_guard_sim_dist.max(0) + 3;
        let mut candidates: Vec<ChunkPos> = Vec::with_capacity(max_count);
        let mut scanned = 0usize;
        while scanned < max_scan && candidates.len() < max_count {
            let Some(pos) = self.cold_sweep_queue.pop() else {
                break;
            };
            scanned += 1;
            if let Some(lc) = self.chunks.get(&pos)
                && self.is_cold_freeze_candidate(pos, lc, guard_r)
            {
                candidates.push(pos);
            }
        }
        let mut frozen = 0usize;
        for pos in candidates {
            if self.freeze_cold_chunk(pos) {
                frozen += 1;
            }
        }
        self.cold_sweep_pass_frozen += frozen;
        if self.cold_sweep_queue.is_empty() {
            if self.cold_sweep_pass_frozen == 0 {
                self.cold_sweep_cooldown = 200;
            }
            if self.cold_sweep_queue.capacity() > 4096 {
                self.cold_sweep_queue.shrink_to(1024);
            }
        }
        frozen
    }

    /// Sweep up to `max_count` clean non-ticking halo chunks into
    /// [`Self::cold_chunks`]. Returns the number of chunks frozen.
    pub fn freeze_cold_halo_chunks(&mut self, max_count: usize) -> usize {
        if max_count == 0 || self.halo.is_empty() {
            return 0;
        }
        let candidates: Vec<ChunkPos> = self
            .halo
            .iter()
            .copied()
            .filter(|pos| {
                self.chunks.get(pos).is_some_and(|lc| {
                    !lc.is_ticking()
                        && !lc.chunk.is_dirty()
                        && lc.chunk.light_correct
                        && lc.status == ChunkStatus::Full
                        && !lc.chunk.has_post_processing()
                        && lc.chunk.block_entities.is_empty()
                })
            })
            .take(max_count)
            .collect();
        let mut frozen = 0usize;
        for pos in candidates {
            if self.freeze_cold_chunk(pos) {
                frozen += 1;
            }
        }
        frozen
    }

    /// Mark `pos` as ring support, for hosts that build the halo set by hand
    /// (offline tests): production only ever learns it from
    /// `request_missing_ring`'s 3×3 walk.
    #[cfg(test)]
    pub fn mark_halo_for_test(&mut self, pos: ChunkPos) {
        self.mark_halo(pos);
    }

    /// `ChunkLevel` `FullChunkStatus.ENTITY_TICKING`: a resident
    /// chunk below `Full` (a chunk whose replay has not run yet), or one that
    /// exists only as ring support ([`World::halo`] — a holder beyond the
    /// ticket radius), is accessible but not ticking: no random ticks, no
    /// block-entity ticks, no entity ticks, nothing to send.
    #[inline]
    pub fn is_ticking(&self, pos: ChunkPos) -> bool {
        let ticking = self.chunks.get(&pos).is_some_and(LoadedChunk::is_ticking);
        debug_assert_eq!(
            ticking,
            self.chunks.get(&pos).is_some_and(|lc| lc.status == ChunkStatus::Full)
                && (self.halo.is_empty() || !self.halo.contains(&pos)),
            "LoadedChunk::in_halo out of sync with halo at {pos:?}",
        );
        ticking
    }

    /// Apply one generator-pool response (`ChunkStatus.FULL`'s platform
    /// half): install the converted chunk resident (light init runs
    /// here, `INITIALIZE_LIGHT` + `LIGHT`) and hand the SPAWN biome back for
    /// `NaturalSpawner.spawnMobsForChunkGeneration`.
    pub fn on_gen_resp(&mut self, resp: crate::chunkgen::GenResp) -> Vec<ReadyChunk> {
        let mut ready = Vec::new();
        match resp {
            crate::chunkgen::GenResp::Generated { chunk, entities, spawn_biome } => {
                let pos = chunk.pos;
                if self.terrain_quarantine.contains_key(&pos) {
                    // Generation raced a read that proved the stored entry
                    // unreadable: drop the generated chunk (installing or
                    // saving it would overwrite the entry under repair).
                    tracing::error!("generated chunk {pos:?} dropped: terrain entry is quarantined (unreadable)");
                    self.loading.remove(&pos);
                    self.load_priority.remove(&pos);
                    self.pregen_probes.remove(&pos);
                    self.pregen_targets.remove(&pos);
                    self.pregen_generated.remove(&pos);
                    return ready;
                }
                self.loading.remove(&pos);
                let install_prio = self
                    .load_priority
                    .remove(&pos)
                    .unwrap_or(crate::chunkio::LoadPriority::Low);
                if !self.pregen_generated.contains(&pos) {
                    self.pregen_targets.remove(&pos);
                }
                // A chunk `/pregen` asked for (probe miss kept the mark) is
                // installed as ring support: the `halo` branch of
                // `install_resident` skips the packet body, the frame job
                // and every ticking-list register, and `advance` saves it
                // once its 3×3 settles — it was never going to tick anyway.
                if self.pregen_probes.remove(&pos) {
                    self.mark_halo(pos);
                }
                // The SPAWN step payload: structure entities
                // (`ChunkStatusTasks.postLoadProtoChunk`).
                self.entity_chunks.insert(pos, EntityChunkState::Loaded(entities));
                self.entity_empty.remove(&pos);
                self.install_resident_prepared(
                    pos,
                    chunk,
                    false,
                    None,
                    Some(spawn_biome),
                    None,
                    false,
                    install_prio,
                    &mut ready,
                );
            }
            crate::chunkgen::GenResp::Failed { pos, error } => {
                tracing::error!("chunk generation {pos:?} failed: {error}");
                if self.terrain_quarantine.contains_key(&pos) {
                    self.loading.remove(&pos);
                    self.load_priority.remove(&pos);
                    self.pregen_probes.remove(&pos);
                    self.pregen_targets.remove(&pos);
                    self.pregen_generated.remove(&pos);
                    return ready;
                }
                self.loading.remove(&pos);
                let install_prio = self
                    .load_priority
                    .remove(&pos)
                    .unwrap_or(crate::chunkio::LoadPriority::Low);
                self.pregen_probes.remove(&pos);
                self.pregen_targets.remove(&pos);
                // Degrade to the pre-W9 behavior (an empty chunk) so a
                // joiner is never wedged on ungenerated terrain.
                let chunk = Chunk::new(pos, self.range);
                self.install_resident_prepared(
                    pos,
                    chunk,
                    false,
                    None,
                    None,
                    None,
                    false,
                    install_prio,
                    &mut ready,
                );
            }
        }
        ready
    }

    /// The saved ticks of the chunks that started ticking since the last call (see `installed_ticks`).
    pub fn take_installed_ticks(
        &mut self,
    ) -> Vec<(ChunkPos, Vec<mc_world::chunk::SavedTick>, Vec<mc_world::chunk::SavedTick>)> {
        std::mem::take(&mut self.installed_ticks)
    }

    #[inline]
    pub fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut LoadedChunk> {
        if !self.chunks.contains_key(&pos) && self.cold_chunks.contains(pos) {
            self.thaw_cold_chunk(pos);
        }
        self.chunks.get_mut(&pos)
    }

    /// `ChunkMap.prepareTickingChunk` gate (ChunkMap): the
    /// decorated chunks whose 3×3 is at `FULL`, promoted (status `Full`),
    /// removed from the pending set and returned in position order. Vanilla
    /// waits on `getChunkRangeFuture(chunk, 1, FULL)`: all nine chunks must
    /// hold a `FULL` chunk before the centre's replay runs, and a missing
    /// holder keeps the centre unpromoted (`UNLOADED_CHUNK_LIST_FUTURE`). A
    /// ring position that is neither resident nor in flight is requested as
    /// ring support ([`World::halo`]); the port has no holders beyond its view
    /// otherwise, so without it a view-edge chunk would replay against air.
    /// Halo chunks are never promoted themselves: vanilla holders beyond the
    /// ticket radius never reach `prepareTickingChunk`. Pending chunks evicted
    /// before promotion are dropped; their marks stay in the chunk and replay
    /// on the next load.
    pub fn take_post_process_ready(&mut self) -> Vec<ChunkPos> {
        self.take_post_process_ready_up_to(usize::MAX)
    }

    /// Budgeted [`Self::take_post_process_ready`]: promote up to `max` chunks
    /// whose 3×3 settled, in position order, and leave the rest in
    /// `post_process_pending` for the next tick. Positions that can only
    /// *stay* pending (a missing chunk evicted before promotion) are cleaned
    /// up on the way; a halo position stays pending without consuming the
    /// budget, exactly as the unbudgeted walk leaves it alone.
    ///
    /// One position that cannot promote this tick must not hide the ones
    /// behind it: vanilla asks every chunk holder independently
    /// (`ChunkMap.scheduleChunkGenerationTask` per holder —
    /// `ChunkMap`), so an unready ring neighbour of the smallest
    /// pending position never stops a larger one from replaying. The walk
    /// therefore *skips* a blocked position and keeps going, bounded by one
    /// pass over the set as it stands when the call starts (a fully blocked
    /// set costs one scan, not a spin).
    ///
    /// Returns the positions the caller must replay
    /// (`postprocess::post_process_generation`) before their ticking half
    /// runs; a caller that stops at the budget keeps the remainder queued.
    /// Total count of chunks currently ready for O(1) post-processing promotion
    /// across all priority tiers (`High` + `Mid` + `Low`).
    #[inline]
    pub fn post_process_ready_len(&self) -> usize {
        self.post_process_ready[0].len()
            + self.post_process_ready[1].len()
            + self.post_process_ready[2].len()
    }

    #[inline]
    fn is_post_process_eligible(&self, pos: ChunkPos) -> bool {
        self.chunks.contains_key(&pos)
            && (!self.halo.contains(&pos) || self.pregen_generated.contains(&pos))
    }

    #[inline]
    fn is_3x3_present(&self, pos: ChunkPos) -> bool {
        for dx in -1..=1 {
            for dz in -1..=1 {
                let n = ChunkPos::new(pos.x + dx, pos.z + dz);
                if !self.chunks.contains_key(&n)
                    && !self.cold_chunks.contains(n)
                    && !self.terrain_quarantine.contains_key(&n)
                {
                    return false;
                }
            }
        }
        true
    }

    #[inline]
    fn enqueue_post_process_ready(&mut self, pos: ChunkPos) {
        let prio = self
            .post_process_priority
            .get(&pos)
            .copied()
            .or_else(|| self.load_priority.get(&pos).copied())
            .unwrap_or(crate::chunkio::LoadPriority::Low);
        self.post_process_priority.insert(pos, prio);
        self.post_process_ready[prio.as_index()].insert(pos);
    }

    #[inline]
    fn remove_from_post_process_ready(&mut self, pos: ChunkPos) {
        if let Some(&prio) = self.post_process_priority.get(&pos) {
            self.post_process_ready[prio.as_index()].remove(&pos);
        }
    }

    fn boost_post_process_priority(&mut self, pos: ChunkPos, priority: crate::chunkio::LoadPriority) {
        if let Some(&old) = self.post_process_priority.get(&pos) {
            if priority < old {
                self.post_process_priority.insert(pos, priority);
                if self.post_process_ready[old.as_index()].remove(&pos) {
                    self.post_process_ready[priority.as_index()].insert(pos);
                }
            }
        } else {
            self.post_process_priority.insert(pos, priority);
        }
    }

    /// Evaluate whether `pos` (already in `post_process_pending`) is eligible
    /// and 3×3-complete. If not yet complete, defers the one-time missing-ring
    /// request to `post_process_needs_ring` (drained in `next_replay_budgeted`)
    /// so co-installed chunks in the same tick are never prematurely marked halo.
    fn check_post_process_readiness(&mut self, pos: ChunkPos) {
        if !self.post_process_pending.contains(&pos) {
            return;
        }
        if !self.is_post_process_eligible(pos) {
            self.remove_from_post_process_ready(pos);
            return;
        }
        if self.is_3x3_present(pos) {
            self.enqueue_post_process_ready(pos);
        } else if !self.post_process_ring_requested.contains(&pos) {
            self.post_process_needs_ring.push(pos);
        }
    }

    fn register_post_process_pending(&mut self, pos: ChunkPos, prio: crate::chunkio::LoadPriority) {
        self.post_process_pending.insert(pos);
        self.post_process_priority.insert(pos, prio);
        self.check_post_process_readiness(pos);
    }

    /// Event-driven readiness wakeup: whenever ANY chunk installs at `pos`,
    /// inspect its 3×3 neighborhood in O(1) (9 lookups) and enqueue any eligible
    /// pending neighbor whose 3×3 is now complete into `post_process_ready`.
    fn notify_chunk_installed_for_post_process(&mut self, pos: ChunkPos) {
        if self.post_process_pending.is_empty() {
            return;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                let n = ChunkPos::new(pos.x + dx, pos.z + dz);
                if self.post_process_pending.contains(&n)
                    && self.is_post_process_eligible(n)
                    && self.is_3x3_present(n)
                {
                    self.enqueue_post_process_ready(n);
                }
            }
        }
    }

    fn notify_chunk_evicted_for_post_process(&mut self, pos: ChunkPos) {
        if self.post_process_pending.remove(&pos) {
            self.remove_from_post_process_ready(pos);
            self.post_process_priority.remove(&pos);
            self.post_process_ring_requested.remove(&pos);
        }
        if self.post_process_pending.is_empty() {
            return;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let nb = ChunkPos::new(pos.x + dx, pos.z + dz);
                if self.post_process_pending.contains(&nb) {
                    self.remove_from_post_process_ready(nb);
                    self.post_process_ring_requested.remove(&nb);
                    self.post_process_needs_ring.push(nb);
                }
            }
        }
    }

    #[cfg(test)]
    fn sync_direct_test_post_process(&mut self) {
        if self.post_process_pending.len() == self.post_process_priority.len()
            && self.chunks.len() == self.last_chunks_len_for_test
        {
            return;
        }
        self.last_chunks_len_for_test = self.chunks.len();
        let pending: Vec<ChunkPos> = self.post_process_pending.iter().copied().collect();
        for pos in pending {
            self.post_process_priority
                .entry(pos)
                .or_insert(crate::chunkio::LoadPriority::Low);
            if !self.chunks.contains_key(&pos) {
                self.post_process_pending.remove(&pos);
                self.remove_from_post_process_ready(pos);
                self.post_process_priority.remove(&pos);
                self.post_process_ring_requested.remove(&pos);
                self.unmark_halo(pos);
                self.pregen_generated.remove(&pos);
                self.pregen_targets.remove(&pos);
                continue;
            }
            self.check_post_process_readiness(pos);
        }
    }

    pub fn take_post_process_ready_up_to(&mut self, max: usize) -> Vec<ChunkPos> {
        std::iter::from_fn(|| self.next_replay_budgeted(None))
            .take(max)
            .collect()
    }

    /// Pop the next ready chunk in strict priority order (`High` → `Mid` → `Low`,
    /// deterministic `ChunkPos` order within each tier) in O(log R), without
    /// scanning blocked chunks in `post_process_pending`. Guards every iteration
    /// against `budget`'s wall clock when provided.
    fn next_replay_budgeted(&mut self, budget: Option<&IoBudget>) -> Option<ChunkPos> {
        #[cfg(test)]
        self.sync_direct_test_post_process();

        while let Some(pos) = self.post_process_needs_ring.pop() {
            if let Some(b) = budget
                && !b.allows(std::time::Duration::ZERO)
            {
                self.post_process_needs_ring.push(pos);
                return None;
            }
            if !self.post_process_pending.contains(&pos) || !self.is_post_process_eligible(pos) {
                continue;
            }
            if self.is_3x3_present(pos) {
                self.enqueue_post_process_ready(pos);
            } else if self.post_process_ring_requested.insert(pos) && self.request_missing_ring(pos) {
                self.enqueue_post_process_ready(pos);
            }
        }

        loop {
            if let Some(b) = budget
                && !b.allows(std::time::Duration::ZERO)
            {
                return None;
            }
            let pos = self.post_process_ready[0]
                .pop_first()
                .or_else(|| self.post_process_ready[1].pop_first())
                .or_else(|| self.post_process_ready[2].pop_first())?;
            if !self.post_process_pending.contains(&pos) {
                self.post_process_priority.remove(&pos);
                self.post_process_ring_requested.remove(&pos);
                continue;
            }
            if !self.chunks.contains_key(&pos) {
                // Evicted before promotion: it can never promote. Its marks
                // stay in the chunk and replay on the next load.
                self.post_process_pending.remove(&pos);
                self.post_process_priority.remove(&pos);
                self.post_process_ring_requested.remove(&pos);
                self.unmark_halo(pos);
                self.pregen_generated.remove(&pos);
                self.pregen_targets.remove(&pos);
                continue;
            }
            if self.halo.contains(&pos) && !self.pregen_generated.contains(&pos) {
                continue;
            }
            // Ensure all 9 neighbors are hot (thaws any cold neighbor or
            // creates quarantine stand-ins). If a neighbor vanished in the
            // interim, re-request it once and move on to the next ready chunk.
            if !self.request_missing_ring(pos) {
                self.post_process_ring_requested.insert(pos);
                continue;
            }
            self.post_process_pending.remove(&pos);
            self.post_process_priority.remove(&pos);
            self.post_process_ring_requested.remove(&pos);
            self.pregen_generated.remove(&pos);
            self.pregen_targets.remove(&pos);
            let is_halo = self.halo.contains(&pos);
            if let Some(lc) = self.chunks.get_mut(&pos) {
                // A `/pregen`-generated chunk stays ring support (`Full` +
                // `in_halo`): it gets the replay, never the ticking half. A
                // non-halo chunk enters `Promoting` until `finish_promotions`
                // commits its ticking half after the post-replay barrier.
                lc.status = if is_halo { ChunkStatus::Full } else { ChunkStatus::Promoting };
                lc.in_halo = is_halo;
            }
            self.invalidate_ticking_chunks();
            // A `/pregen`-generated chunk is halo on purpose: it gets the
            // replay but never the ticking half (no packet body, no frame —
            // `prepareTickingChunk` without `startTickingChunk`).
            if !is_halo {
                self.promoted_pending.push_back(pos);
            } else {
                self.promotions_total += 1;
            }
            return Some(pos);
        }
    }

    /// Replay and finish a single, bounded FIFO prefix. Start with upgrades
    /// of Full halo chunks, then reserve both halves of each new admission.
    /// A slow mark may exhaust the clock, but cannot strand the chunk as
    /// Full without its saved ticks, block entities, or frame. Keep the
    /// snapshot/registration barrier after *all* replay in this pass.
    pub fn promote_ready(
        server: &mut impl crate::access::LevelAccess,
        mut budget: IoBudget,
    ) -> Vec<ReadyChunk> {
        let cost = budget.install_cost;
        let mut reserved = server.world().promoted_pending.len()
            .min(budget.installs).min(budget.affordable(cost));
        for _ in 0..reserved {
            budget.spend_install(cost);
        }
        while budget.installs > 0 && budget.allows(cost + cost) {
            // Never overtake an older upgrade, including requests made by replay.
            if server.world().promoted_pending.len() != reserved {
                break;
            }
            let Some(pos) = server.world_mut().next_replay_budgeted(Some(&budget)) else { break };
            // A pregen-only halo replays without entering `promoted_pending`
            // (no ticking half to finish), so charge only the replay half.
            let new_len = server.world().promoted_pending.len();
            let entered_fifo = new_len != reserved;
            budget.spend_install(if entered_fifo { cost + cost } else { cost });
            reserved = new_len;
            crate::postprocess::post_process_generation(server, pos);
        }
        server.world_mut().finish_promotions(reserved)
    }

    /// Commit the reserved FIFO prefix after replay. Re-checking the clock
    /// here strands Full chunks without their saved ticks, entities or frames.
    fn finish_promotions(&mut self, count: usize) -> Vec<ReadyChunk> {
        let mut out = Vec::with_capacity(count.min(self.promoted_pending.len()));
        for _ in 0..count {
            let Some(pos) = self.promoted_pending.pop_front() else { break };
            if let Some(rc) = self.on_promoted(pos) {
                out.push(rc);
            }
        }
        out
    }

    /// Whether all nine chunks of `pos`'s 3×3 are resident. A ring position
    /// that is neither resident nor in flight is requested as ring support.
    fn request_missing_ring(&mut self, pos: ChunkPos) -> bool {
        let mut settled = true;
        for dx in -1..=1 {
            for dz in -1..=1 {
                let n = ChunkPos::new(pos.x + dx, pos.z + dz);
                if self.cold_chunks.contains(n) {
                    self.thaw_cold_chunk(n);
                }
                if self.chunks.contains_key(&n) {
                    continue;
                }
                if self.terrain_quarantined(n) {
                    // A failed pregen probe did not install a stand-in. Its
                    // neighbours must still be able to finish their ring.
                    let mut stand_in = Chunk::new(n, self.range);
                    stand_in.replaceable = true;
                    self.mark_halo(n);
                    self.insert_offline_chunk(stand_in);
                    continue;
                }
                settled = false;
                self.view_loads.remove(&n);
                if !self.loading.contains(&n) {
                    // A chunk holding a FORCED ticket ticks at its own chunk,
                    // so loading it as this chunk's ring must not mark it
                    // ring support — it would install unpromoted and stay
                    // halo behind the residency short-circuit of the
                    // `/forceload add` that owns it.
                    if !self.force_loaded.contains(&n) {
                        self.mark_halo(n);
                    }
                    if self.pregen_targets.contains(&pos) {
                        self.pregen_targets.insert(n);
                    }
                    self.load_chunk_with_priority(n, crate::chunkio::LoadPriority::Mid);
                }
            }
        }
        settled
    }

    /// Install an already-built chunk as resident with block state only: no
    /// light init, packet prebuild or entity hand-over. For offline hosts
    /// that replay block updates over a set of proto chunks (the worldgen
    /// diff harness); the server installs through `install_resident`.
    pub fn insert_offline_chunk(&mut self, mut chunk: Chunk) {
        let pos = chunk.pos;
        self.index_pending_tick_keys(pos, &chunk);
        self.assign_cache_instance(&mut chunk);
        // Offline hosts run the replay explicitly (`OfflineLevel::promote_all`),
        // so the chunk is promoted from the start.
        self.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: self.halo.contains(&pos) });
        #[cfg(test)]
        {
            self.last_chunks_len_for_test = self.chunks.len();
        }
        self.notify_chunk_installed_for_post_process(pos);
        self.invalidate_ticking_chunks();
    }

    /// Like [`Self::insert_offline_chunk`], taking pre-built [`PendingTickKeys`]
    /// (computed in parallel by offline `beichen-pregen`) and skipping the unused
    /// live-server post-process readiness queue updates.
    pub(crate) fn insert_offline_chunk_preindexed(
        &mut self,
        mut chunk: Chunk,
        keys: Option<crate::ticks::PendingTickKeys>,
    ) {
        let pos = chunk.pos;
        match keys {
            Some(k) if !k.is_empty() => {
                self.pending_tick_keys.insert(pos, k);
            }
            _ => {
                self.pending_tick_keys.remove(&pos);
            }
        }
        self.assign_cache_instance(&mut chunk);
        self.chunks.insert(
            pos,
            LoadedChunk {
                chunk,
                unviewed_ticks: 0,
                status: ChunkStatus::Full,
                in_halo: self.halo.contains(&pos),
            },
        );
        #[cfg(test)]
        {
            self.last_chunks_len_for_test = self.chunks.len();
        }
        self.invalidate_ticking_chunks();
    }

    // The offline flood sees an already generated neighbourhood. Reloaded
    // chunks must expose the same sky sources as resident protos before
    // any neighbour is initialized. Do not do this on live chunk installs.
    fn prepare_offline_sky(chunk: &mut Chunk, has_sky: bool) {
        if has_sky {
            chunk.ensure_sky_sources();
        } else {
            for layer in chunk.light.iter_mut() {
                layer.sky = mc_world::light::LightData::Empty;
            }
        }
    }

    /// `ThreadedLevelLightEngine.initializeLight` + `lightChunk` over every
    /// resident chunk, for the worldgen diff harness's offline replay
    /// (`worldgen_replay`): vanilla promotes a generated chunk only after the
    /// LIGHT statuses, so `LevelChunk.postProcessGeneration`'s shape checks
    /// (`MushroomBlock.canSurvive`'s `getRawBrightness`, `MushroomBlock`)
    /// read a flood-filled light map, not the absent-row defaults.
    ///
    /// `has_sky` is the dimension type's flag: without a sky layer the sky
    /// rows are `Empty` (light 0), because an `Absent` row reads as 15 in
    /// [`crate::blocks`]' brightness helpers. The engine floods from the
    /// blocks the chunks hold, which are final after decoration.
    pub fn initialize_offline_light(&mut self, has_sky: bool) {
        self.light = mc_world::light::LevelLightEngine::new(true, has_sky);
        self.light.set_track_affected(false);
        let mut keys = Vec::with_capacity(self.chunks.len());
        for (&pos, lc) in self.chunks.iter_mut_dense() {
            Self::prepare_offline_sky(&mut lc.chunk, has_sky);
            keys.push(pos);
        }
        keys.sort_unstable();
        for pos in keys {
            self.run_light_init(pos, false, None);
        }
    }

    /// Initialize offline light only across `positions` (already sorted by caller),
    /// rather than flooding every resident chunk. Used by `beichen-pregen` to pre-light
    /// only the 3×3 neighborhood of chunks carrying marked cave mushrooms before
    /// `post_process_generation` runs.
    pub fn initialize_offline_light_subset(&mut self, positions: &[ChunkPos], has_sky: bool) {
        self.light = mc_world::light::LevelLightEngine::new(true, has_sky);
        self.light.set_track_affected(false);
        self.light.set_track_dirty(false);
        for &pos in positions {
            if let Some(lc) = self.chunks.get_mut(&pos) {
                Self::prepare_offline_sky(&mut lc.chunk, has_sky);
            }
        }
        let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
        let mut world = EngineWorld { chunks };
        for &pos in positions {
            if world.chunks.contains_key(&pos) {
                light.initialize_chunk(&mut world, pos, false);
            }
        }
        while light.has_light_work() {
            light.run_updates(&mut world);
        }
    }

    /// `dimensionType().hasSkyLight` — `false` drops the whole sky engine
    /// (`ChunkMap`, the Nether); `light_glue` sends no sky bits
    /// then (`ClientboundLightUpdatePacketData.prepareSectionData` reads
    /// the dummy listener).
    pub fn has_sky_light(&self) -> bool {
        self.has_skylight
    }

    /// `Level.getBrightness(LightLayer.SKY, pos)` (`BlockAndLightGetter`):
    /// `SkyLightSectionStorage.getLightValue` (`SkyLightSectionStorage`).
    /// A section with a stored layer reads the true local coordinate; a
    /// section with no row walks up to the first layer above and reads its
    /// bottom row (`BlockPos.getFlatIndex`, `BlockPos`), and a
    /// column above all stored data reads 15. Light reads in vanilla are
    /// plain `&self` methods on the storage (`LayerLightSectionStorage.getDataLayer`,
    /// ), so the engine exposes the same read through
    /// [`mc_world::light::LightChunkView`].
    #[inline]
    pub fn sky_light_at(&self, pos: BlockPos) -> i32 {
        self.light.sky_light_at(&EngineWorldRef { chunks: &self.chunks }, pos)
    }

    /// `Level.getBrightness(LightLayer.BLOCK, pos)` (`BlockAndLightGetter`):
    /// `BlockLightSectionStorage.getLightValue` — a section with no stored
    /// layer reads 0.
    #[inline]
    pub fn block_light_at(&self, pos: BlockPos) -> i32 {
        self.light.block_light_at(&EngineWorldRef { chunks: &self.chunks }, pos)
    }

    /// `Level.skyDarken` (`Level`, field read by `Level.getSkyDarken`,
    /// ): `(int)(15.0F - environmentAttributes.getDimensionValue(SKY_LIGHT_LEVEL))`.
    ///
    /// The attribute is layered, and two of its layers are weather. The constant base is
    /// `EnvironmentAttributes.SKY_LIGHT_LEVEL`'s 15.0 default (`EnvironmentAttributes`),
    /// the timeline layer multiplies it by the keyframed factor of the overworld day track
    /// `minecraft:gameplay/sky_light_level` (`data/minecraft/timeline/day.json`: 1.0 by day,
    /// 0.26666668 at night, linear at dusk/dawn), and then `WeatherAttributes.addLayer` blends the
    /// result toward 4.0 by rain (`FloatWithAlpha(4.0, 0.3125)`, `WeatherAttributes`) and
    /// again by thunder (`FloatWithAlpha(4.0, 0.52734375)`). The blend weights are
    /// `thunderLevel * rainLevel` for thunder and `rainLevel - thunder` for rain over the eased
    /// levels (`Level` for both) and each step is `Mth.lerp` under the attribute's
    /// `ALPHA_BLEND` modifier (`FloatModifier`, read at `WeatherAttributes`).
    /// All of it only exists when `Level.canHaveWeather()` (`EnvironmentAttributeSystem`),
    /// i.e. a dimension that can never rain keeps the clear-sky number.
    ///
    /// Feeds `LevelReader.getMaxLocalRawBrightness(pos)` =
    /// `getRawBrightness(pos, getSkyDarken())` (`LevelReader`), the effective sky
    /// brightness of `LevelReader` and every gameplay gate on the value
    /// (`PhantomSpawner`'s `>= 5`, `Level.isDarkOutside`'s `>= 4`, …), which is why
    /// the weather lives here and not in one caller.
    ///
    /// Vanilla caches this per level tick (`Level.updateSkyBrightness`,
    /// `ServerLevel`). Cache by the live clock/weather inputs instead
    /// of a tick stamp: normal ticks evaluate once per level, while mid-tick
    /// time/weather writes still become visible immediately.
    pub fn sky_darken(&self) -> i32 {
        thread_local! {
            static SKY_DARKEN_CACHE: Cell<Option<((i64, u32, u32, bool), i32)>> =
                const { Cell::new(None) };
        }
        let t = self.level_dat.time_of_day.rem_euclid(24000);
        let key = (t, self.rain_level.to_bits(), self.thunder_level.to_bits(), self.can_have_weather);
        if let Some((cached_key, value)) = SKY_DARKEN_CACHE.with(|c| c.get()) {
            if cached_key == key {
                return value;
            }
        }
        // The 15.0 default times the day track's factor (`multiply`): the timeline layer
        // (`environment::day_float`) holds the keyframes and the ramp.
        let mut sky_light_level = crate::environment::day_float("gameplay/sky_light_level", t, 15.0);
        if self.can_have_weather {
            // `WeatherAttributes.addLayer`: rain first, then thunder, each `Mth.lerp` toward the
            // layer's own `FloatWithAlpha(4.0, alpha)` value.
            let thunder = self.thunder_level * self.rain_level;
            let rain = self.rain_level - thunder;
            if rain > 0.0 {
                let rain_value = mth::lerp_f32(0.3125, sky_light_level, 4.0);
                sky_light_level = mth::lerp_f32(rain, sky_light_level, rain_value);
            }
            if thunder > 0.0 {
                let thunder_value = mth::lerp_f32(0.52734375, sky_light_level, 4.0);
                sky_light_level = mth::lerp_f32(thunder, sky_light_level, thunder_value);
            }
        }
        let value = (15.0f32 - sky_light_level) as i32;
        SKY_DARKEN_CACHE.with(|c| c.set(Some((key, value))));
        value
    }

    /// `Level.canHaveWeather`'s dimension half (`Level`): the dimension type has sky
    /// light and no ceiling, and the dimension is not `minecraft:the_end`. `true` for a key that is
    /// not a dimension type (`DimensionSpec::for_dimension` answers overworld values for those).
    ///
    /// `World::open_at` applies this to the level folder's own dimension key — `dimensions/<ns>/<path>`
    /// for a sub-dimension, `minecraft:overworld` for the world root.
    pub fn can_have_weather_of(dimension: &str) -> bool {
        let spec = crate::dimension::DimensionSpec::for_dimension(dimension);
        spec.has_skylight && !spec.has_ceiling && dimension != "minecraft:the_end"
    }

    /// The dimension key a level folder belongs to: `minecraft:overworld` for the world root, and
    /// `<namespace>:<path>` for the `<root>/dimensions/<namespace>/<path>` folder of a
    /// sub-dimension (`LevelStorageSource.getDimensionPath`; the only two shapes
    /// [`World::open_at`]'s callers pass).
    fn dimension_key_of(dir: &Path) -> String {
        let path = dir.file_name().and_then(|p| p.to_str());
        let namespace = dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|p| p.to_str());
        let is_dimension_folder = dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .and_then(|p| p.to_str())
            == Some("dimensions");
        match (is_dimension_folder, namespace, path) {
            (true, Some(namespace), Some(path)) => format!("{namespace}:{path}"),
            _ => "minecraft:overworld".to_string(),
        }
    }

    /// `Level.getBlockState` — `AIR` outside loaded chunks / outside build
    /// height (vanilla `isOutsideBuildHeight` returns air).
    #[inline]
    pub fn block_state(&self, pos: BlockPos) -> BlockState {
        self.loaded_block_state(pos).unwrap_or(BlockState::AIR)
    }

    /// `None` means the column isn't resident, not that a remembered block
    /// was removed. Never load a chunk to answer an AI validation query.
    #[inline]
    pub fn loaded_block_state(&self, pos: BlockPos) -> Option<BlockState> {
        if !self.range.contains_y(pos.y) {
            return Some(BlockState::AIR);
        }
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        if let Some(lc) = self.chunks.get(&cp) {
            return Some(lc.chunk.get_block(pos));
        }
        if !self.cold_chunks.is_empty()
            && let Some(cold) = self.cold_chunks.get(cp)
        {
            return Some(cold.read_block(pos));
        }
        None
    }

    /// Write a block and synchronize its block entity without running the
    /// live level's removal/placement hooks. Also invalidates the cached packet.
    ///
    /// Light bookkeeping is *queued* here (`checkBlock` + sky-source
    /// maintenance, `LevelChunk`) exactly like vanilla: the
    /// propagation itself is deferred to [`World::tick_light`]
    /// (`ThreadedLevelLightEngine.runLightUpdates` runs off the write
    /// path in vanilla — the old per-write `run_updates` paid a full BFS
    /// plus a `sweep_removed` bookkeeping scan for EVERY block, which is
    /// what made bulk fills cost ~57 µs/write). Final light state after
    /// the next `tick_light` is identical: `checkNode` reads post-write
    /// states and propagation is monotone.
    pub fn set_block(&mut self, pos: BlockPos, state: BlockState) -> bool {
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        if !self.chunks.contains_key(&cp) && self.cold_chunks.contains(cp) {
            self.thaw_cold_chunk(cp);
        }
        let previous_id = self.block_entity_id(pos);
        let Some(old) = self.write_block(pos, state, false) else { return false };
        self.sync_be_lists(pos, old, state, previous_id);
        true
    }

    /// Write the new section state, heightmaps and lighting work, leaving
    /// the old block entity intact for the live level's removal hook
    /// (`LevelChunk`).
    pub fn write_block_state(&mut self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        self.write_block(pos, state, true)
    }

    fn write_block(&mut self, pos: BlockPos, state: BlockState, defer_block_entity: bool) -> Option<BlockState> {
        if !self.range.contains_y(pos.y) {
            return None;
        }
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        if !self.chunks.contains_key(&cp) && self.cold_chunks.contains(cp) {
            self.thaw_cold_chunk(cp);
        }
        if !self.cold_chunks.is_empty() {
            let lx = pos.x & 15;
            let lz = pos.z & 15;
            if lx == 0 { self.thaw_cold_chunk(ChunkPos::new(cp.x - 1, cp.z)); }
            if lx == 15 { self.thaw_cold_chunk(ChunkPos::new(cp.x + 1, cp.z)); }
            if lz == 0 { self.thaw_cold_chunk(ChunkPos::new(cp.x, cp.z - 1)); }
            if lz == 15 { self.thaw_cold_chunk(ChunkPos::new(cp.x, cp.z + 1)); }
        }
        // Arena block journal (meetups cell reuse): snapshot the first write
        // to each position so the round's leftovers can be undone when the
        // cell is consumed. One region test + one map probe per write while
        // a round is active; no cost otherwise.
        if self.journal.wants(pos) {
            self.persist_live_block_entity(pos);
            let old = self.block_state(pos);
            let be = self.block_entity(pos).cloned();
            self.journal.record(pos, old, be);
        }
        let (old, now_empty) = {
            let lc = self.chunks.get_mut(&cp)?;
            let old = if defer_block_entity {
                lc.chunk.write_block_state(pos, state)?
            } else {
                lc.chunk.set_block(pos, state)?
            };
            // Read section emptiness while we still have the resident chunk.
            let now_empty = lc
                .chunk
                .section_index(pos.y)
                .and_then(|i| lc.chunk.sections[i].as_ref())
                .is_none_or(|s| s.has_only_air());
            (old, now_empty)
        };
        if old != state {
            self.wake_hoppers_near(pos);
            if self.replay_deltas.active() {
                if !is_replay_visual_noop(old, state) {
                    self.replay_deltas.record(pos.x, pos.y, pos.z, old.0, state.0);
                }
            } else if !self.pre_match_modified_chunks.contains(&cp)
                && self.pre_match_modified_chunks.len() < 4_096
            {
                self.pre_match_modified_chunks.insert(cp);
            }
        }
        // `LevelChunk.setBlockState` light half (LevelChunk):
        // queue `checkBlock` (+ sky sources) when light properties differ,
        // plus `updateSectionStatus` when the section's emptiness flipped.
        let now_nonempty = !now_empty;
        let delta: i32 = (!state.is_air()) as i32 - (!old.is_air()) as i32;
        let was_empty = (now_nonempty as i32 - delta) == 0;
        let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
        let mut world = EngineWorld { chunks };
        light.on_block_change(&mut world, pos, old, state);
        if was_empty != now_empty {
            light.update_section_status(&mut world, pos, now_empty);
        }
        Some(old)
    }

    /// Batched `Level.setBlock` for bulk writes (the meetups water fill,
    /// journal restore): one chunk-map probe + one journal check per op,
    /// light queueing identical to [`World::set_block`], propagation
    /// deferred to the next [`World::tick_light`] — the exact vanilla
    /// split (`LevelChunk.setBlockState` queues, `runLightUpdates` runs
    /// outside the write loop). Positions are applied in argument order;
    /// returns the positions that actually changed (same `bool` as
    /// `set_block`, in input order, deduplicated by the caller's ops).
    pub fn set_blocks(&mut self, ops: impl IntoIterator<Item = (BlockPos, BlockState)>) -> Vec<BlockPos> {
        self.set_blocks_impl(ops, true)
    }

    /// Batched `set_block` that **never journals** — for the arena fill and
    /// its refill: those writes are the cell's own furniture, not round
    /// leftovers, and `journal_restore` explicitly skips them (a non-solid
    /// original inside the fill band belongs to the fill job). Recording
    /// them first was not free: one cell's fill is ~240k positions, several
    /// times the old 65,536-entry journal cap, so the water fill of a round's first
    /// arm filled the journal to its cap and the round's real leftovers
    /// (pedestals, chests, player place/break) were then recorded only
    /// until the cap — the restore came back short
    /// (`block journal: 65536 entries reached`, staging soak 2026-10-21).
    pub fn set_blocks_unjournaled(
        &mut self,
        ops: impl IntoIterator<Item = (BlockPos, BlockState)>,
    ) -> Vec<BlockPos> {
        self.set_blocks_impl(ops, false)
    }

    fn set_blocks_impl(
        &mut self,
        ops: impl IntoIterator<Item = (BlockPos, BlockState)>,
        journaled: bool,
    ) -> Vec<BlockPos> {
        let journal_active = journaled && self.journal.active();
        let range = self.range;
        let mut raw_ops: Vec<(BlockPos, BlockState)> = Vec::new();
        for (pos, state) in ops {
            if !range.contains_y(pos.y) {
                continue;
            }
            if journal_active && self.journal.wants(pos) {
                let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
                if !self.chunks.contains_key(&cp) && self.cold_chunks.contains(cp) {
                    self.thaw_cold_chunk(cp);
                }
                self.persist_live_block_entity(pos);
                let old = self.block_state(pos);
                let be = self.block_entity(pos).cloned();
                self.journal.record(pos, old, be);
            }
            raw_ops.push((pos, state));
        }
        if raw_ops.is_empty() {
            return Vec::new();
        }

        // Group ops by chunk (preserving per-chunk relative order and original
        // index for exact input-order return), eliminating per-block chunk map
        // lookups, redundant heightmap rescans, and redundant cache invalidations.
        let mut chunk_order: Vec<ChunkPos> = Vec::new();
        let mut by_chunk: FxHashMap<ChunkPos, Vec<(usize, BlockPos, BlockState)>> = FxHashMap::default();
        let mut last_cp: Option<ChunkPos> = None;
        for (orig_idx, (pos, state)) in raw_ops.into_iter().enumerate() {
            let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
            if last_cp != Some(cp) {
                last_cp = Some(cp);
                if !by_chunk.contains_key(&cp) {
                    chunk_order.push(cp);
                }
            }
            by_chunk.entry(cp).or_default().push((orig_idx, pos, state));
        }

        let mut changed_all: Vec<(usize, BlockPos, BlockState, BlockState, Option<u64>)> = Vec::new();
        let mut be_sync_list: Vec<(BlockPos, BlockState, BlockState, Option<u64>)> = Vec::new();
        let mut section_status_flips: Vec<(BlockPos, bool)> = Vec::new();
        let has_hoppers = !self.hopper_sleeping.is_empty();
        let replay_active = self.replay_deltas.active();
        let min_sec = range.min_section();
        let sec_count = range.section_count();

        for cp in chunk_order {
            let Some(chunk_ops) = by_chunk.remove(&cp) else {
                continue;
            };
            if !self.chunks.contains_key(&cp) && self.cold_chunks.contains(cp) {
                self.thaw_cold_chunk(cp);
            }
            if !self.cold_chunks.is_empty() {
                self.thaw_cold_3x3(cp);
            }
            let Some(lc) = self.chunks.get_mut(&cp) else {
                continue;
            };
            let chunk = &mut lc.chunk;
            let chunk_had_bes = !chunk.block_entities.is_empty();
            let mut before_empty_mask = 0u64;
            for s_idx in 0..sec_count.min(64) {
                if chunk.sections[s_idx].as_deref().is_none_or(|s| s.has_only_air()) {
                    before_empty_mask |= 1u64 << s_idx;
                }
            }

            let mut dirty_cols = [0u64; 4];
            let mut col_lo = [i32::MAX; 256];
            let mut col_hi = [i32::MIN; 256];
            let mut dirty_sections = 0u64;
            let mut any_changed = false;

            for (orig_idx, pos, state) in chunk_ops {
                let Some(s_idx) = chunk.section_index(pos.y) else {
                    continue;
                };
                let lx = (pos.x & 15) as usize;
                let ly = (pos.y & 15) as usize;
                let lz = (pos.z & 15) as usize;

                let cur_state = match chunk.sections[s_idx].as_deref() {
                    None => {
                        if state.is_air() {
                            continue;
                        }
                        BlockState::AIR
                    }
                    Some(sec) => {
                        if sec.has_only_air() && state.is_air() {
                            continue;
                        }
                        let cur = sec.get_block(lx, ly, lz);
                        if cur == state {
                            continue;
                        }
                        cur
                    }
                };

                let involves_be = chunk_had_bes
                    || cur_state.physics().has_block_entity
                    || state.physics().has_block_entity;
                let previous_id = if involves_be { chunk.block_entity_id(pos) } else { None };

                let old = if cur_state.physics().has_block_entity || state.physics().has_block_entity {
                    let Some(o) = chunk.set_block(pos, state) else {
                        continue;
                    };
                    o
                } else {
                    let section = chunk.ensure_section_mut(s_idx);
                    let o = section.set_block(lx, ly, lz, state);
                    if o == state {
                        continue;
                    }
                    o
                };

                any_changed = true;
                if s_idx < 64 {
                    dirty_sections |= 1u64 << s_idx;
                }
                let col_idx = (lz << 4) | lx;
                dirty_cols[col_idx >> 6] |= 1u64 << (col_idx & 63);
                if pos.y < col_lo[col_idx] {
                    col_lo[col_idx] = pos.y;
                }
                if pos.y > col_hi[col_idx] {
                    col_hi[col_idx] = pos.y;
                }

                changed_all.push((orig_idx, pos, old, state, previous_id));
                if involves_be || previous_id.is_some() {
                    be_sync_list.push((pos, old, state, previous_id));
                }
            }

            if !any_changed {
                continue;
            }

            let mut sm = dirty_sections;
            while sm != 0 {
                let s_idx = sm.trailing_zeros() as usize;
                sm &= sm - 1;
                if s_idx < 32 {
                    let ticking = chunk.sections[s_idx]
                        .as_deref()
                        .is_some_and(|s| s.is_randomly_ticking());
                    if ticking {
                        chunk.random_tick_section_mask |= 1u32 << s_idx;
                    } else {
                        chunk.random_tick_section_mask &= !(1u32 << s_idx);
                    }
                }
                let was_empty = ((before_empty_mask >> s_idx) & 1) != 0;
                let now_empty = chunk.sections[s_idx]
                    .as_deref()
                    .is_none_or(|s| s.has_only_air());
                if was_empty != now_empty {
                    section_status_flips.push((
                        BlockPos::new(cp.x << 4, (min_sec + s_idx as i32) << 4, cp.z << 4),
                        now_empty,
                    ));
                }
            }

            let sections = &chunk.sections;
            for (word_idx, &word_val) in dirty_cols.iter().enumerate() {
                let mut w = word_val;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let col_idx = (word_idx << 6) | bit;
                    let lx = col_idx & 15;
                    let lz = col_idx >> 4;
                    let hi = col_hi[col_idx];
                    let lo = col_lo[col_idx];
                    for (m, &kind) in chunk.heightmaps.iter_mut().zip(mc_world::heightmap::HEIGHTMAP_KINDS.iter()) {
                        let fa = m.first_available(lx, lz);
                        if hi < fa - 1 {
                            continue;
                        }
                        if hi >= fa {
                            let mut raised = false;
                            for sy in (fa..=hi).rev() {
                                let st = mc_world::chunk::Chunk::get_block_in_sections(
                                    sections,
                                    range,
                                    BlockPos::new(lx as i32, sy, lz as i32),
                                );
                                if kind.counts_block(st) {
                                    m.update(lx, sy, lz, st, kind, |x, y, z| {
                                        mc_world::chunk::Chunk::get_block_in_sections(
                                            sections,
                                            range,
                                            BlockPos::new(x, y, z),
                                        )
                                    });
                                    raised = true;
                                    break;
                                }
                            }
                            if !raised && lo <= fa - 1 && fa > range.min_y {
                                let st = mc_world::chunk::Chunk::get_block_in_sections(
                                    sections,
                                    range,
                                    BlockPos::new(lx as i32, fa - 1, lz as i32),
                                );
                                if !kind.counts_block(st) {
                                    m.update(lx, fa - 1, lz, st, kind, |x, y, z| {
                                        mc_world::chunk::Chunk::get_block_in_sections(
                                            sections,
                                            range,
                                            BlockPos::new(x, y, z),
                                        )
                                    });
                                }
                            }
                        } else if lo <= fa - 1 && fa > range.min_y {
                            let st = mc_world::chunk::Chunk::get_block_in_sections(
                                sections,
                                range,
                                BlockPos::new(lx as i32, fa - 1, lz as i32),
                            );
                            if !kind.counts_block(st) {
                                m.update(lx, fa - 1, lz, st, kind, |x, y, z| {
                                    mc_world::chunk::Chunk::get_block_in_sections(
                                        sections,
                                        range,
                                        BlockPos::new(x, y, z),
                                    )
                                });
                            }
                        }
                    }
                }
            }
            chunk.invalidate_cache();

            if !replay_active
                && !self.pre_match_modified_chunks.contains(&cp)
                && self.pre_match_modified_chunks.len() < 4_096
            {
                self.pre_match_modified_chunks.insert(cp);
            }
        }

        if changed_all.is_empty() {
            return Vec::new();
        }

        if changed_all.len() > 1 {
            changed_all.sort_unstable_by_key(|e| e.0);
        }

        if has_hoppers || replay_active {
            for &(_, pos, old, state, _) in &changed_all {
                if old != state {
                    if has_hoppers {
                        self.wake_hoppers_near(pos);
                    }
                    if replay_active && !is_replay_visual_noop(old, state) {
                        self.replay_deltas.record(pos.x, pos.y, pos.z, old.0, state.0);
                    }
                }
            }
        }

        {
            let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
            let mut world = EngineWorld { chunks };
            for &(sec_pos, now_empty) in &section_status_flips {
                light.update_section_status(&mut world, sec_pos, now_empty);
            }
            for &(_, pos, old, state, _) in &changed_all {
                light.on_block_change(&mut world, pos, old, state);
            }
        }

        for (pos, old, state, previous_id) in be_sync_list {
            self.sync_be_lists(pos, old, state, previous_id);
        }

        changed_all.into_iter().map(|(_, pos, _, _, _)| pos).collect()
    }

    /// Arm the arena block journal for `region` — see [`crate::journal`].
    /// Called by a mode (meetups: the round cell) at round start; every
    /// block write inside the region records its first-write original.
    pub fn journal_begin(&mut self, region: crate::journal::JournalRegion) {
        self.journal.begin(region);
    }

    /// Start a journal restore: take every recorded original (positions inside
    /// `exclude` are left alone — the arena's water-fill band belongs to the fill
    /// job) and disarm the journal. The originals are queued and written by
    /// [`Self::journal_restore_step`], so the caller can pace them. Returns how many
    /// originals were queued.
    pub fn journal_restore_begin(&mut self, exclude: crate::journal::JournalRegion) -> usize {
        let entries = self.journal.take_excluding(exclude);
        let n = entries.len();
        self.journal_restore_queue.extend(entries);
        n
    }

    /// Write up to `max` queued originals back and return the positions actually
    /// touched, so the caller can queue client updates for them. A queued original
    /// is written as one `set_blocks` batch; its block entity (if it had one) is
    /// restored verbatim after the write, since the write may create a default.
    ///
    /// An original is written only into a loaded chunk. The pass stops at the first queued original whose chunk is not resident:
    /// that original and the rest stay queued (nothing is dropped), and its chunk is force-loaded and pinned until the queue
    /// drains, so a later pass finds it resident. Before, a write into an unloaded chunk was a no-op and the original was
    /// dropped, so the arena cell kept the round's leftover (review #6).
    pub fn journal_restore_step(&mut self, max: usize) -> Vec<BlockPos> {
        let mut entries: Vec<(BlockPos, crate::journal::JournalEntry)> = Vec::new();
        while entries.len() < max {
            let Some(&(pos, _)) = self.journal_restore_queue.front() else { break };
            let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
            if self.chunk(cp).is_none() {
                if self.force_loaded_mode.insert(cp) {
                    self.journal_restore_pinned.insert(cp);
                }
                self.request_load(cp);
                break;
            }
            entries.extend(self.journal_restore_queue.pop_front());
        }
        if self.journal_restore_queue.is_empty() {
            for cp in self.journal_restore_pinned.drain() {
                self.force_loaded_mode.remove(&cp);
            }
        }
        if entries.is_empty() {
            return Vec::new();
        }
        let bes: Vec<(BlockPos, mc_nbt::Compound)> = entries
            .iter()
            .filter_map(|(p, e)| e.be.clone().map(|t| (*p, t)))
            .collect();
        let changed: FxHashSet<BlockPos> = self
            .set_blocks(entries.iter().map(|(p, e)| (*p, e.state)))
            .into_iter()
            .collect();
        // Newest-first: the batch's skeletons were pushed in `entries` order and the typed-list lookup
        // searches from the back, so each replacement finds its entry at once.
        for (pos, tag) in bes.into_iter().rev() {
            // The write above may have created a default BE; the stored
            // original replaces it verbatim and re-registers its runtime.
            self.replace_block_entity(pos, tag, BlockEntityLoad::Fresh);
        }
        let mut written = Vec::with_capacity(entries.len());
        for (pos, entry) in entries {
            if changed.contains(&pos) || entry.be.is_some() {
                written.push(pos);
            }
        }
        written
    }

    /// Restore the whole journal in one call: [`Self::journal_restore_begin`] then a
    /// step over everything it queued. The server paces the step per tick instead;
    /// this is the synchronous form for callers that need the restore finished now.
    pub fn journal_restore(&mut self, exclude: crate::journal::JournalRegion) -> Vec<BlockPos> {
        self.journal_restore_begin(exclude);
        let all = self.journal_restore_queue.len();
        self.journal_restore_step(all)
    }

    /// Remove the old block entity after its live hooks have read it
    /// (`LevelChunk`).
    pub fn remove_replaced_block_entity(&mut self, pos: BlockPos, old: BlockState) {
        self.remove_live_block_entity(pos, old);
        if let Some(lc) = self.chunks.get_mut(&ChunkPos::new(pos.x >> 4, pos.z >> 4)) {
            lc.chunk.remove_block_entity(pos);
        }
    }

    /// Finish the live level write once `onPlace` leaves the requested block
    /// kind in the section (`LevelChunk`).
    pub fn ensure_placed_block_entity(&mut self, pos: BlockPos, old: BlockState, state: BlockState) {
        let Some(lc) = self.chunks.get_mut(&ChunkPos::new(pos.x >> 4, pos.z >> 4)) else { return };
        if lc.chunk.ensure_block_entity(pos, state) || old.block() != state.block() {
            self.ensure_live_block_entity(pos, state);
        }
    }

    /// `LevelChunk`:
    /// retire only the old block entity's live projection and listener.
    fn remove_live_block_entity(&mut self, pos: BlockPos, old: BlockState) {
        let Some(kind) = old.block().block_entity_type() else {
            // The registry cannot construct the moved state of a piston, so
            // its live entry is attached separately by the piston code.
            if crate::blocks::piston::is_moving(old) {
                self.remove_moving_piston(pos);
            }
            return;
        };
        match kind {
            "minecraft:brewing_stand" => self.remove_brewing_stand(pos),
            "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => self.remove_furnace(pos),
            "minecraft:campfire" => self.remove_campfire(pos),
            "minecraft:shulker_box" => self.remove_shulker_box(pos),
            "minecraft:mob_spawner" => self.remove_spawner(pos),
            "minecraft:trial_spawner" => self.remove_trial_spawner(pos),
            "minecraft:vault" => self.remove_vault(pos),
            "minecraft:creaking_heart" => self.remove_creaking_heart(pos),
            "minecraft:decorated_pot" => self.remove_decorated_pot(pos),
            "minecraft:beehive" => self.remove_beehive(pos),
            "minecraft:beacon" => self.remove_beacon(pos),
            "minecraft:conduit" => self.remove_conduit(pos),
            "minecraft:daylight_detector" => self.remove_daylight_detector(pos),
            "minecraft:hopper" => self.remove_hopper(pos),
            "minecraft:crafter" => self.remove_crafter(pos),
            "minecraft:command_block" => self.remove_command_block(pos),
            "minecraft:end_gateway" => self.remove_end_gateway(pos),
            "minecraft:jukebox" => self.remove_jukebox(pos),
            "minecraft:lectern" => self.remove_lectern(pos),
            "minecraft:chiseled_bookshelf" => self.remove_chiseled_bookshelf(pos),
            "minecraft:brushable_block" => self.remove_brushable(pos),
            "minecraft:shelf" => self.remove_shelf(pos),
            "minecraft:potent_sulfur" => self.remove_potent_sulfur(pos),
            "minecraft:sculk_sensor" | "minecraft:calibrated_sculk_sensor" => {
                self.remove_sculk_sensor(pos, kind == crate::sculk_sensor::CALIBRATED_SENSOR);
            }
            "minecraft:sculk_shrieker" => self.remove_sculk_shrieker(pos),
            "minecraft:sculk_catalyst" => self.remove_sculk_catalyst(pos),
            _ => {}
        }
    }

    /// `LevelChunk`:
    /// start the replacement's live projection from its new compound.
    fn ensure_live_block_entity(&mut self, pos: BlockPos, state: BlockState) {
        let Some(kind) = state.block().block_entity_type() else { return };
        match kind {
            "minecraft:brewing_stand" => self.ensure_brewing_stand(pos),
            "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => self.ensure_furnace(pos),
            "minecraft:campfire" => self.ensure_campfire(pos),
            "minecraft:shulker_box" => self.ensure_shulker_box(pos),
            "minecraft:mob_spawner" => self.ensure_spawner(pos),
            "minecraft:trial_spawner" => self.ensure_trial_spawner(pos),
            "minecraft:vault" => self.ensure_vault(pos),
            "minecraft:creaking_heart" => self.ensure_creaking_heart(pos),
            "minecraft:decorated_pot" => self.ensure_decorated_pot(pos),
            "minecraft:beehive" => self.ensure_beehive(pos),
            "minecraft:beacon" => self.ensure_beacon(pos),
            "minecraft:conduit" => self.ensure_conduit(pos),
            "minecraft:daylight_detector" => self.ensure_daylight_detector(pos),
            "minecraft:hopper" => self.ensure_hopper(pos),
            "minecraft:crafter" => self.ensure_crafter(pos),
            "minecraft:command_block" => self.ensure_command_block(pos),
            "minecraft:end_gateway" => self.ensure_end_gateway(pos),
            "minecraft:jukebox" => self.ensure_jukebox(pos),
            "minecraft:lectern" => self.ensure_lectern(pos),
            "minecraft:chiseled_bookshelf" => self.ensure_chiseled_bookshelf(pos),
            "minecraft:brushable_block" => self.ensure_brushable(pos),
            "minecraft:shelf" => self.ensure_shelf(pos),
            "minecraft:potent_sulfur" => self.ensure_potent_sulfur(pos),
            "minecraft:sculk_sensor" | "minecraft:calibrated_sculk_sensor" => {
                self.ensure_sculk_sensor(pos, kind == crate::sculk_sensor::CALIBRATED_SENSOR);
            }
            "minecraft:sculk_shrieker" => self.ensure_sculk_shrieker(pos),
            "minecraft:sculk_catalyst" => self.ensure_sculk_catalyst(pos),
            _ => {}
        }
    }

    /// Put hopper `pos` to sleep and bump its chunk's sleeping counter.
    #[inline]
    pub fn sleep_hopper(&mut self, pos: BlockPos) {
        if self.hopper_sleeping.insert(pos) {
            let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
            *self.hopper_sleeping_chunks.entry(cp).or_insert(0) += 1;
        }
    }

    /// Wake hopper `pos` (if sleeping) and decrement its chunk's sleeping counter.
    #[inline]
    pub fn wake_hopper(&mut self, pos: BlockPos) {
        if self.hopper_sleeping.remove(&pos) {
            let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
            if let Some(cnt) = self.hopper_sleeping_chunks.get_mut(&cp) {
                if *cnt <= 1 {
                    self.hopper_sleeping_chunks.remove(&cp);
                } else {
                    *cnt -= 1;
                }
            }
        }
    }

    /// Wake any sleeping hopper that reads from, writes to, or sits at `pos`
    /// (including hoppers adjacent to a double-chest partner of `pos`).
    /// Called on block writes, block-entity updates, and typed-container mutations.
    #[inline]
    pub fn wake_hoppers_near(&mut self, pos: BlockPos) {
        if self.hopper_sleeping.is_empty() {
            return;
        }
        core::hint::cold_path();
        self.wake_hoppers_near_cold(pos);
    }

    #[cold]
    fn wake_hoppers_near_cold(&mut self, pos: BlockPos) {
        const NEIGHBORS: [(i32, i32, i32); 7] = [
            (0, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (1, 0, 0),
            (-1, 0, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];
        for (dx, dy, dz) in NEIGHBORS {
            self.wake_hopper(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz));
        }
        // Double chests span two adjacent horizontal blocks; wake any hopper
        // touching an adjacent horizontal neighbor so partner chest writes
        // never leave a connected hopper asleep.
        for (hx, hz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let p2 = BlockPos::new(pos.x + hx, pos.y, pos.z + hz);
            for (dx, dy, dz) in NEIGHBORS {
                self.wake_hopper(BlockPos::new(p2.x + dx, p2.y + dy, p2.z + dz));
            }
        }
    }

    pub fn ensure_hopper(&mut self, pos: BlockPos) {
        if !self.hoppers.contains(&pos) {
            self.hoppers.push(pos);
        }
        self.wake_hopper(pos);
    }

    pub fn remove_hopper(&mut self, pos: BlockPos) {
        self.hoppers.retain(|p| *p != pos);
        self.wake_hopper(pos);
        self.hopper_ticked_time.remove(&pos);
    }

    pub fn ensure_crafter(&mut self, pos: BlockPos) {
        if !self.crafters.contains(&pos) {
            self.crafters.push(pos);
        }
    }

    pub fn remove_crafter(&mut self, pos: BlockPos) {
        self.crafters.retain(|p| *p != pos);
    }

    pub fn register_hoppers_and_crafters_in_chunk(&mut self, chunk: ChunkPos) {
        let mut hoppers = Vec::new();
        let mut crafters = Vec::new();
        if let Some(lc) = self.chunks.get(&chunk) {
            for (p, t) in &lc.chunk.block_entities {
                if let Some(id) = t.get_str("id") {
                    match id {
                        "minecraft:hopper" | "hopper" => hoppers.push(*p),
                        "minecraft:crafter" | "crafter" => crafters.push(*p),
                        _ => {}
                    }
                }
            }
        }
        for p in hoppers {
            self.ensure_hopper(p);
        }
        for p in crafters {
            self.ensure_crafter(p);
        }
    }

    pub fn unload_hoppers_and_crafters_in_chunk(&mut self, chunk: ChunkPos) {
        self.hoppers.retain(|p| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
        self.hopper_sleeping
            .retain(|p| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
        self.hopper_sleeping_chunks.remove(&chunk);
        self.hopper_ticked_time
            .retain(|p, _| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
        self.crafters.retain(|p| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// Rebuild on a block-kind change, even between members of the same
    /// ticking family (e.g. recolored shulkers or different wooden shelves).
    fn sync_be_lists(&mut self, pos: BlockPos, old: BlockState, state: BlockState, previous_id: Option<u64>) {
        if old.block() == state.block() {
            return;
        }
        if old.physics().has_block_entity && !mc_world::chunk::keeps_block_entity(old, state) {
            self.remove_live_block_entity(pos, old);
        }
        if state.physics().has_block_entity {
            self.ensure_live_block_entity(pos, state);
        }
        // A direct write replaced the block entity object (`LevelChunk`): its
        // `ContainerOpenersCounter` state belongs to the old object, and the host forgets it at the
        // next drain. Same-block property writes returned above, and a keep rule
        // (`CopperChestBlock`) keeps the identity, so neither is recorded.
        if previous_id.is_some() && previous_id != self.block_entity_id(pos) {
            self.replaced_block_entities.push(pos);
        }
    }

    /// `ThreadedLevelLightEngine.initializeLight/lightChunk` for one freshly
    /// resident chunk: queue stored light (`initialize_chunk` reads rows off
    /// `chunk.light`), flood from sources when unlit, then `run_updates` so
    /// the stored rows are byte-settled before the packet body is cached.
    /// Runs against `EngineWorld` (all loaded chunks) so cross-chunk bumps
    /// resolve like vanilla's global `DataLayerStorageMap`.
    fn run_light_init(&mut self, pos: ChunkPos, lighted: bool, sky_top: Option<i32>) {
        #[cfg(feature = "fleet-profile")]
        let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::LightInit);
        // Proactive thaw barrier (EM3): ensure all 3×3 neighbors are hot so
        // light init sees neighboring blocks and light layers seamlessly.
        self.thaw_cold_3x3(pos);
        let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
        let mut world = EngineWorld { chunks };
        light.initialize_chunk_with_sky_top(&mut world, pos, lighted, sky_top);
        light.run_updates(&mut world);
        // Light spilled into an already-framed neighbour by this chunk's
        // initialisation is a real change to that neighbour; this chunk's own
        // writes land before its first snapshot and just bump its generation.
        self.invalidate_changed_light();
    }

    /// Drop the cached packet (body, frame, in-flight snapshot) of every
    /// chunk whose stored light data changed since the last call. Vanilla
    /// builds the packet per send (`PlayerChunkSender`); the cache
    /// here must never outlive the light bytes it encodes, and must not be
    /// dropped for a mark that changed none (`LayerEngine::changed`).
    fn invalidate_changed_light(&mut self) {
        for cp in self.light.take_light_changed_chunks() {
            if let Some(lc) = self.chunks.get_mut(&cp) {
                #[cfg(feature = "fleet-profile")]
                FRAME_INVALIDATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                lc.chunk.invalidate_cache();
            }
        }
    }

    /// Split borrow: engine state + chunk map for `LevelLightEngine` calls
    /// (the tick thread owns both; the engine never touches `loading`/`io`).
    fn borrow_engine_world(&mut self) -> EngineWorldBorrow<'_> {
        EngineWorldBorrow { chunks: &mut self.chunks, light: &mut self.light }
    }

    /// `ThreadedLevelLightEngine.runLightUpdates` + drain of actually changed
    /// light sections — run once per tick; `world::light_glue::flush_light_updates`
    /// turns these into `light_update` packets for chunk viewers.
    pub fn tick_light(&mut self) -> Vec<mc_world::light::DirtyLightSection> {
        #[cfg(feature = "fleet-profile")]
        let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::LightFlush);
        if self.light.has_light_work() {
            let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
            let mut world = EngineWorld { chunks };
            light.run_updates(&mut world);
        }
        // Only broadcast and dirty chunks whose stored `LightData` actually
        // changed (`changed_sections`), not `affected`'s 3×3×3 / 1-block
        // client-mesh fan-out; clear `affected` so it never accumulates.
        let dirty = self.light.take_changed_light_sections();
        self.light.clear_dirty_light_sections();
        for d in &dirty {
            let cp = ChunkPos::new(
                mc_world::light::engine::sec_x(d.node),
                mc_world::light::engine::sec_z(d.node),
            );
            if let Some(lc) = self.chunks.get_mut(&cp)
                && lc.chunk.light_index(mc_world::light::engine::sec_y(d.node)).is_some()
            {
                lc.chunk.set_dirty(true);
            }
        }
        self.invalidate_changed_light();
        dirty
    }

    /// First air above the topmost MOTION_BLOCKING_NO_LEAVES-adjacent block
    /// (`Heightmap.getFirstAvailable` — callers subtract 1 for the floor).
    /// Missing chunk → `None` (callers treat non-resident columns as
    /// UNKNOWN, never as floor or sky — the old world-top sentinel read as
    /// a bogus y=320 floor/ceiling in ground scans).
    ///
    /// MOTION_BLOCKING_NO_LEAVES, not WORLD_SURFACE: the predicate ignores
    /// leaves (`Heightmap.Types.MOTION_BLOCKING_NO_LEAVES`, `Heightmap`'),
    /// which is what the End exit and `ServerLevel.makeObsidianPlatform`
    /// read. On a tree column the two disagree, and the WORLD_SURFACE read
    /// put non-player travellers on top of the canopy.
    pub fn top_solid_opt(&self, x: i32, z: i32) -> Option<i32> {
        let cp = ChunkPos::new(x >> 4, z >> 4);
        let lc = self.chunks.get(&cp)?;
        Some(
            lc.chunk
                .motion_blocking_no_leaves_first_available((x & 15) as usize, (z & 15) as usize),
        )
    }

    /// First air above the topmost MOTION_BLOCKING-adjacent block
    /// (`Heightmap.getFirstAvailable` — callers subtract 1 for the floor).
    /// Missing chunk → world top (vanilla `isOutsideBuildHeight` air above).
    pub fn top_solid(&self, x: i32, z: i32) -> i32 {
        self.top_solid_opt(x, z).unwrap_or(self.range.max_y())
    }

    /// Cached `ClientboundLevelChunkWithLightPacket` body for a resident
    /// chunk (`ChunkMap.playerLoadedChunk`).
    pub fn packet_body(&mut self, pos: ChunkPos) -> Option<Bytes> {
        // Only a ticking chunk has a sendable body (`ChunkLevel`);
        // a halo/undecorated chunk encodes lazily at promotion.
        if !self.is_ticking(pos) {
            return None;
        }
        self.chunks.get_mut(&pos).map(|lc| lc.chunk.packet_body())
    }

    /// Pre-framed `LevelChunkWithLight` bytes for a resident chunk. Pure
    /// cache read: on a miss the chunk's snapshot is handed to the IO pool
    /// to frame off-thread and `None` is returned — the caller keeps the
    /// chunk pending (the frame lands within a tick or two; vanilla also
    /// only sends loaded, framed-and-ready chunks), so the tick thread
    /// never runs zlib inline.
    ///
    /// `None` covers both `InFlight` and `Unsendable`; callers that need
    /// the distinction (the chunk sender's batch walk) use
    /// [`World::framed_probe`].
    pub fn framed_chunk(&mut self, pos: ChunkPos, threshold: Option<usize>) -> Option<Bytes> {
        match self.framed_probe(pos, threshold) {
            FrameProbe::Ready(b) => Some(b),
            _ => None,
        }
    }

    /// `framed_chunk` with the miss cause: `InFlight` when the chunk is
    /// sendable and only its framed bytes are still being built off-thread,
    /// `Unsendable` when it cannot be sent at all right now (unloaded,
    /// halo, `Decorated`). Vanilla never needs the split — its
    /// `pendingChunks` only ever holds already-sendable chunks
    /// (`markChunkPendingToSend` looks the chunk up first,
    /// ChunkMap) — but the port frames off-thread, so a
    /// pending chunk can be sendable-but-unframed.
    pub fn framed_probe(&mut self, pos: ChunkPos, threshold: Option<usize>) -> FrameProbe {
        self.framed_probe_with_priority(pos, threshold, false)
    }

    /// Priority-aware variant of [`Self::framed_probe`]: when `high_priority` is
    /// true (e.g. inner `r <= 2` landing ring on join/teleport/scatter), any
    /// newly spawned off-thread framing job is routed to the high-priority
    /// framing lane so nearby chunks preempt outer-ring frames.
    pub fn framed_probe_with_priority(
        &mut self,
        pos: ChunkPos,
        threshold: Option<usize>,
        high_priority: bool,
    ) -> FrameProbe {
        // Cold-chunk cache-first barrier (EM3): serve `framed_cache` hits
        // directly without thawing when the frozen chunk is sendable and its
        // cached generation matches; otherwise thaw on demand.
        if !self.chunks.contains_key(&pos)
            && let Some(cold) = self.cold_chunks.get(pos)
        {
            if cold.status != ChunkStatus::Full || cold.in_halo {
                return FrameProbe::Unsendable;
            }
            let cold_gen = cold.cache_generation;
            if let Some(b) = self.framed_cache.get(pos, threshold, cold_gen) {
                self.frame_jobs.remove(&(pos, threshold));
                return FrameProbe::Ready(b);
            }
            self.thaw_cold_chunk(pos);
        }
        let Some(lc) = self.chunks.get_mut(&pos) else { return FrameProbe::Unsendable };
        if !lc.is_ticking() {
            return FrameProbe::Unsendable;
        }
        if lc.chunk.range != self.range || lc.chunk.sections.len() != self.range.section_count() {
            tracing::error!(
                "skipping chunk frame {pos:?}: chunk range {:?} (sections {}) != world range {:?} (expected {})",
                lc.chunk.range,
                lc.chunk.sections.len(),
                self.range,
                self.range.section_count(),
            );
            return FrameProbe::Unsendable;
        }
        let generation = lc.chunk.cache_generation();
        if let Some(b) = self.framed_cache.get(pos, threshold, generation) {
            self.frame_jobs.remove(&(pos, threshold));
            return FrameProbe::Ready(b);
        }
        let key = (pos, threshold);
        let slot = self.frame_jobs.entry(key).or_default();
        slot.wanted = true;
        if slot.job.is_none() {
            // No job for this (chunk, threshold): start one. Other
            // thresholds' in-flight jobs never block this key.
            slot.job = Some(generation);
            slot.misses = 0;
            let snap = Box::new(lc.chunk.packet_snapshot());
            #[cfg(feature = "fleet-profile")]
            FRAMES_BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.io.frame_priority(pos, generation, snap, threshold, self.section_encoder.clone(), high_priority);
            return FrameProbe::InFlight;
        }
        // Job in flight. Bounded fail-safe: after a few consecutive misses
        // (superseded every tick, or a backed-up pool) frame inline rather
        // than let a client starve. Same encoder as the worker, so the
        // bytes are identical; `debug!` marks every firing.
        // Misses count ticks, not calls: every viewer of the chunk asks in the same
        // tick (50 players = 50 calls), and counting calls fired the inline zlib
        // after the fifth viewer, i.e. before the pool could possibly have answered.
        if slot.miss_epoch != self.io_epoch {
            slot.miss_epoch = self.io_epoch;
            slot.misses = slot.misses.saturating_add(1);
        }
        if slot.misses < FRAME_FAILSAFE_MISSES {
            return FrameProbe::InFlight;
        }
        if self.inline_frames_this_tick >= MAX_INLINE_FRAMES_PER_TICK {
            return FrameProbe::InFlight;
        }
        self.inline_frames_this_tick += 1;
        let misses = slot.misses;
        slot.misses = 0;
        slot.wanted = false;
        tracing::debug!(
            "chunk frame fail-safe: {pos:?} framed inline after {misses} misses (threshold {threshold:?})"
        );
        let framed = if self.section_encoder.is_some() {
            mc_world::packet::frame_chunk_packet_with_encoder(
                pos,
                lc.chunk.packet_parts(),
                threshold,
                self.section_encoder.as_deref(),
            )
        } else {
            lc.chunk.framed_packet(threshold)
        };
        #[cfg(feature = "fleet-profile")]
        FRAMES_BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.framed_cache.insert(pos, threshold, generation, framed.clone());
        FrameProbe::Ready(framed)
    }

    /// Install or clear an optional custom section wire encoder (e.g. inline Anti-Xray) and
    /// invalidate cached framed chunk packets so subsequent sends reflect the new encoder.
    pub fn set_section_encoder(&mut self, encoder: Option<std::sync::Arc<mc_world::packet::SectionWireEncoder>>) {
        self.section_encoder = encoder;
        self.framed_cache.clear();
        self.frame_jobs.clear();
    }

    /// Whether a framed packet for `pos` at `threshold` is currently resident in
    /// the bounded LRU cache and matches the chunk's live `cache_generation`.
    pub fn has_framed_cached(&self, pos: ChunkPos, threshold: Option<usize>) -> bool {
        self.chunks.get(&pos).is_some_and(|lc| {
            self.framed_cache
                .contains_current(pos, threshold, lc.chunk.cache_generation())
        })
    }

    /// Auto-scale the framed chunk LRU cache for active player count (`max(2048, players * 64)`).
    pub fn ensure_framed_cache_cap(&mut self, min_cap: usize) {
        self.framed_cache.ensure_cap(min_cap);
    }

    /// Current entry count of the bounded framed-packet LRU cache.
    pub fn framed_cache_len(&self) -> usize {
        self.framed_cache.len()
    }

    /// Lazy Bedrock chunk-frame probe mirroring [`World::framed_probe`].
    ///
    /// Returns cached `PKT_LEVEL_CHUNK` (`0x3A`) body `Bytes` when the chunk's
    /// live `cache_generation` matches, dispatches an off-thread `IoReq::FrameBedrock`
    /// job on `ChunkIo` on a cache miss, or falls back inline after `FRAME_FAILSAFE_MISSES`.
    /// When never called (Java-only server / 0 Bedrock players), zero Bedrock frames are
    /// ever requested or cached.
    pub fn get_or_request_bedrock_chunk_frame(
        &mut self,
        pos: ChunkPos,
        dimension: i32,
        mapper: &std::sync::Arc<dyn mc_world::BedrockWorldMapper>,
    ) -> FrameProbe {
        if !self.chunks.contains_key(&pos)
            && let Some(cold) = self.cold_chunks.get(pos)
        {
            if cold.status != ChunkStatus::Full || cold.in_halo {
                return FrameProbe::Unsendable;
            }
            let cold_gen = cold.cache_generation;
            if let Some(b) = self.bedrock_framed_cache.get(pos, None, cold_gen) {
                self.bedrock_frame_jobs.remove(&pos);
                return FrameProbe::Ready(b);
            }
            self.thaw_cold_chunk(pos);
        }
        let Some(lc) = self.chunks.get(&pos) else {
            return FrameProbe::Unsendable;
        };
        if !lc.is_ticking() {
            return FrameProbe::Unsendable;
        }
        let generation = lc.chunk.cache_generation();
        if let Some(b) = self.bedrock_framed_cache.get(pos, None, generation) {
            self.bedrock_frame_jobs.remove(&pos);
            return FrameProbe::Ready(b);
        }
        let slot = self.bedrock_frame_jobs.entry(pos).or_default();
        slot.wanted = true;
        if slot.job.is_none() {
            slot.job = Some(generation);
            slot.misses = 0;
            let snap = Box::new(lc.chunk.packet_snapshot());
            self.io.frame_bedrock(
                pos,
                generation,
                dimension,
                snap,
                mapper.clone(),
                self.bedrock_obfuscator.clone(),
            );
            return FrameProbe::InFlight;
        }
        if slot.miss_epoch != self.io_epoch {
            slot.miss_epoch = self.io_epoch;
            slot.misses = slot.misses.saturating_add(1);
        }
        if slot.misses < FRAME_FAILSAFE_MISSES {
            return FrameProbe::InFlight;
        }
        if self.inline_frames_this_tick >= MAX_INLINE_FRAMES_PER_TICK {
            return FrameProbe::InFlight;
        }
        self.inline_frames_this_tick += 1;
        let misses = slot.misses;
        slot.misses = 0;
        slot.wanted = false;
        tracing::debug!(
            "bedrock chunk frame fail-safe: {pos:?} framed inline after {misses} misses (dim {dimension})"
        );
        let framed = mc_world::frame_bedrock_chunk_packet(
            pos,
            dimension,
            lc.chunk.packet_parts(),
            mapper.as_ref(),
            self.bedrock_obfuscator.as_deref(),
        );
        self.bedrock_framed_cache.insert(pos, None, generation, framed.clone());
        FrameProbe::Ready(framed)
    }

    /// Install or clear an optional block-state-level section obfuscator (e.g. Anti-Xray) for
    /// Bedrock chunk encoding, invalidating any cached Bedrock chunk frames.
    pub fn set_bedrock_obfuscator(
        &mut self,
        obfuscator: Option<std::sync::Arc<mc_world::SectionBlockObfuscator>>,
    ) {
        self.bedrock_obfuscator = obfuscator;
        self.bedrock_framed_cache.clear();
        self.bedrock_frame_jobs.clear();
    }

    /// Whether a Bedrock `PKT_LEVEL_CHUNK` body for `pos` is currently resident in the
    /// lazy Bedrock LRU cache and matches the chunk's live `cache_generation`.
    pub fn has_bedrock_framed_cached(&self, pos: ChunkPos) -> bool {
        self.chunks.get(&pos).is_some_and(|lc| {
            self.bedrock_framed_cache
                .contains_current(pos, None, lc.chunk.cache_generation())
        })
    }

    /// Current entry count of the lazy Bedrock framed-packet LRU cache (0 when no Bedrock
    /// players have requested chunks).
    pub fn bedrock_framed_cache_len(&self) -> usize {
        self.bedrock_framed_cache.len()
    }

    /// Encode a single Bedrock Version 9 [`mc_world::BedrockSubChunkEntry`] for chunk `pos` at
    /// section Y `sub_y` (relative offset `offset` from the `SubChunk` packet center), honoring
    /// the installed Bedrock Anti-Xray obfuscator if any.
    pub fn encode_bedrock_subchunk(
        &self,
        pos: ChunkPos,
        sub_y: i8,
        offset: [i8; 3],
        mapper: &dyn mc_world::BedrockWorldMapper,
    ) -> mc_world::BedrockSubChunkEntry {
        let Some(lc) = self.chunks.get(&pos) else {
            return mc_world::BedrockSubChunkEntry::empty(
                offset,
                mc_world::SUB_CHUNK_RESULT_CHUNK_NOT_FOUND,
            );
        };
        if !lc.is_ticking() {
            return mc_world::BedrockSubChunkEntry::empty(
                offset,
                mc_world::SUB_CHUNK_RESULT_CHUNK_NOT_FOUND,
            );
        }
        mc_world::encode_bedrock_subchunk_entry(
            lc.chunk.packet_parts(),
            sub_y,
            offset,
            mapper,
            self.bedrock_obfuscator.as_deref(),
        )
    }
    /// `Level.getBlockEntity` — read the stored BE compound at `pos`.
    /// Every block-entity position of the loaded chunks (the `tickBlockEntities` walk).
    pub fn block_entity_positions(&self) -> Vec<BlockPos> {
        self.chunks.values().flat_map(|lc| lc.chunk.block_entity_positions()).collect()
    }

    #[inline]
    pub fn block_entity(&self, pos: BlockPos) -> Option<&mc_nbt::Compound> {
        self.chunks
            .get(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
            .and_then(|lc| lc.chunk.block_entity(pos))
    }

    /// Transient identity of the block entity at `pos` (`Chunk::block_entity_id`): the port's
    /// `BlockEntity` object identity for `Container.stillValidBlockEntity` (`Container`).
    #[inline]
    pub fn block_entity_id(&self, pos: BlockPos) -> Option<u64> {
        self.chunks
            .get(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
            .and_then(|lc| lc.chunk.block_entity_id(pos))
    }

    /// Whether any direct write replaced a block entity since the last
    /// [`Self::take_replaced_block_entities`] drain (O(1)).
    #[inline]
    pub fn has_replaced_block_entities(&self) -> bool {
        !self.replaced_block_entities.is_empty()
    }

    /// Drain the positions whose block entity a direct write replaced (see
    /// [`Self::replaced_block_entities`]). The caller forgets each position's container opener state.
    pub fn take_replaced_block_entities(&mut self) -> Vec<BlockPos> {
        std::mem::take(&mut self.replaced_block_entities)
    }

    /// `Level.setBlockEntity` — write the BE compound at `pos` (already
    /// carrying `id`/`x`/`y`/`z`), dirtying the cached chunk packet.
    ///
    /// Vanilla installs the *object* and loads the compound into it, so a
    /// live copy the block write created from the bare skeleton must pick the
    /// written data up: `/setblock … minecraft:trial_spawner{normal_config:…}`
    /// and `/data merge block` both reach here after `setBlockState` already
    /// created the block entity. Without the reload the ticking copy keeps the
    /// skeleton's defaults (an empty `normal_config` → a trial spawner that
    /// never leaves INACTIVE, a spawner with no `SpawnData` → no spawns).
    /// The write is skipped when the compound is unchanged, which keeps the
    /// per-save `persist_*` sweeps free of extra work.
    pub fn set_block_entity(&mut self, pos: BlockPos, tag: mc_nbt::Compound) {
        let changed = self.block_entity(pos).is_none_or(|current| *current != tag);
        if let Some(lc) = self.chunks.get_mut(&ChunkPos::new(pos.x >> 4, pos.z >> 4)) {
            lc.chunk.set_block_entity(pos, tag);
        }
        if changed {
            self.wake_hoppers_near(pos);
            self.reload_block_entity(pos);
        }
    }

    /// Replace a block entity's stored compound and re-register its runtime
    /// state. Every bulk writer uses this path — WorldEdit `//paste`,
    /// `//undo`, `//redo`, the Meetups journal restore, `/data … block`,
    /// `/clone` and `/setblock … {nbt}` — because their write replaces the
    /// whole entity rather than mirroring a live mutation:
    /// `LevelChunk.setBlockEntity` installs the object and
    /// `BlockEntity.loadWithComponents` loads the compound into it
    /// (`LevelChunk`,
    /// `BlockEntity`).
    /// `load` says whether the compound loads into the block entity that
    /// already lives here ([`BlockEntityLoad::InPlace`], `/data`) or into a new
    /// one ([`BlockEntityLoad::Fresh`], everything else).
    ///
    /// The runtime reload runs even when the stored compound already equals
    /// `tag`: the runtime entry may hold newer state than the stored copy (a
    /// book taken since the last save), and the replacement must win over it.
    pub fn replace_block_entity(&mut self, pos: BlockPos, tag: mc_nbt::Compound, load: BlockEntityLoad) {
        if let Some(lc) = self.chunks.get_mut(&ChunkPos::new(pos.x >> 4, pos.z >> 4)) {
            // The chunk skips an identical compound (no dirty flag, no packet invalidation).
            lc.chunk.set_block_entity(pos, tag);
        }
        self.wake_hoppers_near(pos);
        self.reload_runtime_block_entity(pos, load);
    }

    /// Re-register every runtime projection of the block entity at `pos`
    /// from its stored compound; the refresh behind [`Self::replace_block_entity`].
    /// The compound is cloned only for a block that has a runtime entry.
    fn reload_runtime_block_entity(&mut self, pos: BlockPos, load: BlockEntityLoad) {
        let Some(kind) = RuntimeBe::of(self.block_state(pos)) else { return };
        let Some(tag) = self.block_entity(pos).cloned() else { return };
        self.apply_runtime_be(kind, pos, &tag, load);
    }

    /// The narrower refresh for [`Self::set_block_entity`]'s live-mutation
    /// callers (container flushes, spawner NBT mirrors): only the families
    /// whose ticking object must pick up a compound written after a block
    /// write created its skeleton. Bulk replacement uses the full
    /// [`Self::reload_runtime_block_entity`]. Hot (every changed compound
    /// write): a block without one of these families returns before the
    /// compound is cloned.
    fn reload_block_entity(&mut self, pos: BlockPos) {
        let Some(kind) = RuntimeBe::of(self.block_state(pos)) else { return };
        let load = match kind {
            // `loadFromTag` replaces only `itemStacks`: a hopper write keeps the lid state.
            RuntimeBe::Shulker => BlockEntityLoad::InPlace,
            RuntimeBe::Spawner | RuntimeBe::TrialSpawner | RuntimeBe::Vault | RuntimeBe::Furnace => {
                BlockEntityLoad::Fresh
            }
            _ => return,
        };
        let Some(tag) = self.block_entity(pos).cloned() else { return };
        self.apply_runtime_be(kind, pos, &tag, load);
    }

    /// Decode `tag` into the typed runtime list of `kind` (see [`BlockEntityLoad`]).
    /// Each arm is the family's `loadAdditional`; families that rebuild the whole
    /// object from NBT behave the same for both modes.
    fn apply_runtime_be(&mut self, kind: RuntimeBe, pos: BlockPos, tag: &mc_nbt::Compound, load: BlockEntityLoad) {
        match kind {
            RuntimeBe::BrewingStand => {
                replace_runtime_entry(&mut self.brewing_stands, pos, crate::brewing::BrewingStand::from_nbt(tag));
            }
            RuntimeBe::Furnace => {
                replace_runtime_entry(&mut self.furnaces, pos, crate::furnace::Furnace::from_nbt(tag));
            }
            RuntimeBe::Campfire => {
                replace_runtime_entry(&mut self.campfires, pos, crate::campfire::Campfire::from_nbt(tag));
            }
            // `loadFromTag` replaces only `itemStacks` (`ShulkerBoxBlockEntity`), so an
            // in-place load keeps `openCount`/`animationStatus`/`progress`: replacing the
            // object would reset an open box's lid count and make the close broadcast a count of
            // -1 (255 on the wire). A fresh block entity starts closed.
            RuntimeBe::Shulker => {
                let loaded = crate::shulker::ShulkerBox::from_nbt(tag);
                match find_runtime_entry(&mut self.shulker_boxes, pos) {
                    Some(slot) if load == BlockEntityLoad::InPlace => slot.items = loaded.items,
                    Some(slot) => *slot = loaded,
                    None => register_runtime_entry(&mut self.shulker_boxes, pos, loaded),
                }
            }
            RuntimeBe::MovingPiston => {
                let piston = match self.moving_piston(pos).cloned() {
                    Some(mut piston) if load == BlockEntityLoad::InPlace => {
                        piston.load_from_nbt(tag);
                        piston
                    }
                    _ => crate::piston_moving::MovingPiston::from_nbt(tag),
                };
                self.set_moving_piston(pos, piston);
            }
            RuntimeBe::Spawner => {
                replace_runtime_entry(&mut self.spawners, pos, crate::spawner::Spawner::from_nbt(tag));
            }
            RuntimeBe::TrialSpawner => {
                load_runtime_entry(&mut self.trial_spawners, pos, tag, load, |ts, tag| ts.load_from_nbt(tag));
            }
            RuntimeBe::Vault => {
                load_runtime_entry(&mut self.vaults, pos, tag, load, |v, tag| v.load_from_nbt(tag));
            }
            RuntimeBe::CreakingHeart => {
                load_runtime_entry(&mut self.creaking_hearts, pos, tag, load, |h, tag| h.load(tag));
            }
            RuntimeBe::Beehive => {
                replace_runtime_entry(&mut self.beehives, pos, crate::beehive::Beehive::from_nbt(tag));
            }
            RuntimeBe::Beacon => {
                load_runtime_entry(&mut self.beacons, pos, tag, load, |b, tag| b.load_from_nbt(tag));
            }
            // `ConduitBlockEntity.loadAdditional` reads only `Target` (not modelled), so an in-place load
            // keeps `isActive`/`destroyTarget`/`nextAmbientSoundActivation`; a new block entity starts at
            // the defaults.
            RuntimeBe::Conduit => {
                load_runtime_entry(&mut self.conduits, pos, tag, load, |_, _| {});
            }
            RuntimeBe::DaylightDetector => self.ensure_daylight_detector(pos),
            RuntimeBe::Hopper => self.ensure_hopper(pos),
            RuntimeBe::Crafter => self.ensure_crafter(pos),
            // `BaseCommandBlock.load` + `CommandBlockEntity.loadAdditional`.
            RuntimeBe::CommandBlock => {
                replace_runtime_entry(&mut self.command_blocks, pos, crate::command_block::CommandBlock::from_nbt(tag));
            }
            RuntimeBe::EndGateway => {
                load_runtime_entry(&mut self.end_gateways, pos, tag, load, |g, tag| g.load_from_nbt(tag));
            }
            RuntimeBe::Jukebox => {
                replace_runtime_entry(&mut self.jukeboxes, pos, crate::jukebox::Jukebox::from_nbt(tag));
            }
            RuntimeBe::Lectern => {
                replace_runtime_entry(&mut self.lecterns, pos, crate::lectern::Lectern::from_nbt(tag));
            }
            RuntimeBe::ChiseledBookshelf => {
                replace_runtime_entry(
                    &mut self.chiseled_bookshelves,
                    pos,
                    crate::chiseled_bookshelf::ChiseledBookShelf::from_nbt(tag),
                );
            }
            RuntimeBe::Brushable => {
                load_runtime_entry(&mut self.brushables, pos, tag, load, |b, tag| b.load_from_nbt(tag));
            }
            RuntimeBe::DecoratedPot => {
                load_runtime_entry(&mut self.decorated_pots, pos, tag, load, |p, tag| p.load_from_nbt(tag));
            }
            RuntimeBe::Shelf => {
                replace_runtime_entry(&mut self.shelves, pos, crate::shelf::ShelfBlockEntity::from_nbt(tag));
            }
            RuntimeBe::PotentSulfur => {
                load_runtime_entry(&mut self.potent_sulfurs, pos, tag, load, |ps, tag| ps.load_from_nbt(tag));
            }
            RuntimeBe::SculkSensor => {
                replace_runtime_entry(&mut self.sculk_sensors, pos, crate::sculk_sensor::SculkSensor::from_nbt(tag));
            }
            RuntimeBe::SculkShrieker => {
                replace_runtime_entry(&mut self.sculk_shriekers, pos, crate::sculk_shrieker::Shrieker::from_nbt(tag));
            }
            RuntimeBe::SculkCatalyst => {
                replace_runtime_entry(&mut self.sculk_catalysts, pos, crate::sculk_catalyst::SculkCatalyst::from_nbt(tag));
            }
        }
    }


    /// True when the full housekeeping pass can do work this tick: the
    /// autosave countdown is near firing, or some chunk is past/near the
    /// 200-tick unload grace. Otherwise `tick_fast` (countdown only) is
    /// equivalent and skips the caller's viewed-set build.
    pub fn wants_housekeeping(&self) -> bool {
        self.wants_housekeeping_with_grace(200)
    }

    /// [`Self::wants_housekeeping`] with a custom unviewed unload grace threshold.
    pub fn wants_housekeeping_with_grace(&self, unload_grace_ticks: u32) -> bool {
        if self.autosave_ticks <= 1 || (!self.view_loads.is_empty() && self.autosave_ticks.is_multiple_of(10)) {
            return true;
        }
        let trigger = unload_grace_ticks.saturating_sub(1);
        // O(1) fast-accept during active eviction waves: `max_unviewed_ticks` tracks
        // unpinned chunk age (and stays at `unload_grace_ticks + 1` whenever expired
        // chunks remain deferred across ticks), avoiding a full chunk-map scan before
        // `tick_with_unload_budget` scans them again.
        if self.max_unviewed_ticks.saturating_add(self.housekeeping_age_accum) >= trigger {
            return true;
        }
        #[cfg(not(test))]
        {
            // In production, `max_unviewed_ticks` is an exact upper bound across all
            // unpinned hot and cold chunks (updated by `tick_fast`, `tick_with_unload_budget`,
            // and `install_handoff_chunk`), so quiet ticks reject in O(1) without scanning 40k+ chunks.
            false
        }
        #[cfg(test)]
        {
            let eff_trigger = trigger.saturating_sub(self.housekeeping_age_accum);
            let hot_due = self.chunks.iter().any(|(pos, lc)| {
                lc.unviewed_ticks >= eff_trigger
                    && !self.force_loaded_mode.contains(pos)
                    && !self.force_loaded.contains(pos)
                    && !self.spawn_hold.contains(pos)
                    && !self.dragon_ticket.contains(pos)
                    && !self.tickets.holds(*pos)
                    && !self.timed_tickets_cover(*pos)
            });
            hot_due
                || self.cold_chunks.iter().any(|(pos, cold)| {
                    cold.unviewed_ticks >= eff_trigger
                        && !self.force_loaded_mode.contains(pos)
                        && !self.force_loaded.contains(pos)
                        && !self.spawn_hold.contains(pos)
                        && !self.dragon_ticket.contains(pos)
                        && !self.tickets.holds(*pos)
                        && !self.timed_tickets_cover(*pos)
                })
        }
    }

    /// Countdown-only tick for quiet ticks (no autosave due, nothing near
    /// unload age): equivalent to `tick` without the viewed-set walk.
    ///
    /// Accumulates unviewed age in O(1) and flushes into chunk counters once every
    /// 20 ticks (or on the next full housekeeping pass).
    pub fn tick_fast(&mut self, ticks: &WorldTicks) {
        self.autosave_ticks = self.autosave_ticks.saturating_sub(1);
        if self.autosave_ticks == 0 {
            self.autosave_ticks = autosave_period();
            if !self.no_save && !self.ephemeral_void {
                self.autosave_due = true;
                self.begin_autosave();
            }
        }
        self.drain_autosave(ticks);
        self.housekeeping_age_accum = self.housekeeping_age_accum.saturating_add(1);
        if self.housekeeping_age_accum < 20 {
            return;
        }
        let delta = std::mem::take(&mut self.housekeeping_age_accum);
        let has_spawn_hold = !self.spawn_hold.is_empty();
        let has_force_loaded = !self.force_loaded.is_empty();
        let has_force_loaded_mode = !self.force_loaded_mode.is_empty();
        let has_dragon = !self.dragon_ticket.is_empty();
        let has_portal = !self.portal_tickets.is_empty();
        let has_pearl = !self.ender_pearl_tickets.is_empty();
        let has_unload_delay = !self.unload_delay_tickets.is_empty();
        let mut max_unpinned_age = 0u32;
        // Dense slot walk: zero Vec<Option<&mut LoadedChunk>> allocation and sequential
        // memory prefetching (order-independent max-age reduction).
        for (pos, lc) in self.chunks.iter_mut_dense() {
            let pinned = (has_spawn_hold && self.spawn_hold.contains(pos))
                || (has_force_loaded && self.force_loaded.contains(pos))
                || (has_force_loaded_mode && self.force_loaded_mode.contains(pos))
                || (has_dragon && self.dragon_ticket.contains(pos))
                || self.tickets.holds(*pos)
                || (has_portal && self.portal_tickets.covers(*pos))
                || (has_pearl && self.ender_pearl_tickets.covers(*pos))
                || (has_unload_delay && self.unload_delay_tickets.covers(*pos));
            if !pinned {
                lc.unviewed_ticks = lc.unviewed_ticks.saturating_add(delta).min(201);
                if lc.unviewed_ticks > max_unpinned_age {
                    max_unpinned_age = lc.unviewed_ticks;
                }
            }
        }
        if !self.cold_chunks.is_empty() {
            for (pos, cold) in self.cold_chunks.iter_mut() {
                let pinned = (has_spawn_hold && self.spawn_hold.contains(pos))
                    || (has_force_loaded && self.force_loaded.contains(pos))
                    || (has_force_loaded_mode && self.force_loaded_mode.contains(pos))
                    || (has_dragon && self.dragon_ticket.contains(pos))
                    || self.tickets.holds(*pos)
                    || (has_portal && self.portal_tickets.covers(*pos))
                    || (has_pearl && self.ender_pearl_tickets.covers(*pos))
                    || (has_unload_delay && self.unload_delay_tickets.covers(*pos));
                if !pinned {
                    cold.unviewed_ticks = cold.unviewed_ticks.saturating_add(delta).min(201);
                    if cold.unviewed_ticks > max_unpinned_age {
                        max_unpinned_age = cold.unviewed_ticks;
                    }
                }
            }
        }
        self.max_unviewed_ticks = max_unpinned_age;
        // EM3: even when all resident chunks are viewed (so `tick_with_unload_limits`
        // stays skipped), freeze up to 16 settled chunks strictly outside `sd + 3`
        // using a bounded scan so outer view-distance rings reclaim RAM without stalls.
        if !self.no_save && !self.ephemeral_void {
            self.sweep_cold_chunks_bounded(16, 256);
        }
    }

    /// Tick housekeeping: age unviewed chunks, unload after ~10 s grace,
    /// autosave every 6000 ticks. `viewed` = chunk positions inside at
    /// least one player's tracking view; `spawn_hold` chunks skip ageing
    /// while a join is waiting on them.
    ///
    /// Returns the chunks evicted this tick — with any entity payload that
    /// never reached the host — so the caller can store their entities
    /// (`PersistentEntitySectionManager.processChunkUnload` → store, then
    /// drop the entities) and forget the entity IO state.
    pub fn tick(&mut self, viewed: &FxHashSet<ChunkPos>, ticks: &WorldTicks) -> Vec<UnloadedChunk> {
        self.tick_with_unload_limits(
            viewed,
            ticks,
            UNLOAD_DIRTY_CHUNKS_PER_TICK,
            UNLOAD_CLEAN_CHUNKS_PER_TICK,
            200,
        )
    }

    fn cancel_obsolete_views(&mut self, viewed: &FxHashSet<ChunkPos>) {
        let Some(generator) = &self.generator else { return };
        if self.view_loads.is_empty() { return; }
        self.view_loads.retain(|pos| self.loading.contains(pos));
        if self.view_loads.is_empty() || self.generated_fresh.is_empty() { return; }
        let mut obsolete = FxHashSet::default();
        for &pos in &self.view_loads {
            if !viewed.contains(&pos) && self.generated_fresh.contains(&pos)
                && !self.tickets.holds(pos) && !self.timed_tickets_cover(pos)
                && !self.force_loaded.contains(&pos) && !self.force_loaded_mode.contains(&pos)
                && !self.spawn_hold.contains(&pos) && !self.dragon_ticket.contains(&pos)
                && !self.halo.contains(&pos) && !self.pregen_generated.contains(&pos)
                && !self.pregen_targets.contains(&pos) && !self.pregen_probes.contains(&pos)
                && !self.chunks.contains_key(&pos) && !self.cold_chunks.contains(pos)
            {
                obsolete.insert(pos);
            }
        }
        if obsolete.is_empty() { return; }
        generator.cancel_queued_views(&mut obsolete);
        for pos in obsolete {
            self.view_loads.remove(&pos);
            self.loading.remove(&pos);
            self.generated_fresh.remove(&pos);
            if matches!(self.entity_chunks.remove(&pos), Some(EntityChunkState::Pending)) {
                *self.entity_drop_pending_loads.entry(pos).or_insert(0) += 1;
            }
        }
    }

    /// [`Self::tick`] with explicit per-tick unload budgets (`dirty_limit`, `clean_limit`)
    /// and unviewed grace threshold (`unload_grace_ticks`, normally 200 = 10 s), without
    /// a wall-clock cap.
    /// Empty-server `/pregen` fast mode installs up to 256 chunks/tick; passing matching
    /// unload budgets and a shorter halo grace here prevents pregen chunks from piling up
    /// behind the live-player cap or stalling on 10 s halo retention.
    pub fn tick_with_unload_limits(
        &mut self,
        viewed: &FxHashSet<ChunkPos>,
        ticks: &WorldTicks,
        dirty_limit: usize,
        clean_limit: usize,
        unload_grace_ticks: u32,
    ) -> Vec<UnloadedChunk> {
        self.tick_with_unload_budget(
            viewed,
            ticks,
            dirty_limit,
            clean_limit,
            unload_grace_ticks,
            None,
        )
    }

    /// [`Self::tick_with_unload_limits`] with an optional per-tick wall-clock eviction
    /// budget (`time_budget`).
    ///
    /// Prioritizes the oldest unviewed chunks (highest `unviewed_ticks`, breaking ties
    /// toward uncompressed hot chunks before LZ4 cold chunks), eliminates per-chunk
    /// quadratic retains over `promoted_pending` / `frame_jobs` / `game_event_listeners` /
    /// live BE stores, and when `time_budget` is `Some(limit)` stops cleanly once the
    /// elapsed eviction wall time reaches `limit` (always evicting at least one eligible
    /// chunk to prevent livelock) while keeping `max_unviewed_ticks > unload_grace_ticks`
    /// so housekeeping drains the remaining backlog on subsequent ticks.
    pub fn tick_with_unload_budget(
        &mut self,
        viewed: &FxHashSet<ChunkPos>,
        ticks: &WorldTicks,
        dirty_limit: usize,
        clean_limit: usize,
        unload_grace_ticks: u32,
        time_budget: Option<std::time::Duration>,
    ) -> Vec<UnloadedChunk> {
        if self.autosave_ticks.is_multiple_of(10) {
            self.cancel_obsolete_views(viewed);
        }
        self.autosave_ticks = self.autosave_ticks.saturating_sub(1);
        if self.autosave_ticks == 0 {
            self.autosave_ticks = autosave_period();
            if !self.no_save && !self.ephemeral_void {
                self.autosave_due = true;
                self.begin_autosave();
            }
        }
        self.drain_autosave(ticks);
        // `addTicketWithRadius(TicketType.PORTAL, …)` / `(ENDER_PEARL, …)`
        // keep every chunk of the ticket's radius resident while the ticket is
        // live (`ChunkMap.updateChunkScheduling` schedules them at the ticket
        // level; `TicketStorage.addTicketWithRadius`). Vanilla
        // empties the radius when `purgeStaleTickets` drops the ticket, so a
        // timed ticket is a *residency* pin with a deadline, unlike the
        // `PORTAL` and `ENDER_PEARL` simulation term which only decides
        // ticking.
        //
        // Snapshotted before the sweep: the loop below holds `&mut
        // self.chunks`, so the ticket centres are copied out (two words per
        // live ticket — empty in the common case).
        let timed: Vec<(ChunkPos, i32)> = self
            .portal_tickets
            .chunks()
            .map(|c| (c, crate::tickets::PORTAL_TICKET_RADIUS))
            .chain(
                self.ender_pearl_tickets
                    .chunks()
                    .map(|c| (c, crate::tickets::ENDER_PEARL_TICKET_RADIUS)),
            )
            .chain(
                self.unload_delay_tickets
                    .entries()
                    .map(|(c, lvl)| (c, crate::tickets::FULL_CHUNK_LEVEL - lvl)),
            )
            .collect();
        let age_step = std::mem::take(&mut self.housekeeping_age_accum).saturating_add(1);
        let mut max_age = 0u32;
        let mut any_deferred_expired = false;

        // Bounded top-K oldest selectors: O(K) memory and O(1) fast-reject when
        // thousands of chunks expire at the same `unviewed_ticks` (e.g. mass convergence),
        // without allocating a 15k-element candidate Vec or re-probing `self.chunks`.
        struct TopOldest {
            cap: usize,
            heap: std::collections::BinaryHeap<std::cmp::Reverse<(u32, bool, i32, i32)>>,
            overflowed: bool,
        }
        impl TopOldest {
            fn new(cap: usize) -> Self {
                Self {
                    cap,
                    heap: std::collections::BinaryHeap::with_capacity(cap.min(512)),
                    overflowed: false,
                }
            }
            #[inline]
            fn push(&mut self, age: u32, is_hot: bool, pos: ChunkPos) {
                if self.cap == 0 {
                    self.overflowed = true;
                    return;
                }
                if self.heap.len() < self.cap {
                    self.heap.push(std::cmp::Reverse((age, is_hot, pos.x, pos.z)));
                } else {
                    self.overflowed = true;
                    if let Some(&std::cmp::Reverse((min_age, min_hot, _, _))) = self.heap.peek()
                        && (age, is_hot) > (min_age, min_hot)
                    {
                        self.heap.pop();
                        self.heap.push(std::cmp::Reverse((age, is_hot, pos.x, pos.z)));
                    }
                }
            }
            fn into_oldest_first(self) -> Vec<(u32, bool, ChunkPos)> {
                let mut v: Vec<(u32, bool, ChunkPos)> = self
                    .heap
                    .into_iter()
                    .map(|std::cmp::Reverse((age, is_hot, x, z))| (age, is_hot, ChunkPos::new(x, z)))
                    .collect();
                v.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
                v
            }
        }

        let mut dirty_candidates = TopOldest::new(dirty_limit);
        let mut clean_candidates = TopOldest::new(clean_limit);

        let has_viewed = !viewed.is_empty();
        let has_force_loaded = !self.force_loaded.is_empty();
        let has_force_loaded_mode = !self.force_loaded_mode.is_empty();
        let has_spawn_hold = !self.spawn_hold.is_empty();
        let has_dragon = !self.dragon_ticket.is_empty();
        let has_timed = !timed.is_empty();
        let has_saves_in_flight = !self.saves_in_flight.is_empty();

        // Dense slot walk: zero Vec<Option<&mut LoadedChunk>> allocation and sequential
        // memory prefetching; `TopOldest` tie-breaks deterministically on `(age, is_hot, x, z)`.
        for (pos, lc) in self.chunks.iter_mut_dense() {
            if (has_viewed && viewed.contains(pos))
                || (has_force_loaded && self.force_loaded.contains(pos))
                || (has_force_loaded_mode && self.force_loaded_mode.contains(pos))
                || (has_spawn_hold && self.spawn_hold.contains(pos))
                || (has_dragon && self.dragon_ticket.contains(pos))
                // A ticket with timeout 0 (PLAYER_SIMULATION, FORCED, DRAGON) holds its chunks at
                // level <= FULL for as long as it lives (`TicketType`, `ChunkLevel.isLoaded`).
                || self.tickets.holds(*pos)
                || (has_timed
                    && timed
                        .iter()
                        .any(|&(c, r)| (pos.x - c.x).abs().max((pos.z - c.z).abs()) <= r))
            {
                lc.unviewed_ticks = 0;
            } else {
                lc.unviewed_ticks = lc.unviewed_ticks.saturating_add(age_step);
                if lc.unviewed_ticks > unload_grace_ticks {
                    // A save queued for this chunk has not landed: its dirty
                    // flag already cleared, so evicting now would drop the
                    // chunk before a failure could re-dirty it. Hold it
                    // resident until the `Saved` answer arrives.
                    if has_saves_in_flight && self.saves_in_flight.contains_key(pos) {
                        any_deferred_expired = true;
                    } else if lc.chunk.is_dirty() || ticks.has_chunk_ticks(*pos) {
                        dirty_candidates.push(lc.unviewed_ticks, true, *pos);
                    } else {
                        clean_candidates.push(lc.unviewed_ticks, true, *pos);
                    }
                } else if lc.unviewed_ticks > max_age {
                    max_age = lc.unviewed_ticks;
                }
            }
        }
        // Age cold chunks in-place without thawing; collect expired ones for direct cold unload (EM3).
        if !self.cold_chunks.is_empty() {
            for (pos, cold) in self.cold_chunks.iter_mut() {
                if (has_viewed && viewed.contains(pos))
                    || (has_force_loaded && self.force_loaded.contains(pos))
                    || (has_force_loaded_mode && self.force_loaded_mode.contains(pos))
                    || (has_spawn_hold && self.spawn_hold.contains(pos))
                    || (has_dragon && self.dragon_ticket.contains(pos))
                    || self.tickets.holds(*pos)
                    || (has_timed
                        && timed
                            .iter()
                            .any(|&(c, r)| (pos.x - c.x).abs().max((pos.z - c.z).abs()) <= r))
                {
                    cold.unviewed_ticks = 0;
                } else {
                    cold.unviewed_ticks = cold.unviewed_ticks.saturating_add(age_step);
                    if cold.unviewed_ticks > unload_grace_ticks {
                        clean_candidates.push(cold.unviewed_ticks, false, *pos);
                    } else if cold.unviewed_ticks > max_age {
                        max_age = cold.unviewed_ticks;
                    }
                }
            }
        }
        if dirty_candidates.overflowed || clean_candidates.overflowed {
            any_deferred_expired = true;
        }

        let dirty_ordered = dirty_candidates.into_oldest_first();
        let clean_ordered = clean_candidates.into_oldest_first();
        let planned_len = dirty_ordered.len() + clean_ordered.len();

        // Pre-index live BE masks in a single pass across hot candidates when evicting > 1
        // hot chunk, eliminating `O(U * total_BEs)` per-chunk linear scans.
        let mut hot_candidate_set: FxHashSet<ChunkPos> = FxHashSet::default();
        if planned_len > 1 {
            hot_candidate_set.reserve(planned_len);
            for &(_, _, pos) in &dirty_ordered {
                hot_candidate_set.insert(pos);
            }
            for &(_, is_hot, pos) in &clean_ordered {
                if is_hot {
                    hot_candidate_set.insert(pos);
                }
            }
        }
        let be_masks = if hot_candidate_set.len() > 1 {
            Some(self.collect_be_unload_masks(&hot_candidate_set))
        } else {
            None
        };

        let mut out = Vec::with_capacity(planned_len);
        let evict_start = time_budget.map(|_| std::time::Instant::now());
        let mut budget_hit = false;

        // Evict dirty (oldest-first, zero-clone owned move to async IO) followed by clean
        // (oldest-first, hot before cold on equal age). Always evict at least 1 chunk before
        // enforcing `time_budget` so slow hosts never livelock.
        let planned_iter = dirty_ordered
            .into_iter()
            .map(|(_, _, pos)| (pos, true))
            .chain(clean_ordered.into_iter().map(|(_, is_hot, pos)| (pos, is_hot)));

        for (pos, is_hot) in planned_iter {
            if !out.is_empty()
                && let (Some(start), Some(limit)) = (evict_start, time_budget)
                && start.elapsed() >= limit
            {
                budget_hit = true;
                break;
            }
            if self.unload_journal.len() >= UNLOAD_JOURNAL_CAP {
                self.unload_journal.pop_front();
            }
            self.unload_journal.push_back(pos);
            if is_hot {
                if let Some(ref masks) = be_masks {
                    if let Some(&mask) = masks.get(&pos) {
                        self.unload_live_bes_in_chunk_masked(pos, mask);
                    }
                } else {
                    self.unload_live_bes_in_chunk_masked(pos, u32::MAX);
                }
            }
            self.unmark_halo(pos);
            self.pregen_generated.remove(&pos);
            self.pregen_targets.remove(&pos);
            if is_hot {
                // Zero-clone owned chunk save on unload (ET5): clone only the O(1) CoW
                // `Arc` light-layer slice before `light.unload_chunk` drains `chunk.light`
                // into `deferred`, then move the owned `Chunk` straight into `io.save_owned`.
                let saved_light = if !self.ephemeral_void
                    && !self.terrain_quarantine.contains_key(&pos)
                    && let Some(lc) = self.chunks.get(&pos)
                    && (lc.chunk.is_dirty() || ticks.has_chunk_ticks(pos))
                    && !lc.chunk.replaceable
                {
                    Some(lc.chunk.light.clone())
                } else {
                    None
                };
                {
                    let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
                    let mut world = EngineWorld { chunks };
                    light.unload_chunk(&mut world, pos);
                }
                if let Some(mut lc) = self.chunks.remove(&pos)
                    && let Some(light_layers) = saved_light
                {
                    lc.chunk.light = light_layers;
                    self.region_presence.mark_present(pos);
                    lc.chunk.set_dirty(false);
                    ticks.append_saved_ticks_into(
                        pos,
                        &mut lc.chunk.block_ticks,
                        &mut lc.chunk.fluid_ticks,
                    );
                    self.note_save_queued(pos);
                    self.io.save_owned(pos, Box::new(lc.chunk));
                }
            } else {
                // Direct cold-chunk unload (EM3): if live scheduled ticks exist for this
                // cold chunk, thaw and persist them so pending fluid/block ticks are never
                // lost across unload/reload; otherwise drop without thawing.
                if !self.ephemeral_void
                    && !self.terrain_quarantine.contains_key(&pos)
                    && ticks.has_chunk_ticks(pos)
                    && let Ok(Some(mut lc)) = self.cold_chunks.take_thawed(pos)
                {
                    if !lc.chunk.replaceable {
                        self.region_presence.mark_present(pos);
                        lc.chunk.set_dirty(false);
                        ticks.append_saved_ticks_into(
                            pos,
                            &mut lc.chunk.block_ticks,
                            &mut lc.chunk.fluid_ticks,
                        );
                        self.note_save_queued(pos);
                        self.io.save_owned(pos, Box::new(lc.chunk));
                    }
                } else {
                    self.cold_chunks.remove(pos);
                }
                {
                    let EngineWorldBorrow { chunks, light } = self.borrow_engine_world();
                    let mut world = EngineWorld { chunks };
                    light.unload_chunk(&mut world, pos);
                }
            }
            self.pending_tick_keys.remove(&pos);
            self.generated_fresh.remove(&pos);
            self.precomputed_poi_scans.remove(&pos);
            self.notify_chunk_evicted_for_post_process(pos);
            #[cfg(test)]
            {
                self.last_chunks_len_for_test = self.chunks.len();
            }
            self.framed_cache.remove(pos);
            if !self.bedrock_frame_jobs.is_empty() {
                self.bedrock_frame_jobs.remove(&pos);
            }
            self.bedrock_framed_cache.remove(pos);
            let entities = match self.entity_chunks.get(&pos) {
                Some(EntityChunkState::Loaded(_)) => self.take_entities(pos),
                _ => {
                    self.forget_entities(pos);
                    None
                }
            };
            out.push(UnloadedChunk { pos, entities });
        }

        if !out.is_empty() {
            self.invalidate_ticking_chunks();
            // Single batch retain across all evicted chunks instead of O(U * P), O(U * F), O(U * G).
            let need_batch_retain = !self.promoted_pending.is_empty()
                || !self.frame_jobs.is_empty()
                || !self.game_event_listeners.is_empty();
            if need_batch_retain {
                if out.len() == 1 {
                    let pos = out[0].pos;
                    if !self.promoted_pending.is_empty() {
                        self.promoted_pending.retain(|p| *p != pos);
                    }
                    if !self.frame_jobs.is_empty() {
                        self.frame_jobs.retain(|(p, _), _| *p != pos);
                    }
                    if !self.game_event_listeners.is_empty() {
                        self.game_event_listeners.retain(|(cp, _), _| *cp != pos);
                    }
                } else {
                    let unloaded_set: FxHashSet<ChunkPos> = out.iter().map(|u| u.pos).collect();
                    if !self.promoted_pending.is_empty() {
                        self.promoted_pending.retain(|p| !unloaded_set.contains(p));
                    }
                    if !self.frame_jobs.is_empty() {
                        self.frame_jobs.retain(|(p, _), _| !unloaded_set.contains(p));
                    }
                    if !self.game_event_listeners.is_empty() {
                        self.game_event_listeners.retain(|(cp, _), _| !unloaded_set.contains(cp));
                    }
                }
            }
        }

        if budget_hit {
            any_deferred_expired = true;
        }
        self.max_unviewed_ticks = if any_deferred_expired {
            unload_grace_ticks.saturating_add(1)
        } else {
            max_age
        };

        // Budgeted live cold-chunk freeze sweep (EM3, <= 16/tick): freeze clean,
        // settled, BE-free chunks strictly outside Chebyshev `sd + 3` of players.
        // Skip during active eviction ticks so we never spend tick-thread CPU
        // LZ4-compressing chunks while draining an unload backlog.
        if out.is_empty()
            && !any_deferred_expired
            && !self.cold_guard_players.is_empty()
            && self.chunks.len() > 256
        {
            self.sweep_cold_chunks_bounded(16, 256);
        }
        out
    }


    /// Persist one queued block-entity job: write the live entry's state into
    /// its chunk's stored compound (`SerializableChunkData` —
    /// `copyOf` collects the chunk's block entities with `saveWithoutMetadata`
    /// when the chunk saves). The entry may be gone since it was queued —
    /// unloaded or its block replaced; the persist fns all no-op then. Writes
    /// go through `Chunk::set_block_entity`, which leaves a chunk clean when
    /// its compound did not change, so an unchanged entry costs no save; a
    /// write that re-dirties a clean chunk queues it for this sweep so the
    /// new state is still carried by the autosave that found it.
    fn persist_be_one(&mut self, job: BePersist) {
        let cp = ChunkPos::new(job.pos().x >> 4, job.pos().z >> 4);
        let was_dirty = self.chunks.get(&cp).is_some_and(|lc| lc.chunk.is_dirty());
        match job {
            BePersist::BrewingStand(p) => {
                if let Some(s) = self.brewing_stands.iter().find(|(bp, _)| *bp == p).map(|(_, s)| s.clone()) {
                    crate::brewing::persist(self, p, &s);
                }
            }
            BePersist::Furnace(p) => {
                if let Some(f) = self.furnaces.iter().find(|(bp, _)| *bp == p).map(|(_, f)| f.clone()) {
                    let id = self.be_id_at(p);
                    crate::furnace::persist(self, p, &f, &id);
                }
            }
            BePersist::Campfire(p) => {
                if let Some(c) = self.campfires.iter().find(|(bp, _)| *bp == p).map(|(_, c)| c.clone()) {
                    crate::campfire::persist(self, p, &c);
                }
            }
            BePersist::ShulkerBox(p) => {
                if let Some(s) = self.shulker_boxes.iter().find(|(bp, _)| *bp == p).map(|(_, s)| s.clone()) {
                    crate::shulker::persist(self, p, &s);
                }
            }
            BePersist::MovingPiston(p) => self.persist_moving_piston(p),
            BePersist::Spawner(p) => {
                if let Some(s) = self.spawners.iter().find(|(bp, _)| *bp == p).map(|(_, s)| s.clone()) {
                    self.persist_spawner(p, &s);
                }
            }
            BePersist::TrialSpawner(p) => {
                if let Some(t) = self.trial_spawners.iter().find(|(bp, _)| *bp == p).map(|(_, t)| t.clone()) {
                    self.persist_trial_spawner(p, &t);
                }
            }
            BePersist::Vault(p) => {
                if let Some(v) = self.vaults.iter().find(|(bp, _)| *bp == p).map(|(_, v)| v.clone()) {
                    self.persist_vault(p, &v);
                }
            }
            BePersist::CreakingHeart(p) => {
                if let Some(h) = self.creaking_hearts.iter().find(|(bp, _)| *bp == p).map(|(_, h)| h.clone()) {
                    self.persist_creaking_heart(p, &h);
                }
            }
            BePersist::Beehive(p) => {
                if let Some(h) = self.beehives.iter().find(|(bp, _)| *bp == p).map(|(_, h)| h.clone()) {
                    let id = self.be_id_at(p);
                    crate::beehive::persist(self, p, &h, &id);
                }
            }
            BePersist::Beacon(p) => {
                if let Some(b) = self.beacons.iter().find(|(bp, _)| *bp == p).map(|(_, b)| b.clone()) {
                    self.persist_beacon(p, &b);
                }
            }
            BePersist::CommandBlock(p) => {
                if let Some(c) = self.command_blocks.iter().find(|(bp, _)| *bp == p).map(|(_, c)| c.clone()) {
                    let id = self.be_id_at(p);
                    self.persist_command_block(p, &c, &id);
                }
            }
            BePersist::EndGateway(p) => {
                if let Some(g) = self.end_gateways.iter().find(|(bp, _)| *bp == p).map(|(_, g)| g.clone()) {
                    let id = self.be_id_at(p);
                    crate::end_gateway::persist(self, p, &g, &id);
                }
            }
            BePersist::Jukebox(p) => {
                if let Some(j) = self.jukeboxes.iter().find(|(bp, _)| *bp == p).map(|(_, j)| j.clone()) {
                    let id = self.be_id_at(p);
                    crate::jukebox::persist(self, p, &j, &id);
                }
            }
            BePersist::Lectern(p) => {
                if let Some(l) = self.lecterns.iter().find(|(bp, _)| *bp == p).map(|(_, l)| l.clone()) {
                    let id = self.be_id_at(p);
                    crate::lectern::persist(self, p, &l, &id);
                }
            }
            BePersist::ChiseledBookshelf(p) => self.persist_chiseled_bookshelf(p),
            BePersist::Brushable(p) => self.persist_brushable(p),
            BePersist::DecoratedPot(p) => self.persist_decorated_pot(p),
            BePersist::Shelf(p) => self.persist_shelf(p),
            BePersist::PotentSulfur(p) => {
                if let Some(ps) = self.potent_sulfurs.iter().find(|(bp, _)| *bp == p).map(|(_, ps)| ps.clone()) {
                    let id = self.be_id_at(p);
                    crate::potent_sulfur::persist(self, p, &ps, &id);
                }
            }
            BePersist::SculkSensor(p) => {
                let calibrated = self.block_state(p).block().name() == crate::sculk_sensor::CALIBRATED_SENSOR;
                crate::sculk_sensor::persist_sensor(self, p, calibrated);
            }
            BePersist::SculkShrieker(p) => crate::sculk_shrieker::persist_shrieker(self, p),
            BePersist::SculkCatalyst(p) => crate::sculk_catalyst::persist_catalyst(self, p),
        }
        // The persist write may have re-dirtied a chunk that was clean when the
        // sweep's scan ran (a block entity whose live state moved since the
        // last save): queue it so this sweep still carries the new state, the
        // same coverage the old persist-before-scan order gave in one tick.
        if !was_dirty && self.chunks.get(&cp).is_some_and(|lc| lc.chunk.is_dirty()) {
            self.autosave_backlog.push_back(cp);
        }
    }

    /// `Level.tickBlockEntities`' mirror for saving: queue every live
    /// block-entity entry as a `BePersist` job (`SerializableChunkData.copyOf`
    /// collects each saved chunk's block entities — here the live lists ARE
    /// the per-chunk map). Drained a few per tick by `drain_autosave`, or all
    /// at once by `persist_block_entities` on the explicit-save paths.
    fn queue_be_persist(&mut self) {
        let q = &mut self.autosave_be_backlog;
        q.extend(self.brewing_stands.iter().map(|(p, _)| BePersist::BrewingStand(*p)));
        q.extend(self.furnaces.iter().map(|(p, _)| BePersist::Furnace(*p)));
        q.extend(self.campfires.iter().map(|(p, _)| BePersist::Campfire(*p)));
        q.extend(self.shulker_boxes.iter().map(|(p, _)| BePersist::ShulkerBox(*p)));
        q.extend(self.moving_pistons.iter().map(|(p, _)| BePersist::MovingPiston(*p)));
        q.extend(self.spawners.iter().map(|(p, _)| BePersist::Spawner(*p)));
        q.extend(self.trial_spawners.iter().map(|(p, _)| BePersist::TrialSpawner(*p)));
        q.extend(self.vaults.iter().map(|(p, _)| BePersist::Vault(*p)));
        q.extend(self.creaking_hearts.iter().map(|(p, _)| BePersist::CreakingHeart(*p)));
        q.extend(self.beehives.iter().map(|(p, _)| BePersist::Beehive(*p)));
        q.extend(self.beacons.iter().map(|(p, _)| BePersist::Beacon(*p)));
        // Command blocks carry live `successCount`/`conditionMet` state
        // (`CommandBlockEntity.saveAdditional`) that the sweep used to lose
        // until the chunk unloaded.
        q.extend(self.command_blocks.iter().map(|(p, _)| BePersist::CommandBlock(*p)));
        q.extend(self.end_gateways.iter().map(|(p, _)| BePersist::EndGateway(*p)));
        q.extend(self.jukeboxes.iter().map(|(p, _)| BePersist::Jukebox(*p)));
        q.extend(self.lecterns.iter().map(|(p, _)| BePersist::Lectern(*p)));
        q.extend(self.chiseled_bookshelves.iter().map(|(p, _)| BePersist::ChiseledBookshelf(*p)));
        q.extend(self.brushables.iter().map(|(p, _)| BePersist::Brushable(*p)));
        q.extend(self.decorated_pots.iter().map(|(p, _)| BePersist::DecoratedPot(*p)));
        q.extend(self.shelves.iter().map(|(p, _)| BePersist::Shelf(*p)));
        q.extend(self.potent_sulfurs.iter().map(|(p, _)| BePersist::PotentSulfur(*p)));
        q.extend(self.sculk_sensors.iter().map(|(p, _)| BePersist::SculkSensor(*p)));
        q.extend(self.sculk_shriekers.iter().map(|(p, _)| BePersist::SculkShrieker(*p)));
        q.extend(self.sculk_catalysts.iter().map(|(p, _)| BePersist::SculkCatalyst(*p)));
    }

    /// Persist every queued block-entity job now (explicit saves:
    /// `queue_dirty`, `save_dirty`). The periodic autosave drains the same
    /// queue over ticks instead.
    pub fn persist_block_entities(&mut self) {
        self.queue_be_persist();
        while let Some(job) = self.autosave_be_backlog.pop_front() {
            self.persist_be_one(job);
        }
    }

    /// Writes the runtime state of a live furnace-family or brewing-stand block entity at `pos` into its
    /// stored compound. The ticks only mark these block entities changed (`setChanged`); the compound is
    /// written at saves and unloads, so whatever reads or drops the stored compound first calls this: a
    /// block write (the chunk write below drops the compound of a block whose kind changes), the arena
    /// journal snapshot, the break spill and `/data get`.
    pub fn persist_live_block_entity(&mut self, pos: BlockPos) {
        if self.furnaces.is_empty() && self.brewing_stands.is_empty() {
            return;
        }
        let name = self.block_state(pos).block().name();
        if matches!(name, "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker") {
            if let Some(f) = self.furnace(pos).cloned() {
                let id = self.be_id_at(pos);
                crate::furnace::persist(self, pos, &f, &id);
            }
        } else if name == "minecraft:brewing_stand" {
            if let Some(s) = self.brewing_stand(pos).cloned() {
                crate::brewing::persist(self, pos, &s);
            }
        }
    }

    /// The block entity compound at `pos` as the live object would save it. Every typed runtime store is
    /// projected over the stored compound, so `/data get|merge|modify block` reads current state rather than
    /// the last persisted snapshot (`BlockDataAccessor.getData`, `BlockDataAccessor`).
    pub fn live_block_entity(&self, pos: BlockPos) -> Option<std::borrow::Cow<'_, mc_nbt::Compound>> {
        self.live_block_entity_for_state(pos, self.block_state(pos))
    }

    /// Read an old block entity's inventory after the section already holds
    /// its replacement (`LevelChunk`).
    pub fn live_block_entity_for_state(
        &self,
        pos: BlockPos,
        state: BlockState,
    ) -> Option<std::borrow::Cow<'_, mc_nbt::Compound>> {
        let name = state.block().name();
        let stored = self.block_entity(pos);
        macro_rules! project {
            ($id:expr, $tag:ident, $body:block) => {{
                let mut $tag = stored.cloned().unwrap_or_else(Compound::new);
                if $tag.get_str("id").is_none() {
                    $tag.put_str("id", $id);
                }
                $tag.put_int("x", pos.x);
                $tag.put_int("y", pos.y);
                $tag.put_int("z", pos.z);
                $body
                return Some(std::borrow::Cow::Owned($tag));
            }};
        }
        macro_rules! overlay {
            ($tag:ident, $live:expr, $keys:expr) => {{
                for key in $keys {
                    $tag.remove(key);
                }
                for (key, value) in $live {
                    $tag.insert(key, value);
                }
            }};
        }
        if matches!(name, "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker") {
            if let Some(f) = self.furnace(pos) {
                let id = stored.and_then(|tag| tag.get_str("id")).unwrap_or(name);
                return Some(std::borrow::Cow::Owned(crate::furnace::saved_compound(stored, pos, f, id)));
            }
        } else if name == "minecraft:brewing_stand" {
            if let Some(s) = self.brewing_stand(pos) {
                return Some(std::borrow::Cow::Owned(crate::brewing::saved_compound(stored, pos, s)));
            }
        } else if crate::shulker::is_shulker_box(name) {
            if let Some(s) = self.shulker_box(pos) {
                project!("minecraft:shulker_box", tag, {
                    if s.items.iter().any(|item| !item.is_empty()) {
                        tag.insert("Items", Tag::List(crate::items_nbt::items_to_be(&s.items)));
                    } else {
                        tag.remove("Items");
                    }
                });
            }
        } else if name == "minecraft:campfire" || name == "minecraft:soul_campfire" {
            if let Some(c) = self.campfire(pos) {
                project!("minecraft:campfire", tag, {
                    tag.insert("Items", Tag::List(crate::items_nbt::items_to_be(&c.items)));
                    tag.insert("CookingTimes", Tag::IntArray(c.cooking_progress.to_vec()));
                    tag.insert("CookingTotalTimes", Tag::IntArray(c.cooking_time.to_vec()));
                });
            }
        } else if name == "minecraft:spawner" {
            if let Some(s) = self.spawner(pos) {
                project!(name, tag, {
                    s.to_nbt(&mut tag);
                });
            }
        } else if name == "minecraft:trial_spawner" {
            if let Some(t) = self.trial_spawner(pos) {
                project!(name, tag, {
                    let mut live = Compound::new();
                    t.store_to_nbt(&mut live);
                    overlay!(
                        tag,
                        live,
                        [
                            "registered_players",
                            "current_mobs",
                            "cooldown_ends_at",
                            "next_mob_spawns_at",
                            "total_mobs_spawned",
                            "spawn_data",
                            "ejecting_loot_table",
                            "normal_config",
                            "ominous_config",
                            "target_cooldown_length",
                            "required_player_range"
                        ]
                    );
                });
            }
        } else if name == "minecraft:vault" {
            if let Some(v) = self.vault(pos) {
                project!(name, tag, {
                    v.store_to_nbt(&mut tag);
                });
            }
        } else if name == "minecraft:creaking_heart" {
            if let Some(heart) = self.creaking_heart(pos) {
                project!(name, tag, {
                    heart.store(&mut tag);
                });
            }
        } else if name == "minecraft:beehive" || name == "minecraft:bee_nest" {
            if let Some(hive) = self.beehive(pos) {
                project!("minecraft:beehive", tag, {
                    let (bees, flower) = hive.to_nbt();
                    tag.insert("bees", Tag::List(bees));
                    match flower {
                        Some(flower) => {
                            tag.insert("flower_pos", flower);
                        }
                        None => {
                            tag.remove("flower_pos");
                        }
                    }
                });
            }
        } else if name == "minecraft:beacon" {
            if let Some(beacon) = self.beacon(pos) {
                project!(name, tag, {
                    beacon.write_nbt(&mut tag);
                });
            }
        } else if name == "minecraft:conduit" {
            // The port's conduit loader currently has no persisted live fields.
        } else if crate::command_block::is_command_block_name(name) {
            if let Some(command_block) = self.command_block(pos) {
                project!(name, tag, {
                    overlay!(
                        tag,
                        command_block.to_nbt(),
                        [
                            "Command",
                            "SuccessCount",
                            "TrackOutput",
                            "LastOutput",
                            "UpdateLastExecution",
                            "LastExecution",
                            "powered",
                            "conditionMet",
                            "auto"
                        ]
                    );
                });
            }
        } else if name == "minecraft:end_gateway" {
            if let Some(gateway) = self.end_gateway(pos) {
                project!(name, tag, {
                    overlay!(
                        tag,
                        gateway.to_nbt(),
                        ["Age", "exit_portal", "ExactTeleport"]
                    );
                });
            }
        } else if name == "minecraft:jukebox" {
            if let Some(jukebox) = self.jukebox(pos) {
                project!(name, tag, {
                    overlay!(
                        tag,
                        jukebox.to_nbt(),
                        ["RecordItem", "ticks_since_song_started"]
                    );
                });
            }
        } else if name == "minecraft:lectern" {
            if let Some(lectern) = self.lectern(pos) {
                project!(name, tag, {
                    overlay!(tag, lectern.to_nbt(), ["Book", "Page"]);
                });
            }
        } else if name == "minecraft:chiseled_bookshelf" {
            if let Some(shelf) = self.chiseled_bookshelf(pos) {
                project!(name, tag, {
                    overlay!(tag, shelf.to_nbt(), ["Items", "last_interacted_slot"]);
                });
            }
        } else if crate::decorated_pot::is_decorated_pot(name) {
            if let Some(pot) = self.decorated_pot(pos) {
                project!(name, tag, {
                    overlay!(
                        tag,
                        pot.to_nbt(),
                        ["sherds", "item", "LootTable", "LootTableSeed"]
                    );
                });
            }
        } else if crate::shelf::is_shelf(name) {
            if let Some(shelf) = self.shelf_entity(pos) {
                project!("minecraft:shelf", tag, {
                    overlay!(tag, shelf.to_nbt(), ["Items", "align_items_to_bottom"]);
                });
            }
        } else if crate::brushable::is_brushable(name) {
            if let Some(brushable) = self.brushable(pos) {
                project!("minecraft:brushable_block", tag, {
                    overlay!(
                        tag,
                        brushable.to_nbt(),
                        ["item", "LootTable", "LootTableSeed", "hit_direction"]
                    );
                });
            }
        } else if name == "minecraft:potent_sulfur" {
            if let Some(sulfur) = self.potent_sulfur(pos) {
                project!(name, tag, {
                    tag.insert("countdown", Tag::Int(sulfur.waiting_countdown));
                });
            }
        } else if name == "minecraft:sculk_sensor" || name == "minecraft:calibrated_sculk_sensor" {
            if let Some(sensor) = self.sculk_sensor(pos) {
                project!(name, tag, {
                    tag.insert("listener", Tag::Compound(sensor.vibration.to_nbt()));
                    tag.insert(
                        "last_vibration_frequency",
                        Tag::Int(sensor.last_vibration_frequency as i32),
                    );
                });
            }
        } else if name == "minecraft:sculk_shrieker" {
            if let Some((_, shrieker)) = self.sculk_shriekers.iter().find(|(at, _)| *at == pos) {
                project!(name, tag, {
                    tag.insert("listener", Tag::Compound(shrieker.vibration.to_nbt()));
                    tag.insert("warning_level", Tag::Int(shrieker.warning_level));
                });
            }
        } else if name == "minecraft:sculk_catalyst" {
            if let Some((_, catalyst)) = self.sculk_catalysts.iter().find(|(at, _)| *at == pos) {
                project!(name, tag, {
                    overlay!(tag, catalyst.to_nbt(), ["cursors"]);
                });
            }
        }
        stored.map(std::borrow::Cow::Borrowed)
    }

    /// The `id` a stored block entity carries, else the block's own name: the id
    /// the unload sweeps write back under.
    fn be_id_at(&self, pos: BlockPos) -> String {
        self.block_entity(pos)
            .and_then(|t| t.get_str("id").map(|s| s.to_string()))
            .unwrap_or_else(|| self.block_state(pos).block().name().to_string())
    }

    /// Autosave cadence: queue every live block-entity persist, then queue
    /// every dirty chunk — both drained over the next ticks by
    /// `World::drain_autosave` (`ChunkMap.saveAllChunks(false)` only marks and
    /// schedules; the serialized data is written by the workers behind it).
    /// Keeping both halves of the sweep in this one tick is what put 21-26 ms
    /// of block-entity persist on the autosave tick (row 43); shutdown still
    /// uses `save_dirty`, which persists and saves in the same call.
    fn begin_autosave(&mut self) {
        let t0 = std::time::Instant::now();
        self.queue_be_persist();
        let t1 = std::time::Instant::now();
        let dirty = self
            .chunks
            .iter()
            .filter(|(p, c)| c.chunk.is_dirty() && !self.terrain_quarantine.contains_key(p))
            .map(|(p, _)| *p);
        self.autosave_backlog.extend(dirty);
        let took = t0.elapsed().as_nanos() as u64;
        self.last_begin_autosave_ns = took;
        self.last_begin_queue_ns = t1.duration_since(t0).as_nanos() as u64;
        self.last_begin_scan_ns = took - self.last_begin_queue_ns;
        self.sweep_saved = 0;
        self.sweep_max_drain_ns = 0;
        self.sweep_ticks = 0;
        self.sweep_active = !(self.autosave_backlog.is_empty() && self.autosave_be_backlog.is_empty());
        if !self.sweep_active {
            // Nothing to write this cycle: report a finished 0-chunk sweep
            // anyway, so the host's one-line-per-cycle autosave report is not
            // waiting on a drain that never ran.
            self.sweep_done = Some((0, 0, 0));
        }
    }

    /// Drain the autosave sweep: up to [`AUTOSAVE_BES_PER_TICK`] block-entity
    /// persists, then up to [`AUTOSAVE_CHUNKS_PER_TICK`] chunk-clone saves. A
    /// queued chunk is skipped when it is gone or already clean (unloaded or
    /// saved since it was queued). The fsync request goes out once both
    /// queues are empty.
    fn drain_autosave(&mut self, ticks: &WorldTicks) {
        // Held while this cycle's player saves are queued: nothing is stored yet (see `autosave_hold`).
        if self.autosave_hold {
            return;
        }
        let t0 = std::time::Instant::now();
        // Block entities first: a persist may re-dirty a chunk that was clean
        // at the scan, and persisting it this tick keeps its update inside
        // this sweep instead of waiting for the next autosave.
        for _ in 0..AUTOSAVE_BES_PER_TICK {
            let Some(job) = self.autosave_be_backlog.pop_front() else { break };
            self.persist_be_one(job);
        }
        let mut saved = 0;
        let max_chunks = self.max_auto_save_chunks_per_tick.max(1);
        while saved < max_chunks {
            let Some(pos) = self.autosave_backlog.pop_front() else { break };
            if self.terrain_quarantine.contains_key(&pos) {
                continue;
            }
            let Some(lc) = self.chunks.get_mut(&pos) else { continue };
            if !lc.chunk.is_dirty() {
                continue;
            }
            if queue_save(&self.io, &mut self.region_presence, &mut lc.chunk, ticks) {
                self.note_save_queued(pos);
            }
            // Saved: the stored entity entry is authoritative from here on
            // (see `generated_fresh`).
            self.generated_fresh.remove(&pos);
            saved += 1;
        }
        self.sweep_saved += saved as u32;
        self.sweep_ticks += 1;
        let took = t0.elapsed().as_nanos() as u64;
        self.sweep_max_drain_ns = self.sweep_max_drain_ns.max(took);
        if self.sweep_active && self.autosave_backlog.is_empty() && self.autosave_be_backlog.is_empty() {
            self.sweep_active = false;
            self.io.flush();
            self.sweep_done = Some((self.sweep_saved, self.sweep_ticks, self.sweep_max_drain_ns));
            tracing::debug!(
                "autosave sweep done: {} chunks over {} ticks, worst drain {:.2} ms",
                self.sweep_saved,
                self.sweep_ticks,
                self.sweep_max_drain_ns as f64 / 1e6
            );
        }
        self.last_drain_autosave_ns = took;
    }

    /// Queue saves for every dirty chunk, without waiting for the writers (`save-all` without
    /// `flush`, vanilla `saveEverything(flush = false)`).
    pub fn queue_dirty(&mut self, ticks: &WorldTicks) {
        if self.ephemeral_void {
            return;
        }
        self.persist_block_entities();
        let dirty: Vec<ChunkPos> = self
            .chunks
            .iter()
            .filter(|(p, c)| {
                (c.chunk.is_dirty() || ticks.has_chunk_ticks(**p))
                    && !self.terrain_quarantine.contains_key(p)
            })
            .map(|(p, _)| *p)
            .collect();
        for pos in dirty {
            if let Some(lc) = self.chunks.get_mut(&pos) {
                if queue_save(&self.io, &mut self.region_presence, &mut lc.chunk, ticks) {
                    self.note_save_queued(pos);
                }
            }
            // Saved: the stored entity entry is authoritative from here on
            // (see `generated_fresh`).
            self.generated_fresh.remove(&pos);
        }
    }

    /// Queue saves for every dirty chunk and wait until the chunk writer has flushed them
    /// (`save-all flush`, shutdown).
    ///
    /// When `>= 16` dirty chunks are present, encodes and zlib-compresses all chunks
    /// in parallel across `rayon` workers directly from `&Chunk` (zero `Chunk::clone()`
    /// allocations, balanced across all CPU cores) and dispatches `IoReq::SaveCompressed`
    /// to the `ChunkIo` region writers before waiting for dirty-region fsync.
    pub fn save_dirty(&mut self, ticks: &WorldTicks) {
        if self.ephemeral_void {
            return;
        }
        self.persist_block_entities();
        let dirty: Vec<ChunkPos> = self
            .chunks
            .iter()
            .filter(|(p, c)| {
                (c.chunk.is_dirty() || ticks.has_chunk_ticks(**p))
                    && !c.chunk.replaceable
                    && !self.terrain_quarantine.contains_key(p)
            })
            .map(|(p, _)| *p)
            .collect();
        if dirty.len() < 16 {
            for pos in dirty {
                if let Some(lc) = self.chunks.get_mut(&pos) {
                    if queue_save(&self.io, &mut self.region_presence, &mut lc.chunk, ticks) {
                        self.note_save_queued(pos);
                    }
                }
                self.generated_fresh.remove(&pos);
            }
        } else {
            // Temporarily append live scheduled ticks in-place (recording original
            // lengths) so parallel encoders read `&Chunk` with zero `Chunk::clone()`.
            let mut appended_lens: Vec<(ChunkPos, usize, usize)> = Vec::new();
            for &pos in &dirty {
                if let Some(lc) = self.chunks.get_mut(&pos) {
                    self.region_presence.mark_present(pos);
                    lc.chunk.set_dirty(false);
                    let bt0 = lc.chunk.block_ticks.len();
                    let ft0 = lc.chunk.fluid_ticks.len();
                    ticks.append_saved_ticks_into(
                        pos,
                        &mut lc.chunk.block_ticks,
                        &mut lc.chunk.fluid_ticks,
                    );
                    if lc.chunk.block_ticks.len() != bt0 || lc.chunk.fluid_ticks.len() != ft0 {
                        appended_lens.push((pos, bt0, ft0));
                    }
                }
                self.generated_fresh.remove(&pos);
            }
            use rayon::prelude::*;
            let encoded: Vec<(ChunkPos, Result<Vec<u8>, mc_world::AnvilError>)> = dirty
                .par_iter()
                .filter_map(|&pos| {
                    let lc = self.chunks.get(&pos)?;
                    Some((pos, mc_world::ChunkStore::encode_chunk_compressed(&lc.chunk)))
                })
                .collect();
            // Restore dormant saved-tick slices to their pre-save lengths.
            for (pos, bt0, ft0) in appended_lens {
                if let Some(lc) = self.chunks.get_mut(&pos) {
                    lc.chunk.block_ticks.truncate(bt0);
                    lc.chunk.fluid_ticks.truncate(ft0);
                }
            }
            for (pos, res) in encoded {
                match res {
                    Ok(compressed) => {
                        self.note_save_queued(pos);
                        self.io.save_compressed(pos, compressed);
                    }
                    Err(e) => {
                        tracing::warn!("chunk encode {pos:?} failed during save_dirty: {e}");
                        if let Some(lc) = self.chunks.get_mut(&pos) {
                            lc.chunk.set_dirty(true);
                        }
                    }
                }
            }
        }
        let kept = self.io.flush_and_wait();
        for resp in kept {
            self.enqueue_io_resp(resp);
        }
    }

    /// Persist `level.dat`'s owned keys (keeps `advance_time` coherent across
    /// restarts), plus the server-wide `world_clocks.dat`. No-op for
    /// sub-dimensions (no `level.dat` in their folder — `persist_level_dat`).
    /// The read-patch-encode-write runs on the fs-writer thread off a cloned
    /// `LevelDat` snapshot (`IOWorker.storeAsync`): the merge read of the old
    /// file and the gzip encode measured ~4.5 ms on the autosave tick (row 43).
    /// Only for a caller that has already drained the IO pool (shutdown after `save_dirty`'s flush, the plugin level flush); while
    /// chunk writes are still queued, use [`Self::save_level_dat_after_writes`].
    pub fn save_level_dat(&self) {
        if !self.persist_level_dat {
            return;
        }
        let dir = self.dir.clone();
        let dat = self.level_dat.clone();
        let wg_cfg = self.worldgen_config;
        let is_flat = self.generator.as_ref().is_some_and(|g| g.is_flat());
        crate::savetrace::record(|| "queued level.dat".to_string());
        crate::fswriter::submit(move || {
            write_level_dat(&dir, &dat);
            if !is_flat && !dir.join(WORLDGEN_IDENTITY_FILE).exists() {
                let _ = write_worldgen_identity_with_seed(&dir, wg_cfg, Some(dat.seed));
            }
        });
        self.save_world_clocks();
    }

    /// [`Self::save_level_dat`] for a save whose chunk writes are still queued (the autosave sweep, `save-all` without `flush`):
    /// `level.dat` and `world_clocks.dat` are queued on the fs-writer once every chunk and entity write already handed to the IO
    /// pool has completed (`ChunkIo::after_writes`), so the disk order is chunks first. Never waits on the disk.
    pub fn save_level_dat_after_writes(&self) {
        if !self.persist_level_dat {
            return;
        }
        let dir = self.dir.clone();
        let clocks_dir = dir.clone();
        let dat = self.level_dat.clone();
        let clocks = self.world_clocks();
        crate::savetrace::record(|| "queued level.dat".to_string());
        self.io.after_writes(move || {
            crate::fswriter::submit(move || write_level_dat(&dir, &dat));
            crate::saved_data::save_world_clocks(&clocks_dir, clocks);
        });
    }

    /// Write `<world>/data/minecraft/world_clocks.dat`, the
    /// `ServerClockManager` SavedData (`MinecraftServer`, the
    /// server-wide store `MinecraftServer` roots at the world's
    /// `data/`). Only the overworld owns it: its `dir` IS the world root, and
    /// a sub-dimension's folder must not get a copy.
    pub fn save_world_clocks(&self) {
        if !self.persist_level_dat {
            return;
        }
        crate::saved_data::save_world_clocks(&self.dir, self.world_clocks());
    }

    /// The clocks `world_clocks.dat` holds: the overworld's and the End's (`ServerClockManager`).
    fn world_clocks(&self) -> crate::saved_data::WorldClocks {
        crate::saved_data::WorldClocks {
            overworld: crate::saved_data::ClockState { total_ticks: self.level_dat.time_of_day, run: self.level_dat.overworld_run },
            the_end: crate::saved_data::ClockState { total_ticks: self.level_dat.end_clock_ticks, run: self.level_dat.end_run },
        }
    }
}

/// Split-borrow helper: engine state + chunk map for `LevelLightEngine`
/// calls (the tick thread owns both; the engine never touches
/// `loading`/`io`).
struct EngineWorldBorrow<'w> {
    chunks: &'w mut ChunkMap<LoadedChunk>,
    light: &'w mut mc_world::light::LevelLightEngine,
}

/// `RespawnData.DEFAULT` (`LevelData`): overworld, `BlockPos.ZERO`, yaw 0, pitch 0.
const DEFAULT_SPAWN: (BlockPos, f32, f32) = (BlockPos::new(0, 0, 0), 0.0, 0.0);

/// The world spawn of a `level.dat` `Data` tag, as `PrimaryLevelData` decodes it:
/// `input.get("spawn").read(RespawnData.CODEC).result().orElse(RespawnData.DEFAULT)`. `RespawnData.MAP_CODEC`
/// (`LevelData`) needs the dimension, the `pos` int array and both angles, with yaw in `[-180, 180]` and pitch in
/// `[-90, 90]` (`Codec.floatRange`, which also rejects NaN); any miss fails the whole decode and the spawn is the default,
/// position included. A world with no `spawn` key is a pre-26.1 save: `WorldSpawnDataFix` builds `spawn` from the
/// legacy `SpawnX/Y/Z` (missing = 0) and `SpawnAngle` (pitch 0) before the same codec runs.
fn read_spawn(data: &mc_nbt::Compound) -> (BlockPos, f32, f32) {
    let angles_ok = |yaw: f32, pitch: f32| (-180.0..=180.0).contains(&yaw) && (-90.0..=90.0).contains(&pitch);
    if let Some(spawn) = data.get("spawn") {
        let Some(spawn) = spawn.as_compound() else { return DEFAULT_SPAWN };
        let (Some(&[x, y, z]), Some(_), Some(yaw), Some(pitch)) =
            (spawn.get_int_array("pos"), spawn.get_str("dimension"), spawn.get_float("yaw"), spawn.get_float("pitch"))
        else {
            return DEFAULT_SPAWN;
        };
        if !angles_ok(yaw, pitch) {
            return DEFAULT_SPAWN;
        }
        return (BlockPos::new(x, y, z), yaw, pitch);
    }
    let yaw = data.get_float("SpawnAngle").unwrap_or(0.0);
    if !angles_ok(yaw, 0.0) {
        return DEFAULT_SPAWN;
    }
    let pos = BlockPos::new(
        data.get_int("SpawnX").unwrap_or(0),
        data.get_int("SpawnY").unwrap_or(0),
        data.get_int("SpawnZ").unwrap_or(0),
    );
    (pos, yaw, 0.0)
}

fn read_level_dat(dir: &Path) -> LevelDat {
    let mut dat = LevelDat::default();
    // `PlayerStorageFileFix` (4772, `PlayerStorageFileFix`): the legacy world-root
    // `playerdata/`, `advancements/` and `stats/` directories move under `players/` once, at world
    // open. Vanilla runs it only below `DataVersion` 4772 (`FileFixerUpper.requiresFileFixing`,
    // `FileFixerUpper`); this server runs it whenever the legacy directory exists,
    // because it wrote `playerdata/` under current `DataVersion`s before the path moved.
    crate::playerdata::migrate_legacy_dirs(dir);
    // The seed is NOT in `level.dat` for a 26.2 world, so it is read FIRST and
    // independently: every `return dat` below (a missing/short/unreadable
    // `level.dat`) must not lose it. Vanilla is the same shape —
    // `LevelStorageSource.getLevelDataAndDimensions` builds the seed from its
    // own SavedData file, not from the level tag.
    if let Some(seed) = read_world_gen_settings_seed(dir) {
        dat.seed = seed;
        dat.seed_hash = obfuscate_seed(seed);
    }
    let path = dir.join("level.dat");
    // A missing `level.dat` is a fresh world; an existing one that cannot
    // be read or decoded is lost metadata (seed fallbacks, spawn, pack
    // config) and must be loud — the matching save keeps it aside rather
    // than overwriting it (see `write_level_dat`).
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return dat,
        Err(e) => {
            tracing::error!("level.dat {} unreadable, falling back to defaults: {e}", path.display());
            return dat;
        }
    };
    let raw = match decompress_gzip(&bytes) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("level.dat {} undecodable, falling back to defaults: {e}", path.display());
            return dat;
        }
    };
    let Ok((_n, mut root)) = mc_nbt::read_named(&raw) else {
        tracing::error!("level.dat {} is not valid NBT, falling back to defaults", path.display());
        return dat;
    };
    let Some(data) = root.get_compound_mut("Data") else {
        tracing::error!("level.dat {} has no `Data` compound, falling back to defaults", path.display());
        return dat;
    };
    // The level-key fixers (4766 `DayTimeToClockFix`, 4771 `LevelDatDifficultyFix`) run on the
    // file's own `DataVersion`, as `DataFixers` does for `References.LEVEL`
    // (`DataFixers`). A missing `DataVersion` reads as -1
    // (`NbtUtils.getDataVersion`, `NbtUtils`), so both run.
    let data_version = data.get_int("DataVersion").unwrap_or(-1);
    mc_world::datafix::fix_level_dat(data, data_version);
    // `GameRuleRegistryFix` (4658) and the `game_rules` extraction of `LevelDatToSavedDataFileFix` (4772): a
    // pre-4772 `level.dat` carries the rules, and the port reads them from `game_rules.dat` only. Seeded before
    // the 4899 fixer below, which edits that file.
    crate::saved_data::seed_game_rules_from_level_dat(dir, data, data_version);
    // `ReenableSpectatorsGenerateChunksInHardcoreWorldsFileFix` (4899) runs after the level-key
    // fixers and only below its own schema version.
    crate::saved_data::reenable_spectators_generate_chunks(dir, data, data_version);
    // The weather half of `LevelDatToSavedDataPreparationFix` (4771): a pre-4771 `level.dat` keeps
    // the five weather fields at its root, and the port reads them from `weather.dat` only.
    crate::saved_data::seed_weather_from_level_dat(dir, data, data_version);
    // The clocks, in vanilla 26.2's order: the `minecraft:world_clocks`
    // SavedData when it exists, else what the datafixer would have made of
    // this `level.dat` (`saved_data::clocks_from_level_dat`).
    let clocks = crate::saved_data::read_world_clocks(dir)
        .unwrap_or_else(|| crate::saved_data::clocks_from_level_dat(data));
    dat.game_time = data.get_long("Time").unwrap_or_default();
    dat.time_of_day = clocks.overworld.total_ticks;
    dat.overworld_run = clocks.overworld.run;
    dat.end_clock_ticks = clocks.the_end.total_ticks;
    dat.end_run = clocks.the_end.run;
    // `PrimaryLevelData.parse`: a `level.dat` without the key is an
    // initialized world.
    dat.initialized = data.get_byte("initialized").is_none_or(|b| b != 0);
    // `PrimaryLevelData`: `spawn` is read through `RespawnData.CODEC` and a failed decode is `RespawnData.DEFAULT`.
    (dat.spawn, dat.spawn_yaw, dat.spawn_pitch) = read_spawn(&data);
    // `PrimaryLevelData.setTagData` keeps `hardcore` in
    // `difficulty_settings` (`LevelSettings.DifficultySettings.CODEC`); the
    // top-level boolean is the 26.1-and-earlier shape, still read for an old
    // world.
    if let Some(b) = data
        .get_compound("difficulty_settings")
        .and_then(|d| d.get_byte("hardcore"))
        .or_else(|| data.get_byte("hardcore"))
    {
        dat.hardcore = b != 0;
    }
    // 26.2 keeps the seed OUT of `level.dat`: `WorldGenSettings` is a
    // server-wide `SavedData` (`MinecraftServer`) whose file is
    // `<world>/data/minecraft/world_gen_settings.dat`
    // (`WorldGenSettings.TYPE`, `WorldGenSettings`). `level.dat`
    // carries NEITHER `WorldGenSettings` nor `RandomSeed` any more — those two
    // are datafix inputs (`PrimaryLevelData.setTagData`), which is
    // why the pre-26.2 shapes below are a fallback for an old world only.
    //
    // Reading only the retired shapes left `dat.seed` at the `LevelDat::default`
    // 0 for every 26.2 world: the world generated from seed 0 regardless of the
    // real one, AND every save rewrote `world_gen_settings.dat` with `seed: 0`,
    // destroying the seed vanilla needs to open the world.
    // A 26.1-and-earlier world carries the seed in `level.dat` instead; it is
    // only consulted when `world_gen_settings.dat` did not supply one.
    if dat.seed == 0 {
        if let Some(seed) = data
            .get_compound("WorldGenSettings")
            .and_then(|w| w.get_long("seed"))
            .or_else(|| data.get_long("RandomSeed"))
        {
            dat.seed = seed;
            dat.seed_hash = obfuscate_seed(seed);
        }
    }
    dat
}

/// Whether the world already records a seed — either in 26.2's
/// `world_gen_settings.dat` or in the retired `level.dat` keys. A world with
/// none is a fresh one and may adopt the configured seed.
/// Persisted non-secret worldgen identity file stored in the world root.
/// Prevents silently reopening an existing world with an incompatible profile or salt.
pub const WORLDGEN_IDENTITY_FILE: &str = "beichen_worldgen.json";

/// Non-secret worldgen identity recorded alongside `level.dat`.
/// Stores the profile name, a one-way SHA-256 fingerprint of `seed_salt`
/// (`"0"` when unsalted), and optionally the recorded public seed — never the
/// raw private salt secret.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorldgenIdentity {
    pub version: u32,
    pub profile: String,
    pub salted: bool,
    pub salt_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_seed: Option<i64>,
}

impl WorldgenIdentity {
    pub fn from_config(config: mc_worldgen::WorldgenConfig) -> Self {
        Self::from_config_and_seed(config, None)
    }

    pub fn from_config_and_seed(config: mc_worldgen::WorldgenConfig, public_seed: Option<i64>) -> Self {
        Self {
            version: 1,
            profile: config.profile.as_str().to_string(),
            salted: config.is_salted(),
            salt_fingerprint: config.salt_fingerprint(),
            public_seed,
        }
    }
}

/// True when `BEICHEN_ALLOW_WORLDGEN_MISMATCH=1|true|yes` explicitly opts into
/// opening an existing world with mismatched worldgen profile, salt, or seed.
pub fn allow_worldgen_mismatch_from_env() -> bool {
    std::env::var("BEICHEN_ALLOW_WORLDGEN_MISMATCH")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Read `<world>/beichen_worldgen.json` when present.
pub fn read_worldgen_identity(dir: &Path) -> anyhow::Result<Option<WorldgenIdentity>> {
    let path = dir.join(WORLDGEN_IDENTITY_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| anyhow::anyhow!("read {}: {e}", path.display()))?;
    let id: WorldgenIdentity = serde_json::from_str(&raw)
        .map_err(|e| anyhow::anyhow!("parse {}: {e}", path.display()))?;
    Ok(Some(id))
}

/// Atomically write `<world>/beichen_worldgen.json` (never writes the raw salt).
pub fn write_worldgen_identity(
    dir: &Path,
    config: mc_worldgen::WorldgenConfig,
) -> anyhow::Result<()> {
    write_worldgen_identity_with_seed(dir, config, None)
}

/// Like [`write_worldgen_identity`], also recording the public world seed.
pub fn write_worldgen_identity_with_seed(
    dir: &Path,
    config: mc_worldgen::WorldgenConfig,
    public_seed: Option<i64>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)
        .map_err(|e| anyhow::anyhow!("create {}: {e}", dir.display()))?;
    let id = WorldgenIdentity::from_config_and_seed(config, public_seed);
    let path = dir.join(WORLDGEN_IDENTITY_FILE);
    let tmp = dir.join(format!("{WORLDGEN_IDENTITY_FILE}.tmp.{}", std::process::id()));
    let body = serde_json::to_string_pretty(&id)? + "\n";
    std::fs::write(&tmp, body.as_bytes())
        .map_err(|e| anyhow::anyhow!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| anyhow::anyhow!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
    Ok(())
}

fn dir_has_mca(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten()
        .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("mca"))
}

fn world_has_existing_terrain(dir: &Path) -> bool {
    dir.join("level.dat").exists()
        || dir.join("data/minecraft/world_gen_settings.dat").exists()
        || dir_has_mca(&dir.join("region"))
        || dir_has_mca(&dir.join("dimensions/minecraft/overworld/region"))
}

/// Guard an existing world against reopening with an incompatible worldgen profile or salt
/// (which would produce permanent terrain discontinuities at chunk borders).
pub fn validate_or_record_worldgen_identity(
    dir: &Path,
    config: mc_worldgen::WorldgenConfig,
    allow_mismatch: bool,
) -> anyhow::Result<()> {
    validate_or_record_worldgen_identity_with_seed(dir, config, None, allow_mismatch)
}

/// Like [`validate_or_record_worldgen_identity`], also validating and recording
/// `public_seed` so a world cannot silently open with a conflicting seed.
pub fn validate_or_record_worldgen_identity_with_seed(
    dir: &Path,
    config: mc_worldgen::WorldgenConfig,
    public_seed: Option<i64>,
    allow_mismatch: bool,
) -> anyhow::Result<()> {
    let expected = WorldgenIdentity::from_config_and_seed(config, public_seed);
    if let Some(recorded) = read_worldgen_identity(dir)? {
        let seed_mismatch = matches!(
            (recorded.public_seed, expected.public_seed),
            (Some(a), Some(b)) if a != b
        );
        if recorded.profile != expected.profile
            || recorded.salt_fingerprint != expected.salt_fingerprint
            || seed_mismatch
        {
            let msg = format!(
                "worldgen identity mismatch in {}: world was created with profile={} salted={} (fp={}) seed={:?}, \
                 but configured with profile={} salted={} (fp={}) seed={:?}; reopening with incompatible settings \
                 would cause permanent chunk-border discontinuities (set BEICHEN_ALLOW_WORLDGEN_MISMATCH=1 to override)",
                dir.display(),
                recorded.profile,
                recorded.salted,
                recorded.salt_fingerprint,
                recorded.public_seed,
                expected.profile,
                expected.salted,
                expected.salt_fingerprint,
                expected.public_seed,
            );
            if allow_mismatch {
                tracing::warn!("{msg}");
                return Ok(());
            }
            anyhow::bail!("{msg}");
        }
        return Ok(());
    }

    if world_has_existing_terrain(dir) {
        let legacy_vanilla = WorldgenIdentity::from_config(mc_worldgen::WorldgenConfig::vanilla());
        if expected.profile != legacy_vanilla.profile
            || expected.salt_fingerprint != legacy_vanilla.salt_fingerprint
        {
            let msg = format!(
                "worldgen identity mismatch in {}: existing world has no {} (assumed unsalted Vanilla 26.4), \
                 but configured with profile={} salted={}; reopening with incompatible settings \
                 would cause permanent chunk-border discontinuities (set BEICHEN_ALLOW_WORLDGEN_MISMATCH=1 to override)",
                dir.display(),
                WORLDGEN_IDENTITY_FILE,
                expected.profile,
                expected.salted,
            );
            if allow_mismatch {
                tracing::warn!("{msg}");
                return Ok(());
            }
            anyhow::bail!("{msg}");
        }
        return Ok(());
    }

    if dir.exists() || config != mc_worldgen::WorldgenConfig::vanilla() {
        write_worldgen_identity_with_seed(dir, config, public_seed)?;
    }
    Ok(())
}

/// The seed recorded in `<world>/data/minecraft/world_gen_settings.dat` or `<world>/level.dat`,
/// or `None` when the world has not recorded a seed yet.
pub fn read_recorded_seed(dir: &Path) -> Option<i64> {
    if let Some(s) = read_world_gen_settings_seed(dir) {
        return Some(s);
    }
    let bytes = std::fs::read(dir.join("level.dat")).ok()?;
    let raw = decompress_gzip(&bytes).ok()?;
    let (_n, root) = mc_nbt::read_named(&raw).ok()?;
    let data = root.get_compound("Data")?;
    data.get_compound("WorldGenSettings")
        .and_then(|w| w.get_long("seed"))
        .or_else(|| data.get_long("RandomSeed"))
}

fn world_has_recorded_seed(dir: &Path) -> bool {
    read_recorded_seed(dir).is_some()
}

/// `WorldGenSettings.options().seed()` from
/// `<world>/data/minecraft/world_gen_settings.dat`.
///
/// `SavedDataStorage.readTagFromDisk` reads the `data` compound of the file
/// (`SavedDataStorage`), and `WorldOptions.CODEC` names the field `seed`,
/// so the value is `data.seed`. A missing or malformed file is not an error
/// here: a world that never had one (a fresh generated world, or anything
/// written before this server wrote the file) falls through to the legacy
/// `level.dat` keys, and vanilla's own behaviour for the missing file is the
/// "random world seed" fallback the log warns about.
pub fn read_world_gen_settings_seed(dir: &Path) -> Option<i64> {
    let bytes = std::fs::read(dir.join("data/minecraft/world_gen_settings.dat")).ok()?;
    let raw = decompress_gzip(&bytes).ok()?;
    let (_n, root) = mc_nbt::read_named(&raw).ok()?;
    root.get_compound("data")?.get_long("seed")
}

/// `PrimaryLevelData.setTagData` (`PrimaryLevelData`): the `Version` tag from
/// `writeVersionTag` and `DataVersion` from `NbtUtils.addCurrentDataVersion`, both of the release this
/// build runs. Written on every save: a 26.3 save of a 26.2-era `level.dat` stamps 5023, so a later boot does
/// not re-run the level-file fixes on converted keys.
fn put_current_version_tags(data: &mut mc_nbt::Compound) {
    let mut version = mc_nbt::Compound::default();
    version.put_str("Name", mc_data::WORLD_VERSION_NAME);
    version.put_int("Id", mc_data::DATA_VERSION);
    version.put_byte("Snapshot", (!mc_data::WORLD_VERSION_STABLE) as i8);
    version.put_str("Series", mc_data::WORLD_VERSION_SERIES);
    data.insert("Version", mc_nbt::Tag::Compound(version));
    data.put_int("DataVersion", mc_data::DATA_VERSION);
}

/// Write `level.dat`'s [`read_level_dat`] keys from `dat`.
///
/// Like vanilla `LevelStorageAccess.saveDataTag`
/// (`LevelStorageSource`,
/// called from `MinecraftServer.saveAllChunks`
/// `MinecraftServer`), the save writes the
/// tag unconditionally — a world without a `level.dat` gets one created,
/// with the minimal shape `beichen-pregen` writes. The old read-modify-write
/// early-returned on a missing file, so a world without one (any `source =
/// "generate"` world before a pregen) dropped `DayTime` on every stop: the
/// next boot fell back to `LevelDat::default` (noon) and sky-exposed undead
/// burned (`Mob.burnUndead`, `Mob`). An existing file keeps
/// every foreign key; only the keys `read_level_dat` consumes are refreshed.
fn write_level_dat(dir: &Path, dat: &LevelDat) {
    let path = dir.join("level.dat");
    let fresh_root = || {
        let mut wgs = mc_nbt::Compound::default();
        wgs.put_long("seed", dat.seed);
        wgs.put_byte("generate_features", 1);
        let mut data = mc_nbt::Compound::default();
        data.put_int("version", 19133);
        data.insert("WorldGenSettings", mc_nbt::Tag::Compound(wgs));
        let mut root = mc_nbt::Compound::default();
        root.insert("Data", mc_nbt::Tag::Compound(data));
        (String::new(), root)
    };
    let (name, mut root) = match std::fs::read(&path) {
        Ok(bytes) => match decompress_gzip(&bytes).ok().and_then(|raw| mc_nbt::read_named(&raw).ok()) {
            Some(parsed) => parsed,
            None => {
                // The read-modify-write must never silently overwrite a
                // file it could not decode: every foreign key in it
                // (pack config, spawn, datapack state) would vanish.
                // Keep the original bytes beside it — the `level.dat`
                // twin of `PlayerDataStorage.backup` — then write fresh.
                tracing::error!(
                    "level.dat {} is unreadable; keeping the original aside before writing a fresh one",
                    path.display()
                );
                crate::playerdata::quarantine_copy(&path);
                fresh_root()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fresh_root(),
        Err(e) => {
            tracing::error!("level.dat {} unreadable ({e}); writing a fresh one", path.display());
            fresh_root()
        }
    };
    if root.get_compound("Data").is_none() {
        tracing::warn!("level.dat {} has no `Data` compound; an empty one is created on save", path.display());
        root.insert("Data", mc_nbt::Tag::Compound(mc_nbt::Compound::default()));
    }
    if let Some(data) = root.get_compound_mut("Data") {
        data.insert("Time", mc_nbt::Tag::Long(dat.game_time));
        put_current_version_tags(data);
        // `tag.putBoolean("initialized", this.initialized)` (`PrimaryLevelData`).
        data.put_byte("initialized", dat.initialized as i8);
        // `DayTime` is NOT written: 26.2 keeps the day clock in the
        // `minecraft:world_clocks` SavedData
        // (`<world>/data/minecraft/world_clocks.dat`,
        // `ServerClockManager.TYPE`), and `PrimaryLevelData` writes only `Time`
        // (`DayTimeToClockFix` + `LevelDatToSavedDataFileFix
        //  move it out on load and delete the key). Writing it back made
        // every ours-save carry a field vanilla's does not.
        data.remove("DayTime");
        // Likewise the 4766..4771 `world_clocks` map
        // (`LevelDatToSavedDataFileFix` extracts it to the file and
        // drops the key): left behind, a vanilla boot of an old-`DataVersion`
        // world would run that file fix again and overwrite our
        // `world_clocks.dat` with the stale map.
        data.remove("world_clocks");
        // `PrimaryLevelData.setTagData` does NOT write
        // `RandomSeed` or `WorldGenSettings`: 26.2 keeps the seed in
        // `LevelSettings.worldOptions` (`WorldDataConfiguration`), and both
        // legacy keys are datafix INPUTS (`WorldSpawnDataFix`). Writing them
        // back made our save differ from vanilla's for a world neither server
        // had changed, and a stale `RandomSeed` would win the read over the
        // real seed on a later vanilla boot.
        data.remove("RandomSeed");
        data.remove("WorldGenSettings");
        // `PrimaryLevelData.saveWithoutPlayers`: `spawn` is `RespawnData.CODEC` — `dimension`, the `pos`
        // int array, `yaw` and `pitch`. The legacy `SpawnX/Y/Z` keys are retired.
        let mut spawn = mc_nbt::Compound::default();
        spawn.put_str("dimension", "minecraft:overworld");
        spawn.insert("pos", mc_nbt::Tag::IntArray(vec![dat.spawn.x, dat.spawn.y, dat.spawn.z]));
        spawn.put_float("yaw", dat.spawn_yaw);
        spawn.put_float("pitch", dat.spawn_pitch);
        data.insert("spawn", mc_nbt::Tag::Compound(spawn));
        data.remove("SpawnX");
        data.remove("SpawnY");
        data.remove("SpawnZ");
        data.remove("SpawnAngle");
        // `PrimaryLevelData.setTagData` writes `hardcore` only via
        // `difficulty_settings.hardcore`; the top-level boolean is 26.1-and-
        // earlier. Keep the compound in sync and drop the bare key.
        if let Some(ds) = data.get_compound_mut("difficulty_settings") {
            ds.put_byte("hardcore", dat.hardcore as i8);
            if dat.hardcore {
                ds.put_str("difficulty", "hard");
                ds.put_byte("locked", 1);
            }
        } else {
            let mut ds = mc_nbt::Compound::default();
            ds.put_str("difficulty", if dat.hardcore { "hard" } else { "easy" });
            ds.put_byte("hardcore", dat.hardcore as i8);
            ds.put_byte("locked", dat.hardcore as i8);
            data.insert("difficulty_settings", mc_nbt::Tag::Compound(ds));
        }
        data.remove("hardcore");
        // `PrimaryLevelData.setTagData` ALWAYS writes these
        // (`PrimaryLevelData`), so a world that never had them
        // (a generated one, or one whose level.dat we created) must get
        // vanilla's values back — not stay missing.
        //
        // `DataPacks` is the load-bearing one: `LevelStorageSource.getPackConfig`
        // parses it out of `level.dat` and the datapack repository selects its
        // enabled set from it, so a missing `DataPacks` makes vanilla fall back
        // to `DataPackConfig.DEFAULT` and silently change the world's feature
        // set. `DataPackConfig.DEFAULT` is `(["vanilla"], [])`
        // (`DataPackConfig`).
        if data.get_compound("DataPacks").is_none() {
            let mut packs = mc_nbt::Compound::default();
            packs.insert(
                "Enabled",
                mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![mc_nbt::Tag::String(
                    "vanilla".to_string(),
                )])),
            );
            packs.insert("Disabled", mc_nbt::Tag::List(mc_nbt::List::from_vec(Vec::new())));
            data.insert("DataPacks", mc_nbt::Tag::Compound(packs));
        }
        // `put("ServerBrands", …)`, `putBoolean("WasModded", …)`
        // : the brands this world was opened by, and whether a
        // non-vanilla server touched it.
        if data.get("ServerBrands").is_none() {
            data.insert(
                "ServerBrands",
                mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![mc_nbt::Tag::String(
                    "vanilla".to_string(),
                )])),
            );
        }
        if data.get("WasModded").is_none() {
            data.put_byte("WasModded", 0);
        }
        // `tag.putInt("GameType", settings.gameType().getId())` —
        // survival.
        if data.get("GameType").is_none() {
            data.put_int("GameType", 0);
        }
        // `tag.putString("LevelName", settings.levelName())`.
        if data.get("LevelName").is_none() {
            data.put_str("LevelName", "");
        }
        // `tag.putBoolean("allowCommands", settings.allowCommands())`.
        if data.get("allowCommands").is_none() {
            data.put_byte("allowCommands", 0);
        }
    }
    let mut raw_out = Vec::new();
    if let Err(e) = mc_nbt::write_named(&name, &root, &mut raw_out) {
        tracing::error!("level.dat {} encode failed, save skipped: {e}", path.display());
        return;
    }
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    if let Err(e) = enc.write_all(&raw_out) {
        tracing::error!("level.dat {} compress failed, save skipped: {e}", path.display());
        return;
    }
    if let Ok(gz) = enc.finish() {
        // Already on the fs-writer (`save_level_dat` submits the whole
        // read-patch-encode-write as one job): write inline rather than queue
        // a nested job, so `fswriter::drain` still waits for it.
        if crate::fswriter::write_atomic_now(&path, &gz, "level.dat") {
            crate::savetrace::record(|| "written level.dat".to_string());
        }
    }
}

/// Maximum decompressed size accepted for world metadata `.dat` files (`level.dat`, etc.).
const MAX_METADATA_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;

/// gzip decompress via flate2 (zlib-rs backend, per workspace), bounded against gzip bombs.
pub(crate) fn decompress_gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let d = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    d.take((MAX_METADATA_DECOMPRESSED_BYTES + 1) as u64).read_to_end(&mut out)?;
    if out.len() > MAX_METADATA_DECOMPRESSED_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "gzip world metadata exceeds maximum decompressed size",
        ));
    }
    Ok(out)
}

/// `BiomeManager.obfuscateSeed` — `Hashing.sha256().hashLong(seed).asLong()`:
/// SHA-256 over the seed's *little-endian* 8 bytes, first 8 bytes of the
/// digest read little-endian (Guava `asLong` reads LE).
pub fn obfuscate_seed(seed: i64) -> i64 {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(seed.to_le_bytes());
    let digest = h.finalize();
    i64::from_le_bytes(digest[..8].try_into().unwrap())
}

/// Dirty chunks encoded per tick by `World::drain_autosave`. Matches the POI
/// writer's per-tick budget (`poi.tick(4)`). A filled cell is ~200 chunks, so a
/// full autosave spans ~50 ticks, about 6 ms of encoding per tick instead of a
/// single ~300 ms tick.
const AUTOSAVE_CHUNKS_PER_TICK: usize = 4;

/// One queued block-entity persist job. Positions only — the live struct is
/// looked up at drain time so the job carries no stale clone and is `Copy`.
#[derive(Clone, Copy, Debug)]
pub enum BePersist {
    BrewingStand(BlockPos),
    Furnace(BlockPos),
    Campfire(BlockPos),
    ShulkerBox(BlockPos),
    MovingPiston(BlockPos),
    Spawner(BlockPos),
    TrialSpawner(BlockPos),
    Vault(BlockPos),
    CreakingHeart(BlockPos),
    Beehive(BlockPos),
    Beacon(BlockPos),
    CommandBlock(BlockPos),
    EndGateway(BlockPos),
    Jukebox(BlockPos),
    Lectern(BlockPos),
    ChiseledBookshelf(BlockPos),
    Brushable(BlockPos),
    DecoratedPot(BlockPos),
    Shelf(BlockPos),
    PotentSulfur(BlockPos),
    SculkSensor(BlockPos),
    SculkShrieker(BlockPos),
    SculkCatalyst(BlockPos),
}

impl BePersist {
    /// The block position the job persists, whatever the family.
    fn pos(self) -> BlockPos {
        match self {
            Self::BrewingStand(p)
            | Self::Furnace(p)
            | Self::Campfire(p)
            | Self::ShulkerBox(p)
            | Self::MovingPiston(p)
            | Self::Spawner(p)
            | Self::TrialSpawner(p)
            | Self::Vault(p)
            | Self::CreakingHeart(p)
            | Self::Beehive(p)
            | Self::Beacon(p)
            | Self::CommandBlock(p)
            | Self::EndGateway(p)
            | Self::Jukebox(p)
            | Self::Lectern(p)
            | Self::ChiseledBookshelf(p)
            | Self::Brushable(p)
            | Self::DecoratedPot(p)
            | Self::Shelf(p)
            | Self::PotentSulfur(p)
            | Self::SculkSensor(p)
            | Self::SculkShrieker(p)
            | Self::SculkCatalyst(p) => p,
        }
    }
}

/// Block-entity persists run per tick by `World::drain_autosave`
/// (`SerializableChunkData.copyOf` runs the same `saveWithoutMetadata` encode
/// on the tick thread, but only for the chunks that save). The UHC lobby
/// carries ~430 live entries and the whole sweep measured 21-26 ms; at this
/// budget a sweep that size lands ~0.5 ms on each of ~54 ticks (row 43).
const AUTOSAVE_BES_PER_TICK: usize = 8;

/// Dirty chunks moved to the async IO writer (`io.save_owned` — zero-clone, off-thread
/// NBT/zlib) per tick by the live unload sweep.
pub const UNLOAD_DIRTY_CHUNKS_PER_TICK: usize = 32;

/// Clean chunks dropped per tick by the live unload sweep (no terrain serialization,
/// bounded jointly with [`UNLOAD_WALL_CLOCK_BUDGET`] during live play).
pub const UNLOAD_CLEAN_CHUNKS_PER_TICK: usize = 96;

/// Wall-clock eviction budget per tick for live play (skipped in empty-server `/pregen`
/// fast mode so pregen unloads stay at full `256/256` throughput).
pub const UNLOAD_WALL_CLOCK_BUDGET: std::time::Duration = std::time::Duration::from_micros(2_500);

/// Depth of [`World::unload_journal`]: the last evictions kept for
/// testkit/debug assertions (a whole join view is 441 chunks at radius 10,
/// but a gap regression is visible in the first few).
const UNLOAD_JOURNAL_CAP: usize = 512;

/// `MinecraftServer.autosavePeriod` (6000 ticks, `MinecraftServer`).
/// `BEICHEN_AUTOSAVE_TICKS` overrides the period so save-path measurements
/// can run autosaves minutes apart instead of five; production never sets
/// it, so the default is the vanilla one.
fn autosave_period() -> u32 {
    static PERIOD: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| {
        std::env::var("BEICHEN_AUTOSAVE_TICKS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n: &u32| n > 0)
            .unwrap_or(6000)
    });
    *PERIOD
}
impl World {
    /// Start this tick's IO drain: move the workers' finished responses into
    /// the priority-tiered backlog and open a new `io_epoch` (the frame fail-safe
    /// counts waits per epoch). Call once per tick per level, before
    /// [`Self::next_io_resp`].
    pub fn begin_io_tick(&mut self) {
        self.restore_poi_deferred();
        self.io_epoch += 1;
        self.entity_loads_this_tick = 0;
        self.inline_frames_this_tick = 0;
        for resp in self.io.drain() {
            self.enqueue_io_resp(resp);
        }
        self.io.drain_poi_scans(&mut self.precomputed_poi_scans);
        // Keep `load_priority` bounded even if generator views were cancelled externally.
        if self.load_priority.len() > self.loading.len() + 256 {
            self.load_priority
                .retain(|pos, _| self.loading.contains(pos) || self.io_loaded_payloads.contains_key(pos));
        }
    }

    /// Restore any `Loaded` chunks deferred during this tick's install loop
    /// because their POI wasn't resident yet back to the front of their priority
    /// queues in exact original FIFO order.
    pub fn restore_poi_deferred(&mut self) {
        for tier in 0..3usize {
            if !self.io_poi_deferred[tier].is_empty() {
                for pos in self.io_poi_deferred[tier].drain(..).rev() {
                    self.io_loaded_queues[tier].push_front(pos);
                }
            }
        }
        if !self.io_backlog_poi_deferred.is_empty() {
            for resp in self.io_backlog_poi_deferred.drain(..).rev() {
                self.io_backlog.push_front(resp);
            }
        }
    }

    fn enqueue_io_resp(&mut self, resp: IoResp) {
        match resp {
            IoResp::Loaded { pos, .. } => {
                let prio = self
                    .load_priority
                    .get(&pos)
                    .copied()
                    .unwrap_or(crate::chunkio::LoadPriority::Low);
                if !self.io_loaded_payloads.contains_key(&pos) {
                    self.io_loaded_payloads.insert(pos, (resp, prio));
                    self.io_loaded_queues[prio.as_index()].push_back(pos);
                } else {
                    self.io_backlog.push_back(resp);
                }
            }
            IoResp::Framed { pos, .. } | IoResp::FramedBedrock { pos, .. } => {
                // Dedicated framing workers run on already-resident chunks and only
                // populate `framed_cache` — they never depend on `EntityChunkState::Pending`.
                // Route straight to `io_pass` whenever no terrain `Loaded` is pending for `pos`
                // so finished frames are never trapped behind 40,000 `EntitiesLoaded` entries.
                if !self.loading.contains(&pos) && !self.io_loaded_payloads.contains_key(&pos) {
                    self.io_pass.push_back(resp);
                } else {
                    self.io_backlog.push_back(resp);
                }
            }
            IoResp::EntitiesLoaded { .. } => {
                self.io_entities_backlog.push_back(resp);
            }
            other => self.io_backlog.push_back(other),
        }
    }

    fn peek_loaded_pos(&self, priority: crate::chunkio::LoadPriority) -> Option<ChunkPos> {
        let tier = priority.as_index();
        self.io_loaded_queues[tier]
            .iter()
            .copied()
            .find(|pos| self.io_loaded_payloads.contains_key(pos))
    }

    /// Next completion to apply, spending `budget` on the work each one costs on the tick thread. `IoResp::Loaded`
    /// (one region read installed: light init, packet body, frame snapshot, POI scan) drains in priority-tier FIFO
    /// order (`High` → `Mid` → `Low`), while the budget allows it and while the budget's install count is unspent.
    /// Everything else is cheap and passes once it is at the front.
    ///
    /// A `Loaded` that does not fit is **left in the queue** (its position stays in `loading`, so `request_load`
    /// does not queue it twice). Responses behind it are not held back: the ones that may pass it are handed out
    /// first (see [`Self::pass_blocked_install`]). Returns `None` when the queue is empty or nothing may pass.
    ///
    /// `budget` is wall time left in this tick's chunk-IO share
    /// (`MinecraftServer.haveTime`, `MinecraftServer`: vanilla
    /// spends its tick slack the same way — `ChunkMap.processUnloads` and
    /// `saveChunksEagerly` drain `while (haveTime.getAsBoolean())`,
    /// `ChunkMap`, and chunk installs go through
    /// the `haveTime`-gated main-thread executor,
    /// `ServerChunkCache`).
    pub fn next_io_resp(&mut self, budget: &mut IoBudget) -> Option<IoResp> {
        self.restore_poi_deferred();
        self.next_io_resp_where(budget, |_| true)
    }

    /// Non-blocking variant of [`Self::next_io_resp`] that skips any `Loaded`
    /// chunk for which `can_install(pos)` returns `false` (e.g., POI not yet
    /// resident) without head-of-line blocking ready chunks behind it in the
    /// same or lower priority tiers. Deferred chunks remain queued and are
    /// restored to the front of their tiers by [`Self::restore_poi_deferred`]
    /// at the end of the install loop.
    pub fn next_io_resp_where(
        &mut self,
        budget: &mut IoBudget,
        mut can_install: impl FnMut(ChunkPos) -> bool,
    ) -> Option<IoResp> {
        if let Some(resp) = self.io_pass.pop_front() {
            return Some(resp);
        }
        for prio in [crate::chunkio::LoadPriority::High, crate::chunkio::LoadPriority::Mid] {
            if let Some(res) = self.pop_installable_tier(prio, budget, &mut can_install) {
                return res;
            }
        }
        // Drain non-`Loaded` responses (saves, flushes, frames) ahead of `Low`
        // outer-ring installs, followed by bounded `EntitiesLoaded` completions so
        // high/mid chunks' entities are never starved behind outer-ring terrain reads
        // while tens of thousands of entity loads cannot blow the tick budget.
        if let Some(front) = self.io_backlog.front()
            && !matches!(front, IoResp::Loaded { .. })
        {
            if matches!(front, IoResp::EntitiesLoaded { .. })
                && (!budget.allows(std::time::Duration::ZERO)
                    || (!budget.install_cost.is_zero()
                        && self.entity_loads_this_tick >= MAX_ENTITY_LOADS_PER_TICK))
            {
                self.pass_blocked_install();
                return self.io_pass.pop_front();
            }
            if matches!(front, IoResp::EntitiesLoaded { .. }) {
                self.entity_loads_this_tick += 1;
            }
            return self.io_backlog.pop_front();
        }
        if !self.io_entities_backlog.is_empty() {
            let under_cap = budget.install_cost.is_zero()
                || self.entity_loads_this_tick < MAX_ENTITY_LOADS_PER_TICK;
            if under_cap && budget.allows(std::time::Duration::ZERO) {
                self.entity_loads_this_tick += 1;
                return self.io_entities_backlog.pop_front();
            }
        }
        if let Some(res) = self.pop_installable_tier(
            crate::chunkio::LoadPriority::Low,
            budget,
            &mut can_install,
        ) {
            return res;
        }
        while let Some(front) = self.io_backlog.front() {
            match front {
                IoResp::Loaded { pos, .. } => {
                    if budget.installs == 0 || !budget.allows(budget.install_cost) {
                        self.pass_blocked_install();
                        return self.io_pass.pop_front();
                    }
                    let pos = *pos;
                    if !self.pregen_probes.contains(&pos) && !can_install(pos) {
                        if let Some(deferred) = self.io_backlog.pop_front() {
                            self.io_backlog_poi_deferred.push(deferred);
                            self.poi_held_skips += 1;
                        }
                        continue;
                    }
                    budget.spend_install(budget.install_cost);
                    return self.io_backlog.pop_front();
                }
                IoResp::EntitiesLoaded { .. } => {
                    if !budget.allows(std::time::Duration::ZERO)
                        || (!budget.install_cost.is_zero()
                            && self.entity_loads_this_tick >= MAX_ENTITY_LOADS_PER_TICK)
                    {
                        self.pass_blocked_install();
                        return self.io_pass.pop_front();
                    }
                    self.entity_loads_this_tick += 1;
                    return self.io_backlog.pop_front();
                }
                _ => return self.io_backlog.pop_front(),
            }
        }
        None
    }

    /// Pop the first installable `Loaded` in `prio`. Returns:
    /// - `Some(Some(resp))` when a ready `Loaded` or pass-through response was popped,
    /// - `Some(None)` when the budget was exhausted and nothing could pass,
    /// - `None` when the tier has no installable chunks right now (all empty or POI-deferred).
    fn pop_installable_tier(
        &mut self,
        prio: crate::chunkio::LoadPriority,
        budget: &mut IoBudget,
        can_install: &mut impl FnMut(ChunkPos) -> bool,
    ) -> Option<Option<IoResp>> {
        let tier = prio.as_index();
        let max_defers = if budget.install_cost.is_zero() {
            usize::MAX
        } else {
            MAX_POI_DEFERS_PER_TIER
        };
        let mut deferred_here = 0usize;
        while let Some(&pos) = self.io_loaded_queues[tier].front() {
            let current = self
                .io_loaded_payloads
                .get(&pos)
                .is_some_and(|(_, p)| *p == prio);
            if !current {
                self.io_loaded_queues[tier].pop_front();
                continue;
            }
            if budget.installs == 0 || !budget.allows(budget.install_cost) {
                self.pass_blocked_install();
                return Some(self.io_pass.pop_front());
            }
            if !self.pregen_probes.contains(&pos) && !can_install(pos) {
                if deferred_here >= max_defers || !budget.allows(std::time::Duration::ZERO) {
                    return None;
                }
                self.io_loaded_queues[tier].pop_front();
                self.io_poi_deferred[tier].push(pos);
                self.poi_held_skips += 1;
                deferred_here += 1;
                continue;
            }
            self.io_loaded_queues[tier].pop_front();
            if let Some((resp, _)) = self.io_loaded_payloads.remove(&pos) {
                budget.spend_install(budget.install_cost);
                return Some(Some(resp));
            }
        }
        None
    }

    /// The next response while the front `Loaded` is held outside the budget (its POI is not resident yet, see
    /// [`Self::front_loaded_pos`]): the held install stays queued, and the responses that may pass it are handed out
    /// first, as [`Self::next_io_resp`] does for a blocked budget. Framed packets, saves and flushes behind a held
    /// install therefore still run on the same tick. Nothing is spent from the budget.
    pub fn next_io_resp_held(&mut self) -> Option<IoResp> {
        if let Some(resp) = self.io_pass.pop_front() {
            return Some(resp);
        }
        self.pass_blocked_install();
        self.io_pass.pop_front()
    }

    /// Move the responses that may pass a blocked install from `io_backlog` to `io_pass`, keeping the order of both
    /// queues. Every `Loaded` in the backlog is blocked for this call, so a response may pass only when no earlier
    /// queued `Loaded` or `EntitiesLoaded` is for its chunk: each chunk's responses keep their order. `Framed`,
    /// `Saved`, `EntitiesSaved` and `Flushed` are handled per chunk or not at all, so they may run ahead of another
    /// chunk's install. `EntitiesLoaded` never passes: its handler reads whether the chunk is ticking, which depends
    /// on its neighbours' installs. Nothing is spent from the budget. Done in one sweep, so a tick with a blocked
    /// install costs O(queue) rather than a rescan of the blocked prefix per response.
    fn pass_blocked_install(&mut self) {
        if self.io_backlog.is_empty()
            || !self
                .io_backlog
                .iter()
                .any(|resp| !matches!(resp, IoResp::Loaded { .. } | IoResp::EntitiesLoaded { .. }))
        {
            return;
        }
        let mut held_terrain = FxHashSet::default();
        let mut held_entities = FxHashSet::default();
        let mut keep = VecDeque::with_capacity(self.io_backlog.len());
        for resp in self.io_backlog.drain(..) {
            if may_pass_blocked_install(
                &mut held_terrain,
                &mut held_entities,
                &self.io_loaded_payloads,
                &resp,
            ) {
                self.io_pass.push_back(resp);
            } else {
                keep.push_back(resp);
            }
        }
        self.io_backlog = keep;
    }

    /// Push an `IoResp` that was already taken off the queue back to the **front** of the queue it came from (the
    /// response the caller could not apply this tick). Keeps arrival order intact for the next [`Self::next_io_resp`].
    pub fn defer_io_resp(&mut self, resp: IoResp) {
        if matches!(resp, IoResp::Loaded { .. }) {
            self.io_backlog.push_front(resp);
        } else {
            self.io_pass.push_front(resp);
        }
    }

    /// Next generator-pool response to install, spending `budget` on it like
    /// [`Self::next_io_resp`] spends it on a region-read install: a generated
    /// chunk still costs its install (light init, body, frame snapshot) plus
    /// `spawnOriginalMobs` on this thread. Responses drained and not installed
    /// stay in `gen_backlog` for the next tick, so a budgeted host never drops
    /// a generated chunk. `None` when nothing is queued or the next response
    /// does not fit.
    pub fn next_gen_resp(&mut self, budget: &mut IoBudget, cost: std::time::Duration) -> Option<crate::chunkgen::GenResp> {
        if self.gen_backlog.is_empty() {
            let Some(generator) = &self.generator else { return None };
            self.gen_backlog.extend(generator.drain());
        }
        if self.gen_backlog.is_empty() || budget.installs == 0 || !budget.allows(cost) {
            return None;
        }
        budget.spend_install(cost);
        self.gen_backlog.pop_front()
    }

    /// Generator responses still waiting for an install slot.
    pub fn gen_backlog_len(&self) -> usize {
        self.gen_backlog.len()
    }

    /// Chunks ready for promotion (either in the ready replay queue or in the ticking-promotion FIFO).
    pub fn promote_backlog_len(&self) -> usize {
        self.promoted_pending.len() + self.post_process_ready_len()
    }

    /// Entity reads the tick path has taken off the IO channel but not yet applied: `EntitiesLoaded` in the backlog and
    /// the pass-through queue, in arrival order. Shutdown applies them with [`Self::on_io_resp`] (see
    /// `drain_entity_loads`), since the tick loop that consumes the backlog has stopped by then. Chunk installs stay
    /// queued: shutdown does not install chunks it is about to store.
    pub fn take_entity_reads_for_shutdown(&mut self) -> Vec<IoResp> {
        let mut out: Vec<IoResp> = self.io_entities_backlog.drain(..).collect();
        for queue in [&mut self.io_pass, &mut self.io_backlog] {
            let mut keep = VecDeque::with_capacity(queue.len());
            for resp in queue.drain(..) {
                if matches!(resp, IoResp::EntitiesLoaded { .. }) {
                    out.push(resp);
                } else {
                    keep.push_back(resp);
                }
            }
            *queue = keep;
        }
        out
    }

    /// Completions still waiting for an install slot or a hand-out (the queued responses, all kinds).
    pub fn io_backlog_len(&self) -> usize {
        self.io_loaded_payloads.len()
            + self.io_backlog.len()
            + self.io_entities_backlog.len()
            + self.io_backlog_poi_deferred.len()
            + self.io_pass.len()
    }

    /// Chunk positions of the `Loaded` completions waiting in the backlog, in priority-tier
    /// drain order (`High` → `Mid` → `Low` → legacy backlog). The host starts their POI reads
    /// from these before they install.
    pub fn backlog_loaded_positions(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        let tiered = (0..3usize).flat_map(move |tier| {
            self.io_loaded_queues[tier].iter().copied().filter(move |pos| {
                self.io_loaded_payloads
                    .get(pos)
                    .is_some_and(|(_, p)| p.as_index() == tier)
                    && !self.pregen_probes.contains(pos)
            })
        });
        let legacy = self.io_backlog.iter().filter_map(|resp| match resp {
            IoResp::Loaded { pos, .. } if !self.pregen_probes.contains(pos) => Some(*pos),
            _ => None,
        });
        tiered.chain(legacy)
    }

    /// The chunk of the front completion when it is a `Loaded` one. The host installs it only when its POI is resident.
    pub fn front_loaded_pos(&self) -> Option<ChunkPos> {
        if !self.io_pass.is_empty() {
            return None;
        }
        for prio in [crate::chunkio::LoadPriority::High, crate::chunkio::LoadPriority::Mid] {
            if let Some(pos) = self.peek_loaded_pos(prio) {
                return (!self.pregen_probes.contains(&pos)).then_some(pos);
            }
        }
        if let Some(front) = self.io_backlog.front()
            && !matches!(front, IoResp::Loaded { .. })
        {
            return None;
        }
        if let Some(pos) = self.peek_loaded_pos(crate::chunkio::LoadPriority::Low) {
            return (!self.pregen_probes.contains(&pos)).then_some(pos);
        }
        match self.io_backlog.front()? {
            // A pregeneration probe never installs, so it needs no POI and must not hold the queue.
            IoResp::Loaded { pos, .. } if !self.pregen_probes.contains(pos) => Some(*pos),
            _ => None,
        }
    }

    /// Drain every queued completion, installs capped by `max_installs` but
    /// with no wall-clock share — the offline hosts and the test harness
    /// (`World::open_at` users) tick without pacing, so there is no tick
    /// deadline to respect. The paced server uses [`Self::begin_io_tick`] +
    /// [`Self::next_io_resp`] instead.
    pub fn drain_io(&mut self, max_installs: usize) -> Vec<IoResp> {
        self.begin_io_tick();
        let mut budget = IoBudget::unlimited(max_installs);
        let mut out = Vec::new();
        while let Some(resp) = self.next_io_resp(&mut budget) {
            out.push(resp);
        }
        out
    }
}

/// Whether `resp` may pass a blocked install, given the `Loaded`/`EntitiesLoaded` responses queued ahead of it
/// (`held`, plus the priority-tiered `loaded_payloads`). See [`World::next_io_resp`].
fn may_pass_blocked_install(
    held_terrain: &mut FxHashSet<ChunkPos>,
    held_entities: &mut FxHashSet<ChunkPos>,
    loaded_payloads: &FxHashMap<ChunkPos, (IoResp, crate::chunkio::LoadPriority)>,
    resp: &IoResp,
) -> bool {
    match resp {
        IoResp::Loaded { pos, .. } => {
            held_terrain.insert(*pos);
            false
        }
        IoResp::EntitiesLoaded { pos, .. } => {
            held_entities.insert(*pos);
            false
        }
        IoResp::Flushed => true,
        IoResp::Framed { pos, .. }
        | IoResp::FramedBedrock { pos, .. }
        | IoResp::Saved { pos, .. } => {
            !loaded_payloads.contains_key(pos) && !held_terrain.contains(pos)
        }
        IoResp::EntitiesSaved { pos, .. } => {
            !loaded_payloads.contains_key(pos) && !held_terrain.contains(pos) && !held_entities.contains(pos)
        }
    }
}

/// Wall-clock budget for one level's chunk-IO phase in one tick: the
/// analogue of vanilla's `haveTime` (`MinecraftServer`).
///
/// Vanilla asks "is there time before the next tick?"; the port polls a
/// queue in fixed slices instead of being resumed by `managedBlock`, so the
/// budget is that slice: a share of the tick's pace, charged per unit of
/// work and defended by the clock as well — whatever the per-item constants
/// miss still counts against the share, so a phase can never overrun it by
/// much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoBudget {
    /// The slice: how much wall time the phase may spend (ns from `start`).
    share_ns: u64,
    /// Chunks still installable under the count cap.
    pub installs: usize,
    /// Charged per `IoResp::Loaded` before it is installed: one region-read
    /// chunk. Measured on `run/worlds/uhcmundo12` at 0.158 ms mean /
    /// 0.405 ms p95 / 0.481 ms max per install, so 0.5 ms bounds the worst
    /// install measured.
    pub install_cost: std::time::Duration,
    /// Charged by the per-item constants so far (ns).
    charged_ns: u64,
    /// When the slice was opened.
    start: std::time::Instant,
}

impl IoBudget {
    /// A budget of `share_ms` milliseconds of wall time, measured from now,
    /// with `installs` as the hard count cap (`usize::MAX` = no cap).
    pub fn new(share_ms: f64, installs: usize, install_cost: std::time::Duration) -> Self {
        Self {
            share_ns: (share_ms.max(0.0) * 1e6) as u64,
            installs,
            install_cost,
            charged_ns: 0,
            start: std::time::Instant::now(),
        }
    }

    /// No wall-clock limit: only the `installs` count applies (offline hosts
    /// and the test harness, which do not pace their ticks).
    pub fn unlimited(installs: usize) -> Self {
        Self {
            share_ns: u64::MAX / 2,
            installs,
            install_cost: std::time::Duration::ZERO,
            charged_ns: 0,
            start: std::time::Instant::now(),
        }
    }

    /// Whether the larger of elapsed time and work charged so far leaves
    /// room for one more unit at `cost`.
    pub fn allows(&self, cost: std::time::Duration) -> bool {
        self.used_ns().saturating_add(cost.as_nanos() as u64) <= self.share_ns
    }

    /// How much of the share is gone: the larger of what the per-item
    /// constants charged and what the clock actually spent.
    ///
    /// Taking the **max** is what makes both sides work. The charges alone
    /// would let a phase whose units cost far more than their constants (an
    /// install over a decorator-heavy chunk) overrun the share; the clock
    /// alone would make the budget untestable and give no deterministic floor
    /// to how fast a queue is consumed. The sum would double-count a unit
    /// (charged once, then again by the clock) and halve the throughput.
    #[inline]
    fn used_ns(&self) -> u64 {
        self.charged_ns.max(self.start.elapsed().as_nanos() as u64)
    }

    /// Charge one unit of work against the share (no count-cap change).
    pub fn spend(&mut self, cost: std::time::Duration) {
        self.charged_ns = self.charged_ns.saturating_add(cost.as_nanos() as u64);
    }

    /// Charge one *install*: the share plus the hard count cap
    /// (`CHUNK_INSTALLS_PER_TICK`).
    pub fn spend_install(&mut self, cost: std::time::Duration) {
        self.spend(cost);
        self.installs = self.installs.saturating_sub(1);
    }

    /// Time left in the share (see [`Self::used_ns`]).
    pub fn left(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.share_ns.saturating_sub(self.used_ns()))
    }

    /// How many `per_item` units still fit (so the caller takes no more work
    /// than it can also finish).
    pub fn affordable(&self, per_item: std::time::Duration) -> usize {
        let each = per_item.as_nanos() as u64;
        if each == 0 {
            return usize::MAX;
        }
        (self.left().as_nanos() as u64 / each) as usize
    }
}

/// Queue one chunk save. The NBT encode (`mc_world::chunk_to_nbt` +
/// `write_named`) runs on the storage worker: during pregeneration saves
/// arrive once per generated chunk, and the ~1-3 ms encode each serialized
/// them on the tick thread. The snapshot is a clone, so edits queued after
/// this call are never saved — exactly as encode-now behaved. The dirty flag
/// is cleared on the live chunk at enqueue time, as before. Returns
/// whether a save was actually queued (a replaceable stand-in queues
/// nothing), so callers can track the in-flight save until its `Saved`
/// answer lands.
///
/// `LevelChunkTicks`: dormant ticks keep their original
/// delays; append the live queue with delays relative to the game time of this save.
fn queue_save(
    io: &ChunkIo,
    region_presence: &mut crate::chunkio::RegionPresenceIndex,
    chunk: &mut Chunk,
    ticks: &WorldTicks,
) -> bool {
    if chunk.replaceable {
        return false;
    }
    let pos = chunk.pos;
    region_presence.mark_present(pos);
    chunk.set_dirty(false);
    let mut snap = chunk.clone();
    ticks.append_saved_ticks_into(pos, &mut snap.block_ticks, &mut snap.fluid_ticks);
    io.save_owned(pos, Box::new(snap));
    true
}

/// The empty scheduler the World tests save and tick with (no scheduled ticks in the level).
#[cfg(test)]
fn no_ticks() -> WorldTicks {
    WorldTicks::with_seed(0, 0)
}

#[cfg(test)]
mod light_persistence {
    use super::*;
    use mc_world::chunk::HeightRange;

    /// A light change propagated into a neighbour is a change to that chunk:
    /// vanilla's `ChunkHolder.sectionLightChanged` marks it unsaved
    /// (`ChunkHolder`). The port must also invalidate both packet
    /// caches so a later viewer cannot receive the pre-change light snapshot.
    #[test]
    fn neighbor_light_update_dirties_invalidates_and_persists() {
        let dir = std::env::temp_dir().join(format!("beichen_neighbor_light_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, false).unwrap();
        let source = ChunkPos::new(0, 0);
        let neighbor = ChunkPos::new(1, 0);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();

        for cp in [source, neighbor] {
            let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
            for x in 0..16 {
                for z in 0..16 {
                    let wx = cp.x * 16 + x;
                    chunk.set_block(BlockPos::new(wx, 60, z), stone).unwrap();
                    chunk.set_block(BlockPos::new(wx, 64, z), stone).unwrap();
                }
            }
            w.chunks.insert(cp, LoadedChunk { chunk, unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        }
        for cp in [source, neighbor] {
            w.run_light_init(cp, false, None);
        }
        w.tick_light();
        for lc in w.chunks.values_mut() {
            lc.chunk.set_dirty(false);
        }

        // Cache the neighbour's dark packet before the torch is placed in the
        // source chunk. No test-side invalidation is allowed after this point.
        let old_packet = w.chunks.get_mut(&neighbor).unwrap().chunk.packet_body();
        let old_generation = w.chunks.get(&neighbor).unwrap().chunk.cache_generation();
        w.framed_cache.insert(neighbor, None, old_generation, old_packet.clone());
        let torch = mc_data::block::Block::from_name("minecraft:torch").unwrap().default_state();
        assert!(w.set_block(BlockPos::new(15, 61, 8), torch));
        let dirty = w.tick_light();
        assert!(dirty.iter().any(|d| {
            mc_world::light::engine::sec_x(d.node) == neighbor.x
                && mc_world::light::engine::sec_z(d.node) == neighbor.z
                && d.layer == mc_world::light::LightLayer::Block
        }));

        let lit = BlockPos::new(16, 61, 8);
        {
            let EngineWorldBorrow { chunks, light } = w.borrow_engine_world();
            let world = EngineWorld { chunks };
            assert_eq!(light.block_light_at(&world, lit), 13);
        }
        assert!(!w.has_framed_cached(neighbor, None), "stale framed packet must be dropped");
        let lc = w.chunks.get_mut(&neighbor).unwrap();
        assert!(lc.chunk.is_dirty(), "neighbor light must enter the save set");
        assert_ne!(lc.chunk.cache_generation(), old_generation, "neighbor packet cache must be invalidated");
        assert_ne!(lc.chunk.packet_body(), old_packet, "later viewers must receive the updated light");

        w.save_dirty(&no_ticks());
        drop(w);
        let mut store = mc_world::ChunkStore::open(&dir, HeightRange::OVERWORLD).unwrap();
        let saved = store.load(neighbor).unwrap().expect("neighbor was saved");
        let idx = saved.light_index(61 >> 4).unwrap();
        assert_eq!(saved.light_for(idx).block.get(0, 13, 8), 13);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A chunk loaded with correct stored light: a stone slab at height `y`
    /// (so the engine initialises the sections around it and marks their
    /// 3x3x3 neighbourhood affected, as it does for every real chunk) over
    /// layers that already exist, so installing it writes no light value
    /// anywhere. Neighbours at different `y` initialise sections the other
    /// side never had.
    fn stored_lit_chunk(pos: ChunkPos, y: i32) -> Chunk {
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        for x in 0..16 {
            for z in 0..16 {
                chunk.set_block(BlockPos::new(pos.x * 16 + x, y, pos.z * 16 + z), stone).unwrap();
            }
        }
        chunk.light_correct = true;
        for light in chunk.light.iter_mut() {
            light.sky = mc_world::light::LightData::Filled(15);
            light.block = mc_world::light::LightData::Empty;
        }
        chunk
    }

    fn open_scratch(tag: &str) -> (World, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("beichen_light_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, false).unwrap();
        (w, dir)
    }

    /// Vanilla builds a chunk packet per send, so initialising a section's
    /// 3x3x3 "affected" neighbourhood (`LayerLightSectionStorage`)
    /// costs it nothing. Framing is started lazily when a viewer probes; the
    /// same tick's `tick_light` must not bump the chunk's cache generation
    /// when no light value changed, or the in-flight frame job comes back
    /// Superseded and the first send waits for a second job.
    #[test]
    fn installing_a_stored_lit_chunk_keeps_its_prebuilt_frame_job() {
        let (mut w, dir) = open_scratch("prebuild");
        let pos = ChunkPos::new(0, 0);
        let mut ready = Vec::new();
        let mut chunk = stored_lit_chunk(pos, 60);
        chunk.set_dirty(false);
        w.install_resident(pos, chunk, true, None, None, &mut ready);
        assert!(ready[0].promoted);
        let key = (pos, w.frame_threshold);
        assert!(
            !w.frame_jobs.contains_key(&key),
            "install_resident must not eagerly dispatch a pre-viewer frame job"
        );
        assert!(matches!(w.framed_probe(pos, w.frame_threshold), FrameProbe::InFlight));
        let job = w.frame_jobs.get(&key).and_then(|s| s.job).expect("framed_probe started a frame job");
        let dirty = w.tick_light();
        assert!(dirty.is_empty(), "unchanged stored-lit chunk emits no no-op light_update sections");
        assert_eq!(w.chunks[&pos].chunk.cache_generation(), job, "the in-flight frame job was superseded");
        assert!(!w.chunks[&pos].chunk.is_dirty(), "unchanged stored-lit chunk stays clean");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Loading a stored-lit chunk next to already-framed chunks whose light
    /// layers do not change keeps both their cached frames valid and their
    /// dirty flags clean, and emits zero no-op light_update sections; when
    /// an install genuinely modifies a neighbor's light, that exact section
    /// is emitted.
    #[test]
    fn loading_a_chunk_keeps_framed_neighbours_valid_but_dirty() {
        let (mut w, dir) = open_scratch("neighbours");
        let centre = ChunkPos::new(0, 0);
        let mut ready = Vec::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                let p = ChunkPos::new(dx, dz);
                if p != centre {
                    w.install_resident(p, stored_lit_chunk(p, 60), true, None, None, &mut ready);
                    w.tick_light();
                }
            }
        }
        let th = w.frame_threshold;
        let ring: Vec<ChunkPos> = w.chunks.keys().copied().collect();
        let mut before = Vec::new();
        for p in &ring {
            let (cache_gen, body) = {
                let lc = w.chunks.get_mut(p).unwrap();
                let body = lc.chunk.packet_body();
                lc.chunk.set_dirty(false);
                (lc.chunk.cache_generation(), body)
            };
            w.framed_cache.insert(*p, th, cache_gen, body);
            before.push((*p, cache_gen));
        }
        w.install_resident(centre, stored_lit_chunk(centre, 200), true, None, None, &mut ready);
        let dirty = w.tick_light();
        assert!(dirty.is_empty(), "unchanged stored-lit install must emit 0 no-op light sections");
        for (p, generation) in before {
            assert!(w.has_framed_cached(p, th), "{p:?}: framed packet lost");
            let lc = &w.chunks[&p];
            assert_eq!(lc.chunk.cache_generation(), generation, "{p:?}: frame dropped without a light change");
            assert!(!lc.chunk.is_dirty(), "{p:?}: unchanged neighbour must not be dirtied");
        }

        // Now install an unlit chunk with glowstone at its border beside (1, 0):
        // real light spill into (1, 0) MUST emit (1, 0)'s changed block section.
        let glowstone = mc_data::block::Block::from_name("minecraft:glowstone").unwrap().default_state();
        let east = ChunkPos::new(2, 0);
        let mut bright = Chunk::new(east, HeightRange::OVERWORLD);
        bright.set_block(BlockPos::new(32, 65, 8), glowstone);
        w.install_resident(east, bright, false, None, None, &mut ready);
        let spill = w.tick_light();
        assert!(
            spill.iter().any(|d| {
                d.layer == mc_world::light::LightLayer::Block
                    && mc_world::light::engine::sec_x(d.node) == 1
                    && mc_world::light::engine::sec_z(d.node) == 0
                    && mc_world::light::engine::sec_y(d.node) == 4
            }),
            "real border light spill into (1, 0) must still emit its changed section: {spill:?}"
        );
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// In-process count for a scripted 9x9 load (row-major, viewer probe +
    /// `tick_light` per install): cache-generation bumps (each one drops a
    /// cached frame and supersedes an in-flight job) and viewer frame jobs
    /// that came back stale. Neither may happen for chunks that carry correct
    /// stored light.
    #[test]
    fn nine_by_nine_load_supersedes_no_frame_job() {
        let (mut w, dir) = open_scratch("nine");
        let mut ready = Vec::new();
        let mut jobs = 0usize;
        let th = w.frame_threshold;
        for z in -4..=4 {
            for x in -4..=4 {
                let p = ChunkPos::new(x, z);
                w.install_resident(p, stored_lit_chunk(p, 40 + 16 * ((x + z).rem_euclid(4))), true, None, None, &mut ready);
                assert!(matches!(w.framed_probe(p, th), FrameProbe::InFlight));
                w.tick_light();
                jobs += 1;
            }
        }
        // Generation the viewer frame job was keyed on vs the one now: each
        // step of difference is a drop of the cached frame.
        let bumps: u64 = w
            .chunks
            .iter()
            .map(|(p, lc)| lc.chunk.cache_generation() - w.frame_jobs[&(*p, th)].job.expect("viewer frame job"))
            .sum();
        let stale = w
            .chunks
            .iter()
            .filter(|(p, lc)| w.frame_jobs.get(&(**p, th)).and_then(|s| s.job) != Some(lc.chunk.cache_generation()))
            .count();
        eprintln!("9x9 load: {jobs} installs, {bumps} generation bumps, {stale} stale viewer frame jobs");
        assert_eq!(bumps, 0, "generation bumps");
        assert_eq!(stale, 0, "viewer frame jobs superseded");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod fill_bench {
    //! Fill-path microbenchmark — NOT part of the default test run
    //! (`--ignored`). Reproduces the meetups water fill in-process: a
    //! synthetic ocean cell (stone below y53, water to y62), 2 chunk
    //! columns per "tick", `water_fill_should_replace` predicate inlined
    //! (water), then `set_block` per band block + `tick_light` per tick.
    //! Measures total/per-write cost and the fill loop's tick profile;
    //! the post-fill state hash makes the before/after fix comparison
    //! apples-to-apples (hash must be identical across runs).
    //!
    //! Run: `cargo test -p beichen-world --lib fill_bench -- --ignored --nocapture`

    use super::*;
    use mc_world::chunk::HeightRange;
    use mc_world::heightmap::HEIGHTMAP_KINDS;
    use std::time::Instant;

    fn stone() -> BlockState {
        mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state()
    }
    fn water() -> BlockState {
        mc_data::block::Block::from_name("minecraft:water").unwrap().default_state()
    }

    /// Ocean column: stone -64..52, water 53..62, air above — the worst
    /// cell shape for the fill (every band block is a write).
    fn lake_chunk(pos: ChunkPos) -> Chunk {
        let mut c = Chunk::new(pos, HeightRange::OVERWORLD);
        for y in -64..=62 {
            let state = if y <= 52 { stone() } else { water() };
            let idx = c.section_index(y).unwrap();
            let sec = c.ensure_section_mut(idx);
            for x in 0..16 {
                for z in 0..16 {
                    sec.set_block(x, (y & 15) as usize, z, state);
                }
            }
        }
        // Prime heightmaps + sky sources like `chunk_to_nbt`/gen does.
        let mut maps = std::mem::take(&mut c.heightmaps);
        for (m, &kind) in maps.iter_mut().zip(HEIGHTMAP_KINDS.iter()) {
            m.prime(kind, |x, y, z| c.get_block(BlockPos { x, y, z }));
        }
        c.heightmaps = maps;
        c.sky_sources = mc_world::light::SkyLightSources::fill_from_new(&c);
        c
    }

    fn bench_world(chunks_x: i32, chunks_z: i32) -> World {
        let dir = std::env::temp_dir().join(format!("beichen_fill_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir, false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        for cx in 0..chunks_x {
            for cz in 0..chunks_z {
                let pos = ChunkPos::new(cx, cz);
                w.chunks.insert(pos, LoadedChunk { chunk: lake_chunk(pos), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
                w.run_light_init(pos, false, None);
            }
        }
        w
    }

    /// FNV-1a over every band block + both light layers of the touched
    /// sections — the "world identical" check for the optimization.
    fn cell_hash(w: &World, chunks_x: i32, chunks_z: i32) -> u64 {
        let mut h = 0xcbf29ce484222325u64;
        for cx in 0..chunks_x {
            for cz in 0..chunks_z {
                for x in 0..16 {
                    for z in 0..16 {
                        for y in 50..=70 {
                            let s = w.block_state(BlockPos::new(cx * 16 + x, y, cz * 16 + z));
                            h = (h ^ s.0 as u64).wrapping_mul(0x100000001b3);
                        }
                    }
                }
            }
        }
        h
    }

    /// The fill scan+write loop with swappable write path.
    /// `legacy` = pre-fix cost model emulated via the public API (per-write
    /// `set_block` + immediate `tick_light` drain — the old
    /// `run_updates`-per-write behavior); `deferred` = new `set_block`
    /// (queue-only light, per-tick drain); `batched` = `set_blocks`.
    fn run_fill(w: &mut World, mode: &str) -> (u64, u128, u128, u128, usize, usize) {
        let fill = stone();
        let mut writes = 0u64;
        let mut write_ns = 0u128;
        let mut light_ns = 0u128;
        let mut nodes = 0usize;
        let mut prop = 0usize;
        let t_all = Instant::now();
        let drain = |w: &mut World, nodes: &mut usize, prop: &mut usize| {
            let t = Instant::now();
            w.tick_light();
            let ns = t.elapsed().as_nanos();
            let (b, s) = w.light.last_update_stats();
            *nodes += b.map(|u| u.nodes_checked).unwrap_or(0) + s.map(|u| u.nodes_checked).unwrap_or(0);
            *prop += b.map(|u| u.propagated).unwrap_or(0) + s.map(|u| u.propagated).unwrap_or(0);
            ns
        };
        for cx in 0..4 {
            for cz in 0..4 {
                let mut ops: Vec<BlockPos> = Vec::with_capacity(16 * 16 * 6);
                for lx in 0..16 {
                    for lz in 0..16 {
                        for y in 57..=62 {
                            let pos = BlockPos::new(cx * 16 + lx, y, cz * 16 + lz);
                            if w.block_state(pos).block().name() == "minecraft:water" {
                                ops.push(pos);
                            }
                        }
                    }
                }
                match mode {
                    "legacy" => {
                        for p in &ops {
                            let t = Instant::now();
                            if w.set_block(*p, fill) {
                                writes += 1;
                            }
                            write_ns += t.elapsed().as_nanos();
                            light_ns += drain(w, &mut nodes, &mut prop);
                        }
                    }
                    "batched" => {
                        let t = Instant::now();
                        let changed = w.set_blocks(ops.iter().copied().map(|p| (p, fill)));
                        write_ns += t.elapsed().as_nanos();
                        writes += changed.len() as u64;
                        light_ns += drain(w, &mut nodes, &mut prop);
                    }
                    _ => {
                        for p in &ops {
                            let t = Instant::now();
                            if w.set_block(*p, fill) {
                                writes += 1;
                            }
                            write_ns += t.elapsed().as_nanos();
                        }
                        light_ns += drain(w, &mut nodes, &mut prop);
                    }
                }
            }
        }
        let total = t_all.elapsed().as_nanos();
        (writes, total, write_ns, light_ns, nodes, prop)
    }

    #[test]
    #[ignore]
    fn fill_bench_report() {
        // 4x4 chunks = 16 columns (8 fill ticks of 2 columns each).
        for mode in ["legacy", "deferred", "batched"] {
            let mut w = bench_world(4, 4);
            let (writes, total, write_ns, light_ns, nodes, prop) = run_fill(&mut w, mode);
            println!(
                "fill_bench mode={mode}: writes={writes} total={:.2}ms write={:.2}ms ({:.1}us/write) light_tick={:.2}ms nodes={nodes} propagations={prop} hash={:016x}",
                total as f64 / 1e6,
                write_ns as f64 / 1e6,
                write_ns as f64 / 1e3 / writes.max(1) as f64,
                light_ns as f64 / 1e6,
                cell_hash(&w, 4, 4)
            );
        }
    }

    /// Attribution: which engine dominates? `LevelLightEngine::new` args
    /// are `(has_block, has_sky)`.
    #[test]
    #[ignore]
    fn fill_bench_light_split() {
        for (block, sky, label) in [
            (true, true, "sky+block"),
            (false, true, "sky-only"),
            (true, false, "block-only"),
            (false, false, "none"),
        ] {
            let mut w = bench_world(4, 4);
            if !(block && sky) {
                w.light = mc_world::light::LevelLightEngine::new(block, sky);
                for lc in w.chunks.values_mut() {
                    for l in lc.chunk.light.iter_mut() {
                        *l = Default::default();
                    }
                }
            }
            let (writes, total, write_ns, light_ns, nodes, prop) = run_fill(&mut w, "deferred");
            println!(
                "fill_bench light={label}: writes={writes} total={:.2}ms write={:.2}ms ({:.1}us/write) light_tick={:.2}ms nodes={nodes} propagations={prop}",
                total as f64 / 1e6,
                write_ns as f64 / 1e6,
                write_ns as f64 / 1e3 / writes.max(1) as f64,
                light_ns as f64 / 1e6,
            );
        }
    }
}

#[cfg(test)]
mod autosave_budget {
    //! The autosave encodes at most `AUTOSAVE_CHUNKS_PER_TICK` dirty chunks per
    //! tick: a filled arena cell (~200 dirty chunks) must not put one whole
    //! autosave on a single tick (the 300 ms world-housekeeping spike).

    use super::*;
    use mc_world::chunk::HeightRange;

    #[test]
    fn autosave_spreads_dirty_chunk_encoding_over_ticks() {
        let dir = std::env::temp_dir().join(format!("beichen_autosave_budget_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let dirty_count = 10;
        for cx in 0..dirty_count {
            let pos = ChunkPos::new(cx, 0);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            chunk.set_dirty(true);
            w.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        }
        let still_dirty = |w: &World| w.chunks.values().filter(|lc| lc.chunk.is_dirty()).count();

        // The countdown fires on this tick: the cadence queues all ten, the
        // budget encodes only the first slice.
        w.autosave_ticks = 1;
        w.tick_fast(&no_ticks());
        assert_eq!(
            still_dirty(&w),
            dirty_count as usize - AUTOSAVE_CHUNKS_PER_TICK,
            "one tick encodes at most the budget"
        );
        assert_eq!(w.autosave_backlog.len(), dirty_count as usize - AUTOSAVE_CHUNKS_PER_TICK);

        // The rest follow on the next ticks, with no further autosave.
        w.tick_fast(&no_ticks());
        w.tick_fast(&no_ticks());
        assert_eq!(still_dirty(&w), 0, "the backlog drains within ceil(n / budget) ticks");
        assert!(w.autosave_backlog.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The block-entity half of the sweep drains through the same per-tick
    /// budget as the chunk saves: a live shelf whose state changed after the
    /// countdown fired is persisted mid-sweep, re-dirties its clean chunk,
    /// and that chunk joins the same sweep's save queue.
    #[test]
    fn autosave_amortizes_block_entity_persists() {
        let dir = std::env::temp_dir().join(format!("beichen_autosave_be_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let cp = ChunkPos::new(0, 0);
        let pos = BlockPos::new(3, 80, 4);
        w.chunks.insert(cp, LoadedChunk { chunk: Chunk::new(cp, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        let shelf = mc_data::block::Block::from_name("minecraft:oak_shelf").unwrap().default_state();
        // Ten shelves: more than `AUTOSAVE_BES_PER_TICK`, so a queue survives
        // the first drain and the budget is observable.
        for i in 0..10 {
            w.set_block(BlockPos::new(i, 80, 4), shelf);
        }
        w.shelf_entity_mut(pos)
            .expect("shelf BE")
            .swap_item_no_update(0, mc_protocol::item::ItemStack { item: mc_data::item::Item::from_name("minecraft:stick").unwrap(), count: 1, patch: Default::default() });
        // The places already dirtied the chunk; make it clean so only the BE
        // persists can re-dirty it — that is the path the test is about.
        w.chunks.get_mut(&cp).unwrap().chunk.set_dirty(false);

        w.autosave_ticks = 1;
        w.tick_fast(&no_ticks());
        assert_eq!(
            w.autosave_be_backlog.len(),
            10_usize.saturating_sub(AUTOSAVE_BES_PER_TICK),
            "begin_autosave queues every entry, the budget drains the first slice"
        );

        // The persist drains through the budget and re-dirties the chunk for
        // the same sweep — its save follows on a later tick.
        let mut drained = false;
        for _ in 0..64 {
            w.tick_fast(&no_ticks());
            if w.block_entity(pos).is_some_and(|t| t.get_list("Items").is_some_and(|l| !l.is_empty())) {
                drained = true;
            }
        }
        assert!(drained, "the shelf's stored compound carries the item after the sweep drains");
        assert!(!w.chunks.get(&cp).unwrap().chunk.is_dirty(), "the re-dirtied chunk was queued and saved in the same sweep");
        assert!(w.autosave_backlog.is_empty() && w.autosave_be_backlog.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The sweep persists what the entry holds at drain time, not when the
    /// job was queued: a mutation between `begin_autosave` and the entry's
    /// drain tick lands in the same sweep's write.
    #[test]
    fn autosave_be_jobs_persist_state_at_drain_time() {
        let dir = std::env::temp_dir().join(format!("beichen_autosave_be2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let cp = ChunkPos::new(0, 0);
        let pos = BlockPos::new(3, 80, 4);
        w.chunks.insert(cp, LoadedChunk { chunk: Chunk::new(cp, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        w.set_block(pos, mc_data::block::Block::from_name("minecraft:jukebox").unwrap().default_state());
        w.chunks.get_mut(&cp).unwrap().chunk.set_dirty(false);

        // `tick_fast` would run the first drain inside the same call, so the
        // two halves are stepped by hand here: queue, mutate, then drain.
        w.begin_autosave();
        w.jukebox_mut(pos)
            .expect("jukebox BE")
            .set_the_item(mc_protocol::item::ItemStack { item: mc_data::item::Item::from_name("minecraft:music_disc_13").unwrap(), count: 1, patch: Default::default() });
        while !w.autosave_be_backlog.is_empty() {
            w.drain_autosave(&no_ticks());
        }
        assert_eq!(
            w.block_entity(pos).and_then(|t| t.get_compound("RecordItem")).and_then(|r| r.get_str("id")).map(|s| s.to_string()),
            Some("minecraft:music_disc_13".to_string()),
            "the save carries the disc inserted after begin_autosave"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }


    /// Command-block BEs are part of the sweep's coverage: their live
    /// `successCount` reaches the chunk compound without a chunk unload.
    #[test]
    fn autosave_persists_command_block_state() {
        let dir = std::env::temp_dir().join(format!("beichen_autosave_cb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let cp = ChunkPos::new(0, 0);
        let pos = BlockPos::new(3, 80, 4);
        w.chunks.insert(cp, LoadedChunk { chunk: Chunk::new(cp, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        w.set_block(pos, mc_data::block::Block::from_name("minecraft:command_block").unwrap().default_state());
        w.command_block_mut(pos).expect("command block BE").success_count = 7;
        w.chunks.get_mut(&cp).unwrap().chunk.set_dirty(false);

        w.autosave_ticks = 1;
        w.tick_fast(&no_ticks());
        for _ in 0..64 {
            w.tick_fast(&no_ticks());
            if w.autosave_be_backlog.is_empty() {
                break;
            }
        }
        assert_eq!(
            w.block_entity(pos).and_then(|t| t.get_int("SuccessCount")),
            Some(7),
            "the autosave writes the command block's successCount"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `level.dat` is written by an fs-writer job off the tick thread:
    /// `save_level_dat` returns before the file moves and `fswriter::drain`
    /// waits for it.
    #[test]
    fn level_dat_write_lands_through_the_fs_writer() {
        let dir = std::env::temp_dir().join(format!("beichen_autosave_ld_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        w.level_dat.time_of_day = 42_000;
        w.save_level_dat();
        crate::fswriter::drain();
        let dat = read_level_dat(&dir);
        assert_eq!(dat.time_of_day, 42_000, "the queued level.dat write lands");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod spike_budgets {
    //! Per-tick budgets that keep chunk bursts off a single tick: region-read
    //! installs (`next_io_resp` + `IoBudget`), the promotion queue, and the
    //! unload sweep (`World::tick`).

    use super::*;
    use mc_world::chunk::HeightRange;

    /// The stop drain must see entity reads the tick path has taken off the channel into the backlog, or it waits on
    /// reads that were already answered (`save_all`'s `drain_entity_loads`).
    #[test]
    fn a_backlogged_entity_read_is_visible_to_the_stop_drain() {
        let (mut w, dir) = open("backlog_entities");
        let pos = ChunkPos::new(7, 7);
        w.request_entities(pos);
        // The tick path moved the answered read into the backlog (a held install ahead of it blocks it).
        w.io_backlog.push_back(IoResp::EntitiesLoaded { pos, entities: Some(Vec::new()), error: None });
        assert_eq!(w.entity_loads_pending(), 1);
        let taken = w.take_entity_reads_for_shutdown();
        assert!(taken.iter().any(|r| matches!(r, IoResp::EntitiesLoaded { pos: p, .. } if *p == pos)));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn loaded(x: i32) -> IoResp {
        IoResp::Loaded { sky_top: None, pos: ChunkPos::new(x, 0), chunk: None, error: None }
    }
    fn saved(x: i32) -> IoResp {
        IoResp::Saved { pos: ChunkPos::new(x, 1), error: None }
    }
    fn loaded_xs(v: &[IoResp]) -> Vec<i32> {
        v.iter()
            .filter_map(|r| match r {
                IoResp::Loaded { pos, .. } => Some(pos.x),
                _ => None,
            })
            .collect()
    }

    /// Installs are capped by count through the pull API, in arrival order.
    ///
    /// A blocked install does not hold back the cheap responses behind it: the saves of the other chunks pass it.
    /// The installs themselves stay in arrival order, so the queue resumes with the next install each call.
    #[test]
    fn installs_are_capped_in_order_and_the_queue_resumes_in_order() {
        let (mut w, dir) = open("install_cap");
        for x in 0..40 {
            w.io_backlog.push_back(loaded(x));
            w.io_backlog.push_back(saved(x));
        }
        let cap = 16;
        let mut budget = IoBudget::unlimited(cap);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        // 16 installs, each followed by its save. The 17th install blocks; the saves behind it are for other chunks,
        // so they pass it, and the remaining 24 installs stay queued.
        assert_eq!(loaded_xs(&taken), (0..16).collect::<Vec<_>>(), "first 16 installs in order");
        assert_eq!(taken.len(), 16 + 40, "all 40 saves pass the blocked installs");
        assert_eq!(w.io_backlog_len(), 24, "the blocked installs stay queued");

        let mut budget = IoBudget::unlimited(cap);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(loaded_xs(&taken), (16..32).collect::<Vec<_>>(), "installs resume in order across calls");

        let mut budget = IoBudget::unlimited(usize::MAX);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(loaded_xs(&taken), (32..40).collect::<Vec<_>>());
        assert_eq!(w.io_backlog_len(), 0);

        let mut budget = IoBudget::unlimited(16);
        assert!(w.next_io_resp(&mut budget).is_none(), "drained queue yields nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With the install blocked, a frame or a save passes it only for a chunk that has no earlier install queued:
    /// chunk 1's frame and save wait behind chunk 1's install, chunk 2's frame passes, and the spent budget is
    /// untouched.
    #[test]
    fn a_blocked_install_holds_back_only_its_own_chunks_responses() {
        let (mut w, dir) = open("same_chunk");
        let framed = |x| IoResp::Framed {
            pos: ChunkPos::new(x, 0),
            generation: 0,
            threshold: None,
            framed: bytes::Bytes::new(),
        };
        w.io_backlog.push_back(loaded(1));
        w.io_backlog.push_back(framed(1));
        w.io_backlog.push_back(framed(2));
        w.io_backlog.push_back(IoResp::Saved { pos: ChunkPos::new(1, 0), error: None });
        w.io_backlog.push_back(loaded(2));
        w.io_backlog.push_back(framed(1));
        let mut budget = IoBudget::unlimited(0);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(taken.len(), 1, "only chunk 2's frame passes the blocked install of chunk 1");
        assert!(matches!(taken[0], IoResp::Framed { pos, .. } if pos.x == 2));
        assert_eq!(budget.installs, 0, "passing responses spend no install");
        assert_eq!(w.io_backlog_len(), 5);
        assert!(matches!(w.io_backlog.front(), Some(IoResp::Loaded { pos, .. }) if pos.x == 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An entity payload never passes a blocked install, whatever its chunk: its handler reads whether the chunk is
    /// ticking, and the blocked install may be the neighbour that makes it so. A save for another chunk does pass.
    #[test]
    fn entity_payloads_do_not_pass_a_blocked_install() {
        let (mut w, dir) = open("entities_wait");
        w.io_backlog.push_back(loaded(1));
        w.io_backlog.push_back(IoResp::EntitiesLoaded { pos: ChunkPos::new(2, 0), entities: None, error: None });
        w.io_backlog.push_back(saved(3));
        let mut budget = IoBudget::unlimited(0);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert!(matches!(taken.as_slice(), [IoResp::Saved { pos, .. }] if pos.x == 3));
        assert_eq!(w.io_backlog_len(), 2);
        assert!(matches!(w.io_backlog.get(1), Some(IoResp::EntitiesLoaded { .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Timing for the change notes (`--release --ignored --nocapture`): draining 200 frames that pass a blocked
    /// install queue of 0 to 2,000 `Loaded` responses. Each pass rescans the blocked prefix, so this is the cost the
    /// scan adds on a tick whose install budget is spent.
    #[test]
    #[ignore = "timing only"]
    fn blocked_install_scan_timing() {
        let (mut w, dir) = open("scan_timing");
        for blocked in [0i32, 100, 500, 2000] {
            w.io_backlog.clear();
            for x in 0..blocked {
                w.io_backlog.push_back(loaded(x));
            }
            for x in 0..200 {
                w.io_backlog.push_back(IoResp::Framed {
                    pos: ChunkPos::new(100_000 + x, 0),
                    generation: 0,
                    threshold: None,
                    framed: bytes::Bytes::new(),
                });
            }
            let mut budget = IoBudget::unlimited(0);
            let t = std::time::Instant::now();
            let mut passed = 0;
            while w.next_io_resp(&mut budget).is_some() {
                passed += 1;
            }
            let elapsed = t.elapsed();
            assert_eq!(passed, 200, "every frame passes the blocked installs");
            println!(
                "blocked installs {blocked}: 200 frames passed in {elapsed:?} ({:?} per frame)",
                elapsed / 200
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The wall-clock share stops the drain and leaves the response queued at
    /// the front, so the next call resumes with the *same* install (no reorder,
    /// no drop).
    #[test]
    fn wall_clock_share_stops_the_drain_without_reordering() {
        let (mut w, dir) = open("share");
        for x in 0..12 {
            w.io_backlog.push_back(loaded(x));
        }
        // A share of 1.5 ms charged 0.5 ms per install: three installs fit
        // (1.5 ms of charges, the clock being far below them in this loop),
        // the fourth does not.
        let mut budget = IoBudget::new(1.5, 16, std::time::Duration::from_micros(500));
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(loaded_xs(&taken), vec![0, 1, 2], "the share, not the count cap, stopped it");
        assert_eq!(w.io_backlog_len(), 9);
        match w.io_backlog.front() {
            Some(IoResp::Loaded { pos, .. }) => {
                assert_eq!(pos.x, 3, "the next install is the one that did not fit")
            }
            _ => panic!("the deferred response must still be a Loaded one at the front"),
        }

        // The next tick gets a fresh share and resumes where this one stopped.
        let mut budget = IoBudget::new(1.5, 16, std::time::Duration::from_micros(500));
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(loaded_xs(&taken), vec![3, 4, 5]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The count cap is independent of the wall clock: a share wide enough
    /// for everything still stops at `CHUNK_INSTALLS_PER_TICK`.
    #[test]
    fn the_count_cap_binds_even_with_a_wide_share() {
        let (mut w, dir) = open("count_cap");
        for x in 0..40 {
            w.io_backlog.push_back(loaded(x));
        }
        let cap = 16;
        let mut budget = IoBudget::new(1000.0, cap, std::time::Duration::from_micros(1));
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(loaded_xs(&taken), (0..16).collect::<Vec<_>>());
        assert_eq!(w.io_backlog_len(), 24);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Inner-ring (`High`) and mid-ring (`Mid`) chunks preempt thousands of outer-ring
    /// (`Low`) completions in the install backlog, and `boost_load_priority` promotes
    /// an already-backlogged `Low` chunk to `High` in O(1) without duplicating installs
    /// (fast-moving spectator fairness).
    #[test]
    fn priority_backlog_preempts_outer_rings_and_boosts_spectator_chunks() {
        use crate::chunkio::LoadPriority;
        let (mut w, dir) = open("prio_backlog");
        // Enqueue 200 outer-ring Low responses first.
        for x in 0..200 {
            let pos = ChunkPos::new(x, 0);
            w.load_priority.insert(pos, LoadPriority::Low);
            w.enqueue_io_resp(loaded(x));
        }
        // Enqueue one Mid and one High response after all 200 Low responses.
        let mid_pos = ChunkPos::new(500, 0);
        let hi_pos = ChunkPos::new(600, 0);
        w.load_priority.insert(mid_pos, LoadPriority::Mid);
        w.enqueue_io_resp(loaded(500));
        w.load_priority.insert(hi_pos, LoadPriority::High);
        w.enqueue_io_resp(loaded(600));

        // Fast spectator flies close to chunk x=150 (already deep in Low backlog).
        let spectator_pos = ChunkPos::new(150, 0);
        w.boost_load_priority(spectator_pos, LoadPriority::High);

        // POI prefetch order (`front_loaded_pos` & `backlog_loaded_positions`) must match drain order.
        assert_eq!(w.front_loaded_pos(), Some(hi_pos));
        let prefetch_head: Vec<ChunkPos> = w.backlog_loaded_positions().take(4).collect();
        assert_eq!(prefetch_head, vec![hi_pos, spectator_pos, mid_pos, ChunkPos::new(0, 0)]);

        // Drain 4 chunks: must get High (600, 150), Mid (500), then first Low (0).
        let mut budget = IoBudget::unlimited(4);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(loaded_xs(&taken), vec![600, 150, 500, 0]);
        assert_eq!(w.io_backlog_len(), 198);

        // Drain the rest: boosted chunk x=150 must NOT appear a second time.
        let mut budget = IoBudget::unlimited(usize::MAX);
        let mut rest = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            rest.push(r);
        }
        let rest_xs = loaded_xs(&rest);
        assert_eq!(rest_xs.len(), 198);
        assert!(!rest_xs.contains(&150), "boosted chunk must not install twice");
        assert_eq!(w.io_backlog_len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A blocked `Loaded` in a priority tier still holds back its own chunk's `Framed` / `Saved`
    /// responses while letting unrelated chunks' responses pass.
    #[test]
    fn priority_blocked_install_holds_own_chunk_responses() {
        use crate::chunkio::LoadPriority;
        let (mut w, dir) = open("prio_blocked_pass");
        let p1 = ChunkPos::new(1, 0);
        let p2 = ChunkPos::new(2, 0);
        w.load_priority.insert(p1, LoadPriority::High);
        w.enqueue_io_resp(loaded(1));
        w.io_backlog.push_back(IoResp::Saved { pos: p1, error: None });
        w.io_backlog.push_back(IoResp::Saved { pos: p2, error: None });

        let mut budget = IoBudget::unlimited(0);
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert_eq!(taken.len(), 1);
        assert!(matches!(taken[0], IoResp::Saved { pos, .. } if pos == p2));
        assert_eq!(w.io_backlog_len(), 2, "p1 Loaded and p1 Saved remain held");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// High-backlog throughput with realistic fast-install cost (`20 us`) and burst share (`4 ms`)
    /// drains well above the legacy 16/tick cap while staying strictly bounded by the cap.
    #[test]
    fn high_backlog_budget_scales_above_legacy_cap_while_bounded() {
        let (mut w, dir) = open("high_backlog_scale");
        for x in 0..300 {
            w.enqueue_io_resp(loaded(x));
        }
        let mut budget = IoBudget::new(4.0, 128, std::time::Duration::from_micros(20));
        let mut taken = Vec::new();
        while let Some(r) = w.next_io_resp(&mut budget) {
            taken.push(r);
        }
        assert!(
            taken.len() > 16 && taken.len() <= 128,
            "expected bounded burst throughput in (16..=128], got {}",
            taken.len()
        );
        assert_eq!(w.io_backlog_len(), 300 - taken.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The budgeted promotion walk must promote a *prefix* of what the
    /// unbudgeted one would: same order, fewer per tick, no reordering and no
    /// dropped position.
    #[test]
    fn budgeted_promotion_walks_a_prefix_of_the_unbudgeted_order() {
        let (mut w, dir) = open("promote_prefix");
        // Twelve marked chunks, all with their 3×3 resident so `request_missing_ring`
        // settles immediately (the ring chunks are inserted, not read).
        let marked: Vec<ChunkPos> = (0..12).map(|x| ChunkPos::new(x * 8, 0)).collect();
        for &pos in &marked {
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let p = ChunkPos::new(pos.x + dx, pos.z + dz);
                    if !w.chunks.contains_key(&p) {
                        w.chunks.insert(p, LoadedChunk {
                            chunk: Chunk::new(p, HeightRange::OVERWORLD),
                            unviewed_ticks: 0,
                            status: ChunkStatus::Decorated,
                            in_halo: false,
                        });
                    }
                }
            }
            w.post_process_pending.insert(pos);
        }
        // Reference: the unbudgeted walk, in order.
        let all = w.take_post_process_ready();
        assert_eq!(all.len(), marked.len(), "every marked chunk promotes unbudgeted");
        let mut sorted = marked.clone();
        sorted.sort();
        assert_eq!(all, sorted, "the walk is in position order");
        // Put the state back and take it in slices of three.
        w.promoted_pending.clear();
        for (i, pos) in all.iter().enumerate() {
            if let Some(lc) = w.chunks.get_mut(pos) {
                lc.status = ChunkStatus::Decorated;
            }
            w.post_process_pending.insert(*pos);
            let _ = i;
        }
        let mut slices = Vec::new();
        while !w.post_process_pending.is_empty() {
            let slice = w.take_post_process_ready_up_to(3);
            let count = slice.len();
            assert!(slice.len() <= 3, "a slice took {} positions", slice.len());
            if slice.is_empty() {
                break;
            }
            slices.extend(slice);
            // Drain the ticking halves so the next walk sees a clean pending set.
            assert_eq!(w.finish_promotions(count).len(), count);
            assert!(w.promoted_pending.is_empty());
        }
        assert_eq!(slices, all, "the budgeted walk concatenates to the unbudgeted order");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A marked position that is *ring support* (`World::halo`) must not stop
    /// the promotion walk from reaching the positions behind it.
    ///
    /// Regression for the staging join hang (`uhc-rs`): every chunk of that
    /// region world carries `PostProcessing` marks (274 of 298 chunks, 16 102
    /// marks), so a ring-support read installs a chunk that is halo *and*
    /// pending promotion. The walk used to `break` on the halo branch, and
    /// because the halo position sorts before the marked chunks it supports,
    /// nothing promoted again for the rest of the process: no chunk reached
    /// `ChunkStatus::Full`, `framed_chunk` refused to send any, and the join's
    /// spawn gate never opened.
    ///
    /// Vanilla asks each chunk holder independently
    /// (`ChunkMap.scheduleChunkGenerationTask` per holder,
    /// `ChunkMap`), so a holder that cannot promote never hides
    /// the others.
    #[test]
    fn a_marked_ring_support_chunk_does_not_stop_the_walk() {
        let (mut w, dir) = open("halo_marked_pending");
        let halo: ChunkPos = ChunkPos::new(0, 0);
        let behind: ChunkPos = ChunkPos::new(4, 0);
        for pos in [halo, behind] {
            w.chunks.insert(pos, LoadedChunk {
                chunk: Chunk::new(pos, HeightRange::OVERWORLD),
                unviewed_ticks: 0,
                status: ChunkStatus::Decorated,
                in_halo: false,
            });
            w.post_process_pending.insert(pos);
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                let p = ChunkPos::new(behind.x + dx, behind.z + dz);
                if p != behind && !w.chunks.contains_key(&p) {
                    w.chunks.insert(p, LoadedChunk {
                        chunk: Chunk::new(p, HeightRange::OVERWORLD),
                        unviewed_ticks: 0,
                        status: ChunkStatus::Decorated,
                        in_halo: false,
                    });
                }
            }
        }
        // Ring support nobody requested as a view: never promoted
        // (`ChunkMap`), but it must not block the walk.
        w.mark_halo(halo);

        let ready = w.take_post_process_ready();
        assert_eq!(ready, vec![behind], "the marked chunk behind the ring-support one promoted");
        assert!(
            w.chunks.get(&behind).is_some_and(|lc| lc.status == ChunkStatus::Promoting),
            "the replayed chunk waits in ChunkStatus::Promoting until finish_promotions"
        );
        assert!(!w.is_ticking(behind), "Promoting chunk is not ticking before finish_promotions");
        assert_eq!(w.finish_promotions(1).len(), 1);
        assert!(
            w.chunks.get(&behind).is_some_and(|lc| lc.status == ChunkStatus::Full) && w.is_ticking(behind),
            "the promoted chunk reached ChunkStatus::Full and ticking after finish_promotions"
        );
        assert_eq!(
            w.chunks.get(&halo).map(|lc| lc.status),
            Some(ChunkStatus::Decorated),
            "ring support stays decorated until a view asks for it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_demand_upgrades_an_inflight_pregen_probe_without_losing_terrain() {
        let (mut w, dir) = open("pregen_claimed_by_view");
        let pos = ChunkPos::new(3, -2);
        // Deliver the existing disk read directly, while the probe is still
        // in flight. There must not be a second read or a reconnect.
        w.loading.insert(pos);
        w.pregen_probes.insert(pos);
        w.pregen_keep(pos, false);
        w.request_load(pos);
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        let at = mc_data::math::BlockPos::new(49, -32, -31);
        let marker = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        chunk.set_block(at, marker);
        w.on_io_resp(crate::chunkio::IoResp::Loaded { pos, chunk: Some(chunk), error: None, sky_top: None });
        assert_eq!(w.block_state(at), marker);
        assert!(w.is_ticking(pos), "the view, not a halo-only claim, owns promotion");
        assert!(w.take_pregen_stored().is_empty());
        drop(w);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A `/pregen`-generated chunk is installed as ring support (halo) but
    /// is still the walk's target: it replays its post-processing marks
    /// like every other marked chunk — `prepareTickingChunk` minus
    /// `startTickingChunk` (`ChunkMap`) — and keeps the halo
    /// mark, so it never enters `promoted_pending` (no packet body, no
    /// frame, no ticking registers). This is what lets `advance` save it
    /// once its 3×3 is resident and still have the saved file match a
    /// visited chunk.
    #[test]
    fn a_pregen_generated_chunk_replays_but_stays_ring_support() {
        let (mut w, dir) = open("pregen_generated_replay");
        let pos: ChunkPos = ChunkPos::new(2, 2);
        // The walk target: resident, halo (installed by `on_gen_resp` after
        // a probe miss) and `pregen_generated` (claimed by `pregen_probe`).
        w.chunks.insert(pos, LoadedChunk {
            chunk: Chunk::new(pos, HeightRange::OVERWORLD),
            unviewed_ticks: 0,
            status: ChunkStatus::Decorated,
            in_halo: false,
        });
        w.mark_halo(pos);
        w.pregen_generated.insert(pos);
        w.pregen_targets.insert(pos);
        w.post_process_pending.insert(pos);
        // Its 3×3 ring resident so `request_missing_ring` settles.
        for dx in -1..=1 {
            for dz in -1..=1 {
                let p = ChunkPos::new(pos.x + dx, pos.z + dz);
                if p != pos && !w.chunks.contains_key(&p) {
                    w.chunks.insert(p, LoadedChunk {
                        chunk: Chunk::new(p, HeightRange::OVERWORLD),
                        unviewed_ticks: 0,
                        status: ChunkStatus::Decorated,
                        in_halo: false,
                    });
                }
            }
        }
        // Plain ring support pending beside it: skipped as before.
        let ring = ChunkPos::new(40, 40);
        w.chunks.insert(ring, LoadedChunk {
            chunk: Chunk::new(ring, HeightRange::OVERWORLD),
            unviewed_ticks: 0,
            status: ChunkStatus::Decorated,
            in_halo: false,
        });
        w.mark_halo(ring);
        w.post_process_pending.insert(ring);

        let ready = w.take_post_process_ready();
        assert_eq!(ready, vec![pos], "only the pregen target is replayed");
        assert_eq!(
            w.chunks.get(&pos).map(|lc| lc.status),
            Some(ChunkStatus::Full),
            "the replayed pregen chunk reached ChunkStatus::Full"
        );
        assert!(w.halo.contains(&pos), "it stays ring support, never ticking");
        assert!(
            !w.promoted_pending.contains(&pos),
            "no ticking half is queued for a halo pregen chunk"
        );
        assert!(
            !w.pregen_generated.contains(&pos),
            "the walk claim is consumed by the replay"
        );
        assert!(!w.pregen_targets.contains(&pos), "replay releases the pregeneration target");
        assert!(
            w.post_process_pending.contains(&ring)
                && w.chunks.get(&ring).is_some_and(|lc| lc.status == ChunkStatus::Decorated),
            "plain ring support still waits for a view"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pregen_support_ring_inherits_the_pregen_target() {
        let (mut w, dir) = open("pregen_ring_affinity");
        let pos = ChunkPos::new(2, 2);
        w.pregen_targets.insert(pos);
        assert!(!w.request_missing_ring(pos));
        for dx in -1..=1 {
            for dz in -1..=1 {
                let neighbor = ChunkPos::new(pos.x + dx, pos.z + dz);
                assert!(w.pregen_targets.contains(&neighbor));
                assert!(w.loading.contains(&neighbor));
            }
        }
        drop(w);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A deferred response goes back to the front: the pull API hands out
    /// exactly what the caller could not apply.
    #[test]
    fn a_deferred_response_is_the_next_one_handed_out() {
        let (mut w, dir) = open("defer");
        for x in 0..3 {
            w.io_backlog.push_back(loaded(x));
        }
        let first = w.next_io_resp(&mut IoBudget::unlimited(16)).expect("first");
        assert_eq!(loaded_xs(std::slice::from_ref(&first)), vec![0]);
        w.defer_io_resp(first);
        let again = w.next_io_resp(&mut IoBudget::unlimited(16)).expect("deferred first");
        assert_eq!(loaded_xs(std::slice::from_ref(&again)), vec![0], "same response, not the next");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review #6: a journal restore that meets an unloaded chunk keeps the original queued (not dropped) and pins the chunk, so the
    /// write lands once the chunk is back. The queue order is hash-based, so the check holds whichever original comes first.
    #[test]
    fn a_chunk_unloaded_mid_drain_keeps_its_originals_queued_and_restores_them() {
        let (mut w, dir) = open("journal-mid-drain");
        let (a, b) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        for cp in [a, b] {
            w.chunks.insert(cp, LoadedChunk { chunk: Chunk::new(cp, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        }
        let region = crate::journal::JournalRegion::from_corners(BlockPos::new(0, 60, 0), BlockPos::new(31, 70, 15));
        w.journal_begin(region);
        let pos_a = BlockPos::new(3, 65, 3);
        let pos_b = BlockPos::new(20, 65, 3);
        let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
        w.set_block(pos_a, stone);
        w.set_block(pos_b, stone);
        let queued_now = w.journal_restore_begin(crate::journal::JournalRegion::from_corners(BlockPos::new(1, 0, 1), BlockPos::new(0, 0, 0)));
        assert_eq!(queued_now, 2, "both originals are queued");
        // Chunk b unloads before the drain reaches it.
        w.chunks.remove(&b);
        let mut touched = Vec::new();
        for _ in 0..4 {
            touched.extend(w.journal_restore_step(16));
        }
        // Whichever original came first, nothing is dropped: the one in chunk b is still queued, or was already written.
        let queued = w.journal_restore_queue.len();
        assert_eq!(queued + touched.len(), 2, "no queued original is dropped by the unloaded chunk");
        assert!(w.force_loaded_mode.contains(&b) || queued == 0, "the unloaded chunk is pinned until its original is written");
        // The chunk comes back: the next passes write its original, and the pin is released with the queue.
        w.chunks.insert(b, LoadedChunk { chunk: Chunk::new(b, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        for _ in 0..4 {
            w.journal_restore_step(16);
        }
        assert!(w.journal_restore_queue.is_empty(), "the queue drains once the chunk is resident");
        assert_eq!(w.block_state(pos_a).block().name(), "minecraft:air", "chunk a's original is restored");
        assert_eq!(w.block_state(pos_b).block().name(), "minecraft:air", "chunk b's original is restored after it comes back");
        assert!(!w.force_loaded_mode.contains(&b), "the pin is released when the queue drains");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The `/pregen` stall at 9,408/9,409 chunks (last chunk 6,-2 in a 128-block walk, reproduced 2026-11-22 with
    /// `pregen_walks_finish_under_four_threads`). The chunk had been ring support for a while, so its unviewed count
    /// was 200. The walk probed it (no load: it was resident) and the unload sweep, which runs before the walk's next
    /// tick can reset the count, evicted it. Eviction drops the walk's claim, the chunk came back as plain ring
    /// support, and `take_post_process_ready` skips a halo chunk without its claim: the walk waited on it forever.
    /// A probe must keep the resident chunk it claims.
    #[test]
    fn a_pregen_probe_keeps_an_aged_resident_chunk_past_the_unload_sweep() {
        let (mut w, dir) = open("pregen_probe_keeps_aged");
        let pos = ChunkPos::new(6, -2);
        w.chunks.insert(pos, LoadedChunk {
            chunk: Chunk::new(pos, HeightRange::OVERWORLD),
            unviewed_ticks: 200,
            status: ChunkStatus::Decorated,
            in_halo: false,
        });
        w.mark_halo(pos);
        w.post_process_pending.insert(pos);
        assert!(!w.pregen_probe(pos, true), "a resident chunk needs no load");
        let evicted = w.tick(&FxHashSet::default(), &no_ticks());
        let swept: Vec<ChunkPos> = evicted.iter().map(|u| u.pos).collect();
        assert!(evicted.is_empty(), "the sweep evicted the chunk the walk claimed: {swept:?}");
        assert!(w.chunks.contains_key(&pos), "the walk's chunk stayed resident");
        assert!(w.pregen_generated.contains(&pos), "the walk's claim survives the sweep");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A walk chunk that is resident as ring support and has lost its claim (`pregen_generated`) is claimed again by
    /// the walk's per-tick keep, and then replays once its 3×3 ring is resident. Without the claim it stays pending.
    #[test]
    fn a_walk_chunk_that_lost_its_claim_is_reclaimed_and_replays() {
        let (mut w, dir) = open("pregen_reclaim");
        let pos = ChunkPos::new(6, -2);
        w.chunks.insert(pos, LoadedChunk {
            chunk: Chunk::new(pos, HeightRange::OVERWORLD),
            unviewed_ticks: 0,
            status: ChunkStatus::Decorated,
            in_halo: false,
        });
        w.mark_halo(pos);
        w.post_process_pending.insert(pos);
        for dx in -1..=1 {
            for dz in -1..=1 {
                let p = ChunkPos::new(pos.x + dx, pos.z + dz);
                if p != pos {
                    w.chunks.insert(p, LoadedChunk {
                        chunk: Chunk::new(p, HeightRange::OVERWORLD),
                        unviewed_ticks: 0,
                        status: ChunkStatus::Decorated,
                        in_halo: false,
                    });
                }
            }
        }
        assert!(w.take_post_process_ready().is_empty(), "halo without its claim waits");
        w.pregen_keep(pos, true);
        assert_eq!(w.take_post_process_ready(), vec![pos], "the reclaimed walk chunk replays");
        assert_eq!(w.chunks.get(&pos).map(|lc| lc.status), Some(ChunkStatus::Full));
        assert!(w.halo.contains(&pos), "it stays ring support, never ticking");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn open(tag: &str) -> (World, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("beichen_spike_budget_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        (w, dir)
    }

    /// `LevelChunk.setBlockState` removes the old block entity and builds a
    /// new one from the new state (`LevelChunk` removal,
    ///  creation, `ShelfBlock.newBlockEntity` `ShelfBlock`).
    /// Changing one wood shelf into another is a block-type change with no
    /// keep rule, so the new shelf starts empty: the live ticking copy must be
    /// rebuilt from the fresh compound, not carried over (which would write
    /// the old items back on the next save while the spill also dropped them).
    #[test]
    fn a_wood_change_rebuilds_the_live_shelf_from_the_new_empty_block_entity() {
        let (mut w, dir) = open("shelf_rebuild");
        let cp = ChunkPos::new(0, 0);
        w.chunks.insert(cp, LoadedChunk {
            chunk: Chunk::new(cp, HeightRange::OVERWORLD),
            unviewed_ticks: 0,
            status: ChunkStatus::Full,
            in_halo: false,
        });
        let pos = BlockPos::new(3, 80, 5);
        let oak = mc_data::block::Block::from_name("minecraft:oak_shelf").unwrap().default_state();
        let spruce = mc_data::block::Block::from_name("minecraft:spruce_shelf").unwrap().default_state();
        assert!(w.set_block(pos, oak));
        let displaced = w
            .shelf_entity_mut(pos)
            .expect("the shelf block entity is live")
            .swap_item_no_update(0, mc_protocol::item::ItemStack {
                item: mc_data::item::Item::from_name("minecraft:diamond").unwrap(),
                count: 1,
                patch: Default::default(),
            });
        assert!(displaced.is_empty(), "the empty slot displaced nothing");
        assert!(w.shelf_entity(pos).is_some_and(|s| s.slot_filled(0)));

        assert!(w.set_block(pos, spruce), "the wood change writes");
        let shelf = w.shelf_entity(pos).expect("the rebuilt shelf is live");
        assert!(!shelf.slot_filled(0), "the new block entity starts empty");
        assert!(w.block_entity(pos).is_some_and(|be| be.get_list("Items").is_none_or(|l| l.0.is_empty())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `LevelChunk`: removing
    /// the old block entity unregisters its listener, including when another
    /// sensor family member replaces it.
    #[test]
    fn replacing_a_sculk_sensor_retires_its_vibration_listener() {
        let (mut w, dir) = open("sensor_replacement");
        let cp = ChunkPos::new(0, 0);
        w.chunks.insert(cp, LoadedChunk {
            chunk: Chunk::new(cp, HeightRange::OVERWORLD),
            unviewed_ticks: 0,
            status: ChunkStatus::Full,
            in_halo: false,
        });
        let pos = BlockPos::new(3, 80, 5);
        let sensor = mc_data::block::Block::from_name("minecraft:sculk_sensor").unwrap().default_state();
        let calibrated = mc_data::block::Block::from_name("minecraft:calibrated_sculk_sensor").unwrap().default_state();
        assert!(w.set_block(pos, sensor));
        assert!(!w.game_event_listeners.is_empty(), "the sensor registered its listener");
        assert!(w.set_block(pos, calibrated));
        assert!(w.sculk_sensor(pos).is_some(), "the replacement sensor is live");
        assert!(w.set_block(pos, BlockState::AIR));
        assert!(w.block_entity(pos).is_none(), "no stale sensor data was written back");
        assert!(w.game_event_listeners.is_empty(), "no removed sensor listener survives");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unload_sweep_drops_a_budget_of_chunks_per_tick() {
        let (mut w, dir) = open("clean");
        let total = 3 * UNLOAD_CLEAN_CHUNKS_PER_TICK + 4;
        for x in 0..total as i32 {
            let pos = ChunkPos::new(x, 0);
            w.chunks.insert(pos, LoadedChunk { chunk: Chunk::new(pos, HeightRange::OVERWORLD), unviewed_ticks: 201, status: ChunkStatus::Full, in_halo: false });
        }
        let viewed = FxHashSet::default();
        let mut dropped = Vec::new();
        for _ in 0..4 {
            dropped.push(w.tick(&viewed, &no_ticks()).len());
        }
        assert_eq!(
            dropped,
            vec![UNLOAD_CLEAN_CHUNKS_PER_TICK, UNLOAD_CLEAN_CHUNKS_PER_TICK, UNLOAD_CLEAN_CHUNKS_PER_TICK, 4]
        );
        assert!(w.chunks.is_empty());
        assert!(w.tick(&viewed, &no_ticks()).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unload_sweep_with_custom_limits_drains_fast_pregen_dirty_chunks() {
        let (mut w, dir) = open("fast_pregen_unload");
        let total = 48usize;
        for x in 0..total as i32 {
            let pos = ChunkPos::new(x, 0);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            chunk.set_dirty(true);
            w.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 201, status: ChunkStatus::Full, in_halo: false });
        }
        let viewed = FxHashSet::default();
        let dropped = w.tick_with_unload_limits(&viewed, &no_ticks(), 256, 256, 40);
        assert_eq!(dropped.len(), total, "fast pregen unload must not throttle at 4 dirty/tick");
        assert!(w.chunks.is_empty());
        let _ = w.io.flush_and_wait();
        assert_eq!(w.pending_chunk_saves(), 0, "pending save counter must return to 0 after flush");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unload_sweep_serializes_a_budget_of_dirty_chunks_per_tick() {
        let (mut w, dir) = open("dirty");
        let total = 2 * UNLOAD_DIRTY_CHUNKS_PER_TICK + 1;
        for x in 0..total as i32 {
            let pos = ChunkPos::new(x, 0);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            chunk.set_dirty(true);
            w.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 201, status: ChunkStatus::Full, in_halo: false });
        }
        let viewed = FxHashSet::default();
        let sizes: Vec<usize> = (0..3).map(|_| w.tick(&viewed, &no_ticks()).len()).collect();
        assert_eq!(sizes, vec![UNLOAD_DIRTY_CHUNKS_PER_TICK, UNLOAD_DIRTY_CHUNKS_PER_TICK, 1]);
        assert!(w.chunks.is_empty());

        // Clean chunks do not queue behind dirty ones: both budgets apply independently.
        for x in 0..(UNLOAD_DIRTY_CHUNKS_PER_TICK + UNLOAD_CLEAN_CHUNKS_PER_TICK) as i32 {
            let pos = ChunkPos::new(x, 5);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            chunk.set_dirty(x < UNLOAD_DIRTY_CHUNKS_PER_TICK as i32 + 3);
            w.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 201, status: ChunkStatus::Full, in_halo: false });
        }
        let first = w.tick(&viewed, &no_ticks());
        assert_eq!(first.len(), UNLOAD_DIRTY_CHUNKS_PER_TICK + UNLOAD_CLEAN_CHUNKS_PER_TICK - 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A live timed ticket is a residency pin with a deadline
    /// (`addTicketWithRadius` → `ChunkMap.updateChunkScheduling`,
    /// `TicketStorage`): its radius survives the unload sweep
    /// while the ticket lives and ages out once `purgeStaleTickets` drops it.
    #[test]
    fn a_timed_ticket_holds_its_radius_until_it_expires() {
        let (mut w, dir) = open("timed");
        // A 7x7 square (the PORTAL radius 3) aged past the 200-tick grace.
        let mut all = Vec::new();
        for dx in -3..=3 {
            for dz in -3..=3 {
                let pos = ChunkPos::new(20 + dx, -20 + dz);
                all.push(pos);
                w.chunks.insert(pos, LoadedChunk {
                    chunk: Chunk::new(pos, HeightRange::OVERWORLD),
                    unviewed_ticks: 201,
                    status: ChunkStatus::Full,
                    in_halo: false,
                });
            }
        }
        w.place_portal_ticket(ChunkPos::new(20, -20));
        // The ticket covers every chunk of its radius, so the sweep evicts none.
        assert!(w.tick(&FxHashSet::default(), &no_ticks()).is_empty(), "the ticket holds its whole radius");
        assert_eq!(w.chunks.len(), all.len());

        // Run the countdown out (timeout 300, removed at ticksLeft < 0).
        for _ in 0..=crate::tickets::PORTAL_TICKET_TIMEOUT {
            w.purge_stale_tickets();
        }
        assert!(w.portal_tickets().is_empty(), "expired after 301 purge passes");
        // The sweep reset `unviewed_ticks` while the ticket held them; age the
        // square past the grace again to see the eviction.
        for lc in w.chunks.values_mut() {
            lc.unviewed_ticks = 201;
        }
        // Without the pin the aged chunks go, a budget at a time.
        let mut evicted = 0;
        for _ in 0..4 {
            evicted += w.tick(&FxHashSet::default(), &no_ticks()).len();
        }
        assert_eq!(evicted, all.len(), "every chunk of the radius ages out again");
        assert!(w.chunks.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chunk_viewed_again_leaves_the_eviction_queue() {
        let (mut w, dir) = open("viewed");
        for x in 0..(2 * UNLOAD_CLEAN_CHUNKS_PER_TICK) as i32 {
            let pos = ChunkPos::new(x, 0);
            w.chunks.insert(pos, LoadedChunk { chunk: Chunk::new(pos, HeightRange::OVERWORLD), unviewed_ticks: 201, status: ChunkStatus::Full, in_halo: false });
        }
        let first = w.tick(&FxHashSet::default(), &no_ticks());
        assert_eq!(first.len(), UNLOAD_CLEAN_CHUNKS_PER_TICK);
        // Every survivor is viewed again: nothing more is evicted and the ageing resets.
        let viewed: FxHashSet<ChunkPos> = w.chunks.keys().copied().collect();
        assert!(w.tick(&viewed, &no_ticks()).is_empty());
        assert!(w.chunks.values().all(|lc| lc.unviewed_ticks == 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_failsafe_counts_ticks_not_viewers() {
        let (mut w, dir) = open("failsafe");
        let pos = ChunkPos::new(0, 0);
        w.chunks.insert(pos, LoadedChunk { chunk: Chunk::new(pos, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        let th = Some(256);
        // The first request starts the off-thread job; 200 more viewers in the same
        // tick keep waiting for it instead of framing inline.
        for _ in 0..200 {
            assert!(w.framed_chunk(pos, th).is_none());
        }
        // Nobody applies the job's answer here, so the slot stays in flight: it falls
        // back to inline framing only after FRAME_FAILSAFE_MISSES ticks of waiting.
        for tick in 1..FRAME_FAILSAFE_MISSES {
            w.io_epoch += 1;
            for _ in 0..50 {
                assert!(w.framed_chunk(pos, th).is_none(), "still waiting at tick {tick}");
            }
        }
        w.io_epoch += 1;
        assert!(w.framed_chunk(pos, th).is_some(), "inline fail-safe after {FRAME_FAILSAFE_MISSES} ticks");
        // The inline frame is cached on the chunk: every later viewer is served from it.
        assert!(w.framed_chunk(pos, th).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The livelock of review finding F1: a chunk edited every tick (fluid
    /// spread, fire, redstone, crop growth) supersedes its frame job before
    /// the answer lands, so every `IoResp::Framed` takes the superseded
    /// branch. That branch re-requests the job — and used to reset
    /// `slot.misses`, so the fail-safe counter never reached
    /// `FRAME_FAILSAFE_MISSES`, `framed_probe` kept answering `InFlight`
    /// and the viewer's batch starved until the edits stopped. The miss
    /// count must survive superseded responses: the chunk is framed inline
    /// after `FRAME_FAILSAFE_MISSES` probing ticks no matter how often the
    /// job is superseded.
    #[test]
    fn superseded_frames_every_tick_still_fire_the_inline_failsafe() {
        let (mut w, dir) = open("superseded");
        let pos = ChunkPos::new(0, 0);
        w.chunks.insert(pos, LoadedChunk { chunk: Chunk::new(pos, HeightRange::OVERWORLD), unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false });
        let th = Some(256);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let dirt = mc_data::block::Block::from_name("minecraft:dirt").unwrap().default_state();
        let block_pos = BlockPos::new(3, 70, 3);
        // Tick 0: the first probe starts the off-thread job.
        assert!(matches!(w.framed_probe(pos, th), FrameProbe::InFlight));
        let mut ready = None;
        // Every tick: edit the chunk (invalidating the in-flight job's
        // generation), then apply the job's answer — superseded, so it
        // re-requests — and probe again.
        for tick in 1..=FRAME_FAILSAFE_MISSES {
            w.io_epoch += 1;
            let state = if tick % 2 == 1 { dirt } else { stone };
            w.chunks.get_mut(&pos).unwrap().chunk.set_block(block_pos, state);
            let stale_generation = w.frame_jobs[&(pos, th)].job.unwrap();
            w.on_io_resp(IoResp::Framed { pos, generation: stale_generation, threshold: th, framed: bytes::Bytes::new() });
            assert!(w.frame_jobs[&(pos, th)].job.is_some(), "superseded answer re-requests the job at tick {tick}");
            match w.framed_probe(pos, th) {
                FrameProbe::Ready(b) => { ready = Some((tick, b)); break }
                FrameProbe::InFlight => {}
                FrameProbe::Unsendable => panic!("a resident Full chunk is never Unsendable"),
            }
        }
        let (fired_at, bytes) = ready.unwrap_or_else(|| panic!(
            "never framed inline within {} probing ticks: every answer superseded",
            FRAME_FAILSAFE_MISSES + 1
        ));
        assert!(fired_at <= FRAME_FAILSAFE_MISSES, "inline frame at probing tick {fired_at}");
        // The inline frame encodes the chunk's CURRENT state: byte-identical
        // to a fresh encode of the live chunk bypassing every cache
        // (`packet_parts` re-reads sections/heightmaps/light as they are
        // now). A rebuilt-copy comparison is unsound here — heightmaps are
        // incremental, so two chunks that reached the same blocks through
        // different write sequences can carry different heightmap bits.
        let expected = {
            let chunk = &w.chunks[&pos].chunk;
            mc_world::packet::frame_chunk_packet(pos, chunk.packet_parts(), th)
        };
        assert_eq!(bytes, expected, "the fail-safe frame is a fresh frame of the current state");
        // Negative control: those bytes are not the frame of the state one
        // edit earlier — flip the block once more and the encode differs,
        // so the equality above pins the content, not just the encoder.
        let flipped = if w.chunks[&pos].chunk.get_block(block_pos) == stone { dirt } else { stone };
        w.chunks.get_mut(&pos).unwrap().chunk.set_block(block_pos, flipped);
        let other = {
            let chunk = &w.chunks[&pos].chunk;
            mc_world::packet::frame_chunk_packet(pos, chunk.packet_parts(), th)
        };
        assert_ne!(bytes, other, "the frame is of the state at fail-safe time, not any state");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod structure_reference_tests {
    use super::*;
    use mc_world::chunk::HeightRange;

    /// Drives the IO pool the way the tick does (`drain_io` + `on_io_resp`) until `pos` is resident.
    fn pump_until_resident(w: &mut World, pos: ChunkPos) {
        for _ in 0..5000 {
            if w.chunks.contains_key(&pos) {
                return;
            }
            for resp in w.drain_io(usize::MAX) {
                w.on_io_resp(resp);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("chunk {pos:?} never became resident");
    }

    /// A reference recorded on a chunk that is not loaded is applied when the chunk loads, saved
    /// with it, and still answers after the world is closed and opened again: the next locate
    /// does not hand the same start out (`skipKnownStructures`).
    #[test]
    fn structure_reference_survives_reopen() {
        let dir = std::env::temp_dir().join(format!("beichen_structure_refs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pos = ChunkPos::new(-53, 82);
        let village = "minecraft:village_plains";
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            assert!(!w.structure_referenced(pos, village));
            w.add_structure_reference(pos, village);
            assert!(w.structure_referenced(pos, village), "recorded at once");
            pump_until_resident(&mut w, pos);
            assert_eq!(w.chunks[&pos].chunk.structure_references(village), 1);
            w.save_dirty(&no_ticks());
        } // dropping the world joins the IO workers after their queued saves
        let w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        assert!(w.structure_referenced(pos, village), "the reference survives the reopen");
        assert!(!w.structure_referenced(pos, "minecraft:village_desert"));
        assert!(!w.structure_referenced(ChunkPos::new(0, 0), village));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A saved chunk carries its pending ticks with the delay left at that save, not at the last change to its queue:
    /// a save taken 10 ticks after scheduling writes delays 10 shorter. The save leaves the live queue running, and the
    /// reload installs the same names, positions, priorities and block/fluid split.
    #[test]
    fn pending_ticks_are_saved_with_the_delay_left_at_each_save() {
        let dir = std::env::temp_dir().join(format!("beichen_saved_ticks_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pos = ChunkPos::new(-53, 82);
        let at = |x: i32, z: i32| BlockPos::new(pos.x * 16 + x, 80, pos.z * 16 + z);
        let repeater = mc_data::block::Block::from_name("minecraft:repeater").unwrap();
        let water = crate::fluid::FluidKind::WATER;
        let mut ticks = WorldTicks::with_seed(1, 2);
        ticks.schedule_block(at(3, 3), repeater, 40, -1, true);
        ticks.schedule_block(at(4, 3), repeater, 40, 1, true);
        ticks.schedule_fluid(at(5, 3), water, 30, true);
        ticks.set_game_time(10);
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            w.request_load(pos);
            pump_until_resident(&mut w, pos);
            assert!(w.save_chunk(pos, &ticks));
        } // dropping the world joins the IO workers after their queued saves
        assert!(ticks.blocks.has_scheduled(at(3, 3), repeater), "the save leaves the live queue alone");
        assert!(ticks.fluids.has_scheduled(at(5, 3), water), "the save leaves the live fluid queue alone");

        let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        w.request_load(pos);
        pump_until_resident(&mut w, pos);
        let (_, mut blocks, fluids) = w
            .take_installed_ticks()
            .into_iter()
            .find(|(p, _, _)| *p == pos)
            .expect("the saved ticks were installed with the chunk");
        blocks.sort_by_key(|t| t.pos.x);
        assert_eq!(
            blocks.iter().map(|t| (t.name.as_str(), t.pos, t.delay, t.priority)).collect::<Vec<_>>(),
            vec![("minecraft:repeater", at(3, 3), 30, -1), ("minecraft:repeater", at(4, 3), 30, 1)]
        );
        assert_eq!(
            fluids.iter().map(|t| (t.name.as_str(), t.pos, t.delay)).collect::<Vec<_>>(),
            vec![("minecraft:water", at(5, 3), 20)]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The unload sweep saves a dirty chunk with the delay its pending ticks have at the unload, and the level has
    /// already dropped those ticks when the chunk leaves: the reload installs them with that remaining delay.
    #[test]
    fn unloading_a_dirty_chunk_saves_its_pending_ticks() {
        let dir = std::env::temp_dir().join(format!("beichen_unload_ticks_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pos = ChunkPos::new(7, -9);
        let at = BlockPos::new(pos.x * 16 + 2, 80, pos.z * 16 + 2);
        let repeater = mc_data::block::Block::from_name("minecraft:repeater").unwrap();
        let mut ticks = WorldTicks::with_seed(1, 2);
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            w.request_load(pos);
            pump_until_resident(&mut w, pos);
            ticks.schedule_block(at, repeater, 25, 0, true);
            ticks.set_game_time(5);
            let lc = w.chunks.get_mut(&pos).unwrap();
            lc.chunk.set_dirty(true);
            lc.unviewed_ticks = 201;
            let unloaded = w.tick(&FxHashSet::default(), &ticks);
            assert_eq!(unloaded.iter().map(|u| u.pos).collect::<Vec<_>>(), vec![pos], "the aged chunk unloads");
            ticks.remove_chunk(pos);
            assert!(!ticks.blocks.has_scheduled(at, repeater), "the unloaded chunk's tick left the level");
        }
        let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        w.request_load(pos);
        pump_until_resident(&mut w, pos);
        let (_, blocks, _) = w
            .take_installed_ticks()
            .into_iter()
            .find(|(p, _, _)| *p == pos)
            .expect("the saved tick was installed with the chunk");
        assert_eq!(blocks.iter().map(|t| (t.pos, t.delay)).collect::<Vec<_>>(), vec![(at, 20)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A decorated chunk retains its saved ticks through the replay gate. Only the
    /// ticking half moves them into the level scheduler, after generation markers run.
    #[test]
    fn decorated_saved_ticks_wait_for_the_ticking_half() {
        let dir = std::env::temp_dir().join(format!("beichen_decorated_ticks_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let pos = ChunkPos::new(5, 7);
        let at = BlockPos::new(pos.x * 16 + 2, 70, pos.z * 16 + 2);
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        chunk.mark_post_processing(at);
        chunk.block_ticks.push(mc_world::chunk::SavedTick {
            name: "minecraft:stone".to_string(),
            pos: at,
            delay: 5,
            priority: 0,
            extra: None,
        });
        let mut ready = Vec::new();
        w.install_resident(pos, chunk, true, None, None, &mut ready);
        assert!(!ready[0].promoted);
        assert!(w.take_installed_ticks().is_empty(), "saved ticks left a decorated chunk");

        for dz in -1..=1 {
            for dx in -1..=1 {
                if (dx, dz) != (0, 0) {
                    let neighbor = ChunkPos::new(pos.x + dx, pos.z + dz);
                    w.install_resident(neighbor, Chunk::new(neighbor, HeightRange::OVERWORLD), true, None, None, &mut ready);
                }
            }
        }
        let mut host = crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap();
        // Force one unit left after an older Full halo upgrade: this cannot
        // pay both halves of a new replay. No wall-clock sleeps needed.
        let older = ChunkPos::new(pos.x - 1, pos.z);
        w.promoted_pending.push_back(older);
        std::mem::swap(&mut host.world, &mut w);
        let budget = IoBudget::new(2000.0, 2, std::time::Duration::from_millis(900));
        let first = World::promote_ready(&mut host, budget);
        assert_eq!(first.iter().map(|rc| rc.pos).collect::<Vec<_>>(), vec![older]);
        assert!(!host.world.is_ticking(pos));
        assert!(host.world.take_installed_ticks().is_empty());
        let next = World::promote_ready(&mut host, IoBudget::unlimited(1));
        assert_eq!(next.iter().map(|rc| rc.pos).collect::<Vec<_>>(), vec![pos]);
        std::mem::swap(&mut host.world, &mut w);
        assert!(w.is_ticking(pos));
        assert!(!w.chunks[&pos].chunk.has_post_processing());
        assert!(w.promoted_pending.is_empty());
        let installed = w.take_installed_ticks();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].0, pos);
        assert_eq!(installed[0].1[0].delay, 5);
        assert!(w.chunks[&pos].chunk.block_ticks.is_empty());
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An installed chunk is light-correct (`ThreadedLevelLightEngine.lightChunk` sets it once the light
    /// task ran), so its saved NBT carries `isLightOn` and the next load trusts the stored light.
    #[test]
    fn installed_chunk_is_saved_light_correct() {
        let dir = std::env::temp_dir().join(format!("beichen_install_light_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let pos = ChunkPos::new(5, 7);
        let mut ready = Vec::new();
        assert!(!mc_world::chunk_to_nbt(&Chunk::new(pos, HeightRange::OVERWORLD)).contains_key("isLightOn"));
        w.install_resident(pos, Chunk::new(pos, HeightRange::OVERWORLD), false, None, None, &mut ready);
        assert!(w.chunks[&pos].chunk.light_correct);
        let saved = mc_world::chunk_to_nbt(&w.chunks[&pos].chunk);
        assert!(matches!(saved.get("isLightOn"), Some(mc_nbt::Tag::Byte(1))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A dirty chunk evicted after the unviewed grace must reach disk with the
    /// same light as an identical chunk that stayed resident. `unload_chunk`
    /// moves the live layers into the engine's deferred map, so enqueueing the
    /// save first is what makes the stored `isLightOn` chunk self-contained.
    #[test]
    fn evicted_dirty_chunk_reopens_with_the_same_light_as_a_resident_copy() {
        fn lit_chunk(pos: ChunkPos) -> Chunk {
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            chunk.light_correct = true;
            for (i, light) in chunk.light.iter_mut().enumerate() {
                light.sky.fill(15);
                light.block.fill((i % 15 + 1) as u8);
                if i % 2 == 0 {
                    light.sky.set_index(i, (i % 15) as u8);
                    light.block.set_index(i, ((i + 7) % 15) as u8);
                }
            }
            chunk.set_dirty(true);
            chunk
        }

        fn assert_same_light(a: &Chunk, b: &Chunk) {
            assert_eq!(a.light.len(), b.light.len());
            for (i, (left, right)) in a.light.iter().zip(&b.light).enumerate() {
                for (layer, l, r) in [
                    ("sky", &left.sky, &right.sky),
                    ("block", &left.block, &right.block),
                ] {
                    assert_eq!(l.exists(), r.exists(), "section {i} {layer} presence");
                    assert_eq!(l.is_empty(), r.is_empty(), "section {i} {layer} emptiness");
                    let mut lb = Vec::with_capacity(mc_world::light::LAYER_BYTES);
                    let mut rb = Vec::with_capacity(mc_world::light::LAYER_BYTES);
                    l.write_bytes(&mut lb);
                    r.write_bytes(&mut rb);
                    assert_eq!(lb, rb, "section {i} {layer} values");
                }
            }
        }

        let dir = std::env::temp_dir().join(format!("beichen_evicted_light_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let evicted = ChunkPos::new(3, -5);
        let resident = ChunkPos::new(67, 71);
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            for pos in [evicted, resident] {
                w.chunks.insert(pos, LoadedChunk {
                    chunk: lit_chunk(pos),
                    unviewed_ticks: 201,
                    status: ChunkStatus::Full,
                    in_halo: false,
                });
            }
            let viewed = [resident].into_iter().collect();
            let unloaded = w.tick(&viewed, &no_ticks());
            assert_eq!(unloaded.len(), 1, "only the unviewed dirty chunk leaves");
            assert_eq!(unloaded[0].pos, evicted);
            assert!(!w.chunks.contains_key(&evicted));
            // The shutdown and `/save-all flush` path also flushes the save
            // queued by eviction before the world is reopened below.
            w.save_dirty(&no_ticks());
        }
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            w.request_load(evicted);
            w.request_load(resident);
            pump_until_resident(&mut w, evicted);
            pump_until_resident(&mut w, resident);
            let evicted = &w.chunks[&evicted].chunk;
            let resident = &w.chunks[&resident].chunk;
            assert!(evicted.light_correct && resident.light_correct, "both stored chunks trust their light");
            assert!(
                evicted.light.iter().any(|l| l.sky.exists() || l.block.exists()),
                "the evicted chunk did not reopen with empty light"
            );
            assert_same_light(evicted, resident);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The gate-9 light panic, end to end: a chunk whose only content is a
    /// fence (the `join_spawn_stall` marked-chunk shape) has an all-sentinel
    /// sky-source map — a fence neither dampens light nor occludes a face, so
    /// every column's source runs below the world. Install lights it as
    /// unlit (safe) and stamps `light_correct`; the save writes `isLightOn`,
    /// and the reopen trusts it (`initialize_chunk(_, true)` →
    /// `SkyLightEngine.setLightEnabled`). There `getHighestLowestSourceY`
    /// reads `NEGATIVE_INFINITY` and `MIN - 1` panicked in debug builds
    /// (engine.rs:1278, "attempt to subtract with overflow"); Java wraps to
    /// `MAX` and fills nothing (SkyLightEngine). The reload must
    /// complete with open sky everywhere.
    #[test]
    fn fence_only_chunk_reopens_with_stored_light_without_overflow() {
        let dir = std::env::temp_dir().join(format!("beichen_fence_light_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pos = ChunkPos::new(3, -4);
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            let fence = mc_data::block::Block::from_name("minecraft:oak_fence").unwrap().default_state();
            chunk.set_block(BlockPos::new(pos.x * 16 + 5, 70, pos.z * 16 + 5), fence);
            chunk.sky_sources = mc_world::light::SkyLightSources::fill_from_new(&chunk);
            assert_eq!(
                chunk.sky_sources.highest_lowest_source_y(),
                mc_world::light::NEG_INF,
                "a lone fence leaves every column sky-lit to the world floor"
            );
            chunk.set_dirty(true);
            let mut ready = Vec::new();
            w.install_resident(pos, chunk, false, None, None, &mut ready);
            w.save_dirty(&no_ticks());
        } // drop joins the IO workers after their queued saves
        {
            let mut w = World::open_at(dir.clone(), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
            w.request_load(pos);
            pump_until_resident(&mut w, pos);
            let lc = &w.chunks[&pos];
            assert!(lc.chunk.light_correct, "the stored isLightOn was trusted");
            assert_eq!(
                lc.chunk.sky_sources.highest_lowest_source_y(),
                mc_world::light::NEG_INF
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The world spawn in `level.dat` (`PrimaryLevelData.spawn`, a `RespawnData` compound, MinecraftServer)
/// and the legacy `SpawnX/Y/Z` ints that worlds saved before it still carry.
#[cfg(test)]
mod level_dat_spawn {
    use super::*;

    /// `super::write_level_dat` queues the write on the fs-writer; these tests read the file back, so drain first.
    fn write_level_dat(dir: &Path, dat: &LevelDat) {
        super::write_level_dat(dir, dat);
        crate::fswriter::drain();
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("beichen_level_dat_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write a `level.dat` whose `Data` is exactly `data` (gzip-compressed NBT, as the server saves it).
    fn write_raw(dir: &Path, data: mc_nbt::Compound) {
        let mut root = mc_nbt::Compound::default();
        root.insert("Data", mc_nbt::Tag::Compound(data));
        let mut raw = Vec::new();
        mc_nbt::write_named("", &root, &mut raw).unwrap();
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut enc, &raw).unwrap();
        std::fs::write(dir.join("level.dat"), enc.finish().unwrap()).unwrap();
    }

    /// `PrimaryLevelData.setTagData` ALWAYS writes these six keys
    /// (`PrimaryLevelData`), so a `level.dat` that never had them
    /// gains vanilla's values on the next save instead of staying bare. A
    /// missing `DataPacks` is the dangerous one: vanilla parses the enabled
    /// pack list out of it (`LevelStorageSource.getPackConfig`), so a world
    /// without it silently loses its enabled feature set.
    #[test]
    fn save_writes_the_static_level_settings_vanilla_always_writes() {
        let dir = temp_dir("levelsettings");
        // A world whose level.dat has none of them: the pre-26.2 minimal
        // shape a `--fresh` generate produces.
        let mut data = mc_nbt::Compound::default();
        data.put_int("DataVersion", mc_data::DATA_VERSION);
        data.put_long("Time", 6000);
        write_raw(&dir, data);

        let dat = read_level_dat(&dir);
        write_level_dat(&dir, &dat);

        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").unwrap();
        // `DataPackConfig.DEFAULT` is `(["vanilla"], [])`
        // (`DataPackConfig`), written through
        // `WorldDataConfiguration.MAP_CODEC` (`PrimaryLevelData`).
        let packs = data.get_compound("DataPacks").expect("DataPacks written");
        assert_eq!(
            packs.get_list("Enabled").map(|l| l.len()),
            Some(1),
            "DataPacks.Enabled carries the vanilla pack"
        );
        assert_eq!(packs.get_list("Disabled").map(|l| l.len()), Some(0));
        assert_eq!(data.get_int("GameType"), Some(0), "GameType is written");
        assert_eq!(
            data.get_str("LevelName"),
            Some(""),
            "LevelName is written"
        );
        assert_eq!(
            data.get_byte("allowCommands"),
            Some(0),
            "allowCommands is written"
        );
        assert_eq!(
            data.get_byte("WasModded"),
            Some(0),
            "WasModded is written"
        );
        let brands = data.get_list("ServerBrands").expect("ServerBrands written");
        assert!(!brands.is_empty(), "ServerBrands is written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_position_and_angles_round_trip() {
        let dir = temp_dir("roundtrip");
        let dat = LevelDat {
            spawn: BlockPos::new(3, 70, -9),
            spawn_yaw: -90.0,
            spawn_pitch: 15.5,
            ..LevelDat::default()
        };
        write_level_dat(&dir, &dat);
        let back = read_level_dat(&dir);
        assert_eq!((back.spawn, back.spawn_yaw, back.spawn_pitch), (BlockPos::new(3, 70, -9), -90.0, 15.5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_spawn_ints_load_with_zero_angles_and_are_retired_on_save() {
        let dir = temp_dir("legacy");
        let mut data = mc_nbt::Compound::default();
        data.put_int("SpawnX", 4);
        data.put_int("SpawnY", 66);
        data.put_int("SpawnZ", -4);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        assert_eq!((dat.spawn, dat.spawn_yaw, dat.spawn_pitch), (BlockPos::new(4, 66, -4), 0.0, 0.0));
        // The next save writes `spawn` and drops the legacy keys.
        write_level_dat(&dir, &dat);
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").unwrap();
        assert!(data.get_compound("spawn").is_some());
        assert!(data.get("SpawnX").is_none() && data.get("SpawnY").is_none() && data.get("SpawnZ").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `WorldSpawnDataFix`: a missing legacy coordinate is 0 (not a
    /// made-up 8/80/8) and `SpawnAngle` becomes the yaw.
    #[test]
    fn legacy_spawn_angle_is_the_yaw_and_missing_coordinates_are_zero() {
        let dir = temp_dir("legacy-angle");
        let mut data = mc_nbt::Compound::default();
        data.put_int("SpawnX", 4);
        data.put_float("SpawnAngle", 45.0);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        assert_eq!((dat.spawn, dat.spawn_yaw, dat.spawn_pitch), (BlockPos::new(4, 0, 0), 45.0, 0.0));
        write_level_dat(&dir, &dat);
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        assert!(root.get_compound("Data").unwrap().get("SpawnAngle").is_none(), "SpawnAngle is retired");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `PrimaryLevelData` reads `spawn` through `RespawnData.CODEC` and falls back to `RespawnData.DEFAULT` when the
    /// decode fails (`LevelData`: `yaw` is `Codec.floatRange(-180, 180)`, `pitch` `floatRange(-90, 90)`, both and
    /// the dimension and `pos` required). So NaN, an infinity, an out-of-range angle or a missing key resets the WHOLE spawn
    /// (position included) to `BlockPos.ZERO`, 0, 0; it never clamps or keeps part of it.
    #[test]
    fn a_spawn_the_codec_rejects_loads_as_the_default() {
        let dir = temp_dir("bad-spawn");
        let spawn = |yaw: Option<f32>, pitch: Option<f32>, dimension: bool, pos: bool| {
            let mut s = mc_nbt::Compound::default();
            if dimension {
                s.put_str("dimension", "minecraft:overworld");
            }
            if pos {
                s.insert("pos", mc_nbt::Tag::IntArray(vec![7, 70, 9]));
            }
            if let Some(y) = yaw {
                s.put_float("yaw", y);
            }
            if let Some(p) = pitch {
                s.put_float("pitch", p);
            }
            let mut data = mc_nbt::Compound::default();
            data.insert("spawn", mc_nbt::Tag::Compound(s));
            data
        };
        let load = |data| {
            write_raw(&dir, data);
            let dat = read_level_dat(&dir);
            (dat.spawn, dat.spawn_yaw, dat.spawn_pitch)
        };
        let default = (BlockPos::new(0, 0, 0), 0.0, 0.0);
        for (yaw, pitch) in [
            (f32::NAN, 0.0),
            (0.0, f32::INFINITY),
            (180.5, 0.0),
            (-181.0, 0.0),
            (-135.0, 120.0),
            (0.0, -90.5),
        ] {
            assert_eq!(load(spawn(Some(yaw), Some(pitch), true, true)), default, "yaw {yaw} pitch {pitch}");
        }
        assert_eq!(load(spawn(None, Some(0.0), true, true)), default, "a missing yaw");
        assert_eq!(load(spawn(Some(0.0), None, true, true)), default, "a missing pitch");
        assert_eq!(load(spawn(Some(0.0), Some(0.0), false, true)), default, "a missing dimension");
        assert_eq!(load(spawn(Some(0.0), Some(0.0), true, false)), default, "a missing pos");
        // The bounds are inclusive, and a valid spawn is kept whole.
        assert_eq!(load(spawn(Some(-180.0), Some(90.0), true, true)), (BlockPos::new(7, 70, 9), -180.0, 90.0));
        assert_eq!(load(spawn(Some(180.0), Some(-90.0), true, true)), (BlockPos::new(7, 70, 9), 180.0, -90.0));

        // The legacy ints go through the same codec after `WorldSpawnDataFix`.
        let legacy = |angle: f32| {
            let mut data = mc_nbt::Compound::default();
            data.put_int("SpawnX", 4);
            data.put_int("SpawnY", 66);
            data.put_float("SpawnAngle", angle);
            data
        };
        assert_eq!(load(legacy(f32::NEG_INFINITY)), default, "a legacy SpawnAngle the codec rejects");
        assert_eq!(load(legacy(270.0)), default, "a legacy SpawnAngle past 180");
        assert_eq!(load(legacy(90.0)), (BlockPos::new(4, 66, 0), 90.0, 0.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 26.2-era `level.dat` (`DataVersion` 4903, no `Version` tag) saved by this build comes back
    /// stamped with the build's own world version (`PrimaryLevelData`, `writeVersionTag`):
    /// `DataVersion` and `Version{Name,Id,Snapshot,Series}` from the same constants the chunk writer uses.
    #[test]
    fn a_save_stamps_the_current_data_and_world_version() {
        let dir = temp_dir("dataversion");
        let mut data = mc_nbt::Compound::default();
        data.put_int("DataVersion", 4903);
        data.put_long("DayTime", 6000);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        write_level_dat(&dir, &dat);
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").unwrap();
        assert_eq!(data.get_int("DataVersion"), Some(mc_data::DATA_VERSION), "DataVersion is the build's");
        assert_eq!(mc_data::DATA_VERSION, 5141, "26.4.1 world_version");
        let version = data.get_compound("Version").expect("Version tag written");
        assert_eq!(version.get_int("Id"), Some(mc_data::DATA_VERSION));
        assert_eq!(version.get_str("Name"), Some(mc_data::WORLD_VERSION_NAME));
        assert_eq!(version.get_str("Series"), Some(mc_data::WORLD_VERSION_SERIES));
        assert_eq!(version.get_byte("Snapshot"), Some((!mc_data::WORLD_VERSION_STABLE) as i8));
        assert!(data.get("DayTime").is_none(), "the day clock stays out of level.dat");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An existing, initialized `level.dat` with no spawn at all reads as
    /// `RespawnData.DEFAULT` (`BlockPos.ZERO`, `LevelData`), and the
    /// save writes exactly that back: the spawn never moves on its own.
    #[test]
    fn a_level_dat_without_a_spawn_is_respawn_data_default() {
        let dir = temp_dir("nospawn");
        let mut data = mc_nbt::Compound::default();
        data.put_byte("initialized", 1);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        assert!(dat.initialized);
        assert_eq!((dat.spawn, dat.spawn_yaw, dat.spawn_pitch), (BlockPos::new(0, 0, 0), 0.0, 0.0));
        write_level_dat(&dir, &dat);
        let back = read_level_dat(&dir);
        assert_eq!(back.spawn, BlockPos::new(0, 0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `initialized` (`PrimaryLevelData`): a world with no
    /// `level.dat` is a new, uninitialized world; a `level.dat` without the key
    /// is initialized; the flag round-trips.
    #[test]
    fn initialized_follows_primary_level_data() {
        let dir = temp_dir("init");
        assert!(!read_level_dat(&dir).initialized, "no level.dat: a new world");
        write_raw(&dir, mc_nbt::Compound::default());
        assert!(read_level_dat(&dir).initialized, "asBoolean(true)");
        let mut data = mc_nbt::Compound::default();
        data.put_byte("initialized", 0);
        write_raw(&dir, data);
        let mut dat = read_level_dat(&dir);
        assert!(!dat.initialized);
        dat.initialized = true;
        write_level_dat(&dir, &dat);
        assert!(read_level_dat(&dir).initialized, "the flag is written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 26.2 keeps the seed in `world_gen_settings.dat`, and a 26.2 `level.dat`
    /// carries neither `RandomSeed` nor `WorldGenSettings`. Reading only those
    /// retired keys left `seed` at the `LevelDat::default` 0, so the world
    /// generated from seed 0 and every save rewrote the file with `seed: 0`,
    /// destroying the value vanilla needs to open the world.
    #[test]
    fn the_seed_comes_from_world_gen_settings_dat() {
        let dir = temp_dir("wgs-seed");
        // A 26.2 `level.dat`: no seed key at all.
        let mut data = mc_nbt::Compound::default();
        data.put_long("DayTime", 6000);
        write_raw(&dir, data);
        // `SavedDataStorage` wrapper: `{data: {seed: …}, DataVersion: …}`.
        let mut inner = mc_nbt::Compound::default();
        inner.put_long("seed", 20260930);
        inner.put_byte("bonus_chest", 0);
        inner.put_byte("generate_structures", 1);
        let mut root = mc_nbt::Compound::default();
        root.insert("data", mc_nbt::Tag::Compound(inner));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        let wgs = dir.join("data/minecraft/world_gen_settings.dat");
        std::fs::create_dir_all(wgs.parent().unwrap()).unwrap();
        std::fs::write(&wgs, mc_nbt::write_gzip_named("", &root).unwrap()).unwrap();

        let dat = read_level_dat(&dir);
        assert_eq!(dat.seed, 20260930, "the seed comes from world_gen_settings.dat");
        assert_eq!(dat.seed_hash, obfuscate_seed(20260930), "and its hash follows");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A world with no `world_gen_settings.dat` and no legacy key keeps the
    /// default, rather than inventing one: `read_world_gen_settings_seed`
    /// returns `None` and `read_level_dat` leaves `LevelDat::default` alone.
    #[test]
    fn a_world_without_the_file_keeps_the_default_seed() {
        let dir = temp_dir("wgs-missing");
        let mut data = mc_nbt::Compound::default();
        data.put_long("DayTime", 6000);
        write_raw(&dir, data);
        assert_eq!(read_world_gen_settings_seed(&dir), None);
        assert_eq!(read_level_dat(&dir).seed, LevelDat::default().seed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `PrimaryLevelData.setTagData` writes NEITHER `RandomSeed` nor
    /// `WorldGenSettings`: 26.2 keeps the seed in `LevelSettings.worldOptions`
    /// and both are datafix inputs. Writing them made our `level.dat` differ
    /// from vanilla's for a world neither server had changed.
    #[test]
    fn save_writes_neither_random_seed_nor_world_gen_settings() {
        let dir = temp_dir("noseed");
        let mut data = mc_nbt::Compound::default();
        // A 26.1 world carries them; the next save must retire both.
        data.put_long("RandomSeed", 123456789);
        let mut wgs = mc_nbt::Compound::default();
        wgs.put_long("seed", 123456789);
        wgs.put_byte("generate_features", 1);
        data.insert("WorldGenSettings", mc_nbt::Tag::Compound(wgs));
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        write_level_dat(&dir, &dat);
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").unwrap();
        assert!(data.get("RandomSeed").is_none(), "26.2 writes no RandomSeed");
        assert!(data.get("WorldGenSettings").is_none(), "26.2 writes no WorldGenSettings");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `hardcore` lives in `difficulty_settings` in 26.2
    /// (`LevelSettings.DifficultySettings.CODEC`); the top-level boolean is the
    /// 26.1-and-earlier shape. Both must read, only the compound is written.
    #[test]
    fn hardcore_moves_into_difficulty_settings_and_still_reads_the_old_key() {
        let dir = temp_dir("hardcore");
        // Old shape: top-level `hardcore`.
        let mut data = mc_nbt::Compound::default();
        data.put_byte("hardcore", 1);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        assert!(dat.hardcore, "the 26.1 top-level key still reads");

        write_level_dat(&dir, &dat);
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").unwrap();
        assert!(data.get("hardcore").is_none(), "the bare key is retired");
        assert_eq!(
            data.get_compound("difficulty_settings").and_then(|d| d.get_byte("hardcore")),
            Some(1),
            "hardcore is written inside difficulty_settings"
        );
        // And it reads back from the new home.
        assert!(read_level_dat(&dir).hardcore);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The level-key fixers run at the file's `DataVersion` (`DataFixers`):
    /// a 4671 `level.dat` reads its day clock from `DayTime` (`DayTimeToClockFix`) and its hardcore
    /// flag from the normalized `difficulty_settings` (`LevelDatDifficultyFix`).
    #[test]
    fn a_4671_level_dat_takes_the_level_key_fixers() {
        let dir = temp_dir("levelfix");
        let mut data = mc_nbt::Compound::default();
        data.put_int("DataVersion", 4671);
        data.put_long("DayTime", 12_000);
        data.put_int("Difficulty", 3);
        data.put_byte("hardcore", 1);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        assert_eq!(dat.time_of_day, 12_000, "DayTimeToClockFix (4766)");
        assert!(dat.hardcore, "LevelDatDifficultyFix (4771) normalized difficulty_settings");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A foreign (datapack/future) key in `Data` rides a load-save round
    /// trip untouched, while the modeled keys are refreshed.
    #[test]
    fn save_preserves_foreign_level_dat_keys() {
        let dir = temp_dir("foreignkeys");
        let mut data = mc_nbt::Compound::default();
        data.put_long("Time", 6000);
        data.put_str("dp_future_setting", "keep");
        data.put_int_array("dp_future_numbers", vec![1, 2, 3]);
        write_raw(&dir, data);
        let mut dat = read_level_dat(&dir);
        assert_eq!(dat.game_time, 6000);
        dat.game_time += 1000;
        dat.time_of_day = 25000;
        write_level_dat(&dir, &dat);
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").unwrap();
        assert_eq!(data.get_str("dp_future_setting"), Some("keep"));
        assert_eq!(data.get_int_array("dp_future_numbers"), Some(&[1, 2, 3][..]));
        assert_eq!(data.get_long("Time"), Some(7000), "the modeled key takes the live value");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An undecodable `level.dat` is never silently overwritten: the save
    /// keeps the original bytes aside (`level_corrupted_<stamp>.dat`)
    /// before writing a fresh file.
    #[test]
    fn save_keeps_an_undecodable_level_dat_aside() {
        let dir = temp_dir("corrupt");
        std::fs::write(dir.join("level.dat"), b"not gzip at all").unwrap();
        let dat = read_level_dat(&dir);
        write_level_dat(&dir, &dat);
        let kept: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("level_corrupted_") && n.ends_with(".dat"))
            .collect();
        assert_eq!(kept.len(), 1, "the corrupt original is kept aside: {kept:?}");
        assert_eq!(std::fs::read(dir.join(&kept[0])).unwrap(), b"not gzip at all");
        // And the file now on disk is a valid, readable level.dat.
        let back = read_level_dat(&dir);
        assert_eq!(back.seed, dat.seed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A current `level.dat` is read as stored: no clock is invented from `Time` and no
    /// `difficulty_settings` is manufactured.
    #[test]
    fn a_current_level_dat_is_read_as_stored() {
        let dir = temp_dir("levelfix-current");
        let mut data = mc_nbt::Compound::default();
        data.put_int("DataVersion", mc_data::DATA_VERSION);
        data.put_long("Time", 777);
        data.put_int("Difficulty", 3);
        write_raw(&dir, data);
        let dat = read_level_dat(&dir);
        assert_eq!(dat.time_of_day, 0, "no DayTime and no fixer: the clock starts empty");
        assert!(!dat.hardcore, "a current world's difficulty_settings is read as stored");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
#[cfg(test)]
mod halo_entity_handover {
    //! A ring-support chunk (`World::halo`) hands its generated entity payload
    //! over when it installs, not when it is promoted.
    //!
    //! Vanilla loads a proto chunk's entities the moment it reaches generation
    //! status `FULL` (`ChunkMap.postLoadProtoChunk` →
    //! `ServerLevel.addWorldGenChunkEntities`); `PersistentEntitySectionManager
    //! .updateChunkStatus` only moves them between HIDDEN/TRACKED/TICKING, so a
    //! `FULL`-but-not-ticking chunk holds live entities that do not tick.
    //!
    //! Regression: `install_resident`'s ring branch used to push
    //! `ReadyChunk { entities: None }` and leave the payload for
    //! `promote_subject` (reached only from `on_promoted`, i.e. only when a
    //! view or ticket promotes the chunk). A ring chunk that never promotes
    //! therefore stranded its payload for good — 37 mineshaft chest minecarts
    //! queued and 0 live in a 61×61 generated area.

    use super::*;
    use mc_world::chunk::HeightRange;

    fn stone() -> BlockState {
        mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state()
    }

    /// A chest-minecart compound shaped like `MineShaftCorridor.createChest`'s
    /// `addFreshEntity` payload (`MineshaftPieces`).
    fn cart_payload(value: i64) -> mc_nbt::Compound {
        let mut tag = mc_nbt::Compound::new();
        tag.insert("id", mc_nbt::Tag::String("minecraft:chest_minecart".into()));
        tag.insert(
            "LootTable",
            mc_nbt::Tag::String("minecraft:chests/abandoned_mineshaft".into()),
        );
        tag.insert("LootTableSeed", mc_nbt::Tag::Long(value));
        tag
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "beichen_halo_handover_{}_{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A ring-support chunk with a queued payload hands the payload over in the
    /// `ReadyChunk` its install returns — and the payload slot is drained.
    #[test]
    fn a_ring_support_chunk_hands_over_its_entity_payload_on_install() {
        let dir = temp_dir("install");
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let pos = ChunkPos::new(11, 11);
        // Ring support: someone's 3×3 requested this chunk as a holder.
        w.mark_halo_for_test(pos);
        // Its read already landed with a generated cart in the payload.
        w.entity_chunks.insert(
            pos,
            EntityChunkState::Loaded(vec![cart_payload(4242)]),
        );

        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        chunk.set_block(BlockPos::new(pos.x * 16, 80, pos.z * 16), stone());
        let mut ready = Vec::new();
        w.install_resident(pos, chunk, false, None, None, &mut ready);

        assert_eq!(ready.len(), 1, "one residency event");
        let rc = &ready[0];
        assert_eq!(rc.pos, pos);
        // The ticking half is still withheld (vanilla: a ring chunk never
        // reaches prepareTickingChunk).
        assert!(!rc.promoted, "no packet frame for ring support");
        assert!(w.is_halo(pos) && !w.is_ticking(pos), "still ring support");
        // But the entities are handed over, exactly as postLoadProtoChunk does.
        let entities = rc
            .entities
            .as_ref()
            .expect("the install handed the payload over");
        assert_eq!(entities.len(), 1, "the generated cart");
        assert_eq!(
            entities[0].get_str("id"),
            Some("minecraft:chest_minecart")
        );
        assert_eq!(
            entities[0].get_str("LootTable"),
            Some("minecraft:chests/abandoned_mineshaft"),
            "the structure loot rode along"
        );
        // And the slot no longer holds it.
        assert_eq!(
            w.take_entities(pos).map(|l| l.len()),
            Some(0),
            "the payload slot was drained, not left queued"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pre-fix shape for contrast: a payload queued on a chunk that is
    /// *not* installing stays queued until something promotes it. This pins
    /// that the fix is at install, not a global "always drain" change.
    #[test]
    fn a_queued_payload_outside_an_install_is_untouched() {
        let dir = temp_dir("queued");
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let pos = ChunkPos::new(12, 12);
        w.entity_chunks
            .insert(pos, EntityChunkState::Loaded(vec![cart_payload(7)]));
        assert_eq!(
            w.entity_chunks
                .get(&pos)
                .map(|s| matches!(s, EntityChunkState::Loaded(l) if l.len() == 1)),
            Some(true),
            "nothing drains a payload that no install is consuming"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The non-ring install still hands the payload over too (that path was
    /// already correct and must stay so).
    #[test]
    fn a_ticking_install_also_hands_the_payload_over() {
        let dir = temp_dir("ticking");
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let pos = ChunkPos::new(13, 13);
        w.entity_chunks
            .insert(pos, EntityChunkState::Loaded(vec![cart_payload(99)]));
        let mut ready = Vec::new();
        w.install_resident(
            pos,
            Chunk::new(pos, HeightRange::OVERWORLD),
            false,
            None,
            None,
            &mut ready,
        );
        assert_eq!(ready.len(), 1);
        let entities = ready[0]
            .entities
            .as_ref()
            .expect("a plain install hands the payload over");
        assert_eq!(entities.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `World::purge_entity_chunk` clears saved disk entities and drops any
    /// already-in-flight `Pending` entity load so snapshot resets cannot
    /// resurrect pre-restore entities.
    #[test]
    fn purge_entity_chunk_drops_inflight_load_and_marks_empty() {
        let dir = temp_dir("purge_ent");
        let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let pos = ChunkPos::new(4, 5);
        w.chunks.insert(
            pos,
            LoadedChunk {
                chunk: Chunk::new(pos, HeightRange::OVERWORLD),
                unviewed_ticks: 0,
                status: ChunkStatus::Full,
                in_halo: false,
            },
        );
        // Simulate an in-flight disk entity read when `restore_snapshot` purges the chunk.
        w.entity_chunks.insert(pos, EntityChunkState::Pending);
        w.purge_entity_chunk(pos);
        assert!(w.entities_loaded(pos), "purged chunk is immediately Loaded(empty)");
        assert!(w.entity_empty.contains(&pos), "purged chunk marked empty");

        // Late arrival of the pre-purge disk payload must be dropped, not resurrected.
        let ready = w.on_io_resp(IoResp::EntitiesLoaded {
            pos,
            entities: Some(vec![cart_payload(77)]),
            error: None,
        });
        assert!(ready.is_empty(), "stale pre-purge entity read must not instantiate");
        assert!(
            w.take_entities(pos).is_none_or(|v| v.is_empty()),
            "no stale entities stored in entity_chunks"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod framed_cache_lru_tests {
    use super::*;

    #[test]
    fn framed_chunk_cache_evicts_lru_and_guards_generation() {
        let mut cache = FramedChunkCache::new(2);
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(1, 0);
        let c = ChunkPos::new(2, 0);
        cache.insert(a, Some(256), 1, bytes::Bytes::from_static(b"aaa"));
        cache.insert(b, Some(256), 1, bytes::Bytes::from_static(b"bbb"));
        assert_eq!(cache.len(), 2);
        // Touch `a` so `b` becomes LRU.
        assert_eq!(cache.get(a, Some(256), 1).as_deref(), Some(&b"aaa"[..]));
        // Insert `c`: must evict `b`, keep `a` and `c`.
        cache.insert(c, Some(256), 1, bytes::Bytes::from_static(b"ccc"));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(b, Some(256), 1).is_none());
        assert_eq!(cache.get(a, Some(256), 1).as_deref(), Some(&b"aaa"[..]));
        assert_eq!(cache.get(c, Some(256), 1).as_deref(), Some(&b"ccc"[..]));
        // Stale generation returns None and removes the entry.
        assert!(cache.get(a, Some(256), 2).is_none());
        assert_eq!(cache.len(), 1);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn decompress_gzip_rejects_bomb() {
        let big = vec![0u8; MAX_METADATA_DECOMPRESSED_BYTES + 65_536];
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&big).unwrap();
        let gz = enc.finish().unwrap();
        assert!(decompress_gzip(&gz).is_err(), "oversized metadata gzip must be rejected");
    }

    #[test]
    fn tombstone_world_spawns_no_io_threads_and_disables_saving() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-tombstone-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let w = World::tombstone(dir, mc_world::chunk::HeightRange::OVERWORLD, true);
        assert!(w.no_save, "tombstone must not persist chunks");
        assert!(w.io.drain().is_empty());
    }

    #[test]
    fn hardcore_level_dat_writes_hard_and_locked() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-hardcore-dat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut dat = LevelDat::default();
        dat.hardcore = true;
        write_level_dat(&dir, &dat);
        crate::fswriter::drain();
        let raw = decompress_gzip(&std::fs::read(dir.join("level.dat")).unwrap()).unwrap();
        let (_, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("Data").expect("Data compound");
        let ds = data
            .get_compound("difficulty_settings")
            .expect("difficulty_settings compound");
        assert_eq!(
            ds.get_str("difficulty"),
            Some("hard"),
            "hardcore must persist Hard difficulty"
        );
        assert_eq!(
            ds.get_byte("locked"),
            Some(1),
            "hardcore must persist locked=1"
        );
        assert_eq!(
            ds.get_byte("hardcore"),
            Some(1),
            "hardcore flag must be persisted in difficulty_settings"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transient_io_error_keeps_chunk_replaceable_without_regenerating() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-transient-io-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w = World::tombstone(dir, mc_world::chunk::HeightRange::OVERWORLD, true);
        w.ephemeral_void = false;
        let pos = ChunkPos::new(4, -3);
        w.loading.insert(pos);
        w.on_io_resp(crate::chunkio::IoResp::Loaded {
            sky_top: None,
            pos,
            chunk: None,
            error: Some(mc_world::anvil::TerrainFailure::new(
                pos,
                mc_world::anvil::TerrainFailureCategory::TransientIo,
                "EMFILE",
                w.dir.join("region").join("r.0.-1.mca"),
            )),
        });
        let loaded = w.chunks.get(&pos).expect("placeholder chunk installed");
        assert!(
            loaded.chunk.replaceable,
            "transient OS I/O error must keep replaceable=true so disk data is not overwritten"
        );
        assert!(
            !loaded.chunk.is_dirty(),
            "transient OS I/O error must not mark chunk dirty"
        );
        assert!(
            !w.terrain_quarantined(pos),
            "a transient I/O failure must not quarantine: the stored bytes may be fine"
        );
    }

    struct DummyBedrockMapper;

    impl mc_world::BedrockWorldMapper for DummyBedrockMapper {
        fn map_block_state(&self, java_state: BlockState) -> (u32, bool) {
            if java_state == BlockState::AIR {
                (100, false)
            } else {
                (1000 + u32::from(java_state.0), false)
            }
        }
        fn map_biome(&self, java_biome_id: u32) -> u32 {
            java_biome_id
        }
        fn air_runtime_id(&self) -> u32 {
            100
        }
        fn water_runtime_id(&self) -> u32 {
            200
        }
    }

    #[test]
    fn bedrock_chunk_cache_zero_overhead_when_unused() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-bedrock-zero-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w = World::open_at(
            dir.clone(),
            true,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .expect("open_at");
        let pos = ChunkPos::new(0, 0);
        let chunk = Chunk::new(pos, mc_world::chunk::HeightRange::OVERWORLD);
        w.chunks.insert(pos, LoadedChunk {
            chunk,
            unviewed_ticks: 0,
            status: ChunkStatus::Full,
            in_halo: false,
        });
        let _ = w.framed_probe(pos, None);
        assert_eq!(w.bedrock_framed_cache_len(), 0);
        assert!(!w.has_bedrock_framed_cached(pos));
        assert!(w.bedrock_frame_jobs.is_empty());
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bedrock_chunk_cache_lazy_encode_and_invalidation_on_block_edit() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-bedrock-lazy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w = World::open_at(
            dir.clone(),
            true,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .expect("open_at");
        let pos = ChunkPos::new(0, 0);
        let chunk = Chunk::new(pos, mc_world::chunk::HeightRange::OVERWORLD);
        w.chunks.insert(pos, LoadedChunk {
            chunk,
            unviewed_ticks: 0,
            status: ChunkStatus::Full,
            in_halo: false,
        });

        let mapper: std::sync::Arc<dyn mc_world::BedrockWorldMapper> =
            std::sync::Arc::new(DummyBedrockMapper);

        // First probe starts an off-thread FrameBedrock job.
        assert!(matches!(
            w.get_or_request_bedrock_chunk_frame(pos, 0, &mapper),
            FrameProbe::InFlight
        ));

        // Wait for worker pool to finish and drain into cache.
        let mut bytes1 = None;
        for _ in 0..200 {
            for resp in w.drain_io(16) {
                w.on_io_resp(resp);
            }
            if let FrameProbe::Ready(b) = w.get_or_request_bedrock_chunk_frame(pos, 0, &mapper) {
                bytes1 = Some(b);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let bytes1 = bytes1.expect("bedrock chunk frame should complete off-thread");
        assert!(w.has_bedrock_framed_cached(pos));
        assert_eq!(w.bedrock_framed_cache_len(), 1);

        // Editing a block bumps cache_generation -> immediate invalidation!
        let stone = BlockState::from_id(1).unwrap();
        w.set_block(BlockPos::new(2, 64, 3), stone);
        assert!(
            !w.has_bedrock_framed_cached(pos),
            "block edit must invalidate cached Bedrock chunk frame"
        );

        // Next probe re-dispatches and produces updated bytes.
        assert!(matches!(
            w.get_or_request_bedrock_chunk_frame(pos, 0, &mapper),
            FrameProbe::InFlight
        ));
        let mut bytes2 = None;
        for _ in 0..200 {
            for resp in w.drain_io(16) {
                w.on_io_resp(resp);
            }
            if let FrameProbe::Ready(b) = w.get_or_request_bedrock_chunk_frame(pos, 0, &mapper) {
                bytes2 = Some(b);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let bytes2 = bytes2.expect("re-encoded bedrock chunk frame should complete");
        assert_ne!(bytes1, bytes2, "re-encoded chunk must reflect the block edit");

        // SubChunk streaming helper: section y=4 (world y=64..79) has stone, y=5 is all air, unloaded returns CHUNK_NOT_FOUND.
        let e_hit = w.encode_bedrock_subchunk(pos, 4, [0, 0, 0], mapper.as_ref());
        assert_eq!(e_hit.result, mc_world::SUB_CHUNK_RESULT_SUCCESS);
        assert!(e_hit.payload.is_some());
        let e_air = w.encode_bedrock_subchunk(pos, 5, [0, 1, 0], mapper.as_ref());
        assert_eq!(e_air.result, mc_world::SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);
        assert!(e_air.payload.is_none());
        let e_miss = w.encode_bedrock_subchunk(ChunkPos::new(99, 99), 4, [99, 0, 99], mapper.as_ref());
        assert_eq!(e_miss.result, mc_world::SUB_CHUNK_RESULT_CHUNK_NOT_FOUND);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pregen_coverage_counts_resident_and_disk_chunks_without_generating() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-pregen-cov-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w = World::open_at(
            dir.clone(),
            true,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .expect("open_at");
        // Radius 16 around (0,0) covers chunks [-1..=0] x [-1..=0] = 4 chunks.
        let empty = w.pregen_coverage(0, 0, 16);
        assert_eq!(empty.total_chunks, 4);
        assert_eq!(empty.present_chunks, 0);
        assert!(!empty.complete);

        // Install 2 resident chunks -> 2/4 present, still incomplete.
        for pos in [ChunkPos::new(-1, -1), ChunkPos::new(0, 0)] {
            let chunk = Chunk::new(pos, mc_world::chunk::HeightRange::OVERWORLD);
            w.chunks.insert(pos, LoadedChunk {
                chunk,
                unviewed_ticks: 0,
                status: ChunkStatus::Full,
                in_halo: false,
            });
        }
        let partial = w.pregen_coverage(0, 0, 16);
        assert_eq!(partial.total_chunks, 4);
        assert_eq!(partial.present_chunks, 2);
        assert!(!partial.complete);

        // Install the remaining 2 -> 4/4 complete.
        for pos in [ChunkPos::new(-1, 0), ChunkPos::new(0, -1)] {
            let chunk = Chunk::new(pos, mc_world::chunk::HeightRange::OVERWORLD);
            w.chunks.insert(pos, LoadedChunk {
                chunk,
                unviewed_ticks: 0,
                status: ChunkStatus::Full,
                in_halo: false,
            });
        }
        let full = w.pregen_coverage(0, 0, 16);
        assert_eq!(full.total_chunks, 4);
        assert_eq!(full.present_chunks, 4);
        assert!(full.complete);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cold_chunk_lifecycle_freeze_thaw_barriers_and_direct_unload() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-cold-em3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w = World::open_at(
            dir.clone(),
            true,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .expect("open_at");
        let stone = mc_data::block::Block::from_name("minecraft:stone")
            .unwrap()
            .default_state();
        let far = ChunkPos::new(14, 0);
        let far_neighbor = ChunkPos::new(15, 0);
        let unload_pos = ChunkPos::new(25, 0);

        for pos in [far, far_neighbor, unload_pos] {
            let mut c = Chunk::new(pos, mc_world::chunk::HeightRange::OVERWORLD);
            c.set_block(BlockPos::new(pos.x * 16 + 2, 64, pos.z * 16 + 2), stone);
            c.light_correct = true;
            c.set_dirty(false);
            w.chunks.insert(pos, LoadedChunk {
                chunk: c,
                unviewed_ticks: 0,
                status: ChunkStatus::Full,
                in_halo: false,
            });
        }

        // Player at (0, 0) with sd = 4 -> guard radius = 7; (10, 0), (11, 0), (20, 0) are outside.
        w.refresh_tickets([ChunkPos::new(0, 0)].into_iter(), 4);
        assert_eq!(w.sweep_cold_chunks(16), 3);
        assert_eq!(w.cold_chunks.len(), 3);
        assert_eq!(w.chunks.len(), 0);
        assert!(w.is_loaded(far));
        assert!(w.is_sendable(far), "resident cold columns can be framed");
        assert!(!w.is_ticking(far), "eligibility must not thaw the column");
        assert!(!w.is_sendable(ChunkPos::new(78, -2)));
        assert_eq!(w.loaded_count(), 3);

        // Safe `&self` block_state read still sees stone in cold chunk.
        assert_eq!(w.block_state(BlockPos::new(far.x * 16 + 2, 64, 2)), stone);

        // 1) `framed_probe` cache hit serves directly WITHOUT thawing!
        let cold_gen = w.cold_chunks.get(far).unwrap().cache_generation;
        w.framed_cache
            .insert(far, None, cold_gen, bytes::Bytes::from_static(b"cached-cold"));
        match w.framed_probe(far, None) {
            FrameProbe::Ready(b) => assert_eq!(&b[..], b"cached-cold"),
            _ => panic!("expected cache hit on cold chunk without thaw"),
        }
        assert!(w.cold_chunks.contains(far), "cache hit must not thaw cold chunk");

        // 2) `refresh_tickets` moving player close thaws `far` proactively.
        w.refresh_tickets([ChunkPos::new(8, 0)].into_iter(), 4);
        assert!(!w.cold_chunks.contains(far), "refresh_tickets must thaw chunk inside sd+2");
        assert!(w.chunks.contains_key(&far));

        // 3) `run_light_init` on adjacent chunk thaws cold 3×3 neighbor `far_neighbor`.
        assert!(w.cold_chunks.contains(far_neighbor));
        w.run_light_init(far, true, None);
        assert!(
            !w.cold_chunks.contains(far_neighbor) && w.chunks.contains_key(&far_neighbor),
            "run_light_init must thaw 3x3 cold neighbors"
        );

        // 4) Direct cold unload drops `unload_pos` without thawing into `chunks`.
        assert!(w.cold_chunks.contains(unload_pos));
        w.cold_chunks.get_mut(unload_pos).unwrap().unviewed_ticks = 205;
        let unloaded = w.tick(&FxHashSet::default(), &no_ticks());
        assert!(unloaded.iter().any(|u| u.pos == unload_pos), "cold chunk must unload cleanly");
        assert!(!w.is_loaded(unload_pos));

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batched_set_blocks_matches_single_set_block_heightmaps_and_states() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-ft4-batch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut w_single = World::open_at(
            dir.join("single"),
            true,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .unwrap();
        let mut w_batch = World::open_at(
            dir.join("batch"),
            true,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .unwrap();

        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let leaves = mc_data::block::Block::from_name("minecraft:oak_leaves").unwrap().default_state();
        let chest = mc_data::block::Block::from_name("minecraft:chest").unwrap().default_state();
        let glass = mc_data::block::Block::from_name("minecraft:glass").unwrap().default_state();

        for cp in [ChunkPos::new(0, 0), ChunkPos::new(1, 0)] {
            w_single.insert_offline_chunk(Chunk::new(cp, mc_world::chunk::HeightRange::OVERWORLD));
            w_batch.insert_offline_chunk(Chunk::new(cp, mc_world::chunk::HeightRange::OVERWORLD));
        }

        let mut ops = Vec::new();
        for x in 0..20 {
            for z in 0..4 {
                for y in 60..70 {
                    ops.push((BlockPos::new(x, y, z), stone));
                }
                ops.push((BlockPos::new(x, 75, z), leaves));
            }
        }
        ops.push((BlockPos::new(2, 75, 1), BlockState::AIR));
        ops.push((BlockPos::new(2, 69, 1), BlockState::AIR));
        ops.push((BlockPos::new(2, 68, 1), BlockState::AIR));
        ops.push((BlockPos::new(5, 70, 2), chest));
        ops.push((BlockPos::new(17, 72, 1), glass));
        ops.push((BlockPos::new(17, 72, 1), glass));

        let mut single_changed = Vec::new();
        for &(p, s) in &ops {
            if w_single.set_block(p, s) {
                single_changed.push(p);
            }
        }
        let batch_changed = w_batch.set_blocks(ops.iter().copied());
        assert_eq!(batch_changed, single_changed, "changed position order must match");

        for cp in [ChunkPos::new(0, 0), ChunkPos::new(1, 0)] {
            let cs = &w_single.chunk(cp).unwrap().chunk;
            let cb = &w_batch.chunk(cp).unwrap().chunk;
            for (k, (hs, hb)) in cs.heightmaps.iter().zip(cb.heightmaps.iter()).enumerate() {
                assert_eq!(hs.raw(), hb.raw(), "heightmap {k} diverged in {cp:?}");
            }
            assert_eq!(cs.random_tick_section_mask, cb.random_tick_section_mask);
            assert_eq!(cs.block_entities.len(), cb.block_entities.len());
            for x in 0..16 {
                for z in 0..16 {
                    for y in 58..78 {
                        let p = BlockPos::new(cp.x * 16 + x, y, cp.z * 16 + z);
                        assert_eq!(w_single.block_state(p), w_batch.block_state(p), "state mismatch at {p:?}");
                    }
                }
            }
        }

        drop(w_single);
        drop(w_batch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn halo_upgrade_stays_non_ticking_until_promoted_and_skips_duplicate_frame() {
        use mc_world::chunk::HeightRange;
        let mut host = crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap();
        host.world.set_frame_threshold(Some(256));
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let furnace_state = mc_data::block::Block::from_name("minecraft:furnace").unwrap().default_state();

        // Install 18 Full halo chunks (> normal cap 16) with saved ticks, a furnace BE,
        // and a held entity payload waiting on promotion.
        let positions: Vec<ChunkPos> = (0..18).map(|i| ChunkPos::new(i, 0)).collect();
        for &pos in &positions {
            let at = BlockPos::new(pos.x * 16 + 2, 70, 2);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            chunk.set_block(at, furnace_state);
            let mut be = mc_nbt::Compound::new();
            be.insert("id".to_string(), mc_nbt::Tag::String("minecraft:furnace".to_string()));
            be.insert("x".to_string(), mc_nbt::Tag::Int(at.x));
            be.insert("y".to_string(), mc_nbt::Tag::Int(at.y));
            be.insert("z".to_string(), mc_nbt::Tag::Int(at.z));
            chunk.block_entities.push((at, be));
            chunk.block_ticks.push(mc_world::chunk::SavedTick {
                name: "minecraft:stone".to_string(),
                pos: BlockPos::new(pos.x * 16 + 3, 70, 3),
                delay: 4,
                priority: 0,
                extra: None,
            });
            chunk.set_block(BlockPos::new(pos.x * 16 + 3, 70, 3), stone);
            host.world.mark_halo(pos);
            let mut ready = Vec::new();
            host.world.install_resident(pos, chunk, true, None, None, &mut ready);
            assert!(!ready[0].promoted);
            // Simulate entity payload arriving after halo install (stashed while !is_ticking).
            host.world.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
            assert!(!host.world.is_ticking(pos));
            assert!(host.world.furnaces.is_empty(), "halo BE must not register before promotion");
        }

        // Request load for all 18 Full halo chunks: every one enters `Promoting` and must
        // stay non-ticking & unsendable until `promote_ready` commits it.
        for &pos in &positions {
            host.world.request_load(pos);
            assert_eq!(host.world.chunk(pos).unwrap().status, ChunkStatus::Promoting);
            assert!(!host.world.is_ticking(pos), "{pos:?} must not tick before on_promoted");
            assert!(matches!(host.world.framed_probe(pos, Some(256)), FrameProbe::Unsendable));
        }
        assert_eq!(host.world.promoted_pending.len(), 18);
        assert!(host.world.take_installed_ticks().is_empty());
        assert!(host.world.furnaces.is_empty());

        // Pre-populate framed_cache for positions[0] at its current generation to verify B1:
        // `promote_subject` must NOT dispatch a redundant frame job when cache already hits.
        let p0 = positions[0];
        let gen0 = host.world.chunk(p0).unwrap().chunk.cache_generation();
        host.world.framed_cache.insert(p0, Some(256), gen0, Bytes::from_static(b"cached"));

        // First pass capped at 16: commits 0..16, leaves 16..18 strictly non-ticking.
        // Framing is lazy (viewer-driven): `promote_subject` must NOT eagerly start
        // frame jobs for either cached or uncached chunks.
        let first = World::promote_ready(&mut host, IoBudget::unlimited(16));
        assert_eq!(first.len(), 16);
        assert!(
            host.world.frame_jobs.is_empty(),
            "promote_subject must not eagerly dispatch frame jobs before a viewer probes"
        );
        assert!(
            matches!(host.world.framed_probe(p0, Some(256)), FrameProbe::Ready(ref b) if b.as_ref() == b"cached"),
            "already-cached promoted chunk hits framed_cache without starting a frame job"
        );
        assert!(!host.world.frame_jobs.contains_key(&(p0, Some(256))));
        assert!(
            matches!(host.world.framed_probe(positions[1], Some(256)), FrameProbe::InFlight),
            "uncached promoted chunk starts a lazy frame job on first viewer probe"
        );
        assert!(
            host.world.frame_jobs.contains_key(&(positions[1], Some(256))),
            "lazy viewer probe records exactly one frame job for the uncached promoted chunk"
        );
        for &pos in &positions[..16] {
            assert!(host.world.is_ticking(pos), "{pos:?} must be ticking after commit");
            assert!(host.world.chunk(pos).unwrap().chunk.block_ticks.is_empty());
        }
        for &pos in &positions[16..] {
            assert_eq!(host.world.chunk(pos).unwrap().status, ChunkStatus::Promoting);
            assert!(!host.world.is_ticking(pos), "uncommitted {pos:?} must stay non-ticking");
            assert!(matches!(host.world.framed_probe(pos, Some(256)), FrameProbe::Unsendable));
        }
        assert_eq!(host.world.take_installed_ticks().len(), 16);
        assert_eq!(host.world.furnaces.len(), 16);

        // Second pass drains the remaining 2 chunks in FIFO order.
        let second = World::promote_ready(&mut host, IoBudget::unlimited(16));
        assert_eq!(
            second.iter().map(|rc| rc.pos).collect::<Vec<_>>(),
            vec![positions[16], positions[17]]
        );
        assert!(host.world.promoted_pending.is_empty());
        assert_eq!(host.world.take_installed_ticks().len(), 2);
        assert_eq!(host.world.furnaces.len(), 18);
    }

    #[test]
    fn forced_chunk_installed_as_ring_support_is_claimed_by_ticket_refresh() {
        use mc_world::chunk::HeightRange;
        let mut host = crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap();
        let pos = ChunkPos::new(199, 117);
        host.world.mark_halo(pos);
        let mut ready = Vec::new();
        host.world.install_resident(pos, Chunk::new(pos, HeightRange::OVERWORLD), true, None, None, &mut ready);
        assert!(!ready[0].promoted, "ring install does not promote");
        host.world.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
        assert!(!host.world.is_ticking(pos));
        // The FORCED ticket lands after the ring install (the multi-chunk
        // `/forceload add` race): ticket refresh must claim the chunk.
        host.world.force_loaded.insert(pos);
        host.world.refresh_tickets(std::iter::empty(), 4);
        assert!(!host.world.is_halo(pos), "forced chunk must not stay ring support");
        assert!(host.world.is_entity_ticking(pos));
        assert_eq!(host.world.chunk(pos).unwrap().status, ChunkStatus::Promoting);
        let promoted = World::promote_ready(&mut host, IoBudget::unlimited(4));
        assert_eq!(promoted.iter().map(|rc| rc.pos).collect::<Vec<_>>(), vec![pos]);
        assert!(host.world.is_ticking(pos) && host.world.entities_loaded(pos));
    }

    #[test]
    fn replay_induced_halo_upgrade_does_not_overtake_or_tick_before_commit() {
        use crate::access::{LevelAccess, PlayerProbe};
        use crate::game_event::SourceFlags;
        use crate::spawn::EntitySpawnRequest;
        use crate::update::EntityId;
        use mc_protocol::item::ItemStack;
        use mc_world::chunk::HeightRange;

        struct HookLevel {
            inner: crate::offline::OfflineLevel,
            trigger_upgrade: Option<ChunkPos>,
        }

        impl LevelAccess for HookLevel {
            fn world(&self) -> &World { self.inner.world() }
            fn world_mut(&mut self) -> &mut World { self.inner.world_mut() }
            fn behaviors(&self) -> &crate::blocks::BlockBehaviors { self.inner.behaviors() }
            fn world_ticks(&self) -> &crate::ticks::WorldTicks { self.inner.world_ticks() }
            fn world_ticks_mut(&mut self) -> &mut crate::ticks::WorldTicks { self.inner.world_ticks_mut() }
            fn get_block(&self, pos: BlockPos) -> BlockState { self.inner.get_block(pos) }
            fn dimension(&self) -> &mc_protocol::Identifier { self.inner.dimension() }
            fn dimension_name(&self) -> &str { self.inner.dimension_name() }
            fn min_y(&self) -> i32 { self.inner.min_y() }
            fn max_y(&self) -> i32 { self.inner.max_y() }
            fn neighbor_queue(&mut self) -> &mut crate::neighbor::NeighborQueue { self.inner.neighbor_queue() }
            fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
                if let Some(target) = self.trigger_upgrade.take() {
                    self.inner.world_mut().request_load(target);
                }
                self.inner.set_block(pos, state, flags)
            }
            fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool {
                self.inner.destroy_block(pos, drop, breaker)
            }
            fn broadcast_level_event_at(&mut self, event: i32, pos: BlockPos, data: i32) {
                self.inner.broadcast_level_event_at(event, pos, data);
            }
            fn broadcast_sound_at(&mut self, pos: BlockPos, sound: &'static str, volume: f32, pitch: f32) {
                self.inner.broadcast_sound_at(pos, sound, volume, pitch);
            }
            fn broadcast_sound_vec(&mut self, pos: mc_data::math::Vec3, sound: &'static str, volume: f32, pitch: f32) {
                self.inner.broadcast_sound_vec(pos, sound, volume, pitch);
            }
            fn spawn_item_entity_at(&mut self, pos: BlockPos, stack: ItemStack) {
                self.inner.spawn_item_entity_at(pos, stack);
            }
            fn drop_item_stack_at(&mut self, pos: BlockPos, stack: ItemStack) {
                self.inner.drop_item_stack_at(pos, stack);
            }
            fn push_spawn_request(&mut self, req: EntitySpawnRequest) {
                self.inner.push_spawn_request(req);
            }
            fn gamerule_int(&self, rule: &str) -> i64 { self.inner.gamerule_int(rule) }
            fn difficulty(&self) -> &str { self.inner.difficulty() }
            fn simulation_distance(&self) -> i32 { self.inner.simulation_distance() }
            fn any_player(&self, f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool {
                self.inner.any_player(f)
            }
            fn for_each_player_chunk(&self, f: &mut dyn FnMut(ChunkPos)) {
                self.inner.for_each_player_chunk(f);
            }
            fn game_event_source(&self, eid: EntityId) -> Option<SourceFlags> {
                self.inner.game_event_source(eid)
            }
            fn entity_eid_by_uuid(&self, uuid: uuid::Uuid) -> Option<EntityId> {
                self.inner.entity_eid_by_uuid(uuid)
            }
        }

        let mut hook = HookLevel {
            inner: crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap(),
            trigger_upgrade: None,
        };
        let fence = mc_data::block::Block::from_name("minecraft:oak_fence").unwrap().default_state();
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();

        let pos_a = ChunkPos::new(0, 0);
        let pos_b = ChunkPos::new(1, 0);
        let halo_h = ChunkPos::new(10, 10);

        // Install 3x3 around pos_a and pos_b (so both are replay-ready), with pos_a and pos_b
        // carrying a shape-changing mark (oak fence next to stone triggers set_block during replay).
        let mut ready = Vec::new();
        for cx in -1..=2 {
            for cz in -1..=1 {
                let cp = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                if cp == pos_a || cp == pos_b {
                    let fpos = BlockPos::new(cp.x * 16 + 4, 70, 4);
                    c.set_block(fpos, fence);
                    c.set_block(BlockPos::new(fpos.x + 1, 70, 4), stone);
                    c.mark_post_processing(fpos);
                }
                hook.inner.world.install_resident(cp, c, true, None, None, &mut ready);
            }
        }
        // Install Full halo chunk H that replay of pos_a will upgrade via request_load.
        hook.inner.world.mark_halo(halo_h);
        hook.inner.world.install_resident(halo_h, Chunk::new(halo_h, HeightRange::OVERWORLD), true, None, None, &mut ready);
        hook.trigger_upgrade = Some(halo_h);

        // Pass 1: pos_a replays, triggers request_load(halo_h); promote_ready must break before pos_b,
        // commit pos_a, and leave halo_h strictly non-ticking (`Promoting`) ahead of pos_b.
        let p1 = World::promote_ready(&mut hook, IoBudget::unlimited(8));
        assert_eq!(p1.iter().map(|rc| rc.pos).collect::<Vec<_>>(), vec![pos_a]);
        assert!(hook.inner.world.is_ticking(pos_a));
        assert_eq!(hook.inner.world.chunk(halo_h).unwrap().status, ChunkStatus::Promoting);
        assert!(!hook.inner.world.is_ticking(halo_h), "replay-queued upgrade must not tick before commit");
        assert_eq!(hook.inner.world.chunk(pos_b).unwrap().status, ChunkStatus::Decorated);

        // Pass 2: halo_h commits FIRST (FIFO), then pos_b replays and commits.
        let p2 = World::promote_ready(&mut hook, IoBudget::unlimited(8));
        assert_eq!(p2.iter().map(|rc| rc.pos).collect::<Vec<_>>(), vec![halo_h, pos_b]);
        assert!(hook.inner.world.is_ticking(halo_h));
        assert!(hook.inner.world.is_ticking(pos_b));
    }

    #[test]
    fn pregen_viewer_coalescing_and_single_cost_pregen_halo_budget() {
        use mc_world::chunk::HeightRange;
        let mut host = crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap();

        // (a) Stored disk hit after viewer upgrades an in-flight pregen_probe must install non-halo.
        let p_stored = ChunkPos::new(20, 0);
        assert!(host.world.pregen_probe(p_stored, true));
        assert!(host.world.pregen_probes.contains(&p_stored));
        host.world.request_load(p_stored);
        assert!(!host.world.pregen_probes.contains(&p_stored), "viewer load must clear pregen_probe");
        let ready_stored = host.world.on_io_resp(IoResp::Loaded {
            pos: p_stored,
            chunk: Some(Chunk::new(p_stored, HeightRange::OVERWORLD)),
            error: None,
            sky_top: None,
        });
        assert_eq!(ready_stored.len(), 1);
        assert!(ready_stored[0].promoted);
        assert!(host.world.is_ticking(p_stored));
        assert!(host.world.take_pregen_stored().is_empty());

        // (b) Generated miss after viewer upgrades an in-flight pregen_probe must NOT re-mark halo.
        let p_gen = ChunkPos::new(21, 0);
        assert!(host.world.pregen_probe(p_gen, true));
        host.world.request_load(p_gen);
        let ready_gen = host.world.on_gen_resp(crate::chunkgen::GenResp::Generated {
            chunk: Chunk::new(p_gen, HeightRange::OVERWORLD),
            entities: Vec::new(),
            spawn_biome: 0,
        });
        assert_eq!(ready_gen.len(), 1);
        assert!(!host.world.is_halo(p_gen), "viewer-upgraded generated chunk must not be re-marked halo");
        assert!(host.world.is_ticking(p_gen));

        // (c) pregen_probe on an already-resident Full halo chunk must keep it halo (no framing/ticking).
        let p_full_halo = ChunkPos::new(22, 0);
        host.world.mark_halo(p_full_halo);
        let mut r = Vec::new();
        host.world.install_resident(p_full_halo, Chunk::new(p_full_halo, HeightRange::OVERWORLD), true, None, None, &mut r);
        assert!(!host.world.pregen_probe(p_full_halo, true));
        assert!(host.world.is_halo(p_full_halo), "pregen_probe must not unmark a resident Full halo");
        assert!(!host.world.is_ticking(p_full_halo));
        assert!(host.world.promoted_pending.is_empty());

        // (d) B2: 2 pregen-only halo replays (1 cost each) + 1 normal replay (2 costs) = 4 costs total.
        // Budget of 4100ms with cost=1000ms affords 4 units (would fail if pregen halos charged 2x).
        let h1 = ChunkPos::new(30, 0);
        let h2 = ChunkPos::new(31, 0);
        let norm = ChunkPos::new(32, 0);
        for cx in 29..=33 {
            for cz in -1..=1 {
                let cp = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                if cp == h1 || cp == h2 || cp == norm {
                    c.mark_post_processing(BlockPos::new(cp.x * 16 + 1, 70, 1));
                }
                if cp == h1 || cp == h2 {
                    host.world.mark_halo(cp);
                    host.world.pregen_generated.insert(cp);
                }
                host.world.install_resident(cp, c, true, None, None, &mut r);
            }
        }
        let budget = IoBudget::new(4100.0, 4, std::time::Duration::from_millis(1000));
        let promoted = World::promote_ready(&mut host, budget);
        assert_eq!(promoted.iter().map(|rc| rc.pos).collect::<Vec<_>>(), vec![norm]);
        assert_eq!(host.world.chunk(h1).unwrap().status, ChunkStatus::Full);
        assert_eq!(host.world.chunk(h2).unwrap().status, ChunkStatus::Full);
        assert!(host.world.is_halo(h1) && host.world.is_halo(h2));
        assert!(host.world.is_ticking(norm));
    }

    #[test]
    fn worker_sky_top_and_skyless_dimension_match_reference_light_init() {
        use mc_world::chunk::HeightRange;
        let dir = std::env::temp_dir().join(format!("beichen_sky_top_parity_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let make_lit_chunk = |pos: ChunkPos, roof_y: i32| {
            let mut c = Chunk::new(pos, HeightRange::OVERWORLD);
            for x in 0..16 {
                for z in 0..16 {
                    c.set_block(BlockPos::new(pos.x * 16 + x, roof_y, pos.z * 16 + z), stone);
                }
            }
            c.light_correct = true;
            c
        };

        // Compare worker-provided sky_top vs None across a 3x3 neighborhood.
        let mut w_hint = World::open_at(dir.join("hint"), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let mut w_ref = World::open_at(dir.join("ref"), true, None, 1, HeightRange::OVERWORLD, true).unwrap();
        let mut r1 = Vec::new();
        let mut r2 = Vec::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                let cp = ChunkPos::new(dx, dz);
                let roof_y = 64 + (dx + dz + 2) * 16;
                let c = make_lit_chunk(cp, roof_y);
                let hint = mc_world::light::SkyLightSources::fill_from_new(&c).highest_lowest_source_y();
                w_hint.install_resident(cp, c.clone(), true, Some(hint), None, &mut r1);
                w_ref.install_resident(cp, c, true, None, None, &mut r2);
            }
        }
        for dz in -1..=1 {
            for dx in -1..=1 {
                let cp = ChunkPos::new(dx, dz);
                let ch = &w_hint.chunk(cp).unwrap().chunk;
                let cr = &w_ref.chunk(cp).unwrap().chunk;
                assert_eq!(ch.light.len(), cr.light.len());
                for i in 0..ch.light.len() {
                    let mut bh = Vec::new();
                    let mut br = Vec::new();
                    ch.light[i].sky.write_bytes(&mut bh);
                    cr.light[i].sky.write_bytes(&mut br);
                    assert_eq!(bh, br, "sky layer {i} diverged at {cp:?}");
                    assert_eq!(
                        std::mem::discriminant(&ch.light[i].sky),
                        std::mem::discriminant(&cr.light[i].sky),
                        "sky variant {i} diverged at {cp:?}"
                    );
                }
            }
        }

        // Skyless dimension (Nether): stale sky data is cleared and sky_top is ignored.
        let nether_range = crate::dimension::DimensionSpec::for_dimension("minecraft:the_nether").height_range();
        let mut w_nether = World::open_at(dir.join("nether"), true, None, 1, nether_range, false).unwrap();
        let cp = ChunkPos::new(0, 0);
        let mut nc = Chunk::new(cp, nether_range);
        nc.light[2].sky = mc_world::light::LightData::Filled(15);
        nc.light_correct = true;
        w_nether.install_resident(cp, nc, true, None, None, &mut r1);
        for (i, sec) in w_nether.chunk(cp).unwrap().chunk.light.iter().enumerate() {
            assert!(
                matches!(sec.sky, mc_world::light::LightData::Absent),
                "nether sky section {i} must be Absent"
            );
        }
        drop(w_hint);
        drop(w_ref);
        drop(w_nether);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_chunk_post_process_and_light_settle_match_across_budget_splits() {
        use mc_world::chunk::HeightRange;
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let fence = mc_data::block::Block::from_name("minecraft:oak_fence").unwrap().default_state();
        let water = mc_data::block::Block::from_name("minecraft:water").unwrap().default_state();
        let leaves = mc_data::block::Block::from_name("minecraft:oak_leaves").unwrap().default_state();
        let log = mc_data::block::Block::from_name("minecraft:oak_log").unwrap().default_state();

        let build = || {
            let mut host = crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap();
            let mut ready = Vec::new();
            for cx in -1..=2 {
                for cz in -1..=1 {
                    let cp = ChunkPos::new(cx, cz);
                    let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                    // Floor at y=69 so water spreads horizontally across the x=15|16 boundary.
                    for x in 0..16 {
                        for z in 0..16 {
                            c.set_block(BlockPos::new(cp.x * 16 + x, 69, cp.z * 16 + z), stone);
                        }
                    }
                    if cp == ChunkPos::new(0, 0) {
                        c.set_block(BlockPos::new(15, 70, 5), water);
                        c.mark_post_processing(BlockPos::new(15, 70, 5));
                        c.set_block(BlockPos::new(15, 72, 8), log);
                        c.set_block(BlockPos::new(15, 70, 10), fence);
                        c.mark_post_processing(BlockPos::new(15, 70, 10));
                        c.block_ticks.push(mc_world::chunk::SavedTick {
                            name: "minecraft:oak_leaves".to_string(),
                            pos: BlockPos::new(14, 72, 8),
                            delay: 3,
                            priority: 0,
                            extra: None,
                        });
                    } else if cp == ChunkPos::new(1, 0) {
                        c.set_block(BlockPos::new(16, 70, 10), stone);
                        c.set_block(BlockPos::new(16, 72, 8), leaves);
                        c.mark_post_processing(BlockPos::new(16, 72, 8));
                    }
                    host.world.install_resident(cp, c, false, None, None, &mut ready);
                }
            }
            host
        };

        // Single-pass promotion vs 1-per-tick budgeted promotion.
        let mut h_one = build();
        let mut h_split = build();

        let p_one = World::promote_ready(&mut h_one, IoBudget::unlimited(16));
        let _ = h_one.world.tick_light();

        let mut p_split = Vec::new();
        while !h_split.world.post_process_pending.is_empty() || !h_split.world.promoted_pending.is_empty() {
            p_split.extend(World::promote_ready(&mut h_split, IoBudget::unlimited(1)));
            let _ = h_split.world.tick_light();
        }

        assert_eq!(
            p_one.iter().map(|rc| rc.pos).collect::<Vec<_>>(),
            p_split.iter().map(|rc| rc.pos).collect::<Vec<_>>(),
            "promotion order must match across budget splits"
        );
        assert_eq!(h_one.world.take_installed_ticks().len(), h_split.world.take_installed_ticks().len());

        for cp in [ChunkPos::new(0, 0), ChunkPos::new(1, 0)] {
            for x in 0..16 {
                for z in 0..16 {
                    for y in 69..=74 {
                        let bp = BlockPos::new(cp.x * 16 + x, y, cp.z * 16 + z);
                        assert_eq!(h_one.world.block_state(bp), h_split.world.block_state(bp), "block mismatch at {bp:?}");
                    }
                }
            }
            let c1 = &h_one.world.chunk(cp).unwrap().chunk;
            let c2 = &h_split.world.chunk(cp).unwrap().chunk;
            for i in 0..c1.light.len() {
                let (mut s1, mut s2, mut b1, mut b2) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                c1.light[i].sky.write_bytes(&mut s1);
                c2.light[i].sky.write_bytes(&mut s2);
                c1.light[i].block.write_bytes(&mut b1);
                c2.light[i].block.write_bytes(&mut b2);
                assert_eq!(s1, s2, "sky light mismatch sec {i} at {cp:?}");
                assert_eq!(b1, b2, "block light mismatch sec {i} at {cp:?}");
            }
        }
    }
}

#[cfg(test)]
mod save_failure_redirty {
    use super::*;
    use mc_world::chunk::HeightRange;

    fn scratch(tag: &str) -> (World, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("beichen-savefail-{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, false).unwrap();
        (w, dir)
    }

    fn insert_clean(w: &mut World, pos: ChunkPos) {
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        chunk.set_block(BlockPos::new(pos.x * 16 + 1, 64, pos.z * 16 + 1), stone);
        chunk.set_dirty(false);
        w.chunks.insert(pos, LoadedChunk { chunk, unviewed_ticks: 10_000, status: ChunkStatus::Full, in_halo: false });
    }

    /// A failed save cleared its dirty flag at queue time: completion
    /// must re-dirty the resident chunk so the edits are retried, while
    /// an intentional quarantine refusal (a vetoed checkpoint batch)
    /// must not.
    #[test]
    fn failed_save_redirties_resident_chunk_but_quarantine_refusal_does_not() {
        let (mut w, dir) = scratch("redirty");
        let pos = ChunkPos::new(3, 3);
        insert_clean(&mut w, pos);
        w.note_save_queued(pos);
        assert!(w.save_in_flight(pos));
        w.on_io_resp(IoResp::Saved { pos, error: Some("write batch: malformed region header".into()) });
        assert!(!w.save_in_flight(pos), "completion clears the in-flight mark");
        assert!(w.chunk(pos).unwrap().chunk.is_dirty(), "failed save re-dirties its edits");

        w.chunk_mut(pos).unwrap().chunk.set_dirty(false);
        w.note_save_queued(pos);
        w.on_io_resp(IoResp::Saved {
            pos,
            error: Some(format!("checkpoint target {pos:?} is quarantined")),
        });
        assert!(!w.save_in_flight(pos));
        assert!(!w.chunk(pos).unwrap().chunk.is_dirty(), "quarantine veto must not re-dirty a stand-in");
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Eviction must not drop a chunk whose queued save has not landed:
    /// with the dirty flag already cleared it would otherwise leave as
    /// "clean" and a later failure would find nothing to re-dirty.
    #[test]
    fn eviction_waits_for_in_flight_save() {
        let (mut w, dir) = scratch("evict");
        let pos = ChunkPos::new(4, 4);
        insert_clean(&mut w, pos);
        w.note_save_queued(pos);
        let unloaded = w.tick(&FxHashSet::default(), &no_ticks());
        assert!(w.chunk(pos).is_some(), "chunk with a save in flight stays resident");
        assert!(!unloaded.iter().any(|u| u.pos == pos));

        w.on_io_resp(IoResp::Saved { pos, error: None });
        let unloaded = w.tick(&FxHashSet::default(), &no_ticks());
        assert!(w.chunk(pos).is_none(), "chunk evicts once its save lands");
        assert!(unloaded.iter().any(|u| u.pos == pos));
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod budgeted_eviction_tests {
    use super::*;
    use crate::chunkio::LoadPriority;
    use mc_world::chunk::HeightRange;
    use std::time::Duration;

    fn scratch(tag: &str) -> (World, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "beichen-evict-budget-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, false).unwrap();
        (w, dir)
    }

    #[test]
    fn mass_eviction_drains_2000_chunks_with_budget_and_clears_aux_structures() {
        let (mut w, dir) = scratch("mass2000");
        let total = 2_000usize;
        let dirty_count = 400usize;
        for i in 0..total {
            let pos = ChunkPos::new((i % 50) as i32, (i / 50) as i32);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            if i < dirty_count {
                chunk.set_dirty(true);
            }
            // Staggered ages so oldest-first ordering is exercised alongside ties.
            let age = 201 + (i % 17) as u32;
            w.chunks.insert(
                pos,
                LoadedChunk {
                    chunk,
                    unviewed_ticks: age,
                    status: ChunkStatus::Full,
                    in_halo: false,
                },
            );
            if i % 4 == 0 {
                w.promoted_pending.push_back(pos);
            }
            if i % 5 == 0 {
                w.frame_jobs.insert((pos, None), FrameSlot::default());
            }
            if i % 20 == 0 {
                let bp = BlockPos::new(pos.x * 16 + 1, 64, pos.z * 16 + 1);
                w.spawners.push((bp, crate::spawner::Spawner::default()));
            }
        }

        let viewed = FxHashSet::default();
        let mut evicted_total = 0usize;
        let mut ticks_used = 0usize;
        let max_per_tick = UNLOAD_DIRTY_CHUNKS_PER_TICK + UNLOAD_CLEAN_CHUNKS_PER_TICK;

        while !w.chunks.is_empty() {
            assert!(
                w.wants_housekeeping_with_grace(200),
                "wants_housekeeping_with_grace must stay true while expired chunks remain (tick {ticks_used}, left={})",
                w.chunks.len()
            );
            let unloaded = w.tick_with_unload_budget(
                &viewed,
                &no_ticks(),
                UNLOAD_DIRTY_CHUNKS_PER_TICK,
                UNLOAD_CLEAN_CHUNKS_PER_TICK,
                200,
                Some(UNLOAD_WALL_CLOCK_BUDGET),
            );
            assert!(!unloaded.is_empty(), "eviction must always make forward progress");
            assert!(
                unloaded.len() <= max_per_tick,
                "tick {ticks_used} exceeded count cap: {} > {max_per_tick}",
                unloaded.len()
            );
            evicted_total += unloaded.len();
            ticks_used += 1;
            assert!(ticks_used <= total, "mass eviction must terminate cleanly");
        }

        assert_eq!(evicted_total, total);
        assert!(w.chunks.is_empty());
        assert!(w.promoted_pending.is_empty(), "promoted_pending must be cleaned up");
        assert!(w.frame_jobs.is_empty(), "frame_jobs must be cleaned up");
        assert!(w.spawners.is_empty(), "live spawners in unloaded chunks must be evicted");
        assert!(
            !w.wants_housekeeping_with_grace(200),
            "wants_housekeeping_with_grace must return false once backlog drains"
        );
        let _ = w.io.flush_and_wait();
        assert_eq!(
            w.pending_chunk_saves(),
            0,
            "all dirty chunks must finish saving after flush"
        );
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_wall_clock_budget_evicts_one_per_tick_without_livelock_and_prioritizes_oldest() {
        let (mut w, dir) = scratch("zero_budget");
        let ages = [205u32, 240, 210, 300, 220];
        for (idx, &age) in ages.iter().enumerate() {
            let pos = ChunkPos::new(idx as i32, 0);
            w.chunks.insert(
                pos,
                LoadedChunk {
                    chunk: Chunk::new(pos, HeightRange::OVERWORLD),
                    unviewed_ticks: age,
                    status: ChunkStatus::Full,
                    in_halo: false,
                },
            );
        }
        let viewed = FxHashSet::default();
        let mut order = Vec::new();
        for _ in 0..ages.len() {
            assert!(w.wants_housekeeping_with_grace(200));
            let batch = w.tick_with_unload_budget(
                &viewed,
                &no_ticks(),
                UNLOAD_DIRTY_CHUNKS_PER_TICK,
                UNLOAD_CLEAN_CHUNKS_PER_TICK,
                200,
                Some(Duration::ZERO),
            );
            assert_eq!(batch.len(), 1, "zero wall-clock budget must evict exactly 1 chunk/tick");
            order.push(batch[0].pos.x);
        }
        assert!(w.chunks.is_empty());
        // Oldest first: 300 (x=3), 240 (x=1), 220 (x=4), 210 (x=2), 205 (x=0).
        assert_eq!(order, vec![3, 1, 4, 2, 0]);
        assert!(!w.wants_housekeeping_with_grace(200));
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_level_pregen_keeps_256_dirty_and_256_clean_unlimited_throughput() {
        let (mut w, dir) = scratch("fast_pregen_256");
        for i in 0..512i32 {
            let pos = ChunkPos::new(i, 0);
            let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
            if i < 256 {
                chunk.set_dirty(true);
            }
            w.chunks.insert(
                pos,
                LoadedChunk {
                    chunk,
                    unviewed_ticks: 41,
                    status: ChunkStatus::Full,
                    in_halo: false,
                },
            );
        }
        let dropped = w.tick_with_unload_limits(&FxHashSet::default(), &no_ticks(), 256, 256, 40);
        assert_eq!(
            dropped.len(),
            512,
            "fast_level empty-server pregen must unload full 256 dirty + 256 clean in one tick"
        );
        assert!(w.chunks.is_empty());
        let _ = w.io.flush_and_wait();
        assert_eq!(w.pending_chunk_saves(), 0);
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (a) POI non-blocking skip: when the front chunk in a priority tier does
    /// not have its POI resident yet, `next_io_resp_where` defers only that
    /// chunk and immediately returns ready chunks behind it in the same and
    /// lower tiers, incrementing `poi_held_skips`. After `restore_poi_deferred`,
    /// once its POI becomes resident it installs first.
    #[test]
    fn poi_unready_front_chunk_does_not_head_of_line_block_ready_installs() {
        use crate::chunkio::LoadPriority;
        let (mut w, dir) = scratch("poi_nonblocking_skip");
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(1, 0);
        let c = ChunkPos::new(2, 0);
        let d = ChunkPos::new(3, 0);
        for (pos, prio) in [
            (a, LoadPriority::High),
            (b, LoadPriority::High),
            (c, LoadPriority::High),
            (d, LoadPriority::Mid),
        ] {
            w.load_priority.insert(pos, prio);
            w.enqueue_io_resp(IoResp::Loaded { pos, chunk: None, error: None, sky_top: None });
        }
        assert_eq!(w.io_backlog_len(), 4);

        let mut budget = IoBudget::unlimited(16);
        let mut popped = Vec::new();
        while let Some(resp) = w.next_io_resp_where(&mut budget, |pos| pos != a) {
            let IoResp::Loaded { pos, .. } = resp else { panic!("expected Loaded") };
            popped.push(pos);
        }
        assert_eq!(popped, vec![b, c, d], "ready chunks behind unready front must install immediately");
        assert_eq!(w.chunk_pipeline_stats().poi_held_skips, 1);
        assert_eq!(w.io_backlog_len(), 1, "deferred chunk A remains queued");

        w.restore_poi_deferred();
        assert_eq!(w.front_loaded_pos(), Some(a), "deferred chunk A restores to front of its tier");

        let mut budget2 = IoBudget::unlimited(16);
        let next = w.next_io_resp_where(&mut budget2, |_| true);
        assert!(matches!(next, Some(IoResp::Loaded { pos, .. }) if pos == a));
        assert_eq!(w.io_backlog_len(), 0);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (b) O(1) event-driven `post_process_ready` promotion upon 9th neighbor
    /// install and priority-ordered promotion (no O(N) rescan over thousands of
    /// blocked chunks and no BTree coordinate starvation of high-coordinate players).
    #[test]
    fn event_driven_post_process_ready_promotes_on_9th_neighbor_in_priority_order() {
        use crate::chunkio::LoadPriority;
        let (mut w, dir) = scratch("event_driven_pp_ready");
        let mut ready = Vec::new();

        // Install 1,000 isolated Decorated chunks far apart: all blocked on missing 3×3 rings.
        for i in 0..1000i32 {
            let cp = ChunkPos::new(i * 4, -100);
            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
            c.mark_post_processing(BlockPos::new(cp.x * 16 + 1, 64, cp.z * 16 + 1));
            w.install_resident_prepared(cp, c, true, None, None, None, true, LoadPriority::Low, &mut ready);
        }
        assert_eq!(w.post_process_pending.len(), 1000);
        assert_eq!(w.post_process_ready_len(), 0);
        // Drain the one-time missing-ring pass for the 1,000 blocked chunks (tick 1).
        assert!(w.take_post_process_ready_up_to(16).is_empty());
        assert!(
            w.post_process_needs_ring.is_empty(),
            "missing rings are requested once and never rescanned on later ticks"
        );

        // Install a Low-priority 3×3-complete chunk at (0, 0) and a High-priority
        // target at high coordinates (500, 500) missing its 9th neighbor.
        let low_target = ChunkPos::new(0, 0);
        for dx in -1..=1 {
            for dz in -1..=1 {
                let cp = ChunkPos::new(low_target.x + dx, low_target.z + dz);
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                if cp == low_target {
                    c.mark_post_processing(BlockPos::new(cp.x * 16 + 1, 64, cp.z * 16 + 1));
                }
                w.install_resident_prepared(cp, c, true, None, None, None, true, LoadPriority::Low, &mut ready);
            }
        }
        assert_eq!(w.post_process_ready_len(), 1);

        let hi_target = ChunkPos::new(500, 500);
        let ninth = ChunkPos::new(501, 501);
        for dx in -1..=1 {
            for dz in -1..=1 {
                let cp = ChunkPos::new(hi_target.x + dx, hi_target.z + dz);
                if cp == ninth {
                    continue;
                }
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                if cp == hi_target {
                    c.mark_post_processing(BlockPos::new(cp.x * 16 + 1, 64, cp.z * 16 + 1));
                }
                w.install_resident_prepared(cp, c, true, None, None, None, true, LoadPriority::High, &mut ready);
            }
        }
        // Still waiting on 9th neighbor.
        assert_eq!(w.post_process_ready_len(), 1);

        // Installing the 9th neighbor immediately wakes `hi_target` into `post_process_ready`!
        w.install_resident_prepared(
            ninth,
            Chunk::new(ninth, HeightRange::OVERWORLD),
            true,
            None,
            None,
            None,
            true,
            LoadPriority::Mid,
            &mut ready,
        );
        assert_eq!(w.post_process_ready_len(), 2);

        // Popping must promote `hi_target` (High priority, high coordinates) BEFORE `low_target` (Low, (0,0)),
        // and must do so in O(1) without scanning the 1,000 blocked chunks.
        let t0 = std::time::Instant::now();
        let promoted = w.take_post_process_ready_up_to(2);
        let elapsed = t0.elapsed();
        assert_eq!(promoted, vec![hi_target, low_target], "High priority promotes before Low regardless of coords");
        assert!(
            elapsed < std::time::Duration::from_millis(5),
            "O(1) promotion with 1,000 blocked pending chunks took {:?}",
            elapsed
        );
        let stats = w.chunk_pipeline_stats();
        assert_eq!(stats.post_process_pending, 1000);
        assert_eq!(stats.post_process_ready, 0);
        assert_eq!(stats.promoted_pending, 2);
        assert!(stats.installs_total >= 1018);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "timing only"]
    fn chunk_pipeline_install_and_promote_timing() {
        use crate::chunkio::LoadPriority;
        let (mut w, dir) = scratch("pipeline_timing");
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let mut poi = crate::poi::PoiManager::new(&dir, HeightRange::OVERWORLD);
        // Pre-build 400 realistic pre-compacted, already-lit, POI-scanned chunks (20x20 grid).
        let n_side = 20i32;
        let mut chunks_and_scans = Vec::with_capacity((n_side * n_side) as usize);
        for cx in 0..n_side {
            for cz in 0..n_side {
                let cp = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                for y in 0..64 {
                    for x in 0..16 {
                        for z in 0..16 {
                            if y == 63 || (x == 0 && z == 0) {
                                c.set_block(BlockPos::new(cx * 16 + x, y, cz * 16 + z), stone);
                            }
                        }
                    }
                }
                c.light_correct = true;
                let sky_top = mc_world::light::SkyLightSources::fill_from_new(&c).highest_lowest_source_y();
                c.compact();
                let scan = crate::poi::scan_chunk_pois(&c);
                poi.request_chunk(cp);
                chunks_and_scans.push((cp, c, sky_top, scan));
            }
        }
        // Let POI prefetches settle (missing regions resolve cleanly).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while chunks_and_scans.iter().any(|(cp, ..)| !poi.is_resident(*cp))
            && std::time::Instant::now() < deadline
        {
            poi.poll_prefetched();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        // Measure 400 lit, pre-compacted, POI-scanned chunk installs.
        let mut ready = Vec::new();
        let t_install = std::time::Instant::now();
        for (cp, c, sky_top, scan) in chunks_and_scans {
            ready.clear();
            w.install_resident_prepared(
                cp,
                c,
                true,
                Some(sky_top),
                None,
                Some(scan),
                true,
                LoadPriority::High,
                &mut ready,
            );
            for rc in &ready {
                if let Some(s) = rc.poi_scan.as_ref() {
                    poi.apply_prescanned_consistency(rc.pos, s);
                }
            }
        }
        let install_dt = t_install.elapsed();

        // Measure O(1) promote_ready with 2,000 blocked pending chunks + 200 ready chunks.
        let mut host = crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").unwrap();
        let mut tmp_ready = Vec::new();
        for i in 0..2000i32 {
            let cp = ChunkPos::new(i * 4, -500);
            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
            c.mark_post_processing(BlockPos::new(cp.x * 16 + 1, 64, cp.z * 16 + 1));
            host.world.install_resident_prepared(cp, c, true, None, None, None, true, LoadPriority::Low, &mut tmp_ready);
        }
        // Drain one-time ring requests for the 2,000 blocked chunks.
        let _ = host.world.take_post_process_ready_up_to(16);

        // Install a 16x16 grid where the interior 14x14 (196 chunks) are ready Decorated chunks.
        for cx in 0..16i32 {
            for cz in 0..16i32 {
                let cp = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                if (1..15).contains(&cx) && (1..15).contains(&cz) {
                    c.mark_post_processing(BlockPos::new(cx * 16 + 2, 64, cz * 16 + 2));
                }
                host.world.install_resident_prepared(cp, c, true, None, None, None, true, LoadPriority::High, &mut tmp_ready);
            }
        }
        assert_eq!(host.world.post_process_ready_len(), 196);
        let t_promote = std::time::Instant::now();
        let promoted = World::promote_ready(&mut host, IoBudget::unlimited(256));
        let promote_dt = t_promote.elapsed();
        assert_eq!(promoted.len(), 196);

        println!(
            "lit_install_400: total={:?} mean={:.2}µs/chunk | promote_196_with_2000_blocked: total={:?} mean={:.2}µs/chunk",
            install_dt,
            install_dt.as_secs_f64() * 1e6 / 400.0,
            promote_dt,
            promote_dt.as_secs_f64() * 1e6 / 196.0,
        );
        drop(poi);
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn framed_routes_to_pass_while_entity_pending_and_entities_backlog_bounded() {
        let (mut w, dir) = scratch("framed_ent_backlog");
        let cp = ChunkPos::new(3, 4);
        w.entity_chunks.insert(cp, EntityChunkState::Pending);

        // Framed response for a chunk with Pending entity load must go straight to `io_pass`.
        w.enqueue_io_resp(IoResp::Framed {
            pos: cp,
            generation: 1,
            threshold: None,
            framed: bytes::Bytes::from_static(&[1, 2, 3]),
        });
        assert_eq!(w.io_pass.len(), 1, "Framed must bypass Pending entity state into io_pass");
        assert_eq!(w.io_entities_backlog.len(), 0);

        // Enqueue 600 EntitiesLoaded responses: a paced tick drains at most MAX_ENTITY_LOADS_PER_TICK (256).
        for x in 0..600i32 {
            w.enqueue_io_resp(IoResp::EntitiesLoaded {
                pos: ChunkPos::new(x, 10),
                entities: None,
                error: None,
            });
        }
        assert_eq!(w.io_entities_backlog.len(), 600);
        let mut paced = IoBudget::new(1000.0, 16, std::time::Duration::from_micros(1));
        w.begin_io_tick();
        let mut framed_seen = 0usize;
        let mut entities_seen = 0usize;
        while let Some(r) = w.next_io_resp(&mut paced) {
            match r {
                IoResp::Framed { .. } => framed_seen += 1,
                IoResp::EntitiesLoaded { .. } => entities_seen += 1,
                _ => {}
            }
        }
        assert_eq!(framed_seen, 1, "Framed drained immediately");
        assert_eq!(entities_seen, MAX_ENTITY_LOADS_PER_TICK, "paced tick caps entity loads at 256");
        assert_eq!(w.io_entities_backlog.len(), 600 - MAX_ENTITY_LOADS_PER_TICK);

        // Zero-cost / shutdown unlimited budget drains all remaining entity loads in one pass.
        let mut unlim = IoBudget::unlimited(0);
        let mut rest = 0usize;
        while let Some(r) = w.next_io_resp(&mut unlim) {
            if matches!(r, IoResp::EntitiesLoaded { .. }) {
                rest += 1;
            }
        }
        assert_eq!(rest, 600 - MAX_ENTITY_LOADS_PER_TICK);
        assert_eq!(w.io_entities_backlog.len(), 0);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inline_failsafe_frames_capped_per_tick_and_reset_on_begin_io_tick() {
        let (mut w, dir) = scratch("inline_frame_cap");
        let mut ready = Vec::new();
        for x in 0..10i32 {
            let cp = ChunkPos::new(x, 0);
            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
            c.light_correct = true;
            w.install_resident_prepared(cp, c, false, None, None, None, true, LoadPriority::High, &mut ready);
            // Simulate a stalled background frame job past FRAME_FAILSAFE_MISSES.
            w.frame_jobs.insert(
                (cp, None),
                FrameSlot { job: Some(1), misses: FRAME_FAILSAFE_MISSES, miss_epoch: 0, wanted: true },
            );
        }
        w.begin_io_tick();
        let mut built = 0usize;
        for x in 0..10i32 {
            if matches!(w.framed_probe_with_priority(ChunkPos::new(x, 0), None, true), FrameProbe::Ready(_)) {
                built += 1;
            }
        }
        assert_eq!(built, MAX_INLINE_FRAMES_PER_TICK as usize, "at most MAX_INLINE_FRAMES_PER_TICK inline frames per tick");

        // Next tick resets the counter and builds the next batch.
        w.begin_io_tick();
        let mut built2 = 0usize;
        for x in 0..10i32 {
            let cp = ChunkPos::new(x, 0);
            let cache_gen = w.chunks.get(&cp).map(|lc| lc.chunk.cache_generation()).unwrap_or(0);
            if w.framed_cache.get(cp, None, cache_gen).is_none()
                && matches!(w.framed_probe_with_priority(cp, None, true), FrameProbe::Ready(_))
            {
                built2 += 1;
            }
        }
        assert_eq!(built2, MAX_INLINE_FRAMES_PER_TICK as usize);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_save_dirty_persists_blocks_light_and_ticks() {
        let (mut w, dir) = scratch("par_save_dirty");
        let mut ticks = WorldTicks::new();
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap();
        let mut ready = Vec::new();
        for i in 0..32i32 {
            let cp = ChunkPos::new(i, 0);
            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
            c.set_block(BlockPos::new(i * 16 + 2, 64, 3), stone.default_state());
            c.light_correct = true;
            c.set_dirty(true);
            w.install_resident_prepared(cp, c, false, None, None, None, true, LoadPriority::High, &mut ready);
            ticks.schedule_block(BlockPos::new(i * 16 + 2, 64, 3), stone, 5, 0, true);
        }
        w.save_dirty(&ticks);
        // Live chunks must remain clean and must not retain duplicated saved ticks.
        for i in 0..32i32 {
            let lc = w.chunks.get(&ChunkPos::new(i, 0)).unwrap();
            assert!(!lc.chunk.is_dirty());
            assert!(lc.chunk.block_ticks.is_empty());
        }
        drop(w);

        // Reopen from disk and verify every chunk landed with its block and scheduled tick.
        let mut store = mc_world::anvil::ChunkStore::open(&dir, HeightRange::OVERWORLD).unwrap();
        for i in 0..32i32 {
            let cp = ChunkPos::new(i, 0);
            let c = store.load(cp).unwrap().expect("chunk persisted");
            assert_eq!(c.get_block(BlockPos::new(i * 16 + 2, 64, 3)).block().name(), "minecraft:stone");
            assert_eq!(c.block_ticks.len(), 1);
            assert_eq!(c.block_ticks[0].delay, 5);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WSL2 before/after micro-benchmark (b): `save_dirty` on 2,048 dirty chunks across 32
    /// regions while 64 additional read-only regions are open in `RegionCache`.
    /// Compares sequential `queue_dirty + flush_and_wait` vs parallel rayon `save_dirty`
    /// (`IoReq::SaveCompressed` + dirty-only `Flush`).
    #[test]
    #[ignore = "timing only"]
    fn bench_save_dirty_2048_chunks_with_readonly_regions() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-bench-save-dirty-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let dirt = mc_data::block::Block::from_name("minecraft:dirt").unwrap().default_state();
        let grass = mc_data::block::Block::from_name("minecraft:grass_block").unwrap().default_state();

        let make_chunk = |cp: ChunkPos| {
            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
            for y in 0..64 {
                let st = if y < 58 { stone } else if y < 63 { dirt } else { grass };
                for z in 0..16 {
                    for x in 0..16 {
                        c.set_block(BlockPos::new(cp.x * 16 + x, y, cp.z * 16 + z), st);
                    }
                }
            }
            c.light_correct = true;
            c.set_dirty(true);
            c
        };

        let mut w = World::open_at(dir.clone(), false, None, 4, HeightRange::OVERWORLD, false).unwrap();
        let ticks = WorldTicks::new();
        let mut ready = Vec::new();
        // Seed 64 read-only regions (1 chunk per region at rx=100..164) and flush them once,
        // then load them so their handles are open in RegionCache.
        for rx in 100..164i32 {
            let cp = ChunkPos::new(rx * 32, 0);
            w.io.save_owned(cp, Box::new(make_chunk(cp)));
        }
        let _ = w.io.flush_and_wait();
        for rx in 100..164i32 {
            w.io.load(ChunkPos::new(rx * 32, 0), false);
        }
        let mut ro_loaded = 0usize;
        while ro_loaded < 64 {
            for r in w.io.drain() {
                if matches!(r, IoResp::Loaded { .. }) {
                    ro_loaded += 1;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        // Install 2,048 dirty chunks spread across 32 regions (8x4 regions, 8x8 chunks each).
        for rx in 0..8i32 {
            for rz in 0..4i32 {
                for lx in 0..8i32 {
                    for lz in 0..8i32 {
                        let cp = ChunkPos::new(rx * 32 + lx, rz * 32 + lz);
                        w.install_resident_prepared(cp, make_chunk(cp), false, None, None, None, true, LoadPriority::High, &mut ready);
                    }
                }
            }
        }

        // Baseline: sequential `queue_dirty` + `flush_and_wait` (legacy single-threaded clone + worker encode).
        let t_seq = std::time::Instant::now();
        w.queue_dirty(&ticks);
        let _ = w.io.flush_and_wait();
        let dt_seq = t_seq.elapsed();

        // Re-dirty all 2,048 chunks and run optimized parallel `save_dirty` (`SaveCompressed` + dirty-only `Flush`).
        for lc in w.chunks.values_mut() {
            lc.chunk.set_dirty(true);
        }
        let t_par = std::time::Instant::now();
        w.save_dirty(&ticks);
        let dt_par = t_par.elapsed();

        println!(
            "save_dirty_2048 (64 open RO regions): legacy_seq={:.1}ms  parallel_save_dirty={:.1}ms  speedup={:.2}x",
            dt_seq.as_secs_f64() * 1e3,
            dt_par.as_secs_f64() * 1e3,
            dt_seq.as_secs_f64() / dt_par.as_secs_f64(),
        );
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WSL2 before/after micro-benchmark (c): `housekeeping_tick` worst-tick timing on 40,000
    /// resident chunks + 100 disjoint players (`vd=10`, `sd=8`).
    #[test]
    #[ignore = "timing only"]
    fn bench_housekeeping_40k_chunks_100_players() {
        let (mut w, dir) = scratch("bench_hk_40k");
        let ticks = WorldTicks::new();
        let mut viewed = FxHashSet::default();
        let mut players: Vec<ChunkPos> = Vec::with_capacity(100);
        // 100 disjoint players spaced 30 chunks apart, each viewing 21x21 = 441 chunks (~40,000 total).
        for px in 0..10i32 {
            for pz in 0..10i32 {
                let center = ChunkPos::new(px * 30, pz * 30);
                players.push(center);
                for dx in -10..=10 {
                    for dz in -10..=10 {
                        let cp = ChunkPos::new(center.x + dx, center.z + dz);
                        viewed.insert(cp);
                        if w.chunks.len() < 40_000 {
                            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
                            c.light_correct = true;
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
                }
            }
        }
        w.refresh_tickets(players.iter().copied(), 8);
        assert_eq!(w.chunks.len(), 40_000);

        // Measure 1) quiet-tick `tick_fast` (with bounded cold sweep + cooldown)
        let mut max_fast = std::time::Duration::ZERO;
        let mut sum_fast = std::time::Duration::ZERO;
        for _ in 0..20 {
            let t = std::time::Instant::now();
            w.tick_fast(&ticks);
            let dt = t.elapsed();
            max_fast = max_fast.max(dt);
            sum_fast += dt;
        }

        // Measure 2) full `tick_with_unload_budget` (200-tick grace expired on 4,000 chunks -> eviction wave)
        for (i, (_, lc)) in w.chunks.iter_mut().enumerate() {
            if i < 4000 {
                lc.unviewed_ticks = 205;
            }
        }
        let mut unviewed_subset = viewed.clone();
        for cp in w.chunks.keys().take(4000).copied().collect::<Vec<_>>() {
            unviewed_subset.remove(&cp);
        }
        let mut max_evict = std::time::Duration::ZERO;
        let mut sum_evict = std::time::Duration::ZERO;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            let _ = w.tick_with_unload_budget(
                &unviewed_subset,
                &ticks,
                UNLOAD_DIRTY_CHUNKS_PER_TICK,
                UNLOAD_CLEAN_CHUNKS_PER_TICK,
                200,
                Some(UNLOAD_WALL_CLOCK_BUDGET),
            );
            let dt = t.elapsed();
            max_evict = max_evict.max(dt);
            sum_evict += dt;
        }

        // Measure 3) old unbounded `sweep_cold_chunks(16)` vs bounded `sweep_cold_chunks_bounded(16, 256)`
        let t_old_cold = std::time::Instant::now();
        let _ = w.sweep_cold_chunks(16);
        let dt_old_cold = t_old_cold.elapsed();

        w.cold_sweep_cooldown = 0;
        let t_new_cold = std::time::Instant::now();
        let _ = w.sweep_cold_chunks_bounded(16, 256);
        let dt_new_cold = t_new_cold.elapsed();

        println!(
            "housekeeping_40k (100p): tick_fast mean={:.2}ms max={:.2}ms | evict_budget mean={:.2}ms max={:.2}ms | cold_sweep_all={:.2}ms vs bounded_256={:.3}ms",
            sum_fast.as_secs_f64() * 1e3 / 20.0,
            max_fast.as_secs_f64() * 1e3,
            sum_evict.as_secs_f64() * 1e3 / 10.0,
            max_evict.as_secs_f64() * 1e3,
            dt_old_cold.as_secs_f64() * 1e3,
            dt_new_cold.as_secs_f64() * 1e3,
        );
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
