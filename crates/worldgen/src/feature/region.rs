//! `server/level/WorldGenRegion` subset over proto chunks: the 3×3
//! (`ChunkStep.blockStateWriteRadius` = 1 for `ChunkStatus.FEATURES`) region
//! features read and write through.
//!
//! Heightmaps: `ProtoChunk.setBlockState` primes and then updates the
//! persisted-status heightmap set (`ProtoChunk`). During
//! `FEATURES` the persisted status is `CARVERS`, whose `heightmapsAfter` is
//! `FINAL_HEIGHTMAPS` = `{OCEAN_FLOOR, WORLD_SURFACE, MOTION_BLOCKING,
//! MOTION_BLOCKING_NO_LEAVES}` (`ChunkStatus`) — the two
//! `*_WG` maps are *not* touched by feature writes (they keep the surface
//! stage values), and `ChunkAccess.getHeight` checks `keepAfterWorldgen`
//! before priming a missing map (`ChunkAccess`,
//! `Heightmap`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::biome_manager::BiomeManager;
use crate::biome_source::BiomeSource;
use crate::chunk::ProtoChunkSections;
use crate::climate::Sampler;
use crate::feature::blocks::{fluid_state_of, post_process_pos, FluidState, HeightmapType};
use crate::feature::{FeatureLevel, WorldgenContext};
use crate::structure::world::{GeneratedEntity, StructureLevel};

/// `WorldGenRegion`'s construction-time random (`WorldGenRegion`):
/// `randomState.getOrCreateRandomFactory(WORLDGEN_REGION_RANDOM).at(
/// center.getPos().getWorldPosition())` — `getWorldPosition()` is
/// `(minBlockX, 0, minBlockZ)` (`ChunkPos`).
pub fn region_random_for(seed: i64, center: (i32, i32), use_legacy: bool) -> mc_random::RandomSource {
    let factory = crate::random_state::RandomState::random_factory_for(
        "minecraft:worldgen_region_random",
        seed,
        use_legacy,
    );
    factory.at(center.0 << 4, 0, center.1 << 4)
}

/// One chunk of a decoration region: the proto-chunk sections plus the live
/// heightmaps the feature writes maintain.
#[derive(Clone)]
pub struct FeatureChunk {
    pub sections: ProtoChunkSections,
    pub heightmaps: LiveHeightmaps,
    /// `ProtoChunk.blockEntities` (`ProtoChunk`): explicit BE
    /// compounds written during generation — structure loot chests,
    /// dispensers, spawner `SpawnData`. Absent entries for BE-hosting blocks
    /// are created on demand (`WorldGenRegion.getBlockEntity`'s
    /// `EntityBlock.newBlockEntity` path) when a piece fetches one.
    pub block_entities: rustc_hash::FxHashMap<BlockPos, mc_nbt::Compound>,
    /// `ProtoChunk.entities` (`ProtoChunk`): entities structure
    /// pieces add during generation (`addFreshEntity`); instantiated when the
    /// chunk becomes resident.
    pub entities: Vec<crate::structure::world::GeneratedEntity>,
    /// `ChunkAccess` structure starts + references (W9: the live generator's
    /// per-chunk structure data; the features pass reads the reference map to
    /// resolve the starts it places).
    pub structure: crate::structure::GenStructureChunk,
    /// Leaves whose vanilla `LeavesBlock.updateShape` scheduled a block tick
    /// (`FeatureLevel::schedule_leaf_tick`), in scheduling order. The tick is
    /// what recomputes their `distance` after generation.
    pub pending_leaf_ticks: Vec<BlockPos>,
    /// Fluid positions whose vanilla `scheduleTick(pos, fluid, 0)` ran in this chunk, in scheduling order
    /// (`SpringFeature`, `GeodeFeature`, `StructurePiece`). The fluid is read from the
    /// proto when the chunk is installed.
    pub pending_fluid_ticks: Vec<BlockPos>,
}

impl FeatureChunk {
    pub fn new(sections: ProtoChunkSections) -> Self {
        let heightmaps = LiveHeightmaps::new(sections.min_y, sections.height);
        Self {
            sections,
            heightmaps,
            block_entities: rustc_hash::FxHashMap::default(),
            entities: Vec::new(),
            structure: crate::structure::GenStructureChunk::default(),
            pending_leaf_ticks: Vec::new(),
            pending_fluid_ticks: Vec::new(),
        }
    }

    /// `ChunkAccess.getBlockEntity` (`ChunkAccess:...`).
    pub fn block_entity(&self, pos: BlockPos) -> Option<&mc_nbt::Compound> {
        self.block_entities.get(&pos)
    }

    /// `LevelWriter.setBlockEntity` — store a BE compound at `pos`.
    pub fn set_block_entity(&mut self, pos: BlockPos, tag: mc_nbt::Compound) {
        self.block_entities.insert(pos, tag);
    }

    /// `WorldGenRegion.getBlockEntity`'s create-on-demand half
    /// (`WorldGenRegion`): a BE-hosting block with no stored
    /// compound gets a fresh `EntityBlock.newBlockEntity` — for a proto chunk
    /// that is the `{id, x, y, z}` skeleton (`BlockEntity`'s constructor state).
    pub fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut mc_nbt::Compound> {
        if !self.block_entities.contains_key(&pos) {
            let state = self.sections.get(
                (pos.x & 15) as usize,
                pos.y,
                (pos.z & 15) as usize,
            );
            if !state.physics().has_block_entity {
                return None;
            }
            let be = state.block().block_entity_type().unwrap_or("");
            if be.is_empty() {
                return None;
            }
            let mut tag = mc_nbt::Compound::new();
            tag.insert("id", mc_nbt::Tag::String(be.to_string()));
            tag.insert("x", mc_nbt::Tag::Int(pos.x));
            tag.insert("y", mc_nbt::Tag::Int(pos.y));
            tag.insert("z", mc_nbt::Tag::Int(pos.z));
            self.block_entities.insert(pos, tag);
        }
        self.block_entities.get_mut(&pos)
    }
}

/// The `Heightmap.Types.keepAfterWorldgen()` set (`ChunkStatus.FINAL_HEIGHTMAPS`,
/// `ChunkStatus`) — four 256-column maps kept per chunk.
#[derive(Clone)]
pub struct LiveHeightmaps {
    min_y: i32,
    /// `[WORLD_SURFACE, OCEAN_FLOOR, MOTION_BLOCKING, MOTION_BLOCKING_NO_LEAVES]`,
    /// each `min_y`-based first-available Y like `Heightmap.getFirstAvailable`
    /// (`Heightmap`). `PRIMED[i]` marks maps that exist on the
    /// vanilla chunk; a missing one is primed on first read/write
    /// (`ChunkAccess`, `ProtoChunk`).
    data: [[i32; 256]; 4],
    primed: [bool; 4],
    all_primed: bool,
}

const LIVE_MAPS: [HeightmapType; 4] = [
    HeightmapType::OceanFloor,
    HeightmapType::WorldSurface,
    HeightmapType::MotionBlocking,
    HeightmapType::MotionBlockingNoLeaves,
];

fn live_index(map: HeightmapType) -> Option<usize> {
    LIVE_MAPS.iter().position(|m| *m == map)
}

impl LiveHeightmaps {
    pub fn new(min_y: i32, height: i32) -> Self {
        let _ = height;
        Self {
            min_y,
            data: [[min_y; 256]; 4],
            primed: [false; 4],
            all_primed: false,
        }
    }

    /// The raw state for the cache's packed image: `min_y`, the primed flags
    /// and the four 256-column maps, in [`Self::from_raw_parts`]'s order.
    pub fn raw_parts(&self) -> (i32, [bool; 4], &[[i32; 256]; 4]) {
        (self.min_y, self.primed, &self.data)
    }

    /// Rebuilds the state that [`Self::raw_parts`] returned.
    pub fn from_raw_parts(min_y: i32, primed: [bool; 4], data: [[i32; 256]; 4]) -> Self {
        let all_primed = primed.iter().all(|&p| p);
        Self { min_y, data, primed, all_primed }
    }

