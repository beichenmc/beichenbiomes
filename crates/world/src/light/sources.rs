//! Port of `ChunkSkyLightSources`
//! (ChunkSkyLightSources): the
//! per-column "lowest sky source Y" map that drives sky-light seeding.
//!
//! `lowest_source_y[x + z*16]` = the lowest y of the sky-lit run — the edge
//! between (x,y,z) and (x,y-1,z) is the first occluding one from the top.
//! Vanilla stores it in a `BitStorage` of `ceil_log2(height + 2)` bits with
//! an `i32::MIN` sentinel meaning "source below the world"; we store raw
//! i16s (any dimension range fits) and keep the sentinel in the accessor.
//! The sentinel is per level: `minY = level.getMinY() - 1`
//! (ChunkSkyLightSources), so the overworld's is -65 and the
//! nether/end's -1.

use mc_data::block::BlockState;
use crate::chunk::{Chunk, HeightRange};
use crate::light::shape::{edge_occludes, edge_occludes_with_props, light_props};

/// `ChunkSkyLightSources.NEGATIVE_INFINITY` — "source extends below world".
pub const NEG_INF: i32 = i32::MIN;

/// Per-chunk sky-source heightmap. Raw value `min_y` (the level floor - 1)
/// means "below the world" (→ `NEG_INF` through `lowest_source_y`,
/// ChunkSkyLightSources).
///
/// Stored lazily (`Option<Box<[i16; 256]>>`) so already-lit (`isLightOn=true`)
/// chunks loaded from disk allocate zero heap bytes until the first block/light
/// edit or unlit-chunk light pass.
#[derive(Clone, Debug)]
pub struct SkyLightSources {
    data: Option<Box<[i16; 256]>>,
    /// `minY = level.getMinY() - 1` (ChunkSkyLightSources).
    min_y: i32,
    /// `level.getMaxY() + 1` — the highest storable edge.
    max_y: i32,
}

impl SkyLightSources {
    /// `new ChunkSkyLightSources(level)` — fresh lazy storage reads as all
    /// `minY` (`SimpleBitStorage` zero-fills; `get(i)` returns `0 + minY`),
    /// i.e. fully sky-lit columns, with zero heap allocation until populated.
    pub fn new(range: HeightRange) -> Self {
        let min_y = range.min_y - 1;
        Self { data: None, min_y, max_y: range.max_y() }
    }

    /// True when the 256-column table has been populated from chunk blocks.
    #[inline]
    pub fn is_populated(&self) -> bool {
        self.data.is_some()
    }

    /// Raw 256-column slice of stored Y values for lossless snapshot serialization,
    /// or `None` if still unpopulated (all columns implicitly `min_y`).
    #[inline]
    pub fn raw_slice_opt(&self) -> Option<&[i16; 256]> {
        self.data.as_deref()
    }

    /// Raw 256-column array of stored Y values (returning all-`min_y` when unpopulated).
    #[inline]
    pub fn to_raw_array(&self) -> [i16; 256] {
        match &self.data {
            Some(d) => **d,
            None => [self.min_y as i16; 256],
        }
    }

    /// Construct directly from a raw 256-column slice previously read via [`Self::to_raw_array`].
    pub fn from_raw_slice(range: HeightRange, raw: [i16; 256]) -> Self {
        let min_y = range.min_y - 1;
        let data = if raw.iter().all(|&v| v == min_y as i16) {
            None
        } else {
            Some(Box::new(raw))
        };
        Self {
            data,
            min_y,
            max_y: range.max_y(),
        }
    }

    #[inline]
    fn idx(x: usize, z: usize) -> usize {
        x + z * 16
    }

    /// Raw stored y (no sentinel translation).
    #[inline]
    fn get_raw(&self, x: usize, z: usize) -> i32 {
        match &self.data {
            Some(d) => d[Self::idx(x, z)] as i32,
            None => self.min_y,
        }
    }

    /// `fillFrom` as a constructor (avoids the `&mut`/`&` borrow conflict
    /// when building sources from an already-built chunk).
    pub fn fill_from_new(chunk: &Chunk) -> Self {
        let mut s = Self::new(chunk.range);
        s.fill_from(chunk);
        s
    }

