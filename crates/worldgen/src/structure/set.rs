//! `StructureSet` (`StructureSet`) and the structure-placement state
//! `ChunkGeneratorStructureState` (`ChunkGeneratorStructureState`, 217
//! lines), including stronghold ring positions, plus the
//! `BiomeSource.findBiomeHorizontal` search the rings use
//! (`BiomeSource`).

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, WorldgenRandom};
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::biome_source::BiomeSource;
use crate::climate::{Sampler, TargetPoint};
use crate::structure::placement::{ConcentricRingsStructurePlacement, StructurePlacement};
use crate::mth;

/// `StructureSet.StructureSelectionEntry` (`StructureSet`).
#[derive(Clone, Debug)]
pub struct StructureSelectionEntry {
    /// The referenced structure id.
    pub structure: String,
    pub weight: i32,
}

/// `StructureSet` (`StructureSet`).
#[derive(Clone, Debug)]
pub struct StructureSet {
    pub id: String,
    pub structures: Vec<StructureSelectionEntry>,
    pub placement: StructurePlacement,
}

impl StructureSet {
    /// `StructureSet.DIRECT_CODEC` (`StructureSet`).
    pub fn from_json(id: &str, v: &Value) -> Result<Self, String> {
        let structures = v
            .get("structures")
            .and_then(Value::as_array)
            .ok_or("structure_set without `structures`")?
            .iter()
            .map(|entry| {
                Ok(StructureSelectionEntry {
                    structure: entry
                        .get("structure")
                        .and_then(Value::as_str)
                        .ok_or("structure entry without `structure`")?
                        .to_string(),
                    weight: entry.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let placement = StructurePlacement::from_json(
            v.get("placement").ok_or("structure_set without `placement`")?,
        )?;
        Ok(Self {
            id: id.to_string(),
            structures,
            placement,
        })
    }
}

/// Ring positions per concentric-rings structure set
/// (`ChunkGeneratorStructureState.ringPositions`).
#[derive(Default, Debug)]
pub struct RingPositions {
    by_set: FxHashMap<String, Vec<ChunkPos>>,
}

impl RingPositions {
    pub fn contains(&self, set_id: &str, x: i32, z: i32) -> bool {
        self.by_set
            .get(set_id)
            .is_some_and(|positions| positions.contains(&ChunkPos::new(x, z)))
    }

    pub fn get(&self, set_id: &str) -> Option<&[ChunkPos]> {
        self.by_set.get(set_id).map(Vec::as_slice)
    }

    pub fn insert(&mut self, set_id: String, positions: Vec<ChunkPos>) {
        self.by_set.insert(set_id, positions);
    }
}

/// One possible structure set: the parsed set plus a stable placement index
/// (`ChunkGeneratorStructureState.possibleStructureSets`).
#[derive(Clone, Debug)]
pub struct StructureStateEntry {
    pub set: StructureSet,
}

/// Lazy concentric-ring descriptor: stores the exact conservative `[min_cx..=max_cx, min_cz..=max_cz]`
/// chunk bounding boxes derived solely from the ring RNG (~2 µs, zero biome sampling) and defers the
/// full 415k-point biome search into `positions` until a queried chunk actually enters one of the boxes
/// (or an explicit `/locate` / Eye of Ender caller requests all ring positions).
pub struct LazyRingSet {
    placement: ConcentricRingsStructurePlacement,
    /// Exact conservative chunk bounds `(min_cx, max_cx, min_cz, max_cz)` for each ring candidate.
    boxes: Vec<(i32, i32, i32, i32)>,
    /// Minimum possible Chebyshev chunk coordinate (`min(max(|cx|, |cz|))`) across all boxes.
    min_chebyshev: i32,
    positions: std::sync::OnceLock<Vec<ChunkPos>>,
}

impl LazyRingSet {
    fn new(placement: ConcentricRingsStructurePlacement, concentric_rings_seed: i64) -> Self {
        let count = placement.count.max(0);
        let distance = placement.distance;
        let mut spread = placement.spread;
        let mut random = RandomSource::create(0);
        random.set_seed(concentric_rings_seed);
        let mut angle = random.next_double() * std::f64::consts::PI * 2.0;
        let mut position_in_circle = 0;
        let mut circle = 0;
        let mut boxes = Vec::with_capacity(count as usize);
        let mut min_chebyshev = i32::MAX;
        // `find_biome_horizontal` scans `center_quart ± 28`, where `center_quart = initial * 4 + 2`.
        // Converting `(quart << 2) >> 4 = quart >> 2` gives exact chunk bounds `[initial - 7 ..= initial + 7]`.
        // Use ±8 for extra safety margin.
        const BOX_HALF: i32 = 8;
        let mut i = 0;
        while i < count {
            let dist = 4.0 * distance as f64
                + (distance as f64) * (circle as f64) * 6.0
                + (random.next_double() - 0.5) * (distance as f64 * 2.5);
            let initial_x = mth::floor(libm::cos(angle) * dist + 0.5);
            let initial_z = mth::floor(libm::sin(angle) * dist + 0.5);
            let _ = random.fork();
            let min_cx = initial_x - BOX_HALF;
            let max_cx = initial_x + BOX_HALF;
            let min_cz = initial_z - BOX_HALF;
            let max_cz = initial_z + BOX_HALF;
            let closest_x = if 0 < min_cx { min_cx } else if 0 > max_cx { -max_cx } else { 0 };
            let closest_z = if 0 < min_cz { min_cz } else if 0 > max_cz { -max_cz } else { 0 };
            min_chebyshev = min_chebyshev.min(closest_x.max(closest_z));
            boxes.push((min_cx, max_cx, min_cz, max_cz));
            angle += std::f64::consts::PI * 2.0 / spread as f64;
            position_in_circle += 1;
            if position_in_circle == spread {
                circle += 1;
                position_in_circle = 0;
                spread += 2 * spread / (circle + 1);
                spread = spread.min(count - i);
                angle += random.next_double() * std::f64::consts::PI * 2.0;
            }
            i += 1;
        }
        Self {
            placement,
            boxes,
            min_chebyshev,
            positions: std::sync::OnceLock::new(),
        }
    }

    #[inline]
    fn could_contain_chunk(&self, cx: i32, cz: i32) -> bool {
        if self.boxes.is_empty() {
            return false;
        }
        if cx.abs().max(cz.abs()) < self.min_chebyshev {
            return false;
        }
        self.boxes
            .iter()
            .any(|&(x0, x1, z0, z1)| cx >= x0 && cx <= x1 && cz >= z0 && cz <= z1)
    }

    #[inline]
    fn could_intersect_rect(&self, min_x: i32, max_x: i32, min_z: i32, max_z: i32) -> bool {
        if self.boxes.is_empty() {
            return false;
        }
        self.boxes
            .iter()
            .any(|&(x0, x1, z0, z1)| x1 >= min_x && x0 <= max_x && z1 >= min_z && z0 <= max_z)
    }

    fn get_or_compute(
        &self,
        set_id: &str,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        concentric_rings_seed: i64,
    ) -> &[ChunkPos] {
        self.positions
            .get_or_init(|| {
                let fresh = biome_source.clone_fresh_cursor();
                generate_ring_positions(
                    set_id,
                    &self.placement,
                    &fresh,
                    sampler,
                    concentric_rings_seed,
                )
            })
            .as_slice()
    }
}

/// `ChunkGeneratorStructureState` (`ChunkGeneratorStructureState`).
pub struct StructureState {
    pub level_seed: i64,
    pub concentric_rings_seed: i64,
    /// Filtered by `hasBiomesForStructureSet`, in registry order
    /// (`ChunkGeneratorStructureState`).
    pub possible_structure_sets: Vec<StructureStateEntry>,
    /// `placementsForStructure` (`ChunkGeneratorStructureState`).
    pub placements_for_structure: FxHashMap<String, Vec<StructurePlacement>>,
    /// Resolved `biomes` holder set per structure id (the registry owns the
    /// JSON; this state only needs the id sets).
    pub structure_biomes: FxHashMap<String, Vec<u16>>,
    pub ring_positions: RingPositions,
    pub(crate) lazy_rings: FxHashMap<String, LazyRingSet>,
    pub has_generated_positions: bool,
}

impl StructureState {
    /// `ChunkGeneratorStructureState.createForNormal`
    /// (`ChunkGeneratorStructureState`).
    ///
    /// `sets` are the parsed `worldgen/structure_set/*.json` entries in
    /// registry (file) order; `structures` resolves a structure id to its
    /// biome id set.
    pub fn create_for_normal(
        sets: &[StructureSet],
        structure_biomes: &dyn Fn(&str) -> Option<Vec<u16>>,
        biome_source: &BiomeSource,
        level_seed: i64,
    ) -> Self {
        Self::create_for_normal_with(None, sets, structure_biomes, biome_source, level_seed)
    }

    /// [`Self::create_for_normal`] under the runtime worldgen data (W11):
    /// `TheEndBiomeSource`'s biome ids resolve through the overlay.
    pub fn create_for_normal_with(
        data: Option<&crate::worldgen_data::WorldgenData>,
        sets: &[StructureSet],
        structure_biomes: &dyn Fn(&str) -> Option<Vec<u16>>,
        biome_source: &BiomeSource,
        level_seed: i64,
    ) -> Self {
        let possible_biomes = match data {
            Some(d) => possible_biomes_with(d, biome_source),
            None => possible_biomes(biome_source),
        };
        let mut biome_map: FxHashMap<String, Vec<u16>> = FxHashMap::default();
        for set in sets {
            for entry in &set.structures {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    biome_map.entry(entry.structure.clone())
                {
                    if let Some(biomes) = structure_biomes(&entry.structure) {
                        slot.insert(biomes);
                    }
                }
            }
        }
        let possible_structure_sets = sets
            .iter()
            .filter(|set| {
                has_biomes_for_structure_set(set, structure_biomes, &possible_biomes)
            })
            .cloned()
            .map(|set| StructureStateEntry { set })
            .collect();
        Self {
            level_seed,
            concentric_rings_seed: level_seed,
            possible_structure_sets,
            placements_for_structure: FxHashMap::default(),
            structure_biomes: biome_map,
            ring_positions: RingPositions::default(),
            lazy_rings: FxHashMap::default(),
            has_generated_positions: false,
        }
    }

    /// Populate `placements_for_structure` and conservative per-stronghold bounding boxes
    /// without running the 415k-point biome search. Queries outside every box return `false`
    /// in O(1); any query inside a box (or [`Self::ensure_all_rings`]) materializes the exact
    /// vanilla ring positions via `OnceLock` with a fresh RTree cursor.
    pub fn prepare_lazy_rings(&mut self, biome_source: &BiomeSource) {
        if self.has_generated_positions || !self.lazy_rings.is_empty() {
            return;
        }
        let possible = possible_biomes(biome_source);
        for entry in &self.possible_structure_sets {
            let set = &entry.set;
            let mut has_any_placeable_structures = false;
            for selection in &set.structures {
                let hit = self
                    .structure_biomes
                    .get(&selection.structure)
                    .is_some_and(|biomes| biomes.iter().any(|b| possible.contains(b)));
                if hit {
                    self.placements_for_structure
                        .entry(selection.structure.clone())
                        .or_default()
                        .push(set.placement.clone());
                    has_any_placeable_structures = true;
                }
            }
            if has_any_placeable_structures {
                if let StructurePlacement::ConcentricRings(rings_placement) = &set.placement {
                    self.lazy_rings.insert(
                        set.id.clone(),
                        LazyRingSet::new(rings_placement.clone(), self.concentric_rings_seed),
                    );
                }
            }
        }
    }

    /// Force-materialize all lazy concentric-ring sets (used by `/locate`, Eye of Ender,
    /// and live-server startup so `ring_positions_for` is always populated).
    pub fn ensure_all_rings(&self, biome_source: &BiomeSource, sampler: &Sampler) {
        for (set_id, lazy) in &self.lazy_rings {
            let _ = lazy.get_or_compute(set_id, biome_source, sampler, self.concentric_rings_seed);
        }
    }

    /// `ChunkGeneratorStructureState.ensureStructuresGenerated`
    /// (`ChunkGeneratorStructureState`).
    pub fn ensure_structures_generated(
        &mut self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
    ) {
        if self.has_generated_positions {
            return;
        }
        self.generate_positions(biome_source, sampler);
        self.has_generated_positions = true;
    }

    /// `ChunkGeneratorStructureState.generatePositions`
    /// (`ChunkGeneratorStructureState`).
    fn generate_positions(&mut self, biome_source: &BiomeSource, sampler: &Sampler) {
        let possible = possible_biomes(biome_source);
        let mut rings: Vec<(String, ConcentricRingsStructurePlacement)> = Vec::new();
        for entry in &self.possible_structure_sets {
            let set = &entry.set;
            let mut has_any_placeable_structures = false;
            for selection in &set.structures {
                // `structure.biomes().stream().anyMatch(possibleBiomes::contains)`
                // (`ChunkGeneratorStructureState`).
                let hit = self
                    .structure_biomes
                    .get(&selection.structure)
                    .is_some_and(|biomes| biomes.iter().any(|b| possible.contains(b)));
                if hit {
                    self.placements_for_structure
                        .entry(selection.structure.clone())
                        .or_default()
                        .push(set.placement.clone());
                    has_any_placeable_structures = true;
                }
            }
            if has_any_placeable_structures {
                if let StructurePlacement::ConcentricRings(rings_placement) = &set.placement {
                    rings.push((set.id.clone(), rings_placement.clone()));
                }
            }
        }
        for (set_id, placement) in rings {
            let positions = generate_ring_positions(
                &set_id,
                &placement,
                biome_source,
                sampler,
                self.concentric_rings_seed,
            );
            self.ring_positions.insert(set_id, positions);
        }
    }

    /// `ChunkGeneratorStructureState.getRingPositionsFor`
    /// (`ChunkGeneratorStructureState`).
    pub fn ring_positions_for(&self, set_id: &str) -> Option<&[ChunkPos]> {
        if let Some(positions) = self.ring_positions.get(set_id) {
            return Some(positions);
        }
        self.lazy_rings
            .get(set_id)
            .and_then(|lazy| lazy.positions.get().map(Vec::as_slice))
    }

    /// Index of a set by id inside `possible_structure_sets`.
    pub fn set_index(&self, set_id: &str) -> Option<usize> {
        self.possible_structure_sets
            .iter()
            .position(|e| e.set.id == set_id)
    }

    /// `StructurePlacement.isStructureChunk` (`StructurePlacement`)
    /// for the set at `set_index`. Lazily generates the concentric-ring
    /// positions on first use; the live generator calls
    /// [`Self::is_structure_chunk_at_cached`] instead (its shared state is
    /// prepared once at pool creation).
    pub fn is_structure_chunk_at(
        &mut self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        set_index: usize,
        source_x: i32,
        source_z: i32,
    ) -> bool {
        self.ensure_structures_generated(biome_source, sampler);
        self.is_structure_chunk_at_cached(set_index, source_x, source_z)
    }

    /// [`Self::is_structure_chunk_at_cached`] with lazy concentric-ring bounding-box
    /// pruning: chunks outside every ring bounding box skip biome sampling in O(1), while
    /// chunks inside a box materialize exact vanilla ring positions via `OnceLock`.
    pub fn is_structure_chunk_at_with(
        &self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        set_index: usize,
        source_x: i32,
        source_z: i32,
    ) -> bool {
        let set_id = &self.possible_structure_sets[set_index].set.id;
        let placement = &self.possible_structure_sets[set_index].set.placement;
        let is_placement = match placement {
            StructurePlacement::ConcentricRings(_) => {
                if let Some(positions) = self.ring_positions.get(set_id) {
                    positions.contains(&ChunkPos::new(source_x, source_z))
                } else if let Some(lazy) = self.lazy_rings.get(set_id) {
                    if !lazy.could_contain_chunk(source_x, source_z) {
                        false
                    } else {
                        let positions = lazy.get_or_compute(
                            set_id,
                            biome_source,
                            sampler,
                            self.concentric_rings_seed,
                        );
                        positions.contains(&ChunkPos::new(source_x, source_z))
                    }
                } else {
                    false
                }
            }
            _ => placement.is_placement_chunk(
                &self.ring_positions,
                set_id,
                self.level_seed,
                source_x,
                source_z,
            ),
        };
        if !is_placement
            || !placement.apply_additional_chunk_restrictions(source_x, source_z, self.level_seed)
        {
            return false;
        }
        match placement.base().exclusion_zone.as_ref() {
            None => true,
            Some(zone) => !self.has_structure_chunk_in_range_with(
                biome_source,
                sampler,
                &zone.other_set,
                source_x,
                source_z,
                zone.chunk_count,
            ),
        }
    }

    fn has_structure_chunk_in_range_with(
        &self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        set_id: &str,
        source_x: i32,
        source_z: i32,
        range: i32,
    ) -> bool {
        let Some(set_index) = self.set_index(set_id) else {
            return false;
        };
        let min_x = source_x - range;
        let max_x = source_x + range;
        let min_z = source_z - range;
        let max_z = source_z + range;
        let placement = &self.possible_structure_sets[set_index].set.placement;
        match placement {
            StructurePlacement::RandomSpread(p) => {
                let gx0 = min_x.div_euclid(p.spacing);
                let gx1 = max_x.div_euclid(p.spacing);
                let gz0 = min_z.div_euclid(p.spacing);
                let gz1 = max_z.div_euclid(p.spacing);
                for gx in gx0..=gx1 {
                    for gz in gz0..=gz1 {
                        let cand = p.potential_chunk_in_grid(self.level_seed, gx, gz);
                        if cand.x >= min_x
                            && cand.x <= max_x
                            && cand.z >= min_z
                            && cand.z <= max_z
                            && placement.apply_additional_chunk_restrictions(
                                cand.x,
                                cand.z,
                                self.level_seed,
                            )
                        {
                            let excluded = match placement.base().exclusion_zone.as_ref() {
                                None => false,
                                Some(zone) => self.has_structure_chunk_in_range_with(
                                    biome_source,
                                    sampler,
                                    &zone.other_set,
                                    cand.x,
                                    cand.z,
                                    zone.chunk_count,
                                ),
                            };
                            if !excluded {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            StructurePlacement::ConcentricRings(_) => {
                let positions: &[ChunkPos] = if let Some(p) = self.ring_positions.get(set_id) {
                    p
                } else if let Some(lazy) = self.lazy_rings.get(set_id) {
                    if !lazy.could_intersect_rect(min_x, max_x, min_z, max_z) {
                        return false;
                    }
                    lazy.get_or_compute(set_id, biome_source, sampler, self.concentric_rings_seed)
                } else {
                    return false;
                };
                for &pos in positions {
                    if pos.x >= min_x
                        && pos.x <= max_x
                        && pos.z >= min_z
                        && pos.z <= max_z
                        && placement.apply_additional_chunk_restrictions(
                            pos.x,
                            pos.z,
                            self.level_seed,
                        )
                    {
                        let excluded = match placement.base().exclusion_zone.as_ref() {
                            None => false,
                            Some(zone) => self.has_structure_chunk_in_range_with(
                                biome_source,
                                sampler,
                                &zone.other_set,
                                pos.x,
                                pos.z,
                                zone.chunk_count,
                            ),
                        };
                        if !excluded {
                            return true;
                        }
                    }
                }
                false
            }
        }
    }

    /// [`Self::is_structure_chunk_at`] over already-generated ring positions
    /// (`&self`: workers share one `StructureState`).
    pub fn is_structure_chunk_at_cached(
        &self,
        set_index: usize,
        source_x: i32,
        source_z: i32,
    ) -> bool {
        let set_id = &self.possible_structure_sets[set_index].set.id;
        let placement = &self.possible_structure_sets[set_index].set.placement;
        if !placement.is_placement_chunk(
            &self.ring_positions,
            set_id,
            self.level_seed,
            source_x,
            source_z,
        ) || !placement.apply_additional_chunk_restrictions(source_x, source_z, self.level_seed)
        {
            return false;
        }
        match placement.base().exclusion_zone.as_ref() {
            None => true,
            Some(zone) => !self.has_structure_chunk_in_range_cached(
                &zone.other_set,
                source_x,
                source_z,
                zone.chunk_count,
            ),
        }
    }

    /// `ChunkGeneratorStructureState.hasStructureChunkInRange`
    /// (`ChunkGeneratorStructureState`).
    pub fn has_structure_chunk_in_range(
        &mut self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        set_id: &str,
        source_x: i32,
        source_z: i32,
        range: i32,
    ) -> bool {
        self.ensure_structures_generated(biome_source, sampler);
        self.has_structure_chunk_in_range_cached(set_id, source_x, source_z, range)
    }

    /// [`Self::has_structure_chunk_in_range`] over cached positions (`FG7`).
    /// For `RandomSpread`, checks at most `<= 4` spacing-grid cells instead of scanning
    /// `(2*range + 1)^2` chunks (e.g. 441 chunks for Pillager Outpost exclusion around Villages).
    pub fn has_structure_chunk_in_range_cached(
        &self,
        set_id: &str,
        source_x: i32,
        source_z: i32,
        range: i32,
    ) -> bool {
        let Some(set_index) = self.set_index(set_id) else {
            return false;
        };
        let min_x = source_x - range;
        let max_x = source_x + range;
        let min_z = source_z - range;
        let max_z = source_z + range;
        let placement = &self.possible_structure_sets[set_index].set.placement;
        match placement {
            StructurePlacement::RandomSpread(p) => {
                let gx0 = min_x.div_euclid(p.spacing);
                let gx1 = max_x.div_euclid(p.spacing);
                let gz0 = min_z.div_euclid(p.spacing);
                let gz1 = max_z.div_euclid(p.spacing);
                for gx in gx0..=gx1 {
                    for gz in gz0..=gz1 {
                        let cand = p.potential_chunk_in_grid(self.level_seed, gx, gz);
                        if cand.x >= min_x
                            && cand.x <= max_x
                            && cand.z >= min_z
                            && cand.z <= max_z
                            && placement.apply_additional_chunk_restrictions(
                                cand.x,
                                cand.z,
                                self.level_seed,
                            )
                        {
                            let excluded = match placement.base().exclusion_zone.as_ref() {
                                None => false,
                                Some(zone) => self.has_structure_chunk_in_range_cached(
                                    &zone.other_set,
                                    cand.x,
                                    cand.z,
                                    zone.chunk_count,
                                ),
                            };
                            if !excluded {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            StructurePlacement::ConcentricRings(_) => {
                let Some(positions) = self.ring_positions.get(set_id) else {
                    return false;
                };
                for &pos in positions {
                    if pos.x >= min_x
                        && pos.x <= max_x
                        && pos.z >= min_z
                        && pos.z <= max_z
                        && placement.apply_additional_chunk_restrictions(
                            pos.x,
                            pos.z,
                            self.level_seed,
                        )
                    {
                        let excluded = match placement.base().exclusion_zone.as_ref() {
                            None => false,
                            Some(zone) => self.has_structure_chunk_in_range_cached(
                                &zone.other_set,
                                pos.x,
                                pos.z,
                                zone.chunk_count,
                            ),
                        };
                        if !excluded {
                            return true;
                        }
                    }
                }
                false
            }
        }
    }
}

/// `ChunkGeneratorStructureState.hasBiomesForStructureSet`
/// (`ChunkGeneratorStructureState`).
fn has_biomes_for_structure_set(
    set: &StructureSet,
    structure_biomes: &dyn Fn(&str) -> Option<Vec<u16>>,
    possible_biomes: &[u16],
) -> bool {
    set.structures.iter().any(|entry| {
        structure_biomes(&entry.structure).is_some_and(|biomes| {
            biomes.iter().any(|b| possible_biomes.contains(b))
        })
    })
}

/// `BiomeSource.possibleBiomes()` (`BiomeSource`): the
/// distinct biome ids the source can produce.
pub fn possible_biomes(source: &BiomeSource) -> Vec<u16> {
    possible_biomes_resolved(source, None)
}

/// [`possible_biomes`] with the overlay's biome ids (W11): the
/// `TheEndBiomeSource`'s five fixed names resolve through the overlay.
pub fn possible_biomes_with(data: &crate::worldgen_data::WorldgenData, source: &BiomeSource) -> Vec<u16> {
    possible_biomes_resolved(source, Some(data))
}

fn possible_biomes_resolved(
    source: &BiomeSource,
    data: Option<&crate::worldgen_data::WorldgenData>,
) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    match source {
        // `MultiNoiseBiomeSource.collectPossibleBiomes`
        // (`MultiNoiseBiomeSource`).
        BiomeSource::MultiNoise(s) => {
            for (_, biome) in s.parameters().values() {
                if !out.contains(biome) {
                    out.push(*biome);
                }
            }
        }
        // `TheEndBiomeSource.collectPossibleBiomes`
        // (`TheEndBiomeSource`).
        BiomeSource::TheEnd(_) => {
            for name in [
                "minecraft:the_end",
                "minecraft:end_highlands",
                "minecraft:end_midlands",
                "minecraft:small_end_islands",
                "minecraft:end_barrens",
            ] {
                out.push(match data {
                    Some(d) => d.biome_id(name),
                    None => crate::biome_source::biome_id_for(name),
                });
            }
        }
    }
    out
}

/// `BiomeSource.findBiomeHorizontal(x, y, z, searchRadius, allowed, random, sampler)`
/// (`BiomeSource`) → the `skipSteps = 1`, `findClosest = false`
/// overload (`BiomeSource`).
pub fn find_biome_horizontal(
    source: &BiomeSource,
    sampler: &Sampler,
    origin_x: i32,
    origin_y: i32,
    origin_z: i32,
    search_radius: i32,
    allowed: &dyn Fn(u16) -> bool,
    random: &mut RandomSource,
) -> Option<(BlockPos, u16)> {
    find_biome_horizontal_inner(
        source,
        sampler,
        origin_x,
        origin_y,
        origin_z,
        search_radius,
        allowed,
        random,
        true,
    )
}

/// The scan behind [`find_biome_horizontal`]: rows are walked `z` outer /
/// `x` inner in 16-wide quart segments at the fixed `noise_y`, and each
/// segment is replayed in the original scan order against `allowed` and
/// the reservoir RNG — batching only reorders pure climate evaluation,
/// never an observable draw. With `batched` false every probe goes
/// through the original scalar `get_noise_biome` (the pre-batch path, used
/// as the test oracle through this same scan); with it true, full
/// multi-noise segments take the batched climate path and The End / short
/// segments stay scalar inside `get_noise_biomes_segment`.
#[allow(clippy::too_many_arguments)]
fn find_biome_horizontal_inner(
    source: &BiomeSource,
    sampler: &Sampler,
    origin_x: i32,
    origin_y: i32,
    origin_z: i32,
    search_radius: i32,
    allowed: &dyn Fn(u16) -> bool,
    random: &mut RandomSource,
    batched: bool,
) -> Option<(BlockPos, u16)> {
    let noise_center_x = origin_x >> 2;
    let noise_center_z = origin_z >> 2;
    let noise_radius = search_radius >> 2;
    let noise_y = origin_y >> 2;
    let mut result: Option<(BlockPos, u16)> = None;
    let mut found = 0;
    let mut current_radius = noise_radius;
    while current_radius <= noise_radius {
        let mut z = -current_radius;
        while z <= current_radius {
            let mut x = -current_radius;
            while x <= current_radius {
                let seg_len = (current_radius - x + 1).min(16) as usize;
                let mut probes = [(0i32, 0i32); 16];
                let mut biomes = [0u16; 16];
                for (lane, probe) in probes[..seg_len].iter_mut().enumerate() {
                    *probe = (noise_center_x + x + lane as i32, noise_center_z + z);
                }
                if batched {
                    source.get_noise_biomes_segment(
                        sampler,
                        noise_y,
                        &probes[..seg_len],
                        &mut biomes[..seg_len],
                    );
                } else {
                    for (lane, &(noise_x, noise_z)) in probes[..seg_len].iter().enumerate() {
                        biomes[lane] = source.get_noise_biome(noise_x, noise_y, noise_z, sampler);
                    }
                }
                for (lane, &biome) in biomes[..seg_len].iter().enumerate() {
                    let noise_x = noise_center_x + x + lane as i32;
                    let noise_z = noise_center_z + z;
                    if allowed(biome) {
                        if result.is_none() || random.next_int_bound(found + 1) == 0 {
                            let result_pos = BlockPos::new(noise_x << 2, origin_y, noise_z << 2);
                            result = Some((result_pos, biome));
                        }
                        found += 1;
                    }
                }
                x += seg_len as i32;
            }
            z += 1;
        }
        current_radius += 1;
    }
    result
}

/// `ChunkGeneratorStructureState.generateRingPositions`
/// (`ChunkGeneratorStructureState`).
pub fn generate_ring_positions(
    set_id: &str,
    placement: &ConcentricRingsStructurePlacement,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    concentric_rings_seed: i64,
) -> Vec<ChunkPos> {
    let parallel_workers = ring_parallel_workers(placement.count, biome_source);
    generate_ring_positions_inner(
        set_id,
        placement,
        biome_source,
        sampler,
        concentric_rings_seed,
        true,
        parallel_workers,
    )
}

/// Hard cap on threads sampling one ring group, caller included, so the
/// bounded scoped helpers never nest into an unbounded pool.
const MAX_RING_WORKERS: usize = 16;
/// Below this many rings the serial batched scan is cheaper than spawning.
const MIN_PARALLEL_RINGS: i32 = 16;
/// Rings sampled as one bounded group; the scratch squares are reused
/// across groups, so temporary memory stays bounded (~1.2 MiB).
const RING_GROUP_RINGS: usize = 16;
/// Points in one ring square: the serial scan starts at the full radius
/// (112 blocks = 28 quart), so it visits exactly one `[-28, 28]` square.
const RING_SQUARE_POINTS: usize = 57 * 57;
const RING_NOISE_Y: i32 = 0;

/// Worker count for the parallel climate-sampling path: serial for small
/// counts, one core (or an unreported parallelism), and The End (whose
/// probes are not `Sampler::sample_segment` targets); otherwise
/// `available_parallelism` capped at [`MAX_RING_WORKERS`] including the caller.
fn ring_parallel_workers(count: i32, source: &BiomeSource) -> usize {
    if count < MIN_PARALLEL_RINGS || !matches!(source, BiomeSource::MultiNoise(_)) {
        return 1;
    }
    match std::thread::available_parallelism() {
        Ok(parallelism) => parallelism.get().min(MAX_RING_WORKERS),
        Err(_) => 1,
    }
}

/// Sample consecutive 57x57 quart squares (one 3249-point slice each)
/// row-major (z outer, x inner) in 16,16,16,9 row segments — exactly the
/// serial scan's single square per ring.
fn sample_ring_squares(sampler: &Sampler, centers: &[(i32, i32)], out: &mut [TargetPoint]) {
    debug_assert_eq!(out.len(), centers.len() * RING_SQUARE_POINTS);
    for (index, &(center_x, center_z)) in centers.iter().enumerate() {
        let start = index * RING_SQUARE_POINTS;
        let square = &mut out[start..start + RING_SQUARE_POINTS];
        for (row, row_out) in square.chunks_exact_mut(57).enumerate() {
            let quart_z = center_z - 28 + row as i32;
            for (segment, output) in row_out.chunks_mut(16).enumerate() {
                let mut probes = [(0, 0); 16];
                let probes = &mut probes[..output.len()];
                for (lane, probe) in probes.iter_mut().enumerate() {
                    *probe = (center_x - 28 + (segment * 16 + lane) as i32, quart_z);
                }
                sampler.sample_segment(RING_NOISE_Y, probes, output);
            }
        }
    }
}

/// Sample one group's squares, split by whole squares over at most
/// `workers` threads (caller included). Sampling is pure per square, so
/// the split cannot change any target. If a helper spawn fails, the whole
/// group is resampled serially after the scope (the failed slice was
/// dropped with its closure, and may hold stale scratch).
fn sample_ring_group_parallel(
    sampler: &Sampler,
    centers: &[(i32, i32)],
    targets: &mut [TargetPoint],
    workers: usize,
) {
    let workers = workers.min(MAX_RING_WORKERS).min(centers.len());
    if workers <= 1 {
        sample_ring_squares(sampler, centers, targets);
        return;
    }
    let squares_per_worker = centers.len().div_ceil(workers);
    let chunk_points = squares_per_worker * RING_SQUARE_POINTS;
    let spawn_failed = std::thread::scope(|scope| {
        let mut center_chunks = centers.chunks(squares_per_worker);
        let mut target_chunks = targets.chunks_mut(chunk_points);
        let first_centers = center_chunks.next().expect("nonempty group");
        let first_targets = target_chunks.next().expect("nonempty group");
        for (chunk_centers, chunk_targets) in center_chunks.zip(target_chunks) {
            if std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    sample_ring_squares(sampler, chunk_centers, chunk_targets);
                })
                .is_err()
            {
                return true;
            }
        }
        sample_ring_squares(sampler, first_centers, first_targets);
        false
    });
    if spawn_failed {
        sample_ring_squares(sampler, centers, targets);
    }
}

/// Sample one group of rings in parallel, then replay the biome lookup
/// (the stateful `RTree` warm start) and each ring's reservoir RNG
/// serially in the original ring/scan order (x fastest), so results —
/// including tied leaves — match the serial scan exactly.
#[allow(clippy::too_many_arguments)]
fn generate_ring_group_parallel(
    headers: &[(i32, i32, RandomSource)],
    centers: &[(i32, i32)],
    biome_source: &BiomeSource,
    sampler: &Sampler,
    allowed: &dyn Fn(u16) -> bool,
    workers: usize,
    scratch: &mut [TargetPoint],
    tasks: &mut Vec<ChunkPos>,
) {
    let targets = &mut scratch[..headers.len() * RING_SQUARE_POINTS];
    sample_ring_group_parallel(sampler, centers, targets, workers);
    for (index, &(initial_x, initial_z, fork)) in headers.iter().enumerate() {
        let mut generator = fork;
        let (center_x, center_z) = centers[index];
        let square = &targets[index * RING_SQUARE_POINTS..(index + 1) * RING_SQUARE_POINTS];
        let mut result: Option<BlockPos> = None;
        let mut found = 0;
        for (row, points) in square.chunks_exact(57).enumerate() {
            let quart_z = center_z - 28 + row as i32;
            for (col, &target) in points.iter().enumerate() {
                let biome = biome_source.get_noise_biome_target(target);
                if allowed(biome) {
                    if result.is_none() || generator.next_int_bound(found + 1) == 0 {
                        result = Some(BlockPos::new(
                            (center_x - 28 + col as i32) << 2,
                            0,
                            quart_z << 2,
                        ));
                    }
                    found += 1;
                }
            }
        }
        match result {
            Some(position) => tasks.push(ChunkPos::new(position.x >> 4, position.z >> 4)),
            None => tasks.push(ChunkPos::new(initial_x, initial_z)),
        }
    }
}

/// The ring loop behind [`generate_ring_positions`]; `batched` selects the
/// [`find_biome_horizontal_inner`] flavour (false = the scalar test oracle)
/// and `parallel_workers > 1` (batched multi-noise only) takes the grouped
/// parallel-sampling path behind [`generate_ring_group_parallel`].
fn generate_ring_positions_inner(
    set_id: &str,
    placement: &ConcentricRingsStructurePlacement,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    concentric_rings_seed: i64,
    batched: bool,
    parallel_workers: usize,
) -> Vec<ChunkPos> {
    if placement.count == 0 {
        return Vec::new();
    }
    let distance = placement.distance;
    let count = placement.count;
    let mut spread = placement.spread;
    let preferred = &placement.preferred_biomes;
    let allowed = move |biome: u16| preferred.contains(&biome);
    let mut random = RandomSource::create(0);
    random.set_seed(concentric_rings_seed);
    let mut angle = random.next_double() * std::f64::consts::PI * 2.0;
    let mut position_in_circle = 0;
    let mut circle = 0;
    // Headers are built one bounded group at a time on the stack: the
    // parent RNG advances only here (searches use the fork), so grouping
    // cannot change any draw, and no O(count) header vec is held.
    let parallel =
        batched && parallel_workers > 1 && matches!(biome_source, BiomeSource::MultiNoise(_));
    // Fully overwritten per group; the zero fill only sizes the scratch.
    let mut scratch: Vec<TargetPoint> = if parallel {
        vec![
            TargetPoint::target(0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            RING_GROUP_RINGS * RING_SQUARE_POINTS
        ]
    } else {
        Vec::new()
    };
    let _ = set_id;
    let mut tasks: Vec<ChunkPos> = Vec::with_capacity(count.max(0) as usize);
    let mut i = 0;
    while i < count {
        let group_len = (count - i).min(RING_GROUP_RINGS as i32) as usize;
        let mut headers = [(0, 0, RandomSource::create(0)); RING_GROUP_RINGS];
        let mut centers = [(0i32, 0i32); RING_GROUP_RINGS];
        for slot in 0..group_len {
            let dist = 4.0 * distance as f64
                + (distance as f64) * (circle as f64) * 6.0
                + (random.next_double() - 0.5) * (distance as f64 * 2.5);
            // `Math.round(double)` is `floor(x + 0.5)`, not Rust's round-half-away.
            let initial_x = mth::floor(libm::cos(angle) * dist + 0.5);
            let initial_z = mth::floor(libm::sin(angle) * dist + 0.5);
            headers[slot] = (initial_x, initial_z, random.fork());
            centers[slot] = (((initial_x << 4) + 8) >> 2, ((initial_z << 4) + 8) >> 2);
            angle += std::f64::consts::PI * 2.0 / spread as f64;
            position_in_circle += 1;
            if position_in_circle == spread {
                circle += 1;
                position_in_circle = 0;
                spread += 2 * spread / (circle + 1);
                spread = spread.min(count - i);
                angle += random.next_double() * std::f64::consts::PI * 2.0;
            }
            i += 1;
        }
        let headers = &headers[..group_len];
        let centers = &centers[..group_len];
        if parallel {
            generate_ring_group_parallel(
                headers,
                centers,
                biome_source,
                sampler,
                &allowed,
                parallel_workers,
                &mut scratch,
                &mut tasks,
            );
        } else {
            for &(initial_x, initial_z, fork) in headers {
                let mut biome_search_generator = fork;
                let found = find_biome_horizontal_inner(
                    biome_source,
                    sampler,
                    (initial_x << 4) + 8,
                    0,
                    (initial_z << 4) + 8,
                    112,
                    &allowed,
                    &mut biome_search_generator,
                    batched,
                );
                match found {
                    Some((position, _)) => {
                        tasks.push(ChunkPos::new(position.x >> 4, position.z >> 4))
                    }
                    None => tasks.push(ChunkPos::new(initial_x, initial_z)),
                }
            }
        }
    }
    tasks
}

/// `ChunkGenerator.createStructures`' weighted structure selection
/// (`ChunkGenerator`): `WorldgenRandom(new LegacyRandomSource(0L))`
/// + `setLargeFeatureSeed(levelSeed, x, z)`, one entry at a time, dropping the
/// previous entry when its generation failed.
pub struct WeightedSelector {
    random: WorldgenRandom,
    options: Vec<usize>,
    total: i32,
    last: Option<usize>,
    single: bool,
}

impl WeightedSelector {
    pub fn new(
        structures: &[StructureSelectionEntry],
        level_seed: i64,
        source_x: i32,
        source_z: i32,
    ) -> Self {
        if structures.len() == 1 {
            return Self {
                random: WorldgenRandom::new(RandomSource::create(0)),
                options: vec![0],
                total: structures[0].weight,
                last: None,
                single: true,
            };
        }
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_seed(level_seed, source_x, source_z);
        Self {
            random,
            options: (0..structures.len()).collect(),
            total: structures.iter().map(|s| s.weight).sum(),
            last: None,
            single: false,
        }
    }

    /// The next entry vanilla would try, dropping the previous (failed) one.
    pub fn next_candidate(&mut self, structures: &[StructureSelectionEntry]) -> Option<usize> {
        if self.single {
            return match self.last {
                None => {
                    self.last = Some(0);
                    Some(0)
                }
                Some(_) => None,
            };
        }
        if let Some(previous) = self.last.take() {
            if let Some(pos) = self.options.iter().position(|i| *i == previous) {
                self.options.remove(pos);
            }
            self.total -= structures[previous].weight;
        }
        if self.options.is_empty() {
            return None;
        }
        let mut choice = self.random.next_int_bound(self.total);
        let mut index = 0usize;
        for &option in &self.options {
            choice -= structures[option].weight;
            if choice < 0 {
                break;
            }
            index += 1;
        }
        if index >= self.options.len() {
            index = self.options.len() - 1;
        }
        let selected = self.options[index];
        self.last = Some(selected);
        Some(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::placement::{
        ConcentricRingsStructurePlacement, ExclusionZone, FrequencyReductionMethod, PlacementBase,
        RandomSpreadStructurePlacement, RandomSpreadType,
    };

    fn make_set(
        id: &str,
        spacing: i32,
        separation: i32,
        spread_type: RandomSpreadType,
        salt: i32,
        frequency: f32,
        exclusion_zone: Option<ExclusionZone>,
    ) -> StructureStateEntry {
        StructureStateEntry {
            set: StructureSet {
                id: id.to_string(),
                structures: vec![StructureSelectionEntry {
                    structure: format!("{id}_s"),
                    weight: 1,
                }],
                placement: StructurePlacement::RandomSpread(RandomSpreadStructurePlacement {
                    base: PlacementBase {
                        locate_offset: (0, 0, 0),
                        frequency_reduction_method: FrequencyReductionMethod::Default,
                        frequency,
                        salt,
                        exclusion_zone,
                    },
                    spacing,
                    separation,
                    spread_type,
                }),
            },
        }
    }

    /// Scalar oracle for [`find_biome_horizontal`]: the same scan and
    /// reservoir replay with `batched = false`, so every probe goes through
    /// the original scalar `get_noise_biome`.
    fn scalar_find_biome_horizontal(
        source: &BiomeSource,
        sampler: &Sampler,
        origin_x: i32,
        origin_y: i32,
        origin_z: i32,
        search_radius: i32,
        allowed: &dyn Fn(u16) -> bool,
        random: &mut RandomSource,
    ) -> Option<(BlockPos, u16)> {
        find_biome_horizontal_inner(
            source,
            sampler,
            origin_x,
            origin_y,
            origin_z,
            search_radius,
            allowed,
            random,
            false,
        )
    }

    /// Scalar oracle for [`generate_ring_positions`]: the same ring loop
    /// driving [`scalar_find_biome_horizontal`].
    fn scalar_ring_positions(
        placement: &ConcentricRingsStructurePlacement,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        concentric_rings_seed: i64,
    ) -> Vec<ChunkPos> {
        generate_ring_positions_inner(
            "test",
            placement,
            biome_source,
            sampler,
            concentric_rings_seed,
            false,
            1,
        )
    }

    /// Wave-1 serial batch oracle: batched segments, one worker.
    fn serial_batched_ring_positions(
        placement: &ConcentricRingsStructurePlacement,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        concentric_rings_seed: i64,
    ) -> Vec<ChunkPos> {
        generate_ring_positions_inner(
            "test",
            placement,
            biome_source,
            sampler,
            concentric_rings_seed,
            true,
            1,
        )
    }

    /// Bounded parallel path with an explicit worker count (the production
    /// count comes from `available_parallelism` via `ring_parallel_workers`),
    /// so the grouped sampling is exercised even on a one-core host.
    fn parallel_ring_positions(
        placement: &ConcentricRingsStructurePlacement,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        concentric_rings_seed: i64,
        workers: usize,
    ) -> Vec<ChunkPos> {
        generate_ring_positions_inner(
            "test",
            placement,
            biome_source,
            sampler,
            concentric_rings_seed,
            true,
            workers,
        )
    }

    /// A mixed subset of the source biomes (every third id), so the
    /// reservoir predicate accepts a scattered slice of probes.
    fn mixed_preferred(source: &BiomeSource) -> Vec<u16> {
        possible_biomes(source)
            .into_iter()
            .enumerate()
            .filter(|(i, _)| i % 3 == 0)
            .map(|(_, id)| id)
            .collect()
    }

    fn ring_placement(count: i32, preferred_biomes: Vec<u16>) -> ConcentricRingsStructurePlacement {
        ConcentricRingsStructurePlacement {
            base: PlacementBase {
                locate_offset: (0, 0, 0),
                frequency_reduction_method: FrequencyReductionMethod::Default,
                frequency: 1.0,
                salt: 0,
                exclusion_zone: None,
            },
            distance: 32,
            spread: 3,
            count,
            preferred_biomes,
        }
    }

    fn preset_source_sampler(preset: &str, seed: i64) -> (BiomeSource, Sampler) {
        let rs = crate::random_state::RandomState::create(preset, seed);
        let sampler = Sampler::from_router(rs.router());
        (BiomeSource::from_preset(preset), sampler)
    }

    #[test]
    fn ring_positions_match_scalar_reference() {
        for seed in [0i64, 332_303_982, -987_654_321] {
            let (source, sampler) = preset_source_sampler("minecraft:overworld", seed);
            let placement = ring_placement(12, possible_biomes(&source));
            assert_eq!(
                generate_ring_positions("test", &placement, &source, &sampler, seed),
                scalar_ring_positions(&placement, &source, &sampler, seed),
                "overworld seed {seed}"
            );
        }
        let (source, sampler) = preset_source_sampler("minecraft:nether", 424_242);
        let placement = ring_placement(8, possible_biomes(&source));
        assert_eq!(
            generate_ring_positions("test", &placement, &source, &sampler, 424_242),
            scalar_ring_positions(&placement, &source, &sampler, 424_242),
            "nether"
        );
        // The End source: central-island early exit plus far erosion probes,
        // sampled through an overworld climate sampler.
        let (_, sampler) = preset_source_sampler("minecraft:overworld", 2_468);
        let source = BiomeSource::from_preset("minecraft:end");
        let placement = ring_placement(8, possible_biomes(&source));
        assert_eq!(
            generate_ring_positions("test", &placement, &source, &sampler, 2_468),
            scalar_ring_positions(&placement, &source, &sampler, 2_468),
            "end"
        );
        // Nonstandard (datapack-shaped) two-biome multi-noise source.
        let custom = BiomeSource::MultiNoise(
            crate::biome_source::MultiNoiseBiomeSource::create_from_biomes_json(
                &serde_json::json!([
                    {
                        "parameters": {
                            "temperature": [-1.0, 0.0], "humidity": 0.0,
                            "continentalness": [-0.5, 0.5], "erosion": 0.0,
                            "depth": 0.0, "weirdness": 0.0, "offset": 0.0
                        },
                        "biome": "minecraft:plains"
                    },
                    {
                        "parameters": {
                            "temperature": [0.0, 1.0], "humidity": 0.0,
                            "continentalness": [-0.5, 0.5], "erosion": 0.0,
                            "depth": 0.0, "weirdness": 0.0, "offset": 0.25
                        },
                        "biome": "minecraft:desert"
                    }
                ]),
            )
            .unwrap(),
        );
        let (_, sampler) = preset_source_sampler("minecraft:overworld", 777);
        let placement = ring_placement(
            6,
            vec![
                crate::biome_source::biome_id_for("minecraft:plains"),
                crate::biome_source::biome_id_for("minecraft:desert"),
            ],
        );
        assert_eq!(
            generate_ring_positions("test", &placement, &custom, &sampler, 777),
            scalar_ring_positions(&placement, &custom, &sampler, 777),
            "custom multi-noise"
        );
        let empty = ring_placement(0, placement.preferred_biomes.clone());
        assert!(generate_ring_positions("test", &empty, &custom, &sampler, 777).is_empty());
    }

    #[test]
    fn ring_positions_parallel_matches_wave1_serial_batch() {
        // 128 (group multiple) and 127, forced-parallel (4 workers) and
        // (for 128) production both reproduce the Wave-1 serial batch.
        for (seed, count) in [(-987_654_321i64, 128), (332_303_982, 127)] {
            let (source, sampler) = preset_source_sampler("minecraft:overworld", seed);
            let placement = ring_placement(count, mixed_preferred(&source));
            let serial = serial_batched_ring_positions(&placement, &source, &sampler, seed);
            assert_eq!(
                parallel_ring_positions(&placement, &source, &sampler, seed, 4),
                serial,
                "overworld {count} parallel vs serial batch"
            );
            if count == 128 {
                assert_eq!(
                    generate_ring_positions("test", &placement, &source, &sampler, seed),
                    serial,
                    "overworld 128 production vs serial batch"
                );
            }
        }
        // Nether 18 (nonmultiple, above the production threshold) vs scalar.
        let (source, sampler) = preset_source_sampler("minecraft:nether", 424_242);
        let placement = ring_placement(18, mixed_preferred(&source));
        let scalar = scalar_ring_positions(&placement, &source, &sampler, 424_242);
        assert_eq!(
            serial_batched_ring_positions(&placement, &source, &sampler, 424_242),
            scalar,
            "nether 18 serial batch vs scalar"
        );
        assert_eq!(
            parallel_ring_positions(&placement, &source, &sampler, 424_242, 4),
            scalar,
            "nether 18 parallel vs scalar"
        );
        // Small counts (5: one short group; 17: first above threshold).
        let (source, sampler) = preset_source_sampler("minecraft:overworld", 777);
        for count in [5, 17] {
            let placement = ring_placement(count, mixed_preferred(&source));
            let scalar = scalar_ring_positions(&placement, &source, &sampler, 777);
            assert_eq!(
                parallel_ring_positions(&placement, &source, &sampler, 777, 4),
                scalar,
                "overworld {count} parallel vs scalar"
            );
            assert_eq!(
                generate_ring_positions("test", &placement, &source, &sampler, 777),
                scalar,
                "overworld {count} production vs scalar"
            );
        }
        let (multi, _) = preset_source_sampler("minecraft:overworld", 1);
        let end = BiomeSource::from_preset("minecraft:end");
        assert_eq!(ring_parallel_workers(8, &multi), 1, "small count serial");
        assert_eq!(ring_parallel_workers(128, &end), 1, "end serial fallback");
        assert!(ring_parallel_workers(128, &multi) <= MAX_RING_WORKERS);
        let (_, sampler) = preset_source_sampler("minecraft:overworld", 2_468);
        let placement = ring_placement(17, possible_biomes(&end));
        assert_eq!(
            generate_ring_positions("test", &placement, &end, &sampler, 2_468),
            scalar_ring_positions(&placement, &end, &sampler, 2_468),
            "end production vs scalar"
        );
    }

    #[test]
    fn ring_positions_parallel_preserves_rtree_warm_start_sequence() {
        // Parallel vs scalar worlds: positions and a follow-up target
        // sequence must match — a diverged RTree warm start would flip
        // tied leaves in the sequence.
        let seed = 13_579;
        let (source_par, sampler_par) = preset_source_sampler("minecraft:overworld", seed);
        let (source_ser, sampler_ser) = preset_source_sampler("minecraft:overworld", seed);
        let placement = ring_placement(6, possible_biomes(&source_par));
        assert_eq!(
            parallel_ring_positions(&placement, &source_par, &sampler_par, seed, 4),
            scalar_ring_positions(&placement, &source_ser, &sampler_ser, seed),
            "parallel vs scalar positions"
        );
        let targets: Vec<TargetPoint> = (0..128i64)
            .map(|i| TargetPoint {
                temperature: ((i * 37) % 11 - 5) * 1000,
                humidity: if i % 3 == 0 {
                    0
                } else {
                    ((i * 11) % 7 - 3) * 1000
                },
                continentalness: ((i * 5) % 9 - 4) * 1000,
                erosion: 0,
                depth: if i % 4 == 0 {
                    0
                } else {
                    ((i * 13) % 5 - 2) * 1000
                },
                weirdness: ((i * 7) % 3 - 1) * 1000,
            })
            .collect();
        let par_seq: Vec<u16> = targets
            .iter()
            .map(|target| source_par.get_noise_biome_target(*target))
            .collect();
        let ser_seq: Vec<u16> = targets
            .iter()
            .map(|target| source_ser.get_noise_biome_target(*target))
            .collect();
        assert_eq!(par_seq, ser_seq, "post-ring warm-start target sequence");
    }

    #[test]
    fn find_biome_horizontal_matches_scalar_reference() {
        let (source, sampler) = preset_source_sampler("minecraft:overworld", 13_579);
        let plains = crate::biome_source::biome_id_for("minecraft:plains");
        let none = |_: u16| false;
        let all = |_: u16| true;
        let only_plains = |b: u16| b == plains;
        let preds: [&dyn Fn(u16) -> bool; 3] = [&none, &all, &only_plains];
        // (origin_x, origin_y, origin_z, search_radius): negative origins,
        // odd/zero radii (noise_radius 0 and 1) and the ring search radius.
        let cases = [
            (-1000, -64, -2000, 112),
            (-37, 0, 41, 0),
            (8, 320, -8, 7),
            (12_345, -192, -54_321, 113),
        ];
        for (ox, oy, oz, radius) in cases {
            for (pred_idx, pred) in preds.iter().enumerate() {
                let mut got_rng = RandomSource::create(999);
                let mut want_rng = RandomSource::create(999);
                let got = find_biome_horizontal(
                    &source,
                    &sampler,
                    ox,
                    oy,
                    oz,
                    radius,
                    *pred,
                    &mut got_rng,
                );
                let want = scalar_find_biome_horizontal(
                    &source,
                    &sampler,
                    ox,
                    oy,
                    oz,
                    radius,
                    *pred,
                    &mut want_rng,
                );
                assert_eq!(
                    got, want,
                    "case ({ox},{oy},{oz},r={radius}) pred {pred_idx}"
                );
                // Reservoir draws consumed in scan order: the streams must
                // still be in lockstep after the search.
                assert_eq!(
                    got_rng.next_int_bound(1_000_000),
                    want_rng.next_int_bound(1_000_000),
                    "rng drift case ({ox},{oy},{oz},r={radius}) pred {pred_idx}"
                );
                assert_eq!(
                    got_rng.next_double().to_bits(),
                    want_rng.next_double().to_bits(),
                    "rng drift case ({ox},{oy},{oz},r={radius}) pred {pred_idx}"
                );
            }
        }
        // End source: origins inside the central island (every probe takes
        // the early exit) and far away on both signs (erosion probes).
        let end = BiomeSource::from_preset("minecraft:end");
        let the_end = crate::biome_source::biome_id_for("minecraft:the_end");
        let only_end = |b: u16| b == the_end;
        let preds: [&dyn Fn(u16) -> bool; 2] = [&all, &only_end];
        for (ox, oy, oz, radius) in [
            (0, 0, 0, 112),
            (100_000, 0, -100_000, 112),
            (-100_000, 0, 100_000, 7),
        ] {
            for pred in preds.iter() {
                let mut got_rng = RandomSource::create(31337);
                let mut want_rng = RandomSource::create(31337);
                let got =
                    find_biome_horizontal(&end, &sampler, ox, oy, oz, radius, *pred, &mut got_rng);
                let want = scalar_find_biome_horizontal(
                    &end,
                    &sampler,
                    ox,
                    oy,
                    oz,
                    radius,
                    *pred,
                    &mut want_rng,
                );
                assert_eq!(got, want, "end case ({ox},{oy},{oz},r={radius})");
                assert_eq!(
                    got_rng.next_int_bound(1_000_000),
                    want_rng.next_int_bound(1_000_000),
                    "end rng drift case ({ox},{oy},{oz},r={radius})"
                );
            }
        }
    }

    /// Wave-2 A/B (`--release --ignored --nocapture`, taskset 4 cores):
    /// Wave-1 serial batch vs the bounded parallel path (4 workers) on a
    /// 128-ring overworld set. One AB/BA round (candidate, serial, serial,
    /// candidate) keeps order/thermal bias out of a single fast run;
    /// parity is asserted on every call.
    #[test]
    #[ignore = "timing only"]
    fn wave2_bench_rings() {
        let seed = 332_303_982;
        let (source, sampler) = preset_source_sampler("minecraft:overworld", seed);
        let placement = ring_placement(128, possible_biomes(&source));
        let t = std::time::Instant::now();
        let cand = parallel_ring_positions(&placement, &source, &sampler, seed, 4);
        let cand_first = t.elapsed();
        let t = std::time::Instant::now();
        let old = serial_batched_ring_positions(&placement, &source, &sampler, seed);
        let ref_first = t.elapsed();
        assert_eq!(cand, old, "ring parity AB");
        let t = std::time::Instant::now();
        let old = serial_batched_ring_positions(&placement, &source, &sampler, seed);
        let ref_second = t.elapsed();
        let t = std::time::Instant::now();
        let cand2 = parallel_ring_positions(&placement, &source, &sampler, seed, 4);
        let cand_second = t.elapsed();
        assert_eq!(cand2, old, "ring parity BA");
        let mut sink = 0i64;
        for p in &cand {
            sink = sink
                .wrapping_mul(31)
                .wrapping_add(p.x as i64)
                .wrapping_mul(31)
                .wrapping_add(p.z as i64);
        }
        println!(
            "candidate {cand_first:?}/{cand_second:?}, reference {ref_first:?}/{ref_second:?}; sink {}",
            std::hint::black_box(sink)
        );
    }

    /// Cold-init A/B (`--release --ignored --nocapture`): the batched
    /// `generate_ring_positions` against the scalar ring path, on
    /// a real fixed-seed overworld stronghold-shaped ring. Parity is
    /// asserted every interleaved round; timings are per full ring call.
    #[test]
    #[ignore = "timing only"]
    fn wave_bench_ring_positions() {
        let seed = 332_303_982;
        let (source, sampler) = preset_source_sampler("minecraft:overworld", seed);
        let mut preferred = possible_biomes(&source);
        preferred.truncate(8);
        let placement = ring_placement(64, preferred);
        let rounds = 4u32;
        let (mut cand_total, mut ref_total) =
            (std::time::Duration::ZERO, std::time::Duration::ZERO);
        let mut sink = 0i64;
        for round in 0..rounds {
            let t = std::time::Instant::now();
            let cand = generate_ring_positions(
                "minecraft:strongholds",
                &placement,
                &source,
                &sampler,
                seed,
            );
            let cand_elapsed = t.elapsed();
            let t = std::time::Instant::now();
            let old = scalar_ring_positions(&placement, &source, &sampler, seed);
            let ref_elapsed = t.elapsed();
            assert_eq!(cand, old, "ring parity round {round}");
            for p in &cand {
                sink = sink
                    .wrapping_mul(31)
                    .wrapping_add(p.x as i64)
                    .wrapping_mul(31)
                    .wrapping_add(p.z as i64);
            }
            cand_total += cand_elapsed;
            ref_total += ref_elapsed;
            println!("round {round}: candidate {cand_elapsed:?}, reference {ref_elapsed:?}");
        }
        println!(
            "avg candidate {:?}, avg reference {:?}; sink {}",
            cand_total / rounds,
            ref_total / rounds,
            std::hint::black_box(sink)
        );
    }

    #[test]
    fn has_structure_chunk_in_range_grid_scan_matches_brute_force() {
        let state = StructureState {
            level_seed: 20_260_930,
            concentric_rings_seed: 20_260_930,
            possible_structure_sets: vec![
                make_set(
                    "minecraft:villages",
                    34,
                    8,
                    RandomSpreadType::Linear,
                    10387312,
                    1.0,
                    None,
                ),
                make_set(
                    "minecraft:pillager_outposts",
                    32,
                    8,
                    RandomSpreadType::Triangular,
                    165745296,
                    0.2,
                    Some(ExclusionZone {
                        other_set: "minecraft:villages".to_string(),
                        chunk_count: 10,
                    }),
                ),
                make_set(
                    "minecraft:small_grid",
                    5,
                    1,
                    RandomSpreadType::Linear,
                    42,
                    0.5,
                    None,
                ),
            ],
            placements_for_structure: FxHashMap::default(),
            structure_biomes: FxHashMap::default(),
            ring_positions: RingPositions::default(),
            lazy_rings: FxHashMap::default(),
            has_generated_positions: true,
        };

        let brute_force = |set_id: &str, sx: i32, sz: i32, range: i32| -> bool {
            let idx = state.set_index(set_id).unwrap();
            for x in (sx - range)..=(sx + range) {
                for z in (sz - range)..=(sz + range) {
                    if state.is_structure_chunk_at_cached(idx, x, z) {
                        return true;
                    }
                }
            }
            false
        };

        for (set_id, range) in [
            ("minecraft:villages", 10),
            ("minecraft:pillager_outposts", 10),
            ("minecraft:small_grid", 7),
        ] {
            for sx in (-60..=60).step_by(7) {
                for sz in (-60..=60).step_by(7) {
                    assert_eq!(
                        state.has_structure_chunk_in_range_cached(set_id, sx, sz, range),
                        brute_force(set_id, sx, sz, range),
                        "mismatch for {set_id} at ({sx},{sz}) r={range}"
                    );
                }
            }
        }
    }
}
