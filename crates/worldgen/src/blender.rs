//! `net.minecraft.world.level.levelgen.blending.Blender` (26.3): the blend of new terrain with the old
//! generation next to it.
//!
//! This module holds the samplers and the biome resolver: the alpha and offset that
//! `NoiseChunk` samples (`Blender.blendOffsetAndFactor`, `Blender`), the per-cell
//! `blendDensity` that `BlendDensityFunction` applies (`Blender`), and `blendBiome`
//! (`Blender`). The carving filter and the border ticks come with the chunk wiring.
//!
//! Float widths follow Java. `Mth.length` over `int` arguments resolves to the `float` overload
//! (`Mth`), so the distances are computed in `f32`. The weighted sums are `f64`, and the
//! order of the sums is the fastutil order of the map (see [`LongObjectMap`]), because the sums are not
//! associative.

use std::sync::LazyLock;

use mc_random::RandomSource;

use crate::blending::{height_to_offset, BlendingData, NO_VALUE};
use crate::long_object_map::LongObjectMap;
use crate::synth263::{NormalNoise, NoiseStack};

/// `HEIGHT_BLENDING_RANGE_CELLS = QuartPos.fromSection(7) - 1` (`Blender`).
const HEIGHT_BLENDING_RANGE_CELLS: i32 = 27;
/// `HEIGHT_BLENDING_RANGE_CHUNKS = QuartPos.toSection(HEIGHT_BLENDING_RANGE_CELLS + 3)` (`Blender`).
pub const HEIGHT_BLENDING_RANGE_CHUNKS: i32 = 7;
/// `DENSITY_BLENDING_RANGE_CELLS` (`Blender`).
const DENSITY_BLENDING_RANGE_CELLS: i32 = 2;
/// `DENSITY_BLENDING_RANGE_CHUNKS = QuartPos.toSection(5)` (`Blender`).
const DENSITY_BLENDING_RANGE_CHUNKS: i32 = 1;

/// `SHIFT_NOISE = NoiseData.DEFAULT_SHIFT.create(new XoroshiroRandomSource(42L))` (`Blender`),
/// where `DEFAULT_SHIFT = createParity(-3, 1.0, 1.0, 1.0, 0.0)` (`NoiseData`).
static SHIFT_NOISE: LazyLock<NoiseStack> = LazyLock::new(|| {
    let mut random = RandomSource::xoroshiro(42);
    NormalNoise::new(NormalNoise::parity_parameters(-3, &[1.0, 1.0, 1.0, 0.0])).create(&mut random)
});

/// `ChunkPos.pack(x, z)` (`ChunkPos`).
fn pack_chunk(x: i32, z: i32) -> i64 {
    i64::from(x as u32) | (i64::from(z as u32) << 32)
}

/// `ChunkPos.getX(long)`: the low 32 bits.
fn unpack_chunk_x(key: i64) -> i32 {
    key as i32
}

/// `ChunkPos.getZ(long)`: the high 32 bits.
fn unpack_chunk_z(key: i64) -> i32 {
    (key >> 32) as i32
}

/// `Mth.length(float, float)` over int arguments (`Mth`).
fn length2_f32(x: i32, y: i32) -> f32 {
    let (x, y) = (x as f32, y as f32);
    (x * x + y * y).sqrt()
}

/// `Mth.length(float, float, float)` over int arguments (`Mth`).
fn length3_f32(x: i32, y: i32, z: i32) -> f32 {
    let (x, y, z) = (x as f32, y as f32, z as f32);
    (x * x + y * y + z * z).sqrt()
}

/// `Mth.clamp(double, double, double)` (`Mth`).
fn clamp_f64(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else {
        value.min(max)
    }
}

/// `Mth.clamp(float, float, float)` (`Mth`).
fn clamp_f32(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else {
        value.min(max)
    }
}

/// One old chunk's cube in the carving distance (`makeOldChunkDistanceGetter`, Blender): the
/// cube is the chunk's 16 x 16 footprint, offset by the neighbour step, spanning the old area's height.
#[derive(Clone, Copy, Debug)]
struct OldCube {
    /// The horizontal offset of the cube from the chunk: `16 * step` for a neighbour, `0` for the centre.
    offset_x: f64,
    offset_z: f64,
    /// The cube's centre and half-height (Blender).
    center_y: f64,
    radius_y: f64,
}

