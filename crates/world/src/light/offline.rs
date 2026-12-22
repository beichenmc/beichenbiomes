//! Zero-clone, zero-HashMap, partition-parallel exact offline lighting engine
//! for initial chunk lighting (`has_stored_light == false`, `track_dirty == false`).
//!
//! Produces 100% bit-exact `SkyLight` and `BlockLight` layers matching
//! [`crate::light::LevelLightEngine::initialize_chunk`] + [`crate::light::LevelLightEngine::run_updates`]
//! across any bounded rectangular window of chunks while eliminating:
//! - Per-worker `Chunk::light_shell_clone()` (zero `Arc<Section>` refcount churn,
//!   zero `Heightmaps::new`, zero `SkyLightSources` cloning).
//! - 1.3–1.9× sub-tile halo duplication (each chunk is initialized and lit in a
//!   single disjoint partition, with lightweight cross-seam `BorderRay` exchange).
//! - All `FxHashMap` / `FxHashSet` bookkeeping (`ColumnSectionStates`, `top_sections`,
//!   `columns_with_sources`, `deferred`, `queued`, `retained`, `pending_unretain`).

use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

use crate::chunk::{Chunk, HeightRange};
use crate::light::engine::{
    block_node, crossed_section_edge, node_x, node_y, node_z, qentry, repeat_first_layer,
};
use crate::light::layer::{layer_index, LightData, SectionLight};
use crate::light::shape::{self, Dir, LightProps, LightShapeTable, DIRS};
use crate::light::sources::NEG_INF;

/// Maximum number of light sections supported by the `u32` section bitmasks
/// (Overworld = 26, Nether/End = 18).
pub const MAX_OFFLINE_LIGHT_SECTIONS: usize = 32;

/// A single increase-BFS ray crossing from one disjoint partition into another.
#[derive(Clone, Copy, Debug)]
pub struct BorderRay {
    /// Destination partition id (`0..grid.num_parts()`).
    pub target_part: u16,
    /// Propagation direction ordinal (`Dir::ordinal()`).
    pub dir: u8,
    /// New light level arriving at `to` (`1..=15`).
    pub new_level: u8,
    /// Bit 0: `to_empty` (`is_empty_shape(to_state)`).
    /// Bits 1..8: `empty_below` count (sky layer only).
    pub flags_and_empty_below: u8,
    /// Packed `BlockPos` of destination cell.
    pub to: i64,
}

impl BorderRay {
    #[inline(always)]
    fn new(target_part: u16, dir: Dir, new_level: i32, to_empty: bool, empty_below: i32, to: i64) -> Self {
        let eb = (empty_below.clamp(0, 127) as u8) << 1;
        Self {
            target_part,
            dir: dir.ordinal(),
            new_level: new_level as u8,
            flags_and_empty_below: eb | u8::from(to_empty),
            to,
        }
    }

    #[inline(always)]
    fn to_empty(self) -> bool {
        (self.flags_and_empty_below & 1) != 0
    }

    #[inline(always)]
    fn empty_below(self) -> i32 {
        (self.flags_and_empty_below >> 1) as i32
    }
}

/// Read-only dense grid over a bounded chunk window (`[x0..x0+w) × [z0..z0+h)`),
/// carrying precomputed section-existence masks and disjoint partition ownership.
pub struct OfflineLightGrid<'a> {
    x0: i32,
    z0: i32,
    w: usize,
    h: usize,
    range: HeightRange,
    min_light_section: i32,
    light_sections: usize,
    has_sky: bool,
    chunks: Vec<Option<&'a Chunk>>,
    /// Position of each slot in `order`, or `u32::MAX` if not initialized in `order`.
    ranks: Vec<u32>,
    /// Light-section bitmask present in each chunk BEFORE its own `propagate_sources_sky`.
    before_masks: Vec<u32>,
    /// Light-section bitmask present in each chunk AFTER all chunks in `order` initialize.
    full_masks: Vec<u32>,
    /// Minimum initialized light-section index (`0..light_sections`) across the whole grid.
    global_min_li: i32,
    /// Disjoint partition assignment per slot (`0..num_parts`).
    part_of: Vec<u16>,
    /// Local slot index inside the owning partition's `lights` vec.
    local_of: Vec<u32>,
    /// Number of slots belonging to each partition.
    part_sizes: Vec<usize>,
    /// Grid slots belonging to each partition (in `(gz, gx)` order).
    part_slots: Vec<Vec<usize>>,
}

