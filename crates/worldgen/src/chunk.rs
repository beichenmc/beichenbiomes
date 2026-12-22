//! `NoiseBasedChunkGenerator` chunk-status stages (`NoiseBasedChunkGenerator`):
//! `doCreateBiomes` → `doFill` → `buildSurface`, plus `ChunkAccess` /
//! `LevelChunkSection` biome palettes (`ChunkAccess`,
//! `LevelChunkSection`) and `ProtoChunk` block/heightmap output.

use mc_data::block::{state_from_name_and_props, Block, BlockState};
use serde_json::Value;
use std::sync::Arc;

use crate::aquifer::FluidPicker;
use crate::blender::Blender;
use crate::biome_source::BiomeSource;
use crate::climate::{Sampler, TargetPoint};
use crate::noise_chunk::NoiseChunk;
use crate::random_state::RandomState;
use crate::structure::beardifier::Beardifier;
use crate::surface_system::SurfaceSystem;

/// `NoiseBasedChunkGenerator.createNoiseChunk` (`NoiseBasedChunkGenerator`)
/// for one chunk: a `NoiseChunk` at the chunk's cell grid with the chunk's
/// `Beardifier.forStructuresInChunk` (`None` = the marker-only case). The
/// live generator builds one per chunk at the NOISE status and reuses it for
/// SURFACE/CARVERS, exactly like vanilla's `protoChunk.getOrCreateNoiseChunk`
/// (cached on the proto chunk).
pub fn noise_chunk_for(
    rs: &RandomState,
    settings: &NoiseGeneratorSettings,
    chunk_x: i32,
    chunk_z: i32,
    beardifier: Option<std::sync::Arc<Beardifier>>,
) -> NoiseChunk {
    noise_chunk_blended_for(rs, settings, chunk_x, chunk_z, beardifier, None)
}

/// [`noise_chunk_for`] of a chunk with its blender (`NoiseBasedChunkGenerator.createNoiseChunk`,
/// NoiseBasedChunkGenerator). `None` is the unblended chunk.
pub fn noise_chunk_blended_for(
    rs: &RandomState,
    settings: &NoiseGeneratorSettings,
    chunk_x: i32,
    chunk_z: i32,
    beardifier: Option<std::sync::Arc<Beardifier>>,
    blender: Option<Blender>,
) -> NoiseChunk {
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    NoiseChunk::new_blended(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        beardifier,
        blender,
    )
}

/// The NOISE half of `NoiseBasedChunkGenerator.doFill`
/// (`NoiseBasedChunkGenerator`) into a proto chunk whose biome
/// palette is already filled (the BIOMES status ran first,
/// `ChunkStatusTasks.generateBiomes`).
pub fn fill_blocks_into(
    noise: &mut NoiseChunk,
    settings: &NoiseGeneratorSettings,
    out: &mut ProtoChunkSections,
) {
    fill_into(noise, settings, out);
}

/// Shared read-only all-air section backing lazy unallocated sections (`FG8`).
static ZERO_SECTION: [u16; 4096] = [0u16; 4096];

#[inline]
fn alloc_zeroed_section() -> Box<[u16; 4096]> {
    let layout = std::alloc::Layout::new::<[u16; 4096]>();
    // SAFETY: `[u16; 4096]` is plain zero-initializable data.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) as *mut [u16; 4096] };
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    // SAFETY: `ptr` was allocated with `layout` for `[u16; 4096]` and zero-initialized.
    unsafe { Box::from_raw(ptr) }
}

/// Noise-stage protochunk: packed section states, per-section 4×4×4 biome
/// palettes, WORLD_SURFACE_WG / OCEAN_FLOOR_WG heightmaps and the fluid
/// post-processing marks (`ProtoChunk.setBlockState`,
/// `ProtoChunk`).
#[derive(Clone)]
pub struct ProtoChunkSections {
    /// `LevelHeightAccessor.getMinY` of the chunk's level — the section,
    /// biome-palette and heightmap arrays follow the *dimension* range
    /// (`ChunkMap.createEmptyChunk` builds the `ProtoChunk` with
    /// `this.level`, `ChunkMap`): overworld -64..320, nether/end
    /// 0..256.
    pub min_y: i32,
    /// `LevelHeightAccessor.getHeight` of the level.
    pub height: i32,
    /// `NoiseBasedChunkGenerator.getMinY`
    /// (`NoiseBasedChunkGenerator`): the noise settings'
    /// (height-accessor-clamped) bottom. The noise fill, carver y sampling
    /// and surface-rule context stay inside this band
    /// (`NoiseSettings.clampToHeightAccessor`, `NoiseSettings`),
    /// which is shorter than the level in the nether/end (0..128 under
    /// 0..256).
    pub gen_min_y: i32,
    /// `NoiseBasedChunkGenerator.getGenDepth` — `noise_settings.height`.
    pub gen_depth: i32,
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// Lazy 4096-entry sections per 16-high slice, index `(y - min_y) >> 4` (`FG8`).
    /// `None` represents an all-air (`0`) section and is allocated on first non-air write.
    sections: Vec<Option<Box<[u16; 4096]>>>,
    /// Bitmask of allocated section indices `< 32` for O(1) top-section lookup.
    allocated_mask: u32,
    /// One 64-entry biome palette per section (`PalettedContainer<Holder<Biome>>`,
    /// `Strategy` index `(y<<2|z)<<2|x` — `Strategy` with 2 bits/axis),
    /// values = synced `minecraft:worldgen/biome` ids.
    biome_sections: Vec<[u16; 64]>,
    /// Per-section uniform biome ID, or `u16::MAX` when the section has mixed biomes.
    /// Allows `FeatureRegion::get_biome` to bypass 8-corner Voronoi zoom when all 8
    /// surrounding quart corners lie in uniform section(s) of the same biome.
    section_uniform_biome: Vec<u16>,
    /// 256-bit presence mask of biome IDs `< 256` stored in `biome_sections`,
    /// maintained during `fill_biomes_from_noise` / `set_biome_quart` so
    /// decoration skips scanning all `24 × 64 = 1,536` quarts.
    present_biomes: [u64; 4],
    /// Sorted unique biome IDs `>= 256` present in `biome_sections` (empty in vanilla).
    present_biomes_overflow: Vec<u16>,
    /// `Heightmap.Types.WORLD_SURFACE_WG` first-available Y (`Heightmap`).
    pub world_surface_wg: [i32; 256],
    /// `Heightmap.Types.OCEAN_FLOOR_WG`.
    pub ocean_floor_wg: [i32; 256],
    /// `ProtoChunk.postProcessingBlocks` (`ProtoChunk`): every
    /// position marked for the promotion replay, in marking order. Marks come
    /// from `SurfaceSystem.BlockColumn.setBlock` fluids (`SurfaceSystem`,
    /// [`set_column_block`]), the carvers (`WorldCarver`), the
    /// feature and structure marks in `feature/region.rs`. `proto_to_chunk`
    /// carries them into `Chunk::post_processing`, and
    /// `beichen_world::postprocess` replays them (`LevelChunk`).
    pub post_processing: Vec<(i32, i32, i32)>,
    /// `ProtoChunk.carvingMask` (`ProtoChunk`): the carving mask
    /// built by `apply_carvers`. `None` until `generate_to_carvers` runs.
    pub carving_mask: Option<crate::carver::CarvingMask>,
}

impl ProtoChunkSections {
    /// A proto chunk whose level range is also the generation depth (the
    /// overworld: `noise_settings/overworld` -64..384 ==
    /// `dimension_type/overworld`).
    pub fn new(min_y: i32, height: i32, chunk_x: i32, chunk_z: i32) -> Self {
        Self::new_with_gen(min_y, height, min_y, height, chunk_x, chunk_z)
    }

