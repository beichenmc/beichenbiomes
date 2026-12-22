//! 16x16x16 chunk sections (`chunk
//! LevelChunkSection`).
//!
//! Wire form (26.1 `LevelChunkSection.write`): `i16` non-empty block
//! count, `i16` fluid count, block-state paletted container, biome paletted
//! container. The fluid count is new relative to pre-26 clients; both shorts
//! are tracked as proper counters on `set_block`.

use std::sync::{Arc, OnceLock, RwLock};

use mc_data::block::BlockState;
use rustc_hash::FxHashMap;

use crate::container::{ContainerKind, PalettedContainer};

pub const SECTION_SIZE: usize = 4096;

#[repr(C)]
#[derive(Clone, Debug)]
pub struct Section {
    /// `nonEmptyBlockCount`.
    pub non_empty_block_count: u16,
    /// `fluidCount` — written on the wire since 26.1.
    pub fluid_count: u16,
    /// `tickingBlockCount` (not serialized; kept for gameplay queries).
    pub ticking_block_count: u16,
    /// `tickingFluidCount` (not serialized).
    pub ticking_fluid_count: u16,
    /// Bitmask over indirect block-state palette indices (`<= 64` entries):
    /// bit `p` is 1 iff palette entry `p` is randomly ticking (block or fluid).
    /// `u64::MAX` signals fallback to `rt_bits` (`Single`, `Global`, or `> 64` entries).
    pub tickable_palette_mask: u64,
    /// Block states, stored as global `BlockState` ids.
    pub states: PalettedContainer,
    /// Biomes, stored as indexes into the synced `minecraft:worldgen/biome`
    /// list (`mc_data::synced::biome_id` order).
    pub biomes: PalettedContainer,
}

/// Sky/block light lives on [`crate::chunk::Chunk`] (per-light-section
/// array), not in the section — vanilla stores `DataLayer`s in the light
/// engine separately from `LevelChunkSection`s.

impl Section {
    /// `new LevelChunkSection(states, biomes)` — counts are recalculated
    /// from the containers like vanilla's constructor.
    pub fn new(states: PalettedContainer, biomes: PalettedContainer) -> Self {
        let mut s = Self {
            non_empty_block_count: 0,
            fluid_count: 0,
            ticking_block_count: 0,
            ticking_fluid_count: 0,
            tickable_palette_mask: u64::MAX,
            states,
            biomes,
        };
        s.recalc_counts();
        s
    }

    /// Build a section directly from a flat `((y << 4) | z) << 4 | x` slice of
    /// 4,096 block states and an already-constructed biome container in a single
    /// pass, matching `PalettedContainer::new(Blocks, 0)` + sequential `set` wire order.
    pub fn from_yzx_slice_fused(states: &[u16; SECTION_SIZE], biomes: PalettedContainer) -> Self {
        Self::from_yzx_slice_fused_with_initial(states, biomes, 0)
    }

    /// Like [`Self::from_yzx_slice_fused`], starting the palette at `states[0]` so
    /// indirect palettes are built directly in exact Anvil first-seen `(y, z, x)`
    /// order (`compact_first_seen = true`), skipping both the 4,096-entry rotation
    /// pass and `pack_raw`'s Anvil re-packing while emitting bit-identical `.mca` bytes.
    pub fn from_yzx_slice_first_seen(
        states: &[u16; SECTION_SIZE],
        biomes: PalettedContainer,
    ) -> Self {
        Self::from_yzx_slice_fused_with_initial(states, biomes, states[0])
    }