impl<'a> OfflineLightGrid<'a> {
    /// Build a read-only offline lighting grid over `[x0..=x1] × [z0..=z1]`.
    ///
    /// Returns `None` if no chunks are present or `range.light_sections() > 32`.
    pub fn new(
        x0: i32,
        x1: i32,
        z0: i32,
        z1: i32,
        order: &[ChunkPos],
        has_sky: bool,
        target_parts: usize,
        mut get_chunk: impl FnMut(ChunkPos) -> Option<&'a Chunk>,
    ) -> Option<Self> {
        if x1 < x0 || z1 < z0 {
            return None;
        }
        let w = (x1 - x0 + 1) as usize;
        let h = (z1 - z0 + 1) as usize;
        let total = w * h;
        let mut chunks: Vec<Option<&'a Chunk>> = Vec::with_capacity(total);
        let mut range_opt: Option<HeightRange> = None;
        for gz in 0..h {
            let cz = z0 + gz as i32;
            for gx in 0..w {
                let cx = x0 + gx as i32;
                let c = get_chunk(ChunkPos::new(cx, cz));
                if let Some(ch) = c {
                    if let Some(r) = range_opt {
                        if r != ch.range {
                            return None;
                        }
                    } else {
                        range_opt = Some(ch.range);
                    }
                }
                chunks.push(c);
            }
        }
        let range = range_opt?;
        let light_sections = range.light_sections();
        if light_sections == 0 || light_sections > MAX_OFFLINE_LIGHT_SECTIONS {
            return None;
        }
        let min_light_section = range.min_light_section();
        let valid_light_mask: u32 = if light_sections == 32 {
            u32::MAX
        } else {
            (1u32 << light_sections) - 1
        };

        let mut ranks = vec![u32::MAX; total];
        for (idx, &pos) in order.iter().enumerate() {
            let dx = pos.x.wrapping_sub(x0) as u32;
            let dz = pos.z.wrapping_sub(z0) as u32;
            if (dx as usize) < w && (dz as usize) < h {
                let slot = dz as usize * w + dx as usize;
                if chunks[slot].is_some() && ranks[slot] == u32::MAX {
                    ranks[slot] = idx as u32;
                }
            }
        }

        // Compute per-chunk expanded light-section mask from non-empty content sections.
        // Content section `i` maps to light section `i + 1` (since `min_light_section = min_section - 1`),
        // and bumps `i`, `i + 1`, `i + 2` across the 3×3 XZ neighborhood.
        let mut expanded = vec![0u32; total];
        let sec_count = range.section_count();
        for slot in 0..total {
            if ranks[slot] == u32::MAX {
                continue;
            }
            let Some(chunk) = chunks[slot] else { continue };
            let mut non_empty = 0u32;
            for i in 0..sec_count {
                if chunk.sections[i].as_deref().is_some_and(|s| !s.has_only_air()) {
                    non_empty |= 1u32 << i;
                }
            }
            if non_empty != 0 {
                let m = non_empty << 1;
                expanded[slot] = (m | (m << 1) | (m >> 1)) & valid_light_mask;
            }
        }

        let mut before_masks = vec![0u32; total];
        let mut full_masks = vec![0u32; total];
        let mut any_sections_mask = 0u32;
        for gz in 0..h {
            for gx in 0..w {
                let slot = gz * w + gx;
                if chunks[slot].is_none() {
                    continue;
                }
                let my_rank = ranks[slot];
                let mut before = 0u32;
                let mut full = 0u32;
                let nz0 = gz.saturating_sub(1);
                let nz1 = (gz + 1).min(h - 1);
                let nx0 = gx.saturating_sub(1);
                let nx1 = (gx + 1).min(w - 1);
                for nz in nz0..=nz1 {
                    let row = nz * w;
                    for nx in nx0..=nx1 {
                        let nb = row + nx;
                        let em = expanded[nb];
                        if em == 0 {
                            continue;
                        }
                        full |= em;
                        if my_rank != u32::MAX && ranks[nb] <= my_rank {
                            before |= em;
                        }
                    }
                }
                before_masks[slot] = before;
                full_masks[slot] = full;
                any_sections_mask |= full;
            }
        }

        let global_min_li = if any_sections_mask != 0 {
            any_sections_mask.trailing_zeros() as i32
        } else {
            light_sections as i32
        };

        // Partition the grid into `<= target_parts` disjoint 2D sub-rectangles minimizing
        // internal seam length (zero overlap / zero halo duplication).
        //
        // When `has_sky`, increase-only BFS is 100% order-independent (pure max-plus)
        // across partition seams whenever no seam-adjacent chunk has an empty (non-storing)
        // section below its highest storing section down to `global_min_li` (`empty_below == 0`).
        // If a rare floating-island / empty-underneath chunk touches an internal seam,
        // collapse to 1 partition so vanilla's exact `(z, x)` FIFO tie-breaking for
        // `propagate_from_empty_sections` is preserved bit-for-bit.
        let req_parts = target_parts.clamp(1, total).min(64);
        let (mut nx_parts, mut nz_parts) = choose_disjoint_grid(w, h, req_parts);
        if has_sky && nx_parts * nz_parts > 1 {
            let chunk_has_empty_below = |slot: usize| -> bool {
                let m = full_masks[slot];
                if m == 0 {
                    return false;
                }
                let hi = (31 - m.leading_zeros()) as i32;
                let span = (hi - global_min_li + 1) as u32;
                let expected = if span >= 32 {
                    u32::MAX
                } else {
                    ((1u32 << span) - 1) << (global_min_li as u32)
                };
                m != expected
            };
            let mut seam_has_gap = false;
            for px in 1..nx_parts {
                let x_right = (w * px) / nx_parts;
                let x_left = x_right - 1;
                for gz in 0..h {
                    if chunk_has_empty_below(gz * w + x_left)
                        || chunk_has_empty_below(gz * w + x_right)
                    {
                        seam_has_gap = true;
                        break;
                    }
                }
                if seam_has_gap {
                    break;
                }
            }
            if !seam_has_gap {
                for pz in 1..nz_parts {
                    let z_bot = (h * pz) / nz_parts;
                    let z_top = z_bot - 1;
                    for gx in 0..w {
                        if chunk_has_empty_below(z_top * w + gx)
                            || chunk_has_empty_below(z_bot * w + gx)
                        {
                            seam_has_gap = true;
                            break;
                        }
                    }
                    if seam_has_gap {
                        break;
                    }
                }
            }
            if seam_has_gap {
                nx_parts = 1;
                nz_parts = 1;
            }
        }
        let num_parts = nx_parts * nz_parts;
        let mut part_of = vec![0u16; total];
        let mut local_of = vec![0u32; total];
        let mut part_slots = vec![Vec::new(); num_parts];

        for pz in 0..nz_parts {
            let rz0 = (h * pz) / nz_parts;
            let rz1 = (h * (pz + 1)) / nz_parts;
            for px in 0..nx_parts {
                let rx0 = (w * px) / nx_parts;
                let rx1 = (w * (px + 1)) / nx_parts;
                let pid = pz * nx_parts + px;
                let slots_vec = &mut part_slots[pid];
                slots_vec.reserve((rz1 - rz0) * (rx1 - rx0));
                for gz in rz0..rz1 {
                    let row = gz * w;
                    for gx in rx0..rx1 {
                        let slot = row + gx;
                        part_of[slot] = pid as u16;
                        local_of[slot] = slots_vec.len() as u32;
                        slots_vec.push(slot);
                    }
                }
            }
        }
        let part_sizes: Vec<usize> = part_slots.iter().map(Vec::len).collect();

        Some(Self {
            x0,
            z0,
            w,
            h,
            range,
            min_light_section,
            light_sections,
            has_sky,
            chunks,
            ranks,
            before_masks,
            full_masks,
            global_min_li,
            part_of,
            local_of,
            part_sizes,
            part_slots,
        })
    }

    #[inline(always)]
    pub fn num_parts(&self) -> usize {
        self.part_sizes.len()
    }

    #[inline(always)]
    pub fn has_sky(&self) -> bool {
        self.has_sky
    }

    #[inline(always)]
    fn slot_of_chunk(&self, cx: i32, cz: i32) -> Option<usize> {
        let dx = cx.wrapping_sub(self.x0) as u32;
        let dz = cz.wrapping_sub(self.z0) as u32;
        if (dx as usize) < self.w && (dz as usize) < self.h {
            Some(dz as usize * self.w + dx as usize)
        } else {
            None
        }
    }

    #[inline(always)]
    fn light_idx(&self, sec_y: i32) -> Option<usize> {
        let idx = sec_y - self.min_light_section;
        if (idx as u32) < (self.light_sections as u32) {
            Some(idx as usize)
        } else {
            None
        }
    }