    /// `new ProtoChunk(pos, UpgradeData.EMPTY, this.level, …)`
    /// (`ChunkMap`): the storage follows the level's height
    /// range, while the noise/surface/carver passes keep the noise settings'
    /// extent (`gen_min_y`/`gen_depth`, the level-clamped
    /// `NoiseSettings.clampToHeightAccessor`, `NoiseSettings`).
    pub fn new_with_gen(
        min_y: i32,
        height: i32,
        gen_min_y: i32,
        gen_depth: i32,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Self {
        let n = (height / 16) as usize;
        Self {
            min_y,
            height,
            gen_min_y,
            gen_depth,
            chunk_x,
            chunk_z,
            sections: vec![None; n],
            allocated_mask: 0,
            biome_sections: vec![[0; 64]; n],
            section_uniform_biome: vec![0; n],
            present_biomes: if n > 0 { [1, 0, 0, 0] } else { [0; 4] },
            present_biomes_overflow: Vec::new(),
            world_surface_wg: [min_y; 256],
            ocean_floor_wg: [min_y; 256],
            post_processing: Vec::new(),
            carving_mask: None,
        }
    }

    #[inline]
    fn section_index(&self, y: i32) -> Option<usize> {
        if y < self.min_y {
            return None;
        }
        let s = (y - self.min_y) >> 4;
        (s >= 0 && (s as usize) < self.sections.len()).then_some(s as usize)
    }

    /// PalettedContainer index `(y << 8 | z << 4 | x)` (`Strategy`).
    #[inline]
    fn pack(x: usize, y: usize, z: usize) -> usize {
        ((y << 4) | z) << 4 | x
    }

    #[inline(always)]
    pub fn get(&self, local_x: usize, y: i32, local_z: usize) -> BlockState {
        match self.section_index(y) {
            Some(s) => match &self.sections[s] {
                Some(sec) => BlockState(sec[Self::pack(local_x, (y as usize) & 15, local_z)]),
                None => BlockState::AIR,
            },
            None => BlockState::AIR,
        }
    }

    #[inline(always)]
    pub fn set(&mut self, local_x: usize, y: i32, local_z: usize, state: BlockState) {
        if let Some(s) = self.section_index(y) {
            if state.0 == 0 && self.sections[s].is_none() {
                return;
            }
            let sec = self.section_mut(s);
            sec[Self::pack(local_x, (y as usize) & 15, local_z)] = state.0;
        }
    }

    #[inline(always)]
    pub(crate) fn raw_sections(&self) -> &[Option<Box<[u16; 4096]>>] {
        &self.sections
    }

    /// Returns `Some(&[u16; 4096])` when the section was allocated (may contain non-air
    /// blocks) or `None` when guaranteed all-air (`FG8`).
    #[inline(always)]
    pub fn raw_section_opt(&self, section_y_index: usize) -> Option<&[u16; 4096]> {
        self.sections.get(section_y_index).and_then(|s| s.as_deref())
    }

    /// Number of heap-allocated sections currently held by this proto chunk.
    #[inline]
    pub fn allocated_section_count(&self) -> usize {
        if self.sections.len() <= 32 {
            self.allocated_mask.count_ones() as usize
        } else {
            self.sections.iter().filter(|s| s.is_some()).count()
        }
    }

    /// Maximum `ocean_floor_wg` across all 256 columns (L1-resident reduction, ~10 ns).
    #[inline]
    pub fn max_ocean_floor_wg(&self) -> i32 {
        let mut m = self.min_y;
        for &v in &self.ocean_floor_wg {
            if v > m {
                m = v;
            }
        }
        m
    }

    pub(crate) fn highest_non_empty_section(&self) -> Option<usize> {
        let top = if self.sections.len() <= 32 {
            if self.allocated_mask == 0 {
                return None;
            }
            (31 - self.allocated_mask.leading_zeros()) as usize
        } else {
            self.sections.len().checked_sub(1)?
        };
        for s in (0..=top).rev() {
            let Some(sec) = self.sections[s].as_deref() else {
                continue;
            };
            let mut acc = 0u64;
            for chunk in sec.chunks_exact(4) {
                acc |= (chunk[0] as u64)
                    | ((chunk[1] as u64) << 16)
                    | ((chunk[2] as u64) << 32)
                    | ((chunk[3] as u64) << 48);
            }
            if acc != 0 {
                return Some(s);
            }
        }
        None
    }

    /// `ProtoChunk.setBlockState` (`ProtoChunk`) as used by the
    /// carvers and the surface system: set the state and update the WORLDGEN
    /// heightmaps (`ChunkStatus.SURFACE.heightmapsAfter` = WORLD_SURFACE_WG +
    /// OCEAN_FLOOR_WG, `ChunkStatus`). No post-processing mark: the
    /// callers that mark do it themselves (`set_column_block`, carver.rs).
    #[inline]
    pub fn set_surface_block(&mut self, x: i32, y: i32, z: i32, state: BlockState) {
        if !self.is_inside_build_height(y) {
            return;
        }
        let lx = (x & 15) as usize;
        let lz = (z & 15) as usize;
        self.set(lx, y, lz, state);
        let col = lx + (lz << 4);
        if y >= self.world_surface_wg[col] - 1 || y >= self.ocean_floor_wg[col] - 1 {
            self.update_worldgen_heightmaps(lx, y, lz, state);
        }
    }

    /// The WORLDGEN heightmaps' half of `ProtoChunk.setBlockState` (`ProtoChunk`): call after `set` for the
    /// same cell, so every write, the surface stage's and the features' alike, keeps WORLD_SURFACE_WG and
    /// OCEAN_FLOOR_WG current. `Heightmap.update` (`Heightmap`): when the topmost matching block is
    /// removed the map scans down for the next match.
    fn update_worldgen_heightmaps(&mut self, lx: usize, y: i32, lz: usize, state: BlockState) {
        let col = lx + (lz << 4);
        self.heightmap_update_at(lx, lz, col, y, !state.is_air(), true);
        self.heightmap_update_at(lx, lz, col, y, state.physics().blocks_motion, false);
    }

    /// `Heightmap.primeHeightmaps` (`Heightmap`) for the WORLDGEN maps of a chunk whose blocks were set
    /// without a heightmap update (a stored chunk, `feature_chunk_from_stored`): each column is scanned from the top
    /// for the first matching block, `NOT_AIR` for WORLD_SURFACE_WG and the motion-blocking test for OCEAN_FLOOR_WG.
    pub fn prime_worldgen_heightmaps(&mut self) {
        let Some(top_sec) = self.highest_non_empty_section() else {
            self.world_surface_wg.fill(self.min_y);
            self.ocean_floor_wg.fill(self.min_y);
            return;
        };
        let top = (self.min_y + ((top_sec as i32 + 1) << 4) - 1).min(self.min_y + self.height - 1);
        for lz in 0..16usize {
            for lx in 0..16usize {
                let (mut ws, mut of) = (self.min_y, self.min_y);
                let (mut ws_done, mut of_done) = (false, false);
                let mut y = top;
                while y >= self.min_y && !(ws_done && of_done) {
                    let s = self.get(lx, y, lz);
                    if !ws_done && !s.is_air() {
                        ws = y + 1;
                        ws_done = true;
                    }
                    if !of_done && s.physics().blocks_motion {
                        of = y + 1;
                        of_done = true;
                    }
                    y -= 1;
                }
                let col = lx + (lz << 4);
                self.world_surface_wg[col] = ws;
                self.ocean_floor_wg[col] = of;
            }
        }
    }

    /// `SurfaceSystem.BlockColumn.setBlock` (`SurfaceSystem`): the
    /// column write of the surface rules, the eroded-badlands fill and the
    /// frozen-ocean extension. A fluid state is also marked for the promotion
    /// replay (`protoChunk.markPosForPostProcessing(columnPos)`).
    pub fn set_column_block(&mut self, x: i32, y: i32, z: i32, state: BlockState) {
        if !self.is_inside_build_height(y) {
            return;
        }
        self.set_surface_block(x, y, z, state);
        if state.physics().has_fluid {
            self.post_processing.push((x, y, z));
        }
    }

    fn heightmap_update_at(&mut self, lx: usize, lz: usize, col: usize, y: i32, opaque: bool, ws: bool) {
        let first_available = if ws {
            self.world_surface_wg[col]
        } else {
            self.ocean_floor_wg[col]
        };
        let new_value = if y <= first_available - 2 {
            return;
        } else if opaque {
            if y >= first_available {
                y + 1
            } else {
                return;
            }
        } else if first_available - 1 == y {
            let mut found = self.min_y;
            let mut scan = y - 1;
            while scan >= self.min_y {
                let s = self.get(lx, scan, lz);
                let matches = if ws { !s.is_air() } else { s.physics().blocks_motion };
                if matches {
                    found = scan + 1;
                    break;
                }
                scan -= 1;
            }
            found
        } else {
            return;
        };
        if ws {
            self.world_surface_wg[col] = new_value;
        } else {
            self.ocean_floor_wg[col] = new_value;
        }
    }

    /// `LevelHeightAccessor.isInsideBuildHeight` (`LevelHeightAccessor`).
    #[inline]
    pub fn is_inside_build_height(&self, y: i32) -> bool {
        y >= self.min_y && y < self.min_y + self.height
    }

    /// `ChunkAccess.getNoiseBiome` (`ChunkAccess`): quart-Y clamped
    /// to `quartMinY..quartMaxY`, then the stored palette at `& 3` masks.
    pub fn get_noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        palette_get_noise_biome(
            &self.biome_sections,
            self.min_y,
            self.height,
            quart_x,
            quart_y,
            quart_z,
        )
    }

