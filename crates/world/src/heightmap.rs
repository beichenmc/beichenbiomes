//! Column heightmaps (`Heightmap`).
//!
//! One `Heightmap` per `Heightmap.Types` that persists for full chunks:
//! `OCEAN_FLOOR`, `WORLD_SURFACE`, `MOTION_BLOCKING`,
//! `MOTION_BLOCKING_NO_LEAVES` (ChunkStatus.FINAL_HEIGHTMAPS,
//! ChunkStatus). Of those, `sendToClient()` = Usage.CLIENT covers
//! WORLD_SURFACE, MOTION_BLOCKING, MOTION_BLOCKING_NO_LEAVES — the three the
//! chunk packet ships (Heightmap).
//!
/// Storage is a `SimpleBitStorage` of `ceil(log2(height + 1))` bits over 256
/// columns — 9 bits / 37 longs for the 384-tall overworld (-64..320),
/// 8 bits / 32 longs for the 256-tall nether/end (0..256). The bit
/// width is per-level (`DimensionType.height`), stored on the map at
/// construction so `set_raw` can validate stored longs against it.

use mc_data::block::BlockState;

use crate::bits::BitStorage;

/// Heightmap kinds tracked per chunk. `wire_id` is `Heightmap.Types.id`
/// (sent on the network); `nbt_key` is `getSerializationKey()` in the
/// `Heightmaps` compound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeightmapKind {
    WorldSurface,
    OceanFloor,
    MotionBlocking,
    MotionBlockingNoLeaves,
}

/// Array order == iteration order used everywhere internally.
pub const HEIGHTMAP_KINDS: [HeightmapKind; 4] = [
    HeightmapKind::WorldSurface,
    HeightmapKind::OceanFloor,
    HeightmapKind::MotionBlocking,
    HeightmapKind::MotionBlockingNoLeaves,
];

impl HeightmapKind {
    /// `Types.id` (`ByIdMap`/`STREAM_CODEC` id written on the wire).
    pub const fn wire_id(self) -> i32 {
        match self {
            HeightmapKind::WorldSurface => 1,
            HeightmapKind::OceanFloor => 3,
            HeightmapKind::MotionBlocking => 4,
            HeightmapKind::MotionBlockingNoLeaves => 5,
        }
    }

    /// `Types.serializationKey` used inside the `Heightmaps` compound.
    pub const fn nbt_key(self) -> &'static str {
        match self {
            HeightmapKind::WorldSurface => "WORLD_SURFACE",
            HeightmapKind::OceanFloor => "OCEAN_FLOOR",
            HeightmapKind::MotionBlocking => "MOTION_BLOCKING",
            HeightmapKind::MotionBlockingNoLeaves => "MOTION_BLOCKING_NO_LEAVES",
        }
    }

    /// `sendToClient` — Usage.CLIENT types are included in chunk packets.
    pub const fn send_to_client(self) -> bool {
        matches!(
            self,
            HeightmapKind::WorldSurface
                | HeightmapKind::MotionBlocking
                | HeightmapKind::MotionBlockingNoLeaves
        )
    }

    /// `Types.isOpaque` predicate (Heightmap).
    #[inline]
    pub fn counts_block(self, state: BlockState) -> bool {
        let phys = state.physics();
        match self {
            // NOT_AIR
            HeightmapKind::WorldSurface => !state.is_air(),
            // MATERIAL_MOTION_BLOCKING
            HeightmapKind::OceanFloor => phys.blocks_motion,
            // blocksMotion() || !fluidState.isEmpty()
            HeightmapKind::MotionBlocking => phys.blocks_motion || phys.has_fluid,
            // ... && !(block instanceof LeavesBlock)
            HeightmapKind::MotionBlockingNoLeaves => {
                (phys.blocks_motion || phys.has_fluid) && !is_leaves(state)
            }
        }
    }
}

