//! Live chunk generation pool (W9): dedicated generator threads fed by the
//! chunk IO miss path.
//!
//! `crates/worldgen`'s [`mc_worldgen::chunkgen`] owns the algorithm (the
//! `ChunkStatus` pyramid, the proto-chunk cache, one driver per thread); this
//! module owns the platform half:
//!
//! - the thread pool + request/response channels (mirrors [`crate::chunkio`]'s
//!   shape so the tick thread never blocks on generation),
//! - the `ProtoChunk` → `mc_world::Chunk` conversion (the worldgen crate has
//!   no dependency on the chunk model),
//! - the structure-entity payload the tick thread instantiates
//!   (`PersistentEntitySectionManager.processPendingLoads`).
//!
//! Generation is enabled by the profile (`[world] source = "generate"`); with
//! `source = "region"` the pool does not exist and missing region data stays
//! the empty-chunk fallback.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::heightmap::HEIGHTMAP_KINDS;
use mc_world::light::{LevelLightEngine, LightWorld};
use mc_world::section::Section;
use mc_world::{Chunk, ContainerKind, HeightmapKind, PalettedContainer, SkyLightSources};
use mc_worldgen::chunkgen::{GenCache, GenDriver};
use mc_worldgen::chunkgen::cache::{MAINTAIN_BUDGET, MAINTAIN_PERIOD, PREGEN_MAINTAIN_PERIOD};
use mc_worldgen::feature::region::FeatureChunk;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

/// One horizontal block stratum of a `minecraft:flat` world
/// (`FlatLayerInfo` in vanilla `FlatLevelGeneratorSettings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatLayer {
    pub block: String,
    pub height: u32,
}

/// Parsed `minecraft:flat` superflat generator configuration (`FlatLevelGeneratorSettings`).
///
/// Defaults to vanilla's classic flat preset: 1 layer of `minecraft:bedrock`,
/// 2 layers of `minecraft:dirt`, and 1 layer of `minecraft:grass_block` starting
/// at `level_min_y` (`-64`), with uniform biome `minecraft:plains`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatGeneratorConfig {
    pub biome: String,
    pub layers: Vec<FlatLayer>,
}

impl FlatGeneratorConfig {
    /// Vanilla's classic flat preset (`FlatLevelGeneratorSettings.getDefault`).
    pub fn classic_default() -> Self {
        Self {
            biome: "minecraft:plains".into(),
            layers: vec![
                FlatLayer {
                    block: "minecraft:bedrock".into(),
                    height: 1,
                },
                FlatLayer {
                    block: "minecraft:dirt".into(),
                    height: 2,
                },
                FlatLayer {
                    block: "minecraft:grass_block".into(),
                    height: 1,
                },
            ],
        }
    }

    /// Parse vanilla's `server.properties` `generator-settings` JSON for a flat world.
    /// An empty string or `{}` selects [`Self::classic_default`].
    pub fn from_generator_settings(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "{}" {
            return Self::classic_default();
        }
        let val: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    "generator-settings is not valid JSON ({e}); using classic flat preset"
                );
                return Self::classic_default();
            }
        };
        let Some(obj) = val.as_object() else {
            tracing::warn!(
                "generator-settings must be a JSON object; using classic flat preset"
            );
            return Self::classic_default();
        };
        let normalize_id = |s: &str| {
            let s = s.trim();
            if s.contains(':') {
                s.to_string()
            } else {
                format!("minecraft:{s}")
            }
        };
        let biome = obj
            .get("biome")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(normalize_id)
            .unwrap_or_else(|| "minecraft:plains".into());
        let layers = match obj.get("layers").and_then(|v| v.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(|entry| {
                    let e = entry.as_object()?;
                    let block = e.get("block")?.as_str()?.trim();
                    let height = e.get("height")?.as_u64()? as u32;
                    if block.is_empty() || height == 0 {
                        return None;
                    }
                    Some(FlatLayer {
                        block: normalize_id(block),
                        height,
                    })
                })
                .collect(),
            None => Self::classic_default().layers,
        };
        Self { biome, layers }
    }

    fn resolve(&self, level_min_y: i32, level_height: i32) -> ResolvedFlat {
        let range = mc_world::chunk::HeightRange {
            min_y: level_min_y,
            height: level_height.max(16) as usize,
        };
        let mut column = vec![BlockState::AIR; range.height];
        let mut cursor = 0usize;
        for layer in &self.layers {
            if cursor >= range.height {
                break;
            }
            let state = mc_data::block::Block::from_name(&layer.block)
                .map(|b| b.default_state())
                .unwrap_or_else(|| {
                    tracing::warn!(
                        "flat worldgen: unknown block {:?}, substituting minecraft:air",
                        layer.block
                    );
                    BlockState::AIR
                });
            let take = (layer.height as usize).min(range.height - cursor);
            for slot in &mut column[cursor..cursor + take] {
                *slot = state;
            }
            cursor += take;
        }
        let biome_id = mc_data::synced::biome_id(&self.biome)
            .or_else(|| mc_data::synced::biome_id("minecraft:plains"))
            .unwrap_or(0);
        let section_count = range.section_count();
        let mut sections = Vec::with_capacity(section_count);
        for s in 0..section_count {
            let base = s * 16;
            let slice = &column[base..base + 16];
            let first = slice[0].0;
            let uniform = slice.iter().all(|st| st.0 == first);
            if uniform {
                if first == 0 && biome_id == 0 {
                    sections.push(None);
                } else {
                    sections.push(Some(Section::intern_uniform(first, biome_id)));
                }
            } else {
                let mut states = [0u16; 4096];
                for (ly, st) in slice.iter().enumerate() {
                    let id = st.0;
                    let start = ly << 8;
                    states[start..start + 256].fill(id);
                }
                let blocks = PalettedContainer::from_yzx_slice(ContainerKind::Blocks, 0, &states);
                let biomes = PalettedContainer::new(ContainerKind::Biomes, biome_id);
                sections.push(Some(Section::new(blocks, biomes).into_shared_arc()));
            }
        }
        let bits_per_entry = mc_world::Heightmap::height_bits(range.height);
        let mut heightmap_raw = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for (idx, &kind) in HEIGHTMAP_KINDS.iter().enumerate() {
            let first_avail_rel = column
                .iter()
                .rposition(|&st| kind.counts_block(st))
                .map(|top| (top + 1) as u32)
                .unwrap_or(0);
            let mut bits = mc_world::bits::BitStorage::new(bits_per_entry, 256);
            for col in 0..256 {
                bits.set(col, first_avail_rel);
            }
            heightmap_raw[idx] = bits.raw().iter().map(|&v| v as i64).collect();
        }
        let spawn_height = column
            .iter()
            .rposition(|st| !st.is_air())
            .map(|top| level_min_y + top as i32 + 1)
            .unwrap_or_else(|| level_min_y.max(0));
        ResolvedFlat {
            range,
            biome_id,
            sections,
            heightmap_raw,
            spawn_height,
        }
    }
}

struct ResolvedFlat {
    range: mc_world::chunk::HeightRange,
    biome_id: u16,
    sections: Vec<Option<Arc<Section>>>,
    heightmap_raw: [Vec<i64>; 4],
    spawn_height: i32,
}

fn generate_flat_chunk(pos: ChunkPos, flat: &ResolvedFlat) -> (Chunk, u16) {
    let mut chunk = Chunk::new(pos, flat.range);
    chunk.sections = flat.sections.clone();
    for (idx, &kind) in HEIGHTMAP_KINDS.iter().enumerate() {
        chunk.set_heightmap_raw(kind, &flat.heightmap_raw[idx]);
    }
    chunk.sky_sources = SkyLightSources::fill_from_new(&chunk);
    chunk.set_dirty(true);
    (chunk, flat.biome_id)
}

/// `[world]` generation settings from the profile.
#[derive(Clone)]
pub struct GenerateSpec {
    pub seed: i64,
    /// `[world] gen_threads` (`max(1, cores / 2)` by default; explicit 0 uses all available cores).
    pub threads: usize,
    /// The biome preset (`"overworld"`, `"nether"`, `"end"`).
    pub preset: &'static str,
    /// The level's `LevelHeightAccessor` (`DimensionType.min_y`): overworld
    /// -64, nether/end 0. The proto chunks' section/biome/heightmap arrays
    /// follow it, while the noise fill keeps the noise settings' band.
    pub level_min_y: i32,
    /// `DimensionType.height` — 384 overworld, 256 nether/end.
    pub level_height: i32,
    /// The runtime worldgen data (W11): `Some` when the world has datapack
    /// terrain packs, `None` for the embedded vanilla path.
    pub data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    /// How decoration passes are ordered (`GenCache::deco_order`): the live
    /// server's `ClaimOrWait`, or the export's reproducible
    /// `PhaseOrdered { bounds }` (`beichen-pregen`).
    pub deco_order: mc_worldgen::chunkgen::DecoOrder,
    /// The world's old chunks (`old_chunks::open_for_generation`): new chunks blend with them. `None` for a world
    /// with no old storage (a fresh world, or a plugin-created dimension).
    pub old_chunks: Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    /// Packed proto chunks allowed in memory before the least recently used ones spill to disk
    /// (`[world] gen_cache_budget_mb`, [`DEFAULT_CACHE_BUDGET_MB`] by default).
    pub cache_budget_bytes: u64,
    /// Directory of the spill file: the world directory. `None` uses the OS temp dir.
    pub spill_dir: Option<std::path::PathBuf>,
    /// `Some` for `level-type=minecraft:flat` superflat generation instead of noise terrain.
    pub flat: Option<FlatGeneratorConfig>,
    /// Worldgen profile (`Vanilla` default vs `Turbo` experimental) + decoupled private `seed_salt`.
    pub worldgen_config: mc_worldgen::WorldgenConfig,
}

impl GenerateSpec {
    /// The overworld generator spec every overworld world is built with: the `overworld` preset over the level's
    /// height band (`dimension_type/overworld`: min_y `MIN_Y` -64, height `WORLD_HEIGHT` 384). The live server
    /// (`server.rs`) and the `beichen-pregen` export (`pregen::export_generate_spec`) both build it here; they
    /// differ only in `deco_order`.
    pub fn overworld(
        seed: i64,
        threads: usize,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
        old_chunks: Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
        deco_order: mc_worldgen::chunkgen::DecoOrder,
        cache_budget_bytes: u64,
        spill_dir: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            old_chunks,
            seed,
            threads,
            preset: "overworld",
            level_min_y: mc_world::chunk::MIN_Y,
            level_height: mc_world::WORLD_HEIGHT as i32,
            data,
            deco_order,
            cache_budget_bytes,
            spill_dir,
            flat: None,
            worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
        }
    }

    /// Attach an optional superflat preset (`level-type=minecraft:flat`).
    pub fn with_flat(mut self, flat: Option<FlatGeneratorConfig>) -> Self {
        self.flat = flat;
        self
    }

    /// Override the worldgen profile (`Vanilla` vs `Turbo`) and/or decoupled private `seed_salt`.
    pub fn with_worldgen_config(mut self, worldgen_config: mc_worldgen::WorldgenConfig) -> Self {
        self.worldgen_config = worldgen_config;
        self
    }

    /// The profile default: half the machine's cores, at least one.
    pub fn default_threads() -> usize {
        std::thread::available_parallelism()
            .map(|n| (n.get() / 2).max(1))
            .unwrap_or(1)
    }

    /// Explicit zero selects every core available to this process. Keep the
    /// occupied server's existing half-core default when the setting is absent.
    pub fn resolve_threads(configured: usize) -> usize {
        if configured == 0 {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        } else {
            configured
        }
    }
}

/// `[world] gen_cache_budget_mb` default: 32 MiB of packed proto chunks in memory during
/// live play (`EM1`). Bulk `/pregen` and offline `beichen-pregen` expand this automatically to
/// [`PREGEN_CACHE_BUDGET_MB`] (256 MiB) via [`ChunkGenerator::set_pregen_mode`].
pub const DEFAULT_CACHE_BUDGET_MB: u64 = 32;

/// Expanded packed-core budget used during active bulk pregeneration (`EM1`).
pub const PREGEN_CACHE_BUDGET_MB: u64 = 256;

/// The runtime pieces a datapack world shares between worldgen and the
/// client registry sync (W11).
pub struct DatapackRuntime {
    /// The overlaid registry set — also the source for the configuration
    /// phase's registry data (`NetShared::set_worldgen`).
    pub set: Arc<mc_data::registry_set::RegistrySet>,
    /// The worldgen data built over it.
    pub data: Arc<mc_worldgen::worldgen_data::WorldgenData>,
}

/// Build the runtime worldgen data for a world's datapack directories
/// (W11). `None` when the list is empty (the embedded vanilla path).
///
/// Side effect: installs the overlaid biome registry order into `mc-world`
/// (W3) so the chunk biome containers, the NBT biome palettes and the
/// client-facing biome ids all use the pack's registry order. Must run
/// before any chunk is built (one world per process).
pub fn load_datapacks(packs: &[std::path::PathBuf]) -> Result<Option<DatapackRuntime>, String> {
    if packs.is_empty() {
        return Ok(None);
    }
    let stack = mc_data::pack::PackStack::open_strict(packs)?;
    load_datapacks_from_stack(&stack)
}

/// Build the runtime worldgen data from an already-opened [`mc_data::pack::PackStack`].
pub fn load_datapacks_from_stack(
    stack: &mc_data::pack::PackStack,
) -> Result<Option<DatapackRuntime>, String> {
    if stack.is_empty() {
        return Ok(None);
    }
    let set = Arc::new(mc_data::registry_set::RegistrySet::load_from_stack(
        stack,
        mc_worldgen::worldgen_data::embedded_layer,
    )?);
    mc_world::install_biome_names(set.biome_names().to_vec());
    let data = Arc::new(mc_worldgen::worldgen_data::WorldgenData::from_set(set.clone())?);
    Ok(Some(DatapackRuntime { set, data }))
}

/// Completion barrier for an offline batch pregen wave (`PrepareCarvers` / `DecoratePass`).
pub struct BatchLatch {
    remaining: std::sync::atomic::AtomicUsize,
    done: std::sync::Mutex<bool>,
    cond: std::sync::Condvar,
}

impl BatchLatch {
    pub fn new(count: usize) -> Arc<Self> {
        Arc::new(Self {
            remaining: std::sync::atomic::AtomicUsize::new(count),
            done: std::sync::Mutex::new(count == 0),
            cond: std::sync::Condvar::new(),
        })
    }

    fn complete_one(&self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
            self.cond.notify_all();
        }
    }

    /// Returns `true` if every item in this batch has completed without blocking.
    #[inline]
    pub fn is_done(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 0
    }

    /// Block until every item in this batch has completed (or been cancelled).
    pub fn wait(&self) {
        if self.remaining.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = self.cond.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct LatchGuard(Arc<BatchLatch>);

impl Drop for LatchGuard {
    fn drop(&mut self) {
        self.0.complete_one();
    }
}

/// Static dependency-counter DAG for barrier-free `PhaseOrdered` decoration in
/// offline `beichen-pregen`. Edges strictly follow `deco_phase(u) < deco_phase(v)`
/// within `DECO_CONFLICT_RADIUS`, guaranteeing deadlock-free, 100% bit-exact
/// phase ordering without any inter-wave synchronization barriers.
pub struct DecoDag {
    positions: Vec<ChunkPos>,
    in_degree: Vec<std::sync::atomic::AtomicU32>,
    dependents: Vec<Vec<usize>>,
    dispatch: Arc<PregenDispatch>,
    latch: Arc<BatchLatch>,
}

/// One unit of work for a generator thread.
pub enum GenReq {
    Generate(ChunkPos),
    /// Offline batch pregen helper: drive `pos` through `ChunkStatus::Carvers` across all workers.
    PrepareCarvers(ChunkPos, Arc<BatchLatch>),
    /// Offline batch pregen helper: run one decoration pass (`GenDriver::decorate_only`) in a phase wave.
    DecoratePass(ChunkPos, Arc<BatchLatch>),
    /// Offline batch pregen helper: run one decoration node in a barrier-free dependency DAG.
    DecorateDagNode(usize, Arc<DecoDag>),
    Stop,
}

/// Work results handed back to the tick thread.
pub enum GenResp {
    Generated {
        chunk: Chunk,
        entities: Vec<mc_nbt::Compound>,
        spawn_biome: u16,
    },
    Failed { pos: ChunkPos, error: String },
}

struct WorkerPoolState {
    started: bool,
    stopped: bool,
    handles: Vec<std::thread::JoinHandle<()>>,
}

/// Snapshot of the generator scheduler's counters ([`ChunkGenerator::scheduler_stats`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GenSchedulerStats {
    /// Individual queued jobs removed by [`ChunkGenerator::cancel_queued`] since spawn.
    pub cancelled: u64,
    /// Claim attempts that found queued pregen work but no chunk clearing
    /// [`PREGEN_GUARD_CHUNKS`] from every active chunk (guard-band waits).
    pub guard_waits: u64,
    /// Urgent jobs currently queued.
    pub urgent_queued: usize,
    /// Pregen jobs currently queued.
    pub pregen_queued: usize,
    /// Pregen chunks currently claimed by a worker.
    pub pregen_active: usize,
}