    /// `LevelChunkSection.fillBiomesFromNoise`
    /// (`LevelChunkSection`) over the generation height accessor
    /// (`ChunkAccess.fillBiomesFromNoise`, `ChunkAccess`).
    pub fn fill_biomes_from_noise(&mut self, source: &BiomeSource, sampler: &Sampler, blender: Option<&Blender>) {
        self.biome_sections = fill_palette_from_noise(
            source,
            sampler,
            self.chunk_x,
            self.chunk_z,
            self.min_y,
            self.height,
            blender,
        );
        self.rebuild_present_biomes();
    }

    #[inline]
    fn record_present_biome(&mut self, biome: u16) {
        if biome < 256 {
            let idx = (biome >> 6) as usize;
            self.present_biomes[idx] |= 1u64 << (biome & 63);
        } else if !self.present_biomes_overflow.contains(&biome) {
            self.present_biomes_overflow.push(biome);
        }
    }

    pub(crate) fn rebuild_present_biomes(&mut self) {
        self.present_biomes = [0; 4];
        self.present_biomes_overflow.clear();
        self.section_uniform_biome.resize(self.biome_sections.len(), u16::MAX);
        for (si, section) in self.biome_sections.iter().enumerate() {
            let first = section[0];
            let mut uniform = first != u16::MAX;
            for &b in section {
                if b != first {
                    uniform = false;
                }
                if b < 256 {
                    self.present_biomes[(b >> 6) as usize] |= 1u64 << (b & 63);
                } else if !self.present_biomes_overflow.contains(&b) {
                    self.present_biomes_overflow.push(b);
                }
            }
            self.section_uniform_biome[si] = if uniform { first } else { u16::MAX };
        }
    }

    /// Returns the single biome ID filling `section_index` if all 64 quarts match,
    /// or `u16::MAX` when the section contains mixed biomes (or has not been rebuilt).
    #[inline(always)]
    pub fn uniform_section_biome(&self, section_index: usize) -> u16 {
        self.section_uniform_biome.get(section_index).copied().unwrap_or(u16::MAX)
    }

    /// Returns the bitmask of biome IDs `< 256` and any overflow IDs `>= 256`
    /// present in this chunk's biome palettes.
    #[inline]
    pub fn present_biomes_mask(&self) -> (&[u64; 4], &[u16]) {
        (&self.present_biomes, &self.present_biomes_overflow)
    }

    /// Publishes this chunk's palette to `shared`, where the neighbour caches of other threads find it.
    pub fn publish_biome_palette(&self, shared: &SharedBiomePalettes) {
        shared.publish(
            (self.chunk_x, self.chunk_z),
            Arc::new(CachedBiomePalette {
                sections: self.biome_sections.clone(),
                section_uniform: self.section_uniform_biome.clone(),
            }),
        );
    }

    /// Sets one biome quart of a stored chunk's palette: section index, then the quart's local x, y, z (0..4).
    /// Used to build a chunk from its stored content (`SerializableChunkData.parse`, `biome_at` for reads).
    pub fn set_biome_quart(&mut self, section_y_index: usize, x: usize, y: usize, z: usize, biome: u16) {
        self.biome_sections[section_y_index][palette_pack(x, y, z)] = biome;
        if let Some(slot) = self.section_uniform_biome.get_mut(section_y_index) {
            *slot = u16::MAX;
        }
        self.record_present_biome(biome);
    }

    /// Read one palette entry for tests (`Section.getNoiseBiome`,
    /// `LevelChunkSection`).
    pub fn biome_at(&self, section_y_index: usize, x: usize, y: usize, z: usize) -> u16 {
        self.biome_sections[section_y_index][palette_pack(x, y, z)]
    }

    pub fn biome_section(&self, section_y_index: usize) -> &[u16; 64] {
        &self.biome_sections[section_y_index]
    }

    #[inline(always)]
    pub fn section(&self, section_y_index: usize) -> &[u16; 4096] {
        self.sections[section_y_index].as_deref().unwrap_or(&ZERO_SECTION)
    }

    #[inline(always)]
    pub(crate) fn section_mut(&mut self, section_y_index: usize) -> &mut [u16; 4096] {
        if section_y_index < 32 {
            self.allocated_mask |= 1u32 << section_y_index;
        }
        self.sections[section_y_index].get_or_insert_with(alloc_zeroed_section)
    }

    #[inline(always)]
    pub(crate) fn section_index_of(&self, y: i32) -> Option<usize> {
        self.section_index(y)
    }

    pub fn section_count(&self) -> usize {
        self.sections.len()
    }
}

/// Biome-palette index `(qy << 2 | qz) << 2 | qx` (`Strategy`,
/// `createForBiomes` = 2 bits/axis).
#[inline]
fn palette_pack(x: usize, y: usize, z: usize) -> usize {
    ((y << 2) | z) << 2 | x
}

/// Read one biome palette entry for a chunk (`ChunkAccess.getNoiseBiome`,
/// `ChunkAccess`: quart-Y clamped to the chunk's quart range,
/// then `& 3` masks).
pub fn palette_get_noise_biome(
    palette: &[[u16; 64]],
    min_y: i32,
    height: i32,
    quart_x: i32,
    quart_y: i32,
    quart_z: i32,
) -> u16 {
    let quart_min_y = min_y >> 2;
    let quart_max_y = quart_min_y + (height >> 2) - 1;
    let qy = quart_y.clamp(quart_min_y, quart_max_y);
    let s = ((qy << 2) - min_y) >> 4;
    palette[s as usize][palette_pack(
        (quart_x & 3) as usize,
        (qy & 3) as usize,
        (quart_z & 3) as usize,
    )]
}

