//! The live chunk generator's per-worker driver: one `RandomState` per worker
//! thread feeding the cached proto chunks through the `ChunkStatus` staircase
//! (`ChunkStatusTasks`), like vanilla's worldgen pool (`ChunkMap.
//! worldgenTaskDispatcher` + `ChunkGenerationTask`).
//!
//! `ensure(pos, status)` walks the pyramid for `pos`: it recursively ensures
//! the step's `requires` radii, then claims the step and runs its body under
//! the chunk's entry lock. Cross-chunk inputs are gathered *before* the claim
//! (only other entries' locks held, briefly), so a running body never waits
//! on a second entry lock. The `FEATURES` step is special: it additionally
//! runs the decoration passes of `pos ± 1` — the writes that land in `pos`
//! (`blockStateWriteRadius` = 1, `ChunkPyramid`) — so the chunk's
//! block content is final when it is delivered. Each pass is claimed once
//! globally ([`GenCache::claim_decoration`]) and runs with the 3×3 entries
//! locked in ascending key order (the same order every multi-lock acquisition
//! here uses).

use std::sync::Arc;

use mc_data::math::ChunkPos;
use parking_lot::MutexGuard;

use crate::biome_manager::BiomeManager;
use crate::chunk::{BiomePaletteCache, NoiseGeneratorSettings, ProtoChunkSections};
use crate::climate::Sampler;
use crate::feature::decoration::{apply_biome_decoration_staged_with_turbo, StructurePlacement};
use crate::feature::region::{FeatureChunk, RegionChunks};
use crate::feature::WorldgenContext;
use crate::chunkgen::cache::{unpack, DecoOrder, EntryState, EntryStatus, GenCache, GenEntry, GenShell, StatusView};
use crate::chunkgen::status::{step_to, ChunkStatus};
use crate::random_state::RandomState;
use crate::structure::beardifier::Beardifier;
use crate::structure::check::{
    can_create_structure, create_structure_starts,
    resolve_structure_placement, StructureCheck, StructureCheckResult,
};
use crate::structure::column::NoiseChunkGenerator;
use crate::structure::registry::StructureRegistry;
use crate::structure::set::StructureState;
use crate::structure::world::HeightAccessor;
use crate::structure::GenStructureChunk;
use crate::worldgen_data::WorldgenData;

/// The engine's delivered status. `INITIALIZE_LIGHT`/`LIGHT` (the existing
/// chunk light init), `SPAWN` (`NaturalSpawner.spawnMobsForChunkGeneration`)
/// and `FULL` (residency) run on the server tick thread.
pub const ENGINE_STATUS: ChunkStatus = ChunkStatus::Features;

/// One chunk's generator-side output: the fully decorated proto chunk plus
/// the SPAWN-step biome. The platform layer converts this into its chunk type
/// and instantiates the structure entities.
pub struct GeneratedChunk {
    pub pos: ChunkPos,
    pub chunk: FeatureChunk,
    /// `NoiseBasedChunkGenerator.spawnOriginalMobs`'s biome:
    /// `worldGenRegion.getBiome(center.getWorldPosition().atY(getMaxY()))`
    /// (`NoiseBasedChunkGenerator`).
    pub spawn_biome: u16,
}

/// One worker thread's generator state.
pub struct GenDriver {
    pub cache: Arc<GenCache>,
    preset: String,
    rs: RandomState,
    /// `NoiseBasedChunkGenerator` for the preset (biome source + settings).
    generator: NoiseChunkGenerator,
    /// The runtime worldgen data (W11): overlay tables when the world has
    /// datapacks, the embedded statics otherwise.
    data: Arc<WorldgenData>,
    /// `level.getChunkSource().getGeneratorState()` — shared by every worker
    /// of the pool (ring positions included).
    structure_state: Arc<StructureState>,
    sampler: Sampler,
    settings: NoiseGeneratorSettings,
    rule_source: Arc<crate::surface_rules::RuleSource>,
    compiled_surface: Option<crate::surface_rules::CompiledSurfaceRule>,
    surface_system: Arc<crate::surface_system::SurfaceSystem>,
    biome_cache: BiomePaletteCache,
    worldgen: WorldgenContext,
    /// The chunk's `LevelHeightAccessor` (the dimension's `DimensionType`
    /// range): the proto chunks' shape and the structure-generation context.
    height_accessor: HeightAccessor,
    /// `LevelHeightAccessor.getMaxY()` (`minY + height - 1`).
    max_y: i32,
    /// The host's `Block.updateFromNeighbourShapes` (`Block`)
    /// for `StructureTemplate.placeInWorld`'s per-piece shape pass
    /// (`StructureTemplate`); `None` keeps the deferred
    /// postprocessing approximation (mc-worldgen's own tests).
    shape_updater: Option<Arc<dyn crate::structure::world::ShapeUpdater>>,
    /// `StructureCheck`: the starts this driver has loaded and the `canCreateStructure` memo.
    structure_check: StructureCheck,
    /// The world's old chunks (`OldChunkSource`): a new chunk blends with them (`Blender.of`). `None` = the
    /// unblended generation (no old world).
    old_chunks: Option<Arc<dyn crate::old_chunks::OldChunkSource>>,
    /// The memo sizes this driver last published to the cache's gauges (biome palettes, structure checks).
    published_memos: (usize, usize),
}

impl Drop for GenDriver {
    /// A dropped worker's memos leave the gauges.
    fn drop(&mut self) {
        self.cache.adjust_memo_gauges(self.published_memos, (0, 0));
    }
}

impl GenDriver {
    /// Build a driver for `preset` and the cache's world seed, for a level
    /// whose `LevelHeightAccessor` is `level_min_y`/`level_height` (the
    /// dimension's `DimensionType`; the overworld -64/384, nether/end 0/256).
    /// The noise settings may be shorter than the level (nether/end: 0/128);
    /// the proto chunk's array shape follows the level
    /// (`ChunkMap.createEmptyChunk`, `ChunkMap`). `RandomState`
    /// compilation is the expensive part (~ms) and is paid once per worker.
    pub fn new(
        cache: Arc<GenCache>,
        preset: &str,
        data: Option<Arc<WorldgenData>>,
        level_min_y: i32,
        level_height: i32,
    ) -> Self {
        let data = data.unwrap_or_else(crate::chunkgen::cache::canonical_vanilla_data);
        let settings_id = data.settings_for_preset(preset);
        let profile = cache.config.profile;
        // Build the heavy immutable router / AOT noises / surface system / material rules
        // once per `(GenCache, preset, data)` and share `Arc` handles across all workers.
        let shared = cache.shared_driver_init(preset, &data, || {
            let gen_tmp = NoiseChunkGenerator::from_data(&data, preset);
            let settings = gen_tmp.settings;
            let mut rs_init =
                RandomState::from_data_with_profile(&data, &settings_id, cache.seed, profile);
            rs_init.prelim_cache = cache.prelim_cache.clone();
            rs_init.carver_cache = cache.carver_cache.clone();
            rs_init.border_density_cache = Some(cache.border_density_cache.clone());
            rs_init.aquifer_cache = Some(cache.aquifer_cache.clone());
            let router = rs_init.router_arc();
            #[cfg(feature = "vanilla-aot")]
            let aot_overworld = rs_init.overworld_aot_noises();
            #[cfg(feature = "vanilla-aot")]
            let aot_nether = rs_init.nether_aot_noises();
            // 26.3 replaced `noise_settings.surface_rule` with `material_rule`
            // (`NoiseGeneratorSettings`), a *reference* to a
            // `worldgen/material_rule/*` document that itself may reference more.
            // Pack documents are validated at overlay load (`Overlay::from_set`),
            // so a failure here is an embedded-asset/port error.
            let rule_source = Arc::new(
                crate::surface_rules::parse_rule_source_with(
                    &data,
                    &rs_init.settings_json()["material_rule"],
                )
                .unwrap_or_else(|why| panic!("noise settings {settings_id} material_rule: {why}")),
            );
            let surface_system = Arc::new(
                crate::surface_system::SurfaceSystem::new_with(
                    &data,
                    &mut rs_init,
                    settings.default_block,
                    settings.sea_level,
                )
                .with_clear_unmatched_to_air(settings.clear_unmatched_to_air)
                .with_turbo(profile.is_turbo()),
            );
            let worldgen = WorldgenContext::for_settings(&settings, &data, cache.seed);
            let (noise263_seed_cache, positional_randoms_seed) = rs_init.export_cached_noises();
            crate::chunkgen::cache::SharedDriverInit {
                settings,
                router,
                #[cfg(feature = "vanilla-aot")]
                aot_overworld,
                #[cfg(feature = "vanilla-aot")]
                aot_nether,
                rule_source,
                surface_system,
                worldgen,
                noise263_seed_cache,
                positional_randoms_seed,
            }
        });
        let settings = shared.settings.clone();
        // Each worker keeps its own `BiomeSource` (sharing the immutable `Arc<ParameterIndex>`
        // while keeping its private `RTree` `last_result` tie-break cursor isolated).
        let generator = NoiseChunkGenerator {
            biome_source: crate::biome_source::BiomeSource::from_data(&data, preset),
            settings: settings.clone(),
        };
        let mut rs = RandomState::from_data_with_profile(&data, &settings_id, cache.seed, profile);
        rs.prelim_cache = cache.prelim_cache.clone();
        rs.carver_cache = cache.carver_cache.clone();
        rs.border_density_cache = Some(cache.border_density_cache.clone());
        rs.aquifer_cache = Some(cache.aquifer_cache.clone());
        rs.install_shared_router(Arc::clone(&shared.router));
        #[cfg(feature = "vanilla-aot")]
        rs.install_shared_aot(shared.aot_overworld.clone(), shared.aot_nether.clone());
        rs.import_cached_noises(&shared.noise263_seed_cache, &shared.positional_randoms_seed);
        let sampler = Sampler::from_router(rs.router());
        let rule_source = Arc::clone(&shared.rule_source);
        let surface_system = Arc::clone(&shared.surface_system);
        let structure_state = cache.structure_state(&data, &generator.biome_source, &sampler);
        let worldgen = shared.worldgen.clone();
        // The chunk's `LevelHeightAccessor` (`ChunkMap.createEmptyChunk`):
        // structure generation's `Structure.GenerationContext.heightAccessor`
        // is the *chunk* (`Structure`, `ChunkGenerator`),
        // so its bounds are the dimension range.
        let height_accessor = HeightAccessor::new(level_min_y, level_height);
        let max_y = height_accessor.max_y();
        let biome_palettes = cache.biome_palettes.clone();
        Self {
            cache,
            preset: preset.to_string(),
            rs,
            generator,
            data,
            structure_state,
            sampler,
            settings,
            rule_source,
            compiled_surface: None,
            surface_system,
            biome_cache: BiomePaletteCache::new().with_shared(biome_palettes),
            old_chunks: None,
            published_memos: (0, 0),
            worldgen,
            height_accessor,
            max_y,
            shape_updater: None,
            structure_check: StructureCheck::default(),
        }
    }