impl OldCube {
    /// `makeOffsetOldChunkDistanceGetter` for one chunk: its area is `[minSection*16, maxSection*16)`.
    fn new(step_x: i32, step_z: i32, data: &BlendingData) -> Self {
        let min_y = f64::from(data.min_section * 16);
        let radius_y = f64::from((data.max_section - data.min_section) * 16) / 2.0;
        Self {
            offset_x: f64::from(step_x * 16),
            offset_z: f64::from(step_z * 16),
            center_y: min_y + radius_y,
            radius_y,
        }
    }

    /// The distance from a point to the cube (`distanceToCube`, Blender, the 8 x 8 footprint
    /// and the `radius_y` height).
    fn distance(&self, x: f64, y: f64, z: f64) -> f64 {
        let dx = (x - 8.0 - self.offset_x).abs() - 8.0;
        let dy = (y - self.center_y).abs() - self.radius_y;
        let dz = (z - 8.0 - self.offset_z).abs() - 8.0;
        let (dx, dy, dz) = (dx.max(0.0), dy.max(0.0), dz.max(0.0));
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

/// `Blender.createAroundOldChunksCarvingMaskFilter` (Blender): the carver mask filter that keeps
/// the carved blocks within 4 blocks of an old chunk's footprint, so new carving does not cut into the old
/// generation. `NoiseBasedChunkGenerator.applyCarvingMask` calls it per block (`filter.test(x, worldY, z)`).
#[derive(Clone, Debug)]
pub struct CarvingFilter {
    cubes: Vec<OldCube>,
}

impl CarvingFilter {
    /// `Filter.test(x, y, z)` (Blender): `x` and `z` are chunk-local, `y` is the world Y. The
    /// block is shifted by the shift noise (`SHIFT_NOISE` at the three axis orders, `* 4`), and the test is
    /// the distance to the nearest old cube under 4.
    pub fn test(&self, x: i32, y: i32, z: i32) -> bool {
        let (fx, fy, fz) = (f64::from(x), f64::from(y), f64::from(z));
        let shifted_x = fx + 0.5 + f64::from(SHIFT_NOISE.get(fx, fy, fz) * 4.0);
        let shifted_y = fy + 0.5 + f64::from(SHIFT_NOISE.get(fy, fz, fx) * 4.0);
        let shifted_z = fz + 0.5 + f64::from(SHIFT_NOISE.get(fz, fx, fy) * 4.0);
        let closest = self
            .cubes
            .iter()
            .map(|c| c.distance(shifted_x, shifted_y, shifted_z))
            .fold(f64::INFINITY, f64::min);
        closest < 4.0
    }
}

/// `Blender` (Blender): the old-chunk data around the chunk being generated.
#[derive(Clone, Debug)]
pub struct Blender {
    /// `heightAndBiomeBlendingData`, keyed by `ChunkPos.pack`, in fastutil order.
    height_and_biome: LongObjectMap<BlendingData>,
    /// `densityBlendingData`, keyed by `ChunkPos.pack`, in fastutil order.
    density: LongObjectMap<BlendingData>,
    /// `carvingFilter`: `None` when neither the centre nor a neighbour has old data (Blender).
    carving: Option<CarvingFilter>,
}

/// `Blender.OutputBuffer` (Blender): the alpha and offset of every quart column of a
/// volume, computed once per chunk.
#[derive(Clone, Debug)]
pub struct BlendOutput {
    min_cell_x: i32,
    min_cell_z: i32,
    cell_count_x: i32,
    cell_count_z: i32,
    alphas: Vec<f32>,
    offsets: Vec<f32>,
}

impl Blender {
    /// `Blender.empty()` (Blender).
    pub fn empty() -> Self {
        Self {
            height_and_biome: LongObjectMap::new(),
            density: LongObjectMap::new(),
            carving: None,
        }
    }

    /// `Blender.of(region)` (Blender). `old_chunk_around` is
    /// `region.isOldChunkAround(center, HEIGHT_BLENDING_RANGE_CHUNKS)`; `data_at` returns the
    /// chunk's `BlendingData` (`BlendingData.getOrUpdateBlendingData`), or `None` when the chunk has
    /// none. The maps are filled in vanilla's loop order, so their iteration order matches.
    pub fn of(
        center_x: i32,
        center_z: i32,
        old_chunk_around: bool,
        mut data_at: impl FnMut(i32, i32) -> Option<BlendingData>,
    ) -> Self {
        if !old_chunk_around {
            return Self::empty();
        }
        let mut height_and_biome = LongObjectMap::new();
        let mut density = LongObjectMap::new();
        let mut cubes = Vec::new();
        let max_dist_sq = (HEIGHT_BLENDING_RANGE_CHUNKS + 1) * (HEIGHT_BLENDING_RANGE_CHUNKS + 1);
        for dx in -HEIGHT_BLENDING_RANGE_CHUNKS..=HEIGHT_BLENDING_RANGE_CHUNKS {
            for dz in -HEIGHT_BLENDING_RANGE_CHUNKS..=HEIGHT_BLENDING_RANGE_CHUNKS {
                if dx * dx + dz * dz > max_dist_sq {
                    continue;
                }
                let (chunk_x, chunk_z) = (center_x + dx, center_z + dz);
                if let Some(data) = data_at(chunk_x, chunk_z) {
                    if dx.abs() <= 1 && dz.abs() <= 1 {
                        cubes.push(OldCube::new(dx, dz, &data));
                    }
                    if (-DENSITY_BLENDING_RANGE_CHUNKS..=DENSITY_BLENDING_RANGE_CHUNKS).contains(&dx)
                        && (-DENSITY_BLENDING_RANGE_CHUNKS..=DENSITY_BLENDING_RANGE_CHUNKS).contains(&dz)
                    {
                        density.put(pack_chunk(chunk_x, chunk_z), data.clone());
                    }
                    height_and_biome.put(pack_chunk(chunk_x, chunk_z), data);
                }
            }
        }
        let carving = (!cubes.is_empty()).then_some(CarvingFilter { cubes });
        if height_and_biome.is_empty() && density.is_empty() && carving.is_none() {
            return Self::empty();
        }
        Self {
            height_and_biome,
            density,
            carving,
        }
    }

    /// `Blender.isEmpty()` (Blender).
    pub fn is_empty(&self) -> bool {
        self.height_and_biome.is_empty() && self.density.is_empty() && self.carving.is_none()
    }

    /// `Blender.getCarvingFilter()` (Blender).
    pub fn carving_filter(&self) -> Option<&CarvingFilter> {
        self.carving.as_ref()
    }

    /// `getBlendingDataValue` (Blender): the value of the chunk that holds the cell, or the
    /// neighbour that owns a cell on its shared edge.
    fn blending_data_value(
        &self,
        cell_x: i32,
        cell_y: i32,
        cell_z: i32,
        getter: impl Fn(&BlendingData, i32, i32, i32) -> f32,
    ) -> f32 {
        let chunk_x = cell_x >> 2;
        let chunk_z = cell_z >> 2;
        let min_x = (cell_x & 3) == 0;
        let min_z = (cell_z & 3) == 0;
        let lookup = |cx: i32, cz: i32| -> f32 {
            match self.height_and_biome.get(pack_chunk(cx, cz)) {
                Some(data) => getter(data, cell_x - (cx << 2), cell_y, cell_z - (cz << 2)),
                None => NO_VALUE,
            }
        };
        let mut value = lookup(chunk_x, chunk_z);
        if value == NO_VALUE {
            if min_x && min_z {
                value = lookup(chunk_x - 1, chunk_z - 1);
            }
            if value == NO_VALUE {
                if min_x {
                    value = lookup(chunk_x - 1, chunk_z);
                }
                if value == NO_VALUE && min_z {
                    value = lookup(chunk_x, chunk_z - 1);
                }
            }
        }
        value
    }

    /// `blendOffsetAndFactor(blockX, blockZ)` (Blender): the alpha and the height offset
    /// of one quart column.
    pub fn blend_offset_and_factor(&self, block_x: i32, block_z: i32) -> (f32, f32) {
        let cell_x = block_x >> 2;
        let cell_z = block_z >> 2;
        let fixed_height = self.blending_data_value(cell_x, 0, cell_z, |d, x, _, z| d.get_height(x, z));
        if fixed_height != NO_VALUE {
            return (0.0, height_to_offset(f64::from(fixed_height)) as f32);
        }

        let mut total_weight = 0.0f64;
        let mut weighted_heights = 0.0f64;
        let mut closest_distance = f64::INFINITY;
        self.height_and_biome.for_each(|key, data| {
            data.iterate_heights(
                (unpack_chunk_x(key)) << 2,
                (unpack_chunk_z(key)) << 2,
                |test_x, test_z, height| {
                    let distance = f64::from(length2_f32(cell_x - test_x, cell_z - test_z));
                    if !(distance > f64::from(HEIGHT_BLENDING_RANGE_CELLS)) {
                        if distance < closest_distance {
                            closest_distance = distance;
                        }
                        let weight = 1.0 / (distance * distance * distance * distance);
                        weighted_heights += f64::from(height) * weight;
                        total_weight += weight;
                    }
                },
            );
        });
        if closest_distance == f64::INFINITY {
            return (1.0, 0.0);
        }

        let average_height = weighted_heights / total_weight;
        let mut alpha = clamp_f64(closest_distance / f64::from(HEIGHT_BLENDING_RANGE_CELLS + 1), 0.0, 1.0);
        alpha = 3.0 * alpha * alpha - 2.0 * alpha * alpha * alpha;
        (alpha as f32, height_to_offset(average_height) as f32)
    }

    /// `blendOffsetAndFactor(volume)` (Blender): the alpha and offset of every quart column
    /// the volume covers, from `min_block_x..=max_block_x` and `min_block_z..=max_block_z`.
    /// Vanilla counts one extra cell at the top (`maxCellX = fromBlock(maxBlockX) + 1`) and sizes the
    /// buffer as `cellCount = max - min + 1`, so the buffer is one column larger than the volume.
    pub fn blend_offset_and_factor_volume(
        &self,
        min_block_x: i32,
        max_block_x: i32,
        min_block_z: i32,
        max_block_z: i32,
    ) -> BlendOutput {
        let min_cell_x = min_block_x >> 2;
        let min_cell_z = min_block_z >> 2;
        let max_cell_x = (max_block_x >> 2) + 1;
        let max_cell_z = (max_block_z >> 2) + 1;
        let cell_count_x = max_cell_x - min_cell_x + 1;
        let cell_count_z = max_cell_z - min_cell_z + 1;
        let len = (cell_count_x * cell_count_z) as usize;
        let mut alphas = vec![0.0f32; len];
        let mut offsets = vec![0.0f32; len];
        for cell_z in 0..cell_count_z {
            for cell_x in 0..cell_count_x {
                let index = (cell_x + cell_z * cell_count_x) as usize;
                let (alpha, offset) = self.blend_offset_and_factor((min_cell_x + cell_x) << 2, (min_cell_z + cell_z) << 2);
                alphas[index] = alpha;
                offsets[index] = offset;
            }
        }
        BlendOutput {
            min_cell_x,
            min_cell_z,
            cell_count_x,
            cell_count_z,
            alphas,
            offsets,
        }
    }

    /// `blendDensity(blockX, blockY, blockZ, noiseValue)` (Blender): the density of one
    /// block, blended with the old chunks' densities near it.
    pub fn blend_density(&self, block_x: i32, block_y: i32, block_z: i32, noise_value: f32) -> f32 {
        let cell_x = block_x >> 2;
        let cell_y = block_y / 8;
        let cell_z = block_z >> 2;
        let fixed_density = self.blending_data_value(cell_x, cell_y, cell_z, |d, x, y, z| d.get_density(x, y, z));
        if fixed_density != NO_VALUE {
            return fixed_density;
        }

        let mut total_weight = 0.0f64;
        let mut weighted_densities = 0.0f64;
        let mut closest_distance = f64::INFINITY;
        self.density.for_each(|key, data| {
            data.iterate_densities(
                (unpack_chunk_x(key)) << 2,
                (unpack_chunk_z(key)) << 2,
                cell_y - 1,
                cell_y + 1,
                |test_x, test_y, test_z, density| {
                    let distance = f64::from(length3_f32(cell_x - test_x, (cell_y - test_y) * 2, cell_z - test_z));
                    if !(distance > f64::from(DENSITY_BLENDING_RANGE_CELLS)) {
                        if distance < closest_distance {
                            closest_distance = distance;
                        }
                        let weight = 1.0 / (distance * distance * distance * distance);
                        weighted_densities += f64::from(density) * weight;
                        total_weight += weight;
                    }
                },
            );
        });
        if closest_distance == f64::INFINITY {
            return noise_value;
        }

        let average_density = weighted_densities / total_weight;
        let alpha = clamp_f64(closest_distance / 3.0, 0.0, 1.0);
        // `Mth.lerp(double, double, double)` (Mth).
        let lerped = average_density + alpha * (f64::from(noise_value) - average_density);
        lerped as f32
    }

    /// `getBiomeResolver` / `blendBiome(quartX, quartY, quartZ)` (Blender): the blended
    /// biome of a quart, or `None` where the noise biome stays.
    pub fn blend_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> Option<u16> {
        let mut closest_distance = f32::INFINITY;
        let mut closest_biome = None;
        self.height_and_biome.for_each(|key, data| {
            data.iterate_biomes(
                (unpack_chunk_x(key)) << 2,
                quart_y,
                (unpack_chunk_z(key)) << 2,
                |test_x, test_z, biome| {
                    let distance = length2_f32(quart_x - test_x, quart_z - test_z);
                    if !(distance > HEIGHT_BLENDING_RANGE_CELLS as f32) && distance < closest_distance {
                        closest_biome = Some(biome);
                        closest_distance = distance;
                    }
                },
            );
        });
        if closest_distance == f32::INFINITY {
            return None;
        }

        let shift_noise = SHIFT_NOISE.get(f64::from(quart_x), 0.0, f64::from(quart_z)) * 12.0;
        let alpha = clamp_f32(
            (closest_distance + shift_noise) / (HEIGHT_BLENDING_RANGE_CELLS + 1) as f32,
            0.0,
            1.0,
        );
        if alpha > 0.5 {
            None
        } else {
            closest_biome
        }
    }
}

/// The chunk access that `Blender.generateBorderTicks` needs (`ChunkAccess`): block states and fluids, the
/// `MOTION_BLOCKING` height, and the post-processing marks.
pub trait BorderChunk {
    /// `getBlockState(pos)` at block coordinates.
    fn block_state(&self, x: i32, y: i32, z: i32) -> mc_data::block::BlockState;
    /// `getFluidState(pos).isEmpty()`.
    fn fluid_is_empty(&self, x: i32, y: i32, z: i32) -> bool;
    /// `getHeight(Heightmap.Types.MOTION_BLOCKING, x, z)`: the first Y above the highest blocking block.
    fn motion_blocking_height(&self, x: i32, z: i32) -> i32;
    /// `markPosForPostProcessing(pos)`.
    fn mark_pos_for_post_processing(&mut self, x: i32, y: i32, z: i32);
}

/// `Blender.generateBorderTicks(region, chunk)` (Blender): the blocks along the old area's
/// bottom and top, and along the faces that touch a chunk of the other generation, that need a post-processing
/// replay (leaves and fluids, `generateBorderTick`, Blender).
///
/// `blending` is the chunk's own `BlendingData` (`chunk.getBlendingData()`); a chunk without it has no old
/// area and nothing happens. `neighbour_old(dx, dz)` is the `isOldNoiseGeneration` of the horizontal
/// neighbour at `(dx, dz)` (one of the four face neighbours, `Direction.Plane.HORIZONTAL`).
pub fn generate_border_ticks(
    chunk: &mut dyn BorderChunk,
    blending: Option<&BlendingData>,
    neighbour_old: impl Fn(i32, i32) -> bool,
) {
    let Some(data) = blending else {
        return;
    };
    // `isOldNoiseGeneration()` of this chunk is `blendingData != null` (ChunkAccess), so the
    // chunk is old here and the neighbours of the other generation are the ones that differ.
    let old_min_y = data.area_min_y();
    let old_max_y = data.area_max_y();
    fn tick(chunk: &mut dyn BorderChunk, x: i32, y: i32, z: i32) {
        if crate::feature::blocks::is_in_tag(chunk.block_state(x, y, z), "minecraft:leaves") {
            chunk.mark_pos_for_post_processing(x, y, z);
        }
        if !chunk.fluid_is_empty(x, y, z) {
            chunk.mark_pos_for_post_processing(x, y, z);
        }
    }
    for x in 0..16 {
        for z in 0..16 {
            tick(chunk, x, old_min_y - 1, z);
            tick(chunk, x, old_min_y, z);
            tick(chunk, x, old_max_y, z);
            tick(chunk, x, old_max_y + 1, z);
        }
    }
    // `Direction.Plane.HORIZONTAL` order: NORTH, EAST, SOUTH, WEST (Direction). The marks keep this
    // order, and the post-processing replay follows it.
    for (step_x, step_z) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
        // A neighbour of the other generation (`isOldNoiseGeneration() != oldNoiseGeneration`, Blender).
        if neighbour_old(step_x, step_z) {
            continue;
        }
        let min_x = if step_x == 1 { 15 } else { 0 };
        let max_x = if step_x == -1 { 0 } else { 15 };
        let min_z = if step_z == 1 { 15 } else { 0 };
        let max_z = if step_z == -1 { 0 } else { 15 };
        for x in min_x..=max_x {
            for z in min_z..=max_z {
                let max_y = old_max_y.min(chunk.motion_blocking_height(x, z)) + 1;
                for y in old_min_y..max_y {
                    tick(chunk, x, y, z);
                }
            }
        }
    }
}

impl BlendOutput {
    /// The buffer's cell counts `(countX, countZ)`.
    pub fn cell_counts(&self) -> (i32, i32) {
        (self.cell_count_x, self.cell_count_z)
    }