    fn from_yzx_slice_fused_with_initial(
        states: &[u16; SECTION_SIZE],
        biomes: PalettedContainer,
        initial: u16,
    ) -> Self {
        let first = states[0];
        if states.iter().all(|&v| v == first) {
            let st = BlockState(first);
            let (non_empty, fluid, ticking, ticking_fluid) = if st.is_air() {
                (0, 0, 0, 0)
            } else {
                let p = st.physics();
                (
                    SECTION_SIZE as u16,
                    if p.has_fluid { SECTION_SIZE as u16 } else { 0 },
                    if p.randomly_ticking { SECTION_SIZE as u16 } else { 0 },
                    if p.has_fluid && p.fluid_randomly_ticking { SECTION_SIZE as u16 } else { 0 },
                )
            };
            let blocks = PalettedContainer::new(ContainerKind::Blocks, first);
            let tickable_palette_mask = Self::compute_tickable_palette_mask(&blocks);
            return Self {
                non_empty_block_count: non_empty,
                fluid_count: fluid,
                ticking_block_count: ticking,
                ticking_fluid_count: ticking_fluid,
                tickable_palette_mask,
                states: blocks,
                biomes,
            };
        }
        let (blocks, counts_opt) =
            PalettedContainer::from_yzx_slice_with_counts(ContainerKind::Blocks, initial, states);
        if let Some(counts) = counts_opt {
            let entries = blocks.indirect_palette_entries();
            let mut non_empty = 0u16;
            let mut fluid = 0u16;
            let mut ticking = 0u16;
            let mut ticking_fluid = 0u16;
            let mut mask = if entries.len() <= 64 { 0u64 } else { u64::MAX };
            for (pid, &v) in entries.iter().enumerate() {
                let c = counts[pid];
                if c == 0 {
                    continue;
                }
                let st = BlockState(v);
                if st.is_air() {
                    continue;
                }
                non_empty += c;
                let p = st.physics();
                if p.has_fluid {
                    fluid += c;
                    if p.fluid_randomly_ticking {
                        ticking_fluid += c;
                        if mask != u64::MAX {
                            mask |= 1u64 << pid;
                        }
                    }
                }
                if p.randomly_ticking {
                    ticking += c;
                    if mask != u64::MAX {
                        mask |= 1u64 << pid;
                    }
                }
            }
            return Self {
                non_empty_block_count: non_empty,
                fluid_count: fluid,
                ticking_block_count: ticking,
                ticking_fluid_count: ticking_fluid,
                tickable_palette_mask: mask,
                states: blocks,
                biomes,
            };
        }
        // Rare global-palette fallback (> 256 distinct block states in one section).
        let mut non_empty = 0u16;
        let mut fluid = 0u16;
        let mut ticking = 0u16;
        let mut ticking_fluid = 0u16;
        for &v in states {
            let st = BlockState(v);
            if st.is_air() {
                continue;
            }
            non_empty += 1;
            let p = st.physics();
            if p.has_fluid {
                fluid += 1;
                if p.fluid_randomly_ticking {
                    ticking_fluid += 1;
                }
            }
            if p.randomly_ticking {
                ticking += 1;
            }
        }
        Self {
            non_empty_block_count: non_empty,
            fluid_count: fluid,
            ticking_block_count: ticking,
            ticking_fluid_count: ticking_fluid,
            tickable_palette_mask: u64::MAX,
            states: blocks,
            biomes,
        }
    }

    /// All-air, all-plains section.
    pub fn empty() -> Self {
        Self::new(
            PalettedContainer::new(ContainerKind::Blocks, BlockState::AIR.0),
            PalettedContainer::new(ContainerKind::Biomes, crate::biome_plains()),
        )
    }

    /// `LevelChunkSection.getBlockState` — section-local coords 0..16.
    #[inline(always)]
    pub fn get_block(&self, x: usize, y: usize, z: usize) -> BlockState {
        BlockState(self.states.get_block(x, y, z))
    }

    /// Fast `get_block` using pre-packed `((y << 4) | z) << 4 | x` index (`< 4096`).
    #[inline(always)]
    pub fn get_block_index(&self, index: usize) -> BlockState {
        BlockState(self.states.get_block_index(index))
    }