    /// Materialize all lazy concentric-ring structure positions (for live-server `/locate`,
    /// Eye of Ender, and eager boot initialization).
    pub fn ensure_all_structure_rings(&self) {
        self.structure_state
            .ensure_all_rings(&self.generator.biome_source, &self.sampler);
    }

    /// Install the `Block.updateFromNeighbourShapes` host for every
    /// decoration pass this driver runs (the beichen-world shape dispatch on
    /// the live server and the diff harness; `None` in mc-worldgen's tests).
    pub fn set_shape_updater(
        &mut self,
        shape_updater: Option<Arc<dyn crate::structure::world::ShapeUpdater>>,
    ) {
        self.shape_updater = shape_updater;
    }

    /// Gives the driver the world's old chunks, so every new chunk it generates blends with them
    /// (`Blender.of`, `ChunkStatusTasks.generateBiomes`). The neighbour biome palettes of the surface pass
    /// are blended too (`LevelReader.getNoiseBiome` reads the neighbours' own palettes). `None` keeps the
    /// unblended generation.
    pub fn with_old_chunks(mut self, source: Option<Arc<dyn crate::old_chunks::OldChunkSource>>) -> Self {
        let shared = self.cache.biome_palettes.clone();
        self.biome_cache = match &source {
            Some(src) => {
                let src = src.clone();
                let (min_y, height) = (self.height_accessor.min_y, self.height_accessor.height);
                BiomePaletteCache::with_neighbour_source(move |x, z| {
                    crate::old_chunks::neighbour_biomes(&*src, ChunkPos::new(x, z), min_y, height)
                })
                .with_shared(shared)
            }
            None => BiomePaletteCache::new().with_shared(shared),
        };
        self.old_chunks = source;
        self
    }

    /// The blender of the chunk at `pos` over the driver's old chunks; `None` when the chunk has none in its
    /// blend radius (an empty blender is the unblended chunk).
    fn blender_at(&self, pos: ChunkPos) -> Option<crate::blender::Blender> {
        let source = self.old_chunks.as_deref()?;
        let blender = crate::old_chunks::blender_for(source, pos);
        (!blender.is_empty()).then_some(blender)
    }

    /// Generate one chunk to [`ENGINE_STATUS`] and copy its final proto state.
    /// The cached entry is kept (later chunks read it as a neighbour).
    pub fn generate(&mut self, pos: ChunkPos) -> Result<GeneratedChunk, String> {
        let (chunk, spawn_biome) = self.generate_with(pos, |proto, shell, references| {
            let mut chunk = proto.clone();
            chunk.structure = GenStructureChunk {
                starts: shell.starts.clone(),
                references: references.clone(),
            };
            chunk
        })?;
        Ok(GeneratedChunk { pos, chunk, spawn_biome })
    }

    /// Generate one chunk and convert its final proto state without cloning it.
    /// `convert` runs under this chunk's entry lock and must not access the
    /// cache or take any other entry locks.
    pub fn generate_with<T>(
        &mut self,
        pos: ChunkPos,
        convert: impl FnOnce(&FeatureChunk, &GenShell, &rustc_hash::FxHashMap<String, Vec<i64>>) -> T,
    ) -> Result<(T, u16), String> {
        self.ensure_complete(pos, ENGINE_STATUS)?;
        let spawn_biome = self.spawn_biome(pos);
        let entry = self.cache.entry(pos);
        // Structure starts are immutable after STRUCTURE_STARTS. Borrow the
        // published shell directly instead of taking the cache map lock.
        let shell = entry
            .shell
            .get()
            .ok_or_else(|| format!("chunk {pos:?}: structure starts not published at delivery"))?;
        let empty_refs = rustc_hash::FxHashMap::default();
        let refs = entry
            .refs
            .get()
            .and_then(|opt| opt.as_deref())
            .unwrap_or(&empty_refs);
        let output = {
            let mut st = entry.lock.lock();
            if st.core.is_retired() {
                // Unreachable while the storage holds every delivered chunk (the server saves
                // generated chunks as dirty and reads them back before asking the generator).
                return Err(format!(
                    "chunk {pos:?} was retired from the generator cache: its neighbourhood was already delivered, \
                     so it must be read from storage"
                ));
            }
            let proto = st
                .core
                .hot_mut(self.cache.acct())
                .expect("proto chunk requested before the BIOMES status");
            convert(proto, shell, refs)
        };
        self.cache.note_delivered(pos);
        self.cache
            .stats
            .delivered
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.publish_memo_sizes();
        Ok((output, spawn_biome))
    }

    /// `ChunkGenerator.getStructureGeneratingAt`'s start test for structure `structure_id` of the
    /// set at `set_index` (`StructureCheck.checkStart`, `ChunkGenerator`). No terrain
    /// is computed; a chunk whose starts are not yet known is loaded by [`Self::load_structure_starts`].
    /// `JigsawPlacement.generateJigsaw` (JigsawPlacement) for `/place jigsaw`:
    /// build the pieces of `pool` from its `target` jigsaw with `addPieces`, then place each
    /// into `level`. `keep_jigsaws` is false (the command's value). Returns false when
    /// `addPieces` produces no stub.
    pub fn place_jigsaw(
        &mut self,
        level: &mut dyn crate::feature::FeatureLevel,
        seed: i64,
        pool: &str,
        target: &str,
        max_depth: i32,
        pos: mc_data::math::BlockPos,
    ) -> bool {
        use crate::structure::jigsaw::{add_pieces, DimensionPadding};
        use crate::structure::structures::jigsaw::MaxDistance;
        use crate::structure::piece::Rotation;
        use crate::structure::pool::LiquidSettings;
        use crate::structure::BoundingBox;
        let data = self.data.clone();
        let registry = data.structure_registry();
        let chunk_pos = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        let ctx = crate::structure::GenerationContext {
            chunk_generator: &self.generator,
            biome_source: &self.generator.biome_source,
            sampler: &self.sampler,
            templates: &registry.templates,
            structures: registry,
            seed,
            chunk_pos,
            height_accessor: self.height_accessor,
            valid_biome: &|_: u16| true,
        };
        let mut random = crate::structure::GenerationContext::make_random(seed, chunk_pos);
        // `addPieces` takes its `Rotation.getRandom` draw from the same stream first.
        let rotation = Rotation::random(&mut random);
        let Some(stub) = add_pieces(
            registry,
            &ctx,
            pool,
            pos,
            Some(target),
            max_depth,
            false,
            None,
            MaxDistance { horizontal: 128, vertical: 128 },
            DimensionPadding::zero(),
            LiquidSettings::ApplyWaterlogging,
            &[],
            rotation,
            &mut random,
            &mut self.rs,
        ) else {
            return false;
        };
        let mut adapter = crate::feature::fossil::StructureFeatureLevel::new(level, seed);
        let infinite = BoundingBox::infinite();
        for piece in &stub.into_pieces().pieces {
            piece.post_process(&mut adapter, &self.generator, &mut random, &infinite, chunk_pos, pos);
        }
        true
    }

    /// The start of structure `id` at `pos` when it is valid (`Structure.generate`, with the
    /// `b -> true` biome predicate `PlaceCommand.placeStructure` passes, PlaceCommand).
    fn structure_start_at(
        &mut self,
        seed: i64,
        id: &str,
        pos: mc_data::math::BlockPos,
    ) -> Option<crate::structure::StructureStart> {
        let data = self.data.clone();
        let registry = data.structure_registry();
        let entry = registry.structure(id)?;
        let chunk_pos = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        let ctx = crate::structure::GenerationContext {
            chunk_generator: &self.generator,
            biome_source: &self.generator.biome_source,
            sampler: &self.sampler,
            templates: &registry.templates,
            structures: registry,
            seed,
            chunk_pos,
            height_accessor: self.height_accessor,
            valid_biome: &|_: u16| true,
        };
        let structure = crate::structure::StructureRef {
            id: entry.id.clone(),
            terrain_adaptation: entry.terrain_adaptation(),
        };
        let start = crate::structure::generate_start(
            &structure,
            entry.behavior.as_ref(),
            seed,
            chunk_pos,
            0,
            &ctx,
            &mut self.rs,
        );
        start.is_valid().then_some(start)
    }

    /// The chunk range the start of structure `id` at `pos` covers, when the start is valid
    /// (`PlaceCommand.placeStructure`'s `checkLoaded` input).
    pub fn structure_chunk_range(
        &mut self,
        seed: i64,
        id: &str,
        pos: mc_data::math::BlockPos,
    ) -> Option<(ChunkPos, ChunkPos)> {
        let start = self.structure_start_at(seed, id, pos)?;
        let bb = start.get_bounding_box();
        Some((
            ChunkPos::new(bb.min_x >> 4, bb.min_z >> 4),
            ChunkPos::new(bb.max_x >> 4, bb.max_z >> 4),
        ))
    }

    /// Generate `StructureStart` once (`MH-066`) and pass it back to [`place_structure_start`]
    /// so `/place structure` never computes jigsaw generation twice per command.
    pub fn generate_structure_start(
        &mut self,
        seed: i64,
        id: &str,
        pos: mc_data::math::BlockPos,
    ) -> Option<crate::structure::StructureStart> {
        self.structure_start_at(seed, id, pos)
    }

