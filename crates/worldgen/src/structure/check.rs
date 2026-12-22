//! `StructureCheck` (227
//! lines), plus the `ChunkGenerator.createStructures` driver
//! (`ChunkGenerator`) used by the `worldgen-diff`/test harness to
//! place structure starts for a seed and chunk rectangle.
//!
//! `StorageAccess` is the one part of `StructureCheck` that needs the level's
//! region storage; the worldgen crate has none, so `try_load_from_storage`
//! returns `None` (exactly like a chunk that has never been written) and the
//! result is decided by the placement restrictions plus `canCreateStructure`.
//! The in-memory caches (`loaded_chunks`, `feature_checks`) are the vanilla
//! ones: the chunk-status driver calls `on_structure_load` after the
//! STRUCTURE_STARTS status and `increment_reference` for STRUCTURE_REFERENCES.

use mc_data::math::ChunkPos;
use mc_random::WorldgenRandom;
use rustc_hash::FxHashMap;

use crate::biome_source::BiomeSource;
use crate::chunk::GenerationalMemo;
use crate::climate::Sampler;
use crate::random_state::RandomState;
use crate::feature::decoration::StructurePlacement;
use crate::structure::placement::StructurePlacement as WorldgenPlacement;
use crate::structure::registry::StructureRegistry;
use crate::structure::set::{StructureState, WeightedSelector};
use crate::structure::{
    generate_start, Decoration, GenerationContext, HeightAccessor, StructureRef, StructureStart,
};

/// `StructureCheckResult` (`StructureCheckResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureCheckResult {
    StartPresent,
    StartNotPresent,
    ChunkLoadNeeded,
}

/// `StructureCheck` (`StructureCheck`) without region storage: the
/// starts of the chunks this process has loaded (`loadedChunks`) and the `canCreateStructure` memo (`featureChecks`).
/// `tryLoadFromStorage` has no counterpart here: the caller answers from the chunk cache first.
///
/// Both maps are pure memos, so both are bounded by [`GenerationalMemo`] rather than kept for the driver's life (they grew
/// by one entry per chunk checked, forever). An evicted `featureChecks` answer is computed again by `canCreateStructure`
/// to the same value. An evicted `loadedChunks` entry is not lost: the next check finds the chunk's placement, asks for
/// the chunk to be loaded, and records its starts again from the seed and the chunk (or the chunk cache's starts).
#[derive(Default)]
pub struct StructureCheck {
    /// `loadedChunks`: chunk key → (structure id → reference count) for every valid start the
    /// chunk holds (`onStructureLoad`).
    loaded_chunks: GenerationalMemo<i64, FxHashMap<String, i32>>,
    /// `featureChecks`: structure id → chunk key → `canCreateStructure`.
    feature_checks: FxHashMap<String, GenerationalMemo<i64, bool>>,
}

impl StructureCheck {
    /// `StructureCheck.checkStart` (`StructureCheck`) for `structure_id` in `placement`
    /// at `pos`. `can_create` is `canCreateStructure`, run on a memo miss.
    pub fn check_start(
        &mut self,
        pos: ChunkPos,
        structure_id: &str,
        placement: &WorldgenPlacement,
        seed: i64,
        can_create: impl FnOnce() -> bool,
    ) -> StructureCheckResult {
        let pos_key = pack_chunk_pos(pos);
        if let Some(cached) = self.loaded_chunks.get(&pos_key) {
            return check_structure_info(cached, structure_id);
        }
        if !placement.apply_additional_chunk_restrictions(pos.x, pos.z, seed) {
            return StructureCheckResult::StartNotPresent;
        }
        let checks = if let Some(existing) = self.feature_checks.get_mut(structure_id) {
            existing
        } else {
            self.feature_checks
                .entry(structure_id.to_string())
                .or_default()
        };
        let is_feature_chunk = match checks.get(&pos_key) {
            Some(&known) => known,
            None => {
                let known = can_create();
                checks.insert(pos_key, known);
                known
            }
        };
        if is_feature_chunk {
            StructureCheckResult::ChunkLoadNeeded
        } else {
            StructureCheckResult::StartNotPresent
        }
    }

    /// The starts of `pos` once its chunk is loaded (`None` until then). Takes `&mut self`: an old-generation hit is
    /// promoted (see [`GenerationalMemo`]).
    pub fn loaded_starts(&mut self, pos: ChunkPos) -> Option<&FxHashMap<String, i32>> {
        self.loaded_chunks.get(&pack_chunk_pos(pos))
    }

    /// Chunks whose starts this check holds (memory report).
    pub fn loaded_count(&self) -> usize {
        self.loaded_chunks.len()
    }