/// Fill a chunk's biome palette in vanilla order
/// (`ChunkAccess.fillBiomesFromNoise` / `LevelChunkSection.fillBiomesFromNoise`,
/// `ChunkAccess`, `LevelChunkSection`): sections
/// bottom-up, then x → y → z.
/// `ChunkGenerator.decorateBiomeResolver` (ChunkGenerator,
/// NoiseBasedChunkGenerator): a quart the blender blends takes its blended biome, every other quart
/// the noise biome.
pub fn fill_palette_from_noise(
    source: &BiomeSource,
    sampler: &Sampler,
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    height: i32,
    blender: Option<&Blender>,
) -> Vec<[u16; 64]> {
    let quart_min_x = (chunk_x << 4) >> 2;
    let quart_min_z = (chunk_z << 4) >> 2;
    let mut palette = vec![[0u16; 64]; (height / 16) as usize];
    let climate = match source {
        BiomeSource::MultiNoise(_) => Some(crate::climate::PaletteSampler::new(
            sampler, (quart_min_x, min_y >> 2, quart_min_z), (height >> 2) as usize,
        )),
        BiomeSource::TheEnd(_) => None,
    };
    for s in 0..palette.len() {
        let quart_min_y = (min_y >> 2) + ((s as i32) << 2);
        for x in 0..4usize {
            for y in 0..4usize {
                for z in 0..4usize {
                    let (qx, qy, qz) = (quart_min_x + x as i32, quart_min_y + y as i32, quart_min_z + z as i32);
                    palette[s][palette_pack(x, y, z)] = blender
                        .and_then(|b| b.blend_biome(qx, qy, qz))
                        .unwrap_or_else(|| match (source, climate.as_ref()) {
                            (BiomeSource::MultiNoise(source), Some(climate)) => {
                                source.get_noise_biome_target(climate.sample(qx, qy, qz))
                            }
                            _ => source.get_noise_biome(qx, qy, qz, sampler),
                        });
                }
            }
        }
    }
    palette
}

/// The biome palette of a stored chunk in the layout of [`fill_palette_from_noise`]: each quart's noise biome, read
/// from the stored content (`ChunkAccess.getNoiseBiome`). Chunk `(chunk_x, chunk_z)`, the level's `min_y`/`height`.
pub fn stored_biome_palette(
    content: &dyn crate::blending::OldChunk,
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    height: i32,
) -> Vec<[u16; 64]> {
    let quart_min_x = (chunk_x << 4) >> 2;
    let quart_min_z = (chunk_z << 4) >> 2;
    let mut palette = vec![[0u16; 64]; (height / 16) as usize];
    for s in 0..palette.len() {
        let quart_min_y = (min_y >> 2) + ((s as i32) << 2);
        for x in 0..4usize {
            for y in 0..4usize {
                for z in 0..4usize {
                    palette[s][palette_pack(x, y, z)] = content.noise_biome(
                        quart_min_x + x as i32,
                        quart_min_y + y as i32,
                        quart_min_z + z as i32,
                    );
                }
            }
        }
    }
    palette
}

/// A memo whose entries can be computed again: an evicted entry is recomputed by its caller to the same value. Entries
/// live in the young generation; when it reaches `capacity` it becomes the old one and the previous old generation is
/// dropped. A hit in the old generation moves the entry back to the young one, so an entry in use survives the rotation.
/// At most `2 × capacity` entries are held, however many keys a walk touches.
pub(crate) struct GenerationalMemo<K, V> {
    young: rustc_hash::FxHashMap<K, V>,
    old: rustc_hash::FxHashMap<K, V>,
    capacity: usize,
}

/// Entries per generation of a [`GenerationalMemo`] built by `Default`. One decoration pass reads the palettes of up to
/// 17×17 neighbour chunks; a generation holds that working set, so a pass rarely recomputes one.
pub(crate) const MEMO_GENERATION: usize = 512;

impl<K: Copy + Eq + std::hash::Hash, V> GenerationalMemo<K, V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            young: rustc_hash::FxHashMap::default(),
            old: rustc_hash::FxHashMap::default(),
            capacity: capacity.max(1),
        }
    }

    /// The value under `key`; an old-generation hit is promoted to the young generation.
    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        if !self.young.contains_key(key) {
            let value = self.old.remove(key)?;
            self.insert(*key, value);
        }
        self.young.get(key)
    }

    /// Stores `value` under `key` in the young generation, rotating the generations first when it is full.
    pub(crate) fn insert(&mut self, key: K, value: V) {
        self.old.remove(&key);
        if self.young.len() >= self.capacity {
            self.old = std::mem::take(&mut self.young);
        }
        self.young.insert(key, value);
    }

    pub(crate) fn remove(&mut self, key: &K) {
        self.young.remove(key);
        self.old.remove(key);
    }

    pub(crate) fn len(&self) -> usize {
        self.young.len() + self.old.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.young.is_empty() && self.old.is_empty()
    }
}

impl<K: Copy + Eq + std::hash::Hash, V> Default for GenerationalMemo<K, V> {
    fn default() -> Self {
        Self::new(MEMO_GENERATION)
    }
}

/// Shared immutable chunk biome palette plus per-section uniform-biome summary
/// (`u16::MAX` when a 4×4×4 section holds mixed biomes) for O(1) surface-rule pruning.
pub(crate) struct CachedBiomePalette {
    pub(crate) sections: Vec<[u16; 64]>,
    pub(crate) section_uniform: Vec<u16>,
}

impl CachedBiomePalette {
    fn from_sections(sections: Vec<[u16; 64]>) -> Self {
        let section_uniform = sections
            .iter()
            .map(|sec| {
                let first = sec[0];
                if first != u16::MAX && sec.iter().all(|&b| b == first) {
                    first
                } else {
                    u16::MAX
                }
            })
            .collect();
        Self {
            sections,
            section_uniform,
        }
    }
}

/// On-demand biome palettes for chunks other than the one being generated — the neighbour palettes
/// `LevelReader.getNoiseBiome` reads (`LevelReader`). They are filled in vanilla order, so they hold the same
/// values the chunk's own palette would; cached per chunk because one surface pass touches up to eight neighbours.
///
/// The cache is a pure memo: a palette is a function of the seed, the chunk and the neighbour source (noise, or the
/// chunk's stored palette), so an evicted palette is computed again to the same values. It is bounded by a
/// [`GenerationalMemo`] instead of living as long as the driver, which grew by one palette (about 3 KiB) per chunk walked.
#[derive(Default)]
pub struct BiomePaletteCache {
    palettes: GenerationalMemo<(i32, i32), Arc<CachedBiomePalette>>,
    /// The palette source of a neighbour chunk. A neighbour's palette is the one its own BIOMES step produced: a new
    /// neighbour is blended with its own old-generation data (`ChunkStatusTasks`), and an old neighbour is the
    /// stored palette. `None` = unblended neighbours (no old world).
    neighbour_source: Option<Box<dyn Fn(i32, i32) -> NeighbourBiomes + Send>>,
    /// The climate sample of each quart the carvers read (`source_noise_biome`). Pure in the quart and the sampler.
    quart_targets: GenerationalMemo<(i32, i32, i32), crate::climate::TargetPoint>,
    /// The palettes every generator thread of the world has filled (see [`SharedBiomePalettes`]). `None` for a cache
    /// that stands alone. A palette is pure in the seed, the chunk and its blender, so a thread takes the one another
    /// thread produced for the same chunk instead of rerunning the chunk's climate searches.
    shared: Option<Arc<SharedBiomePalettes>>,
}

/// Where a neighbour chunk's biome palette comes from (see [`BiomePaletteCache::with_neighbour_source`]).
pub enum NeighbourBiomes {
    /// A new chunk: its blender, its palette is `fill_palette_from_noise` through it.
    Blended(Blender),
    /// An old chunk: its palette as stored (`stored_biome_palette`).
    Stored(Vec<[u16; 64]>),
}

const SHARED_PALETTE_SHARDS: usize = 32;

#[repr(align(64))]
struct SharedPaletteShard {
    palettes: parking_lot::Mutex<GenerationalMemo<(i32, i32), Arc<CachedBiomePalette>>>,
    targets: parking_lot::Mutex<GenerationalMemo<(i32, i32, i32), TargetPoint>>,
}

/// The biome palettes of the chunks one world's generator threads have filled, shared by their [`BiomePaletteCache`]s.
/// A surface pass reads up to eight neighbour palettes; each thread used to refill the ones its own cache did not hold,
/// so a palette was computed once per thread that needed it (its 1,536 climate searches each).
/// Sharded across cache-line-aligned `parking_lot::Mutex` buckets so 16+ worldgen workers never serialize on one lock.
pub struct SharedBiomePalettes {
    shards: Box<[SharedPaletteShard; SHARED_PALETTE_SHARDS]>,
}