/// `state.getBlock() instanceof LeavesBlock` — vanilla hardcodes the class;
/// `BlockTags.LEAVES` membership is identical for vanilla content, so the
/// generated tag drives it here.
#[inline]
fn is_leaves(state: BlockState) -> bool {
    if !mc_data::tags::has_overlay() {
        static BASE_LEAVES: std::sync::OnceLock<Option<&'static [u64]>> =
            std::sync::OnceLock::new();
        return BASE_LEAVES
            .get_or_init(|| mc_data::tags::block_bitset("minecraft:leaves"))
            .is_some_and(|bits| mc_data::tags::bitset_contains(bits, state.block().0));
    }
    state.block().is_in_tag("minecraft:leaves")
}

/// Inline capacity covering up to 9-bit heightmaps (world height <= 511,
/// i.e. Overworld 384 -> 37 longs, Nether/End 256 -> 32 longs) with zero
/// per-heightmap heap allocation when boxed as [`Heightmaps`].
const INLINE_LONGS: usize = 37;

#[derive(Clone, Debug)]
enum HeightmapStorage {
    Inline {
        data: [u64; INLINE_LONGS],
        len: u8,
        bits: u8,
        vpl: u8,
        mask: u32,
    },
    Heap(BitStorage),
}

impl HeightmapStorage {
    fn new(bits: u8) -> Self {
        let len = BitStorage::raw_len(bits, 256);
        if len <= INLINE_LONGS && bits > 0 {
            let vpl = (64 / bits as usize) as u8;
            let mask = u32::MAX >> (32 - bits);
            Self::Inline {
                data: [0u64; INLINE_LONGS],
                len: len as u8,
                bits,
                vpl,
                mask,
            }
        } else {
            Self::Heap(BitStorage::new(bits, 256))
        }
    }

    #[inline(always)]
    fn raw(&self) -> &[u64] {
        match self {
            Self::Inline { data, len, .. } => &data[..*len as usize],
            Self::Heap(bs) => bs.raw(),
        }
    }

    #[inline(always)]
    fn raw_mut(&mut self) -> &mut [u64] {
        match self {
            Self::Inline { data, len, .. } => &mut data[..*len as usize],
            Self::Heap(bs) => bs.raw_mut(),
        }
    }

    #[inline(always)]
    fn bits(&self) -> u8 {
        match self {
            Self::Inline { bits, .. } => *bits,
            Self::Heap(bs) => bs.bits(),
        }
    }

    #[inline(always)]
    fn cell_and_rem(index: usize, vpl: u8) -> (usize, usize) {
        match vpl {
            // Nether/End (8-bit, 8 values per u64): pure shift/mask.
            8 => (index >> 3, index & 7),
            // Overworld (9-bit, 7 values per u64): exact reciprocal multiply for index < 256.
            7 if index < 256 => {
                let cell = (index * 9363) >> 16;
                (cell, index - cell * 7)
            }
            v => {
                let v = v as usize;
                let cell = index / v;
                (cell, index - cell * v)
            }
        }
    }

    #[inline(always)]
    fn get(&self, index: usize) -> u32 {
        match self {
            Self::Inline { data, bits, vpl, mask, .. } => {
                let (cell, rem) = Self::cell_and_rem(index, *vpl);
                let bit = rem * (*bits as usize);
                ((data[cell] >> bit) as u32) & *mask
            }
            Self::Heap(bs) => bs.get(index),
        }
    }

    #[inline(always)]
    fn set(&mut self, index: usize, value: u32) {
        match self {
            Self::Inline { data, bits, vpl, mask, .. } => {
                let (cell, rem) = Self::cell_and_rem(index, *vpl);
                let bit = rem * (*bits as usize);
                let m = *mask as u64;
                data[cell] = (data[cell] & !(m << bit)) | (((value as u64) & m) << bit);
            }
            Self::Heap(bs) => bs.set(index, value),
        }
    }
}

/// The `SimpleBitStorage` over 256 columns for one map.
#[derive(Clone, Debug)]
pub struct Heightmap {
    data: HeightmapStorage,
    /// This level's `min_y` (stored value = `height - min_y`).
    min_y: i32,
}