    /// `SkyLightEngine.getLowestSourceY`'s per-chunk read: the chunk's
    /// stored map verbatim. An unpopulated map reads all-sentinel
    /// (`NEG_INF`) — vanilla's fresh `ChunkSkyLightSources` before
    /// `fillFrom`/`initializeLightSources` — NOT values computed from the
    /// chunk's blocks. Computing on demand here made neighbours that had
    /// not reached `INITIALIZE_LIGHT` yet contribute real sources during
    /// another chunk's `propagateLightSources`, diverging from vanilla
    /// (the parity_light sy-sections above ledges/canopies).
    pub fn lowest_source_y_in_chunk(chunk: &Chunk, x: usize, z: usize) -> i32 {
        chunk.sky_sources.lowest_source_y(x, z)
    }

    #[inline]
    fn set_raw(&mut self, x: usize, z: usize, y: i32) {
        debug_assert!(y >= self.min_y && y <= self.max_y);
        if self.data.is_none() && y == self.min_y {
            return;
        }
        let min_y = self.min_y as i16;
        let data = self.data.get_or_insert_with(|| Box::new([min_y; 256]));
        data[Self::idx(x, z)] = y as i16;
    }

    /// `extendSourcesBelowWorld` (ChunkSkyLightSources).
    #[inline]
    fn extend(&self, v: i32) -> i32 {
        if v == self.min_y { NEG_INF } else { v }
    }

    /// `getLowestSourceY(x, z)` — section-local x/z.
    #[inline]
    pub fn lowest_source_y(&self, x: usize, z: usize) -> i32 {
        self.extend(self.get_raw(x, z))
    }

    /// `getHighestLowestSourceY` — max raw + sentinel translation
    /// (ChunkSkyLightSources).
    pub fn highest_lowest_source_y(&self) -> i32 {
        let max = match &self.data {
            Some(d) => d.iter().copied().max().unwrap_or(self.min_y as i16) as i32,
            None => self.min_y,
        };
        self.extend(max)
    }

    /// `fillFrom(chunk)` (ChunkSkyLightSources).
    ///
    /// Processes sections top-down in cache-linear Y-major order using a
    /// 256-bit `unfinished` column mask with O(1) skips for all-opaque and
    /// all-sky-transparent sections, stopping as soon as every column hits an
    /// occluding edge.
    pub fn fill_from(&mut self, chunk: &Chunk) {
        // `getHighestFilledSectionIndex`: highest section that isn't all air.
        let top_section_index = (0..chunk.range.section_count())
            .rev()
            .find(|&i| chunk.sections[i].as_ref().map_or(false, |s| !s.has_only_air()));

        let Some(top_idx) = top_section_index else {
            // All-air column → sources reach the world's bottom.
            self.data = None;
            return;
        };

        let min_y_i16 = self.min_y as i16;
        let mut buf = self.data.take().unwrap_or_else(|| Box::new([min_y_i16; 256]));
        buf.fill(min_y_i16);

        let min_section = chunk.range.min_section();
        let air_props = light_props(BlockState::AIR);
        let mut unfinished = [u64::MAX; 4];
        let mut all_top_empty = true;
        let mut top_states = [BlockState::AIR; 256];
        let mut top_props = [air_props; 256];

        'sections: for section_index in (0..=top_idx).rev() {
            let sec_base_y = (min_section + section_index as i32) * 16;
            let Some(section) = chunk.sections[section_index].as_deref() else {
                if !all_top_empty {
                    top_states.fill(BlockState::AIR);
                    top_props.fill(air_props);
                    all_top_empty = true;
                }
                continue;
            };
            if section.has_only_air() {
                if !all_top_empty {
                    top_states.fill(BlockState::AIR);
                    top_props.fill(air_props);
                    all_top_empty = true;
                }
                continue;
            }

            // O(1) palette fast path 1: every state in the section unconditionally
            // occludes as bottom → every remaining unfinished column terminates at
            // the top edge of this section.
            if !section.maybe_has(|id| !light_props(BlockState(id)).edge_occludes_always_as_bottom()) {
                let top_y = (sec_base_y + 16).max(self.min_y) as i16;
                for word_idx in 0..4 {
                    let mut mask = unfinished[word_idx];
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        buf[(word_idx << 6) | bit] = top_y;
                        mask &= mask - 1;
                    }
                }
                break 'sections;
            }