    /// Place a pre-generated [`StructureStart`] into `level` across all chunks of its bounding box (`MH-066`).
    pub fn place_structure_start(
        &mut self,
        level: &mut dyn crate::feature::FeatureLevel,
        seed: i64,
        start: &crate::structure::StructureStart,
    ) {
        let bb = start.get_bounding_box();
        let (min_y, max_y) = (self.height_accessor.min_y(), self.height_accessor.max_y());
        let mut adapter = crate::feature::fossil::StructureFeatureLevel::new(level, seed);
        for cz in (bb.min_z >> 4)..=(bb.max_z >> 4) {
            for cx in (bb.min_x >> 4)..=(bb.max_x >> 4) {
                let chunk = ChunkPos::new(cx, cz);
                let chunk_bb = crate::structure::BoundingBox::new(
                    cx * 16,
                    min_y,
                    cz * 16,
                    cx * 16 + 15,
                    max_y + 1,
                    cz * 16 + 15,
                );
                let mut random = crate::structure::GenerationContext::make_random(seed, chunk);
                start.place_in_chunk(&mut adapter, &self.generator, &mut random, &chunk_bb, chunk);
            }
        }
    }

    /// `PlaceCommand.placeStructure` (PlaceCommand): `StructureStart.placeInChunk`
    /// for every chunk of the start's box, against the level's full height. Returns false when
    /// the start is not valid. The piece random is `GenerationContext::make_random` for the
    /// chunk (the port's placement random), not the level's region random.
    pub fn place_structure(
        &mut self,
        level: &mut dyn crate::feature::FeatureLevel,
        seed: i64,
        id: &str,
        pos: mc_data::math::BlockPos,
    ) -> bool {
        let Some(start) = self.structure_start_at(seed, id, pos) else {
            return false;
        };
        self.place_structure_start(level, seed, &start);
        true
    }

    pub fn structure_start_present(&mut self, pos: ChunkPos, set_index: usize, structure_id: &str) -> bool {
        let state = self.structure_state.clone();
        let placement = &state.possible_structure_sets[set_index].set.placement;
        let seed = self.cache.seed;
        let result = self.structure_check.check_start(pos, structure_id, placement, seed, || {
            can_create_structure(
                self.data.structure_registry(),
                &self.generator,
                &mut self.rs,
                &self.sampler,
                seed,
                pos,
                structure_id,
            )
        });
        match result {
            StructureCheckResult::StartPresent => true,
            StructureCheckResult::StartNotPresent => false,
            StructureCheckResult::ChunkLoadNeeded => {
                self.load_structure_starts(pos);
                self.structure_check
                    .loaded_starts(pos)
                    .is_some_and(|starts| starts.contains_key(structure_id))
            }
        }
    }

    /// The structures whose start lies in `pos`, sorted by id: the STRUCTURE_STARTS status of `pos`.
    pub fn started_structures(&mut self, pos: ChunkPos) -> Vec<String> {
        self.load_structure_starts(pos);
        let mut ids: Vec<String> = self
            .structure_check
            .loaded_starts(pos)
            .map(|starts| starts.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// Record `pos`'s starts in the [`StructureCheck`] (`onStructureLoad`), once. They come from the
    /// chunk cache when its STRUCTURE_STARTS has run; otherwise they are computed as
    /// `ChunkStatusTasks.generateStructureStarts` computes them, without terrain. That is the status
    /// vanilla's `level.getChunk(..., ChunkStatus.STRUCTURE_STARTS)` loads (`ChunkGenerator`).
    fn load_structure_starts(&mut self, pos: ChunkPos) {
        if self.structure_check.loaded_starts(pos).is_some() {
            return;
        }
        let starts = match self.cache.generated_starts(pos) {
            Some(starts) => starts,
            None => {
                let mut structure_chunk = GenStructureChunk::default();
                let registry = self.data.structure_registry();
                create_structure_starts(
                    registry,
                    &self.structure_state,
                    &self.generator,
                    &mut self.rs,
                    &self.sampler,
                    self.cache.seed,
                    self.height_accessor,
                    pos,
                    &mut structure_chunk,
                );
                structure_chunk
                    .starts
                    .iter()
                    .map(|(id, start)| (id.clone(), start.lock().references))
                    .collect()
            }
        };
        self.structure_check.on_structure_load(pos, &starts);
        self.publish_memo_sizes();
    }

    /// Publishes this driver's memo sizes to the cache's gauges as the change since the last publish, so the memory
    /// report sums every worker's memos.
    fn publish_memo_sizes(&mut self) {
        let now = (self.biome_cache.len(), self.structure_check.loaded_count());
        self.cache.adjust_memo_gauges(self.published_memos, now);
        self.published_memos = now;
    }

    /// `NoiseBasedChunkGenerator.spawnOriginalMobs`'s biome lookup
    /// (`WorldGenRegion.getBiome(center.getWorldPosition().atY(getMaxY()))`).
    pub fn spawn_biome(&self, pos: ChunkPos) -> u16 {
        let biome_manager =
            BiomeManager::for_seed(&self.generator.biome_source, &self.sampler, self.cache.seed);
        biome_manager.get_biome(pos.x << 4, self.max_y, pos.z << 4)
    }

    /// `ServerLevel.getUncachedNoiseBiome` (`ServerLevel`): the level's biome source
    /// sampled through its climate sampler at a quart. `LevelReader.getNoiseBiome` takes this path
    /// for a quart column whose chunk is not loaded (`LevelReader`).
    pub fn uncached_noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        self.generator.biome_source.get_noise_biome(quart_x, quart_y, quart_z, &self.sampler)
    }

    /// `ServerLevel.findClosestBiome3d` (`ServerLevel`) through this worker's biome
    /// source and climate sampler (`ChunkGenerator.getBiomeSource`, `randomState().sampler()`).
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
        self.generator.biome_source.find_closest_biome_3d(
            origin,
            search_radius,
            sample_h,
            sample_v,
            min_y,
            max_y,
            allowed,
            &self.sampler,
        )
    }

    /// Drive `pos` to `target`, running whichever statuses are missing.
    ///
    /// `complete` distinguishes the two vanilla semantics of
    /// `ChunkStatus.isOrAfter`: a *started* status (`Running(s)` with
    /// `s >= target`) satisfies a **dependency** (vanilla's
    /// `getChunkIfPresentUnchecked(maxAllowedStatus)` returns a chunk whose
    /// CARVERS future completed even while its FEATURES body runs), but a
    /// job's own chunk must reach `Done` — otherwise `generate` could copy a
    /// chunk mid-decoration.
    pub fn ensure(&mut self, pos: ChunkPos, target: ChunkStatus) -> Result<(), String> {
        self.ensure_entry(&self.cache.entry(pos), target, false)
    }

    /// `ensure` + wait for the exact status to complete (the delivery path).
    pub fn ensure_complete(&mut self, pos: ChunkPos, target: ChunkStatus) -> Result<(), String> {
        self.ensure_entry(&self.cache.entry(pos), target, true)
    }

    fn ensure_entry(
        &mut self,
        entry: &Arc<GenEntry>,
        target: ChunkStatus,
        complete: bool,
    ) -> Result<(), String> {
        if target == ChunkStatus::Empty {
            return Ok(());
        }
        let pos = entry.pos;
        loop {
            if entry.completed_at_least(target) {
                return Ok(());
            }
            // 1. Observe the entry.
            let next = match entry.observe() {
                StatusView::Done(done) if done.at_least(target) => return Ok(()),
                StatusView::Failed(e) => return Err(e),
                StatusView::Running(started) => {
                    // A *strictly later* status running means the target
                    // status already completed (the staircase is monotone:
                    // `Running(s)` is only entered from `Done(s.parent)`), so
                    // a dependency is satisfied. `Running(target)` itself is
                    // the target body in flight — wait for it.
                    if !complete && started.index() > target.index() {
                        return Ok(());
                    }
                    let mut st = entry.lock.lock();
                    while matches!(st.status, EntryStatus::Running(_)) {
                        entry.cond.wait(&mut st);
                    }
                    continue;
                }
                StatusView::New => ChunkStatus::Empty,
                StatusView::Done(done) => done.next().expect("FULL reached"),
            };

            // A stored old chunk is final terrain: at its BIOMES step it is read from storage instead of generated
            // (vanilla never runs the terrain steps of a chunk on disk). Its structure starts and references are
            // ordinary steps and already ran, so a new neighbour's beardifier sees the old structures.
            if next == ChunkStatus::Biomes && self.install_stored_if_old(pos, entry)? {
                continue;
            }

            // 2. Recursively ensure the step's dependencies (dependency
            //    semantics: a running neighbour counts).
            for (req, radius) in step_to(next).requires {
                let r = *radius as i32;
                if next == ChunkStatus::StructureReferences && *req == ChunkStatus::StructureStarts {
                    // Fused with the reference gather below, in the same source order.
                    debug_assert_eq!(r, 8);
                    continue;
                }
                for dx in -r..=r {
                    for dz in -r..=r {
                        self.ensure(ChunkPos::new(pos.x + dx, pos.z + dz), *req)?;
                    }
                }
            }

            // 3. Gather cross-chunk inputs (other entries' locks only, all
            //    released before the claim below).
            let inputs = self.gather(next, pos)?;

            // 4. Claim + run.
            if next == ChunkStatus::Features {
                self.run_features(pos, entry.clone(), inputs)?;
            } else {
                self.run_step(pos, entry.clone(), next, inputs)?;
            }
        }
    }

    /// Installs the stored chunk at `pos` as its entry when `pos` is an old chunk of the world and its structure
    /// steps are done (the entry is `Done(StructureReferences)`, so nothing else has claimed the terrain steps): the
    /// core is the stored content and the entry is complete (`Done(Full)`). `false` leaves the entry to the staircase.
    fn install_stored_if_old(&mut self, pos: ChunkPos, entry: &Arc<crate::chunkgen::cache::GenEntry>) -> Result<bool, String> {
        let Some(source) = self.old_chunks.clone() else {
            return Ok(false);
        };
        let ready = |st: &crate::chunkgen::cache::EntryState| {
            matches!(st.status, EntryStatus::Done(ChunkStatus::StructureReferences))
        };
        if !ready(&entry.lock.lock()) || !source.is_old_chunk(pos) {
            return Ok(false);
        }
        let Some(stored) = source.stored_old_chunk(pos) else {
            return Ok(false);
        };
        let chunk = crate::old_chunks::feature_chunk_from_stored(
            &*stored.content,
            pos,
            self.height_accessor.min_y,
            self.height_accessor.height,
            self.settings.min_y,
            self.settings.height,
        );
        let mut st = entry.lock.lock();
        if !ready(&st) {
            return Ok(false);
        }
        st.set_core(self.cache.acct(), pos, chunk);
        st.status = EntryStatus::Done(ChunkStatus::Full);
        entry.complete(ChunkStatus::Full);
        entry.cond.notify_all();
        Ok(true)
    }