/// The generator pool handle.
pub struct ChunkGenerator {
    /// Unified urgent + pregeneration work dispatcher (`EG1`: single mutex + condvar, zero
    /// `select_biased!` / `sched_yield` spin-wake churn).
    pregen: Arc<PregenDispatch>,
    resp_tx: Sender<GenResp>,
    resp: Receiver<GenResp>,
    /// Resolved pool width (`GenerateSpec::resolve_threads`). Workers spawn lazily on first
    /// generation request (`EM5`), so idle dimensions (Nether, End, pregenerated worlds) keep
    /// zero worker threads and zero `GenDriver` allocations.
    configured_threads: usize,
    workers_started: AtomicBool,
    workers: Mutex<WorkerPoolState>,
    /// Registration inside the single process-wide shared `gen-cache-maint` thread (`EM5`).
    maint_id: u64,
    maint_deregistered: Arc<AtomicBool>,
    maint_round_lock: Arc<Mutex<()>>,
    pub cache: Arc<GenCache>,
    pub generated: AtomicU64,
    pub failed: AtomicU64,
    /// Last failure text (diagnostics).
    pub last_error: std::sync::Mutex<Option<String>>,
    /// In-flight requests (`loading`, for the shutdown drain).
    pending: Arc<AtomicU64>,
    /// Set by `Drop`/`shutdown` before waking workers: queued `Generate`s are skipped so
    /// shutdown waits only for the chunks already in flight. Skipped chunks are not lost data:
    /// their terrain is deterministic in the seed and they regenerate on the next start.
    cancel: Arc<AtomicBool>,
    /// The biome preset and the worldgen data the pool was spawned with; the structure
    /// locator builds its own driver from them.
    preset: &'static str,
    /// The level's `LevelHeightAccessor` the pool was spawned for
    /// (`GenerateSpec.level_min_y`/`level_height`).
    level_min_y: i32,
    level_height: i32,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    /// The driver the tick thread runs the structure checks on ([`Self::structure_start_present`]),
    /// built on first use.
    locator: Arc<std::sync::Mutex<Option<GenDriver>>>,
    /// Precomputed superflat chunk template (`Some` when `level-type=minecraft:flat`).
    flat: Option<Arc<ResolvedFlat>>,
    /// Original spawn spec kept so `/reload` can cleanly respawn the pool with updated `WorldgenData`.
    spec: GenerateSpec,
}

/// The locator driver as a handle that outlives any borrow of the world, so the
/// commands can place structures through it while holding the level
/// (`/place jigsaw|structure`). Built on first use, like the locator itself.
#[derive(Clone)]
pub struct LocatorHandle {
    slot: Arc<std::sync::Mutex<Option<GenDriver>>>,
    cache: Arc<GenCache>,
    preset: &'static str,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    level_min_y: i32,
    level_height: i32,
    /// The biome source and sampler for [`Self::uncached_noise_biome`], built on first use.
    biome_probe: Arc<std::sync::Mutex<Option<mc_worldgen::chunkgen::driver::BiomeProbe>>>,
    /// Uniform biome id when backed by a superflat generator.
    flat_biome: Option<u16>,
}

impl LocatorHandle {
    /// A locator with its own cache, for a level whose generator pool is not running
    /// (the commands build their driver this way: vanilla always has a generator, the
    /// port's test worlds may not).
    pub fn standalone(
        seed: i64,
        preset: &'static str,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
        level_min_y: i32,
        level_height: i32,
    ) -> Self {
        Self::standalone_with_config(
            seed,
            preset,
            data,
            level_min_y,
            level_height,
            mc_worldgen::WorldgenConfig::vanilla(),
        )
    }

    /// [`Self::standalone`] honoring an explicit [`mc_worldgen::WorldgenConfig`]
    /// (profile + decoupled private salt).
    pub fn standalone_with_config(
        seed: i64,
        preset: &'static str,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
        level_min_y: i32,
        level_height: i32,
        worldgen_config: mc_worldgen::WorldgenConfig,
    ) -> Self {
        let cache = Arc::new(GenCache::new_with_config(
            seed,
            false,
            mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            worldgen_config,
        ));
        LocatorHandle {
            slot: Arc::new(std::sync::Mutex::new(None)),
            cache,
            preset,
            data,
            level_min_y,
            level_height,
            biome_probe: Arc::new(std::sync::Mutex::new(None)),
            flat_biome: None,
        }
    }

    /// Run `f` on the locator driver.
    pub fn with<R>(&self, f: impl FnOnce(&mut GenDriver) -> R) -> R {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        f(driver)
    }

    /// World seed of the generator cache backing this locator.
    #[inline]
    pub fn seed(&self) -> i64 {
        self.cache.seed
    }

    /// Whether this locator belongs to a superflat generator (no structures).
    #[inline]
    pub fn is_flat(&self) -> bool {
        self.flat_biome.is_some()
    }

    /// The shared `StructureState` for this locator's world, initialized on first use.
    pub fn structure_state(&self) -> Option<Arc<mc_worldgen::structure::set::StructureState>> {
        if self.flat_biome.is_some() {
            return None;
        }
        self.with(|driver| driver.ensure_all_structure_rings());
        self.cache.cached_structure_state()
    }

    /// Structure start presence check for a background locator task (mirrors
    /// [`ChunkGenerator::structure_start_present`]).
    pub fn structure_start_present(
        &self,
        pos: ChunkPos,
        set_index: usize,
        structure_id: &str,
    ) -> bool {
        if self.flat_biome.is_some() {
            return false;
        }
        self.with(|driver| driver.structure_start_present(pos, set_index, structure_id))
    }

    /// Run `f` once while holding the `BiomeProbe` lock (or passing `flat_biome` for
    /// superflat worlds), amortizing mutex overhead across batch biome preview sampling.
    pub fn with_biome_probe_ref<R>(
        &self,
        f: impl FnOnce(Option<&mc_worldgen::chunkgen::driver::BiomeProbe>, Option<u16>) -> R,
    ) -> R {
        if let Some(flat_biome) = self.flat_biome {
            return f(None, Some(flat_biome));
        }
        self.with_biome_probe(|probe| f(Some(probe), None))
    }

    /// `ServerLevel.getUncachedNoiseBiome` (`ServerLevel`): the quart's biome through the biome
    /// source and climate sampler only. Going through [`Self::with`] would build the whole driver, including
    /// the structure state, on the tick thread; no biome lookup reads that state.
    pub fn uncached_noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        if let Some(flat_biome) = self.flat_biome {
            return flat_biome;
        }
        self.with_biome_probe(|probe| probe.uncached_noise_biome(quart_x, quart_y, quart_z))
    }

    /// Build the cold-chunk biome lookup tables without sampling a coordinate
    /// or building the much heavier structure locator.
    pub fn prewarm_biome_probe(&self) {
        if self.flat_biome.is_some() {
            return;
        }
        self.with_biome_probe(|_| ());
    }

    fn with_biome_probe<R>(&self, f: impl FnOnce(&mc_worldgen::chunkgen::driver::BiomeProbe) -> R) -> R {
        let mut slot = self.biome_probe.lock().unwrap_or_else(|e| e.into_inner());
        let probe = slot.get_or_insert_with(|| {
            let data = self
                .data
                .clone()
                .unwrap_or_else(|| Arc::new(mc_worldgen::worldgen_data::WorldgenData::vanilla()));
            mc_worldgen::chunkgen::driver::BiomeProbe::new_with_config(
                &data,
                self.preset,
                self.cache.public_seed,
                self.cache.config,
            )
        });
        f(probe)
    }
}

impl ChunkGenerator {
    /// Settings used to verify a recorded terrain baseline off the tick thread.
    pub fn replay_spec(&self) -> &GenerateSpec {
        &self.spec
    }

    /// Active worldgen profile and decoupled salt for this generator pool.
    #[inline]
    pub fn worldgen_config(&self) -> mc_worldgen::WorldgenConfig {
        self.spec.worldgen_config
    }

    /// Whether this generator pool produces superflat (`minecraft:flat`) chunks.
    pub fn is_flat(&self) -> bool {
        self.flat.is_some()
    }

    /// Expected standable Y coordinate for a superflat world (one block above the
    /// highest non-air layer, or `max(min_y, 0)` for a void flat preset).
    pub fn flat_spawn_height(&self) -> Option<i32> {
        self.flat.as_ref().map(|f| f.spawn_height)
    }

    /// A [`LocatorHandle`] on this generator's locator driver.
    pub fn locator(&self) -> LocatorHandle {
        LocatorHandle {
            slot: self.locator.clone(),
            cache: self.cache.clone(),
            preset: self.preset,
            data: self.data.clone(),
            level_min_y: self.level_min_y,
            level_height: self.level_height,
            biome_probe: Arc::new(std::sync::Mutex::new(None)),
            flat_biome: self.flat.as_ref().map(|f| f.biome_id),
        }
    }

    /// Spawn the configured threads (`0` = every available core), each owning a
    /// [`GenDriver`] (its `RandomState` compiles once per thread).
    ///
    /// Worker OS threads spawn lazily on the first generation request (`EM5`), so idle
    /// dimensions (Nether, End, pregenerated worlds) pay zero worker thread / TLS memory.
    pub fn spawn(spec: GenerateSpec) -> Self {
        Self::spawn_inner(spec, true, false)
    }

    /// Like [`Self::spawn`], but skips constructing the unused locator `GenDriver` on the
    /// caller thread (for offline `beichen-pregen`, where workers immediately populate the
    /// shared `StructureState` themselves) and activates pregen cache mode (`EM1`: 256 MiB
    /// budget, no speculative hot-core deflate).
    pub fn spawn_for_pregen(spec: GenerateSpec) -> Self {
        Self::spawn_inner(spec, false, true)
    }