impl Heightmap {
    /// `heightBits = ceillog2(height + 1)` — 9 for the 384-tall
    /// overworld, 8 for the 256-tall nether/end.
    pub fn height_bits(height: usize) -> u8 {
        crate::container::ceil_log2(height + 1)
    }

    /// New zero-filled map for `range`.
    pub fn new(range: crate::chunk::HeightRange) -> Self {
        Self {
            data: HeightmapStorage::new(Self::height_bits(range.height)),
            min_y: range.min_y,
        }
    }

    /// Raw storage longs (`getRawData`). The slice is exactly
    /// `ceil(256*bits/64)` longs — 37 for the overworld, 32 for
    /// the nether/end.
    #[inline]
    pub fn raw(&self) -> &[u64] {
        self.data.raw()
    }

    /// Pack 256 world-Y heights directly into inline storage (zero heap allocations).
    pub fn set_from_world_heights(&mut self, values: &[i32; 256]) {
        let min_y = self.min_y;
        for (i, &h) in values.iter().enumerate() {
            self.data.set(i, (h - min_y) as u32);
        }
    }

    /// `setRawData`: adopt raw longs; returns false (caller should prime
    /// instead) when the length mismatches (Heightmap).
    pub fn set_raw(&mut self, data: &[i64]) -> bool {
        let expected = self.data.raw().len();
        if data.len() != expected {
            return false;
        }
        for (d, &v) in self.data.raw_mut().iter_mut().zip(data.iter()) {
            *d = v as u64;
        }
        true
    }

    /// Construct a heightmap directly from raw `u64` storage longs.
    pub fn from_raw_u64(
        range: crate::chunk::HeightRange,
        raw: &[u64],
    ) -> Result<Self, String> {
        let mut h = Self::new(range);
        let expected = h.data.raw().len();
        if raw.len() != expected {
            return Err(format!(
                "heightmap raw length mismatch: got {}, expected {expected}",
                raw.len()
            ));
        }
        h.data.raw_mut().copy_from_slice(raw);
        Ok(h)
    }

    /// Column index (Heightmap.getIndex): `x + z * 16`.
    #[inline]
    fn column_index(x: usize, z: usize) -> usize {
        x + z * 16
    }

    /// Stored value is `height - min_y`; `getFirstAvailable` semantics.
    #[inline]
    fn set_height(&mut self, x: usize, z: usize, height_minus_min_y: i32) {
        self.data.set(Self::column_index(x, z), height_minus_min_y as u32)
    }

    /// Absolute Y of the first position above the recorded column height
    /// (`getFirstAvailable`).
    #[inline]
    pub fn first_available(&self, x: usize, z: usize) -> i32 {
        self.data.get(Self::column_index(x, z)) as i32 + self.min_y
    }

    /// `Heightmap.update` (Heightmap): incremental update after a
    /// block change at (local_x, y, local_z) where `state` is the NEW state.
    /// `get` resolves block states while scanning down (chunk-relative
    /// lookup).
    pub fn update(
        &mut self,
        local_x: usize,
        y: i32,
        local_z: usize,
        state: BlockState,
        kind: HeightmapKind,
        mut get: impl FnMut(i32, i32, i32) -> BlockState,
    ) -> bool {
        let min_y = self.min_y;
        let first_available = self.first_available(local_x, local_z);
        if y <= first_available - 2 {
            return false;
        }
        if kind.counts_block(state) {
            if y >= first_available {
                self.set_height(local_x, local_z, y + 1 - min_y);
                return true;
            }
        } else if first_available - 1 == y {
            // The old top was removed — scan down for the next opaque block.
            for sy in (min_y..y).rev() {
                let s = get(local_x as i32, sy, local_z as i32);
                if kind.counts_block(s) {
                    self.set_height(local_x, local_z, sy + 1 - min_y);
                    return true;
                }
            }
            self.set_height(local_x, local_z, 0);
            return true;
        }
        false
    }