    /// Everything a step body needs from other chunks, resolved up front.
    fn gather(&mut self, status: ChunkStatus, pos: ChunkPos) -> Result<StepInputs, String> {
        Ok(match status {
            ChunkStatus::StructureReferences => {
                let cache = self.cache.clone();
                StepInputs::References(cache.start_index.references(&cache, pos, |entry| {
                    self.ensure_entry(entry, ChunkStatus::StructureStarts, false)
                })?)
            }
            ChunkStatus::Noise => {
                // `Beardifier.forStructuresInChunk(structureManager, pos)`.
                let refs = self.entry_refs(pos);
                StepInputs::Beardifier(self.build_beardifier(pos, &refs))
            }
            _ => StepInputs::None,
        })
    }

    /// This chunk's `structuresRefences` (sorted by structure id).
    fn entry_refs(&self, pos: ChunkPos) -> Vec<(String, Vec<i64>)> {
        self.cache
            .with_references(pos, |refs| {
                let mut out: Vec<(String, Vec<i64>)> = refs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                out.sort_by(|a, b| a.0.cmp(&b.0));
                out
            })
            .unwrap_or_default()
    }

    /// The world's structure registry (embedded statics or the overlay).
    fn structure_registry(&self) -> &StructureRegistry {
        self.data.structure_registry()
    }

    /// `Beardifier.forStructuresInChunk` (`Beardifier`) over this chunk's references
    /// (`NoiseBasedChunkGenerator`), read from the source chunks' shells.
    fn build_beardifier(&self, pos: ChunkPos, refs: &[(String, Vec<i64>)]) -> Beardifier {
        Beardifier::for_references(self.structure_registry(), pos, refs, |source, structure_id| {
            self.cache
                .shell(source)
                .and_then(|shell| shell.starts.get(structure_id).cloned())
        })
    }