    #[inline(always)]
    fn chunk_pos_of_slot(&self, slot: usize) -> ChunkPos {
        let gx = (slot % self.w) as i32;
        let gz = (slot / self.w) as i32;
        ChunkPos::new(self.x0 + gx, self.z0 + gz)
    }

    /// Initialize one disjoint partition (`part_id in 0..num_parts()`):
    /// allocates per-chunk `Box<[SectionLight]>`, seeds block emitters and sky
    /// sources with bit-exact `(z, x)` section-creation semantics.
    ///
    /// Pure over `&self`, so callers can run all partitions in parallel.
    pub fn init_part(&self, part_id: usize) -> OfflineLightPart {
        let slots = &self.part_slots[part_id];
        let mut lights: Vec<Option<Box<[SectionLight]>>> = Vec::with_capacity(slots.len());
        let mut block_inc: Vec<i64> = Vec::with_capacity(256);
        let mut sky_inc: Vec<i64> = if self.has_sky {
            Vec::with_capacity(slots.len() * 64)
        } else {
            Vec::new()
        };
        let table = shape::light_table();
        let min_sec = self.range.min_section();

        for &slot in slots {
            let Some(chunk) = self.chunks[slot] else {
                lights.push(None);
                continue;
            };
            let full_mask = self.full_masks[slot];
            let mut sec_lights: Box<[SectionLight]> = (0..self.light_sections)
                .map(|_| SectionLight::default())
                .collect();

            // Block layer: every initialized section starts `Empty`.
            let mut m = full_mask;
            while m != 0 {
                let li = m.trailing_zeros() as usize;
                m &= m - 1;
                sec_lights[li].block = LightData::Empty;
            }

            let in_order = self.ranks[slot] != u32::MAX;
            if in_order {
                let pos = self.chunk_pos_of_slot(slot);
                let base_x = pos.x << 4;
                let base_z = pos.z << 4;

                // Block emitters (`propagate_sources_block`).
                for (i, sec) in chunk.sections.iter().enumerate() {
                    let Some(sec) = sec.as_deref() else { continue };
                    if !sec.maybe_has(|v| table.props(BlockState(v)).emission() != 0) {
                        continue;
                    }
                    let base_y = (min_sec + i as i32) << 4;
                    sec.states.for_each_value(|v, x, y, z| {
                        let props = table.props(BlockState(v));
                        let emission = props.emission() as i32;
                        if emission > 0 {
                            let node = block_node(base_x + x as i32, base_y + y as i32, base_z + z as i32);
                            block_inc.push(node);
                            block_inc.push(qentry::increase_emission(emission, props.is_empty_shape()));
                        }
                    });
                }

                // Sky seeding (`propagate_sources_sky` + later-neighbor section creation).
                if self.has_sky {
                    let before_mask = self.before_masks[slot];
                    let mut bm = before_mask;
                    while bm != 0 {
                        let li = bm.trailing_zeros() as usize;
                        bm &= bm - 1;
                        sec_lights[li].sky = LightData::Empty;
                    }
                    if before_mask != 0 {
                        self.seed_sky_chunk(slot, pos, chunk, before_mask, &mut sec_lights, &mut sky_inc);
                    }
                    let later_mask = full_mask & !before_mask;
                    if later_mask != 0 {
                        let top_before_li = if before_mask == 0 {
                            0usize
                        } else {
                            (32 - before_mask.leading_zeros()) as usize
                        };
                        let mut lm = later_mask;
                        while lm != 0 {
                            let li = lm.trailing_zeros() as usize;
                            lm &= lm - 1;
                            if before_mask == 0 || li >= top_before_li {
                                sec_lights[li].sky = LightData::Filled(15);
                            } else {
                                let above_bits = before_mask & !((1u32 << (li + 1)) - 1);
                                if above_bits != 0 {
                                    let above_li = above_bits.trailing_zeros() as usize;
                                    sec_lights[li].sky = repeat_first_layer(&sec_lights[above_li].sky);
                                } else {
                                    sec_lights[li].sky = LightData::Filled(15);
                                }
                            }
                        }
                    }
                }
            } else if self.has_sky {
                // Chunk present in grid but not in `order`: never ran `propagate_sources_sky`,
                // so all neighbor-initialized sky sections stay `Empty`.
                let mut sm = full_mask;
                while sm != 0 {
                    let li = sm.trailing_zeros() as usize;
                    sm &= sm - 1;
                    sec_lights[li].sky = LightData::Empty;
                }
            }

            lights.push(Some(sec_lights));
        }

        OfflineLightPart {
            part_id: part_id as u16,
            lights,
            block_inc,
            sky_inc,
            out_rays: Vec::new(),
        }
    }