    /// `Heightmap.primeHeightmaps` (`Heightmap`) for one map:
    /// scan each column from the top for the first matching block.
    fn prime(&mut self, index: usize, chunk: &ProtoChunkSections) {
        let type_ = LIVE_MAPS[index];
        let Some(top_sec) = chunk.highest_non_empty_section() else {
            self.data[index].fill(self.min_y);
            self.primed[index] = true;
            return;
        };
        let sections = chunk.raw_sections();
        let air_raw = BlockState::AIR.0;
        let min_y = self.min_y;
        for z in 0..16usize {
            let z_off = z << 4;
            for x in 0..16usize {
                let col_off = z_off | x;
                let mut value = min_y;
                'scan: for sec_i in (0..=top_sec).rev() {
                    let Some(sec) = sections[sec_i].as_deref() else {
                        continue;
                    };
                    let base_y = min_y + ((sec_i as i32) << 4);
                    for ly in (0..16usize).rev() {
                        let raw = sec[(ly << 8) | col_off];
                        if raw != air_raw && type_.is_opaque(BlockState(raw)) {
                            value = base_y + ly as i32 + 1;
                            break 'scan;
                        }
                    }
                }
                self.data[index][x + z_off] = value;
            }
        }
        self.primed[index] = true;
    }

    /// `ChunkAccess.getHeight` (`ChunkAccess`): prime on demand.
    pub fn get_or_prime(
        &mut self,
        map: HeightmapType,
        chunk: &ProtoChunkSections,
        local_x: usize,
        local_z: usize,
    ) -> i32 {
        let index = live_index(map)
            .unwrap_or_else(|| panic!("heightmap {map:?} is not a live heightmap"));
        if !self.primed[index] {
            self.prime(index, chunk);
        }
        self.data[index][local_x + (local_z << 4)]
    }

    /// Read-only equivalent of [`Self::get_or_prime`]: returns the cached heightmap
    /// value when already primed, or scans just `(local_x, local_z)` from the top
    /// non-empty section without mutating cache state.
    pub fn get_readonly(
        &self,
        map: HeightmapType,
        chunk: &ProtoChunkSections,
        local_x: usize,
        local_z: usize,
    ) -> i32 {
        let index = live_index(map)
            .unwrap_or_else(|| panic!("heightmap {map:?} is not a live heightmap"));
        if self.primed[index] {
            return self.data[index][local_x + (local_z << 4)];
        }
        let Some(top_sec) = chunk.highest_non_empty_section() else {
            return self.min_y;
        };
        let sections = chunk.raw_sections();
        let air_raw = BlockState::AIR.0;
        let col_off = (local_z << 4) | local_x;
        for sec_i in (0..=top_sec).rev() {
            let Some(sec) = sections[sec_i].as_deref() else {
                continue;
            };
            let base_y = self.min_y + ((sec_i as i32) << 4);
            for ly in (0..16usize).rev() {
                let raw = sec[(ly << 8) | col_off];
                if raw != air_raw && map.is_opaque(BlockState(raw)) {
                    return base_y + ly as i32 + 1;
                }
            }
        }
        self.min_y
    }

    /// `Heightmap.update` (`Heightmap`) — the same incremental
    /// rule the surface stage's `ProtoChunkSections::set_surface_block` uses.
    pub fn update(
        &mut self,
        index: usize,
        chunk: &ProtoChunkSections,
        local_x: usize,
        local_z: usize,
        y: i32,
        state: BlockState,
    ) {
        let type_ = LIVE_MAPS[index];
        let is_opaque = type_.is_opaque(state);
        let col = local_x + (local_z << 4);
        let first_available = self.data[index][col];
        let new_value = if y <= first_available - 2 {
            return;
        } else if is_opaque {
            if y >= first_available {
                y + 1
            } else {
                return;
            }
        } else if first_available - 1 == y {
            let mut found = self.min_y;
            let mut scan = y - 1;
            while scan >= self.min_y {
                if type_.is_opaque(chunk.get(local_x, scan, local_z)) {
                    found = scan + 1;
                    break;
                }
                scan -= 1;
            }
            found
        } else {
            return;
        };
        self.data[index][col] = new_value;
    }

    /// `ProtoChunk.setBlockState`'s heightmap block (`ProtoChunk`):
    /// prime every map that does not exist yet in a SINGLE fused top-down scan
    /// using `HeightmapType::opaque_mask` (up to 4× fewer section/block reads).
    #[inline(always)]
    fn prime_missing(&mut self, chunk: &ProtoChunkSections) {
        if self.all_primed {
            return;
        }
        self.prime_missing_cold(chunk);
    }

    fn prime_missing_cold(&mut self, chunk: &ProtoChunkSections) {
        const LIVE_HBITS: [u8; 4] = [
            1u8 << (HeightmapType::OceanFloor as u8),
            1u8 << (HeightmapType::WorldSurface as u8),
            1u8 << (HeightmapType::MotionBlocking as u8),
            1u8 << (HeightmapType::MotionBlockingNoLeaves as u8),
        ];
        let mut need_hmask = 0u8;
        let mut need_count = 0usize;
        let mut single_idx = 0usize;
        for i in 0..4 {
            if !self.primed[i] {
                need_hmask |= LIVE_HBITS[i];
                need_count += 1;
                single_idx = i;
            }
        }
        if need_count == 0 {
            self.all_primed = true;
            return;
        }
        if need_count == 1 {
            self.prime(single_idx, chunk);
            self.all_primed = true;
            return;
        }
        let min_y = self.min_y;
        let Some(top_sec) = chunk.highest_non_empty_section() else {
            for i in 0..4 {
                if !self.primed[i] {
                    self.data[i].fill(min_y);
                    self.primed[i] = true;
                }
            }
            self.all_primed = true;
            return;
        };
        let sections = chunk.raw_sections();
        let air_raw = BlockState::AIR.0;
        let p0 = self.primed[0];
        let p1 = self.primed[1];
        let p2 = self.primed[2];
        let p3 = self.primed[3];
        for z in 0..16usize {
            let z_off = z << 4;
            for x in 0..16usize {
                let col_off = z_off | x;
                let mut rem = need_hmask;
                let mut v0 = min_y;
                let mut v1 = min_y;
                let mut v2 = min_y;
                let mut v3 = min_y;
                'scan: for sec_i in (0..=top_sec).rev() {
                    let Some(sec) = sections[sec_i].as_deref() else {
                        continue;
                    };
                    let base_y = min_y + ((sec_i as i32) << 4);
                    for ly in (0..16usize).rev() {
                        let raw = sec[(ly << 8) | col_off];
                        if raw != air_raw {
                            let om = HeightmapType::opaque_mask(BlockState(raw));
                            let hit = om & rem;
                            if hit != 0 {
                                let y1 = base_y + ly as i32 + 1;
                                if (hit & LIVE_HBITS[0]) != 0 {
                                    v0 = y1;
                                }
                                if (hit & LIVE_HBITS[1]) != 0 {
                                    v1 = y1;
                                }
                                if (hit & LIVE_HBITS[2]) != 0 {
                                    v2 = y1;
                                }
                                if (hit & LIVE_HBITS[3]) != 0 {
                                    v3 = y1;
                                }
                                rem &= !hit;
                                if rem == 0 {
                                    break 'scan;
                                }
                            }
                        }
                    }
                }
                if !p0 {
                    self.data[0][col_off] = v0;
                }
                if !p1 {
                    self.data[1][col_off] = v1;
                }
                if !p2 {
                    self.data[2][col_off] = v2;
                }
                if !p3 {
                    self.data[3][col_off] = v3;
                }
            }
        }
        self.primed = [true; 4];
        self.all_primed = true;
    }

    /// `Heightmap.primeHeightmaps(chunk, FINAL_HEIGHTMAPS)`
    /// (`ChunkStatusTasks` runs it at `generateFeatures`
    /// start): materialise every map now.
    pub fn prime_all(&mut self, chunk: &ProtoChunkSections) {
        self.prime_missing(chunk);
    }

    /// Read a primed map without priming (`ChunkAccess.getHeight` fast path
    /// once the caller primed the region). Panics if the map was never
    /// primed — callers prime before entering a read-only region view.
    pub fn primed_value(&self, map: HeightmapType, local_x: usize, local_z: usize) -> i32 {
        let index = live_index(map)
            .unwrap_or_else(|| panic!("heightmap {map:?} is not a live heightmap"));
        assert!(self.primed[index], "heightmap {map:?} not primed");
        self.data[index][local_x + (local_z << 4)]
    }

    /// The whole 256-column map when primed (`None` = not materialised). The
    /// live generator's platform layer packs it into the chunk's heightmap
    /// storage (`Heightmap.setRawData`).
    pub fn primed_values(&self, map: HeightmapType) -> Option<&[i32; 256]> {
        let index = live_index(map)?;
        self.primed[index].then(|| &self.data[index])
    }

    /// The heightmap half of a block write into a finished chunk: call after
    /// `ProtoChunkSections::set` for the same cell (the order
    /// `WorldGenRegion.setBlock` uses). For offline write-backs, such as the
    /// promotion replay's results in the worldgen diff harness.
    pub fn maintain_after_write(
        &mut self,
        chunk: &ProtoChunkSections,
        local_x: usize,
        local_z: usize,
        y: i32,
        state: BlockState,
    ) {
        self.update_all(chunk, local_x, local_z, y, state);
    }

    fn update_all(
        &mut self,
        chunk: &ProtoChunkSections,
        local_x: usize,
        local_z: usize,
        y: i32,
        state: BlockState,
    ) {
        for index in 0..LIVE_MAPS.len() {
            self.update(index, chunk, local_x, local_z, y, state);
        }
    }
}

