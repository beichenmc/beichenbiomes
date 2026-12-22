//! `ChunkGenerator.applyBiomeDecoration` (`ChunkGenerator`) —
//! the per-chunk decoration loop that walks `GenerationStep.Decoration` and,
//! for every step, the structure starts of that step followed by the
//! biome-union feature list from `FeatureSorter`.

use mc_data::math::{BlockPos, ChunkPos};

use crate::biome_source::BiomeSource;
use crate::climate::Sampler;
use crate::feature::FeatureRng;
use crate::feature::region::{FeatureRegion, OuterReads, RegionChunks};
use crate::feature::registry::DECORATION_STEPS;
use crate::feature::WorldgenContext;
use crate::structure::world::ChunkGeneratorAccess;
use crate::structure::{BoundingBox, Decoration, StructureStart};

/// Structure starts to place during one decoration pass, pre-resolved by the
/// caller: `StructureManager.startsForStructure(sectionPos, structure)` for
/// every structure of the chunk's step, grouped per `GenerationStep.Decoration`
/// and within a step per structure (registry order), the reference chunk keys in `LongOpenHashSet` iteration order
/// (`fillStartsForStructure` order, `structure::check::long_open_hash_set_order`).
#[derive(Default)]
pub struct StructurePlacement {
    /// Ascending decoration step → `(structure id, its starts)`.
    pub steps: Vec<(
        Decoration,
        Vec<(String, Vec<std::sync::Arc<parking_lot::Mutex<StructureStart>>>)>,
    )>,
    /// `StructureManager.shouldGenerateStructures()`
    /// (`WorldOptions.generateStructures`).
    pub generate: bool,
}

impl StructurePlacement {
    /// The structures to place at `step` (`structuresByStep.getOrDefault(step,
    /// emptyList)`).
    pub fn starts_at(
        &self,
        step: usize,
    ) -> &[(String, Vec<std::sync::Arc<parking_lot::Mutex<StructureStart>>>)] {
        self.steps
            .iter()
            .find(|(d, _)| *d as usize == step)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[])
    }
}

/// `ChunkGenerator.applyBiomeDecoration(level, chunk, structureManager)`
/// (`ChunkGenerator`) without the structure half (structures are
/// placed by the staged variant below; vanilla's structure pass runs before
/// the features of each step and consumes the same absolute seeds, so feature
/// seeds are unaffected — `ChunkGenerator`).
///
/// Returns the first out-of-region access of the pass as an error instead of
/// panicking (vanilla throws a `ReportedException` out of the whole pass):
/// a live server logs it and keeps the partially decorated chunk, the
/// acceptance harness reports it as a decoration error. See
/// [`crate::feature::region::DecorationError`].
pub fn apply_biome_decoration(
    chunks: &mut dyn RegionChunks,
    center: (i32, i32),
    preset: &str,
    worldgen: WorldgenContext,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    registry: &crate::feature::registry::FeatureRegistry,
    data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
) -> Result<(), crate::feature::region::DecorationError> {
    apply_biome_decoration_staged(
        chunks,
        center,
        preset,
        worldgen,
        biome_source,
        sampler,
        registry,
        None,
        None,
        None,
        None,
        data,
        None,
    )
}