    /// Fast random-tick sample: returns `Some(state)` iff the block at pre-packed
    /// `index` (`< 4096`) is randomly ticking (block or fluid), using the 8-byte
    /// `tickable_palette_mask` to reject non-tickable indirect entries without
    /// touching `palette.values` or `rt_bits`.
    #[inline(always)]
    pub fn random_tick_state_at(&self, index: usize, rt_bits: &[u64]) -> Option<BlockState> {
        self.states
            .get_block_index_if_masked(index, self.tickable_palette_mask, rt_bits)
            .map(BlockState)
    }

    #[inline]
    fn compute_tickable_palette_mask(states: &PalettedContainer) -> u64 {
        states.compute_palette_mask(|v| {
            let st = BlockState(v);
            if st.is_air() {
                return false;
            }
            let p = st.physics();
            p.randomly_ticking || (p.has_fluid && p.fluid_randomly_ticking)
        })
    }

    /// If both block states and biomes are single-value palettes, return `(block_state, biome_id)`.
    #[inline]
    pub fn single_uniform(&self) -> Option<(u16, u16)> {
        Some((self.states.single_value()?, self.biomes.single_value()?))
    }

    /// Return a canonical shared `Arc<Section>` for a uniform `(block_state, biome_id)` section.
    /// Shared across all chunks via copy-on-write (`Arc::make_mut` on mutation).
    /// Fronted by a small bounded thread-local cache so chunkgen workers avoid
    /// hitting the global `RwLock` cacheline on repeated `(AIR, biome)` / `(STONE, biome)` hits.
    pub fn intern_uniform(block_state: u16, biome_id: u16) -> Arc<Section> {
        thread_local! {
            static TLS_UNIFORM: std::cell::RefCell<FxHashMap<(u16, u16), Arc<Section>>> =
                std::cell::RefCell::new(FxHashMap::default());
        }
        let key = (block_state, biome_id);
        if let Some(hit) = TLS_UNIFORM.with(|cell| cell.borrow().get(&key).cloned()) {
            return hit;
        }
        static INTERNER: OnceLock<RwLock<FxHashMap<(u16, u16), Arc<Section>>>> = OnceLock::new();
        let map = INTERNER.get_or_init(|| RwLock::new(FxHashMap::default()));
        let resolved = if let Ok(guard) = map.read()
            && let Some(existing) = guard.get(&key)
        {
            Arc::clone(existing)
        } else {
            let sec = Arc::new(Section::new(
                PalettedContainer::new(ContainerKind::Blocks, block_state),
                PalettedContainer::new(ContainerKind::Biomes, biome_id),
            ));
            if let Ok(mut guard) = map.write() {
                Arc::clone(guard.entry(key).or_insert(sec))
            } else {
                sec
            }
        };
        TLS_UNIFORM.with(|cell| {
            let mut local = cell.borrow_mut();
            if local.len() < 256 {
                local.insert(key, Arc::clone(&resolved));
            }
        });
        resolved
    }

    /// Wrap `self` in an `Arc`, interning it globally when both block states and biomes are
    /// single-valued (eliminating duplicate 192 B `Arc<Section>` allocations on ~50% of sections).
    #[inline]
    pub fn into_shared_arc(self) -> Arc<Section> {
        if let Some((block_state, biome_id)) = self.single_uniform() {
            return Self::intern_uniform(block_state, biome_id);
        }
        Arc::new(self)
    }

    /// Drop transient write-side palette reverse maps and excess capacity.
    pub fn compact(&mut self) {
        let states_already = self.states.is_compact_first_seen();
        if !states_already {
            self.states.compact();
        }
        self.biomes.compact();
        if !states_already {
            self.tickable_palette_mask = Self::compute_tickable_palette_mask(&self.states);
        }
    }