    /// `StructureManager.getStructureWithPieceAt(pos, set)`
    /// (`StructureManager`): a piece of a referenced start of a
    /// structure `match` accepts covers `pos`. The containing chunk's
    /// reference map (the `STRUCTURE_REFERENCES` step's `refs`) names the
    /// start chunks; the starts themselves come from the published
    /// `GenShell`s, which keep the piece bounding boxes vanilla persists in
    /// chunk NBT. A chunk whose starts this process has no record of answers
    /// false (piece data is generator-side in the port).
    pub fn structure_piece_at(&self, pos: mc_data::math::BlockPos, match_: &dyn Fn(&str) -> bool) -> bool {
        let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        for (structure_id, keys) in self.entry_refs(chunk) {
            if !match_(&structure_id) {
                continue;
            }
            for key in keys {
                let source = unpack(key);
                if let Some(shell) = self.cache.shell(source) {
                    if let Some(start) = shell.starts.get(&structure_id) {
                        let start = start.lock();
                        if start.is_valid()
                            && start
                                .piece_container
                                .pieces()
                                .iter()
                                .any(|p| p.live_bounding_box().is_inside_pos(pos))
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Run a non-`FEATURES` step body.
    fn run_step(
        &mut self,
        pos: ChunkPos,
        entry: Arc<crate::chunkgen::cache::GenEntry>,
        status: ChunkStatus,
        inputs: StepInputs,
    ) -> Result<(), String> {
        if entry.completed_at_least(status) {
            return Ok(());
        }
        let mut st = entry.lock.lock();
        match &st.status {
            EntryStatus::Done(done) if done.at_least(status) => return Ok(()),
            EntryStatus::Failed(e) => return Err(e.clone()),
            EntryStatus::Running(started) => {
                if started.index() > status.index() {
                    // The staircase moved past this status while we gathered.
                    return Ok(());
                }
                // Lost the race for this status: wait for the winner.
                while matches!(st.status, EntryStatus::Running(_)) {
                    entry.cond.wait(&mut st);
                }
                return Ok(());
            }
            _ => {}
        }
        st.status = EntryStatus::Running(status);
        let started = std::time::Instant::now();
        let result = catch_body(status, pos, || {
            self.step_body(pos, status, &entry, &mut st, inputs)
        });
        self.cache.stats.status_ns[status.index() as usize]
            .fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        match result {
            Ok(()) => {
                // The last reader of each step-only datum has run: `blender` is read by NOISE alone, `noise` by
                // SURFACE and CARVERS alone (verified: no other reader in this file or in `chunk.rs`/`carver.rs`).
                match status {
                    ChunkStatus::Noise => st.blender = None,
                    ChunkStatus::Carvers => st.noise = None,
                    _ => {}
                }
                st.status = EntryStatus::Done(status);
                entry.complete(status);
                entry.cond.notify_all();
                self.cache
                    .stats
                    .status_bodies
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.cache.stats.status_bodies_by_status[status.index() as usize]
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
            Err(e) => {
                st.status = EntryStatus::Failed(e.clone());
                entry.cond.notify_all();
                Err(e)
            }
        }
    }

    /// One status body (`ChunkStatusTasks`), with `st` locked.
    ///
    /// `CARVERS` receives the generator's compiled material rule for
    /// `topMaterial`, just as `generateCarvers` passes its `materialRule` into
    /// `applyCarvingMask` (`NoiseBasedChunkGenerator`, 26.3). The
    /// rule is a driver cache, so a pool worker that did not run this chunk's
    /// `SURFACE` step compiles it here on first use.
    fn step_body(
        &mut self,
        pos: ChunkPos,
        status: ChunkStatus,
        entry: &crate::chunkgen::cache::GenEntry,
        st: &mut EntryState,
        inputs: StepInputs,
    ) -> Result<(), String> {
        match status {
            ChunkStatus::Empty => Ok(()),
            ChunkStatus::StructureStarts => {
                // `ChunkStatusTasks.generateStructureStarts` →
                // `ChunkGenerator.createStructures` for this chunk.
                let mut structure_chunk = GenStructureChunk::default();
                let registry = self.data.structure_registry();
                create_structure_starts(
                    registry,
                    &self.structure_state,
                    &self.generator,
                    &mut self.rs,
                    &self.sampler,
                    self.cache.seed,
                    self.height_accessor,
                    pos,
                    &mut structure_chunk,
                );
                assert!(entry.shell.set(Arc::new(GenShell {
                    pos,
                    starts: structure_chunk.starts,
                })).is_ok(), "structure starts published twice");
                Ok(())
            }
            ChunkStatus::StructureReferences => {
                // `ChunkGenerator.createReferences` (`ChunkGenerator`), gathered before the claim.
                let StepInputs::References(refs) = inputs else {
                    return Err("missing reference inputs".into());
                };
                let _ = self.cache.publish_refs(entry, refs);
                Ok(())
            }
            ChunkStatus::Biomes => {
                // The proto chunk's arrays follow the level's height range
                // (`ChunkMap.createEmptyChunk`, `ChunkMap`); the
                // noise/surface/carver passes keep the settings band.
                let mut core = FeatureChunk::new(ProtoChunkSections::new_with_gen(
                    self.height_accessor.min_y,
                    self.height_accessor.height,
                    self.settings.min_y,
                    self.settings.height,
                    pos.x,
                    pos.z,
                ));
                // `ChunkStatusTasks.generateBiomes` creates the blender with the chunk and resolves the
                // biomes through it (ChunkStatusTasks).
                let blender = self.blender_at(pos);
                core.sections.fill_biomes_from_noise(
                    &self.generator.biome_source,
                    &self.sampler,
                    blender.as_ref(),
                );
                core.sections.publish_biome_palette(&self.cache.biome_palettes);
                st.blender = blender.map(Box::new);
                st.set_core(self.cache.acct(), pos, core);
                Ok(())
            }
            ChunkStatus::Noise => {
                let StepInputs::Beardifier(beardifier) = inputs else {
                    return Err("missing beardifier inputs".into());
                };
                let blender = st.blender.as_deref().cloned();
                let mut noise = crate::chunk::noise_chunk_blended_for(
                    &self.rs,
                    &self.settings,
                    pos.x,
                    pos.z,
                    Some(Arc::new(beardifier)),
                    blender,
                );
                let core = st.core.hot_mut(self.cache.acct()).ok_or("noise without biomes")?;
                crate::chunk::fill_blocks_into(&mut noise, &self.settings, &mut core.sections);
                st.noise = Some(Box::new(noise));
                Ok(())
            }
            ChunkStatus::Surface => {
                let core = st.core.hot_mut(self.cache.acct()).ok_or("surface without biomes")?;
                let noise = st.noise.as_mut().ok_or("surface without noise")?;
                let rule = self.compiled_surface.get_or_insert_with(|| {
                    self.rule_source.apply(core.sections.gen_min_y, core.sections.gen_depth, self.surface_system.get_sea_level(), &mut self.rs)
                });
                self.surface_system.build_surface(
                    self.rs.seed,
                    &self.generator.biome_source,
                    &self.sampler,
                    self.settings.use_legacy_random_source,
                    &mut core.sections,
                    noise,
                    rule,
                    &mut self.biome_cache,
                );
                Ok(())
            }
            ChunkStatus::Carvers => {
                let core = st.core.hot_mut(self.cache.acct()).ok_or("carvers without biomes")?;
                let noise = st.noise.as_mut().ok_or("carvers without noise")?;
                // SURFACE precedes CARVERS in the staircase, but another pool
                // worker may have run it; compile here when this driver is
                // cold. Reusing the rule for `topMaterial` (reset per call)
                // drops the per-carved-block recompile of the whole tree.
                let compiled = self.compiled_surface.get_or_insert_with(|| {
                    self.rule_source.apply(
                        core.sections.gen_min_y,
                        core.sections.gen_depth,
                        self.surface_system.get_sea_level(),
                        &mut self.rs,
                    )
                });
                if self.cache.config.is_turbo() {
                    core.sections.carving_mask = crate::carver::apply_canyon_carvers(
                        &mut self.rs,
                        self.cache.seed,
                        &mut core.sections,
                        noise,
                        &self.generator.biome_source,
                        &self.sampler,
                        compiled,
                        &self.surface_system,
                        &mut self.biome_cache,
                        self.data.carvers_table(),
                    );
                } else {
                    let mask = crate::carver::apply_carvers_traced(
                        &mut self.rs,
                        self.cache.seed,
                        &mut core.sections,
                        noise,
                        &self.generator.biome_source,
                        &self.sampler,
                        compiled,
                        &self.surface_system,
                        &mut self.biome_cache,
                        self.data.carvers_table(),
                        None,
                    );
                    core.sections.carving_mask = Some(mask);
                }
                Ok(())
            }
            other => Err(format!("unexpected step body {other:?}")),
        }
    }

    /// The `FEATURES` step: decorate the 3×3 around `pos` in canonical order.
    fn run_features(
        &mut self,
        pos: ChunkPos,
        entry: Arc<crate::chunkgen::cache::GenEntry>,
        _inputs: StepInputs,
    ) -> Result<(), String> {
        if entry.completed_at_least(ChunkStatus::Features) {
            return Ok(());
        }
        // Claim the entry status; the entry lock is *not* held while the
        // passes run (they take the 3×3 entry locks themselves).
        {
            let mut st = entry.lock.lock();
            match &st.status {
                EntryStatus::Done(done) if done.at_least(ChunkStatus::Features) => return Ok(()),
                EntryStatus::Failed(e) => return Err(e.clone()),
                EntryStatus::Running(started) => {
                    if started.index() > ChunkStatus::Features.index() {
                        // The staircase moved past this status.
                        return Ok(());
                    }
                    while matches!(st.status, EntryStatus::Running(_)) {
                        entry.cond.wait(&mut st);
                    }
                    return Ok(());
                }
                _ => {}
            }
            st.status = EntryStatus::Running(ChunkStatus::Features);
        }
        let started = std::time::Instant::now();
        let result = catch_body(ChunkStatus::Features, pos, || self.decorate_neighbourhood(pos));
        self.cache.stats.status_ns[ChunkStatus::Features.index() as usize]
            .fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        let mut st = entry.lock.lock();
        match result {
            Ok(()) => {
                st.status = EntryStatus::Done(ChunkStatus::Features);
                entry.complete(ChunkStatus::Features);
                entry.cond.notify_all();
                self.cache
                    .stats
                    .status_bodies
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.cache.stats.status_bodies_by_status[ChunkStatus::Features.index() as usize]
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
            Err(e) => {
                st.status = EntryStatus::Failed(e.clone());
                entry.cond.notify_all();
                Err(e)
            }
        }
    }

    /// Run the decoration passes for the 3×3 around `pos`, each through
    /// [`Self::run_pass_ordered`]. The `pos ± 2` CARVERS frontier is ensured first.
    fn decorate_neighbourhood(&mut self, pos: ChunkPos) -> Result<(), String> {
        for dx in -2..=2 {
            for dz in -2..=2 {
                self.ensure(ChunkPos::new(pos.x + dx, pos.z + dz), ChunkStatus::Carvers)?;
            }
        }
        for dz in -1..=1 {
            for dx in -1..=1 {
                self.run_pass_ordered(ChunkPos::new(pos.x + dx, pos.z + dz))?;
            }
        }
        Ok(())
    }

    /// Runs the decoration pass of `center` alone (its own features, claimed once), after the terrain it needs
    /// (carvers over its 5 x 5). The live FEATURES step runs the passes of the whole 3 x 3 in canonical order
    /// (`decorate_neighbourhood`); this runs one pass in the order the caller gives, for a reproduction of a recorded
    /// decoration sequence (`cargo xtask worldgen-diff --driver`).
    pub fn decorate_only(&mut self, center: ChunkPos) -> Result<(), String> {
        for dx in -2..=2 {
            for dz in -2..=2 {
                self.ensure(ChunkPos::new(center.x + dx, center.z + dz), ChunkStatus::Carvers)?;
            }
        }
        self.run_pass_ordered(center)
    }

    /// Runs the decoration pass of `center` alone without widening the CARVERS ensure beyond
    /// `decorate_pass`'s own `±1` requirement. Used by `beichen-pregen`'s phase-wave scheduler
    /// (which already ensured `fresh ⊕ 2` at `CARVERS`, matching `decorate_neighbourhood` with
    /// zero extra halo chunks).
    pub fn decorate_pass_only(&mut self, center: ChunkPos) -> Result<(), String> {
        self.run_pass_ordered(center)
    }

    /// Claim-or-wait for the decoration pass of `center`. In
    /// [`DecoOrder::PhaseOrdered`] mode it additionally runs first every
    /// conflicting pass of smaller [`deco_phase`]; claim-or-wait alone is the
    /// live server's vanilla-faithful schedule.
    ///
    /// Vanilla's `FEATURES` step writes one chunk into its neighbours
    /// (`ChunkPyramid`: `blockStateWriteRadius(1)`; writes outside
    /// the 3×3 are refused by `WorldGenRegion.ensureCanWrite`,
    /// `WorldGenRegion`) and no lock orders two neighbouring
    /// `FEATURES` tasks (`ChunkStatusTasks.generateFeatures`,
    /// `ChunkStatusTasks`, schedules no dependency between them;
    /// `GenerationChunkHolder.applyStep`, `GenerationChunkHolder`).
    /// Vanilla therefore leaves the relative order of two overlapping passes
    /// unspecified, and claim-or-wait reproduces that freedom: overlapping
    /// passes can write different blocks from run to run. The ordered mode
    /// fixes the order where reproducibility matters (`beichen-pregen`):
    /// passes conflict when their centres are within
    /// [`DECO_CONFLICT_RADIUS`] chunks; conflicting passes run in ascending
    /// phase, and equal-phase passes never conflict. A pass waits only on
    /// strictly smaller phases, so the waits form no cycle and the recursion
    /// depth is bounded by `DECO_PHASE_MODULUS²`.
    fn run_pass_ordered(&mut self, center: ChunkPos) -> Result<(), String> {
        if !self.cache.claim_decoration(center) {
            // Another worker owns this pass: wait for it to finish.
            self.cache.wait_decoration(center);
            return Ok(());
        }
        // A panicking pass must not leave the claim `Running` (its waiters
        // would hang): the guard releases it on unwind.
        let guard = DecoClaimGuard {
            cache: self.cache.clone(),
            center,
            released: false,
        };
        let result = self.decorate_pass(center);
        // Waiters proceed even when the pass failed, so nothing hangs.
        self.cache.finish_decoration(center);
        guard.release();
        result
    }

    /// The predecessors of `center` (smaller phase, within the conflict
    /// radius) run first, then the pass itself. Only in
    /// [`DecoOrder::PhaseOrdered`] mode; with [`DecoOrder::ClaimOrWait`] —
    /// the live server — the pass runs whenever it is claimed, which is
    /// vanilla's schedule semantics (vanilla orders no two neighbouring
    /// `FEATURES` tasks, `ChunkStatusTasks`).
    fn decorate_pass(&mut self, center: ChunkPos) -> Result<(), String> {
        // A pass needs its own 3×3 at CARVERS.
        for dx in -1..=1 {
            for dz in -1..=1 {
                self.ensure(ChunkPos::new(center.x + dx, center.z + dz), ChunkStatus::Carvers)?;
            }
        }
        if let DecoOrder::PhaseOrdered { bounds } = self.cache.deco_order {
            let phase = deco_phase(center);
            for dz in -DECO_CONFLICT_RADIUS..=DECO_CONFLICT_RADIUS {
                for dx in -DECO_CONFLICT_RADIUS..=DECO_CONFLICT_RADIUS {
                    let other = ChunkPos::new(center.x + dx, center.z + dz);
                    // A predecessor outside `bounds` never runs (see
                    // `DecoOrder::PhaseOrdered`), so it needs no ordering.
                    if other != center && bounds.contains(other) && deco_phase(other) < phase {
                        self.run_pass_ordered(other)?;
                    }
                }
            }
        }
        // Vanilla's `ReportedException` aborts a pass; the port records the
        // first out-of-region access and stops at the next feature boundary,
        // keeping whatever the pass placed (failing the chunk would hand clients
        // an empty chunk).
        if let Err(err) = self.decorate_center(center) {
            tracing::warn!("worldgen decoration {center:?}: {err}");
        }
        Ok(())
    }

    /// One decoration pass (`ChunkGenerator.applyBiomeDecoration` for
    /// `center`), with the 3×3 entries locked in ascending key order.
    fn decorate_center(&mut self, center: ChunkPos) -> Result<(), String> {
        // Resolve the starts this pass places *before* taking the write locks.
        let refs = self.entry_refs(center);
        let placement = self.resolve_placement(&refs);
        // The pass's footprint (`GenCache::footprint`): the 5×5 around `center`,
        // locked before any other lock of the pass, in one ascending order. The
        // 3×3 is written; the ring is read (`CacheReads`) and receives entities.
        // Passes with overlapping footprints run one after the other, the rest
        // in parallel. The apply below holds the 3×3 entry guards and the
        // `StructureStart` locks of the starts it places. `resolve_placement`
        // above runs before this lock and holds no entry, so it cannot join a cycle.
        let footprint = self.cache.footprint(center);
        let waited = std::time::Instant::now();
        let _footprint = crate::chunkgen::cache::lock_footprint_for(center, &footprint);
        self.cache
            .stats
            .footprint_wait_ns
            .fetch_add(waited.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        let entries: Vec<Arc<crate::chunkgen::cache::GenEntry>> = footprint
            .iter()
            .filter(|e| (e.pos.x - center.x).abs() <= 1 && (e.pos.z - center.z).abs() <= 1)
            .cloned()
            .collect();
        let positions: Vec<ChunkPos> = entries.iter().map(|e| e.pos).collect();
        let mut guards = crate::chunkgen::cache::lock_all(&entries);
        for (i, guard) in guards.iter_mut().enumerate() {
            let core = guard.core.hot_mut(self.cache.acct()).ok_or_else(|| {
                format!("decoration: chunk {:?} is below BIOMES", positions[i])
            })?;
            // `ChunkStatusTasks.generateFeatures` start:
            // `Heightmap.primeHeightmaps(chunk, FINAL_HEIGHTMAPS)`.
            core.heightmaps.prime_all(&core.sections);
        }
        let mut lut = [u8::MAX; 9];
        let min_x = center.x - 1;
        let min_z = center.z - 1;
        for (i, pos) in positions.iter().enumerate() {
            let dx = pos.x - min_x;
            let dz = pos.z - min_z;
            if (dx as u32) < 3 && (dz as u32) < 3 {
                lut[(dz * 3 + dx) as usize] = i as u8;
            }
        }
        let mut region = LockedRegion {
            min_x,
            min_z,
            lut,
            chunks: guards,
        };
        // Reads beyond the 3×3 go through the cache (r8 read radius); the ring is inside the footprint.
        let outer = CacheReads {
            cache: &self.cache,
            center,
            min_y: self.height_accessor.min_y,
        };
        // The light model: the neighbours whose decoration finished before this pass (`light_initialised_at`).
        // The nether has no sky light (`the_nether` dimension type, `has_skylight: false`): there the light term
        // keeps its old answer (every column lit), since its brightness is block light, which the model does not carry.
        let decorated_before = (self.preset != "nether" && !crate::feature::region::light_model_off())
            .then(|| self.cache.decorated_neighbours(center));
        let result = apply_biome_decoration_staged_with_turbo(
            &mut region,
            (center.x, center.z),
            &self.preset,
            self.worldgen.clone(),
            &self.generator.biome_source,
            &self.sampler,
            self.data.feature_registry(),
            Some(&placement),
            Some(&self.generator),
            Some(&outer),
            self.shape_updater.clone(),
            Some(self.data.clone()),
            decorated_before,
            self.cache.config.is_turbo(),
        );
        self.cache
            .stats
            .decoration_passes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Vanilla's `ReportedException` aborts the pass; the port records the
        // first out-of-region access and stops at the next feature boundary.
        // The chunk keeps whatever the pass placed before that — log and treat
        // the pass as complete (failing it would hand clients an empty chunk).
        if let Err(err) = result {
            tracing::warn!("worldgen decoration {center:?}: {err}");
        }
        Ok(())
    }

    /// `StructureManager.startsForStructure` for the pass's center: the shared
    /// resolution in `structure::check::resolve_structure_placement`, with the
    /// source chunks' starts read out of the generator's `GenShell` cache.
    fn resolve_placement(&self, refs: &[(String, Vec<i64>)]) -> StructurePlacement {
        resolve_structure_placement(self.structure_registry(), refs, |source, id| {
            self.cache
                .shell(source)
                .and_then(|shell| shell.starts.get(id).cloned())
        })
    }
}

/// Run a step body, converting a panic into an error so the entry is marked
/// `Failed` (waiters fail fast instead of hanging) and the worker survives.
fn catch_body(
    status: ChunkStatus,
    pos: ChunkPos,
    f: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match beichen_fault::recoverable(f) {
        Ok(r) => r,
        Err(msg) => Err(format!("panic in the {} step of {pos:?}: {msg}", status.name())),
    }
}

/// Releases a decoration claim on unwind (see `decorate_neighbourhood`).
struct DecoClaimGuard {
    cache: Arc<GenCache>,
    center: ChunkPos,
    released: bool,
}

impl DecoClaimGuard {
    fn release(mut self) {
        self.released = true;
    }
}

impl Drop for DecoClaimGuard {
    fn drop(&mut self) {
        if !self.released {
            self.cache.fail_decoration(self.center);
        }
    }
}

/// Phase modulus of the decoration passes (see `GenDriver::run_pass_ordered`).
pub const DECO_PHASE_MODULUS: i32 = 4;
/// Passes whose centres are at most this many chunks apart on both axes
/// conflict. A pass's block writes stay in its 3×3 (`WorldGenRegion.
/// ensureCanWrite`, `WorldGenRegion`; structure pieces are
/// clipped to the centre chunk by `ChunkGenerator.getWritableArea`,
/// `ChunkGenerator`, through `StructureStart.placeInChunk`,
/// `StructureStart`, and template entities to the same box,
/// `StructureTemplate`) and feature reads reach two chunks from
/// the centre, so a read of one pass can meet a write of another only at
/// centre distance ≤ 2 + 1.
pub const DECO_CONFLICT_RADIUS: i32 = 3;

/// Conservative per-axis cache reach of a future `PhaseOrdered` request:
/// one chunk to a primary pass, at most 15 strictly descending predecessor
/// edges, one chunk to its CARVERS neighbours, one more to their BIOMES
/// neighbours, and eight to the latter's STRUCTURE_STARTS
/// (`ChunkPyramid`).
pub const PHASE_ORDERED_CACHE_MARGIN: i32 = 1
    + (DECO_PHASE_MODULUS * DECO_PHASE_MODULUS - 1) * DECO_CONFLICT_RADIUS
    + 2
    + crate::chunkgen::cache::DECO_READ_RADIUS;

/// Phase of a decoration pass. Centres of equal phase differ by at least
/// `DECO_PHASE_MODULUS` on one axis, so their passes never share a chunk.
pub fn deco_phase(center: ChunkPos) -> i32 {
    center.x.rem_euclid(DECO_PHASE_MODULUS) * DECO_PHASE_MODULUS
        + center.z.rem_euclid(DECO_PHASE_MODULUS)
}

#[cfg(test)]
mod worker_handoff_tests {
    use super::*;

    /// One generator pool shares `GenCache` between workers, but the compiled
    /// material rule is a driver field. A worker that did not run `SURFACE`
    /// must still be able to run the next `CARVERS` step of the same chunk.
    #[test]
    fn carvers_accept_surface_from_another_worker() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let pos = ChunkPos::new(0, 0);
        let mut surface_worker = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        let mut carver_worker = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        assert!(carver_worker.compiled_surface.is_none(), "the carver worker must start cold");

        surface_worker
            .ensure_complete(pos, ChunkStatus::Surface)
            .expect("surface worker generates the chunk through SURFACE");
        assert!(surface_worker.compiled_surface.is_some());
        assert!(carver_worker.compiled_surface.is_none());

        carver_worker
            .ensure_complete(pos, ChunkStatus::Carvers)
            .expect("a cold worker must run CARVERS after another worker completed SURFACE");
        assert!(carver_worker.compiled_surface.is_some());
        assert_eq!(
            cached_status(&cache, pos).map(|(status, _, _)| status),
            Some(ChunkStatus::Carvers)
        );
    }
}

#[cfg(test)]
mod deco_order_tests {
    use super::*;

    /// Conflicting centres have different phases, so exactly one of two
    /// conflicting passes waits for the other.
    #[test]
    fn conflicting_passes_have_different_phases() {
        let r = DECO_CONFLICT_RADIUS;
        for ax in -8..=8 {
            for az in -8..=8 {
                let a = ChunkPos::new(ax, az);
                assert!((0..DECO_PHASE_MODULUS * DECO_PHASE_MODULUS).contains(&deco_phase(a)));
                for dx in -r..=r {
                    for dz in -r..=r {
                        let b = ChunkPos::new(ax + dx, az + dz);
                        if b != a {
                            assert_ne!(deco_phase(a), deco_phase(b), "{a:?} conflicts with {b:?}");
                        }
                    }
                }
            }
        }
    }

    /// Equal-phase centres never conflict: their passes touch disjoint chunks.
    #[test]
    fn equal_phase_centres_are_out_of_conflict_range() {
        let r = DECO_CONFLICT_RADIUS;
        for ax in -8..=8 {
            for az in -8..=8 {
                for bx in -8..=8 {
                    for bz in -8..=8 {
                        let (a, b) = (ChunkPos::new(ax, az), ChunkPos::new(bx, bz));
                        if a != b && deco_phase(a) == deco_phase(b) {
                            let d = (ax - bx).abs().max((az - bz).abs());
                            assert!(d > r, "{a:?} and {b:?} share a phase at distance {d}");
                        }
                    }
                }
            }
        }
    }
}

/// A gathered input for one step body.
enum StepInputs {
    None,
    /// `ChunkGenerator.createReferences` result, read from the source shells before the claim.
    References(rustc_hash::FxHashMap<String, Vec<i64>>),
    Beardifier(Beardifier),
}

/// `RegionChunks` over the 3×3 locked entry set (`WorldGenRegion`'s
/// `StaticCache2D<GenerationChunkHolder>`).
struct LockedRegion<'a> {
    min_x: i32,
    min_z: i32,
    lut: [u8; 9],
    chunks: Vec<MutexGuard<'a, EntryState>>,
}

/// [`OuterReads`] over the generator cache: `WorldGenRegion.getChunk`'s
/// wider read radius (r8). Each read takes the target entry's lock briefly
/// and never holds two. Within the pass's footprint (`DECO_FOOTPRINT_RADIUS`)
/// the pass holds the entries, so no other pass writes them meanwhile; beyond
/// it the access is counted (`GenStats::outer_reads_outside_footprint`).
struct CacheReads<'a> {
    cache: &'a GenCache,
    center: ChunkPos,
    min_y: i32,
}

impl CacheReads<'_> {
    /// The entry of `pos`. An access outside the footprint is counted: it is
    /// not excluded from the passes that write there.
    fn entry_of(&self, pos: ChunkPos) -> Arc<crate::chunkgen::cache::GenEntry> {
        let r = crate::chunkgen::cache::DECO_FOOTPRINT_RADIUS;
        if (pos.x - self.center.x).abs() > r || (pos.z - self.center.z).abs() > r {
            self.cache
                .stats
                .outer_reads_outside_footprint
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.cache.entry(pos)
    }
}

impl crate::feature::region::OuterReads for CacheReads<'_> {
    fn block_state(&self, pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
        let entry = self.entry_of(ChunkPos::new(pos.x >> 4, pos.z >> 4));
        let mut st = entry.lock.lock();
        match st.core.hot_mut(self.cache.acct()) {
            Some(core) => core.sections.get(
                (pos.x & 15) as usize,
                pos.y,
                (pos.z & 15) as usize,
            ),
            // Vanilla's ProtoChunk at STRUCTURE_STARTS reads as air.
            None => mc_data::block::BlockState::AIR,
        }
    }

    fn height(&self, ty: crate::structure::HeightmapType, x: i32, z: i32) -> i32 {
        let entry = self.entry_of(ChunkPos::new(x >> 4, z >> 4));
        let mut st = entry.lock.lock();
        let Some(core) = st.core.hot_mut(self.cache.acct()) else {
            return self.min_y;
        };
        let local_x = (x & 15) as usize;
        let local_z = (z & 15) as usize;
        if ty.is_worldgen() {
            let c = &core.sections;
            return if ty == crate::structure::HeightmapType::WorldSurfaceWg {
                c.world_surface_wg[local_x + (local_z << 4)]
            } else {
                c.ocean_floor_wg[local_x + (local_z << 4)]
            };
        }
        // `ChunkAccess.getHeight` primes a missing map on first read
        // (`ChunkAccess`).
        let crate::feature::region::FeatureChunk {
            sections,
            heightmaps,
            ..
        } = core;
        heightmaps.get_or_prime(ty, sections, local_x, local_z)
    }

    fn add_entity(&self, chunk: (i32, i32), entity: crate::structure::world::GeneratedEntity) {
        let entry = self.entry_of(ChunkPos::new(chunk.0, chunk.1));
        let mut st = entry.lock.lock();
        if let Some(core) = st.core.hot_mut(self.cache.acct()) {
            core.entities.push(entity);
        }
    }

    fn min_y(&self) -> i32 {
        self.min_y
    }
}

impl LockedRegion<'_> {
    #[inline(always)]
    fn try_index_of(&self, chunk_x: i32, chunk_z: i32) -> Option<usize> {
        let dx = (chunk_x - self.min_x) as u32;
        let dz = (chunk_z - self.min_z) as u32;
        if dx < 3 && dz < 3 {
            let idx = self.lut[(dz * 3 + dx) as usize];
            if idx != u8::MAX {
                return Some(idx as usize);
            }
        }
        None
    }

    #[inline(always)]
    fn index_of(&self, chunk_x: i32, chunk_z: i32) -> usize {
        self.try_index_of(chunk_x, chunk_z)
            .unwrap_or_else(|| panic!("chunk [{chunk_x}, {chunk_z}] outside the region"))
    }
}

impl RegionChunks for LockedRegion<'_> {
    #[inline(always)]
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.try_index_of(chunk_x, chunk_z).is_some()
    }

    fn chunk(&self, chunk_x: i32, chunk_z: i32) -> &FeatureChunk {
        let i = self.index_of(chunk_x, chunk_z);
        self.chunks[i]
            .core
            .hot()
            .expect("decoration region chunk below BIOMES")
    }

    fn chunk_mut(&mut self, chunk_x: i32, chunk_z: i32) -> &mut FeatureChunk {
        let i = self.index_of(chunk_x, chunk_z);
        self.chunks[i]
            .core
            .hot_loaded_mut()
            .expect("decoration region chunk below BIOMES")
    }

    fn direct_3x3_ptrs(&mut self, center_x: i32, center_z: i32) -> Option<[*mut FeatureChunk; 9]> {
        if center_x - 1 != self.min_x || center_z - 1 != self.min_z {
            return None;
        }
        let mut ptrs = [std::ptr::null_mut::<FeatureChunk>(); 9];
        for slot in 0..9 {
            let idx = self.lut[slot];
            if idx == u8::MAX {
                return None;
            }
            let fc = self.chunks[idx as usize].core.hot_loaded_mut()?;
            ptrs[slot] = fc as *mut FeatureChunk;
        }
        Some(ptrs)
    }
}

/// Test-only accessor: the cached proto chunk of `pos` (the engine's
/// `generate` output keeps it alive for neighbours).
pub fn cached_proto(cache: &GenCache, pos: ChunkPos) -> Option<FeatureChunk> {
    let entry = cache.entry(pos);
    let mut st = entry.lock.lock();
    let out = st.core.hot_mut(cache.acct()).map(|c| c.clone());
    out
}

/// Test-only accessor: `(status, has_shell, has_noise)` of `pos`.
pub fn cached_status(cache: &GenCache, pos: ChunkPos) -> Option<(ChunkStatus, bool, bool)> {
    let entry = cache.entry(pos);
    let st = entry.lock.lock();
    match &st.status {
        EntryStatus::Done(d) => Some((*d, entry.shell.get().is_some(), st.noise.is_some())),
        _ => None,
    }
}

/// Test-only: the number of cached entries.
pub fn cached_entries(cache: &GenCache) -> usize {
    cache.entry_count()
}

/// Test-only: proto block state of a cached chunk.
pub fn cached_block(
    cache: &GenCache,
    pos: ChunkPos,
    x: usize,
    y: i32,
    z: usize,
) -> Option<mc_data::block::BlockState> {
    let entry = cache.entry(pos);
    let mut st = entry.lock.lock();
    let out = st.core.hot_mut(cache.acct()).map(|c| c.sections.get(x, y, z));
    out
}

/// The biome source and climate sampler of one preset: all that a biome lookup needs
/// (`ServerLevel.getUncachedNoiseBiome`, `ServerLevel`). A [`GenDriver`] also builds the
/// structure state (`ensure_structures_generated`, seconds per driver in a debug build) and the surface
/// system. Those are for generation and structure queries, and building them on the tick thread just to
/// sample one biome stalled the tick. The sampler comes from the same `RandomState` and seed a driver uses,
/// so the answers are identical.
pub struct BiomeProbe {
    biome_source: crate::biome_source::BiomeSource,
    sampler: Sampler,
}

impl BiomeProbe {
    pub fn new(data: &WorldgenData, preset: &str, seed: i64) -> Self {
        Self::new_with_config(data, preset, seed, crate::WorldgenConfig::vanilla())
    }