    fn seed_sky_chunk(
        &self,
        slot: usize,
        pos: ChunkPos,
        chunk: &Chunk,
        before_mask: u32,
        sec_lights: &mut [SectionLight],
        inc: &mut Vec<i64>,
    ) {
        let gx = slot % self.w;
        let gz = slot / self.w;
        let section_min_x = pos.x << 4;
        let section_min_z = pos.z << 4;

        let mut own_arr = [NEG_INF; 256];
        let mut own_highest = NEG_INF;
        let mut own_lowest_min = i32::MAX;
        for z in 0..16usize {
            let row = z << 4;
            for x in 0..16usize {
                let v = chunk.sky_sources.lowest_source_y(x, z);
                own_arr[row | x] = v;
                if v > own_highest {
                    own_highest = v;
                }
                if v < own_lowest_min {
                    own_lowest_min = v;
                }
            }
        }

        let snap_neighbor = |nb_opt: Option<&Chunk>, border: fn(usize) -> (usize, usize)| -> ([i32; 16], i32) {
            match nb_opt {
                Some(c) => {
                    let mut arr = [NEG_INF; 16];
                    for (i, dst) in arr.iter_mut().enumerate() {
                        let (x, z) = border(i);
                        *dst = c.sky_sources.lowest_source_y(x, z);
                    }
                    (arr, c.sky_sources.highest_lowest_source_y())
                }
                None => ([NEG_INF; 16], NEG_INF),
            }
        };
        let nb_n = if gz > 0 { self.chunks[(gz - 1) * self.w + gx] } else { None };
        let nb_s = if gz + 1 < self.h { self.chunks[(gz + 1) * self.w + gx] } else { None };
        let nb_w = if gx > 0 { self.chunks[gz * self.w + (gx - 1)] } else { None };
        let nb_e = if gx + 1 < self.w { self.chunks[gz * self.w + (gx + 1)] } else { None };

        let (north_arr, north_highest) = snap_neighbor(nb_n, |i| (i, 15));
        let (south_arr, south_highest) = snap_neighbor(nb_s, |i| (i, 0));
        let (west_arr, west_highest) = snap_neighbor(nb_w, |i| (15, i));
        let (east_arr, east_highest) = snap_neighbor(nb_e, |i| (0, i));
        let any_neighbor_highest = north_highest
            .max(south_highest)
            .max(west_highest)
            .max(east_highest);

        let top_li = (31 - before_mask.leading_zeros()) as i32;
        let min_li = before_mask.trailing_zeros() as i32;
        let mut li = top_li;
        while li >= min_li {
            if (before_mask & (1u32 << li)) == 0 {
                li -= 1;
                continue;
            }
            let sy = self.min_light_section + li;
            let section_min_y = sy << 4;
            let section_max_y = section_min_y + 15;
            let slot_sky = &mut sec_lights[li as usize].sky;
            let mut sources_below = false;

            if own_highest <= section_min_y {
                *slot_sky = LightData::Filled(15);
                if own_highest < section_min_y && any_neighbor_highest <= section_min_y {
                    sources_below = true;
                } else {
                    for z in 0..16usize {
                        let z_border = z == 0 || z == 15;
                        for x in 0..16usize {
                            let lowest = own_arr[z * 16 + x];
                            if lowest < section_min_y {
                                sources_below = true;
                            }
                            if !z_border && x != 0 && x != 15 {
                                if lowest == section_min_y {
                                    let node = block_node(
                                        section_min_x + x as i32,
                                        section_min_y,
                                        section_min_z + z as i32,
                                    );
                                    inc.push(node);
                                    inc.push(qentry::sky_source(true, false, false, false, false));
                                }
                                continue;
                            }
                            let n_low = if z == 0 { north_arr[x] } else { own_arr[(z - 1) * 16 + x] };
                            let s_low = if z == 15 { south_arr[x] } else { own_arr[(z + 1) * 16 + x] };
                            let w_low = if x == 0 { west_arr[z] } else { own_arr[z * 16 + x - 1] };
                            let e_low = if x == 15 { east_arr[z] } else { own_arr[z * 16 + x + 1] };
                            let neighbor_lowest = n_low.max(s_low).max(w_low).max(e_low);
                            if neighbor_lowest <= section_min_y && lowest < section_min_y {
                                continue;
                            }
                            let mut y = section_max_y.min(neighbor_lowest - 1).max(section_min_y);
                            while y >= section_min_y {
                                if y == lowest || y < neighbor_lowest {
                                    let node = block_node(
                                        section_min_x + x as i32,
                                        y,
                                        section_min_z + z as i32,
                                    );
                                    inc.push(node);
                                    inc.push(qentry::sky_source(
                                        y == lowest,
                                        y < n_low,
                                        y < s_low,
                                        y < w_low,
                                        y < e_low,
                                    ));
                                }
                                y -= 1;
                            }
                        }
                    }
                }
            } else if own_lowest_min <= section_max_y {
                // Materialize the 2 KiB layer ONCE for this section (zero per-block `Arc::make_mut`).
                let buf = slot_sky.materialize();
                for z in 0..16usize {
                    let z_row = z << 4;
                    for x in 0..16usize {
                        let lowest = own_arr[z_row | x];
                        if lowest > section_max_y {
                            continue;
                        }
                        let n_low = if z == 0 { north_arr[x] } else { own_arr[(z - 1) * 16 + x] };
                        let s_low = if z == 15 { south_arr[x] } else { own_arr[(z + 1) * 16 + x] };
                        let w_low = if x == 0 { west_arr[z] } else { own_arr[z_row | (x - 1)] };
                        let e_low = if x == 15 { east_arr[z] } else { own_arr[z_row | (x + 1)] };
                        let neighbor_lowest = n_low.max(s_low).max(w_low).max(e_low);

                        let y_end = section_min_y.max(lowest);
                        let bx = section_min_x + x as i32;
                        let bz = section_min_z + z as i32;
                        let xz_idx = z_row | x;
                        let shift = (xz_idx & 1) * 4;
                        let nibble_mask = 0xFu8 << shift;
                        let mut y = section_max_y;
                        while y >= y_end {
                            let idx = (((y & 15) as usize) << 8) | xz_idx;
                            buf[idx >> 1] |= nibble_mask;
                            if y == lowest || y < neighbor_lowest {
                                inc.push(block_node(bx, y, bz));
                                inc.push(qentry::sky_source(
                                    y == lowest,
                                    y < n_low,
                                    y < s_low,
                                    y < w_low,
                                    y < e_low,
                                ));
                            }
                            y -= 1;
                        }
                        if lowest < section_min_y {
                            sources_below = true;
                        }
                    }
                }
            }

            if !sources_below {
                break;
            }
            li -= 1;
        }
    }

    /// Extract finished `Box<[SectionLight]>` layers for every chunk in `save`
    /// (`[sx0..=sx1] × [sz0..=sz1]`) from the completed partitions.
    pub fn collect_save_lights(
        &self,
        parts: &mut [OfflineLightPart],
        sx0: i32,
        sx1: i32,
        sz0: i32,
        sz1: i32,
    ) -> Vec<(ChunkPos, Box<[SectionLight]>)> {
        let mut out = Vec::with_capacity(((sx1 - sx0 + 1).max(0) * (sz1 - sz0 + 1).max(0)) as usize);
        for cz in sz0..=sz1 {
            for cx in sx0..=sx1 {
                let Some(slot) = self.slot_of_chunk(cx, cz) else { continue };
                let pid = self.part_of[slot] as usize;
                let local = self.local_of[slot] as usize;
                if let Some(light) = parts[pid].lights[local].take() {
                    out.push((ChunkPos::new(cx, cz), light));
                }
            }
        }
        out
    }

    /// Run single-threaded offline relight over the entire grid (1 partition, zero border rays).
    pub fn run_sequential(&self) -> OfflineLightPart {
        debug_assert_eq!(self.num_parts(), 1);
        let mut part = self.init_part(0);
        part.drain_block(self);
        if self.has_sky {
            part.drain_sky(self);
        }
        part
    }
}

/// Mutable light storage and BFS queues owned exclusively by one disjoint partition.
pub struct OfflineLightPart {
    part_id: u16,
    lights: Vec<Option<Box<[SectionLight]>>>,
    block_inc: Vec<i64>,
    sky_inc: Vec<i64>,
    out_rays: Vec<BorderRay>,
}

impl OfflineLightPart {
    #[inline(always)]
    pub fn take_out_rays(&mut self) -> Vec<BorderRay> {
        std::mem::take(&mut self.out_rays)
    }

