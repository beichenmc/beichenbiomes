//! `BlendingData` (26.3, `levelgen/blending/BlendingData`): the cell columns an old chunk
//! contributes to a neighbour's blend, and the `Blender` offset that turns a column's surface
//! height into a density offset (`Blender.heightToOffset`).
//!
//! This step ports the data model that the packed NBT carries: the section span, the 16 column
//! heights, and the cell index mapping. The density and biome columns are computed from the old
//! chunk's blocks and biomes (`calculateData`); until that step lands a `BlendingData` reports
//! them as absent, which is vanilla's answer for a column never calculated.
//!
//! Cell layout (`BlendingData`): a column of 16 cells. Inside indices 0..7 cover the
//! section's own quart corner (x and z in 0..=3), and outside indices 7..16 cover the x or z = 4
//! ring that touches the next chunk. `QUARTS_PER_SECTION` is 4 (`QuartPos.fromBlock(16)`).

/// `BlendingData.NO_VALUE` (BlendingData): a column with no recorded height.
pub const NO_VALUE: f32 = 3.402_823_5e38;

/// `BlendingData.CELL_COLUMN_COUNT`: 7 inside plus 9 outside columns. Read from the 26.3 JVM.
pub const CELL_COLUMN_COUNT: usize = 16;

/// `QUARTS_PER_SECTION` (`QuartPos.fromBlock(16)`).
const QUARTS_PER_SECTION: i32 = 4;
const CELL_HORIZONTAL_MAX_INDEX_INSIDE: i32 = QUARTS_PER_SECTION - 1;
const CELL_HORIZONTAL_MAX_INDEX_OUTSIDE: i32 = QUARTS_PER_SECTION;
const CELL_COLUMN_INSIDE_COUNT: i32 = 2 * CELL_HORIZONTAL_MAX_INDEX_INSIDE + 1;

/// `getInsideIndex` (BlendingData).
pub fn inside_index(x: i32, z: i32) -> usize {
    (CELL_HORIZONTAL_MAX_INDEX_INSIDE - x + z) as usize
}

/// `getOutsideIndex` (BlendingData).
pub fn outside_index(x: i32, z: i32) -> usize {
    (CELL_COLUMN_INSIDE_COUNT + x + CELL_HORIZONTAL_MAX_INDEX_OUTSIDE - z) as usize
}

/// `zeroIfNegative` (BlendingData).
fn zero_if_negative(v: i32) -> i32 {
    v.max(0)
}

/// `getX` (BlendingData): the cell x offset of column `index`.
pub fn column_x(index: usize) -> i32 {
    let index = index as i32;
    if index < CELL_COLUMN_INSIDE_COUNT {
        return zero_if_negative(CELL_HORIZONTAL_MAX_INDEX_INSIDE - index);
    }
    let offset = index - CELL_COLUMN_INSIDE_COUNT;
    CELL_HORIZONTAL_MAX_INDEX_OUTSIDE - zero_if_negative(CELL_HORIZONTAL_MAX_INDEX_OUTSIDE - offset)
}

/// `getZ` (BlendingData): the cell z offset of column `index`.
pub fn column_z(index: usize) -> i32 {
    let index = index as i32;
    if index < CELL_COLUMN_INSIDE_COUNT {
        return zero_if_negative(index - CELL_HORIZONTAL_MAX_INDEX_INSIDE);
    }
    let offset = index - CELL_COLUMN_INSIDE_COUNT;
    CELL_HORIZONTAL_MAX_INDEX_OUTSIDE - zero_if_negative(offset - CELL_HORIZONTAL_MAX_INDEX_OUTSIDE)
}

/// `BlendingData` as far as the packed data reaches (BlendingData, 336-347).
#[derive(Clone, Debug, PartialEq)]
pub struct BlendingData {
    /// `areaWithOldGeneration` minimum section (inclusive).
    pub min_section: i32,
    /// `areaWithOldGeneration` maximum section (exclusive).
    pub max_section: i32,
    /// The 16 column heights; `NO_VALUE` where a column has none.
    heights: [f32; CELL_COLUMN_COUNT],
    /// Per column, the cell densities from the bottom of the area up (`cellCountPerColumn`
    /// values); `None` until the column is calculated.
    densities: Vec<Option<Vec<f32>>>,
    /// Per column, the noise biome ids per quart (`quartCountPerColumn` values); `None` until the
    /// column is calculated.
    biomes: Vec<Option<Vec<u16>>>,
    /// `hasCalculatedData` (BlendingData): the columns are computed once.
    has_calculated: bool,
}