    /// The buffer's first cell `(minCellX, minCellZ)`.
    pub fn min_cells(&self) -> (i32, i32) {
        (self.min_cell_x, self.min_cell_z)
    }

    /// Every buffered alpha, in buffer index order (`cellX + cellZ * countX`).
    pub fn alphas(&self) -> &[f32] {
        &self.alphas
    }

    /// Every buffered offset, in buffer index order.
    pub fn offsets(&self) -> &[f32] {
        &self.offsets
    }

    /// `OutputBuffer.getAlpha(blockX, blockZ)` (Blender): the buffered alpha, or the
    /// blender's own value for a column outside the buffer.
    pub fn alpha(&self, blender: &Blender, block_x: i32, block_z: i32) -> f32 {
        match self.index(block_x, block_z) {
            Some(i) => self.alphas[i],
            None => blender.blend_offset_and_factor(block_x, block_z).0,
        }
    }

    /// `OutputBuffer.getOffset(blockX, blockZ)` (Blender).
    pub fn offset(&self, blender: &Blender, block_x: i32, block_z: i32) -> f32 {
        match self.index(block_x, block_z) {
            Some(i) => self.offsets[i],
            None => blender.blend_offset_and_factor(block_x, block_z).1,
        }
    }

    /// `OutputBuffer.getIndex` (Blender).
    fn index(&self, block_x: i32, block_z: i32) -> Option<usize> {
        let relative_x = (block_x >> 2) - self.min_cell_x;
        let relative_z = (block_z >> 2) - self.min_cell_z;
        if relative_x >= 0 && relative_z >= 0 && relative_x < self.cell_count_x && relative_z < self.cell_count_z {
            Some((relative_x + relative_z * self.cell_count_x) as usize)
        } else {
            None
        }
    }
}