/// `ChunkGenerator.applyBiomeDecoration` with the structure half: for every
/// `GenerationStep.Decoration` index, place the step's structure starts
/// (`structureManager.startsForStructure` → `StructureStart.placeInChunk`,
/// `ChunkGenerator`) before the step's features.
///
/// `decorated_before` is the light model of the pass (see
/// [`crate::feature::region::FeatureRegion::set_decorated_before`]): the 3×3 chunks whose decoration
/// finished before this one started. `None` models no light term (every column answers lit).
#[allow(clippy::too_many_arguments)]
pub fn apply_biome_decoration_staged(
    chunks: &mut dyn RegionChunks,
    center: (i32, i32),
    preset: &str,
    worldgen: WorldgenContext,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    registry: &crate::feature::registry::FeatureRegistry,
    structures: Option<&StructurePlacement>,
    generator: Option<&dyn ChunkGeneratorAccess>,
    outer: Option<&dyn OuterReads>,
    shape_updater: Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>>,
    data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
    decorated_before: Option<u16>,
) -> Result<(), crate::feature::region::DecorationError> {
    apply_biome_decoration_staged_with_turbo(
        chunks,
        center,
        preset,
        worldgen,
        biome_source,
        sampler,
        registry,
        structures,
        generator,
        outer,
        shape_updater,
        data,
        decorated_before,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_biome_decoration_staged_with_turbo(
    chunks: &mut dyn RegionChunks,
    center: (i32, i32),
    preset: &str,
    worldgen: WorldgenContext,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    registry: &crate::feature::registry::FeatureRegistry,
    structures: Option<&StructurePlacement>,
    generator: Option<&dyn ChunkGeneratorAccess>,
    outer: Option<&dyn OuterReads>,
    shape_updater: Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>>,
    data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
    decorated_before: Option<u16>,
    turbo_mode: bool,
) -> Result<(), crate::feature::region::DecorationError> {
    let step_data = registry.step_features(preset);
    // The decorated chunk's level height accessor: `getWritableArea` and the
    // origin take the *level* range (`ChunkAccess.getHeightAccessorForGeneration`
    // returns the chunk itself, `ChunkAccess`; the level's
    // min_y/height is its `DimensionType`), which is taller than the noise
    // settings band in the nether/end.
    let (level_min_y, level_height) = {
        let center_chunk = chunks.chunk(center.0, center.1);
        (center_chunk.sections.min_y, center_chunk.sections.height)
    };

    // `SectionPos.of(centerPos, level.getMinSectionY()).origin()` — the origin
    // at the bottom of the chunk (`ChunkGenerator`).
    let origin = BlockPos::new(center.0 << 4, level_min_y, center.1 << 4);
    // `WorldgenRandom(new XoroshiroRandomSource(RandomSupport.generateUniqueSeed()))`
    // (`ChunkGenerator`) — `setDecorationSeed` reseeds it from the
    // world seed, so the unique-seed draw is unobservable.
    let mut random = FeatureRng::new(mc_random::WorldgenRandom::new(
        mc_random::RandomSource::xoroshiro(0),
    ));
    let decoration_seed = random.set_decoration_seed(worldgen.seed, origin.x, origin.z);

    // `possibleBiomes` is the union of the 3×3 chunks' biome palettes,
    // retained by the biome source's possible biomes (`ChunkGenerator`).
    // Uses the precomputed per-chunk `[u64; 4]` biome bitmask (9 bit-ORs instead of 13,824 iters).
    let mut biome_mask = [0u64; 4];
    let mut biome_overflow: Vec<u16> = Vec::new();
    let (center_biome_mask, center_biome_overflow_nonempty) = {
        let c = chunks.chunk(center.0, center.1);
        let (m, ov) = c.sections.present_biomes_mask();
        (*m, !ov.is_empty())
    };
    let mut near_rim_biomes: Option<([u64; 4], bool)> = None;
    for dz in -1..=1 {
        for dx in -1..=1 {
            let (cx, cz) = (center.0 + dx, center.1 + dz);
            let chunk = chunks.chunk(cx, cz);
            let (mask, overflow) = chunk.sections.present_biomes_mask();
            for wi in 0..4 {
                biome_mask[wi] |= mask[wi];
            }
            for &biome in overflow {
                if !biome_overflow.contains(&biome) {
                    biome_overflow.push(biome);
                }
            }
        }
    }
    let vanilla_source = data
        .as_deref()
        .is_none_or(|d| matches!(d, crate::worldgen_data::WorldgenData::Vanilla));
    let mut possible_biomes: Vec<u16> = Vec::with_capacity(8);
    if vanilla_source {
        if let Some(src_mask) = registry.preset_possible_mask(preset) {
            for (wi, words) in biome_mask.iter_mut().enumerate() {
                let allow = src_mask.get(wi).copied().unwrap_or(0);
                let mut m = *words & allow;
                *words = m;
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    m &= m - 1;
                    possible_biomes.push(((wi << 6) | bit) as u16);
                }
            }
            for &b in &biome_overflow {
                let bi = b as usize;
                if src_mask.get(bi >> 6).is_some_and(|w| (*w & (1u64 << (bi & 63))) != 0) {
                    possible_biomes.push(b);
                }
            }
        } else {
            let source_possible = crate::feature::registry::possible_biomes(biome_source);
            for (wi, &words) in biome_mask.iter().enumerate() {
                let mut m = words;
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let b = ((wi << 6) | bit) as u16;
                    if source_possible.contains(&b) {
                        possible_biomes.push(b);
                    }
                }
            }
            for &b in &biome_overflow {
                if source_possible.contains(&b) {
                    possible_biomes.push(b);
                }
            }
        }
    } else {
        let source_possible = crate::feature::registry::possible_biomes(biome_source);
        for (wi, &words) in biome_mask.iter().enumerate() {
            let mut m = words;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let b = ((wi << 6) | bit) as u16;
                if source_possible.contains(&b) {
                    possible_biomes.push(b);
                }
            }
        }
        for &b in &biome_overflow {
            if source_possible.contains(&b) {
                possible_biomes.push(b);
            }
        }
    }

    let trace_on = crate::feature::trace::enabled();
    // Precompute the 1-quart Voronoi rim around `center` lazily only if needed.
    // Every `Biome` test at `x ∈ [cx*16..cx*16+15], z ∈ [cz*16..cz*16+15]` can
    // only sample quarts in `qx ∈ [cx*4-1..cx*4+4], qz ∈ [cz*4-1..cz*4+4]`.
    if !trace_on && !center_biome_overflow_nonempty && biome_overflow.is_empty() {
        let mut rim_needed = false;
        for wi in 0..4 {
            if (biome_mask[wi] & !center_biome_mask[wi]) != 0 {
                rim_needed = true;
                break;
            }
        }
        if rim_needed {
            let mut near_mask = center_biome_mask;
            let mut near_overflow = false;
            let mut add_biome = |b: u16| {
                if b < 256 {
                    near_mask[(b >> 6) as usize] |= 1u64 << (b & 63);
                } else {
                    near_overflow = true;
                }
            };
            // 4 cardinal neighbors (1-quart strips) + 4 diagonal corners (1 quart each)
            let rim_specs: [(i32, i32, std::ops::Range<usize>, std::ops::Range<usize>); 8] = [
                (-1, 0, 3..4, 0..4),
                (1, 0, 0..1, 0..4),
                (0, -1, 0..4, 3..4),
                (0, 1, 0..4, 0..1),
                (-1, -1, 3..4, 3..4),
                (1, -1, 0..1, 3..4),
                (-1, 1, 3..4, 0..1),
                (1, 1, 0..1, 0..1),
            ];
            for (dx, dz, xr, zr) in rim_specs {
                let nb = chunks.chunk(center.0 + dx, center.1 + dz);
                let nsec = nb.sections.section_count();
                for si in 0..nsec {
                    let ub = nb.sections.uniform_section_biome(si);
                    if ub != u16::MAX {
                        add_biome(ub);
                    } else {
                        for qy in 0..4 {
                            for qz in zr.clone() {
                                for qx in xr.clone() {
                                    add_biome(nb.sections.biome_at(si, qx, qy, qz));
                                }
                            }
                        }
                    }
                }
            }
            near_rim_biomes = Some((near_mask, near_overflow));
        } else {
            near_rim_biomes = Some((center_biome_mask, false));
        }
    }

    // Precompute per-section-Y biome unions across the 3×3 chunks whenever there are
    // multiple biomes in the 3×3 and no overflow biome IDs (>= 256). Lets `PlacementModifier::Biome`
    // accept or reject positions in 2 instructions by Y section without Voronoi zoom hashing.
    let sec_count = (level_height >> 4).max(0) as usize;
    let mut y_sec_biomes = [[0u64; 4]; 32];
    let has_y_sec_biomes = if !biome_overflow.is_empty() || sec_count == 0 || sec_count > 32 {
        false
    } else {
        let mut distinct_biomes = 0u32;
        for w in biome_mask {
            distinct_biomes += w.count_ones();
        }
        if distinct_biomes > 1 {
            for dz in -1..=1 {
                for dx in -1..=1 {
                    let nb = chunks.chunk(center.0 + dx, center.1 + dz);
                    for si in 0..sec_count {
                        let ub = nb.sections.uniform_section_biome(si);
                        if ub != u16::MAX {
                            y_sec_biomes[si][(ub >> 6) as usize] |= 1u64 << (ub & 63);
                        } else {
                            for qy in 0..4 {
                                for qz in 0..4 {
                                    for qx in 0..4 {
                                        let b = nb.sections.biome_at(si, qx, qy, qz);
                                        if b < 256 {
                                            y_sec_biomes[si][(b >> 6) as usize] |= 1u64 << (b & 63);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            true
        } else {
            false
        }
    };

    let mut region =
        FeatureRegion::new_with_outer(chunks, center, worldgen.clone(), biome_source, sampler, outer, data);
    region.set_shape_updater(shape_updater);
    region.set_decorated_before(decorated_before);
    region.set_turbo_mode(turbo_mode);

    // `ChunkGenerator.getWritableArea(chunk)` (`ChunkGenerator`):
    // the decorated chunk's column, `heightAccessor.getMinY() + 1 ..
    // heightAccessor.getMaxY()` — the level's band (nether/end 1..=255).
    let writable_area = BoundingBox::new(
        origin.x,
        level_min_y + 1,
        origin.z,
        origin.x + 15,
        level_min_y + level_height - 1,
        origin.z + 15,
    );
    let center_pos = ChunkPos::new(center.0, center.1);

    // `int generationSteps = Math.max(GenerationStep.Decoration.values().length, featureStepCount)`
    // (`ChunkGenerator`).
    let generation_steps = DECORATION_STEPS.max(step_data.len());

    crate::feature::trace::begin_chunk(
        center.0,
        center.1,
        decoration_seed,
        step_data.len(),
    );

    for step_index in 0..generation_steps {
        // Structures of this step (`ChunkGenerator`): one
        // feature seed per *structure* (the `index` counter), every start of
        // that structure placed with it.
        if let (Some(placement), Some(generator)) = (structures, generator) {
            if placement.generate {
                for (index, (id, starts)) in placement.starts_at(step_index).iter().enumerate() {
                    // `random.setFeatureSeed(decorationSeed, index, stepIndex)`.
                    random.set_feature_seed(decoration_seed, index as i32, step_index as i32);
                    for start in starts {
                        crate::feature::trace::begin_structure(id);
                        start.lock().place_in_chunk(
                            &mut region,
                            generator,
                            random.worldgen_random_mut(),
                            &writable_area,
                            center_pos,
                        );
                        crate::feature::trace::end_structure();
                    }
                }
            }
        }

        if step_index >= step_data.len() {
            continue;
        }
        // `possibleFeaturesThisStep` (`ChunkGenerator`).
        let step = &step_data[step_index];
        let mut feat_mask = [0u64; 4];
        let need_words = step.features.len().div_ceil(64);
        let mut feat_overflow: Vec<u64> = if need_words > feat_mask.len() {
            vec![0u64; need_words]
        } else {
            Vec::new()
        };
        let mask_slice: &mut [u64] = if feat_overflow.is_empty() {
            &mut feat_mask[..need_words]
        } else {
            &mut feat_overflow
        };
        for &biome in &possible_biomes {
            if let Some(positions) = step.biome_positions.get(biome as usize) {
                for &pos in positions {
                    let p = pos as usize;
                    mask_slice[p >> 6] |= 1u64 << (p & 63);
                }
            }
        }
        for (wi, &word) in mask_slice.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let position = ((wi << 6) | bit) as u32;
                // Vanilla's `ReportedException` unwinds out of the whole pass the
                // moment a feature leaves the region; the port stops at the next
                // feature boundary and reports the recorded error
                // (`RegionChunks`/`FeatureRegion::record_out_of_region`).
                if region.has_error() {
                    crate::feature::trace::end_chunk(random.count());
                    return Err(region.error().expect("has_error"));
                }
                // `random.setFeatureSeed(decorationSeed, globalIndexOfFeature, stepIndex)`
                // (`ChunkGenerator`).
                random.set_feature_seed(decoration_seed, position as i32, step_index as i32);
                let feature_index = step.features[position as usize];
                let feature = registry.placed(feature_index);
                let all_3x3_biomes_match = possible_biomes
                    .iter()
                    .all(|&b| registry.biome_has_feature(b, feature_index));
                let mut y_sec_possible = u32::MAX;
                let mut y_sec_all_match = 0u32;
                let mut y_sec_count = 0u8;
                if !all_3x3_biomes_match {
                    if !trace_on
                        && let Some((min_dx, max_dx, min_dz, max_dz)) =
                            feature.biome_gated_xz_bounds()
                    {
                        if min_dx >= 0
                            && max_dx <= 15
                            && min_dz >= 0
                            && max_dz <= 15
                            && let Some((near_mask, false)) = near_rim_biomes
                        {
                            let mut any_near = false;
                            for (wi, &word) in near_mask.iter().enumerate() {
                                let mut bm = word;
                                while bm != 0 {
                                    let bbit = bm.trailing_zeros() as usize;
                                    bm &= bm - 1;
                                    let b = ((wi << 6) | bbit) as u16;
                                    if registry.biome_has_feature(b, feature_index) {
                                        any_near = true;
                                        break;
                                    }
                                }
                                if any_near {
                                    break;
                                }
                            }
                            if !any_near {
                                continue;
                            }
                        } else if min_dx >= -13 && max_dx <= 28 && min_dz >= -13 && max_dz <= 28 {
                            // General bounded XZ offset inside the 3×3 (e.g. `pointed_dripstone` `[-10..25]`):
                            // check whether any Voronoi quart in the exact reachable XZ footprint has a matching biome.
                            let qx_lo = (origin.x + min_dx - 2) >> 2;
                            let qx_hi = ((origin.x + max_dx - 2) >> 2) + 1;
                            let qz_lo = (origin.z + min_dz - 2) >> 2;
                            let qz_hi = ((origin.z + max_dz - 2) >> 2) + 1;
                            if !region.any_quart_in_xz_matches_feature(
                                qx_lo,
                                qx_hi,
                                qz_lo,
                                qz_hi,
                                registry,
                                feature_index,
                            ) {
                                continue;
                            }
                        }
                    }
                    if has_y_sec_biomes {
                        // Compute exact per-section-Y matching bitmasks in O(sec_count * distinct_biomes_in_sec).
                        let mut match_biomes = [0u64; 4];
                        for &b in &possible_biomes {
                            if b < 256 && registry.biome_has_feature(b, feature_index) {
                                match_biomes[(b >> 6) as usize] |= 1u64 << (b & 63);
                            }
                        }
                        let mut poss = 0u32;
                        let mut allm = 0u32;
                        for (si, sb) in y_sec_biomes[..sec_count].iter().enumerate() {
                            let mut any = false;
                            let mut all = true;
                            for wi in 0..4 {
                                let present = sb[wi];
                                if present != 0 {
                                    let hit = present & match_biomes[wi];
                                    if hit != 0 {
                                        any = true;
                                    }
                                    if hit != present {
                                        all = false;
                                    }
                                }
                            }
                            if any {
                                poss |= 1u32 << si;
                            }
                            if all {
                                allm |= 1u32 << si;
                            }
                        }
                        if poss == 0 && !trace_on && feature.biome_gated_xz_bounds().is_some_and(|(a, b, c, d)| a >= -13 && b <= 28 && c >= -13 && d <= 28) {
                            continue;
                        }
                        y_sec_possible = poss;
                        y_sec_all_match = allm;
                        y_sec_count = sec_count as u8;
                    }
                }
                let id = registry.placed_id(feature_index);
                region.set_current_feature(Some(id));
                crate::feature::trace::begin_feature(
                    step_index as i32,
                    position,
                    id,
                    random.count(),
                );
                let placed = feature.place_with_biome_masks(
                    &mut region,
                    &worldgen,
                    registry,
                    &mut random,
                    origin,
                    all_3x3_biomes_match,
                    center,
                    y_sec_possible,
                    y_sec_all_match,
                    level_min_y,
                    y_sec_count,
                );
                region.set_current_feature(None);
                crate::feature::trace::end_feature(
                    step_index as i32,
                    position,
                    placed,
                    random.count(),
                );
            }
        }
    }
    crate::feature::trace::end_chunk(random.count());
    if let Some(err) = region.error() {
        return Err(err);
    }
    Ok(())
}