/// Chunk storage behind a decoration region
/// (`StaticCache2D<GenerationChunkHolder>`, `WorldGenRegion`).
/// The 3×3 neighbourhood of the center chunk must be present.
pub trait RegionChunks {
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool;
    fn chunk(&self, chunk_x: i32, chunk_z: i32) -> &FeatureChunk;
    fn chunk_mut(&mut self, chunk_x: i32, chunk_z: i32) -> &mut FeatureChunk;

    /// Optional direct 3×3 pointer table ordered `(dz + 1) * 3 + (dx + 1)` for `dx, dz in -1..=1`
    /// around `(center_x, center_z)` (`EG3`). When returned, `FeatureRegion` bypasses `&mut dyn
    /// RegionChunks` virtual dispatch for all in-region chunk accesses without touching `self.source`
    /// until `FeatureRegion` is dropped or consumed.
    fn direct_3x3_ptrs(&mut self, _center_x: i32, _center_z: i32) -> Option<[*mut FeatureChunk; 9]> {
        None
    }
}

/// Read-only access to chunks **outside** the 3×3 decoration region.
/// `WorldGenRegion.getChunk(x, z, EMPTY)` allows reads out to the step's
/// `directDependencies` radius (r8 for `STRUCTURE_STARTS`; only *writes* are
/// clipped to `blockStateWriteRadius` = 1, `WorldGenRegion,
/// 250-272`), and structure pieces routinely read heights of chunks beyond
/// the decorated 3×3 (a piece 40 blocks from its start chunk).
///
/// The live generator implements this over its proto-chunk cache; the diff
/// harness passes `None` (its region is exactly the 3×3 it generated).
pub trait OuterReads {
    /// `WorldGenRegion.getBlockState` outside the region: `AIR` when the
    /// chunk is absent or has no blocks yet (vanilla's ProtoChunk at
    /// `STRUCTURE_STARTS` reads as air).
    fn block_state(&self, pos: BlockPos) -> BlockState;
    /// `LevelReader.getHeight(type, x, z)` outside the region.
    fn height(&self, ty: HeightmapType, x: i32, z: i32) -> i32;
    /// `WorldGenRegion.addFreshEntity` for a piece position outside the
    /// region (`ServerLevelAccessor.addFreshEntity` writes to the *entity's*
    /// chunk, any status).
    fn add_entity(&self, chunk: (i32, i32), entity: GeneratedEntity);
    /// `LevelHeightAccessor.getMinY` of the outer world.
    fn min_y(&self) -> i32;
}

/// Failure of one chunk's decoration pass — the port's counterpart of the
/// `ReportedException` vanilla's `WorldGenRegion.getChunk` throws when a
/// feature reaches outside its region (`WorldGenRegion`).
///
/// Recorded instead of panicking so a live server can log the failure and keep
/// the (partially decorated) chunk; the acceptance harness reports it as a
/// decoration error rather than a crash.
#[derive(Clone, Debug)]
pub struct DecorationError {
    /// The `placed_feature` id being placed when the error was recorded.
    pub feature: Option<String>,
    /// Center chunk of the decoration pass.
    pub center: (i32, i32),
    /// Requested chunk coordinates.
    pub requested: (i32, i32),
}

impl std::fmt::Display for DecorationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Requested chunk unavailable during world generation: [{}, {}] outside {}x{} region (center [{}, {}]",
            self.requested.0,
            self.requested.1,
            3,
            3,
            self.center.0,
            self.center.1
        )?;
        match &self.feature {
            Some(id) => write!(f, ", feature {id})"),
            None => write!(f, ")"),
        }
    }
}

impl std::error::Error for DecorationError {}

/// `WorldGenRegion` (`WorldGenRegion`) for the features stage.
pub struct FeatureRegion<'a, 'b, 'c> {
    pub center_x: i32,
    pub center_z: i32,
    pub worldgen: WorldgenContext,
    /// `generatingStep.blockStateWriteRadius()` for `ChunkStatus.FEATURES`
    /// (`WorldGenRegion`) — 1 chunk.
    write_radius: i32,
    /// Cached level build-height bounds from the center chunk (avoids repeated vtable lookups).
    level_min_y: i32,
    level_height: i32,
    /// Optional direct 3×3 chunk pointers from `source.direct_3x3_ptrs` (`EG3`).
    /// While `Some`, `self.source` is never dereferenced until `into_source` drops `self`.
    direct: Option<[*mut FeatureChunk; 9]>,
    source: &'a mut dyn RegionChunks,
    biome_manager: BiomeManager<'b>,
    /// `WorldGenRegion.random` (`WorldGenRegion`):
    /// `getOrCreateRandomFactory(WORLDGEN_REGION_RANDOM).at(center.getPos().getWorldPosition())`.
    /// `StructureLevel.random()` hands this to pieces.
    pub region_random: mc_random::RandomSource,
    /// `WorldGenRegion.getSeed` (`getSeed()` → `level.getSeed()`).
    seed: i64,
    /// Reads outside the 3×3 (see [`OuterReads`]).
    outer: Option<&'a dyn OuterReads>,
    /// The runtime worldgen data (W11) when the world has datapack packs —
    /// the structure-pool feature path reads the overlay's feature registry
    /// and climates through [`Self::worldgen_data`].
    data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
    /// First out-of-region access of this pass (`None` = none). Recorded
    /// instead of panicking — see [`DecorationError`].
    error: std::cell::RefCell<Option<DecorationError>>,
    /// `placed_feature` id currently being placed (set by `decoration.rs`),
    /// reported by [`Self::error`] when a feature leaves the region.
    current_feature: std::cell::Cell<Option<&'c str>>,
    /// `Block.updateFromNeighbourShapes` host (see
    /// [`crate::structure::world::ShapeUpdater`]); `None` = deferred
    /// postprocessing marks (unit-test levels).
    shape_updater: Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>>,
    /// The 3×3 chunks decorated before this pass as a 9-bit mask (`bit (dz+1)*3 + (dx+1)`),
    /// when the light model is on (see [`Self::set_decorated_before`]). `None`: every column
    /// answers lit (the light term passes).
    decorated_before: Option<u16>,
    /// Reused 4×4×4 Voronoi zoom memo for `get_biome` (avoids rebuilding per biome query).
    zoom_memo: std::cell::Cell<crate::biome_manager::ZoomFiddleMemo>,
    /// True only when the opt-in Experimental `Turbo` worldgen profile is active.
    turbo_mode: bool,
}