/// A chunk's side of the old-generation check, as `Direction8` (`CompositeDirection.Direction8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// The old chunk's content that `BlendingData.calculateData` reads (`ChunkAccess`): block states in
/// block coordinates, the primed WORLD_SURFACE_WG heightmap when it is primed, and noise biome ids.
pub trait OldChunk {
    /// `getBlockState(pos)` at block coordinates inside the chunk.
    fn block_state(&self, x: i32, y: i32, z: i32) -> mc_data::block::BlockState;
    /// `getHeight(WORLD_SURFACE_WG, x, z)` when the heightmap is primed (`hasPrimedHeightmap`), else `None`.
    fn primed_world_surface(&self, x: i32, z: i32) -> Option<i32>;
    /// `getNoiseBiome(quartX, quartY, quartZ)`, as a biome id of the caller's choosing.
    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16;
}

/// `SURFACE_BLOCKS` (BlendingData).
const SURFACE_BLOCKS: [&str; 11] = [
    "minecraft:podzol",
    "minecraft:gravel",
    "minecraft:grass_block",
    "minecraft:stone",
    "minecraft:coarse_dirt",
    "minecraft:sand",
    "minecraft:red_sand",
    "minecraft:mycelium",
    "minecraft:snow_block",
    "minecraft:terracotta",
    "minecraft:dirt",
];

impl BlendingData {
    /// `BlendingData.unpack` (BlendingData): a packed record with no heights gets all
    /// `NO_VALUE`.
    pub fn from_packed(min_section: i32, max_section: i32, heights: Option<&[f32]>) -> Self {
        let mut out = [NO_VALUE; CELL_COLUMN_COUNT];
        if let Some(h) = heights {
            assert_eq!(h.len(), CELL_COLUMN_COUNT, "heights has to be of length {CELL_COLUMN_COUNT}");
            out.copy_from_slice(h);
        }
        Self {
            min_section,
            max_section,
            heights: out,
            densities: vec![None; CELL_COLUMN_COUNT],
            biomes: vec![None; CELL_COLUMN_COUNT],
            has_calculated: false,
        }
    }

    /// `BlendingData.pack` heights (BlendingData): the list is stored only when some
    /// column has a height.
    pub fn packed_heights(&self) -> Option<Vec<f32>> {
        self.heights.iter().any(|&h| h != NO_VALUE).then(|| self.heights.to_vec())
    }

    /// `BlendingData.getHeight(cellX, cellY, cellZ)` (BlendingData). The Y cell does not
    /// affect a height.
    pub fn get_height(&self, cell_x: i32, cell_z: i32) -> f32 {
        if cell_x == CELL_HORIZONTAL_MAX_INDEX_OUTSIDE || cell_z == CELL_HORIZONTAL_MAX_INDEX_OUTSIDE {
            self.heights[outside_index(cell_x, cell_z)]
        } else if cell_x != 0 && cell_z != 0 {
            NO_VALUE
        } else {
            self.heights[inside_index(cell_x, cell_z)]
        }
    }

    /// The density column at `index` (inside or outside, see [`inside_index`]), `None` until calculated.
    pub fn column_densities(&self, index: usize) -> Option<&[f32]> {
        self.densities[index].as_deref()
    }

    /// The biome column at `index`, `None` until calculated.
    pub fn column_biomes(&self, index: usize) -> Option<&[u16]> {
        self.biomes[index].as_deref()
    }

    /// `BlendingData.iterateHeights(minCellX, minCellZ, consumer)` (BlendingData): every
    /// column with a height, in column index order, at `minCell + column offset`.
    pub fn iterate_heights(&self, min_cell_x: i32, min_cell_z: i32, mut consume: impl FnMut(i32, i32, f32)) {
        for (i, &h) in self.heights.iter().enumerate() {
            if h != NO_VALUE {
                consume(min_cell_x + column_x(i), min_cell_z + column_z(i), h);
            }
        }
    }
}

impl BlendingData {
    /// `getMinY` (BlendingData): the bottom cell of the old area, two cells per section.
    fn min_cell_y(&self) -> i32 {
        self.min_section * 2
    }

    /// `getColumnMinY` (BlendingData): the cell of the first density in a column.
    fn column_min_cell_y(&self) -> i32 {
        self.min_cell_y() + 1
    }