    #[inline(always)]
    pub fn has_block_work(&self) -> bool {
        !self.block_inc.is_empty()
    }

    #[inline(always)]
    pub fn has_sky_work(&self) -> bool {
        !self.sky_inc.is_empty()
    }

    /// Drain this partition's `block_inc` queue until empty, recording any rays
    /// that cross into another partition in `self.out_rays`.
    pub fn drain_block(&mut self, grid: &OfflineLightGrid<'_>) {
        if self.block_inc.is_empty() {
            return;
        }
        let table = shape::light_table();
        let mut queue = std::mem::take(&mut self.block_inc);
        self.drain_layer::<false>(grid, table, &mut queue);
        queue.clear();
        self.block_inc = queue;
    }

    /// Drain this partition's `sky_inc` queue until empty, recording any rays
    /// that cross into another partition in `self.out_rays`.
    pub fn drain_sky(&mut self, grid: &OfflineLightGrid<'_>) {
        if self.sky_inc.is_empty() {
            return;
        }
        let table = shape::light_table();
        let mut queue = std::mem::take(&mut self.sky_inc);
        self.drain_layer::<true>(grid, table, &mut queue);
        queue.clear();
        self.sky_inc = queue;
    }

    /// Apply incoming cross-partition `BorderRay`s targeting this partition for
    /// either block (`SKY = false`) or sky (`SKY = true`) light, enqueuing any
    /// raised cells for the next `drain_{block,sky}` round.
    pub fn apply_border_rays<const SKY: bool>(
        &mut self,
        grid: &OfflineLightGrid<'_>,
        rays: &[BorderRay],
    ) {
        if rays.is_empty() {
            return;
        }
        let queue = if SKY { &mut self.sky_inc } else { &mut self.block_inc };
        for &ray in rays {
            let x = node_x(ray.to);
            let y = node_y(ray.to);
            let z = node_z(ray.to);
            let Some(slot) = grid.slot_of_chunk(x >> 4, z >> 4) else { continue };
            debug_assert_eq!(grid.part_of[slot], self.part_id);
            let Some(li) = grid.light_idx(y >> 4) else { continue };
            let local = grid.local_of[slot] as usize;
            let Some(sec_lights) = self.lights[local].as_deref_mut() else { continue };
            let layer = if SKY {
                &mut sec_lights[li].sky
            } else {
                &mut sec_lights[li].block
            };
            if !layer.exists() {
                continue;
            }
            let idx = layer_index((x & 15) as usize, (y & 15) as usize, (z & 15) as usize);
            let cur = layer.get_index(idx);
            if ray.new_level <= cur {
                continue;
            }
            let dir = Dir::from_ordinal(ray.dir);
            layer.set_index(idx, ray.new_level);
            if ray.new_level > 1 {
                queue.push(ray.to);
                queue.push(qentry::increase_skip(
                    ray.new_level as i32,
                    ray.to_empty(),
                    dir.opposite(),
                ));
            }
            if SKY {
                let eb = ray.empty_below();
                if eb != 0 {
                    propagate_from_empty_sections_local(
                        grid,
                        slot,
                        sec_lights,
                        queue,
                        x,
                        y,
                        z,
                        dir,
                        ray.new_level,
                        eb,
                    );
                }
            }
        }
    }