    pub fn new_with_config(
        data: &WorldgenData,
        preset: &str,
        seed: i64,
        config: crate::WorldgenConfig,
    ) -> Self {
        let generator = NoiseChunkGenerator::from_data(data, preset);
        let settings_id = data.settings_for_preset(preset);
        let eff_seed = config.effective_seed(seed);
        let rs = RandomState::from_data_with_profile(data, &settings_id, eff_seed, config.profile);
        let sampler = Sampler::from_router(rs.router());
        Self { biome_source: generator.biome_source, sampler }
    }

    /// `BiomeSource.getNoiseBiome(quartX, quartY, quartZ, sampler)`.
    pub fn uncached_noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        self.biome_source.get_noise_biome(quart_x, quart_y, quart_z, &self.sampler)
    }
}

#[cfg(test)]
mod structure_start_cache_tests {
    use crate::structure::check::fill_structure_references;
    use rustc_hash::FxHashMap;
    use std::sync::atomic::Ordering;
    use super::*;
    use crate::structure::{
        BoundingBox, ChunkGeneratorAccess, PieceState, PiecesContainer, StructurePiece,
        StructurePiecesBuilder, StructureRef, StructureStart, StructureLevel, TerrainAdjustment,
    };

    type Starts = FxHashMap<String, Arc<parking_lot::Mutex<StructureStart>>>;