    /// `getDensity(column, cellY)` (BlendingData): one column's density at a cell Y,
    /// `NO_VALUE` for a missing column or a cell outside it.
    fn column_density(&self, column: Option<&[f32]>, cell_y: i32) -> f32 {
        let Some(column) = column else {
            return NO_VALUE;
        };
        let y_index = cell_y - self.column_min_cell_y();
        if y_index >= 0 && (y_index as usize) < column.len() {
            column[y_index as usize] * 0.1
        } else {
            NO_VALUE
        }
    }

    /// `BlendingData.getDensity(cellX, cellY, cellZ)` (BlendingData): the density at a cell
    /// of this chunk's area, `NO_VALUE` where the cell has no density (a bad X and Z pair).
    pub fn get_density(&self, cell_x: i32, cell_y: i32, cell_z: i32) -> f32 {
        if cell_y == self.min_cell_y() {
            0.1
        } else if cell_x == CELL_HORIZONTAL_MAX_INDEX_OUTSIDE || cell_z == CELL_HORIZONTAL_MAX_INDEX_OUTSIDE {
            self.column_density(self.densities[outside_index(cell_x, cell_z)].as_deref(), cell_y)
        } else if cell_x != 0 && cell_z != 0 {
            NO_VALUE
        } else {
            self.column_density(self.densities[inside_index(cell_x, cell_z)].as_deref(), cell_y)
        }
    }

    /// `BlendingData.iterateDensities(minCellX, minCellZ, fromCellY, toCellY, consumer)`
    /// (BlendingData): every density of the columns with one, in column index order, from
    /// `fromCellY` up to (not including) `toCellY`, each value already scaled by `0.1`.
    pub fn iterate_densities(
        &self,
        min_cell_x: i32,
        min_cell_z: i32,
        from_cell_y: i32,
        to_cell_y: i32,
        mut consume: impl FnMut(i32, i32, i32, f32),
    ) {
        let min_cell_y = self.column_min_cell_y();
        let min_y_index = (from_cell_y - min_cell_y).max(0);
        let max_y_index = (to_cell_y - min_cell_y).min(self.cells_per_column() as i32);
        for (i, column) in self.densities.iter().enumerate() {
            let Some(column) = column else {
                continue;
            };
            let test_x = min_cell_x + column_x(i);
            let test_z = min_cell_z + column_z(i);
            for y_index in min_y_index..max_y_index {
                consume(test_x, y_index + min_cell_y, test_z, column[y_index as usize] * 0.1);
            }
        }
    }

    /// `BlendingData.iterateBiomes(minCellX, quartY, minCellZ, consumer)` (BlendingData):
    /// the biome of every column that has one at `quartY`, in column index order.
    pub fn iterate_biomes(&self, min_cell_x: i32, quart_y: i32, min_cell_z: i32, mut consume: impl FnMut(i32, i32, u16)) {
        let area_min_quart = self.area_min_y() >> 2;
        let area_max_quart = self.area_max_y() >> 2;
        if quart_y < area_min_quart || quart_y > area_max_quart {
            return;
        }
        let quart_index = (quart_y - area_min_quart) as usize;
        for (i, column) in self.biomes.iter().enumerate() {
            if let Some(biome) = column.as_ref().and_then(|c| c.get(quart_index)) {
                consume(min_cell_x + column_x(i), min_cell_z + column_z(i), *biome);
            }
        }
    }
}

impl BlendingData {
    /// `minBlockY` of the area (`areaWithOldGeneration.getMinY`): the bottom section's first block.
    pub fn area_min_y(&self) -> i32 {
        self.min_section * 16
    }

    /// `areaWithOldGeneration.getMaxY`: the top section's last block.
    pub fn area_max_y(&self) -> i32 {
        self.max_section * 16 - 1
    }

    /// `cellCountPerColumn` (BlendingData): two cells per section.
    fn cells_per_column(&self) -> usize {
        ((self.max_section - self.min_section) * 2) as usize
    }

    /// `quartCountPerColumn` (BlendingData): four quarts per section.
    fn quarts_per_column(&self) -> usize {
        ((self.max_section - self.min_section) * 4) as usize
    }

    /// `getCellYIndex` (BlendingData): the density index of a cell Y.
    fn cell_y_index(&self, cell_y: i32) -> i32 {
        cell_y - (self.min_section * 2 + 1)
    }