            // O(1) palette fast path 2: every incoming top state is empty-shape and
            // every state in the section is sky-transparent (dampening 0 + empty shape)
            // → no edge in this section can occlude, and all exiting top states stay empty.
            if all_top_empty && !section.maybe_has(|id| !light_props(BlockState(id)).is_sky_transparent()) {
                continue;
            }

            // Cache-linear Y-major scan over remaining unfinished columns.
            for y in (0..16usize).rev() {
                let top_y = (sec_base_y + y as i32 + 1).max(self.min_y) as i16;
                for word_idx in 0..4 {
                    let mut mask = unfinished[word_idx];
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        let col = (word_idx << 6) | bit;
                        let x = col & 15;
                        let z = col >> 4;
                        let bottom_state = section.get_block(x, y, z);
                        let bp = light_props(bottom_state);
                        let occluded = if all_top_empty {
                            bp.edge_occludes_always_as_bottom()
                        } else {
                            edge_occludes_with_props(top_states[col], top_props[col], bottom_state, bp)
                        };
                        if occluded {
                            buf[col] = top_y;
                            unfinished[word_idx] &= !(1u64 << bit);
                        } else if !bp.is_empty_shape() {
                            all_top_empty = false;
                            top_states[col] = bottom_state;
                            top_props[col] = bp;
                        } else if !all_top_empty {
                            top_states[col] = BlockState::AIR;
                            top_props[col] = air_props;
                        }
                        mask &= mask - 1;
                    }
                }
                if (unfinished[0] | unfinished[1] | unfinished[2] | unfinished[3]) == 0 {
                    break 'sections;
                }
            }
        }
        self.data = Some(buf);
    }

    /// `findLowestSourceY` (ChunkSkyLightSources): walk the column
    /// down from `topY = sectionToBlockCoord(topSectionY + 1)`; the source
    /// bottom is the `topPos` at the first occluding edge.
    /// Retained as the test reference for `fill_from`.
    #[cfg(test)]
    fn find_lowest_source_y(&self, chunk: &Chunk, top_section_index: usize, x: usize, z: usize) -> i32 {
        let min_section = chunk.range.min_section();
        let mut top_y = (min_section + top_section_index as i32 + 1) * 16;
        let mut top_state = BlockState::AIR;
        for section_index in (0..=top_section_index).rev() {
            match &chunk.sections[section_index] {
                Some(section) if !section.has_only_air() => {
                    for y in (0..16).rev() {
                        let bottom_state = section.get_block(x, y, z);
                        if edge_occludes(top_state, bottom_state) {
                            return top_y;
                        }
                        top_state = bottom_state;
                        top_y -= 1;
                    }
                }
                _ => {
                    top_state = BlockState::AIR;
                    top_y = (min_section + section_index as i32) * 16;
                }
            }
        }
        self.min_y
    }

    /// `update(x, y, z, get)` (ChunkSkyLightSources): maintain the
    /// edges around a changed block at column-local `x`,`z` / world `y`.
    /// `get` resolves a *world* position to a block state — the engine
    /// passes the owning chunk's `get_block` so `self` stays borrowable
    /// (a `&Chunk` argument would fight the `&mut self` slot inside the
    /// chunk; the previous `mem::take` workaround allocated a 512-byte
    /// fresh map per block write).
    pub fn update(&mut self, x: usize, y: i32, z: usize, get: &mut dyn FnMut(i32, i32, i32) -> BlockState) -> bool {
        let upper_edge_y = y + 1;
        let current = self.get_raw(x, z);
        if upper_edge_y < current {
            return false;
        }

        let top_state = get(x as i32, y + 1, z as i32);
        let middle_state = get(x as i32, y, z as i32);
        if self.update_edge(x, z, current, y + 1, top_state, y, middle_state, get) {
            return true;
        }

        let bottom_state = get(x as i32, y - 1, z as i32);
        self.update_edge(x, z, current, y, middle_state, y - 1, bottom_state, get)
    }

    /// `updateEdge` (ChunkSkyLightSources).
    fn update_edge(
        &mut self,
        x: usize,
        z: usize,
        old_edge_y: i32,
        top_y: i32,
        top_state: BlockState,
        bottom_y: i32,
        bottom_state: BlockState,
        get: &mut dyn FnMut(i32, i32, i32) -> BlockState,
    ) -> bool {
        if edge_occludes(top_state, bottom_state) {
            if top_y > old_edge_y {
                self.set_raw(x, z, top_y);
                return true;
            }
        } else if top_y == old_edge_y {
            let v = self.find_lowest_source_below(x, z, bottom_y, bottom_state, get);
            self.set_raw(x, z, v);
            return true;
        }
        false
    }

    /// `findLowestSourceBelow` (ChunkSkyLightSources).
    fn find_lowest_source_below(
        &self,
        x: usize,
        z: usize,
        start_y: i32,
        start_state: BlockState,
        get: &mut dyn FnMut(i32, i32, i32) -> BlockState,
    ) -> i32 {
        let mut top_y = start_y;
        let mut top_state = start_state;
        let mut bottom_y = start_y - 1;
        while bottom_y >= self.min_y {
            let bottom_state = get(x as i32, bottom_y, z as i32);
            if edge_occludes(top_state, bottom_state) {
                return top_y;
            }
            top_state = bottom_state;
            top_y = bottom_y;
            bottom_y -= 1;
        }
        self.min_y
    }
}