    fn drain_layer<const SKY: bool>(
        &mut self,
        grid: &OfflineLightGrid<'_>,
        table: &LightShapeTable,
        queue: &mut Vec<i64>,
    ) {
        let my_part = self.part_id;
        let mut head = 0usize;
        let mut held_slot: usize = usize::MAX;
        let mut held_local: usize = 0;

        while head < queue.len() {
            let from = queue[head];
            let data = queue[head + 1];
            head += 2;
            let target = qentry::from_level(data);
            let x = node_x(from);
            let y = node_y(from);
            let z = node_z(from);
            let lx = (x & 15) as usize;
            let ly = (y & 15) as usize;
            let lz = (z & 15) as usize;
            let cx = x >> 4;
            let cz = z >> 4;

            let Some(own_slot) = grid.slot_of_chunk(cx, cz) else { continue };
            let Some(li) = grid.light_idx(y >> 4) else { continue };
            let own_local = if own_slot == held_slot {
                held_local
            } else {
                held_slot = own_slot;
                held_local = grid.local_of[own_slot] as usize;
                held_local
            };
            debug_assert_eq!(grid.part_of[own_slot], my_part);
            let Some(own_chunk) = grid.chunks[own_slot] else { continue };

            // Same-section interior fast path (`lx, ly, lz in 1..15`): zero chunk/section
            // re-lookups and direct nibble writes on uniquely-owned `[u8; 2048]`.
            if lx > 0 && lx < 15 && lz > 0 && lz < 15 && ly > 0 && ly < 15 {
                let Some(own_lights) = self.lights[own_local].as_deref_mut() else { continue };
                let sec_light = if SKY {
                    &mut own_lights[li].sky
                } else {
                    &mut own_lights[li].block
                };
                if !sec_light.exists() {
                    continue;
                }
                let from_idx = layer_index(lx, ly, lz);
                let mut from_level = sec_light.get_index(from_idx) as i32;
                if qentry::is_increase_from_emission(data) && from_level < target {
                    sec_light.set_index(from_idx, target as u8);
                    from_level = target;
                } else if from_level != target {
                    continue;
                }
                let max_new = from_level - 1;
                let from_empty = qentry::is_from_empty_shape(data);
                let sec_blocks = own_chunk
                    .section_index(y)
                    .and_then(|si| own_chunk.sections[si].as_deref())
                    .filter(|s| !s.has_only_air());
                let mut from_state_props: Option<(BlockState, LightProps)> = None;

                if let LightData::Data(d) = sec_light
                    && let Some(b) = Arc::get_mut(d)
                {
                    for dir in DIRS {
                        if !qentry::should_propagate(data, dir) {
                            continue;
                        }
                        let (dx, dy, dz) = dir.step();
                        let tx = (lx as i32 + dx) as usize;
                        let ty = (ly as i32 + dy) as usize;
                        let tz = (lz as i32 + dz) as usize;
                        let index = layer_index(tx, ty, tz);
                        let to_level = ((b[index >> 1] >> ((index & 1) * 4)) & 0xF) as i32;
                        if max_new <= to_level {
                            continue;
                        }
                        let (new_level, to_empty) = if let Some(sb) = sec_blocks {
                            let to_state = sb.get_block(tx, ty, tz);
                            let tp = table.props(to_state);
                            let nl = from_level - tp.opacity();
                            if nl <= to_level {
                                continue;
                            }
                            if from_empty {
                                if table.shape_occludes_from_empty_fast(to_state, tp, dir) {
                                    continue;
                                }
                            } else {
                                let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                                    let st = sb.get_block(lx, ly, lz);
                                    (st, table.props(st))
                                });
                                if table.shape_occludes_with_props_fast(fs, fp, to_state, tp, dir) {
                                    continue;
                                }
                            }
                            (nl, tp.is_empty_shape())
                        } else {
                            (max_new, true)
                        };
                        let byte_idx = index >> 1;
                        let shift = (index & 1) * 4;
                        b[byte_idx] =
                            (b[byte_idx] & !(0xF << shift)) | ((new_level as u8 & 0xF) << shift);
                        if new_level > 1 {
                            queue.push(block_node(x + dx, y + dy, z + dz));
                            queue.push(qentry::increase_skip(new_level, to_empty, dir.opposite()));
                        }
                    }
                    continue;
                }

                for dir in DIRS {
                    if !qentry::should_propagate(data, dir) {
                        continue;
                    }
                    let (dx, dy, dz) = dir.step();
                    let tx = (lx as i32 + dx) as usize;
                    let ty = (ly as i32 + dy) as usize;
                    let tz = (lz as i32 + dz) as usize;
                    let index = layer_index(tx, ty, tz);
                    let to_level = sec_light.get_index(index) as i32;
                    if max_new <= to_level {
                        continue;
                    }
                    let (new_level, to_empty) = if let Some(sb) = sec_blocks {
                        let to_state = sb.get_block(tx, ty, tz);
                        let tp = table.props(to_state);
                        let nl = from_level - tp.opacity();
                        if nl <= to_level {
                            continue;
                        }
                        if from_empty {
                            if table.shape_occludes_from_empty_fast(to_state, tp, dir) {
                                continue;
                            }
                        } else {
                            let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                                let st = sb.get_block(lx, ly, lz);
                                (st, table.props(st))
                            });
                            if table.shape_occludes_with_props_fast(fs, fp, to_state, tp, dir) {
                                continue;
                            }
                        }
                        (nl, tp.is_empty_shape())
                    } else {
                        (max_new, true)
                    };
                    let b = sec_light.materialize();
                    let byte_idx = index >> 1;
                    let shift = (index & 1) * 4;
                    b[byte_idx] =
                        (b[byte_idx] & !(0xF << shift)) | ((new_level as u8 & 0xF) << shift);
                    if new_level > 1 {
                        queue.push(block_node(x + dx, y + dy, z + dz));
                        queue.push(qentry::increase_skip(new_level, to_empty, dir.opposite()));
                    }
                }
                continue;
            }

            // General path (section Y boundary or chunk XZ border).
            let from_level = {
                let Some(own_lights) = self.lights[own_local].as_deref_mut() else { continue };
                let sec_light = if SKY {
                    &mut own_lights[li].sky
                } else {
                    &mut own_lights[li].block
                };
                if !sec_light.exists() {
                    continue;
                }
                let from_idx = layer_index(lx, ly, lz);
                let cur = sec_light.get_index(from_idx) as i32;
                if qentry::is_increase_from_emission(data) && cur < target {
                    sec_light.set_index(from_idx, target as u8);
                    target
                } else if cur == target {
                    cur
                } else {
                    continue;
                }
            };

            let empty_below = if SKY && ly == 0 && (lx == 0 || lx == 15 || lz == 0 || lz == 15) {
                count_empty_below(grid.full_masks[own_slot], li as i32, grid.global_min_li)
            } else {
                0
            };

            let max_new = from_level - 1;
            let from_empty = qentry::is_from_empty_shape(data);
            let mut from_state_props: Option<(BlockState, LightProps)> = None;

            for dir in DIRS {
                if !qentry::should_propagate(data, dir) {
                    continue;
                }
                let (dx, dy, dz) = dir.step();
                let nx = x + dx;
                let ny = y + dy;
                let nz = z + dz;
                let ncx = nx >> 4;
                let ncz = nz >> 4;
                let to_slot = if ncx == cx && ncz == cz {
                    own_slot
                } else {
                    let Some(s) = grid.slot_of_chunk(ncx, ncz) else { continue };
                    s
                };
                let Some(to_chunk) = grid.chunks[to_slot] else { continue };
                let Some(to_li) = grid.light_idx(ny >> 4) else { continue };
                if (grid.full_masks[to_slot] & (1u32 << to_li)) == 0 {
                    continue;
                }

                let owner = grid.part_of[to_slot];
                let to_idx = layer_index((nx & 15) as usize, (ny & 15) as usize, (nz & 15) as usize);

                if owner == my_part {
                    let to_local = grid.local_of[to_slot] as usize;
                    let to_level = {
                        let Some(tl) = self.lights[to_local].as_deref() else { continue };
                        let layer = if SKY { &tl[to_li].sky } else { &tl[to_li].block };
                        layer.get_index(to_idx) as i32
                    };
                    if max_new <= to_level {
                        continue;
                    }
                    let to_state = to_chunk.get_block(BlockPos::new(nx, ny, nz));
                    let tp = table.props(to_state);
                    let new_level = from_level - tp.opacity();
                    if new_level <= to_level {
                        continue;
                    }
                    if from_empty {
                        if table.shape_occludes_from_empty_fast(to_state, tp, dir) {
                            continue;
                        }
                    } else {
                        let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                            let st = own_chunk.get_block(BlockPos::new(x, y, z));
                            (st, table.props(st))
                        });
                        if table.shape_occludes_with_props_fast(fs, fp, to_state, tp, dir) {
                            continue;
                        }
                    }
                    let sec_lights = self.lights[to_local].as_deref_mut().unwrap();
                    let layer = if SKY {
                        &mut sec_lights[to_li].sky
                    } else {
                        &mut sec_lights[to_li].block
                    };
                    layer.set_index(to_idx, new_level as u8);
                    let to_node = block_node(nx, ny, nz);
                    if new_level > 1 {
                        queue.push(to_node);
                        queue.push(qentry::increase_skip(
                            new_level,
                            tp.is_empty_shape(),
                            dir.opposite(),
                        ));
                    }
                    if SKY && empty_below != 0 {
                        propagate_from_empty_sections_local(
                            grid,
                            to_slot,
                            sec_lights,
                            queue,
                            nx,
                            ny,
                            nz,
                            dir,
                            new_level as u8,
                            empty_below,
                        );
                    }
                } else {
                    // Cross-partition ray: inspect immutable `to_chunk` blocks & occlusion here,
                    // defer light comparison/write to `owner`'s next parallel round.
                    if max_new <= 0 {
                        continue;
                    }
                    let to_state = to_chunk.get_block(BlockPos::new(nx, ny, nz));
                    let tp = table.props(to_state);
                    let new_level = from_level - tp.opacity();
                    if new_level <= 0 {
                        continue;
                    }
                    if from_empty {
                        if table.shape_occludes_from_empty_fast(to_state, tp, dir) {
                            continue;
                        }
                    } else {
                        let (fs, fp) = *from_state_props.get_or_insert_with(|| {
                            let st = own_chunk.get_block(BlockPos::new(x, y, z));
                            (st, table.props(st))
                        });
                        if table.shape_occludes_with_props_fast(fs, fp, to_state, tp, dir) {
                            continue;
                        }
                    }
                    self.out_rays.push(BorderRay::new(
                        owner,
                        dir,
                        new_level,
                        tp.is_empty_shape(),
                        if SKY { empty_below } else { 0 },
                        block_node(nx, ny, nz),
                    ));
                }
            }
        }
    }
}