/// Entries per generation of [`SharedBiomePalettes`]: a walk's working set is a few hundred chunks; 2048 per generation
/// across all shards bounds the memory at about 12 MiB for the overworld.
const SHARED_PALETTE_GENERATION: usize = 2048;

impl Default for SharedBiomePalettes {
    fn default() -> Self {
        let per_shard = (SHARED_PALETTE_GENERATION / SHARED_PALETTE_SHARDS).max(16);
        let targets_per_shard = (SHARED_TARGET_GENERATION / SHARED_PALETTE_SHARDS).max(64);
        Self {
            shards: Box::new(std::array::from_fn(|_| SharedPaletteShard {
                palettes: parking_lot::Mutex::new(GenerationalMemo::new(per_shard)),
                targets: parking_lot::Mutex::new(GenerationalMemo::new(targets_per_shard)),
            })),
        }
    }
}

/// Shared quart climate target entries per generation across all shards.
const SHARED_TARGET_GENERATION: usize = 32_768;

impl SharedBiomePalettes {
    #[inline]
    fn shard_of(&self, key: (i32, i32)) -> &SharedPaletteShard {
        let h = (key.0 as u32)
            .wrapping_mul(0x9E37_79B1)
            ^ (key.1 as u32).wrapping_mul(0x85EB_CA77);
        &self.shards[((h ^ (h >> 16)) as usize) & (SHARED_PALETTE_SHARDS - 1)]
    }

    #[inline]
    fn target_shard_of(&self, key: (i32, i32, i32)) -> &SharedPaletteShard {
        let h = (key.0 as u32).wrapping_mul(0x9E37_79B1)
            ^ (key.1 as u32).wrapping_mul(0x85EB_CA77)
            ^ (key.2 as u32).wrapping_mul(0xC2B2_AE35);
        &self.shards[((h ^ (h >> 16)) as usize) & (SHARED_PALETTE_SHARDS - 1)]
    }

    fn get(&self, key: (i32, i32)) -> Option<Arc<CachedBiomePalette>> {
        self.shard_of(key).palettes.lock().get(&key).cloned()
    }

    fn publish(&self, key: (i32, i32), palette: Arc<CachedBiomePalette>) {
        self.shard_of(key).palettes.lock().insert(key, palette);
    }

    fn get_target(&self, key: (i32, i32, i32)) -> Option<TargetPoint> {
        self.target_shard_of(key).targets.lock().get(&key).copied()
    }

    fn publish_target(&self, key: (i32, i32, i32), target: TargetPoint) {
        self.target_shard_of(key).targets.lock().insert(key, target);
    }
}

impl BiomePaletteCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// A cache whose neighbour palettes come from `source(chunkX, chunkZ)`.
    pub fn with_neighbour_source(source: impl Fn(i32, i32) -> NeighbourBiomes + Send + 'static) -> Self {
        Self {
            palettes: Default::default(),
            neighbour_source: Some(Box::new(source)),
            quart_targets: Default::default(),
            shared: None,
        }
    }

    /// The same cache, sharing its palettes with every other cache of `shared`.
    pub fn with_shared(mut self, shared: Arc<SharedBiomePalettes>) -> Self {
        self.shared = Some(shared);
        self
    }

    /// The palette of chunk `key`: the shared one when another thread filled it, else a fresh fill, published to the
    /// shared cache.
    fn palette_of(
        &self,
        source: &BiomeSource,
        sampler: &Sampler,
        key: (i32, i32),
        min_y: i32,
        height: i32,
    ) -> Arc<CachedBiomePalette> {
        if let Some(palette) = self.shared.as_ref().and_then(|shared| shared.get(key)) {
            return palette;
        }
        let sections = match self.neighbour_source.as_ref().map(|f| f(key.0, key.1)) {
            Some(NeighbourBiomes::Stored(palette)) => palette,
            Some(NeighbourBiomes::Blended(blender)) => {
                fill_palette_from_noise(source, sampler, key.0, key.1, min_y, height, Some(&blender))
            }
            None => fill_palette_from_noise(source, sampler, key.0, key.1, min_y, height, None),
        };
        let palette = Arc::new(CachedBiomePalette::from_sections(sections));
        if let Some(shared) = &self.shared {
            shared.publish(key, palette.clone());
        }
        palette
    }

    /// Return an already-cached chunk biome palette without computing or
    /// mutating any generator state (zero side effects).
    #[inline]
    pub(crate) fn get_cached_palette(&mut self, key: (i32, i32)) -> Option<Arc<CachedBiomePalette>> {
        if let Some(p) = self.palettes.get(&key) {
            return Some(p.clone());
        }
        if let Some(p) = self.shared.as_ref().and_then(|shared| shared.get(key)) {
            self.palettes.insert(key, p.clone());
            return Some(p);
        }
        None
    }

    pub fn len(&self) -> usize {
        self.palettes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.palettes.is_empty()
    }

    /// `LevelReader.getNoiseBiome` for a quart column: the palette entry of the
    /// chunk that owns `(quart_x, quart_z)`.
    pub fn get_noise_biome(
        &mut self,
        source: &BiomeSource,
        sampler: &Sampler,
        min_y: i32,
        height: i32,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
    ) -> u16 {
        let key = (quart_x >> 2, quart_z >> 2);
        if self.palettes.get(&key).is_none() {
            let palette = self.palette_of(source, sampler, key, min_y, height);
            self.palettes.insert(key, palette);
        }
        let palette = self.palettes.get(&key).expect("the palette was just inserted or found");
        palette_get_noise_biome(&palette.sections, min_y, height, quart_x, quart_y, quart_z)
    }

    /// `BiomeSource.get_noise_biome` at a quart, for the carvers' source-chunk checks (`carver::apply_carvers_traced`).
    /// The climate sample is pure in the quart, so it is memoized per quart. The parameter search runs on every call,
    /// because its warm start (`RTree::last_result`, the previous search's result) decides exact ties.
    pub fn source_noise_biome(
        &mut self,
        source: &BiomeSource,
        sampler: &Sampler,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
    ) -> u16 {
        match source {
            BiomeSource::MultiNoise(multi) => multi.get_noise_biome_target(
                self.source_target(sampler, (quart_x, quart_y, quart_z)),
            ),
            BiomeSource::TheEnd(_) => source.get_noise_biome(quart_x, quart_y, quart_z, sampler),
        }
    }

    pub(crate) fn source_target(&mut self, sampler: &Sampler, key: (i32, i32, i32)) -> TargetPoint {
        if let Some(target) = self.quart_targets.get(&key) {
            return *target;
        }
        let target = if let Some(t) = self.shared.as_ref().and_then(|s| s.get_target(key)) {
            t
        } else {
            let t = sampler.sample(key.0, key.1, key.2);
            if let Some(s) = &self.shared {
                s.publish_target(key, t);
            }
            t
        };
        self.quart_targets.insert(key, target);
        target
    }
}

/// `NoiseGeneratorSettings` subset needed for fill (`NoiseGeneratorSettings`).
#[derive(Clone)]
pub struct NoiseGeneratorSettings {
    pub min_y: i32,
    pub height: i32,
    pub cell_width: i32,
    pub cell_height: i32,
    pub sea_level: i32,
    pub aquifers: bool,
    pub default_block: BlockState,
    pub default_fluid: BlockState,
    /// `true` when `noise_settings` omitted `default_block` (Minecraft 26.4+):
    /// `material_rule` owns every terrain block and any solid noise cell left
    /// unmatched by `material_rule` clears back to air during SURFACE.
    pub clear_unmatched_to_air: bool,
    /// `NoiseGeneratorSettings.useLegacyRandomSource` (`NoiseGeneratorSettings`).
    pub use_legacy_random_source: bool,
}