/// The overworld shape (`LevelLightEngine`'s derived `Default` only).
impl Default for SkyLightSources {
    fn default() -> Self {
        Self::new(HeightRange::OVERWORLD)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;
    use mc_data::math::{BlockPos, ChunkPos};

    #[test]
    fn fill_from_y_major_matches_column_reference_with_shaped_blocks() {
        let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let glass = Block::from_name("minecraft:glass").unwrap().default_state();
        let fence = Block::from_name("minecraft:oak_fence").unwrap().default_state();
        let slab = Block::from_name("minecraft:oak_slab").unwrap().default_state();
        let stairs = Block::from_name("minecraft:oak_stairs").unwrap().default_state();
        let water = Block::from_name("minecraft:water").unwrap().default_state();

        // Solid floor at section y=0 (y=0..15) so all-opaque fast path fires.
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    chunk.set_block(BlockPos { x, y, z }, stone);
                }
            }
        }
        // Sky-transparent glass section at y=96..111.
        for z in 0..16 {
            for x in 0..16 {
                chunk.set_block(BlockPos { x, y: 100, z }, glass);
            }
        }
        // Mixed shaped blocks in y=64..79 (including section boundary y=64 & y=79)
        // and y=48..63 (including stacked slabs/fences/water).
        chunk.set_block(BlockPos { x: 1, y: 64, z: 1 }, slab); // bottom slab on section boundary!
        chunk.set_block(BlockPos { x: 2, y: 64, z: 2 }, fence);
        chunk.set_block(BlockPos { x: 2, y: 63, z: 2 }, stairs);
        chunk.set_block(BlockPos { x: 3, y: 70, z: 3 }, water);
        chunk.set_block(BlockPos { x: 4, y: 79, z: 4 }, slab);
        chunk.set_block(BlockPos { x: 5, y: 80, z: 5 }, fence);
        chunk.set_block(BlockPos { x: 6, y: 65, z: 6 }, stairs);
        chunk.set_block(BlockPos { x: 6, y: 64, z: 6 }, slab);

        let fast = SkyLightSources::fill_from_new(&chunk);
        let top_idx = (0..chunk.range.section_count())
            .rev()
            .find(|&i| chunk.sections[i].as_ref().map_or(false, |s| !s.has_only_air()))
            .unwrap();
        let ref_src = SkyLightSources::new(chunk.range);
        for z in 0..16 {
            for x in 0..16 {
                let expected = ref_src.extend(ref_src.find_lowest_source_y(&chunk, top_idx, x, z).max(ref_src.min_y));
                assert_eq!(
                    fast.lowest_source_y(x, z),
                    expected,
                    "mismatch at ({x}, {z})"
                );
            }
        }
    }
}