impl<'a, 'b, 'c> FeatureRegion<'a, 'b, 'c> {
    /// Records a worldgen fluid tick on the chunk that holds `pos` (see `FeatureChunk::pending_fluid_ticks`).
    fn record_pending_fluid_tick(&mut self, pos: BlockPos) {
        let (cx, cz) = (pos.x >> 4, pos.z >> 4);
        if self.in_region(cx, cz) {
            self.chunk_at_mut(cx, cz).pending_fluid_ticks.push(pos);
        }
    }

    #[inline(always)]
    fn chunk_at(&self, chunk_x: i32, chunk_z: i32) -> &FeatureChunk {
        if let Some(ptrs) = &self.direct {
            let slot = ((chunk_z - self.center_z + 1) * 3 + (chunk_x - self.center_x + 1)) as usize;
            // SAFETY: `ptrs` holds 9 disjoint `*mut FeatureChunk` valid for `'a`; `&self`
            // prevents concurrent mutable access.
            unsafe { &*ptrs[slot] }
        } else {
            self.source.chunk(chunk_x, chunk_z)
        }
    }

    #[inline(always)]
    fn chunk_at_mut(&mut self, chunk_x: i32, chunk_z: i32) -> &mut FeatureChunk {
        if let Some(ptrs) = &self.direct {
            let slot = ((chunk_z - self.center_z + 1) * 3 + (chunk_x - self.center_x + 1)) as usize;
            // SAFETY: `ptrs` holds 9 disjoint `*mut FeatureChunk` valid for `'a`; `&mut self`
            // guarantees exclusive access.
            unsafe { &mut *ptrs[slot] }
        } else {
            self.source.chunk_mut(chunk_x, chunk_z)
        }
    }

    pub fn new(
        source: &'a mut dyn RegionChunks,
        center: (i32, i32),
        worldgen: WorldgenContext,
        biome_source: &'b BiomeSource,
        sampler: &'b Sampler,
    ) -> Self {
        Self::new_with_outer(source, center, worldgen, biome_source, sampler, None, None)
    }

    /// [`Self::new`] plus the r8 read source (`WorldGenRegion.getChunk`'s
    /// wider read radius) and the runtime worldgen data (W11).
    pub fn new_with_outer(
        source: &'a mut dyn RegionChunks,
        center: (i32, i32),
        worldgen: WorldgenContext,
        biome_source: &'b BiomeSource,
        sampler: &'b Sampler,
        outer: Option<&'a dyn OuterReads>,
        data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
    ) -> Self {
        let biome_manager = BiomeManager::for_seed(biome_source, sampler, worldgen.seed);
        let region_random = region_random_for(worldgen.seed, center, worldgen.use_legacy_random);
        let seed = worldgen.seed;
        let (level_min_y, level_height) = {
            let c = source.chunk(center.0, center.1);
            (c.sections.min_y, c.sections.height)
        };
        let direct = source.direct_3x3_ptrs(center.0, center.1);
        Self {
            center_x: center.0,
            center_z: center.1,
            worldgen,
            write_radius: 1,
            level_min_y,
            level_height,
            direct,
            source,
            biome_manager,
            region_random,
            seed,
            outer,
            data,
            error: std::cell::RefCell::new(None),
            current_feature: std::cell::Cell::new(None),
            shape_updater: None,
            decorated_before: None,
            zoom_memo: std::cell::Cell::new(crate::biome_manager::ZoomFiddleMemo::default()),
            turbo_mode: false,
        }
    }

    /// Install the `Block.updateFromNeighbourShapes` host for this pass
    /// (`StructureTemplate.placeInWorld`'s per-piece shape pass,
    /// `StructureTemplate`).
    pub fn set_shape_updater(
        &mut self,
        shape_updater: Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>>,
    ) {
        self.shape_updater = shape_updater;
    }

    /// Install the light model of this pass: the chunks of the 3×3 that were decorated before it
    /// encoded as a 9-bit mask (`bit (dz + 1) * 3 + (dx + 1)`). `None` = no light term modelled
    /// (every column answers lit).
    pub fn set_decorated_before(&mut self, decorated_before: Option<u16>) {
        self.decorated_before = decorated_before;
    }

    /// Enable or disable experimental `Turbo` feature fast paths for this pass.
    pub fn set_turbo_mode(&mut self, turbo: bool) {
        self.turbo_mode = turbo;
    }

    /// True when experimental `Turbo` feature fast paths are enabled for this pass.
    #[inline]
    pub fn is_turbo_mode(&self) -> bool {
        self.turbo_mode
    }