    fn spawn_inner(spec: GenerateSpec, init_overworld_structures: bool, pregen_mode: bool) -> Self {
        let saved_spec = spec.clone();
        let flat = spec
            .flat
            .as_ref()
            .map(|cfg| Arc::new(cfg.resolve(spec.level_min_y, spec.level_height)));
        let cache = Arc::new(GenCache::new_with_config(
            spec.seed,
            false,
            spec.deco_order,
            spec.worldgen_config,
        ));
        let idle_after = match std::env::var("BEICHEN_GEN_CACHE_IDLE_SECS").ok().as_deref() {
            Some("0" | "off" | "none" | "false") => None,
            Some(s) => s
                .parse::<u64>()
                .ok()
                .map(std::time::Duration::from_secs)
                .or(Some(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_AFTER)),
            None => Some(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_AFTER),
        };
        let idle_budget_bytes = std::env::var("BEICHEN_GEN_CACHE_IDLE_BUDGET_MB")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_BUDGET_BYTES);
        cache.set_memory_policy(mc_worldgen::chunkgen::cache::MemoryPolicy {
            budget_bytes: spec.cache_budget_bytes,
            spill_dir: spec.spill_dir.clone(),
            idle_after,
            idle_budget_bytes,
            ..Default::default()
        });
        if pregen_mode {
            cache.set_pregen_mode(true);
        }
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<GenResp>();
        let cancel = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicU64::new(0));
        let configured_threads = GenerateSpec::resolve_threads(spec.threads);
        let pregen = Arc::new(PregenDispatch::new(configured_threads));
        // Register with the single process-wide shared `gen-cache-maint` thread (`EM5`).
        let (maint_id, maint_deregistered, maint_round_lock) =
            SharedMaint::global().register(Arc::downgrade(&cache), Arc::downgrade(&pending));
        let this = Self {
            pregen,
            resp_tx,
            resp: resp_rx,
            configured_threads,
            workers_started: AtomicBool::new(false),
            workers: Mutex::new(WorkerPoolState {
                started: false,
                stopped: false,
                handles: Vec::new(),
            }),
            maint_id,
            maint_deregistered,
            maint_round_lock,
            cache,
            generated: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            last_error: std::sync::Mutex::new(None),
            pending,
            cancel,
            preset: spec.preset,
            level_min_y: spec.level_min_y,
            level_height: spec.level_height,
            data: spec.data,
            locator: Arc::new(std::sync::Mutex::new(None)),
            flat,
            spec: saved_spec,
        };
        // `ChunkGeneratorStructureState` is built with the level (`ServerChunkCache`), before any
        // tick: the ring positions are computed here, so the first eye of ender or cartographer
        // trade does not pay for them on the tick thread. Only the overworld has concentric
        // stronghold rings; Nether/End build their structure state lazily on first generation or `/locate`.
        if init_overworld_structures && this.flat.is_none() && this.preset == "overworld" {
            this.structure_state();
        }
        this
    }

    /// Spawn worker threads on first generation demand (`EM5`).
    #[inline]
    fn ensure_workers_started(&self) {
        if self.workers_started.load(Ordering::Acquire) {
            return;
        }
        let mut pool = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        if pool.started || pool.stopped {
            return;
        }
        let mut handles = Vec::with_capacity(self.configured_threads);
        for i in 0..self.configured_threads {
            let pregen = self.pregen.clone();
            let tx = self.resp_tx.clone();
            let cache = self.cache.clone();
            let cancel = self.cancel.clone();
            let preset = self.preset;
            let data = self.data.clone();
            let old_chunks = self.spec.old_chunks.clone();
            let flat = self.flat.clone();
            let (level_min_y, level_height) = (self.level_min_y, self.level_height);
            handles.push(
                std::thread::Builder::new()
                    .name(format!("chunk-gen-{i}"))
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-gen-{i}"));
                        worker(
                            cache,
                            preset,
                            data,
                            level_min_y,
                            level_height,
                            old_chunks,
                            flat,
                            pregen,
                            i,
                            tx,
                            cancel,
                        )
                    })
                    .expect("spawn chunk-gen"),
            );
        }
        pool.handles = handles;
        pool.started = true;
        self.workers_started.store(true, Ordering::Release);
    }

    /// Whether the worker threads have been spawned yet (`EM5` diagnostics/tests).
    pub fn workers_started(&self) -> bool {
        self.workers_started.load(Ordering::Acquire)
    }

    /// Switch the underlying [`GenCache`] between live-play mode (`false`: 32 MiB budget,
    /// fast cold-core compression) and bulk pregeneration mode (`true`: 256 MiB budget, skip
    /// speculative hot-core deflate unless over 3/4 budget, 250 ms maintenance cadence) (`EM1`+`EG1`).
    pub fn set_pregen_mode(&self, active: bool) {
        self.cache.set_pregen_mode(active);
        SharedMaint::global().notify();
    }

    /// Whether the underlying [`GenCache`] is currently in bulk pregeneration mode.
    pub fn is_pregen_mode(&self) -> bool {
        self.cache.is_pregen_mode()
    }

    /// Respawn a fresh generator pool using the same seed/threads/preset/height
    /// settings but a new datapack [`mc_worldgen::worldgen_data::WorldgenData`]
    /// overlay (used by `/reload` and `/datapack enable|disable`).
    pub fn respawn_with_data(
        &self,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    ) -> Self {
        let mut next = self.spec.clone();
        next.data = data;
        Self::spawn(next)
    }

    /// The generator state of this world (`ChunkGenerator.getGeneratorState`). The locator's
    /// driver is built on first use, which also fills the shared state.
    pub fn structure_state(
        &self,
    ) -> Option<Arc<mc_worldgen::structure::set::StructureState>> {
        if self.flat.is_some() {
            return None;
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.ensure_all_structure_rings();
        self.cache.cached_structure_state()
    }

    /// `ChunkGenerator.getStructureGeneratingAt`'s start test (`ChunkGenerator`) for
    /// structure `structure_id` of the set at `set_index`: placement restrictions and
    /// `canCreateStructure`, then the chunk's STRUCTURE_STARTS where it has already run. No chunk
    /// is generated past that status and no terrain is computed.
    pub fn structure_start_present(&self, pos: ChunkPos, set_index: usize, structure_id: &str) -> bool {
        if self.flat.is_some() {
            return false;
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.structure_start_present(pos, set_index, structure_id)
    }

    /// `ServerLevel.findClosestBiome3d` (`ServerLevel`): the first noise sample whose
    /// biome `allowed` accepts, sampled through the locator's biome source and climate sampler.
    #[allow(clippy::too_many_arguments)]
    pub fn find_closest_biome_3d(
        &self,
        origin: (i32, i32, i32),
        search_radius: i32,
        sample_h: i32,
        sample_v: i32,
        min_y: i32,
        max_y: i32,
        allowed: &dyn Fn(u16) -> bool,
    ) -> Option<((i32, i32, i32), u16)> {
        if let Some(ref flat) = self.flat {
            return allowed(flat.biome_id).then_some((origin, flat.biome_id));
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.find_closest_biome_3d(origin, search_radius, sample_h, sample_v, min_y, max_y, allowed)
    }

    /// The structures whose start lies in `pos`, sorted by id (the STRUCTURE_STARTS status of `pos`).
    pub fn started_structures(&self, pos: ChunkPos) -> Vec<String> {
        if self.flat.is_some() {
            return Vec::new();
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.started_structures(pos)
    }

    /// `StructureManager.getStructureWithPieceAt(pos, set)`
    /// (`StructureManager`): whether a piece of a started
    /// structure `match` accepts covers `pos`. Reads the containing chunk's
    /// reference map and the published starts (the piece bounding boxes are
    /// generator-side in the port, see `GenDriver::structure_piece_at`).
    pub fn structure_piece_at(&self, pos: BlockPos, match_: &dyn Fn(&str) -> bool) -> bool {
        if self.flat.is_some() {
            return false;
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.structure_piece_at(pos, match_)
    }

    /// Queue one chunk generation on the shared, higher-priority queue: player loads, ring support and occupied-mode
    /// pregeneration. Idempotent at the caller (`World::loading` guards duplicates).
    pub fn request(&self, pos: ChunkPos) {
        self.ensure_workers_started();
        self.cache.note_activity();
        // Duplicate demand for an already-queued chunk coalesces inside the
        // dispatch (an urgent request upgrades a queued pregen job in place),
        // so `pending` is incremented only for a newly counted job.
        if self.pregen.push_urgent(GenReq::Generate(pos)) {
            self.pending.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queue a batch of urgent chunk generations under one dispatch lock.
    pub fn request_batch(&self, positions: &[ChunkPos]) {
        if positions.is_empty() {
            return;
        }
        self.ensure_workers_started();
        self.cache.note_activity();
        let added = self.pregen.push_urgent_generate_batch(positions);
        if added > 0 {
            self.pending.fetch_add(added as u64, Ordering::Relaxed);
        }
    }

    /// Queue one empty-server pregeneration chunk. Workers take these through [`PregenDispatch::claim`], so it runs
    /// only while no other worker generates within [`PREGEN_GUARD_CHUNKS`] of it. A duplicate for an
    /// already-queued chunk coalesces (no second job, no extra `pending`).
    pub fn request_pregen(&self, pos: ChunkPos) {
        self.ensure_workers_started();
        self.cache.note_activity();
        if self.pregen.push(pos) {
            self.pending.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queue one adjacent pregeneration tile in a single batch behind any already-queued
    /// pregen work. Positions already queued (or repeated inside `positions`) coalesce;
    /// the batch is queue-ordered so a guard-spaced cohort fronts it (see
    /// `tile_queue_order`), saturating idle workers while claim-time inter-worker
    /// exclusion and urgent preemption are unchanged. Returns how many positions were
    /// newly enqueued (`pending` grows by the same amount).
    ///
    /// The pool has no demand knowledge: callers holding a `World` must skip positions
    /// whose demand is gone (including terrain-quarantined positions) before calling,
    /// and cancel already-queued ones with [`Self::cancel_queued`] instead.
    pub fn request_pregen_tile(&self, positions: &[ChunkPos]) -> usize {
        if positions.is_empty() {
            return 0;
        }
        self.ensure_workers_started();
        self.cache.note_activity();
        let enqueued = self.pregen.push_tile(positions);
        self.pending.fetch_add(enqueued as u64, Ordering::Relaxed);
        enqueued
    }

    /// Cancel obsolete individual generation for `pos` that is still queued: an urgent
    /// `Generate(pos)` and/or a queued pregen job. Returns `true` iff at least one job
    /// was removed. On `true`, `pending` is released once per removed job and no
    /// [`GenResp`] will arrive for it (the caller must drop its loading/demand marks —
    /// and, for a skipped/quarantined position, report it through its stored/skipped
    /// path so waiters complete). On `false` nothing changed: the job is active (or
    /// already answered), so the caller must keep its marks and expect the normal
    /// response. Active work, batch helpers (`PrepareCarvers`/`DecoratePass`/
    /// `DecorateDagNode`), their dependencies and explicit batch requests are never
    /// cancelled by this call.
    pub fn cancel_queued(&self, pos: ChunkPos) -> bool {
        let removed = self.pregen.cancel_queued(pos);
        if removed > 0 {
            self.pending.fetch_sub(removed as u64, Ordering::Relaxed);
        }
        removed > 0
    }

    /// Batch-cancel obsolete view demand: removes every queued urgent
    /// `Generate(pos)` whose position is in `obsolete`, in one pass over the
    /// urgent queue (no per-position queue scans, so a mass disconnect stays
    /// linear). The pregen queue, active work and batch helpers are untouched.
    /// On return `obsolete` retains only the positions actually cancelled —
    /// the caller clears its loading/demand marks for exactly those; positions
    /// that were merely active, pregen-queued or unknown are dropped from the
    /// set. Each cancelled job releases one `pending` and bumps the cancelled
    /// counter (no [`GenResp`] arrives for them).
    pub fn cancel_queued_views(&self, obsolete: &mut FxHashSet<ChunkPos>) {
        let removed = self.pregen.cancel_queued_views(obsolete);
        if removed > 0 {
            self.pending.fetch_sub(removed, Ordering::Relaxed);
        }
    }

    /// The scheduler's wait/cancel counters and queue depths, for stall dumps and tests.
    pub fn scheduler_stats(&self) -> GenSchedulerStats {
        self.pregen.stats()
    }

    /// Dispatch a batch of terrain (`ChunkStatus::Carvers`) warm-up jobs across all workers with zero
    /// `PREGEN_GUARD_CHUNKS` throttling. Used by offline `beichen-pregen` and live `/pregen` tile warm-up
    /// before phase-ordered decoration waves.
    pub fn dispatch_carvers(&self, positions: &[ChunkPos]) -> Arc<BatchLatch> {
        let latch = BatchLatch::new(positions.len());
        if !positions.is_empty() {
            self.ensure_workers_started();
            self.cache.note_activity();
            self.pregen.push_urgent_batch(
                positions
                    .iter()
                    .map(|&pos| GenReq::PrepareCarvers(pos, latch.clone())),
            );
        }
        latch
    }

    /// Dispatch one equal-phase decoration wave (`GenDriver::decorate_only`) across all workers.
    /// Equal-phase centres are strictly farther apart than `DECO_CONFLICT_RADIUS`, so they execute in parallel
    /// with zero dependency waits while preserving exact `DecoOrder::PhaseOrdered` determinism.
    pub fn dispatch_decorate(&self, positions: &[ChunkPos]) -> Arc<BatchLatch> {
        let latch = BatchLatch::new(positions.len());
        if !positions.is_empty() {
            self.ensure_workers_started();
            self.cache.note_activity();
            self.pregen.push_urgent_batch(
                positions
                    .iter()
                    .map(|&pos| GenReq::DecoratePass(pos, latch.clone())),
            );
        }
        latch
    }

    /// Dispatch a full set of decoration centres through a barrier-free dependency-counter DAG.
    /// A centre `v` waits only for neighbours `u` within `DECO_CONFLICT_RADIUS` (`±2`) that have
    /// strictly smaller `deco_phase(u) < deco_phase(v)`, eliminating all 16 sequential wave
    /// barriers while preserving 100% bit-exact `DecoOrder::PhaseOrdered` determinism.
    pub fn dispatch_decorate_dag(&self, positions: &[ChunkPos]) -> Arc<BatchLatch> {
        let n = positions.len();
        let latch = BatchLatch::new(n);
        if n == 0 {
            return latch;
        }
        self.ensure_workers_started();
        self.cache.note_activity();
        let mut pos_to_idx: FxHashMap<ChunkPos, usize> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        for (i, &pos) in positions.iter().enumerate() {
            pos_to_idx.insert(pos, i);
        }
        let mut in_deg = vec![0u32; n];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        let r = mc_worldgen::chunkgen::DECO_CONFLICT_RADIUS;
        for (u, &pos) in positions.iter().enumerate() {
            let phase_u = mc_worldgen::chunkgen::deco_phase(pos);
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx == 0 && dz == 0 {
                        continue;
                    }
                    let nb = ChunkPos::new(pos.x + dx, pos.z + dz);
                    if let Some(&v) = pos_to_idx.get(&nb) {
                        if mc_worldgen::chunkgen::deco_phase(nb) > phase_u {
                            dependents[u].push(v);
                            in_deg[v] += 1;
                        }
                    }
                }
            }
        }
        let mut roots: Vec<usize> = (0..n).filter(|&i| in_deg[i] == 0).collect();
        // Order initial roots by stride-8 parity so concurrent workers start on disjoint 5×5 footprints.
        roots.sort_unstable_by_key(|&i| {
            let c = positions[i];
            let px = c.x.div_euclid(mc_worldgen::chunkgen::DECO_PHASE_MODULUS) & 1;
            let pz = c.z.div_euclid(mc_worldgen::chunkgen::DECO_PHASE_MODULUS) & 1;
            (mc_worldgen::chunkgen::deco_phase(c), (px << 1) | pz, c.z, c.x)
        });
        let dag = Arc::new(DecoDag {
            positions: positions.to_vec(),
            in_degree: in_deg.into_iter().map(std::sync::atomic::AtomicU32::new).collect(),
            dependents,
            dispatch: self.pregen.clone(),
            latch: latch.clone(),
        });
        self.pregen
            .push_urgent_batch(roots.into_iter().map(|u| GenReq::DecorateDagNode(u, dag.clone())));
        latch
    }

    /// Direct parallel pregen delivery: converts chunks whose `Carvers` + 3×3
    /// decoration passes already finished directly from `self.cache` on `finalize_pool`,
    /// bypassing `PregenDispatch`, `crossbeam_channel`, redundant 25-neighbor `ensure`,
    /// and unused `spawn_biome` climate noise. Returns `(ready_results, fallback_positions)`.
    pub fn deliver_pregen_ready(
        &self,
        positions: &[ChunkPos],
        finalize_pool: Option<&rayon::ThreadPool>,
    ) -> (Vec<Result<(Chunk, Vec<mc_nbt::Compound>), (ChunkPos, String)>>, Vec<ChunkPos>) {
        if self.flat.is_some() || positions.is_empty() {
            return (Vec::new(), positions.to_vec());
        }
        let convert_one = |pos: ChunkPos| -> Option<Result<(Chunk, Vec<mc_nbt::Compound>), (ChunkPos, String)>> {
            self.cache
                .convert_pregen_ready(pos, |proto, _, references| {
                    (
                        proto_to_chunk_with_references_inner(pos, proto, references, false),
                        generated_entities(proto),
                    )
                })
                .map(|res| res.map_err(|e| (pos, e)))
        };
        let mapped: Vec<(ChunkPos, Option<Result<(Chunk, Vec<mc_nbt::Compound>), (ChunkPos, String)>>)> =
            if let Some(pool) = finalize_pool.filter(|_| positions.len() >= 16) {
                use rayon::prelude::*;
                pool.install(|| positions.par_iter().map(|&p| (p, convert_one(p))).collect())
            } else {
                positions.iter().map(|&p| (p, convert_one(p))).collect()
            };
        let mut ready = Vec::with_capacity(positions.len());
        let mut fallback = Vec::new();
        let mut ok_count = 0u64;
        let mut fail_count = 0u64;
        for (pos, opt) in mapped {
            match opt {
                Some(Ok(pair)) => {
                    ok_count += 1;
                    ready.push(Ok(pair));
                }
                Some(Err(err)) => {
                    fail_count += 1;
                    ready.push(Err(err));
                }
                None => fallback.push(pos),
            }
        }
        if ok_count > 0 {
            self.generated.fetch_add(ok_count, Ordering::Relaxed);
        }
        if fail_count > 0 {
            self.failed.fetch_add(fail_count, Ordering::Relaxed);
        }
        (ready, fallback)
    }

    /// Actual pool width, including explicit `gen_threads = 0` resolution.
    pub fn threads(&self) -> usize {
        self.configured_threads
    }

    /// Requests queued but not yet answered.
    pub fn pending(&self) -> u64 {
        self.pending.load(Ordering::Relaxed)
    }

    /// The pregeneration dispatch's state for a stall dump: the queued requests (the first 16 in queue order) and the
    /// chunk each worker is generating.
    pub fn pregen_dispatch_report(&self) -> String {
        let st = self.pregen.lock();
        let queued: Vec<String> = st
            .pregen_queued
            .iter()
            .take(16)
            .map(|p| format!("({},{})", p.x, p.z))
            .collect();
        let active: Vec<String> = st
            .pregen_active
            .iter()
            .enumerate()
            .map(|(i, a)| match a {
                Some(p) => format!("w{i}=({},{})", p.x, p.z),
                None => format!("w{i}=idle"),
            })
            .collect();
        format!(
            "queued={} [{}] active=[{}] gen_pending={} urgent_queued={} cancelled={} guard_waits={}",
            st.pregen_queued.len(),
            queued.join(" "),
            active.join(" "),
            self.pending(),
            st.urgent.len(),
            st.cancelled,
            st.guard_waits,
        )
    }

    /// Block until at least one response arrives (or `timeout` elapses), then drain
    /// any additional ready responses without polling sleep.
    pub fn drain_blocking(&self, timeout: std::time::Duration) -> Vec<GenResp> {
        let mut out = Vec::new();
        match self.resp.recv_timeout(timeout) {
            Ok(first) => {
                out.push(first);
                out.extend(self.resp.try_iter());
            }
            Err(_) => return out,
        }
        self.pending.fetch_sub(out.len() as u64, Ordering::Relaxed);
        for resp in &out {
            match resp {
                GenResp::Generated { .. } => {
                    self.generated.fetch_add(1, Ordering::Relaxed);
                }
                GenResp::Failed { error, .. } => {
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    *self.last_error.lock().unwrap() = Some(error.clone());
                }
            }
        }
        out
    }

    /// Drain results; call once per tick (same shape as `ChunkIo::drain`).
    pub fn drain(&self) -> Vec<GenResp> {
        let out: Vec<GenResp> = self.resp.try_iter().collect();
        self.pending
            .fetch_sub(out.len() as u64, Ordering::Relaxed);
        for resp in &out {
            match resp {
                GenResp::Generated { .. } => {
                    self.generated.fetch_add(1, Ordering::Relaxed);
                }
                GenResp::Failed { error, .. } => {
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    *self.last_error.lock().unwrap() = Some(error.clone());
                }
            }
        }
        out
    }

    /// The generator cache's memory counters (entries, hot/packed/spilled cores, retired stubs, spill bytes),
    /// read without maintenance. `maintain` logs them at info once a minute when they change.
    pub fn memory_report(&self) -> mc_worldgen::chunkgen::cache::MemoryReport {
        self.cache.memory_report()
    }

    /// Stop all workers without generating the queued backlog, then join them. Requests still queued behind the
    /// `Stop`s are skipped (see `cancel`), so this waits only for the chunks already in flight.
    pub fn shutdown(mut self) {
        self.stop_workers();
    }

    fn stop_workers(&mut self) {
        // Deregister from the shared maintenance thread first and wait for any active round on
        // this cache to finish (bounded by `MAINTAIN_BUDGET`, plus spill) before closing spill.
        self.maint_deregistered.store(true, Ordering::Release);
        SharedMaint::global().unregister(self.maint_id);
        let _round_done = self.maint_round_lock.lock().unwrap_or_else(|e| e.into_inner());
        drop(_round_done);

        self.cancel.store(true, Ordering::Release);
        self.pregen.stop();
        let handles = {
            let mut pool = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            pool.stopped = true;
            std::mem::take(&mut pool.handles)
        };
        for w in handles {
            let _ = w.join();
        }
        // World close: the spilled cores die with the spill file, and no worker reads them any more.
        self.cache.close_spill();
    }
}

impl Drop for ChunkGenerator {
    fn drop(&mut self) {
        self.stop_workers();
    }
}

/// Chebyshev distance that two pregeneration chunks keep while both are generating ([`PregenDispatch::claim`]).
///
/// A status body reads the entries of its neighbours out to about four chunks: the `BIOMES` ring of the `NOISE`
/// and `SURFACE` steps, the `CARVERS` frontier, and the `FEATURES` decoration passes, which ensure `CARVERS` out to
/// `±3` (`chunkgen/status.rs` `requires`, `chunkgen/driver.rs` `decorate_neighbourhood`). Chunks nine apart read
/// disjoint entries, so neither waits on the other's body. The `STRUCTURE_STARTS` ring (radius 8) reads published
/// starts and waits only on a body already running there.
pub const PREGEN_GUARD_CHUNKS: i32 = 9;

/// Idle duration after which a `chunk-gen-*` worker trims its thread-local allocator once (`EM6`).
const WORKER_IDLE_TRIM_AFTER: Duration = Duration::from_secs(2);

/// Idle duration after the allocator trim at which a `chunk-gen-*` worker drops its retained
/// `GenDriver` (the expensive per-thread driver state), freeing it until the next burst
/// rebuilds it. Fires once per burst — afterwards the worker parks indefinitely.
const WORKER_DRIVER_RECLAIM_AFTER: Duration = Duration::from_secs(30);

/// One worker's idle progression: trim the allocator soon after a burst, reclaim the retained
/// driver later, then park with no periodic wakeups. Any work resets the progression.
#[derive(Default)]
struct IdleReclaim {
    stage: u8,
}

impl IdleReclaim {
    fn timeout(&self) -> Option<Duration> {
        match self.stage {
            0 => Some(WORKER_IDLE_TRIM_AFTER),
            1 => Some(WORKER_DRIVER_RECLAIM_AFTER),
            _ => None,
        }
    }

    /// Whether the driver reclaim is due on this idle timeout.
    fn reclaim_due(&self) -> bool {
        self.stage == 1
    }

    fn on_idle_timeout(&mut self) {
        self.stage = (self.stage + 1).min(2);
    }

    fn on_work(&mut self) {
        self.stage = 0;
    }
}

/// One idle timeout of a `chunk-gen-*` worker. At the reclaim stage (the
/// last wakeup before the worker parks indefinitely) the retained driver
/// is dropped BEFORE the trim runs, so the trim can return the driver's
/// freed pages to the OS; trimming first would strand them in the thread
/// allocator for as long as the worker stays parked. Earlier stages only
/// trim (the driver is retained for the next burst).
fn handle_idle_timeout<T>(idle: &mut IdleReclaim, driver: &mut Option<T>, trim: impl FnOnce()) {
    if idle.reclaim_due() {
        *driver = None;
    }
    trim();
    idle.on_idle_timeout();
}

/// Unified urgent + pregeneration work queue shared by the pool's workers (`EG1`).
///
/// Replaces the separate `crossbeam_channel` + `wake_tx`/`select_biased!` loop with a single
/// `Mutex + Condvar`: urgent requests (`Generate`, `PrepareCarvers`, `DecoratePass`, `DecorateDagNode`)
/// always take priority over empty-server pregen backlog, pregen wakeups fire ONLY when a queued
/// chunk can clear [`PREGEN_GUARD_CHUNKS`], and idle workers park cleanly on the OS futex with
/// zero `sched_yield` spin-polling.
struct PregenDispatch {
    state: Mutex<PregenQueue>,
    cond: Condvar,
}

struct PregenQueue {
    urgent: VecDeque<GenReq>,
    pregen_queued: VecDeque<ChunkPos>,
    /// Positions with a still-queued individual job (urgent `Generate` or pregen), across
    /// both queues: duplicate demand coalesces against this set, and claim/pop/cancel
    /// remove from it. Claimed (active) positions are not in it.
    queued_positions: FxHashSet<ChunkPos>,
    /// The pregen chunk each worker is generating (`None` while idle or running urgent work).
    pregen_active: Vec<Option<ChunkPos>>,
    stopped: bool,
    /// Individual queued jobs removed by `cancel_queued`.
    cancelled: u64,
    /// Claims that found queued pregen work but nothing clearing the guard band.
    guard_waits: u64,
}

enum WorkerAction {
    Urgent(GenReq),
    Pregen(ChunkPos),
    IdleTimeout,
    Stop,
}

impl PregenDispatch {
    fn new(threads: usize) -> Self {
        Self {
            state: Mutex::new(PregenQueue {
                urgent: VecDeque::new(),
                pregen_queued: VecDeque::new(),
                queued_positions: FxHashSet::default(),
                pregen_active: vec![None; threads],
                stopped: false,
                cancelled: 0,
                guard_waits: 0,
            }),
            cond: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PregenQueue> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Enqueues one urgent request. Returns `true` only for a newly counted
    /// `Generate` job (the caller then increments its `pending` once): a duplicate
    /// `Generate` for an already-queued position coalesces — upgrading a queued
    /// pregen job for that position to urgent in place — and batch helpers are
    /// never counted.
    fn push_urgent(&self, req: GenReq) -> bool {
        let mut st = self.lock();
        if st.stopped {
            return false;
        }
        let counted = Self::push_urgent_locked(&mut st, req);
        drop(st);
        self.cond.notify_one();
        counted
    }

    fn push_urgent_locked(st: &mut PregenQueue, req: GenReq) -> bool {
        match req {
            GenReq::Generate(pos) => {
                if st.queued_positions.contains(&pos) {
                    if let Some(at) = st.pregen_queued.iter().position(|p| *p == pos) {
                        st.pregen_queued.remove(at);
                        st.urgent.push_back(GenReq::Generate(pos));
                    }
                    false
                } else {
                    st.queued_positions.insert(pos);
                    st.urgent.push_back(GenReq::Generate(pos));
                    true
                }
            }
            other => {
                st.urgent.push_back(other);
                false
            }
        }
    }

    fn push_urgent_generate_batch(&self, positions: &[ChunkPos]) -> usize {
        let mut st = self.lock();
        if st.stopped {
            return 0;
        }
        let mut counted = 0usize;
        let before = st.urgent.len();
        for &pos in positions {
            if Self::push_urgent_locked(&mut st, GenReq::Generate(pos)) {
                counted += 1;
            }
        }
        let added = st.urgent.len() - before;
        drop(st);
        if added == 1 {
            self.cond.notify_one();
        } else if added > 1 {
            self.cond.notify_all();
        }
        counted
    }

    fn push_urgent_batch(&self, reqs: impl IntoIterator<Item = GenReq>) {
        let mut st = self.lock();
        if st.stopped {
            return;
        }
        let before = st.urgent.len();
        for req in reqs {
            Self::push_urgent_locked(&mut st, req);
        }
        let added = st.urgent.len() - before;
        drop(st);
        if added == 1 {
            self.cond.notify_one();
        } else if added > 1 {
            self.cond.notify_all();
        }
    }

    /// Enqueues one pregen chunk; `false` when it coalesced with an already-queued
    /// job for the same position (urgent or pregen) or the dispatch is stopped.
    fn push(&self, pos: ChunkPos) -> bool {
        let mut st = self.lock();
        if st.stopped || !st.queued_positions.insert(pos) {
            return false;
        }
        let eligible_now = st.pregen_active.iter().any(Option::is_none)
            && st
                .pregen_active
                .iter()
                .all(|slot| slot.is_none_or(|a| chebyshev(a, pos) > PREGEN_GUARD_CHUNKS));
        st.pregen_queued.push_back(pos);
        drop(st);
        if eligible_now {
            self.cond.notify_one();
        }
        true
    }

    /// Enqueues an adjacent tile behind existing queued pregen work, queue-ordered by
    /// `tile_queue_order` so its front is a guard-spaced cohort. Returns the number of
    /// positions newly enqueued (duplicates inside the tile and against already-queued
    /// jobs are coalesced).
    fn push_tile(&self, positions: &[ChunkPos]) -> usize {
        let ordered = tile_queue_order(positions);
        let mut st = self.lock();
        if st.stopped {
            return 0;
        }
        let mut enqueued = 0usize;
        for pos in ordered {
            if st.queued_positions.insert(pos) {
                st.pregen_queued.push_back(pos);
                enqueued += 1;
            }
        }
        let wake = enqueued > 0 && Self::any_eligible_for_idle(&st);
        drop(st);
        if wake {
            self.cond.notify_all();
        }
        enqueued
    }

    /// Removes still-queued individual jobs for `pos` (urgent `Generate` and/or
    /// queued pregen) and returns how many were removed. Active/claimed work and
    /// batch helper requests are retained and never counted here.
    fn cancel_queued(&self, pos: ChunkPos) -> u32 {
        let mut st = self.lock();
        if st.stopped {
            return 0;
        }
        let mut removed = 0u32;
        while let Some(at) = st
            .urgent
            .iter()
            .position(|r| matches!(r, GenReq::Generate(p) if *p == pos))
        {
            st.urgent.remove(at);
            removed += 1;
        }
        while let Some(at) = st.pregen_queued.iter().position(|p| *p == pos) {
            st.pregen_queued.remove(at);
            removed += 1;
        }
        if removed > 0 {
            st.queued_positions.remove(&pos);
            st.cancelled += u64::from(removed);
        }
        removed
    }

    /// One-pass retain over the urgent queue dropping `Generate` jobs whose
    /// position is in `obsolete`; `obsolete` is narrowed to the positions
    /// actually cancelled. Returns how many jobs were removed.
    fn cancel_queued_views(&self, obsolete: &mut FxHashSet<ChunkPos>) -> u64 {
        let mut st = self.lock();
        if st.stopped {
            obsolete.clear();
            return 0;
        }
        let mut cancelled: FxHashSet<ChunkPos> = FxHashSet::default();
        let PregenQueue { urgent, queued_positions, .. } = &mut *st;
        urgent.retain(|req| {
            if let GenReq::Generate(pos) = req && obsolete.contains(pos) {
                queued_positions.remove(pos);
                cancelled.insert(*pos);
                return false;
            }
            true
        });
        let removed = cancelled.len() as u64;
        st.cancelled += removed;
        drop(st);
        *obsolete = cancelled;
        removed
    }

    fn stats(&self) -> GenSchedulerStats {
        let st = self.lock();
        GenSchedulerStats {
            cancelled: st.cancelled,
            guard_waits: st.guard_waits,
            urgent_queued: st.urgent.len(),
            pregen_queued: st.pregen_queued.len(),
            pregen_active: st.pregen_active.iter().filter(|s| s.is_some()).count(),
        }
    }

    fn pop_urgent_locked(st: &mut PregenQueue) -> Option<GenReq> {
        let req = st.urgent.pop_front()?;
        if let GenReq::Generate(pos) = &req {
            st.queued_positions.remove(pos);
        }
        Some(req)
    }

    /// Claims the first queued request that keeps the guard band from every other worker's chunk.
    #[cfg_attr(not(test), allow(dead_code))]
    fn claim(&self, worker: usize) -> Option<ChunkPos> {
        let mut st = self.lock();
        Self::claim_locked(&mut st, worker)
    }

    fn claim_locked(st: &mut PregenQueue, worker: usize) -> Option<ChunkPos> {
        let PregenQueue {
            pregen_queued,
            queued_positions,
            pregen_active,
            guard_waits,
            ..
        } = st;
        let at = pregen_queued.iter().position(|pos| {
            pregen_active.iter().enumerate().all(|(other, slot)| {
                other == worker || slot.is_none_or(|a| chebyshev(a, *pos) > PREGEN_GUARD_CHUNKS)
            })
        });
        match at {
            Some(at) => {
                let pos = pregen_queued.remove(at)?;
                queued_positions.remove(&pos);
                pregen_active[worker] = Some(pos);
                Some(pos)
            }
            None => {
                if !pregen_queued.is_empty() {
                    *guard_waits += 1;
                }
                None
            }
        }
    }

    fn any_eligible_for_idle(st: &PregenQueue) -> bool {
        if st.pregen_queued.is_empty() || !st.pregen_active.iter().any(Option::is_none) {
            return false;
        }
        st.pregen_queued.iter().any(|pos| {
            st.pregen_active
                .iter()
                .all(|slot| slot.is_none_or(|a| chebyshev(a, *pos) > PREGEN_GUARD_CHUNKS))
        })
    }

    /// Frees `worker`'s slot once its chunk is answered.
    fn release(&self, worker: usize) {
        let mut st = self.lock();
        st.pregen_active[worker] = None;
        let wake = Self::any_eligible_for_idle(&st);
        drop(st);
        if wake {
            self.cond.notify_all();
        }
    }

    fn stop(&self) {
        let mut st = self.lock();
        st.stopped = true;
        st.urgent.clear();
        st.pregen_queued.clear();
        st.queued_positions.clear();
        drop(st);
        self.cond.notify_all();
    }

    /// Pop urgent work first, else claim an eligible pregen chunk, else park cleanly on the
    /// condvar (optionally waking once after `idle_timeout` for allocator trim).
    fn take_work(&self, worker: usize, idle_timeout: Option<Duration>) -> WorkerAction {
        let mut st = self.lock();
        loop {
            if st.stopped {
                return WorkerAction::Stop;
            }
            if let Some(req) = Self::pop_urgent_locked(&mut st) {
                return match req {
                    GenReq::Stop => WorkerAction::Stop,
                    other => WorkerAction::Urgent(other),
                };
            }
            if let Some(pos) = Self::claim_locked(&mut st, worker) {
                return WorkerAction::Pregen(pos);
            }
            match idle_timeout {
                Some(dur) => {
                    let (guard, res) = self
                        .cond
                        .wait_timeout(st, dur)
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                    if res.timed_out() {
                        // Re-check once after timeout before declaring idle.
                        if st.stopped {
                            return WorkerAction::Stop;
                        }
                        if let Some(req) = Self::pop_urgent_locked(&mut st) {
                            return match req {
                                GenReq::Stop => WorkerAction::Stop,
                                other => WorkerAction::Urgent(other),
                            };
                        }
                        if let Some(pos) = Self::claim_locked(&mut st, worker) {
                            return WorkerAction::Pregen(pos);
                        }
                        return WorkerAction::IdleTimeout;
                    }
                }
                None => {
                    st = self.cond.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

/// Queue order for one adjacent pregeneration tile: a stable sort by residue class modulo
/// `PREGEN_GUARD_CHUNKS + 1` on each axis. Distinct chunks sharing a residue class differ by
/// a multiple of the stride on at least one axis, so their Chebyshev distance exceeds the
/// guard band — the front of the queued tile is a cohort idle workers can all claim at once,
/// while the remaining chunks follow in later cohorts as frontiers release. Intra-cohort
/// order is the caller's original order. Claim-time exclusion is unchanged.
fn tile_queue_order(positions: &[ChunkPos]) -> Vec<ChunkPos> {
    let stride = PREGEN_GUARD_CHUNKS + 1;
    let mut ordered: Vec<ChunkPos> = positions.to_vec();
    ordered.sort_by_key(|p| (p.x.rem_euclid(stride), p.z.rem_euclid(stride)));
    ordered
}

fn chebyshev(a: ChunkPos, b: ChunkPos) -> i32 {
    (a.x - b.x).abs().max((a.z - b.z).abs())
}

#[allow(clippy::too_many_arguments)]
fn worker(
    cache: Arc<GenCache>,
    preset: &'static str,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    level_min_y: i32,
    level_height: i32,
    old_chunks: Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    flat: Option<Arc<ResolvedFlat>>,
    pregen: Arc<PregenDispatch>,
    index: usize,
    resp: Sender<GenResp>,
    cancel: Arc<AtomicBool>,
) {
    let seed = cache.seed;
    // Build `GenDriver` lazily on the first generation request so pregenerated
    // worlds and untouched dimensions (e.g. Nether/End) pay zero worker memory
    // and zero startup cost.
    let mut driver: Option<GenDriver> = None;
    let mut idle = IdleReclaim::default();
    loop {
        match pregen.take_work(index, idle.timeout()) {
            WorkerAction::Stop => return,
            WorkerAction::IdleTimeout => {
                // `handle_idle_timeout` drops the retained driver before
                // trimming at the reclaim stage (the last wakeup before
                // parking); `ensure_worker_driver` rebuilds it lazily on
                // the next burst.
                handle_idle_timeout(&mut idle, &mut driver, crate::trim_thread_allocator);
            }
            WorkerAction::Urgent(req) => {
                idle.on_work();
                match req {
                    GenReq::Stop => return,
                    GenReq::Generate(_) if cancel.load(Ordering::Acquire) => {}
                    GenReq::PrepareCarvers(pos, latch) => {
                        let _guard = LatchGuard(latch);
                        if !cancel.load(Ordering::Acquire) && flat.is_none() {
                            let d = ensure_worker_driver(
                                &mut driver,
                                &cache,
                                preset,
                                &data,
                                level_min_y,
                                level_height,
                                &old_chunks,
                                seed,
                            );
                            let _ = d.ensure(pos, mc_worldgen::chunkgen::ChunkStatus::Carvers);
                        }
                    }
                    GenReq::DecoratePass(pos, latch) => {
                        let _guard = LatchGuard(latch);
                        if !cancel.load(Ordering::Acquire) && flat.is_none() {
                            let d = ensure_worker_driver(
                                &mut driver,
                                &cache,
                                preset,
                                &data,
                                level_min_y,
                                level_height,
                                &old_chunks,
                                seed,
                            );
                            let _ = d.decorate_pass_only(pos);
                        }
                    }
                    GenReq::DecorateDagNode(mut u, dag) => {
                        // LIFO inline handoff: when finishing node `u` unlocks dependent(s),
                        // immediately continue executing the first ready dependent on this
                        // thread (zero lock/condvar round-trip, warm L1/L2 on adjacent 3×3
                        // chunks) while pushing any additional ready dependents in one batch.
                        loop {
                            let _guard = LatchGuard(dag.latch.clone());
                            let cancelled = cancel.load(Ordering::Acquire);
                            if !cancelled && flat.is_none() {
                                let d = ensure_worker_driver(
                                    &mut driver,
                                    &cache,
                                    preset,
                                    &data,
                                    level_min_y,
                                    level_height,
                                    &old_chunks,
                                    seed,
                                );
                                let _ = d.decorate_pass_only(dag.positions[u]);
                            }
                            let mut next_inline: Option<usize> = None;
                            let mut to_push: SmallVec<[GenReq; 8]> = SmallVec::new();
                            for &v in &dag.dependents[u] {
                                if dag.in_degree[v].fetch_sub(1, Ordering::AcqRel) == 1 {
                                    if next_inline.is_none() {
                                        next_inline = Some(v);
                                    } else {
                                        to_push.push(GenReq::DecorateDagNode(v, dag.clone()));
                                    }
                                }
                            }
                            if !to_push.is_empty() {
                                dag.dispatch.push_urgent_batch(to_push);
                            }
                            if let Some(next_u) = next_inline {
                                u = next_u;
                                continue;
                            }
                            break;
                        }
                    }
                    GenReq::Generate(pos) => {
                        if let Some(ref flat) = flat {
                            let (chunk, spawn_biome) = generate_flat_chunk(pos, flat);
                            let _ = resp.send(GenResp::Generated {
                                chunk,
                                entities: Vec::new(),
                                spawn_biome,
                            });
                        } else {
                            let d = ensure_worker_driver(
                                &mut driver,
                                &cache,
                                preset,
                                &data,
                                level_min_y,
                                level_height,
                                &old_chunks,
                                seed,
                            );
                            answer(d, pos, &resp);
                        }
                    }
                }
            }
            WorkerAction::Pregen(pos) => {
                idle.on_work();
                if !cancel.load(Ordering::Acquire) {
                    if let Some(ref flat) = flat {
                        let (chunk, spawn_biome) = generate_flat_chunk(pos, flat);
                        let _ = resp.send(GenResp::Generated {
                            chunk,
                            entities: Vec::new(),
                            spawn_biome,
                        });
                    } else {
                        let d = ensure_worker_driver(
                            &mut driver,
                            &cache,
                            preset,
                            &data,
                            level_min_y,
                            level_height,
                            &old_chunks,
                            seed,
                        );
                        answer(d, pos, &resp);
                    }
                }
                pregen.release(index);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ensure_worker_driver<'a>(
    slot: &'a mut Option<GenDriver>,
    cache: &Arc<GenCache>,
    preset: &'static str,
    data: &Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    level_min_y: i32,
    level_height: i32,
    old_chunks: &Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    seed: i64,
) -> &'a mut GenDriver {
    slot.get_or_insert_with(|| {
        let mut d = GenDriver::new(cache.clone(), preset, data.clone(), level_min_y, level_height)
            .with_old_chunks(old_chunks.clone());
        // `StructureTemplate.placeInWorld`'s per-piece shape pass
        // (`StructureTemplate`) runs this crate's block-shape
        // dispatch over the proto-chunk region.
        d.set_shape_updater(Some(std::sync::Arc::new(
            crate::worldgen_shape::HostShapeUpdater::new(
                crate::worldgen_shape::preset_dimension(preset),
                seed,
            ),
        )));
        d
    })
}

/// Generates `pos` and sends its answer to the tick thread.
fn answer(driver: &mut GenDriver, pos: ChunkPos, resp: &Sender<GenResp>) {
    let result = driver.generate_with(pos, |proto, _, references| {
        (
            proto_to_chunk_with_references(pos, proto, references),
            generated_entities(proto),
        )
    });
    let msg = match result {
        Ok(((chunk, entities), spawn_biome)) => GenResp::Generated {
            chunk,
            entities,
            spawn_biome,
        },
        Err(error) => GenResp::Failed { pos, error },
    };
    let _ = resp.send(msg);
}

struct SharedMaintEntry {
    id: u64,
    cache: Weak<GenCache>,
    pending: Weak<AtomicU64>,
    deregistered: Arc<AtomicBool>,
    round_lock: Arc<Mutex<()>>,
}

/// Process-wide singleton running the single shared `gen-cache-maint` thread across all
/// dimensions (`EM5`), avoiding N idle maintenance threads for Overworld/Nether/End/plugin worlds.
struct SharedMaint {
    next_id: AtomicU64,
    entries: Mutex<Vec<SharedMaintEntry>>,
    cond: Condvar,
}

impl SharedMaint {
    fn global() -> &'static Self {
        static INSTANCE: OnceLock<SharedMaint> = OnceLock::new();
        static THREAD_STARTED: std::sync::Once = std::sync::Once::new();
        let maint = INSTANCE.get_or_init(|| SharedMaint {
            next_id: AtomicU64::new(1),
            entries: Mutex::new(Vec::new()),
            cond: Condvar::new(),
        });
        THREAD_STARTED.call_once(|| {
            std::thread::Builder::new()
                .name("gen-cache-maint".into())
                .spawn(move || {
                    beichen_profiler::register_current_thread("gen-cache-maint");
                    maint.run_loop();
                })
                .expect("spawn shared gen-cache-maint");
        });
        maint
    }

    fn register(
        &self,
        cache: Weak<GenCache>,
        pending: Weak<AtomicU64>,
    ) -> (u64, Arc<AtomicBool>, Arc<Mutex<()>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let deregistered = Arc::new(AtomicBool::new(false));
        let round_lock = Arc::new(Mutex::new(()));
        {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries.push(SharedMaintEntry {
                id,
                cache,
                pending,
                deregistered: deregistered.clone(),
                round_lock: round_lock.clone(),
            });
        }
        self.cond.notify_all();
        (id, deregistered, round_lock)
    }

    fn unregister(&self, id: u64) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| e.id != id);
    }

    fn notify(&self) {
        self.cond.notify_all();
    }

    fn run_loop(&self) {
        const IDLE_POLL: Duration = Duration::from_millis(500);
        let mut did_work_last = false;
        loop {
            let snapshot: Vec<(Arc<GenCache>, Arc<AtomicU64>, Arc<AtomicBool>, Arc<Mutex<()>>)> = {
                let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                entries.retain(|e| !e.deregistered.load(Ordering::Acquire) && e.cache.strong_count() > 0);
                if entries.is_empty() {
                    if did_work_last {
                        drop(entries);
                        crate::trim_thread_allocator();
                        did_work_last = false;
                        entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                        if !entries.is_empty() {
                            continue;
                        }
                    }
                    let _guard = self.cond.wait(entries).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let mut any_pregen = false;
                let mut any_work = false;
                let mut live = Vec::with_capacity(entries.len());
                for e in entries.iter() {
                    if let (Some(c), Some(p)) = (e.cache.upgrade(), e.pending.upgrade()) {
                        if c.is_pregen_mode() {
                            any_pregen = true;
                        }
                        let rep = c.memory_report();
                        if p.load(Ordering::Relaxed) > 0
                            || rep.hot_cores > 0
                            || rep.packed_cores > 0
                            || rep.spilled_cores > 0
                        {
                            any_work = true;
                        }
                        live.push((c, p, e.deregistered.clone(), e.round_lock.clone()));
                    }
                }
                let period = if any_pregen {
                    PREGEN_MAINTAIN_PERIOD
                } else if any_work {
                    MAINTAIN_PERIOD
                } else {
                    IDLE_POLL
                };
                if !any_work && did_work_last {
                    drop(entries);
                    crate::trim_thread_allocator();
                    did_work_last = false;
                    let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = self
                        .cond
                        .wait_timeout(entries, period)
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let _ = self
                    .cond
                    .wait_timeout(entries, period)
                    .unwrap_or_else(|e| e.into_inner());
                live
            };

            let poi_total = crate::poi::resident_sections_total();
            let mut ran_any = false;
            for (cache, pending, deregistered, round_lock) in snapshot {
                let _round = round_lock.lock().unwrap_or_else(|e| e.into_inner());
                if deregistered.load(Ordering::Acquire) {
                    continue;
                }
                if pending.load(Ordering::Relaxed) > 0 {
                    cache.note_activity();
                }
                let rep = cache.memory_report();
                if pending.load(Ordering::Relaxed) == 0
                    && rep.hot_cores == 0
                    && rep.packed_cores == 0
                    && rep.spilled_cores == 0
                {
                    continue;
                }
                cache.publish_poi_sections(poi_total);
                cache.maintain(usize::MAX, Some(MAINTAIN_BUDGET));
                ran_any = true;
            }
            if ran_any {
                did_work_last = true;
            }
        }
    }
}

/// Compute the deduplicated, phase-strided terrain (`Carvers`, `tile ⊕ 2`) and decoration-centre
/// (`tile ⊕ 1`) wave lists for a pregeneration tile (`EG4` / `ET3`). Callers can pass these
/// directly to [`ChunkGenerator::dispatch_carvers`] and [`ChunkGenerator::dispatch_decorate_dag`]
/// to saturate all workers without `PREGEN_GUARD_CHUNKS` throttling.
pub fn collect_tile_waves(tile: &[ChunkPos]) -> (Vec<ChunkPos>, Vec<ChunkPos>) {
    let mut seen_carvers: FxHashSet<ChunkPos> =
        FxHashSet::with_capacity_and_hasher(tile.len() * 4, Default::default());
    let mut carvers = Vec::with_capacity(tile.len() * 4);
    let mut seen_deco: FxHashSet<ChunkPos> =
        FxHashSet::with_capacity_and_hasher(tile.len() * 2, Default::default());
    let mut deco = Vec::with_capacity(tile.len() * 2);
    for &p in tile {
        for dz in -2..=2 {
            for dx in -2..=2 {
                let q = ChunkPos::new(p.x + dx, p.z + dz);
                if seen_carvers.insert(q) {
                    carvers.push(q);
                }
            }
        }
        for dz in -1..=1 {
            for dx in -1..=1 {
                let c = ChunkPos::new(p.x + dx, p.z + dz);
                if seen_deco.insert(c) {
                    deco.push(c);
                }
            }
        }
    }
    carvers.sort_unstable_by_key(|p| (mc_worldgen::chunkgen::deco_phase(*p), p.z, p.x));
    (carvers, deco)
}

struct WindowLightWorld<'a> {
    chunks: &'a mut FxHashMap<ChunkPos, Chunk>,
}

impl LightWorld for WindowLightWorld<'_> {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos)
    }

    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&pos)
    }
}

struct GridLightWorld {
    x0: i32,
    z0: i32,
    w: usize,
    h: usize,
    slots: Vec<Option<Chunk>>,
}

#[allow(dead_code)]
impl GridLightWorld {
    #[inline]
    fn new(x0: i32, z0: i32, w: usize, h: usize) -> Self {
        let mut slots = Vec::with_capacity(w * h);
        slots.resize_with(w * h, || None);
        Self { x0, z0, w, h, slots }
    }

    #[inline(always)]
    fn idx(&self, pos: ChunkPos) -> Option<usize> {
        let dx = pos.x.wrapping_sub(self.x0) as u32;
        let dz = pos.z.wrapping_sub(self.z0) as u32;
        if (dx as usize) < self.w && (dz as usize) < self.h {
            Some(dz as usize * self.w + dx as usize)
        } else {
            None
        }
    }

    #[inline]
    fn insert(&mut self, pos: ChunkPos, chunk: Chunk) {
        if let Some(i) = self.idx(pos) {
            self.slots[i] = Some(chunk);
        }
    }

    #[inline]
    fn take(&mut self, pos: ChunkPos) -> Option<Chunk> {
        self.idx(pos).and_then(|i| self.slots[i].take())
    }
}

impl LightWorld for GridLightWorld {
    #[inline(always)]
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.idx(pos).and_then(|i| self.slots[i].as_ref())
    }

    #[inline(always)]
    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.idx(pos).and_then(|i| self.slots[i].as_mut())
    }
}

#[allow(dead_code)]
fn relight_grid_window(world: &mut GridLightWorld, order: &[ChunkPos], has_sky_light: bool) {
    for chunk in world.slots.iter_mut().flatten() {
        chunk.light.fill_with(Default::default);
        if has_sky_light {
            chunk.ensure_sky_sources();
        }
    }
    let mut light = LevelLightEngine::new(true, has_sky_light);
    light.set_track_dirty(false);
    for &pos in order {
        if world.chunk(pos).is_some() {
            light.initialize_chunk(world, pos, false);
        }
    }
    while light.has_light_work() {
        light.run_updates(world);
    }
    for chunk in world.slots.iter_mut().flatten() {
        chunk.light_correct = true;
    }
}

/// Settle sky + block light across a self-contained window of chunks off the tick thread (`EG4`).
///
/// Clears previously settled layers, initializes every present chunk in exact `order` with
/// `track_dirty = false` (using zero-alloc `LightData::Filled(15)` full-sky shortcuts), runs
/// `LevelLightEngine` to completion, and marks `chunk.light_correct = true` on every chunk.
/// 100% bit-exact with vanilla `ThreadedLevelLightEngine`.
pub fn relight_chunk_window(
    chunks: &mut FxHashMap<ChunkPos, Chunk>,
    order: &[ChunkPos],
    has_sky_light: bool,
) {
    if chunks.is_empty() {
        return;
    }
    // A reloaded lit chunk defers building its sky sources. A fresh proto
    // already has them. Make the whole offline window equally ready before
    // the first border reads its neighbour, not as the flood reaches it.
    let (mut x0, mut x1, mut z0, mut z1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    for (&pos, chunk) in chunks.iter_mut() {
        x0 = x0.min(pos.x);
        x1 = x1.max(pos.x);
        z0 = z0.min(pos.z);
        z1 = z1.max(pos.z);
        if has_sky_light {
            chunk.ensure_sky_sources();
        }
    }
    let w = (x1 - x0 + 1).max(0) as usize;
    let h = (z1 - z0 + 1).max(0) as usize;
    let dense_ok = w.saturating_mul(h) <= chunks.len().saturating_mul(4).max(256);
    if dense_ok {
        let out = {
            let chunks_ref = &*chunks;
            mc_world::light::offline::OfflineLightGrid::new(
                x0,
                x1,
                z0,
                z1,
                order,
                has_sky_light,
                1,
                |p| chunks_ref.get(&p),
            )
            .map(|grid| {
                let mut part = grid.run_sequential();
                grid.collect_save_lights(std::slice::from_mut(&mut part), x0, x1, z0, z1)
            })
        };
        if let Some(lights) = out {
            for (pos, light) in lights {
                if let Some(chunk) = chunks.get_mut(&pos) {
                    chunk.light = light;
                    chunk.light_correct = true;
                }
            }
            return;
        }
    }
    for chunk in chunks.values_mut() {
        chunk.light.fill_with(Default::default);
    }
    let mut world = WindowLightWorld { chunks };
    let mut light = LevelLightEngine::new(true, has_sky_light);
    light.set_track_dirty(false);
    for &pos in order {
        if world.chunks.contains_key(&pos) {
            light.initialize_chunk(&mut world, pos, false);
        }
    }
    while light.has_light_work() {
        light.run_updates(&mut world);
    }
    for chunk in world.chunks.values_mut() {
        chunk.light_correct = true;
    }
}

/// Parallel exact variant of [`relight_chunk_window`] over a bounded save rectangle
/// `[save_x0..=save_x1] × [save_z0..=save_z1]` whose 1-chunk halo (`save ⊕ 1`) is
/// already present in `chunks`.
///
/// Uses [`mc_world::light::offline::OfflineLightGrid`] to partition `save ⊕ 1` into
/// disjoint sub-rectangles with zero halo duplication, zero `Chunk::light_shell_clone()`,
/// and zero HashMap bookkeeping, exchanging only cross-seam `BorderRay`s in parallel
/// rounds to produce 100% bit-exact `SkyLight` and `BlockLight` layers.
pub fn relight_chunk_window_parallel(
    chunks: &mut FxHashMap<ChunkPos, Chunk>,
    save_x0: i32,
    save_x1: i32,
    save_z0: i32,
    save_z1: i32,
    order: &[ChunkPos],
    has_sky_light: bool,
    threads: usize,
) -> bool {
    let w = (save_x1 - save_x0 + 1).max(0) as usize;
    let h = (save_z1 - save_z0 + 1).max(0) as usize;
    let total_save = w * h;
    if threads <= 1 || total_save < 32 {
        relight_chunk_window(chunks, order, has_sky_light);
        return false;
    }

    // Ensure every chunk in the window has populated `sky_sources` before sharing
    // read-only references across relight workers.
    if has_sky_light {
        let missing: Vec<ChunkPos> = chunks
            .iter()
            .filter_map(|(&p, c)| (!c.sky_sources.is_populated()).then_some(p))
            .collect();
        if missing.len() >= 16 {
            use rayon::prelude::*;
            let chunks_ref = &*chunks;
            let computed: Vec<(ChunkPos, SkyLightSources)> = missing
                .par_iter()
                .filter_map(|&p| chunks_ref.get(&p).map(|c| (p, SkyLightSources::fill_from_new(c))))
                .collect();
            for (p, src) in computed {
                if let Some(c) = chunks.get_mut(&p) {
                    c.sky_sources = src;
                }
            }
        } else {
            for p in missing {
                if let Some(c) = chunks.get_mut(&p) {
                    c.ensure_sky_sources();
                }
            }
        }
    }

    let ctx_x0 = save_x0 - 1;
    let ctx_x1 = save_x1 + 1;
    let ctx_z0 = save_z0 - 1;
    let ctx_z1 = save_z1 + 1;
    let target_parts = threads.min(((w + 2) * (h + 2) / 16).max(1)).min(16);

    let results: Option<Vec<(ChunkPos, Box<[mc_world::light::SectionLight]>)>> = {
        use rayon::prelude::*;
        let chunks_ref = &*chunks;
        mc_world::light::offline::OfflineLightGrid::new(
            ctx_x0,
            ctx_x1,
            ctx_z0,
            ctx_z1,
            order,
            has_sky_light,
            target_parts,
            |p| chunks_ref.get(&p),
        )
        .map(|grid| {
            let nparts = grid.num_parts();
            let mut parts: Vec<mc_world::light::offline::OfflineLightPart> = (0..nparts)
                .into_par_iter()
                .map(|pid| grid.init_part(pid))
                .collect();

            // Block light parallel rounds (skip immediately when no emitters exist).
            if parts.iter().any(|p| p.has_block_work()) {
                loop {
                    parts.par_iter_mut().for_each(|p| p.drain_block(&grid));
                    if nparts <= 1 {
                        break;
                    }
                    let mut inbox: Vec<Vec<mc_world::light::offline::BorderRay>> =
                        vec![Vec::new(); nparts];
                    let mut any = false;
                    for p in &mut parts {
                        for r in p.take_out_rays() {
                            inbox[r.target_part as usize].push(r);
                            any = true;
                        }
                    }
                    if !any {
                        break;
                    }
                    parts
                        .par_iter_mut()
                        .zip(inbox.par_iter())
                        .for_each(|(p, rays)| p.apply_border_rays::<false>(&grid, rays));
                }
            }

            // Sky light parallel rounds.
            if has_sky_light && parts.iter().any(|p| p.has_sky_work()) {
                loop {
                    parts.par_iter_mut().for_each(|p| p.drain_sky(&grid));
                    if nparts <= 1 {
                        break;
                    }
                    let mut inbox: Vec<Vec<mc_world::light::offline::BorderRay>> =
                        vec![Vec::new(); nparts];
                    let mut any = false;
                    for p in &mut parts {
                        for r in p.take_out_rays() {
                            inbox[r.target_part as usize].push(r);
                            any = true;
                        }
                    }
                    if !any {
                        break;
                    }
                    parts
                        .par_iter_mut()
                        .zip(inbox.par_iter())
                        .for_each(|(p, rays)| p.apply_border_rays::<true>(&grid, rays));
                }
            }

            grid.collect_save_lights(&mut parts, save_x0, save_x1, save_z0, save_z1)
        })
    };

    let Some(lit) = results else {
        relight_chunk_window(chunks, order, has_sky_light);
        return false;
    };
    for (pos, light) in lit {
        if let Some(chunk) = chunks.get_mut(&pos) {
            chunk.light = light;
            chunk.light_correct = true;
        }
    }
    true
}

/// Convert a generated proto chunk into the server's chunk model
/// (`ChunkStatusTasks.full` + `LevelChunk(Level, ProtoChunk, …)`'s data
/// transfer): packed sections, the four FINAL heightmaps, block entities,
/// `ChunkSkyLightSources`. Light layers start empty — the tick thread's
/// existing `run_light_init` floods them (`INITIALIZE_LIGHT`/`LIGHT`).
pub fn proto_to_chunk(pos: ChunkPos, proto: &FeatureChunk) -> Chunk {
    proto_to_chunk_with_references(pos, proto, &proto.structure.references)
}

fn proto_to_chunk_with_references(
    pos: ChunkPos,
    proto: &FeatureChunk,
    references: &FxHashMap<String, Vec<i64>>,
) -> Chunk {
    proto_to_chunk_with_references_inner(pos, proto, references, true)
}

fn proto_to_chunk_with_references_inner(
    pos: ChunkPos,
    proto: &FeatureChunk,
    references: &FxHashMap<String, Vec<i64>>,
    populate_sky_sources: bool,
) -> Chunk {
    // The proto's own section shape is the level's height range
    // (`NoiseChunk`/`ProtoChunkSections` carry the dimension type's
    // min_y/height): the overworld -64..320, nether/end 0..256.
    let range = mc_world::chunk::HeightRange {
        min_y: proto.sections.min_y,
        height: proto.sections.height as usize,
    };
    let mut chunk = Chunk::new(pos, range);
    // Sections: `LevelChunkSection`s from the proto's global-id arrays.
    for i in 0..range.section_count() {
        let biome_src = proto.sections.biome_section(i);
        let biomes = PalettedContainer::from_quart_biomes(biome_src);
        let sec = match proto.sections.raw_section_opt(i) {
            Some(states) => {
                if populate_sky_sources {
                    Section::from_yzx_slice_fused(states, biomes)
                } else {
                    Section::from_yzx_slice_first_seen(states, biomes)
                }
            }
            None => {
                // Lazy unallocated proto section (`FG8`): guaranteed all-air (`0`), skip 4,096-u16 scan.
                if let Some(biome_id) = biomes.single_value() {
                    if biome_id == 0 {
                        continue;
                    }
                    chunk.set_section(i, Some(Section::intern_uniform(0, biome_id)));
                    continue;
                }
                Section::new(PalettedContainer::new(ContainerKind::Blocks, 0), biomes)
            }
        };
        // A `LevelChunkSection` always owns a biome container — an all-air
        // section still carries its biomes (spawn checks, the biome packet,
        // and the stored chunk need them). Skip only a *fully* empty section.
        if sec.states.single_value() == Some(0) && sec.biomes.single_value() == Some(0) {
            continue;
        }
        chunk.set_section(i, Some(sec.into_shared_arc()));
    }
    // Heightmaps: prime from the proto's live maps, then pack
    // (`Heightmap.setRawData` semantics).
    for (map, kind) in [
        (mc_worldgen::structure::HeightmapType::WorldSurface, HeightmapKind::WorldSurface),
        (mc_worldgen::structure::HeightmapType::OceanFloor, HeightmapKind::OceanFloor),
        (mc_worldgen::structure::HeightmapType::MotionBlocking, HeightmapKind::MotionBlocking),
        (
            mc_worldgen::structure::HeightmapType::MotionBlockingNoLeaves,
            HeightmapKind::MotionBlockingNoLeaves,
        ),
    ] {
        let Some(values) = proto.heightmaps.primed_values(map) else {
            continue;
        };
        chunk.set_heightmap_values(kind, values);
    }
    // Block entities (structure chests/dispensers/spawners). Sorted by
    // position so the chunk packet bytes are deterministic.
    let mut block_entities: Vec<_> = proto.block_entities.iter().collect();
    block_entities.sort_by_key(|(p, _)| (p.y, p.z, p.x));
    for (pos, tag) in block_entities {
        if !chunk.block_entities.iter().any(|(p, _)| p == pos) {
            chunk.block_entities.push((*pos, tag.clone()));
            chunk.assign_block_entity_id(*pos);
        }
    }
    // `LevelChunk(Level, ProtoChunk, …)` copies the proto's per-section
    // `postProcessing` lists (LevelChunk); insertion order is
    // kept, which is the replay order within a section.
    for &(x, y, z) in &proto.sections.post_processing {
        chunk.mark_post_processing(BlockPos::new(x, y, z));
    }
    // `ProtoChunkTicks` → the chunk's block ticks. A leaf a feature placed schedules its distance update,
    // `ticks.scheduleTick(pos, this, 1)` (LeavesBlock), into the proto chunk (WorldGenRegion);
    // the level takes it over when the chunk is installed. Priority NORMAL (0).
    for &pos in &proto.pending_leaf_ticks {
        let state = proto.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize);
        chunk.block_ticks.push(mc_world::chunk::SavedTick {
            name: state.block().name().to_string(),
            pos,
            delay: 1,
            priority: 0,
            extra: None,
        });
    }
    // The fluid ticks worldgen scheduled: `scheduleTick(pos, fluid, 0)` (SpringFeature, GeodeFeature,
    // StructurePiece), NORMAL priority. The fluid is the proto's fluid at the position; a position whose
    // fluid is gone or is not one of this build's fluids schedules nothing.
    for &pos in &proto.pending_fluid_ticks {
        let state = proto.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize);
        let physics = state.physics();
        if !physics.has_fluid {
            continue;
        }
        let Some(name) = crate::fluid::FluidKind::from_id(physics.fluid_type).and_then(|f| f.name()) else {
            continue;
        };
        chunk.fluid_ticks.push(mc_world::chunk::SavedTick {
            name: name.to_string(),
            pos,
            delay: 0,
            priority: 0,
            extra: None,
        });
    }
    // `SerializableChunkData.packStructureData`: only materialize `chunk.extra["structures"]`
    // when this chunk carries non-empty structure references (`EG10`). Both `chunk_to_nbt` and
    // `write_chunk_nbt_bytes` synthesize the canonical empty `{starts:{}, References:{}}` on save.
    if references.values().any(|keys| !keys.is_empty()) {
        chunk.extra.insert("structures", mc_nbt::Tag::Compound(structures_nbt(references)));
    }
    // `ChunkSkyLightSources.fillFrom(chunk)` (`ChunkStatusTasks.initializeLight`).
    // Pregen defers this until after post-process replay so it is computed once in parallel.
    if populate_sky_sources {
        chunk.sky_sources = SkyLightSources::fill_from_new(&chunk);
    }
    // Generated chunks must be saved (vanilla `markUnsaved` on generation).
    chunk.set_dirty(true);
    chunk
}

/// `SerializableChunkData.packStructureData` for a generated chunk: `References` holds, per structure id,
/// the referencing chunk keys as a `LongArray` (`ChunkPos.asLong`), empty entries skipped
/// (SerializableChunkData). `starts` is written empty.
///
/// Starts are not written: a `StructureStart.createTag` record carries its pieces in `Children`, and this
/// port has no piece serializer. A start record without them is malformed (vanilla reads it as an invalid
/// start), so no start is stored. The loader recomputes starts from the seed (`load_structure_starts`).
fn structures_nbt(connected: &FxHashMap<String, Vec<i64>>) -> mc_nbt::Compound {
    let mut references = mc_nbt::Compound::new();
    let mut ordered: Vec<_> = connected.iter().filter(|(_, keys)| !keys.is_empty()).collect();
    ordered.sort_unstable_by_key(|(id, _)| *id);
    for (id, keys) in ordered {
        references.put_long_array(id.as_str(), keys.clone());
    }
    let mut out = mc_nbt::Compound::new();
    out.insert("starts", mc_nbt::Tag::Compound(mc_nbt::Compound::new()));
    out.insert("References", mc_nbt::Tag::Compound(references));
    out
}

/// The structure entities a generated chunk carries
/// (`ChunkStatusTasks.postLoadProtoChunk` → `addWorldGenChunkEntities`): the
/// decoded payload shape `PersistentEntitySectionManager` instantiates.
fn generated_entities(proto: &FeatureChunk) -> Vec<mc_nbt::Compound> {
    let mut out = Vec::with_capacity(proto.entities.len());
    for e in &proto.entities {
        let mut tag = e.nbt.clone().unwrap_or_default();
        tag.insert("id", mc_nbt::Tag::String(e.type_id.clone()));
        tag.insert(
            "Pos",
            mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![
                mc_nbt::Tag::Double(e.x),
                mc_nbt::Tag::Double(e.y),
                mc_nbt::Tag::Double(e.z),
            ])),
        );
        out.push(tag);
    }
    out
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn pregen_explicit_zero_threads_uses_every_available_core() {
        assert_eq!(GenerateSpec::resolve_threads(0),
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get));
        assert_eq!(GenerateSpec::resolve_threads(1), 1);
        assert_eq!(GenerateSpec::resolve_threads(4), 4);
        assert!(GenerateSpec::default_threads() >= 1);
    }

    #[test]
    fn warming_the_biome_probe_leaves_the_structure_driver_cold() {
        let warm = LocatorHandle::standalone(332303982, "overworld", None, -64, 384);
        let cold = LocatorHandle::standalone(332303982, "overworld", None, -64, 384);
        warm.prewarm_biome_probe();
        assert!(warm.biome_probe.lock().unwrap().is_some());
        assert!(warm.slot.lock().unwrap().is_none());
        for (x, y, z) in [(0, 0, 0), (227, 18, -251), (-304, -12, 113)] {
            assert_eq!(warm.uncached_noise_biome(x, y, z), cold.uncached_noise_biome(x, y, z));
        }
    }

    /// Two pregeneration chunks closer than the guard band are never generated together: a second worker takes the
    /// distant request, and the adjacent one waits until the frontier it borders is released.
    #[test]
    fn pregen_claims_keep_the_guard_band_apart() {
        let dispatch = PregenDispatch::new(2);
        let far = ChunkPos::new(2 * PREGEN_GUARD_CHUNKS + 2, 0);
        dispatch.push(ChunkPos::new(0, 0));
        dispatch.push(ChunkPos::new(1, 0));
        dispatch.push(far);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(0, 0)));
        assert_eq!(dispatch.claim(1), Some(far), "the adjacent request is passed over");
        dispatch.release(0);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(1, 0)), "a released frontier admits its neighbour");
        dispatch.release(0);
        dispatch.push(ChunkPos::new(far.x - 3, 0));
        assert_eq!(dispatch.claim(0), None, "a request beside another worker's chunk waits for it");
        dispatch.release(1);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(far.x - 3, 0)), "and runs once that chunk is released");
    }

    /// Urgent work preempts eligible pregen at claim time and urgent jobs stay FIFO.
    #[test]
    fn urgent_work_preempts_pregen_and_stays_fifo() {
        let dispatch = PregenDispatch::new(1);
        dispatch.push(ChunkPos::new(100, 0));
        assert!(dispatch.push_urgent(GenReq::Generate(ChunkPos::new(1, 1))));
        assert!(dispatch.push_urgent(GenReq::Generate(ChunkPos::new(2, 2))));
        match dispatch.take_work(0, None) {
            WorkerAction::Urgent(GenReq::Generate(p)) => assert_eq!(p, ChunkPos::new(1, 1)),
            _ => panic!("first urgent job must be taken before eligible pregen"),
        }
        match dispatch.take_work(0, None) {
            WorkerAction::Urgent(GenReq::Generate(p)) => assert_eq!(p, ChunkPos::new(2, 2)),
            _ => panic!("urgent jobs must stay FIFO"),
        }
        match dispatch.take_work(0, None) {
            WorkerAction::Pregen(p) => assert_eq!(p, ChunkPos::new(100, 0)),
            _ => panic!("pregen runs once urgent work drains"),
        }
    }

    /// Cancellation removes exactly the still-queued individual jobs for a position:
    /// active work and explicit batch helpers are retained, repeat cancels find nothing.
    #[test]
    fn cancelling_queued_jobs_is_exact_and_retains_active_and_batch_work() {
        let dispatch = PregenDispatch::new(1);
        let active_pos = ChunkPos::new(100, 0);
        let pregen_pos = ChunkPos::new(0, 0);
        let urgent_pos = ChunkPos::new(50, 0);
        assert!(dispatch.push(active_pos));
        assert!(dispatch.push(pregen_pos));
        assert!(dispatch.push_urgent(GenReq::Generate(urgent_pos)), "new urgent job is counted");
        assert_eq!(dispatch.claim(0), Some(active_pos));
        assert_eq!(dispatch.cancel_queued(active_pos), 0, "active work is retained");
        assert_eq!(dispatch.cancel_queued(pregen_pos), 1);
        assert_eq!(dispatch.cancel_queued(pregen_pos), 0, "second cancel finds nothing");
        assert_eq!(dispatch.cancel_queued(urgent_pos), 1);
        assert_eq!(dispatch.cancel_queued(ChunkPos::new(7, 7)), 0, "unknown position");
        let latch = BatchLatch::new(1);
        let helper_pos = ChunkPos::new(9, 9);
        dispatch.push_urgent_batch([GenReq::PrepareCarvers(helper_pos, latch.clone())]);
        assert_eq!(dispatch.cancel_queued(helper_pos), 0, "batch helpers are explicit work, retained");
        assert!(!latch.is_done());
        let st = dispatch.lock();
        assert_eq!(st.urgent.len(), 1, "only the batch helper remains queued");
        assert_eq!(st.cancelled, 2);
        assert!(st.pregen_queued.is_empty());
    }

    /// Duplicate demand coalesces across both queues; an urgent request upgrades a
    /// queued pregen job in place instead of counting a second job.
    #[test]
    fn duplicate_demand_coalesces_and_urgent_upgrades_queued_pregen() {
        let dispatch = PregenDispatch::new(1);
        let pos = ChunkPos::new(3, 3);
        assert!(dispatch.push(pos));
        assert!(!dispatch.push(pos), "duplicate pregen demand coalesced");
        assert!(!dispatch.push_urgent(GenReq::Generate(pos)), "upgrade is not newly counted");
        {
            let st = dispatch.lock();
            assert!(st.pregen_queued.is_empty(), "job upgraded out of the pregen queue");
            assert_eq!(st.urgent.len(), 1);
        }
        assert!(!dispatch.push_urgent(GenReq::Generate(pos)), "duplicate urgent demand coalesced");
        assert!(!dispatch.push(pos), "pregen duplicate of a queued urgent job coalesced");
        assert_eq!(dispatch.cancel_queued(pos), 1, "one coalesced job, removed once");
        assert!(dispatch.lock().urgent.is_empty());
    }

    /// An adjacent tile fronts a guard-spaced cohort (workers claim concurrently with
    /// exclusion intact) and a wholly adjacent tile never overlaps in flight.
    #[test]
    fn adjacent_tile_front_loads_a_guard_spaced_cohort() {
        let dispatch = PregenDispatch::new(3);
        let mut tile = Vec::new();
        for x in 0..12 {
            for z in 0..12 {
                tile.push(ChunkPos::new(x, z));
            }
        }
        assert_eq!(dispatch.push_tile(&tile), 144);
        assert_eq!(dispatch.push_tile(&tile), 0, "re-requested tile fully coalesced");
        let queued: Vec<ChunkPos> = dispatch.lock().pregen_queued.iter().copied().collect();
        assert_eq!(
            queued[..4],
            [ChunkPos::new(0, 0), ChunkPos::new(0, 10), ChunkPos::new(10, 0), ChunkPos::new(10, 10)]
        );
        let a = dispatch.claim(0).expect("first cohort member");
        let b = dispatch.claim(1).expect("second cohort member");
        let c = dispatch.claim(2).expect("third cohort member");
        for (p, q) in [(a, b), (a, c), (b, c)] {
            assert!(
                chebyshev(p, q) > PREGEN_GUARD_CHUNKS,
                "cohort members keep the guard band apart: {p:?} {q:?}"
            );
        }

        let small = PregenDispatch::new(2);
        assert_eq!(small.push_tile(&[ChunkPos::new(0, 0), ChunkPos::new(1, 0), ChunkPos::new(0, 1)]), 3);
        assert!(small.claim(0).is_some());
        assert_eq!(small.claim(1), None, "adjacent tile chunks never generate together");
    }

    /// Among eligible pregen jobs claims stay FIFO; a guard-blocked head neither blocks
    /// eligible later jobs nor is skipped once its frontier releases.
    #[test]
    fn eligible_pregen_claims_stay_fifo_while_blocked_head_waits() {
        let dispatch = PregenDispatch::new(2);
        dispatch.push(ChunkPos::new(0, 0));
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(0, 0)));
        dispatch.push(ChunkPos::new(1, 0));
        dispatch.push(ChunkPos::new(20, 0));
        dispatch.push(ChunkPos::new(40, 0));
        assert_eq!(dispatch.claim(1), Some(ChunkPos::new(20, 0)), "earlier eligible job first");
        assert_eq!(dispatch.stats().pregen_active, 2);
        dispatch.release(1);
        assert_eq!(dispatch.claim(1), Some(ChunkPos::new(40, 0)), "blocked head does not block eligible FIFO");
        dispatch.release(1);
        dispatch.release(0);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(1, 0)), "blocked head runs after release");
        assert_eq!(dispatch.stats().guard_waits, 0, "every claim above found eligible work");
    }

    /// Guard-blocked claims are counted as waits; a successful claim is not.
    #[test]
    fn guard_blocked_claims_are_counted_as_waits() {
        let dispatch = PregenDispatch::new(2);
        dispatch.push(ChunkPos::new(0, 0));
        dispatch.push(ChunkPos::new(1, 0));
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(0, 0)));
        assert_eq!(dispatch.claim(1), None);
        let stats = dispatch.stats();
        assert_eq!(stats.guard_waits, 1);
        assert_eq!(stats.pregen_queued, 1);
        assert_eq!(stats.pregen_active, 1);
        assert_eq!(stats.urgent_queued, 0);
        assert_eq!(stats.cancelled, 0);
    }

    /// Idle progression: one allocator trim, one driver reclaim, then indefinite parking
    /// with no periodic wakeups; any work re-arms it.
    #[test]
    fn idle_reclaim_trims_then_reclaims_driver_then_parks_forever() {
        let mut idle = IdleReclaim::default();
        assert_eq!(idle.timeout(), Some(WORKER_IDLE_TRIM_AFTER));
        assert!(!idle.reclaim_due());
        idle.on_idle_timeout();
        assert_eq!(idle.timeout(), Some(WORKER_DRIVER_RECLAIM_AFTER));
        assert!(idle.reclaim_due());
        idle.on_idle_timeout();
        assert_eq!(idle.timeout(), None, "no periodic wakeups after reclaim");
        assert!(!idle.reclaim_due());
        idle.on_work();
        assert_eq!(idle.timeout(), Some(WORKER_IDLE_TRIM_AFTER), "next burst re-arms the trim");
    }

    /// At the reclaim stage the retained driver must be dropped BEFORE
    /// the allocator trim runs (so the trim returns its pages before the
    /// worker parks indefinitely); the earlier trim-only stage retains it.
    #[test]
    fn idle_timeout_drops_driver_before_trimming_at_reclaim_stage() {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct Probe {
            log: Rc<RefCell<Vec<&'static str>>>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                self.log.borrow_mut().push("drop");
            }
        }

        let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let mut idle = IdleReclaim::default();
        let mut driver = Some(Probe { log: Rc::clone(&log) });

        // Stage 0 (trim only): driver retained, nothing dropped.
        handle_idle_timeout(&mut idle, &mut driver, || log.borrow_mut().push("trim"));
        assert!(driver.is_some(), "the trim stage retains the driver for the next burst");
        assert_eq!(log.borrow().as_slice(), ["trim"]);

        // Stage 1 (reclaim): drop strictly before trim, then park (no
        // further timeouts).
        handle_idle_timeout(&mut idle, &mut driver, || log.borrow_mut().push("trim"));
        assert!(driver.is_none(), "the reclaim stage drops the retained driver");
        assert_eq!(
            log.borrow().as_slice(),
            ["trim", "drop", "trim"],
            "driver dropped before trimming at reclaim, so its pages are returned before parking"
        );
        assert_eq!(idle.timeout(), None, "worker parks indefinitely after reclaim");

        // Parked: a further timeout (the worker will not schedule one)
        // drops nothing and stays parked; work re-arms the progression.
        handle_idle_timeout(&mut idle, &mut driver, || log.borrow_mut().push("trim"));
        assert_eq!(log.borrow().as_slice(), ["trim", "drop", "trim", "trim"]);
        assert_eq!(idle.timeout(), None);
        idle.on_work();
        assert_eq!(idle.timeout(), Some(WORKER_IDLE_TRIM_AFTER), "next burst re-arms the trim");
    }

    /// A timed idle wait returns `IdleTimeout` exactly once per wait.
    #[test]
    fn timed_idle_wait_returns_idle_timeout() {
        let dispatch = PregenDispatch::new(1);
        assert!(matches!(
            dispatch.take_work(0, Some(Duration::from_millis(10))),
            WorkerAction::IdleTimeout
        ));
    }

    /// `cancel_queued` on the pool releases exactly the cancelled job's `pending`
    /// count, and a failed cancel releases nothing.
    #[test]
    fn cancelling_a_queued_generator_job_releases_its_pending_count() {
        let generator = ChunkGenerator::spawn(GenerateSpec {
            seed: 7,
            threads: 1,
            preset: "nether",
            level_min_y: 0,
            level_height: 256,
            data: None,
            deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            old_chunks: None,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
            spill_dir: None,
            flat: Some(FlatGeneratorConfig::classic_default()),
            worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
        });
        // Enqueue directly on the dispatch, as `request_pregen` would, without
        // starting workers — the cancel race against a claim cannot occur.
        let pos = ChunkPos::new(4, 4);
        assert!(generator.pregen.push(pos));
        generator.pending.fetch_add(1, Ordering::Relaxed);
        assert!(generator.cancel_queued(pos));
        assert_eq!(generator.pending(), 0);
        assert_eq!(generator.scheduler_stats().cancelled, 1);
        assert!(!generator.cancel_queued(pos));
        assert_eq!(generator.pending(), 0, "failed cancel must not release pending");
        assert_eq!(generator.request_pregen_tile(&[]), 0);
        // Batch view cancel: enqueued directly as above, workers still unstarted.
        let view_pos = ChunkPos::new(8, 8);
        assert!(generator.pregen.push_urgent(GenReq::Generate(view_pos)));
        generator.pending.fetch_add(1, Ordering::Relaxed);
        let mut obsolete: FxHashSet<ChunkPos> =
            [view_pos, ChunkPos::new(9, 9)].into_iter().collect();
        generator.cancel_queued_views(&mut obsolete);
        assert_eq!(obsolete, [view_pos].into_iter().collect::<FxHashSet<_>>());
        assert_eq!(generator.pending(), 0);
        assert_eq!(generator.scheduler_stats().cancelled, 2);
    }

    /// Batch view cancellation drops queued urgent `Generate`s in one pass and
    /// narrows the caller's obsolete set to exactly those positions; active
    /// pregen work, other urgent jobs and batch helpers survive.
    #[test]
    fn cancel_queued_views_narrows_obsolete_to_actually_cancelled() {
        let dispatch = PregenDispatch::new(2);
        let (a, b, c) = (ChunkPos::new(1, 0), ChunkPos::new(2, 0), ChunkPos::new(3, 0));
        let active = ChunkPos::new(100, 0);
        for p in [a, b, c] {
            assert!(dispatch.push_urgent(GenReq::Generate(p)));
        }
        assert!(dispatch.push(active));
        assert_eq!(dispatch.claim(0), Some(active));
        let latch = BatchLatch::new(1);
        dispatch.push_urgent_batch([GenReq::PrepareCarvers(ChunkPos::new(4, 0), latch.clone())]);
        let mut obsolete: FxHashSet<ChunkPos> =
            [a, c, active, ChunkPos::new(99, 99)].into_iter().collect();
        assert_eq!(dispatch.cancel_queued_views(&mut obsolete), 2);
        assert_eq!(obsolete, [a, c].into_iter().collect::<FxHashSet<_>>());
        let st = dispatch.lock();
        assert_eq!(st.urgent.len(), 2, "surviving urgent job + batch helper retained");
        assert_eq!(st.cancelled, 2);
        assert_eq!(st.pregen_active[0], Some(active), "active work retained");
        assert!(!st.queued_positions.contains(&a) && st.queued_positions.contains(&b));
        drop(st);
        let mut rest: FxHashSet<ChunkPos> = [b].into_iter().collect();
        assert_eq!(dispatch.cancel_queued_views(&mut rest), 1);
        assert_eq!(rest, [b].into_iter().collect::<FxHashSet<_>>());
    }

    /// Dropping the pool with a long queued backlog returns after the in-flight chunks only: the queued
    /// `Generate`s are skipped once `cancel` is set. Heavy (worldgen in a debug build is very slow): run with
    /// `cargo test -p beichen-world shutdown_skips_queued_backlog -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn shutdown_skips_queued_backlog() {
        const QUEUED: i32 = 256;
        let generator = ChunkGenerator::spawn(GenerateSpec {
            seed: 20260930,
            threads: 1,
            preset: "overworld",
            level_min_y: -64,
            level_height: 384,
            data: None,
            deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            old_chunks: None,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
            spill_dir: None,
            flat: None,
            worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
        });
        for x in 0..QUEUED {
            generator.request(ChunkPos::new(x, 0));
        }
        let responses = generator.resp.clone();
        let started = std::time::Instant::now();
        drop(generator);
        let elapsed = started.elapsed();
        let delivered = responses.try_iter().count();
        assert!(delivered < QUEUED as usize, "every queued chunk was generated: {delivered}");
        assert!(elapsed < std::time::Duration::from_secs(60), "shutdown waited {elapsed:?} for the backlog");
    }

    #[test]
    fn flat_generator_settings_parses_default_custom_and_void() {
        let def = FlatGeneratorConfig::from_generator_settings("{}");
        assert_eq!(def, FlatGeneratorConfig::classic_default());
        assert_eq!(def.biome, "minecraft:plains");
        assert_eq!(def.layers.len(), 3);
        assert_eq!(def.layers[0].block, "minecraft:bedrock");
        assert_eq!(def.layers[0].height, 1);
        assert_eq!(def.layers[1].block, "minecraft:dirt");
        assert_eq!(def.layers[1].height, 2);
        assert_eq!(def.layers[2].block, "minecraft:grass_block");
        assert_eq!(def.layers[2].height, 1);

        let custom = FlatGeneratorConfig::from_generator_settings(
            r#"{"biome":"desert","layers":[{"block":"bedrock","height":1},{"block":"minecraft:sandstone","height":8}]}"#,
        );
        assert_eq!(custom.biome, "minecraft:desert");
        assert_eq!(custom.layers.len(), 2);
        assert_eq!(custom.layers[0].block, "minecraft:bedrock");
        assert_eq!(custom.layers[1].block, "minecraft:sandstone");
        assert_eq!(custom.layers[1].height, 8);

        let void_cfg = FlatGeneratorConfig::from_generator_settings(
            r#"{"biome":"minecraft:the_void","layers":[]}"#,
        );
        assert_eq!(void_cfg.biome, "minecraft:the_void");
        assert!(void_cfg.layers.is_empty());
    }

    #[test]
    fn lazy_workers_stay_unspawned_until_first_request_and_pregen_mode_toggles() {
        let generator = ChunkGenerator::spawn(GenerateSpec {
            seed: 42,
            threads: 2,
            preset: "nether",
            level_min_y: 0,
            level_height: 256,
            data: None,
            deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            old_chunks: None,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
            spill_dir: None,
            flat: Some(FlatGeneratorConfig::classic_default()),
            worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
        });
        assert_eq!(generator.threads(), 2);
        assert!(
            !generator.workers_started(),
            "idle generator must not spawn OS worker threads"
        );
        assert!(!generator.is_pregen_mode());
        generator.set_pregen_mode(true);
        assert!(generator.is_pregen_mode());
        generator.set_pregen_mode(false);
        assert!(!generator.is_pregen_mode());

        // First request triggers lazy spawn and delivers the flat chunk cleanly.
        let pos = ChunkPos::new(1, -2);
        generator.request(pos);
        assert!(generator.workers_started());
        let resps = generator.drain_blocking(Duration::from_secs(5));
        assert_eq!(resps.len(), 1);
        match &resps[0] {
            GenResp::Generated { chunk, .. } => {
                assert_eq!(chunk.pos, pos);
                assert!(
                    !chunk.extra.contains_key("structures"),
                    "empty structures must not allocate chunk.extra entry"
                );
                // Saving must still synthesize canonical empty structures on disk.
                let nbt = mc_world::chunk_to_nbt(chunk);
                let structures = nbt.get_compound("structures").expect("synthesized structures");
                assert!(structures.get_compound("starts").is_some_and(|s| s.is_empty()));
                assert!(structures.get_compound("References").is_some_and(|s| s.is_empty()));
            }
            GenResp::Failed { error, .. } => panic!("flat gen failed: {error}"),
        }
    }

    #[test]
    fn lazy_proto_sections_and_tile_waves_preserve_semantics() {
        let pos = ChunkPos::new(4, -3);
        let mut proto = FeatureChunk::new(mc_worldgen::chunk::ProtoChunkSections::new(-64, 384, pos.x, pos.z));
        // Only touch section 4 (y=0); all other 23 sections stay unallocated (`None`).
        let stone = mc_data::block::Block::from_name("minecraft:stone")
            .unwrap()
            .default_state();
        proto.sections.set(3, 0, 5, stone);
        let plains = mc_data::synced::biome_id("minecraft:plains").unwrap_or(1);
        for qy in 0..4 {
            for qz in 0..4 {
                for qx in 0..4 {
                    proto.sections.set_biome_quart(5, qx, qy, qz, plains);
                }
            }
        }
        assert_eq!(proto.sections.allocated_section_count(), 1);

        let chunk = proto_to_chunk(pos, &proto);
        assert!(chunk.sections[4].is_some());
        assert_eq!(chunk.sections[4].as_ref().unwrap().get_block(3, 0, 5), stone);
        // Unallocated all-air section with non-zero biome uses interned uniform section.
        let sec5 = chunk.sections[5].as_ref().expect("biome-bearing sky section");
        assert!(Arc::ptr_eq(sec5, &Section::intern_uniform(0, plains)));
        // Unallocated all-air section with biome 0 stays `None`.
        assert!(chunk.sections[6].is_none());
        assert!(!chunk.extra.contains_key("structures"));

        let (carvers, deco) = collect_tile_waves(&[ChunkPos::new(0, 0)]);
        assert_eq!(carvers.len(), 25);
        assert_eq!(deco.len(), 9);
        let latch = BatchLatch::new(0);
        assert!(latch.is_done());
    }
}