/// BlockState.CODEC (`BlockState`): a bare name string, or the
/// `{id, properties}` object 26.3 uses (renamed from `{Name, Properties}`,
/// docs/26.3-upgrade-diff.md §4). `noise_settings.default_block` and
/// `default_fluid` are the bare-string form in every 26.3 document.
pub(crate) fn parse_state(v: &Value) -> BlockState {
    if let Some(name) = v.as_str() {
        return Block::from_name(name)
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR);
    }
    let name = v["id"]
        .as_str()
        .or_else(|| v["Name"].as_str())
        .unwrap_or("minecraft:air");
    let properties = v.get("properties").or_else(|| v.get("Properties"));
    if let Some(obj) = properties.and_then(|p| p.as_object()) {
        let owned: Vec<(String, String)> = obj
            .iter()
            .map(|(k, val)| (k.clone(), val.as_str().unwrap_or("").to_string()))
            .collect();
        let props: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        state_from_name_and_props(name, &props).unwrap_or_else(|| {
            Block::from_name(name)
                .map(|b| b.default_state())
                .unwrap_or(BlockState::AIR)
        })
    } else {
        Block::from_name(name)
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR)
    }
}

/// [`NoiseGeneratorSettings::from_json`] with the cell size of the router's `interpolated` layer (`InterpolatedFunction`'s
/// `cell_size_xz`/`cell_size_y`, the grid the fill interpolates; End 8/4, overworld 4/8). The settings JSON has no cell
/// size in 26.3, so the router is the source.
pub fn noise_settings_for(rs: &RandomState) -> NoiseGeneratorSettings {
    let mut settings = NoiseGeneratorSettings::from_json(rs.settings_json());
    if let Some((xz, y)) = rs.router_field("final_density").interpolated_cell_size() {
        settings.cell_width = xz;
        settings.cell_height = y;
    }
    settings
}

impl NoiseGeneratorSettings {
    pub fn from_json(v: &Value) -> Self {
        Self::from_json_with_data(v, &crate::worldgen_data::WorldgenData::Vanilla)
    }

    pub fn from_json_with_data(v: &Value, data: &crate::worldgen_data::WorldgenData) -> Self {
        // 26.3+ `NoiseSettings` is only `{min_y, height}` (`NoiseSettings:
        // 12-18`): the cell size left the settings and lives on the
        // `interpolated`/`upscale` density nodes, so these defaults are the
        // vanilla 4/8 (`NoiseChunk`'s cell width/height for every vanilla noise
        // settings document).
        let noise = &v["noise"];
        // Minecraft 26.4 removed `default_block` from `noise_settings` and moved
        // the fallback terrain block to the trailing `minecraft:block` rule in
        // `material_rule` (e.g. `stone`, `netherrack`, `end_stone`), with unmatched
        // solid cells clearing to air during SURFACE. During NOISE (`doFill`,
        // `getBaseHeight`, `getBaseColumn`), solid cells still fill with that
        // fallback block (or `stone` as a solid sentinel if a custom `material_rule`
        // has no unconditional fallback) so heightmaps, aquifers, and surface depth
        // tracking behave identically to vanilla.
        let (default_block, clear_unmatched_to_air) = match v.get("default_block") {
            Some(db) if !db.is_null() => (parse_state(db), false),
            _ => {
                let fallback = v
                    .get("material_rule")
                    .and_then(|mr| crate::surface_rules::fallback_block_from_json(data, mr))
                    .unwrap_or_else(|| {
                        Block::from_name("minecraft:stone")
                            .map(|b| b.default_state())
                            .unwrap_or(BlockState::AIR)
                    });
                (fallback, true)
            }
        };
        Self {
            min_y: noise["min_y"].as_i64().unwrap() as i32,
            height: noise["height"].as_i64().unwrap() as i32,
            cell_width: 4,
            cell_height: 8,
            sea_level: v["sea_level"].as_i64().unwrap() as i32,
            // 26.3 dropped the `aquifers_enabled` boolean
            // (`docs/26.3-upgrade-diff.md` §5): aquifers are on when the
            // `aquifers` object is present (`Aquifer`).
            aquifers: v.get("aquifers").map(|a| !a.is_null()).unwrap_or(false),
            default_block,
            default_fluid: parse_state(&v["default_fluid"]),
            clear_unmatched_to_air,
            use_legacy_random_source: v["legacy_random_source"].as_bool().unwrap_or(false),
        }
    }
}

/// Incremental `Heightmap.update` (`Heightmap`) for WG maps.
#[inline(always)]
pub(crate) fn heightmap_update(
    first_available: &mut i32,
    min_y: i32,
    local_y: i32,
    opaque: bool,
) {
    if local_y <= *first_available - 2 {
        return;
    }
    if opaque {
        if local_y >= *first_available {
            *first_available = local_y + 1;
        }
    } else if *first_available - 1 == local_y {
        // Filling top-down from air: the previous top was never removed.
        *first_available = min_y;
    }
}

/// `NoiseBasedChunkGenerator.doCreateBiomes` + `doFill`
/// (`NoiseBasedChunkGenerator`): the BIOMES and NOISE
/// chunk-status stages in one shot. `level_min_y`/`level_height` are the
/// chunk's `LevelHeightAccessor` (its `DimensionType`), which the biome
/// palette covers; the block fill stays inside the noise settings.
pub fn fill_from_noise(
    rs: &RandomState,
    chunk_x: i32,
    chunk_z: i32,
    biome_source: &BiomeSource,
    level_min_y: i32,
    level_height: i32,
) -> ProtoChunkSections {
    let settings = noise_settings_for(rs);
    fill_from_noise_settings(
        rs,
        &settings,
        chunk_x,
        chunk_z,
        biome_source,
        level_min_y,
        level_height,
    )
}

pub fn fill_from_noise_settings(
    rs: &RandomState,
    settings: &NoiseGeneratorSettings,
    chunk_x: i32,
    chunk_z: i32,
    biome_source: &BiomeSource,
    level_min_y: i32,
    level_height: i32,
) -> ProtoChunkSections {
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    let mut noise = NoiseChunk::new(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        None,
    );
    let mut out = ProtoChunkSections::new_with_gen(
        level_min_y,
        level_height,
        settings.min_y,
        settings.height,
        chunk_x,
        chunk_z,
    );
    // BIOMES status first (`doCreateBiomes`): fill the palette before the
    // block loop, like ChunkStatusTasks (`ChunkStatusTasks`).
    out.fill_biomes_from_noise(biome_source, &Sampler::from_router(rs.router()), None);
    fill_into(&mut noise, settings, &mut out);
    out
}