    /// Recovers the backing store (the center chunk's writes are already in it).
    pub fn into_source(self) -> &'a mut dyn RegionChunks {
        self.source
    }

    /// `WorldGenRegion.getCenter()` (`WorldGenRegion`).
    pub fn get_center(&self) -> (i32, i32) {
        (self.center_x, self.center_z)
    }

    /// The `placed_feature` whose `Feature.place` is currently running; the id
    /// is recorded with [`Self::error`] when the feature leaves the region.
    /// Set by `decoration.rs` around each feature (borrowed from the registry,
    /// so no allocation): `None` clears it.
    pub fn set_current_feature(&self, id: Option<&'c str>) {
        self.current_feature.set(id);
    }

    /// Whether an out-of-region access has been recorded (see
    /// [`DecorationError`]). `apply_biome_decoration` stops the pass at the
    /// next feature boundary and reports it.
    pub fn has_error(&self) -> bool {
        self.error.borrow().is_some()
    }

    /// The recorded out-of-region access, if any.
    pub fn error(&self) -> Option<DecorationError> {
        self.error.borrow().clone()
    }

    /// Record the first out-of-region chunk access of this pass. Vanilla's
    /// `WorldGenRegion.getChunk` throws a `ReportedException` here; the port
    /// records it so the caller can log and keep the partially decorated
    /// chunk instead of crashing a live server (`apply_biome_decoration`).
    fn record_out_of_region(&self, chunk_x: i32, chunk_z: i32) {
        let mut slot = self.error.borrow_mut();
        if slot.is_none() {
            *slot = Some(DecorationError {
                feature: self.current_feature.get().map(String::from),
                center: (self.center_x, self.center_z),
                requested: (chunk_x, chunk_z),
            });
        }
    }

    /// Whether a chunk coordinate is inside the `WorldGenRegion.getChunk`
    /// radius (`WorldGenRegion`).
    fn in_region(&self, chunk_x: i32, chunk_z: i32) -> bool {
        (chunk_x - self.center_x).abs() <= self.write_radius
            && (chunk_z - self.center_z).abs() <= self.write_radius
    }

    /// `WorldGenRegion.getChunk(x, z)`: the chunk, or `None` (recording the
    /// error) when it is outside the 3×3 region.
    #[inline(always)]
    fn try_chunk_at(&self, chunk_x: i32, chunk_z: i32) -> Option<&FeatureChunk> {
        if !self.in_region(chunk_x, chunk_z) {
            self.record_out_of_region(chunk_x, chunk_z);
            return None;
        }
        Some(self.chunk_at(chunk_x, chunk_z))
    }

    #[inline(always)]
    fn try_chunk_at_mut(&mut self, chunk_x: i32, chunk_z: i32) -> Option<&mut FeatureChunk> {
        if !self.in_region(chunk_x, chunk_z) {
            self.record_out_of_region(chunk_x, chunk_z);
            return None;
        }
        Some(self.chunk_at_mut(chunk_x, chunk_z))
    }

    /// `WorldGenRegion.ensureCanWrite` (`WorldGenRegion`): the
    /// chunk must be within the write radius; the build-height check only
    /// applies to legacy upgrade chunks (`center.isUpgrading()`), which the
    /// proto-chunk path never is.
    #[inline(always)]
    pub fn ensure_can_write(&self, pos: BlockPos) -> bool {
        self.in_region(pos.x >> 4, pos.z >> 4)
    }

    /// `LevelHeightAccessor.getMinY` of the level the region reads.
    #[inline(always)]
    fn level_min_y(&self) -> i32 {
        self.level_min_y
    }

    /// `LevelHeightAccessor.getHeight` of the level the region reads.
    #[inline(always)]
    fn level_height(&self) -> i32 {
        self.level_height
    }

    #[inline(always)]
    pub(crate) fn writable_block_bounds(&self) -> (i32, i32, i32, i32, i32, i32) {
        let min_wx = (self.center_x - 1) << 4;
        let max_wx = ((self.center_x + 2) << 4) - 1;
        let min_wy = self.level_min_y;
        let max_wy = min_wy + self.level_height - 1;
        let min_wz = (self.center_z - 1) << 4;
        let max_wz = ((self.center_z + 2) << 4) - 1;
        (min_wx, max_wx, min_wy, max_wy, min_wz, max_wz)
    }

    #[inline(always)]
    pub(crate) fn section_in_region_opt(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        sec_idx: usize,
    ) -> Option<&[u16; 4096]> {
        self.chunk_at(chunk_x, chunk_z).sections.raw_section_opt(sec_idx)
    }

    #[inline(always)]
    pub(crate) fn section_in_region(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        sec_idx: usize,
    ) -> &[u16; 4096] {
        self.chunk_at(chunk_x, chunk_z).sections.section(sec_idx)
    }

    #[inline(always)]
    pub(crate) fn section_in_region_mut(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
        sec_idx: usize,
    ) -> &mut [u16; 4096] {
        self.chunk_at_mut(chunk_x, chunk_z).sections.section_mut(sec_idx)
    }

    /// Exact check for whether ANY biome quart in `[qx_lo..=qx_hi, qz_lo..=qz_hi]`
    /// (all lying inside the 3×3 chunks) has a biome containing `feature_index`.
    pub(crate) fn any_quart_in_xz_matches_feature(
        &self,
        qx_lo: i32,
        qx_hi: i32,
        qz_lo: i32,
        qz_hi: i32,
        registry: &crate::feature::registry::FeatureRegistry,
        feature_index: u32,
    ) -> bool {
        let cx_lo = qx_lo >> 2;
        let cx_hi = qx_hi >> 2;
        let cz_lo = qz_lo >> 2;
        let cz_hi = qz_hi >> 2;
        for cz in cz_lo..=cz_hi {
            let lqz0 = if cz == cz_lo { qz_lo & 3 } else { 0 } as usize;
            let lqz1 = if cz == cz_hi { qz_hi & 3 } else { 3 } as usize;
            for cx in cx_lo..=cx_hi {
                if !self.in_region(cx, cz) {
                    return true;
                }
                let secs = &self.chunk_at(cx, cz).sections;
                // Quick whole-chunk reject via `present_biomes_mask`.
                let (mask, overflow) = secs.present_biomes_mask();
                let mut chunk_has = false;
                for (wi, &word) in mask.iter().enumerate() {
                    let mut m = word;
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        m &= m - 1;
                        if registry.biome_has_feature(((wi << 6) | bit) as u16, feature_index) {
                            chunk_has = true;
                            break;
                        }
                    }
                    if chunk_has {
                        break;
                    }
                }
                if !chunk_has {
                    for &b in overflow {
                        if registry.biome_has_feature(b, feature_index) {
                            chunk_has = true;
                            break;
                        }
                    }
                }
                if !chunk_has {
                    continue;
                }
                let lqx0 = if cx == cx_lo { qx_lo & 3 } else { 0 } as usize;
                let lqx1 = if cx == cx_hi { qx_hi & 3 } else { 3 } as usize;
                // If this entire chunk is covered by the quart box, `chunk_has` is already exact.
                if lqx0 == 0 && lqx1 == 3 && lqz0 == 0 && lqz1 == 3 {
                    return true;
                }
                let nsec = secs.section_count();
                for si in 0..nsec {
                    let ub = secs.uniform_section_biome(si);
                    if ub != u16::MAX {
                        if registry.biome_has_feature(ub, feature_index) {
                            return true;
                        }
                    } else {
                        for qy in 0..4 {
                            for qz in lqz0..=lqz1 {
                                for qx in lqx0..=lqx1 {
                                    if registry.biome_has_feature(
                                        secs.biome_at(si, qx, qy, qz),
                                        feature_index,
                                    ) {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        false
    }

    #[inline]
    pub(crate) fn is_adjacent_to_air_direct(&self, pos: BlockPos) -> bool {
        let min_wy = self.level_min_y;
        let max_wy = min_wy + self.level_height - 1;
        let check = |x: i32, y: i32, z: i32| -> bool {
            if y < min_wy || y > max_wy {
                return true;
            }
            let cx = x >> 4;
            let cz = z >> 4;
            if self.in_region(cx, cz) {
                self.chunk_at(cx, cz)
                    .sections
                    .get((x & 15) as usize, y, (z & 15) as usize)
                    .is_air()
            } else {
                FeatureLevel::get_block_state(self, BlockPos::new(x, y, z)).is_air()
            }
        };
        check(pos.x, pos.y - 1, pos.z)
            || check(pos.x, pos.y + 1, pos.z)
            || check(pos.x, pos.y, pos.z - 1)
            || check(pos.x, pos.y, pos.z + 1)
            || check(pos.x - 1, pos.y, pos.z)
            || check(pos.x + 1, pos.y, pos.z)
    }

    /// The live heightmap of a chunk (`ChunkAccess.getHeight`,
    /// `ChunkAccess`). Outside the region vanilla throws; the
    /// error is recorded and the first-available height of an empty column
    /// (`min_y`) is returned.
    fn height(&mut self, map: HeightmapType, x: i32, z: i32) -> i32 {
        let chunk_x = x >> 4;
        let chunk_z = z >> 4;
        let level_min_y = self.level_min_y();
        let Some(chunk) = self.try_chunk_at_mut(chunk_x, chunk_z) else {
            return level_min_y;
        };
        let local_x = (x & 15) as usize;
        let local_z = (z & 15) as usize;
        if map.is_worldgen() {
            let chunk = &chunk.sections;
            return if map == HeightmapType::WorldSurfaceWg {
                chunk.world_surface_wg[local_x + (local_z << 4)]
            } else {
                chunk.ocean_floor_wg[local_x + (local_z << 4)]
            };
        }
        chunk
            .heightmaps
            .get_or_prime(map, &chunk.sections, local_x, local_z)
    }

    fn height_readonly(&self, map: HeightmapType, x: i32, z: i32) -> i32 {
        let chunk_x = x >> 4;
        let chunk_z = z >> 4;
        let level_min_y = self.level_min_y();
        let Some(chunk) = self.try_chunk_at(chunk_x, chunk_z) else {
            return level_min_y;
        };
        let local_x = (x & 15) as usize;
        let local_z = (z & 15) as usize;
        if map.is_worldgen() {
            let chunk = &chunk.sections;
            return if map == HeightmapType::WorldSurfaceWg {
                chunk.world_surface_wg[local_x + (local_z << 4)]
            } else {
                chunk.ocean_floor_wg[local_x + (local_z << 4)]
            };
        }
        chunk
            .heightmaps
            .get_readonly(map, &chunk.sections, local_x, local_z)
    }
}

impl FeatureLevel for FeatureRegion<'_, '_, '_> {
    fn region_random(&mut self) -> Option<&mut mc_random::RandomSource> {
        Some(&mut self.region_random)
    }
    fn worldgen_data(&self) -> Option<std::sync::Arc<crate::worldgen_data::WorldgenData>> {
        self.data.clone()
    }
    fn sea_level(&self) -> i32 {
        self.worldgen.sea_level
    }

    #[inline(always)]
    fn has_live_tree_shape(&self) -> bool {
        false
    }

    fn light_initialised_at(&self, pos: BlockPos) -> bool {
        match self.decorated_before {
            None => true,
            Some(mask) => {
                let dx = (pos.x >> 4) - self.center_x;
                let dz = (pos.z >> 4) - self.center_z;
                if dx == 0 && dz == 0 {
                    return false;
                }
                if (-1..=1).contains(&dx) && (-1..=1).contains(&dz) {
                    (mask & (1u16 << ((dz + 1) * 3 + (dx + 1)))) != 0
                } else {
                    false
                }
            }
        }
    }

    fn ensure_can_write(&self, pos: BlockPos) -> bool {
        FeatureRegion::ensure_can_write(self, pos)
    }

    fn get_block_state(&self, pos: BlockPos) -> BlockState {
        let chunk_x = pos.x >> 4;
        let chunk_z = pos.z >> 4;
        // Reads reach out to the step's dependency radius (r8), not just the
        // write radius: `WorldGenRegion.getChunk(x, z, EMPTY)`
        // (`WorldGenRegion`). The live generator answers those
        // from its cache (`OuterReads`); without one the access is recorded
        // (vanilla throws) and air returned.
        if !self.in_region(chunk_x, chunk_z) {
            return match self.outer {
                Some(outer) => outer.block_state(pos),
                None => {
                    self.record_out_of_region(chunk_x, chunk_z);
                    mc_data::block::BlockState::AIR
                }
            };
        }
        let chunk = self.chunk_at(chunk_x, chunk_z);
        if pos.y < self.level_min_y || pos.y >= self.level_min_y + self.level_height {
            return mc_data::block::BlockState::AIR;
        }
        chunk
            .sections
            .get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize)
    }

    fn get_fluid_state(&self, pos: BlockPos) -> FluidState {
        fluid_state_of(self.get_block_state(pos))
    }

    fn shape_updater(&self) -> Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>> {
        self.shape_updater.clone()
    }

    fn try_place_ore_fast(
        &mut self,
        random: &mut dyn crate::feature::Rng,
        config: &crate::feature::ore::OreConfiguration,
        x0: f64,
        x1: f64,
        z0: f64,
        z1: f64,
        y0: f64,
        y1: f64,
        x_start: i32,
        y_start: i32,
        z_start: i32,
        size_xz: i32,
        size_y: i32,
    ) -> Option<bool> {
        Some(crate::feature::ore::do_place_region(
            self, random, config, x0, x1, z0, z1, y0, y1, x_start, y_start, z_start, size_xz,
            size_y,
        ))
    }

    fn max_ocean_floor_wg_in_box(
        &self,
        x_min: i32,
        x_max: i32,
        z_min: i32,
        z_max: i32,
    ) -> Option<i32> {
        let cx0 = x_min >> 4;
        let cx1 = x_max >> 4;
        let cz0 = z_min >> 4;
        let cz1 = z_max >> 4;
        if !self.in_region(cx0, cz0) || !self.in_region(cx1, cz1) {
            return None;
        }
        let mut max_h = self.level_min_y;
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                let h = self.chunk_at(cx, cz).sections.max_ocean_floor_wg();
                if h > max_h {
                    max_h = h;
                }
            }
        }
        Some(max_h)
    }

    fn can_skip_freeze_top_layer(
        &mut self,
        origin: BlockPos,
        climates: &[crate::biome_source::BiomeClimate],
        sea_level: i32,
    ) -> bool {
        let cx = origin.x >> 4;
        let cz = origin.z >> 4;
        if (origin.x & 15) != 0 || (origin.z & 15) != 0 || cx != self.center_x || cz != self.center_z {
            return false;
        }
        let mut max_y = self.level_min_y;
        {
            let center = self.chunk_at_mut(cx, cz);
            center.heightmaps.prime_all(&center.sections);
            let Some(mb) = center.heightmaps.primed_values(HeightmapType::MotionBlocking) else {
                return false;
            };
            for &v in mb.iter() {
                if v > max_y {
                    max_y = v;
                }
            }
        }
        let snow_level = sea_level + 17;
        let max_cooling = if max_y > snow_level {
            (16.0f32 + (max_y - snow_level) as f32) * (0.05f32 / 40.0f32)
        } else {
            0.0f32
        };
        let threshold = 0.15f32 + max_cooling;
        let mut mask = [0u64; 4];
        for dz in -1..=1 {
            for dx in -1..=1 {
                let (m, overflow) = self.chunk_at(cx + dx, cz + dz).sections.present_biomes_mask();
                for wi in 0..4 {
                    mask[wi] |= m[wi];
                }
                for &b in overflow {
                    let Some(c) = climates.get(b as usize) else {
                        return false;
                    };
                    if c.frozen || c.temperature < threshold {
                        return false;
                    }
                }
            }
        }
        for (wi, &word) in mask.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let b = (wi << 6) | bit;
                let Some(c) = climates.get(b) else {
                    return false;
                };
                if c.frozen || c.temperature < threshold {
                    return false;
                }
            }
        }
        true
    }

    /// `ticks.scheduleTick(pos, LeavesBlock, 1)` (`LeavesBlock`):
    /// recorded on the chunk that holds the leaf, for the post-tick relaxation.
    fn schedule_leaf_tick(&mut self, pos: BlockPos) {
        let (cx, cz) = (pos.x >> 4, pos.z >> 4);
        if self.in_region(cx, cz) {
            self.chunk_at_mut(cx, cz).pending_leaf_ticks.push(pos);
        }
    }

    /// `ticks.scheduleTick(pos, fluid, 0)` (`SpringFeature`, `GeodeFeature`).
    fn schedule_fluid_tick(&mut self, pos: BlockPos) {
        self.record_pending_fluid_tick(pos);
    }

    /// `WorldGenRegion.getBlockEntity(pos)` for feature-side BE edits
    /// (`MonsterRoomFeature` → `SpawnerBlockEntity.setEntityId`): the 3×3
    /// region's proto chunk materialises/returns the compound exactly like
    /// the `StructureLevel` twin.
    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut mc_nbt::Compound> {
        let chunk_x = pos.x >> 4;
        let chunk_z = pos.z >> 4;
        if !self.in_region(chunk_x, chunk_z) {
            return None;
        }
        self.try_chunk_at_mut(chunk_x, chunk_z)
            .and_then(|chunk| chunk.block_entity_nbt_mut(pos))
    }

    /// `LevelReader.getBlockEntity(pos)`: the stored compound, if any.
    fn block_entity_nbt(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        if !self.in_region(pos.x >> 4, pos.z >> 4) {
            return None;
        }
        self.try_chunk_at(pos.x >> 4, pos.z >> 4)
            .and_then(|chunk| chunk.block_entity(pos).cloned())
    }

    /// `EntityBlock.newBlockEntity`'s `{id, x, y, z}` skeleton for a cell
    /// whose block owns a block entity but has no stored compound yet.
    fn new_block_entity_nbt(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        if !self.in_region(pos.x >> 4, pos.z >> 4) {
            return None;
        }
        let chunk = self.try_chunk_at(pos.x >> 4, pos.z >> 4)?;
        let state = chunk.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize);
        if !state.physics().has_block_entity {
            return None;
        }
        let be = state.block().block_entity_type().filter(|be| !be.is_empty())?;
        let mut tag = mc_nbt::Compound::new();
        tag.insert("id", mc_nbt::Tag::String(be.to_string()));
        tag.insert("x", mc_nbt::Tag::Int(pos.x));
        tag.insert("y", mc_nbt::Tag::Int(pos.y));
        tag.insert("z", mc_nbt::Tag::Int(pos.z));
        Some(tag)
    }

    /// `RandomizableContainer.setLootTable(ResourceKey, seed)` on the proto
    /// chunk's compound (the template / fossil adapter's no-merge arm).
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64) {
        if let Some(tag) = FeatureLevel::block_entity_nbt_mut(self, pos) {
            tag.insert("LootTable", mc_nbt::Tag::String(loot_table.to_string()));
            tag.insert("LootTableSeed", mc_nbt::Tag::Long(seed));
        }
    }

    /// `WorldGenRegion.setBlock` (`WorldGenRegion`) +
    /// `ProtoChunk.setBlockState` (`ProtoChunk`).
    #[track_caller]
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: i32) -> bool {
        let chunk_x = pos.x >> 4;
        let chunk_z = pos.z >> 4;
        if !self.in_region(chunk_x, chunk_z) {
            return false;
        }
        crate::feature::trace::write_state(pos, state);
        let min_y = self.level_min_y;
        let max_y_excl = min_y + self.level_height;
        if pos.y < min_y || pos.y >= max_y_excl {
            return false;
        }
        let chunk = self.chunk_at_mut(chunk_x, chunk_z);
        let local_x = (pos.x & 15) as usize;
        let local_z = (pos.z & 15) as usize;
        let old = chunk.sections.get(local_x, pos.y, local_z);
        chunk.sections.set(local_x, pos.y, local_z, state);
        // `LevelChunk.setBlockState`'s block-entity maintenance
        // (`LevelChunk`, `shouldChangedStateKeepBlockEntity`):
        // a block-type change drops the stored compound; a new BE block then
        // gets the `EntityBlock.newBlockEntity` skeleton — the worldgen
        // equivalents are `WorldGenRegion.getBlockEntity`'s create path and
        // `StructureTemplate`'s BE restore, both of which need the entry to
        // exist by the time a piece queries it.
        if old.block() != state.block() && old.physics().has_block_entity {
            chunk.block_entities.remove(&pos);
        }
        if state.physics().has_block_entity && !chunk.block_entities.contains_key(&pos) {
            let be = state.block().block_entity_type().unwrap_or("");
            if !be.is_empty() {
                let mut tag = mc_nbt::Compound::new();
                tag.insert("id", mc_nbt::Tag::String(be.to_string()));
                tag.insert("x", mc_nbt::Tag::Int(pos.x));
                tag.insert("y", mc_nbt::Tag::Int(pos.y));
                tag.insert("z", mc_nbt::Tag::Int(pos.z));
                chunk.block_entities.insert(pos, tag);
            }
        }
        // `ProtoChunk.setBlockState`: prime the missing heightmaps, then
        // update all of them (skip when `old` and `state` have identical
        // opacity across every heightmap type — replacing stone with ore/granite
        // cannot change any heightmap).
        chunk.heightmaps.prime_missing(&chunk.sections);
        if HeightmapType::opaque_mask(old) != HeightmapType::opaque_mask(state) {
            let (chunk, heightmaps) = (&chunk.sections, &mut chunk.heightmaps);
            heightmaps.update_all(chunk, local_x, local_z, pos.y, state);
        }
        // `(flags & 16) == 0` → post-processing mark (`WorldGenRegion`).
        if (flags & 16) == 0 {
            if let Some(mark) = post_process_pos(state, pos) {
                self.mark_pos_for_post_processing(mark);
            }
        }
        true
    }

    fn get_height(&mut self, map: HeightmapType, x: i32, z: i32) -> i32 {
        if !self.in_region(x >> 4, z >> 4) {
            let level_min_y = self.level_min_y();
            return match self.outer {
                Some(outer) => outer.height(map, x, z),
                None => level_min_y,
            };
        }
        self.height(map, x, z)
    }

    fn get_height_readonly(&self, map: HeightmapType, x: i32, z: i32) -> i32 {
        if !self.in_region(x >> 4, z >> 4) {
            let level_min_y = self.level_min_y();
            return match self.outer {
                Some(outer) => outer.height(map, x, z),
                None => level_min_y,
            };
        }
        self.height_readonly(map, x, z)
    }

    /// `LevelReader.getMinY` — the level's, not the generator's
    /// (`WorldGenRegion` delegates to `LevelHeightAccessor`).
    fn min_y(&self) -> i32 {
        self.level_min_y()
    }

    /// `LevelReader.getHeight`.
    fn height(&self) -> i32 {
        self.level_height()
    }

    /// `WorldGenRegion.markPosForPostprocessing` (`WorldGenRegion`)
    /// → `ProtoChunk.markPosForPostprocessing` (`ProtoChunk`).
    fn mark_pos_for_post_processing(&mut self, pos: BlockPos) {
        let chunk_x = pos.x >> 4;
        let chunk_z = pos.z >> 4;
        let Some(chunk) = self.try_chunk_at_mut(chunk_x, chunk_z) else {
            return;
        };
        if chunk.sections.is_inside_build_height(pos.y) {
            chunk.sections.post_processing.push((pos.x, pos.y, pos.z));
        }
    }

    /// `WorldGenRegion.getBiome` via its `BiomeManager`
    /// (`WorldGenRegion`, `BiomeManager`), resolved
    /// through `LevelReader.getNoiseBiome` (`LevelReader`): the
    /// zoomed quart's chunk answers from its stored BIOMES palette when it is
    /// in the region (`ChunkAccess.getNoiseBiome`, `ChunkAccess`),
    /// and the generator's raw source answers outside it
    /// (`getUncachedNoiseBiome`, `ServerLevel`).
    fn get_biome(&self, pos: BlockPos) -> u16 {
        // Exact fast path: `BiomeManager.getBiome` selects one of the 8 surrounding
        // quart corners `(qx0..=qx0+1, qy0..=qy0+1, qz0..=qz0+1)` where
        // `q0 = (coord - 2) >> 2`. When all 8 corners lie in uniform biome section(s)
        // of one resident chunk, every corner carries the identical biome ID so the
        // Voronoi zoom is guaranteed to return it without running 8 corner hashes.
        let qx0 = pos.x.wrapping_sub(2) >> 2;
        let qz0 = pos.z.wrapping_sub(2) >> 2;
        if (qx0 & 3) != 3 && (qz0 & 3) != 3 {
            let cx = qx0 >> 2;
            let cz = qz0 >> 2;
            if self.in_region(cx, cz) {
                let secs = &self.chunk_at(cx, cz).sections;
                let min_q = secs.min_y >> 2;
                let max_q = min_q + (secs.height >> 2) - 1;
                let raw_qy0 = pos.y.wrapping_sub(2) >> 2;
                let qy0 = raw_qy0.clamp(min_q, max_q);
                let qy1 = raw_qy0.wrapping_add(1).clamp(min_q, max_q);
                let s0 = ((qy0 - min_q) >> 2) as usize;
                let b0 = secs.uniform_section_biome(s0);
                if b0 != u16::MAX {
                    let s1 = ((qy1 - min_q) >> 2) as usize;
                    if s0 == s1 || secs.uniform_section_biome(s1) == b0 {
                        return b0;
                    }
                }
            }
        }
        let mut memo = self.zoom_memo.get();
        let (qx, qy, qz) = crate::biome_manager::zoom_quart_memo(
            &mut memo,
            self.biome_manager.zoom_seed(),
            pos.x,
            pos.y,
            pos.z,
        );
        self.zoom_memo.set(memo);
        let (chunk_x, chunk_z) = (qx >> 2, qz >> 2);
        if self.in_region(chunk_x, chunk_z) {
            self.chunk_at(chunk_x, chunk_z)
                .sections
                .get_noise_biome(qx, qy, qz)
        } else if self.direct.is_none() && self.source.has_chunk(chunk_x, chunk_z) {
            self.source
                .chunk(chunk_x, chunk_z)
                .sections
                .get_noise_biome(qx, qy, qz)
        } else {
            self.biome_manager.get_noise_biome_at_quart(qx, qy, qz)
        }
    }

    /// `WorldGenRegion.addFreshEntity` (`WorldGenLevel.addFreshEntity`) — the
    /// same insert `StructureLevel::add_fresh_entity` performs for pieces:
    /// the entity lands in its own chunk (any status in the region).
    fn add_entity(&mut self, chunk: (i32, i32), entity: GeneratedEntity) {
        self.add_generated_entity(chunk, entity);
    }
}