#[cfg(test)]
mod structure_save_tests {
    use super::*;
    use mc_world::ChunkStore;
    use mc_worldgen::chunk::ProtoChunkSections;
    use mc_worldgen::chunkgen::cache::pack;
    use mc_worldgen::structure::{GenStructureChunk, PiecesContainer, StructureRef, StructureStart, TerrainAdjustment};

    /// A generated chunk's start and references are saved with it (`packStructureData`) and read back
    /// from the same NBT: the start's reference count and the referencing chunk keys survive.
    #[test]
    fn generated_structures_round_trip_through_nbt() {
        let pos = ChunkPos::new(3, -2);
        let village = "minecraft:village_plains";
        let referrer = ChunkPos::new(2, -2);
        let mut structure = GenStructureChunk::default();
        structure.set_start(
            village,
            StructureStart {
                structure: Some(StructureRef {
                    id: village.to_string(),
                    terrain_adaptation: TerrainAdjustment::None,
                }),
                piece_container: PiecesContainer::default(),
                chunk_pos: pos,
                references: 2,
            },
        );
        structure.add_reference(village, pack(referrer));
        let mut proto = FeatureChunk::new(ProtoChunkSections::new(-64, 384, pos.x, pos.z));
        proto.structure = structure;

        let chunk = proto_to_chunk(pos, &proto);
        let nbt = mc_world::chunk_to_nbt(&chunk);
        let loaded = mc_world::chunk_from_nbt(&nbt, mc_world::chunk::HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk with a status");

        // Starts are not saved (see `structures_nbt`): no start record, so no reference count is restored.
        assert_eq!(loaded.structure_references(village), 0);
        let structures = loaded.extra.get_compound("structures").expect("structures");
        assert!(structures.get_compound("starts").is_some_and(|s| s.is_empty()));
        let references = structures.get_compound("References").expect("References");
        assert_eq!(references.get_long_array(village), Some(&[pack(referrer)][..]));
    }

    /// Generates `pos` through the worker's delivery path.
    fn generate(generator: &ChunkGenerator, pos: ChunkPos) -> Chunk {
        generator.request(pos);
        loop {
            for resp in generator.drain() {
                match resp {
                    GenResp::Generated { chunk, .. } if chunk.pos == pos => return chunk,
                    GenResp::Generated { .. } => {}
                    GenResp::Failed { pos: failed, error } => panic!("generate {failed:?}: {error}"),
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn assert_incremental_packet(chunk: &Chunk, proto: &FeatureChunk) {
        let sequential = |kind: ContainerKind, initial, values: &[u16]| {
            let mut palette = PalettedContainer::new(kind, initial);
            let bits = kind.axis_bits() as usize;
            let mask = (1 << bits) - 1;
            for (i, &value) in values.iter().enumerate() {
                palette.set(i & mask, i >> (2 * bits), (i >> bits) & mask, value);
            }
            palette
        };
        let mut incremental = chunk.clone();
        for (i, section) in incremental.sections.iter_mut().enumerate() {
            let states = proto.sections.section(i);
            let biomes = proto.sections.biome_section(i);
            *section = if states.iter().all(|&value| value == 0) && biomes.iter().all(|&value| value == 0) {
                None
            } else {
                let mut expanded_biomes = [0u16; 4096];
                for qy in 0..4usize {
                    for qz in 0..4usize {
                        for qx in 0..4usize {
                            let b = biomes[(qy << 4) | (qz << 2) | qx];
                            for dy in 0..4usize {
                                for dz in 0..4usize {
                                    let row = (((qy << 2) + dy) << 8) | (((qz << 2) + dz) << 4) | (qx << 2);
                                    expanded_biomes[row..row + 4].fill(b);
                                }
                            }
                        }
                    }
                }
                Some(Arc::new(Section::new(
                    sequential(ContainerKind::Blocks, 0, states),
                    sequential(ContainerKind::Biomes, biomes[0], &expanded_biomes),
                )))
            };
        }
        let (mut actual, mut expected) = (Vec::new(), Vec::new());
        mc_world::packet::encode_chunk_packet_body(chunk, &mut actual);
        mc_world::packet::encode_chunk_packet_body(&incremental, &mut expected);
        assert_eq!(actual, expected, "generated packet for {:?}", chunk.pos);
    }

    /// Check that worker-built packets match the old incremental palette path,
    /// that the worker delivers the proto's structure references to the save,
    /// and that the seed-derived structure lookup remains stable after reload.
    #[test]
    fn structure_lookup_survives_save_and_reload() {
        let generator = ChunkGenerator::spawn(GenerateSpec {
            seed: 20260930,
            threads: 1,
            preset: "overworld",
            level_min_y: -64,
            level_height: 384,
            data: None,
            deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            old_chunks: None,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
            spill_dir: None,
            flat: None,
            worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
        });
        // A start chunk whose references are non-empty: those are what a reload must keep.
        let mut found = None;
        let mut generated = 0;
        'search: for x in -32..32 {
            for z in -32..32 {
                let pos = ChunkPos::new(x, z);
                if generator.started_structures(pos).is_empty() {
                    continue;
                }
                generated += 1;
                let chunk = generate(&generator, pos);
                if let Some(references) = generator.cache.with_references(pos, Clone::clone) {
                    found = Some((chunk, references));
                    break 'search;
                }
                if generated == 8 {
                    break 'search;
                }
            }
        }
        let (mut chunk, proto_references) = found.expect("a start chunk with references in the search window");
        let pos = chunk.pos;
        let started = generator.started_structures(pos);
        assert!(!started.is_empty());

        let sibling_pos = ChunkPos::new(pos.x + 1, pos.z);
        let sibling = generate(&generator, sibling_pos);
        let mut driver = GenDriver::new(generator.cache.clone(), "overworld", None, -64, 384);
        for chunk in [&chunk, &sibling] {
            driver.generate_with(chunk.pos, |proto, _, _| {
                assert_incremental_packet(chunk, proto);
            }).unwrap();
        }

        let dir = std::env::temp_dir().join(format!("beichen_structure_reload_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // `ChunkStore::open` resolves `<dir>/region` (it has no `.mca` files yet to detect), so
        // create it as `beichen-pregen` does before saving.
        std::fs::create_dir_all(dir.join("region")).unwrap();
        {
            let mut store = ChunkStore::open(&dir, mc_world::chunk::HeightRange::OVERWORLD).unwrap();
            store.save(&mut chunk).unwrap();
            store.flush().unwrap();
        }
        let mut store = ChunkStore::open(&dir, mc_world::chunk::HeightRange::OVERWORLD).unwrap();
        let loaded = store.load(pos).unwrap().expect("saved chunk");
        let references = loaded.extra.get_compound("structures").and_then(|s| s.get_compound("References"));
        for (id, keys) in &proto_references {
            if keys.is_empty() {
                continue;
            }
            assert_eq!(references.and_then(|r| r.get_long_array(id)), Some(&keys[..]), "references of {id}");
        }
        assert_eq!(generator.started_structures(pos), started, "the lookup after reload reports the same starts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locator_biome_probe_matches_profile_and_salt() {
        let salt = mc_worldgen::WorldgenConfig::parse_salt("probe-salt-42");
        let configs = [
            mc_worldgen::WorldgenConfig::vanilla(),
            mc_worldgen::WorldgenConfig::new(mc_worldgen::WorldgenProfile::Vanilla, salt),
            mc_worldgen::WorldgenConfig::new(mc_worldgen::WorldgenProfile::Turbo, 0),
        ];
        let data = Arc::new(mc_worldgen::worldgen_data::WorldgenData::vanilla());
        let mut results = Vec::new();
        for cfg in configs {
            let loc = LocatorHandle::standalone_with_config(
                20260930,
                "overworld",
                Some(data.clone()),
                -64,
                384,
                cfg,
            );
            let direct = mc_worldgen::chunkgen::driver::BiomeProbe::new_with_config(
                &data,
                "overworld",
                20260930,
                cfg,
            );
            let mut sample = Vec::new();
            for qx in [-64, 0, 64] {
                for qz in [-64, 0, 64] {
                    let b = loc.uncached_noise_biome(qx, 16, qz);
                    assert_eq!(b, direct.uncached_noise_biome(qx, 16, qz), "{cfg:?} at ({qx},{qz})");
                    sample.push(b);
                }
            }
            results.push(sample);
        }
        assert_ne!(results[0], results[1], "salted vanilla probe must differ from unsalted vanilla");
        assert_ne!(results[0], results[2], "turbo probe must differ from exact vanilla");
    }
}