/// `NoiseBasedChunkGenerator.doFill` (`NoiseBasedChunkGenerator`).
pub(crate) fn fill_into(
    noise: &mut NoiseChunk,
    settings: &NoiseGeneratorSettings,
    out: &mut ProtoChunkSections,
) {
    let chunk_start_x = out.chunk_x << 4;
    let chunk_start_z = out.chunk_z << 4;
    let cell_width = noise.cell_width();
    let cell_height = noise.cell_height();
    let cell_count_x = 16 / cell_width;
    let cell_count_z = 16 / cell_width;
    let cell_min_y = noise.cell_noise_min_y();
    let cell_count_y = noise.cell_count_y();
    let default_block = settings.default_block;
    let default_not_air = !default_block.is_air();
    let default_blocks_motion = default_block.physics().blocks_motion;
    let default_has_fluid = default_block.physics().has_fluid;

    noise.initialize_for_first_cell_x_for_fill();
    for cell_x_index in 0..cell_count_x {
        noise.advance_cell_x(cell_x_index);
        let cell_start_x = chunk_start_x + cell_x_index * cell_width;
        for cell_z_index in 0..cell_count_z {
            let cell_start_z = chunk_start_z + cell_z_index * cell_width;
            for cell_y_index in (0..cell_count_y).rev() {
                noise.select_cell_yz(cell_y_index, cell_z_index);
                let cell_base_y = (cell_min_y + cell_y_index) * cell_height;
                if noise.fill_selected_cell_fast(
                    out,
                    cell_start_x,
                    cell_base_y,
                    cell_start_z,
                    default_block,
                    default_not_air,
                    default_blocks_motion,
                    default_has_fluid,
                ) {
                    continue;
                }
                let air = BlockState::AIR;
                for y_in_cell in (0..cell_height).rev() {
                    let pos_y = cell_base_y + y_in_cell;
                    noise.update_for_y(pos_y);
                    for x_in_cell in 0..cell_width {
                        let pos_x = cell_start_x + x_in_cell;
                        let x_in_section = (pos_x & 15) as usize;
                        noise.update_for_x(pos_x);
                        for z_in_cell in 0..cell_width {
                            let pos_z = cell_start_z + z_in_cell;
                            let z_in_section = (pos_z & 15) as usize;
                            noise.update_for_z(pos_z);
                            let state = noise.get_interpolated_state().unwrap_or(default_block);
                            if state != air {
                                out.set(x_in_section, pos_y, z_in_section, state);
                                let col = x_in_section + z_in_section * 16;
                                let (not_air, blocks_motion, has_fluid) = if state == default_block {
                                    (default_not_air, default_blocks_motion, default_has_fluid)
                                } else {
                                    let p = state.physics();
                                    (!state.is_air(), p.blocks_motion, p.has_fluid)
                                };
                                heightmap_update(&mut out.world_surface_wg[col], out.min_y, pos_y, not_air);
                                heightmap_update(&mut out.ocean_floor_wg[col], out.min_y, pos_y, blocks_motion);
                                if noise.should_schedule_fluid_update() && has_fluid {
                                    out.post_processing.push((pos_x, pos_y, pos_z));
                                }
                            }
                        }
                    }
                }
            }
        }
        noise.swap_slices();
    }
    noise.stop_interpolation();
}

/// [`fill_into`] with an observer of every block's final density and resulting state (`doFill`'s order).
/// Generic, so the no-op observer of the normal path compiles away.
fn fill_into_observed<F: FnMut(i32, i32, i32, f32, BlockState)>(
    noise: &mut NoiseChunk,
    settings: &NoiseGeneratorSettings,
    out: &mut ProtoChunkSections,
    mut observe: F,
) {
    let chunk_start_x = out.chunk_x << 4;
    let chunk_start_z = out.chunk_z << 4;
    let cell_width = noise.cell_width();
    let cell_height = noise.cell_height();
    let cell_count_x = 16 / cell_width;
    let cell_count_z = 16 / cell_width;
    let cell_min_y = noise.cell_noise_min_y();
    let cell_count_y = noise.cell_count_y();
    let air = BlockState::AIR;
    let default_block = settings.default_block;
    let default_not_air = !default_block.is_air();
    let default_blocks_motion = default_block.physics().blocks_motion;
    let default_has_fluid = default_block.physics().has_fluid;

    noise.initialize_for_first_cell_x();
    for cell_x_index in 0..cell_count_x {
        noise.advance_cell_x(cell_x_index);
        for cell_z_index in 0..cell_count_z {
            for cell_y_index in (0..cell_count_y).rev() {
                noise.select_cell_yz(cell_y_index, cell_z_index);
                for y_in_cell in (0..cell_height).rev() {
                    let pos_y = (cell_min_y + cell_y_index) * cell_height + y_in_cell;
                    noise.update_for_y(pos_y);
                    for x_in_cell in 0..cell_width {
                        let pos_x = chunk_start_x + cell_x_index * cell_width + x_in_cell;
                        let x_in_section = (pos_x & 15) as usize;
                        noise.update_for_x(pos_x);
                        for z_in_cell in 0..cell_width {
                            let pos_z = chunk_start_z + cell_z_index * cell_width + z_in_cell;
                            let z_in_section = (pos_z & 15) as usize;
                            noise.update_for_z(pos_z);
                            let state = noise.get_interpolated_state().unwrap_or(default_block);
                            observe(pos_x, pos_y, pos_z, noise.last_density(), state);
                            if state != air {
                                out.set(x_in_section, pos_y, z_in_section, state);
                                let col = x_in_section + z_in_section * 16;
                                let (not_air, blocks_motion, has_fluid) = if state == default_block {
                                    (default_not_air, default_blocks_motion, default_has_fluid)
                                } else {
                                    let p = state.physics();
                                    (!state.is_air(), p.blocks_motion, p.has_fluid)
                                };
                                heightmap_update(&mut out.world_surface_wg[col], out.min_y, pos_y, not_air);
                                heightmap_update(&mut out.ocean_floor_wg[col], out.min_y, pos_y, blocks_motion);
                                if noise.should_schedule_fluid_update() && has_fluid {
                                    out.post_processing.push((pos_x, pos_y, pos_z));
                                }
                            }
                        }
                    }
                }
            }
        }
        noise.swap_slices();
    }
    noise.stop_interpolation();
}

/// The BIOMES → NOISE → SURFACE chunk-status pipeline
/// (`NoiseBasedChunkGenerator.doCreateBiomes`, `doFill`,
/// `buildSurface`: `NoiseBasedChunkGenerator,
/// 377-457`): fill the biome palette, fill blocks, then
/// `SurfaceSystem.buildSurface` over the stored palette biomes.
pub fn generate_to_surface(
    rs: &mut RandomState,
    chunk_x: i32,
    chunk_z: i32,
    biome_source: &BiomeSource,
    biome_cache: &mut BiomePaletteCache,
    level_min_y: i32,
    level_height: i32,
    rule_source: &crate::surface_rules::RuleSource,
    blender: Option<&Blender>,
) -> ProtoChunkSections {
    let settings = noise_settings_for(rs);
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    let mut noise = NoiseChunk::new_blended(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        None,
        blender.cloned(),
    );
    let mut out = ProtoChunkSections::new_with_gen(
        level_min_y,
        level_height,
        settings.min_y,
        settings.height,
        chunk_x,
        chunk_z,
    );
    out.fill_biomes_from_noise(biome_source, &Sampler::from_router(rs.router()), blender);
    fill_into(&mut noise, &settings, &mut out);

    let system = SurfaceSystem::new(rs, settings.default_block, settings.sea_level)
        .with_clear_unmatched_to_air(settings.clear_unmatched_to_air);
    let mut rule = rule_source.apply(out.gen_min_y, out.gen_depth, settings.sea_level, rs);
    system.build_surface(
        rs.seed,
        biome_source,
        &Sampler::from_router(rs.router()),
        settings.use_legacy_random_source,
        &mut out,
        &mut noise,
        &mut rule,
        biome_cache,
    );
    out
}

/// The BIOMES → NOISE → SURFACE → CARVERS pipeline: `generate_to_surface`
/// plus `NoiseBasedChunkGenerator.applyCarvers`
/// (`NoiseBasedChunkGenerator`).  `carvers_by_biome` is the dense
/// per-biome carver table (`WorldgenData::carvers_table`) indexed by
/// (overlaid) biome id. `beardifier` is the chunk's
/// `Beardifier.forStructuresInChunk` (`None` for a chunk without structure references),
/// the NoiseChunk every status of this chunk reads (`NoiseBasedChunkGenerator`).
pub fn generate_to_carvers(
    rs: &mut RandomState,
    chunk_x: i32,
    chunk_z: i32,
    biome_source: &BiomeSource,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<crate::carver::ConfiguredCarver>],
    trace: Option<&mut Vec<crate::carver::CarveRun>>,
    level_min_y: i32,
    level_height: i32,
    rule_source: &crate::surface_rules::RuleSource,
    beardifier: Option<std::sync::Arc<Beardifier>>,
    blender: Option<&Blender>,
) -> ProtoChunkSections {
    let settings = noise_settings_for(rs);
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    let mut noise = NoiseChunk::new_blended(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        beardifier,
        blender.cloned(),
    );
    let mut out = ProtoChunkSections::new_with_gen(
        level_min_y,
        level_height,
        settings.min_y,
        settings.height,
        chunk_x,
        chunk_z,
    );
    let sampler = Sampler::from_router(rs.router());
    out.fill_biomes_from_noise(biome_source, &sampler, blender);
    fill_into(&mut noise, &settings, &mut out);

    let system = SurfaceSystem::new(rs, settings.default_block, settings.sea_level)
        .with_clear_unmatched_to_air(settings.clear_unmatched_to_air);
    let mut rule = rule_source.apply(out.gen_min_y, out.gen_depth, settings.sea_level, rs);
    system.build_surface(
        rs.seed,
        biome_source,
        &sampler,
        settings.use_legacy_random_source,
        &mut out,
        &mut noise,
        &mut rule,
        biome_cache,
    );

    // `applyCarvers` reuses this chunk's compiled surface rule for its
    // `topMaterial` calls instead of recompiling the tree per carved block
    // (`MaterialSystem.topMaterial` compiles a fresh evaluator per call;
    // reuse plus a per-call memo reset computes the same values).
    let mask = crate::carver::apply_carvers_traced(
        rs,
        rs.seed,
        &mut out,
        &mut noise,
        biome_source,
        &sampler,
        &mut rule,
        &system,
        biome_cache,
        carvers_by_biome,
        trace,
    );
    out.carving_mask = Some(mask);
    out
}