impl FeatureRegion<'_, '_, '_> {
    /// `LevelReader.getHeight(type, x, z)` over already-primed heightmaps —
    /// the `&self` reader `StructureLevel` needs (pieces query heights while
    /// the region is borrowed mutably elsewhere). The driver primes the 3×3
    /// maps before placement (`Heightmap.primeHeightmaps`,
    /// `ChunkStatusTasks`).
    fn height_primed(&self, map: HeightmapType, x: i32, z: i32) -> i32 {
        let level_min_y = self.level_min_y();
        if !self.in_region(x >> 4, z >> 4) {
            return match self.outer {
                Some(outer) => outer.height(map, x, z),
                None => level_min_y,
            };
        }
        let Some(chunk) = self.try_chunk_at(x >> 4, z >> 4) else {
            return level_min_y;
        };
        let local_x = (x & 15) as usize;
        let local_z = (z & 15) as usize;
        if map.is_worldgen() {
            let c = &chunk.sections;
            return if map == HeightmapType::WorldSurfaceWg {
                c.world_surface_wg[local_x + (local_z << 4)]
            } else {
                c.ocean_floor_wg[local_x + (local_z << 4)]
            };
        }
        chunk.heightmaps.primed_value(map, local_x, local_z)
    }

    /// Entity insert shared by [`StructureLevel::add_fresh_entity`] and
    /// [`FeatureLevel::add_entity`] — `ServerLevelAccessor.addFreshEntity`
    /// writes to the *entity's* chunk (any status in the region); a chunk
    /// outside the 3×3 goes through the outer read source.
    fn add_generated_entity(&mut self, chunk: (i32, i32), entity: GeneratedEntity) {
        if !self.in_region(chunk.0, chunk.1) {
            if let Some(outer) = self.outer {
                outer.add_entity(chunk, entity);
            }
            return;
        }
        if let Some(chunk) = self.try_chunk_at_mut(chunk.0, chunk.1) {
            chunk.entities.push(entity);
        }
    }
}