    /// `StructureCheck.onStructureLoad` (`StructureCheck`): record the valid starts of
    /// `pos` as `(structure id, reference count)`.
    pub fn on_structure_load(&mut self, pos: ChunkPos, starts: &[(String, i32)]) {
        let counts: FxHashMap<String, i32> = starts.iter().cloned().collect();
        self.store_full_results(pack_chunk_pos(pos), counts);
    }

    /// `StructureCheck.storeFullResults` (`StructureCheck`).
    fn store_full_results(&mut self, pos_key: i64, starts: FxHashMap<String, i32>) {
        self.loaded_chunks.insert(pos_key, starts);
        for checks in self.feature_checks.values_mut() {
            checks.remove(&pos_key);
        }
    }
}

/// `StructureCheck.canCreateStructure` (`StructureCheck`): `findValidGenerationPoint`
/// for `structure_id` at `pos`, then the biome test at the start position. `sampler` is the
/// level's `RandomState.sampler()`, shared by every candidate (not rebuilt per call).
pub fn can_create_structure(
    registry: &StructureRegistry,
    generator: &dyn crate::structure::ChunkGeneratorAccess,
    rs: &mut RandomState,
    sampler: &Sampler,
    seed: i64,
    pos: ChunkPos,
    structure_id: &str,
) -> bool {
    let Some(entry) = registry.structure(structure_id) else {
        return false;
    };
    let height_accessor = HeightAccessor::new(generator.min_y(), generator.gen_depth());
    let ctx = GenerationContext {
        chunk_generator: generator,
        biome_source: generator.biome_source(),
        sampler,
        templates: &registry.templates,
        structures: registry,
        seed,
        chunk_pos: pos,
        height_accessor,
        valid_biome: &|b: u16| entry.settings.biomes.contains(&b),
    };
    let mut random = GenerationContext::make_random(seed, pos);
    entry
        .behavior
        .find_generation_point(&ctx, &mut random, rs)
        .is_some_and(|stub| ctx.is_valid_biome(stub.position))
}

/// `StructureCheck.checkStructureInfo` (`StructureCheck`) for a loaded chunk, with
/// `requireUnreferenced` false: a start the chunk holds is present.
fn check_structure_info(starts: &FxHashMap<String, i32>, structure_id: &str) -> StructureCheckResult {
    if starts.contains_key(structure_id) {
        StructureCheckResult::StartPresent
    } else {
        StructureCheckResult::StartNotPresent
    }
}

/// `ChunkPos.pack(x, z)` (`ChunkPos`): `x & 0xFFFFFFFF | (z & 0xFFFFFFFF) << 32`, x in the low word.
/// The fastutil hash of a reference set is taken over this value, so the layout is vanilla's, not `x << 32`.
fn pack_chunk_pos(pos: ChunkPos) -> i64 {
    (pos.x as u32 as i64) | ((pos.z as u32 as i64) << 32)
}

/// One generated start, as recorded by the `structure-starts` fixture.
#[derive(Clone, Debug)]
pub struct StartRecord {
    pub set_id: String,
    pub structure_id: String,
    pub chunk_pos: ChunkPos,
    pub pieces: usize,
    /// Piece boxes `[minX, minY, minZ, maxX, maxY, maxZ]` in piece-list order (the NBT `Children` order).
    pub piece_boxes: Vec<[i32; 6]>,
    pub bb: crate::structure::BoundingBox,
}

/// Result of [`create_structures_in`]: the starts plus, per set, the number of
/// chunks whose placement said "structure chunk" (the probe's `checks` map).
#[derive(Default)]
pub struct StartsResult {
    pub starts: Vec<StartRecord>,
    pub checks: Vec<(String, i32)>,
}