#[inline(always)]
fn count_empty_below(mask: u32, from_li: i32, global_min_li: i32) -> i32 {
    let mut count = 0;
    let mut li = from_li - 1;
    while li >= global_min_li && (mask & (1u32 << li)) == 0 {
        count += 1;
        li -= 1;
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn propagate_from_empty_sections_local(
    grid: &OfflineLightGrid<'_>,
    to_slot: usize,
    sec_lights: &mut [SectionLight],
    queue: &mut Vec<i64>,
    x: i32,
    y: i32,
    z: i32,
    dir: Dir,
    to_level: u8,
    empty_below: i32,
) {
    let lx = x & 15;
    let lz = z & 15;
    if !crossed_section_edge(dir, lx, lz) {
        return;
    }
    let Some(to_li) = grid.light_idx(y >> 4) else { return };
    let to_mask = grid.full_masks[to_slot];
    let mut li = to_li as i32 - 1;
    let bottom_li = (to_li as i32 - empty_below).max(0);
    let opp = dir.opposite();
    let skip_entry = qentry::increase_skip(to_level as i32, true, opp);
    let ux = lx as usize;
    let uz = lz as usize;
    while li >= bottom_li {
        if (to_mask & (1u32 << li)) == 0 {
            li -= 1;
            continue;
        }
        let min_y = (grid.min_light_section + li) << 4;
        let layer = &mut sec_lights[li as usize].sky;
        for local_y in (0..16usize).rev() {
            let idx = layer_index(ux, local_y, uz);
            if to_level > layer.get_index(idx) {
                layer.set_index(idx, to_level);
                if to_level > 1 {
                    queue.push(block_node(x, min_y + local_y as i32, z));
                    queue.push(skip_entry);
                }
            }
        }
        li -= 1;
    }
}

/// Choose `(nx, nz)` minimizing internal seam perimeter while keeping full
/// partition utilization (`nx * nz <= target_parts`).
fn choose_disjoint_grid(w: usize, h: usize, target_parts: usize) -> (usize, usize) {
    if target_parts <= 1 || w * h < 16 {
        return (1, 1);
    }
    let mut best_nx = 1usize;
    let mut best_nz = 1usize;
    let mut best_cost = usize::MAX;
    for nx in 1..=target_parts.min(w) {
        let nz = (target_parts / nx).clamp(1, h);
        // Internal seam length in chunks: `(nx - 1) * h + (nz - 1) * w`.
        let seam = (nx - 1) * h + (nz - 1) * w;
        let idle = (target_parts - nx * nz) * (w + h);
        let cost = seam + idle;
        if cost < best_cost {
            best_cost = cost;
            best_nx = nx;
            best_nz = nz;
        }
    }
    (best_nx, best_nz)
}

#[cfg(test)]
mod tests {
    use rustc_hash::FxHashMap;

    use mc_data::block::Block;
    use mc_data::math::{BlockPos, ChunkPos};

    use crate::chunk::{Chunk, HeightRange};
    use crate::light::{LevelLightEngine, LightData, LightWorld, SectionLight, SkyLightSources};

    use super::{BorderRay, OfflineLightGrid};

    struct MapWorld {
        chunks: FxHashMap<ChunkPos, Chunk>,
    }

    impl LightWorld for MapWorld {
        fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
            self.chunks.get(&pos)
        }
        fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
            self.chunks.get_mut(&pos)
        }
    }

    fn light_bytes_eq(a: &LightData, b: &LightData) -> bool {
        if a.exists() != b.exists() || a.is_empty() != b.is_empty() {
            return false;
        }
        if !a.exists() || a.is_empty() {
            return true;
        }
        let mut ba = Vec::new();
        let mut bb = Vec::new();
        a.write_bytes(&mut ba);
        b.write_bytes(&mut bb);
        ba == bb
    }

    fn sections_light_eq(a: &[SectionLight], b: &[SectionLight]) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| light_bytes_eq(&x.sky, &y.sky) && light_bytes_eq(&x.block, &y.block))
    }

    #[test]
    fn offline_grid_matches_level_light_engine_across_partitions() {
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let torch = Block::from_name("minecraft:torch").unwrap().default_state();
        let slab = Block::from_name("minecraft:stone_slab").unwrap().default_state();
        let water = Block::from_name("minecraft:water").unwrap().default_state();

        let mut base_chunks: FxHashMap<ChunkPos, Chunk> = FxHashMap::default();
        let mut order = Vec::new();
        for cz in -2..=3 {
            for cx in -2..=3 {
                let pos = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(pos, HeightRange::OVERWORLD);
                let bx0 = cx << 4;
                let bz0 = cz << 4;
                // Ground floor + cave + overhang + gap section + border torches + water + slabs.
                for lz in 0..16 {
                    for lx in 0..16 {
                        let wx = bx0 + lx;
                        let wz = bz0 + lz;
                        c.set_block(BlockPos::new(wx, 60, wz), stone);
                        if (wx + wz).rem_euclid(5) == 0 {
                            c.set_block(BlockPos::new(wx, 61, wz), water);
                        }
                        // Floating island overhang creating a non-storing gap below in some chunks
                        if (cx + cz).rem_euclid(2) == 0 && lx < 12 && lz < 12 {
                            c.set_block(BlockPos::new(wx, 128, wz), stone);
                        }
                        // Tall pillar in south/east neighbor testing later-neighbor sky section creation
                        if cx == 2 && cz == 2 && lx == 0 && lz == 0 {
                            c.set_block(BlockPos::new(wx, 96, wz), stone);
                        }
                    }
                }
                c.set_block(BlockPos::new(bx0, 61, bz0), torch);
                c.set_block(BlockPos::new(bx0 + 15, 61, bz0 + 15), torch);
                c.set_block(BlockPos::new(bx0 + 8, 62, bz0 + 8), slab);
                c.sky_sources = SkyLightSources::fill_from_new(&c);
                base_chunks.insert(pos, c);
                order.push(pos);
            }
        }

        // Reference via LevelLightEngine.
        let mut ref_world = MapWorld {
            chunks: base_chunks.clone(),
        };
        let mut engine = LevelLightEngine::new(true, true);
        engine.set_track_dirty(false);
        for &pos in &order {
            engine.initialize_chunk(&mut ref_world, pos, false);
        }
        while engine.has_light_work() {
            engine.run_updates(&mut ref_world);
        }

        // Compare against OfflineLightGrid with 1, 2, 4, 6, 8 partitions.
        for parts_n in [1usize, 2, 4, 6, 8] {
            let grid = OfflineLightGrid::new(-2, 3, -2, 3, &order, true, parts_n, |p| {
                base_chunks.get(&p)
            })
            .expect("grid");
            let mut parts: Vec<_> = (0..grid.num_parts()).map(|i| grid.init_part(i)).collect();
            // Block rounds
            loop {
                for p in &mut parts {
                    p.drain_block(&grid);
                }
                let mut inbox: Vec<Vec<BorderRay>> = vec![Vec::new(); grid.num_parts()];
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
                for (i, p) in parts.iter_mut().enumerate() {
                    p.apply_border_rays::<false>(&grid, &inbox[i]);
                }
            }
            // Sky rounds
            loop {
                for p in &mut parts {
                    p.drain_sky(&grid);
                }
                let mut inbox: Vec<Vec<BorderRay>> = vec![Vec::new(); grid.num_parts()];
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
                for (i, p) in parts.iter_mut().enumerate() {
                    p.apply_border_rays::<true>(&grid, &inbox[i]);
                }
            }
            let out = grid.collect_save_lights(&mut parts, -2, 3, -2, 3);
            assert_eq!(out.len(), order.len());
            for (pos, light) in out {
                let ref_light = &ref_world.chunks[&pos].light;
                assert!(
                    sections_light_eq(&light, ref_light),
                    "light mismatch at {pos:?} for parts={parts_n}"
                );
            }
        }
    }

    #[test]
    fn offline_grid_parallel_partitions_match_reference_on_terrain_caves_and_overhangs() {
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let bedrock = Block::from_name("minecraft:bedrock").unwrap().default_state();
        let torch = Block::from_name("minecraft:torch").unwrap().default_state();
        let lava = Block::from_name("minecraft:lava").unwrap().default_state();
        let slab = Block::from_name("minecraft:stone_slab").unwrap().default_state();
        let water = Block::from_name("minecraft:water").unwrap().default_state();

        let mut base_chunks: FxHashMap<ChunkPos, Chunk> = FxHashMap::default();
        let mut order = Vec::new();
        for cz in -2..=3 {
            for cx in -2..=3 {
                let pos = ChunkPos::new(cx, cz);
                let mut c = Chunk::new(pos, HeightRange::OVERWORLD);
                let bx0 = cx << 4;
                let bz0 = cz << 4;
                // Continuous Overworld-like vertical column (-64..80) with caves, overhangs, water, lava, slabs, border torches.
                for y_sec in (-64..=64).step_by(16) {
                    c.set_block(BlockPos::new(bx0 + 7, y_sec, bz0 + 7), stone);
                }
                for lz in 0..16 {
                    for lx in 0..16 {
                        let wx = bx0 + lx;
                        let wz = bz0 + lz;
                        c.set_block(BlockPos::new(wx, -64, wz), bedrock);
                        c.set_block(BlockPos::new(wx, 60, wz), stone);
                        if (wx + wz).rem_euclid(5) == 0 {
                            c.set_block(BlockPos::new(wx, 61, wz), water);
                        }
                        if (cx + cz).rem_euclid(2) == 0 && lx < 12 && lz < 12 {
                            c.set_block(BlockPos::new(wx, 74, wz), stone);
                        }
                    }
                }
                c.set_block(BlockPos::new(bx0, 61, bz0), torch);
                c.set_block(BlockPos::new(bx0 + 15, 61, bz0 + 15), torch);
                c.set_block(BlockPos::new(bx0 + 15, 62, bz0 + 1), lava);
                c.set_block(BlockPos::new(bx0 + 8, 62, bz0 + 8), slab);
                c.sky_sources = SkyLightSources::fill_from_new(&c);
                base_chunks.insert(pos, c);
                order.push(pos);
            }
        }

        let mut ref_world = MapWorld { chunks: base_chunks.clone() };
        let mut engine = LevelLightEngine::new(true, true);
        engine.set_track_dirty(false);
        for &pos in &order {
            engine.initialize_chunk(&mut ref_world, pos, false);
        }
        while engine.has_light_work() {
            engine.run_updates(&mut ref_world);
        }

        for parts_n in [1usize, 2, 4, 6, 8] {
            let grid = OfflineLightGrid::new(-2, 3, -2, 3, &order, true, parts_n, |p| {
                base_chunks.get(&p)
            })
            .expect("grid");
            assert_eq!(grid.num_parts(), parts_n, "expected {parts_n} active parallel partitions");
            let mut parts: Vec<_> = (0..grid.num_parts()).map(|i| grid.init_part(i)).collect();
            loop {
                for p in &mut parts {
                    p.drain_block(&grid);
                }
                let mut inbox: Vec<Vec<BorderRay>> = vec![Vec::new(); grid.num_parts()];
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
                for (i, p) in parts.iter_mut().enumerate() {
                    p.apply_border_rays::<false>(&grid, &inbox[i]);
                }
            }
            loop {
                for p in &mut parts {
                    p.drain_sky(&grid);
                }
                let mut inbox: Vec<Vec<BorderRay>> = vec![Vec::new(); grid.num_parts()];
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
                for (i, p) in parts.iter_mut().enumerate() {
                    p.apply_border_rays::<true>(&grid, &inbox[i]);
                }
            }
            let out = grid.collect_save_lights(&mut parts, -2, 3, -2, 3);
            assert_eq!(out.len(), order.len());
            for (pos, light) in out {
                let ref_light = &ref_world.chunks[&pos].light;
                assert!(
                    sections_light_eq(&light, ref_light),
                    "parallel light mismatch at {pos:?} for parts={parts_n}"
                );
            }
        }
    }
}