/// `WorldGenLevel` handed to structure pieces (`StructurePiece.postProcess`).
/// Every method mirrors `WorldGenRegion` over the same 3×3 region — the
/// decoration pass places structure pieces through the region that is
/// already held for the features (`WorldGenRegion` implements both
/// surfaces in vanilla).
impl StructureLevel for FeatureRegion<'_, '_, '_> {
    fn worldgen_data(&self) -> Option<std::sync::Arc<crate::worldgen_data::WorldgenData>> {
        self.data.clone()
    }

    fn shape_updater(&self) -> Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>> {
        self.shape_updater.clone()
    }

    fn block_state(&self, pos: BlockPos) -> BlockState {
        FeatureLevel::get_block_state(self, pos)
    }

    fn biome_at(&self, pos: BlockPos) -> u16 {
        FeatureLevel::get_biome(self, pos)
    }

    /// `WorldGenRegion.setBlock(pos, state, 2)`: `StructurePiece.placeBlock`
    /// writes with flags 2 (no neighbor updates; post-processing marks kept).
    fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
        self.set_block(pos, state, 2);
    }

    /// `ticks.scheduleTick(pos, LeavesBlock, 1)` from the template shape pass
    /// (`StructureTemplate`): stored with the proto chunk
    /// (`WorldGenRegion`) and run after promotion; recorded on
    /// the chunk that holds the leaf for the post-tick relaxation.
    fn schedule_leaf_tick(&mut self, pos: BlockPos) {
        let (cx, cz) = (pos.x >> 4, pos.z >> 4);
        if self.in_region(cx, cz) {
            self.chunk_at_mut(cx, cz).pending_leaf_ticks.push(pos);
        }
    }

    /// `level.setBlock(pos, state, updateMode)` (`StructureTemplate`,
    /// ): the caller's flags, so bit 16 suppresses the
    /// post-processing mark exactly as `WorldGenRegion.setBlock` does
    /// (`WorldGenRegion`).
    fn set_block_state_flags(&mut self, pos: BlockPos, state: BlockState, flags: i32) {
        self.set_block(pos, state, flags);
    }

    /// `level.setBlock(pos, state, 18)` (`updateMode & -2 | 16`,
    /// `StructureTemplate`): no postprocessing mark.
    fn set_block_state_no_postprocess(&mut self, pos: BlockPos, state: BlockState) {
        self.set_block(pos, state, 18);
    }

    fn fluid_state_is_empty(&self, pos: BlockPos) -> bool {
        FeatureLevel::get_fluid_state(self, pos).is_empty()
    }

    /// `WorldGenRegion.getFluidTicks().schedule(...)` (`WorldGenRegion`): queued onto the proto
    /// chunk's tick list, as `schedule_leaf_tick` does for leaves.
    fn schedule_fluid_tick(&mut self, pos: BlockPos) {
        self.record_pending_fluid_tick(pos);
    }

    fn mark_pos_for_postprocessing(&mut self, pos: BlockPos) {
        FeatureLevel::mark_pos_for_post_processing(self, pos);
    }

    fn height(&self, ty: HeightmapType, x: i32, z: i32) -> i32 {
        self.height_primed(ty, x, z)
    }

    fn min_y(&self) -> i32 {
        self.level_min_y()
    }

    fn height_span(&self) -> i32 {
        self.level_height()
    }

    fn block_entity(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        if !self.in_region(pos.x >> 4, pos.z >> 4) {
            return None;
        }
        self.try_chunk_at(pos.x >> 4, pos.z >> 4)
            .and_then(|chunk| chunk.block_entity(pos).cloned())
    }

    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut mc_nbt::Compound> {
        if !self.in_region(pos.x >> 4, pos.z >> 4) {
            return None;
        }
        self.try_chunk_at_mut(pos.x >> 4, pos.z >> 4)
            .and_then(|chunk| chunk.block_entity_nbt_mut(pos))
    }

    /// `ChestBlockEntity.setLootTable(ResourceKey, seed)`
    /// (`StructurePiece.createChest`): stored on the BE, resolved on first
    /// open.
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64) {
        if !self.in_region(pos.x >> 4, pos.z >> 4) {
            return;
        }
        let Some(chunk) = self.try_chunk_at_mut(pos.x >> 4, pos.z >> 4) else {
            return;
        };
        let Some(tag) = chunk.block_entity_nbt_mut(pos) else {
            return;
        };
        tag.insert("LootTable", mc_nbt::Tag::String(loot_table.to_string()));
        tag.insert("LootTableSeed", mc_nbt::Tag::Long(seed));
    }

    fn add_fresh_entity(
        &mut self,
        entity_type: &str,
        x: f64,
        y: f64,
        z: f64,
        nbt: Option<&mc_nbt::Compound>,
    ) {
        let chunk_x = (x.floor() as i32) >> 4;
        let chunk_z = (z.floor() as i32) >> 4;
        let entity = GeneratedEntity {
            type_id: entity_type.to_string(),
            x,
            y,
            z,
            nbt: nbt.cloned(),
        };
        self.add_generated_entity((chunk_x, chunk_z), entity);
    }

    fn seed(&self) -> i64 {
        self.seed
    }

    fn random(&mut self) -> &mut mc_random::RandomSource {
        &mut self.region_random
    }

    fn as_feature_level(&mut self) -> Option<&mut dyn FeatureLevel> {
        Some(self)
    }
}

/// A/B switch for the light model (read once per process): `WGD_NO_LIGHT` turns the term off, every column lit (the
/// pre-model answer), on the live driver path and in `worldgen-diff`.
pub fn light_model_off() -> bool {
    static OFF: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("WGD_NO_LIGHT").is_some());
    *OFF
}