/// `ChunkGenerator.createStructures` (`ChunkGenerator`) for one
/// chunk: for every possible structure set, test the placement, then try the
/// set's structures in vanilla's weighted order until one produces a valid
/// start (`Structure.generate` with `references = 0`; a fresh start records
/// under `ChunkAccess.setStartForStructure`).
///
/// Returns, per set whose placement claimed this chunk, `(set index, the
/// structure id that produced a valid start)`. The start itself is stored on
/// `starts` (`ChunkAccess.setStartForStructure`).
#[allow(clippy::too_many_arguments)]
pub fn create_structure_starts(
    registry: &StructureRegistry,
    state: &StructureState,
    generator: &dyn crate::structure::ChunkGeneratorAccess,
    rs: &mut RandomState,
    sampler: &Sampler,
    seed: i64,
    height_accessor: HeightAccessor,
    chunk_pos: ChunkPos,
    starts: &mut crate::structure::GenStructureChunk,
) -> Vec<(usize, Option<String>)> {
    let biome_source: &BiomeSource = generator.biome_source();
    let mut claimed = Vec::new();
    for set_index in 0..state.possible_structure_sets.len() {
        // Ring positions are bounded lazily (`prepare_lazy_rings`) and materialized on
        // demand only when `chunk_pos` enters a stronghold's ±8-chunk search box.
        if !state.is_structure_chunk_at_with(biome_source, sampler, set_index, chunk_pos.x, chunk_pos.z) {
            continue;
        }
        let structures = &state.possible_structure_sets[set_index].set.structures;
        let mut selector = WeightedSelector::new(structures, seed, chunk_pos.x, chunk_pos.z);
        let mut started = None;
        while let Some(structure_index) = selector.next_candidate(structures) {
            let structure_id = structures[structure_index].structure.clone();
            let Some(entry) = registry.structure(&structure_id) else {
                continue;
            };
            let ctx = GenerationContext {
                chunk_generator: generator,
                biome_source,
                sampler,
                templates: &registry.templates,
                structures: registry,
                seed,
                chunk_pos,
                height_accessor,
                valid_biome: &|b: u16| entry.settings.biomes.contains(&b),
            };
            let structure_ref = StructureRef {
                id: entry.id.clone(),
                terrain_adaptation: entry.terrain_adaptation(),
            };
            let start = generate_start(
                &structure_ref,
                entry.behavior.as_ref(),
                seed,
                chunk_pos,
                0,
                &ctx,
                rs,
            );
            if start.is_valid() {
                starts.set_start(&structure_id, start);
                started = Some(structure_id);
                break;
            }
        }
        claimed.push((set_index, started));
    }
    claimed
}

/// `ChunkPos.unpack`, the inverse of [`pack_chunk_pos`].
fn unpack_chunk_pos(key: i64) -> ChunkPos {
    ChunkPos::new(key as i32, (key >> 32) as i32)
}

/// Iteration order of a fastutil `LongOpenHashSet` after `keys` are added in order (`StructureManager`,
/// `ChunkAccess.addReferenceForStructure`). Delegates to [`crate::long_object_map::long_open_hash_set_order`], which
/// is checked against the real fastutil 8.5.18 jar (`tests/fixtures/fastutil-long-set-order.txt`).
pub fn long_open_hash_set_order(keys: &[i64]) -> Vec<i64> {
    crate::long_object_map::long_open_hash_set_order(keys)
}

/// `ChunkGenerator.createReferences` (`ChunkGenerator`) for one target chunk: every valid start of the r8
/// source ring whose bounding box intersects the target chunk's 16×16 block area is recorded under
/// `structuresRefences` as `structure id -> packed source chunk keys`, each list in the `LongOpenHashSet` iteration
/// order (`long_open_hash_set_order`), the order `startsForStructure` walks.
pub fn fill_structure_references<'a>(
    target: ChunkPos,
    sources: impl IntoIterator<
        Item = (
            ChunkPos,
            &'a FxHashMap<String, std::sync::Arc<parking_lot::Mutex<StructureStart>>>,
        ),
    >,
) -> FxHashMap<String, Vec<i64>> {
    let target_x = target.x << 4;
    let target_z = target.z << 4;
    let mut refs: FxHashMap<String, Vec<i64>> = FxHashMap::default();
    for (source_pos, starts) in sources {
        for (structure_id, start) in starts {
            let start = start.lock();
            if !start.is_valid() {
                continue;
            }
            let bb = start.get_bounding_box();
            if bb.intersects_xz(target_x, target_z, target_x + 15, target_z + 15) {
                let list = refs.entry(structure_id.clone()).or_default();
                let key = pack_chunk_pos(source_pos);
                if !list.contains(&key) {
                    list.push(key);
                }
            }
        }
    }
    // `ChunkAccess.addReferenceForStructure` inserts into a `LongOpenHashSet`, and
    // `startsForStructure` iterates that set (`StructureManager`): the order is
    // fastutil's slot order, not ascending. Insertion order is the scan order above.
    for list in refs.values_mut() {
        *list = long_open_hash_set_order(list);
    }
    refs
}