/// Diagnostic: the cell corners of the final density's interpolated layer for chunk `(chunk_x, chunk_z)`.
pub fn final_density_cells(
    rs: &RandomState,
    chunk_x: i32,
    chunk_z: i32,
    blender: Option<&Blender>,
) -> Vec<((i32, i32, i32), [f32; 8])> {
    let settings = noise_settings_for(rs);
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    let noise = NoiseChunk::new_blended(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        None,
        blender.cloned(),
    );
    noise.final_cell_corners()
}

/// The final density of every block of chunk `(chunk_x, chunk_z)` through the volume path (diagnostic, see
/// `NoiseChunk::final_density_volume_grid`), as `(x, y, z, density)` in `doFill`'s order.
pub fn final_density_volume(
    rs: &RandomState,
    chunk_x: i32,
    chunk_z: i32,
    blender: Option<&Blender>,
) -> Vec<(i32, i32, i32, f32)> {
    let settings = noise_settings_for(rs);
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    let noise = NoiseChunk::new_blended(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        None,
        blender.cloned(),
    );
    let grid = noise.final_density_volume_grid();
    let (min_x, min_y, min_z) = (chunk_x << 4, settings.min_y, chunk_z << 4);
    let mut out = Vec::with_capacity(grid.len());
    let mut i = 0;
    for z in 0..16 {
        for x in 0..16 {
            for y in 0..settings.height {
                out.push((min_x + x, min_y + y, min_z + z, grid[i]));
                i += 1;
            }
        }
    }
    out
}

/// The final density and the resulting block of every block of chunk `(chunk_x, chunk_z)`, in
/// `doFill` order (`NoiseBasedChunkGenerator.doFill`, `NoiseBasedChunkGenerator`), for the
/// overworld height range. `blender` is the chunk's blender (`None` = unblended). Used by the density
/// diff against the 26.3 server (`xtask density-dump`); generation does not call it.
pub fn final_density_blocks(
    rs: &RandomState,
    chunk_x: i32,
    chunk_z: i32,
    blender: Option<&Blender>,
) -> Vec<(i32, i32, i32, f32, BlockState)> {
    let settings = noise_settings_for(rs);
    let picker = FluidPicker::new(settings.sea_level, settings.default_fluid);
    let mut noise = NoiseChunk::new_blended(
        rs,
        chunk_x,
        chunk_z,
        settings.min_y,
        settings.height,
        settings.cell_width,
        settings.cell_height,
        settings.aquifers,
        picker,
        settings.default_block,
        None,
        blender.cloned(),
    );
    let mut out = ProtoChunkSections::new_with_gen(-64, 384, settings.min_y, settings.height, chunk_x, chunk_z);
    let mut blocks = Vec::with_capacity(16 * 16 * 384);
    fill_into_observed(&mut noise, &settings, &mut out, |x, y, z, d, state| blocks.push((x, y, z, d, state)));
    blocks
}

#[cfg(test)]
mod memo_tests {
    use super::GenerationalMemo;

    /// A used entry survives a rotation (an old-generation hit is promoted), and an idle one is dropped by the second.
    #[test]
    fn a_used_entry_survives_a_rotation_and_an_idle_one_is_dropped() {
        let mut memo = GenerationalMemo::new(2);
        memo.insert(1, "a");
        memo.insert(2, "b");
        memo.insert(3, "c");
        assert_eq!(memo.get(&1), Some(&"a"), "an old-generation hit is found");
        memo.insert(4, "d");
        assert_eq!(
            memo.get(&2),
            None,
            "an idle entry is dropped at the second rotation"
        );
        assert_eq!(memo.get(&1), Some(&"a"), "a used entry is still held");
    }

    /// However many keys are inserted, at most two generations are held.
    #[test]
    fn held_entries_never_exceed_two_generations() {
        let mut memo = GenerationalMemo::new(8);
        for k in 0..1000 {
            memo.insert(k, k);
            assert!(memo.len() <= 16, "held {} entries", memo.len());
        }
    }
}

#[cfg(test)]
mod source_quart_tests {
    use super::*;

    /// `source_noise_biome` returns what the uncached lookup returns over the carvers' window of source quarts (17 x 17
    /// chunks around a few centres, the windows overlapping). The two sources see the same searches in the same order,
    /// because the parameter search keeps its warm start (`RTree::last_result`).
    #[test]
    fn source_noise_biome_matches_the_uncached_lookup() {
        for preset in ["minecraft:overworld", "minecraft:nether"] {
            let rs = RandomState::create(preset, 332303982);
            let sampler = Sampler::from_router(rs.router());
            let memoised = BiomeSource::from_preset(preset);
            let uncached = BiomeSource::from_preset(preset);
            let mut cache = BiomePaletteCache::new();
            for (cx, cz) in [(0, 0), (1, 0), (1, 1), (9, -4), (-30, 17)] {
                for dx in -8..=8 {
                    for dz in -8..=8 {
                        let (qx, qz) = ((cx + dx) * 4, (cz + dz) * 4);
                        assert_eq!(
                            cache.source_noise_biome(&memoised, &sampler, qx, 0, qz),
                            uncached.get_noise_biome(qx, 0, qz, &sampler),
                            "{preset} quart {qx} 0 {qz}"
                        );
                    }
                }
            }
        }
    }

    /// A palette another cache published is the one a fresh fill produces for the same chunk. The reader cache finds it
    /// in the shared store and runs no climate search of its own, so its values are the filler's and the fresh cache's.
    #[test]
    fn shared_palette_matches_a_fresh_fill() {
        let preset = "minecraft:overworld";
        let rs = RandomState::create(preset, 332303982);
        let sampler = Sampler::from_router(rs.router());
        let filler_source = BiomeSource::from_preset(preset);
        let reader_source = BiomeSource::from_preset(preset);
        let fresh_source = BiomeSource::from_preset(preset);
        let shared = Arc::new(SharedBiomePalettes::default());
        let (min_y, height) = (-64, 384);
        let mut filler = BiomePaletteCache::new().with_shared(shared.clone());
        let mut reader = BiomePaletteCache::new().with_shared(shared);
        let mut fresh = BiomePaletteCache::new();
        for (cx, cz) in [(0, 0), (5, -3)] {
            for qy in [-16, 0, 40] {
                let (qx, qz) = (cx * 4 + 1, cz * 4 + 2);
                let want = fresh.get_noise_biome(&fresh_source, &sampler, min_y, height, qx, qy, qz);
                let filled = filler.get_noise_biome(&filler_source, &sampler, min_y, height, qx, qy, qz);
                let read = reader.get_noise_biome(&reader_source, &sampler, min_y, height, qx, qy, qz);
                assert_eq!((filled, read), (want, want), "chunk ({cx}, {cz}) quart y {qy}");
            }
        }
    }
}