    /// Approximate total RAM bytes occupied by this section (struct + heap).
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.states.heap_bytes() + self.biomes.heap_bytes()
    }

    /// Lossless binary snapshot encoding (including precomputed block/fluid/tick counters).
    pub fn encode_snapshot(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.non_empty_block_count.to_le_bytes());
        out.extend_from_slice(&self.fluid_count.to_le_bytes());
        out.extend_from_slice(&self.ticking_block_count.to_le_bytes());
        out.extend_from_slice(&self.ticking_fluid_count.to_le_bytes());
        self.states.encode_snapshot(out);
        self.biomes.encode_snapshot(out);
    }

    /// Decode a section previously written by [`Self::encode_snapshot`] without recomputing counts.
    pub fn decode_snapshot(inp: &mut &[u8]) -> Result<Self, String> {
        if inp.len() < 8 {
            return Err("truncated section snapshot header".into());
        }
        let non_empty_block_count = u16::from_le_bytes([inp[0], inp[1]]);
        let fluid_count = u16::from_le_bytes([inp[2], inp[3]]);
        let ticking_block_count = u16::from_le_bytes([inp[4], inp[5]]);
        let ticking_fluid_count = u16::from_le_bytes([inp[6], inp[7]]);
        *inp = &inp[8..];
        let states = PalettedContainer::decode_snapshot(ContainerKind::Blocks, inp)?;
        let biomes = PalettedContainer::decode_snapshot(ContainerKind::Biomes, inp)?;
        let tickable_palette_mask = Self::compute_tickable_palette_mask(&states);
        Ok(Self {
            non_empty_block_count,
            fluid_count,
            ticking_block_count,
            ticking_fluid_count,
            tickable_palette_mask,
            states,
            biomes,
        })
    }
    /// `LevelChunkSection.maybeHas` (LevelChunkSection) — palette-
    /// level predicate on block states.
    #[inline]
    pub fn maybe_has(&self, predicate: impl FnMut(u16) -> bool) -> bool {
        self.states.maybe_has(predicate)
    }

    /// `LevelChunkSection.setBlockState` (LevelChunkSection) —
    /// maintains all four counters. Returns the previous state.
    #[inline]
    pub fn set_block(&mut self, x: usize, y: usize, z: usize, state: BlockState) -> BlockState {
        let prev_palette_len = self.states.indirect_palette_len();
        let prev_single = self.states.single_value().is_some();
        let previous = BlockState(self.states.get_and_set(x, y, z, state.0));
        if previous == state {
            return previous;
        }
        if self.states.indirect_palette_len() != prev_palette_len
            || self.states.single_value().is_some() != prev_single
        {
            self.tickable_palette_mask = Self::compute_tickable_palette_mask(&self.states);
        }
        let prev_phys = previous.physics();
        let new_phys = state.physics();
        // LevelChunkSection — every counter lives inside the
        // !isAir() guards.
        if !previous.is_air() {
            self.non_empty_block_count -= 1;
            if prev_phys.randomly_ticking {
                self.ticking_block_count -= 1;
            }
            // FluidState.isEmpty() ⇔ fluid_type == 0 (minecraft:empty).
            if prev_phys.has_fluid {
                self.fluid_count -= 1;
                if prev_phys.fluid_randomly_ticking {
                    self.ticking_fluid_count -= 1;
                }
            }
        }
        if !state.is_air() {
            self.non_empty_block_count += 1;
            if new_phys.randomly_ticking {
                self.ticking_block_count += 1;
            }
            if new_phys.has_fluid {
                self.fluid_count += 1;
                if new_phys.fluid_randomly_ticking {
                    self.ticking_fluid_count += 1;
                }
            }
        }
        previous
    }

    /// `hasOnlyAir`.
    #[inline(always)]
    pub fn has_only_air(&self) -> bool {
        self.non_empty_block_count == 0
    }

    /// `LevelChunkSection.isRandomlyTicking` — counters are maintained by
    /// `set_block` and recalculated by `new` for decoded/generated sections.
    #[inline(always)]
    pub fn is_randomly_ticking(&self) -> bool {
        self.ticking_block_count != 0 || self.ticking_fluid_count != 0
    }

    /// `recalcBlockCounts` (LevelChunkSection).
    pub fn recalc_counts(&mut self) {
        let mut non_empty = 0u32;
        let mut fluid = 0u32;
        let mut ticking = 0u32;
        let mut ticking_fluid = 0u32;
        self.states.count(|v, n| {
            let state = BlockState(v);
            if !state.is_air() {
                let p = state.physics();
                non_empty += n;
                if p.randomly_ticking {
                    ticking += n;
                }
                if p.has_fluid {
                    fluid += n;
                    if p.fluid_randomly_ticking {
                        ticking_fluid += n;
                    }
                }
            }
        });
        self.non_empty_block_count = non_empty as u16;
        self.fluid_count = fluid as u16;
        self.ticking_block_count = ticking as u16;
        self.ticking_fluid_count = ticking_fluid as u16;
        self.tickable_palette_mask = Self::compute_tickable_palette_mask(&self.states);
    }

    /// `LevelChunkSection.write` — network form appended to `out` (no
    /// intermediate allocations). Stored values are already network ids:
    /// block-state ids for `states`, synced-registry indexes for `biomes`.
    pub fn write_network(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.non_empty_block_count.to_be_bytes());
        out.extend_from_slice(&self.fluid_count.to_be_bytes());
        self.states.write_network(out, |v| v as i32);
        self.biomes.write_network(out, |v| v as i32);
    }

    /// `getSerializedSize` — exact byte count of `write_network`.
    pub fn serialized_size(&self) -> usize {
        use crate::codec::varint_len;
        4 + self.states.serialized_size(|v| varint_len(v as i32))
            + self.biomes.serialized_size(|v| varint_len(v as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;

    #[test]
    fn from_yzx_slice_fused_matches_recalc_counts_and_tickable_mask() {
        let stone = Block::from_name("minecraft:stone").unwrap().default_state().0;
        let grass = Block::from_name("minecraft:grass_block").unwrap().default_state().0;
        let water = Block::from_name("minecraft:water").unwrap().default_state().0;
        let lava = Block::from_name("minecraft:lava").unwrap().default_state().0;
        let air = BlockState::AIR.0;

        let mut states = [air; 4096];
        for i in 0..4096 {
            states[i] = match i % 5 {
                0 => air,
                1 => stone,
                2 => grass,
                3 => water,
                _ => lava,
            };
        }
        let biomes = PalettedContainer::new(ContainerKind::Biomes, 0);
        let fused = Section::from_yzx_slice_fused(&states, biomes.clone());
        let mut ref_sec = fused.clone();
        ref_sec.recalc_counts();
        assert_eq!(fused.non_empty_block_count, ref_sec.non_empty_block_count);
        assert_eq!(fused.fluid_count, ref_sec.fluid_count);
        assert_eq!(fused.ticking_block_count, ref_sec.ticking_block_count);
        assert_eq!(fused.ticking_fluid_count, ref_sec.ticking_fluid_count);
        assert_eq!(fused.tickable_palette_mask, ref_sec.tickable_palette_mask);
        for i in 0..4096 {
            let x = i & 15;
            let z = (i >> 4) & 15;
            let y = (i >> 8) & 15;
            assert_eq!(fused.get_block(x, y, z).0, states[i]);
        }
    }

    #[test]
    fn section_get_block_matches_states_across_all_coords_and_widths() {
        for distinct in [1usize, 12, 24, 48, 96, 200, 300] {
            let mut sec = Section::empty();
            let mut model = [BlockState::AIR; SECTION_SIZE];
            for i in 0..SECTION_SIZE {
                let x = i & 15;
                let z = (i >> 4) & 15;
                let y = (i >> 8) & 15;
                let st = BlockState(((i * 31) % distinct) as u16);
                let prev = sec.set_block(x, y, z, st);
                assert_eq!(prev, model[i]);
                model[i] = st;
            }
            for i in 0..SECTION_SIZE {
                let x = i & 15;
                let z = (i >> 4) & 15;
                let y = (i >> 8) & 15;
                assert_eq!(sec.get_block(x, y, z), model[i]);
                assert_eq!(sec.get_block(x, y, z).0, sec.states.get(x, y, z));
            }
        }
    }
}