/// `StructureManager.startsForStructure` for one decorated chunk: for every
/// registered structure (registry order = ascending id, the order vanilla's
/// `structuresByStep` preserves), the valid starts of the referenced source
/// chunks, grouped by decoration step. Structures with no references are kept
/// with an empty list — vanilla's per-structure `index` (the feature seed)
/// counts them (`ChunkGenerator` walks every structure of the
/// step and only then `startsForStructure`, which may come back empty).
///
/// `start_of(source chunk, structure id)` is the source chunk's
/// `ChunkAccess.getStartForStructure` (the live generator answers from its
/// `GenShell` cache, the harness from its per-chunk start map).
pub fn resolve_structure_placement(
    registry: &StructureRegistry,
    refs: &[(String, Vec<i64>)],
    start_of: impl Fn(ChunkPos, &str) -> Option<std::sync::Arc<parking_lot::Mutex<StructureStart>>>,
) -> StructurePlacement {
    // Fast path (`FG7`): ~90% of chunks carry zero structure references. Skipping the
    // 35-structure registry walk saves per-chunk String/Vec allocations with bit-exact
    // RNG parity because `decoration.rs` reseeds `random.set_feature_seed(...)` absolutely
    // for every structure and every feature.
    if refs.is_empty() {
        return StructurePlacement {
            steps: Vec::new(),
            generate: false,
        };
    }
    let reference_map: FxHashMap<&str, &Vec<i64>> =
        refs.iter().map(|(k, v)| (k.as_str(), v)).collect();
    let mut step_entries: Vec<(
        u8,
        Vec<(String, Vec<std::sync::Arc<parking_lot::Mutex<StructureStart>>>)>,
    )> = Vec::new();
    for entry in registry.structures() {
        let step = entry.settings.step as u8;
        let mut starts = Vec::new();
        if let Some(keys) = reference_map.get(entry.id.as_str()) {
            for key in keys.iter() {
                let source = unpack_chunk_pos(*key);
                if let Some(start) = start_of(source, &entry.id) {
                    if start.lock().is_valid() {
                        starts.push(start);
                    }
                }
            }
        }
        let index = match step_entries.iter().position(|(s, _)| *s == step) {
            Some(i) => i,
            None => {
                step_entries.push((step, Vec::new()));
                step_entries.len() - 1
            }
        };
        step_entries[index].1.push((entry.id.clone(), starts));
    }
    let mut by_step: Vec<(
        Decoration,
        Vec<(String, Vec<std::sync::Arc<parking_lot::Mutex<StructureStart>>>)>,
    )> = step_entries
        .into_iter()
        .map(|(step, list)| (Decoration::from_step_index(step), list))
        .collect();
    by_step.sort_by_key(|(d, _)| *d as u8);
    StructurePlacement {
        steps: by_step,
        generate: true,
    }
}

/// `ChunkGenerator.createStructures` (`ChunkGenerator`) for a
/// fresh world: for every chunk in the rectangle and every possible structure
/// set, test the placement, then try the set's structures in vanilla's
/// weighted order until one produces a valid start.
#[allow(clippy::too_many_arguments)]
pub fn create_structures_in(
    registry: &StructureRegistry,
    generator: &dyn crate::structure::ChunkGeneratorAccess,
    rs: &mut RandomState,
    seed: i64,
    rect: (i32, i32, i32, i32),
    height_accessor: HeightAccessor,
) -> StartsResult {
    let biome_source: &BiomeSource = generator.biome_source();
    let mut state = StructureState::create_for_normal(
        &registry.sets,
        &|id| registry.structure_biomes(id),
        biome_source,
        seed,
    );
    let sampler = Sampler::from_router(rs.router());
    state.ensure_structures_generated(biome_source, &sampler);

    let mut out = StartsResult::default();
    for entry in &state.possible_structure_sets {
        out.checks.push((entry.set.id.clone(), 0));
    }

    for cx in rect.0..=rect.2 {
        for cz in rect.1..=rect.3 {
            let chunk_pos = ChunkPos::new(cx, cz);
            let mut starts = crate::structure::GenStructureChunk::default();
            let claimed = create_structure_starts(
                registry,
                &mut state,
                generator,
                rs,
                &sampler,
                seed,
                height_accessor,
                chunk_pos,
                &mut starts,
            );
            for (set_index, started) in claimed {
                out.checks[set_index].1 += 1;
                let Some(structure_id) = started else { continue };
                let start = starts
                    .get_start(&structure_id)
                    .expect("just stored")
                    .lock();
                out.starts.push(StartRecord {
                    set_id: state.possible_structure_sets[set_index].set.id.clone(),
                    structure_id,
                    chunk_pos,
                    pieces: start.piece_container.pieces().len(),
                    piece_boxes: start
                        .piece_container
                        .pieces()
                        .iter()
                        .map(|p| {
                            let b = p.state().bounding_box;
                            [b.min_x, b.min_y, b.min_z, b.max_x, b.max_y, b.max_z]
                        })
                        .collect(),
                    bb: start.get_bounding_box(),
                });
            }
        }
    }
    out
}

/// Shorthand for a placeholder `WorldgenRandom` at `(seed, chunk)`, kept for
/// callers that need vanilla's `GenerationContext.makeRandom`.
pub fn generation_random(seed: i64, chunk_pos: ChunkPos) -> WorldgenRandom {
    GenerationContext::make_random(seed, chunk_pos)
}