    /// `BlendingData.calculateData` (BlendingData): the columns the new neighbour sides
    /// need, computed once from the old chunk.
    pub fn calculate(&mut self, chunk: &dyn OldChunk, sides: &[Side]) {
        if self.has_calculated {
            return;
        }
        let has = |d: Side| sides.contains(&d);
        if has(Side::North) || has(Side::West) || has(Side::NorthWest) {
            self.add_column(inside_index(0, 0), chunk, 0, 0);
        }
        if has(Side::North) {
            for i in 1..QUARTS_PER_SECTION {
                self.add_column(inside_index(i, 0), chunk, 4 * i, 0);
            }
        }
        if has(Side::West) {
            for i in 1..QUARTS_PER_SECTION {
                self.add_column(inside_index(0, i), chunk, 0, 4 * i);
            }
        }
        if has(Side::East) {
            for i in 1..QUARTS_PER_SECTION {
                self.add_column(outside_index(CELL_HORIZONTAL_MAX_INDEX_OUTSIDE, i), chunk, 15, 4 * i);
            }
        }
        if has(Side::South) {
            for i in 0..QUARTS_PER_SECTION {
                self.add_column(outside_index(i, CELL_HORIZONTAL_MAX_INDEX_OUTSIDE), chunk, 4 * i, 15);
            }
        }
        if has(Side::East) && has(Side::NorthEast) {
            self.add_column(outside_index(CELL_HORIZONTAL_MAX_INDEX_OUTSIDE, 0), chunk, 15, 0);
        }
        if has(Side::East) && has(Side::South) && has(Side::SouthEast) {
            self.add_column(outside_index(CELL_HORIZONTAL_MAX_INDEX_OUTSIDE, CELL_HORIZONTAL_MAX_INDEX_OUTSIDE), chunk, 15, 15);
        }
        self.has_calculated = true;
    }

    /// `addValuesForColumn` (BlendingData).
    fn add_column(&mut self, index: usize, chunk: &dyn OldChunk, block_x: i32, block_z: i32) {
        if self.heights[index] == NO_VALUE {
            self.heights[index] = self.height_at_xz(chunk, block_x, block_z) as f32;
        }
        let height = mth_floor(self.heights[index]);
        self.densities[index] = Some(self.density_column(chunk, block_x, block_z, height));
        self.biomes[index] = Some(self.biome_column(chunk, block_x, block_z));
    }

    /// `getHeightAtXZ` (BlendingData): the top surface block below the primed
    /// heightmap, or the area's top when the heightmap is not primed.
    fn height_at_xz(&self, chunk: &dyn OldChunk, block_x: i32, block_z: i32) -> i32 {
        let mut y = match chunk.primed_world_surface(block_x, block_z) {
            Some(h) => h.min(self.area_max_y()),
            None => self.area_max_y(),
        };
        let min_y = self.area_min_y();
        while y > min_y {
            let name = chunk.block_state(block_x, y, block_z).block().name();
            if SURFACE_BLOCKS.contains(&name) {
                return y;
            }
            y -= 1;
        }
        min_y
    }

    /// `getDensityColumn` (BlendingData).
    fn density_column(&self, chunk: &dyn OldChunk, x: i32, z: i32, height: i32) -> Vec<f32> {
        let len = self.cells_per_column();
        let mut densities = vec![-1.0f32; len];
        let mut y = self.area_max_y() + 1;
        let mut last7 = read7(chunk, x, &mut y, z);
        for cell in (0..len - 1).rev() {
            let one = read1(chunk, x, &mut y, z);
            let current7 = read7(chunk, x, &mut y, z);
            densities[cell] = (last7 + one + current7) / 15.0;
            last7 = current7;
        }
        let highest = self.cell_y_index(height.div_euclid(8));
        if highest >= 0 && (highest as usize) < len - 1 {
            let h = highest as usize;
            let in_cell = ((height as f32 + 0.5) % 8.0) / 8.0;
            let amplitude = (1.0 - in_cell) / in_cell;
            let max = amplitude.max(1.0) * 0.25;
            densities[h + 1] = -amplitude / max;
            densities[h] = 1.0 / max;
        }
        densities
    }

    /// `getBiomeColumn` (BlendingData).
    fn biome_column(&self, chunk: &dyn OldChunk, block_x: i32, block_z: i32) -> Vec<u16> {
        let base = self.area_min_y() >> 2;
        (0..self.quarts_per_column())
            .map(|q| chunk.noise_biome(block_x >> 2, q as i32 + base, block_z >> 2))
            .collect()
    }
}

/// `Mth.floor` for a float.
fn mth_floor(v: f32) -> i32 {
    v.floor() as i32
}