    /// `Heightmap.primeHeightmaps` for a single type (Heightmap):
    /// scan each column top-down; first counted block sets the height.
    /// `get` resolves a chunk-local position (x 0..16, y minY..maxY,
    /// z 0..16) to a block state.
    pub fn prime(&mut self, kind: HeightmapKind, mut get: impl FnMut(i32, i32, i32) -> BlockState) {
        let min_y = self.min_y;
        let top = min_y + self.column_height();
        for x in 0..16i32 {
            for z in 0..16i32 {
                for y in (min_y..top).rev() {
                    let state = get(x, y, z);
                    if !state.is_air() {
                        if kind.counts_block(state) {
                            self.set_height(x as usize, z as usize, y + 1 - min_y);
                            break;
                        }
                    }
                }
            }
        }
    }

    /// `DimensionType.height` reconstructed from the storage bit width:
    /// `ceil_log2(height + 1) = bits` ⇒ the largest storable value is
    /// `height` itself, so `height = (1 << bits) - 1` for every level
    /// 26.1.2 ships (384 → 9 bits, 256 → 8 bits).
    #[inline]
    fn column_height(&self) -> i32 {
        (1i32 << self.data.bits()) - 1
    }
}

impl Default for Heightmap {
    fn default() -> Self {
        Self::new(crate::chunk::HeightRange::OVERWORLD)
    }
}

/// Single-allocation container for a chunk's 4 [`Heightmap`]s: 8 bytes inline
/// on [`crate::chunk::Chunk`] (down from 160 B) and 1 contiguous heap allocation
/// instead of 4 separate `Box<[u64]>` allocations.
#[derive(Clone, Debug)]
pub struct Heightmaps(Box<[Heightmap; 4]>);

impl Heightmaps {
    pub fn new(range: crate::chunk::HeightRange) -> Self {
        Self(Box::new(std::array::from_fn(|_| Heightmap::new(range))))
    }

    pub fn from_array(maps: [Heightmap; 4]) -> Self {
        Self(Box::new(maps))
    }
}

impl Default for Heightmaps {
    fn default() -> Self {
        Self::new(crate::chunk::HeightRange::OVERWORLD)
    }
}

impl std::ops::Deref for Heightmaps {
    type Target = [Heightmap; 4];
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Heightmaps {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<'a> IntoIterator for &'a Heightmaps {
    type Item = &'a Heightmap;
    type IntoIter = std::slice::Iter<'a, Heightmap>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut Heightmaps {
    type Item = &'a mut Heightmap;
    type IntoIter = std::slice::IterMut<'a, Heightmap>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

impl From<[Heightmap; 4]> for Heightmaps {
    #[inline]
    fn from(maps: [Heightmap; 4]) -> Self {
        Self::from_array(maps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_cell_and_rem_matches_integer_division() {
        for vpl in [7u8, 8, 9] {
            let v = vpl as usize;
            for index in 0..256usize {
                assert_eq!(
                    HeightmapStorage::cell_and_rem(index, vpl),
                    (index / v, index % v),
                    "mismatch for index={index}, vpl={vpl}"
                );
            }
        }
    }

    #[test]
    fn inline_heightmap_roundtrips_all_columns_for_overworld_and_nether() {
        for range in [
            crate::chunk::HeightRange::OVERWORLD,
            crate::chunk::HeightRange::for_dimension("minecraft:the_nether"),
            crate::chunk::HeightRange::for_dimension("minecraft:the_end"),
        ] {
            let mut h = Heightmap::new(range);
            let max_val = range.height as i32;
            for z in 0..16usize {
                for x in 0..16usize {
                    let v = (((x * 17 + z * 31) as i32) % (max_val + 1)) + range.min_y;
                    h.set_height(x, z, v - range.min_y);
                    assert_eq!(h.first_available(x, z), v);
                }
            }
            for z in 0..16usize {
                for x in 0..16usize {
                    let v = (((x * 17 + z * 31) as i32) % (max_val + 1)) + range.min_y;
                    assert_eq!(h.first_available(x, z), v);
                }
            }
        }
    }
}