    struct TestPiece {
        state: PieceState,
    }

    impl StructurePiece for TestPiece {
        fn state(&self) -> &PieceState {
            &self.state
        }

        fn state_mut(&mut self) -> &mut PieceState {
            &mut self.state
        }

        fn get_type_name(&self) -> &'static str {
            "test:piece"
        }

        fn post_process(
            &self,
            _level: &mut dyn StructureLevel,
            _generator: &dyn ChunkGeneratorAccess,
            _random: &mut mc_random::WorldgenRandom,
            _chunk_bb: &BoundingBox,
            _chunk_pos: ChunkPos,
            _reference_pos: mc_data::math::BlockPos,
        ) {
        }
    }

    fn valid_start(id: &str, source: ChunkPos, bb: BoundingBox) -> StructureStart {
        let mut builder = StructurePiecesBuilder::new();
        builder.add_piece(Box::new(TestPiece {
            state: PieceState::new(0, bb),
        }));
        StructureStart {
            structure: Some(StructureRef {
                id: id.to_string(),
                terrain_adaptation: TerrainAdjustment::None,
            }),
            piece_container: builder.build(),
            chunk_pos: source,
            references: 0,
        }
    }

    fn invalid_start(id: &str, source: ChunkPos) -> StructureStart {
        StructureStart {
            structure: Some(StructureRef {
                id: id.to_string(),
                terrain_adaptation: TerrainAdjustment::None,
            }),
            piece_container: PiecesContainer::default(),
            chunk_pos: source,
            references: 0,
        }
    }

    fn starts(entries: Vec<(&str, StructureStart)>) -> Starts {
        entries
            .into_iter()
            .map(|(id, start)| (id.to_string(), Arc::new(parking_lot::Mutex::new(start))))
            .collect()
    }

    fn mark_starts_done(cache: &GenCache, pos: ChunkPos) -> Arc<GenEntry> {
        let entry = cache.entry(pos);
        let mut st = entry.lock.lock();
        st.status = EntryStatus::Done(ChunkStatus::StructureStarts);
        entry.complete(ChunkStatus::StructureStarts);
        drop(st);
        entry
    }

    fn publish_starts(cache: &GenCache, pos: ChunkPos, shell_starts: Starts) {
        let entry = cache.entry(pos);
        assert!(
            entry
                .shell
                .set(Arc::new(GenShell { pos, starts: shell_starts }))
                .is_ok(),
            "shell published twice for {pos:?}"
        );
        mark_starts_done(cache, pos);
    }

    fn publish_empty(cache: &GenCache, pos: ChunkPos) {
        publish_starts(cache, pos, Starts::default());
    }

    fn legacy_references(cache: &GenCache, target: ChunkPos) -> FxHashMap<String, Vec<i64>> {
        let mut sources: Vec<(ChunkPos, Arc<GenShell>)> = Vec::new();
        for dx in -8..=8 {
            for dz in -8..=8 {
                let p = ChunkPos::new(target.x + dx, target.z + dz);
                if let Some(shell) = cache.shell_if_non_empty(p) {
                    sources.push((p, shell));
                }
            }
        }
        fill_structure_references(
            target,
            sources.iter().map(|(p, shell)| (*p, &shell.starts)),
        )
    }

    /// Differential check against the previous full-ring shared-map scan,
    /// including source order for `fill_structure_references`, empty shells,
    /// invalid starts, non-intersecting starts, and a completed entry without
    /// a published shell (fallback path). Then an adjacent target reuses the
    /// shared index: only the new column's sources miss, even on a different worker.
    #[test]
    fn references_match_legacy_ring_scan_and_adjacent_reuse() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let target = ChunkPos::new(0, 0);

        for dx in -8..=8 {
            for dz in -8..=8 {
                let p = ChunkPos::new(target.x + dx, target.z + dz);
                match (dx, dz) {
                    (0, 0) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:alpha",
                            valid_start("test:alpha", p, BoundingBox::new(2, 64, 3, 4, 66, 5)),
                        )]),
                    ),
                    (-8, 8) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:alpha",
                            valid_start("test:alpha", p, BoundingBox::new(0, 64, 0, 1, 64, 1)),
                        )]),
                    ),
                    (-5, -5) => publish_starts(
                        &cache,
                        p,
                        starts(vec![("test:alpha", invalid_start("test:alpha", p))]),
                    ),
                    (0, -2) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:alpha",
                            valid_start("test:alpha", p, BoundingBox::new(-2, 0, 4, 3, 4, 18)),
                        )]),
                    ),
                    (2, 0) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:alpha",
                            valid_start("test:alpha", p, BoundingBox::new(0, 10, 0, 10, 12, 10)),
                        )]),
                    ),
                    (-1, 0) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:beta",
                            valid_start("test:beta", p, BoundingBox::new(-10, 60, -5, 4, 70, 3)),
                        )]),
                    ),
                    (5, 5) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:gamma",
                            valid_start("test:gamma", p, BoundingBox::new(100, 0, 100, 120, 10, 120)),
                        )]),
                    ),
                    (8, -8) => publish_starts(
                        &cache,
                        p,
                        starts(vec![(
                            "test:beta",
                            valid_start("test:beta", p, BoundingBox::new(15, 64, 15, 20, 65, 20)),
                        )]),
                    ),
                    (3, -3) => {
                        // Completed STRUCTURE_STARTS with no published shell:
                        // this is not evidence that the source is permanently empty.
                        mark_starts_done(&cache, p);
                    }
                    _ => publish_empty(&cache, p),
                }
            }
        }

        let expected = legacy_references(&cache, target);
        assert!(expected.contains_key("test:alpha"), "expected alpha references");
        assert!(expected.contains_key("test:beta"), "expected beta references");
        assert!(!expected.contains_key("test:gamma"), "gamma does not intersect the target");

        let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        driver
            .ensure(target, ChunkStatus::StructureReferences)
            .expect("references step");
        let actual = cache
            .with_references(target, |refs| refs.clone())
            .expect("non-empty references published");
        assert_eq!(actual, expected, "references must match the legacy ring scan exactly");
        assert!(cache.has_nonempty_refs());
        cache.with_published_ref_ids(|ids| {
            assert!(ids.contains("test:alpha"));
            assert!(ids.contains("test:beta"));
            assert!(!ids.contains("test:gamma"));
        });

        assert_eq!(cache.start_index.lookups.load(Ordering::Relaxed), 289);
        let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        let target2 = ChunkPos::new(1, 0);
        for z in -8..=8 {
            let p = ChunkPos::new(9, z);
            if z == 0 {
                publish_starts(
                    &cache,
                    p,
                    starts(vec![(
                        "test:beta",
                        valid_start("test:beta", p, BoundingBox::new(18, 64, 2, 22, 66, 4)),
                    )]),
                );
            } else {
                publish_empty(&cache, p);
            }
        }
        let expected2 = legacy_references(&cache, target2);
        driver
            .ensure(target2, ChunkStatus::StructureReferences)
            .expect("adjacent references step");
        let actual2 = cache
            .with_references(target2, |refs| refs.clone())
            .expect("adjacent non-empty references published");
        assert_eq!(actual2, expected2);

        assert_eq!(cache.start_index.lookups.load(Ordering::Relaxed), 289 + 17);
        assert_eq!(cache.with_references(target, |refs| refs.clone()), Some(expected));
    }

    /// A re-created source must not retain an old shell or a completed bit.
    #[test]
    fn eviction_invalidates_pages_and_releases_shells() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let target = ChunkPos::new(0, 0);
        let source = ChunkPos::new(2, 0);

        for dx in -8..=8 {
            for dz in -8..=8 {
                let p = ChunkPos::new(target.x + dx, target.z + dz);
                if p != source {
                    publish_empty(&cache, p);
                }
            }
        }
        let shell = Arc::new(GenShell {
            pos: source,
            starts: starts(vec![(
                "test:before",
                valid_start("test:before", source, BoundingBox::new(0, 0, 0, 5, 5, 5)),
            )]),
        });
        let weak = Arc::downgrade(&shell);
        let entry = cache.entry(source);
        assert!(entry.shell.set(shell).is_ok());
        mark_starts_done(&cache, source);
        drop(entry);

        let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        driver
            .ensure(target, ChunkStatus::StructureReferences)
            .expect("first references step");
        cache
            .with_references(target, |refs| {
                assert!(refs.contains_key("test:before"));
            })
            .expect("before references");

        assert!(cache.evict_outside(|_| false) > 0);
        assert_eq!(cache.entry_count(), 0);
        assert_eq!(
            weak.strong_count(),
            0,
            "evicted pages must not retain shell handles"
        );

        let detect = ChunkPos::new(3, 3);
        for dx in -8..=8 {
            for dz in -8..=8 {
                let p = ChunkPos::new(target.x + dx, target.z + dz);
                if p == source || p == detect {
                    continue;
                }
                publish_empty(&cache, p);
            }
        }
        publish_starts(
            &cache,
            source,
            starts(vec![(
                "test:after",
                valid_start("test:after", source, BoundingBox::new(1, 0, 1, 4, 8, 4)),
            )]),
        );
        let detect_entry = cache.entry(detect);
        assert!(!detect_entry.completed_at_least(ChunkStatus::StructureStarts));

        driver
            .ensure(target, ChunkStatus::StructureReferences)
            .expect("references after eviction");
        assert!(
            detect_entry.completed_at_least(ChunkStatus::StructureStarts),
            "an evicted entry in the ring must be ensured again, not skipped from a stale summary"
        );
        let actual = cache
            .with_references(target, |refs| refs.clone())
            .expect("after references");
        assert!(actual.contains_key("test:after"));
        assert!(!actual.contains_key("test:before"));
        assert_eq!(actual, legacy_references(&cache, target));
    }

    /// A ring source whose STRUCTURE_STARTS is running with its shell not yet
    /// published must be waited on through the index, then cached
    /// and referenced once another worker publishes it.
    #[test]
    fn ring_waits_for_concurrent_structure_starts_publication() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let target = ChunkPos::new(0, 0);
        let late = ChunkPos::new(2, 0);

        for dx in -8..=8 {
            for dz in -8..=8 {
                let p = ChunkPos::new(target.x + dx, target.z + dz);
                if p != late {
                    publish_empty(&cache, p);
                }
            }
        }
        let late_entry = cache.entry(late);
        late_entry.lock.lock().status = EntryStatus::Running(ChunkStatus::StructureStarts);

        let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                tx.send(driver.ensure(target, ChunkStatus::StructureReferences))
                    .unwrap();
            });
            std::thread::sleep(std::time::Duration::from_millis(20));
            let shell = Arc::new(GenShell {
                pos: late,
                starts: starts(vec![(
                    "test:late",
                    valid_start("test:late", late, BoundingBox::new(2, 0, 2, 4, 4, 4)),
                )]),
            });
            let mut st = late_entry.lock.lock();
            assert!(matches!(st.status, EntryStatus::Running(ChunkStatus::StructureStarts)));
            assert!(late_entry.shell.set(shell).is_ok());
            st.status = EntryStatus::Done(ChunkStatus::StructureStarts);
            late_entry.complete(ChunkStatus::StructureStarts);
            late_entry.cond.notify_all();
            drop(st);
            rx.recv_timeout(std::time::Duration::from_secs(60))
                .expect("references step timed out waiting for the published shell")
                .expect("references step failed");
            worker.join().unwrap();
        });

        let actual = cache
            .with_references(target, |refs| refs.clone())
            .expect("references published");
        assert!(actual.contains_key("test:late"));
        assert_eq!(actual, legacy_references(&cache, target));
    }

    /// The footprint of a 32×32 tile and its two-chunk terrain halo, striped
    /// across workers. Compare actual index misses with the former 17² loop.
    #[test]
    fn structure_start_dependency_dense_report() {
        let cache = Arc::new(GenCache::new(20260930, false));
        let width = 36;
        let workers = 4;
        let start = std::time::Instant::now();
        std::thread::scope(|scope| {
            for worker in 0..workers {
                let cache = cache.clone();
                scope.spawn(move || {
                    let mut driver = GenDriver::new(cache, "overworld", None, -64, 384);
                    for z in (-18 + worker..18).step_by(workers as usize) {
                        for x in -18..18 {
                            driver.ensure_complete(ChunkPos::new(x, z), ChunkStatus::StructureReferences).unwrap();
                        }
                    }
                });
            }
        });
        let actual = cache.start_index.lookups.load(Ordering::Relaxed);
        let previous = width * width * 289;
        eprintln!("structure ring: {actual}/{previous} source entry resolutions in {:?}", start.elapsed());
        assert_eq!(actual, (width + 16) * (width + 16));
        assert!(actual * 100 <= previous);
    }

    #[test]
    fn shared_driver_init_runs_once_across_concurrent_vanilla_workers() {
        let cache = Arc::new(GenCache::new(20260930, false));
        std::thread::scope(|scope| {
            for i in 0..16 {
                let cache = cache.clone();
                scope.spawn(move || {
                    // Mix `None` and freshly allocated `Arc::new(WorldgenData::vanilla())`
                    // to verify canonical keying shares one `SharedDriverInit`.
                    let data = if i % 2 == 0 {
                        None
                    } else {
                        Some(Arc::new(WorldgenData::vanilla()))
                    };
                    let _driver = GenDriver::new(cache, "overworld", data, -64, 384);
                });
            }
        });
        assert_eq!(
            cache.driver_init_builds(),
            1,
            "all 16 Vanilla workers must share a single SharedDriverInit build"
        );
    }
}