/// `read1` (BlendingData): one cell's ground sample one block below `y`.
fn read1(chunk: &dyn OldChunk, x: i32, y: &mut i32, z: i32) -> f32 {
    *y -= 1;
    if is_ground(chunk.block_state(x, *y, z)) {
        1.0
    } else {
        -1.0
    }
}

/// `read7` (BlendingData): seven samples in a row.
fn read7(chunk: &dyn OldChunk, x: i32, y: &mut i32, z: i32) -> f32 {
    let mut sum = 0.0f32;
    for _ in 0..7 {
        sum += read1(chunk, x, y, z);
    }
    sum
}

/// `isGround` (BlendingData): solid ground, not leaves, logs or mushroom blocks.
fn is_ground(state: mc_data::block::BlockState) -> bool {
    if state.is_air() {
        return false;
    }
    let block = state.block();
    if block.is_in_tag("minecraft:leaves") || block.is_in_tag("minecraft:logs") {
        return false;
    }
    if matches!(block.name(), "minecraft:brown_mushroom_block" | "minecraft:red_mushroom_block") {
        return false;
    }
    !state.collision_shape().is_empty()
}

/// `Blender.heightToOffset` (Blender): the density offset of a surface height. The
/// modulus is `Mth.positiveModulo` on doubles (Mth).
pub fn height_to_offset(height: f64) -> f64 {
    let target_y = height + 0.5;
    let target_y_mod = (target_y % 8.0 + 8.0) % 8.0;
    1.0 * (32.0 * (target_y - 128.0) - 3.0 * (target_y - 120.0) * target_y_mod + 3.0 * target_y_mod * target_y_mod)
        / (128.0 * (32.0 - 3.0 * target_y_mod))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixture() -> Value {
        let text = include_str!("../tests/fixtures/blending-26_3.json");
        serde_json::from_str(text).expect("blending fixture")
    }

    fn fixture_heights(v: &Value) -> Vec<f32> {
        v["heights"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| f32::from_bits(b.as_u64().unwrap() as u32))
            .collect()
    }

    #[test]
    fn index_mapping_matches_the_26_3_jvm() {
        // Inside cells (x, z in 0..=3) and the x = 4 / z = 4 ring, through the same heights.
        let v = fixture();
        let heights = fixture_heights(&v);
        let data = BlendingData::from_packed(-4, 20, Some(&heights));
        for row in v["getHeight"].as_array().unwrap() {
            let r = row.as_array().unwrap();
            let (x, z) = (r[0].as_i64().unwrap() as i32, r[1].as_i64().unwrap() as i32);
            let want = f32::from_bits(r[2].as_u64().unwrap() as u32);
            assert_eq!(data.get_height(x, z).to_bits(), want.to_bits(), "getHeight({x}, 0, {z})");
        }
    }

    #[test]
    fn iterate_heights_visits_columns_in_the_jvm_order() {
        let v = fixture();
        let heights = fixture_heights(&v);
        let data = BlendingData::from_packed(-4, 20, Some(&heights));
        let mut got = Vec::new();
        data.iterate_heights(0, 0, |x, z, h| got.push((x, z, h.to_bits())));
        let want: Vec<(i32, i32, u32)> = v["iterateHeights"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let r = r.as_array().unwrap();
                (r[0].as_i64().unwrap() as i32, r[1].as_i64().unwrap() as i32, r[2].as_u64().unwrap() as u32)
            })
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn height_to_offset_matches_the_jvm_bits() {
        let v = fixture();
        for pair in v["heightToOffset"].as_array().unwrap() {
            let p = pair.as_array().unwrap();
            // Each pair is (input bits, output bits) of Java doubles, as signed longs.
            let input = f64::from_bits(p[0].as_i64().unwrap() as u64);
            let want = f64::from_bits(p[1].as_i64().unwrap() as u64);
            assert_eq!(height_to_offset(input).to_bits(), want.to_bits(), "heightToOffset({input})");
        }
    }

    #[test]
    fn packed_heights_round_trip_and_absent_heights_are_no_value() {
        let heights: Vec<f32> = (0..CELL_COLUMN_COUNT).map(|i| i as f32 * 0.5).collect();
        let data = BlendingData::from_packed(-4, 20, Some(&heights));
        assert_eq!(data.packed_heights(), Some(heights));
        let empty = BlendingData::from_packed(-4, 20, None);
        assert_eq!(empty.packed_heights(), None, "no heights is stored as no list");
        assert_eq!(empty.get_height(0, 0), NO_VALUE);
    }
}
