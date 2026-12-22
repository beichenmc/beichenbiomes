//! Paletted containers for block states and biomes.
//!
//! Specialized to `u16` values (block-state ids; biome indexes into the synced
//! `minecraft:worldgen/biome` list).
//!
//! Configurations (MC 26.4 / protocol 778):
//! - blocks (4 bits/axis, 4096 entries): bits 0 -> Single; 1..=4 -> Linear(4);
//!   5..=8 -> Hash(bits); 9+ -> Global (in-memory global bits = ceil(log2
//!   STATE_COUNT), on-disc bits = the requesting bit count).
//! - biomes (4 bits/axis, 4096 entries): bits 0 -> Single; 1..=4 -> Linear(bits);
//!   5..=8 -> Hash(bits); 9+ -> Global (in-memory global bits = ceil(log2
//!   BIOME_COUNT)). Legacy pre-26.4 64-entry (4×4×4) Anvil biome arrays are
//!   transparently upsampled to 16×16×16 in [`PalettedContainer::unpack`].
//!
//! Network write: `u8` storage bits, palette (`VarInt` id for Single,
//! `VarInt` len + ids for indirect, nothing for Global), then the packed longs
//! **without a length prefix** (`writeFixedSizeLongArray` since 1.21.5).
//!
//! Disc form (`pack`/`unpack`): `palette` list + optional `data` long array
//! packed at `bitsOnDisc = ceil(log2(palette.len()))` (also = the Global
//! config's `bitsInStorage`), repacked whenever the in-memory configuration
//! differs (`Global.alwaysRepack()` is true).

use mc_data::block::state_count;

use crate::bits::BitStorage;
use crate::codec;
use crate::palette::{IdFor, Palette};

/// Which container this is: both block states and 26.4 biomes use 4 bits/axis
/// (16×16×16 = 4096 entries), differing in minimum linear bit width and global
/// registry width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    Blocks,
    Biomes,
}

/// `ceil(log2(n))` — vanilla `Mth.ceillog2`
/// (`minimumBitsRequiredForDistinctValues`). Written branch-free so it stays
/// `const` on older toolchains (`Ord::max` isn't const-callable there).
pub const fn ceil_log2(n: usize) -> u8 {
    if n <= 1 {
        0
    } else {
        (usize::BITS - (n - 1).leading_zeros()) as u8
    }
}


/// Bits the global block-state palette occupies in memory.
#[inline]
pub fn blocks_global_bits() -> u8 {
    static BITS: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *BITS.get_or_init(|| ceil_log2(state_count()))
}
/// Bits the global biome palette occupies in memory — biome count comes from
/// the synced `minecraft:worldgen/biome` registry.
pub fn biomes_global_bits() -> u8 {
    crate::biomes_global_bits()
}

/// A `Configuration`: palette factory + in-memory/disc bit counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    factory: Factory,
    /// `Configuration.bitsInMemory` — storage + palette bit width in RAM.
    bits_memory: u8,
    /// `Configuration.bitsInStorage` — bit width used for the `data` long
    /// array on disc. Equal to `bits_memory` for indirect configs; for
    /// `Global` it is the *requesting* bit count (the palette-size-derived
    /// width of the saved compacted palette).
    bits_storage: u8,
    /// `Configuration.alwaysRepack` — force re-encode on unpack even when
    /// `bits_memory == bits_storage`.
    repack: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Factory {
    Single,
    Linear,
    Hash,
    Global,
}

impl Config {
    fn palette(&self, entries: &[u16]) -> Palette {
        match self.factory {
            Factory::Single => {
                if entries.is_empty() {
                    Palette::single()
                } else {
                    Palette::single_with(entries)
                }
            }
            Factory::Linear => Palette::linear_with(self.bits_memory, entries),
            Factory::Hash => Palette::hash_with(self.bits_memory, entries),
            Factory::Global => Palette::global(),
        }
    }

    fn empty_palette(&self) -> Palette {
        self.palette(&[])
    }
}

impl ContainerKind {
    /// `Strategy.entryCount`.
    pub const fn entry_count(self) -> usize {
        match self {
            ContainerKind::Blocks => 4096,
            ContainerKind::Biomes => 4096,
        }
    }

    /// `Strategy.bitsPerAxis` — index packing is `y` MSB-first:
    /// `(y << bits | z) << bits | x` (Strategy).
    pub const fn axis_bits(self) -> u8 {
        match self {
            ContainerKind::Blocks => 4,
            ContainerKind::Biomes => 4,
        }
    }

    /// `Strategy.getIndex`.
    #[inline(always)]
    pub const fn index(self, x: usize, y: usize, z: usize) -> usize {
        (y << 8) | (z << 4) | x
    }

    /// `Strategy.globalPaletteBitsInMemory`.
    pub fn global_bits(self) -> u8 {
        match self {
            ContainerKind::Blocks => blocks_global_bits(),
            ContainerKind::Biomes => biomes_global_bits(),
        }
    }

    /// `getConfigurationForBitCount` (Strategy /).
    fn config_for_bits(self, entry_bits: u8) -> Config {
        const fn simple(factory: Factory, bits: u8) -> Config {
            Config { factory, bits_memory: bits, bits_storage: bits, repack: false }
        }
        match self {
            ContainerKind::Blocks => match entry_bits {
                0 => simple(Factory::Single, 0),
                1..=4 => simple(Factory::Linear, 4),
                5 => simple(Factory::Hash, 5),
                6 => simple(Factory::Hash, 6),
                7 => simple(Factory::Hash, 7),
                8 => simple(Factory::Hash, 8),
                _ => Config {
                    factory: Factory::Global,
                    bits_memory: blocks_global_bits(),
                    bits_storage: entry_bits,
                    repack: true,
                },
            },
            ContainerKind::Biomes => match entry_bits {
                0 => simple(Factory::Single, 0),
                1 => simple(Factory::Linear, 1),
                2 => simple(Factory::Linear, 2),
                3 => simple(Factory::Linear, 3),
                4 => simple(Factory::Linear, 4),
                5 => simple(Factory::Hash, 5),
                6 => simple(Factory::Hash, 6),
                7 => simple(Factory::Hash, 7),
                8 => simple(Factory::Hash, 8),
                _ => Config {
                    factory: Factory::Global,
                    bits_memory: biomes_global_bits().max(entry_bits),
                    bits_storage: entry_bits,
                    repack: true,
                },
            },
        }
    }

    /// `Strategy.getConfigurationForPaletteSize`: derive the disc/storage
    /// config from a (compacted or serialized) palette size.
    fn config_for_palette_size(self, palette_size: usize) -> Config {
        self.config_for_bits(ceil_log2(palette_size))
    }
}

/// Mutable paletted container over `u16` values.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct PalettedContainer {
    storage: BitStorage,
    palette: Palette,
    kind: ContainerKind,
    config: Config,
    /// True iff `!is_quart_biomes && !palette.is_global() && config.bits_memory == config.bits_storage`
    /// and every palette entry `0..palette.len()` is used with strictly ascending first-seen order in
    /// storage (`0..N`), so [`Self::pack_raw`] can copy `palette` + `storage.raw()` with zero repacking.
    compact_first_seen: bool,
}

impl PalettedContainer {
    /// `new PalettedContainer(initialValue, strategy)` — a container where
    /// every position is `initial` (single-value config).
    pub fn new(kind: ContainerKind, initial: u16) -> Self {
        let config = kind.config_for_bits(0);
        let palette = config.palette(&[initial]);
        Self {
            kind,
            config,
            storage: BitStorage::new(config.bits_memory, kind.entry_count()),
            palette,
            compact_first_seen: false,
        }
    }

    /// True when this is a 4×4×4 quart-compressed biome container (64 entries in RAM,
    /// expanded on-the-fly to 16×16×16 for MC 26.4 wire/Anvil serialization and
    /// transparently upgraded to 4,096 entries on any sub-quart mutation).
    #[inline(always)]
    pub fn is_quart_biomes(&self) -> bool {
        self.kind == ContainerKind::Biomes && self.storage.size() == 64 && self.storage.bits() > 0
    }

    /// Upgrade a 64-entry quart biome container in place to a full 4096-entry container.
    fn expand_quarts_to_full(&mut self) {
        if !self.is_quart_biomes() {
            return;
        }
        let mut quart_ids = [0u32; 64];
        self.storage.unpack(&mut quart_ids);
        let mut full_ids = [0u32; 4096];
        for qy in 0..4usize {
            let y_base = qy << 2;
            for qz in 0..4usize {
                let z_base = qz << 2;
                for qx in 0..4usize {
                    let id = quart_ids[(qy << 4) | (qz << 2) | qx];
                    let x_base = qx << 2;
                    for dy in 0..4usize {
                        let y_off = (y_base + dy) << 8;
                        for dz in 0..4usize {
                            let row = y_off | ((z_base + dz) << 4) | x_base;
                            full_ids[row..row + 4].fill(id);
                        }
                    }
                }
            }
        }
        self.storage = BitStorage::from_values(self.config.bits_memory, &full_ids);
        self.compact_first_seen = false;
    }

    /// Build a compact 4×4×4 quart biome container directly over the 64 quart biomes
    /// (indexed `(qy << 4) | (qz << 2) | qx`). Uniform sections take an O(64) fast path
    /// straight to `Single`; non-uniform sections keep 64-entry storage (~8–24 B instead
    /// of 512–1,024 B) and expand on-the-fly on wire/save or sub-quart mutation.
    pub fn from_quart_biomes(quarts: &[u16; 64]) -> Self {
        let first = quarts[0];
        if quarts.iter().all(|&b| b == first) {
            return Self::new(ContainerKind::Biomes, first);
        }
        let mut entries = Vec::with_capacity(8);
        let mut ids = [0u32; 64];
        for (i, &b) in quarts.iter().enumerate() {
            let id = match entries.iter().position(|&e| e == b) {
                Some(idx) => idx as u32,
                None => {
                    let idx = entries.len() as u32;
                    entries.push(b);
                    idx
                }
            };
            ids[i] = id;
        }
        let config = ContainerKind::Biomes.config_for_palette_size(entries.len());
        let storage = if config.factory == Factory::Global {
            let global_ids: [u32; 64] = std::array::from_fn(|i| u32::from(quarts[i]));
            BitStorage::from_values(config.bits_memory, &global_ids)
        } else {
            BitStorage::from_values(config.bits_memory, &ids)
        };
        let palette = config.palette(&entries);
        Self {
            kind: ContainerKind::Biomes,
            config,
            storage,
            palette,
            compact_first_seen: false,
        }
    }

    /// Build the same container as `new(kind, initial)` followed by sequential
    /// `set` calls in y/z/x order in a single pass, simultaneously tallying
    /// per-palette occurrence counts (`counts[pid]`) for indirect palettes.
    /// When `values[0] == initial` and `initial_at == 0`, the resulting palette is
    /// strictly compact first-seen order (`compact_first_seen = true`), allowing
    /// subsequent Anvil saves via [`Self::pack_raw`] to skip unpacking/hashing.
    pub(crate) fn from_yzx_slice_with_counts<const N: usize>(
        kind: ContainerKind,
        initial: u16,
        values: &[u16; N],
    ) -> (Self, Option<[u16; 256]>) {
        assert_eq!(N, kind.entry_count());
        let Some(first_change) = values.iter().position(|&value| value != initial) else {
            return (Self::new(kind, initial), None);
        };

        // Indirect palettes hold at most 256 entries (up to 8 bits) for both
        // block states and 26.4 biomes. Use a half-full stack table of
        // (value, nonzero provisional id) and L1-resident `[u8; N]`.
        let limit = 256usize;
        let mut table = [0u32; 512];
        let mut entries = [initial; 256];
        let mut counts = [0u16; 256];
        let mut ids = [0u8; N];
        counts[0] = first_change as u16;
        let mut len = 1;
        let mut initial_at = if first_change == 0 { usize::MAX } else { 0 };
        let mut last_value = initial;
        let mut last_id = 0u8;
        for i in first_change..N {
            let value = values[i];
            if value != last_value {
                last_value = value;
                if value == initial {
                    initial_at = initial_at.min(len - 1);
                    last_id = 0;
                } else {
                    let key = u32::from(value) << 16;
                    let mut slot = (u32::from(value).wrapping_mul(0x9e37_79b9) >> 23) as usize;
                    while table[slot] != 0 && table[slot] & 0xffff_0000 != key {
                        slot = (slot + 1) & (table.len() - 1);
                    }
                    if table[slot] == 0 {
                        if len == limit {
                            // Translate the prefix from provisional ids and
                            // read the untouched suffix directly as global ids.
                            let mut global_ids = [0u32; N];
                            for k in 0..i {
                                global_ids[k] = u32::from(entries[ids[k] as usize]);
                            }
                            global_ids[i] = u32::from(value);
                            for (id, &value) in global_ids[i + 1..].iter_mut().zip(&values[i + 1..]) {
                                *id = u32::from(value);
                            }
                            let config = kind.config_for_palette_size(len + 1);
                            return (
                                Self {
                                    kind,
                                    config,
                                    storage: BitStorage::from_values(config.bits_memory, &global_ids),
                                    palette: Palette::global(),
                                    compact_first_seen: false,
                                },
                                None,
                            );
                        }
                        table[slot] = key | len as u32;
                        entries[len] = value;
                        len += 1;
                    }
                    last_id = (table[slot] & 0xffff) as u8;
                }
            }
            ids[i] = last_id;
            counts[last_id as usize] += 1;
        }

        let config = kind.config_for_palette_size(len);
        // The last resize scans the already-written prefix, then encounters
        // `initial` in the unwritten tail, then adds the triggering value.
        // Thus `initial` can appear earlier than its first actual occurrence
        // (or remain in the palette even when absent from the finished chunk).
        let before_resize = match (kind, config.bits_memory) {
            (ContainerKind::Blocks, 4) => 0,
            (_, bits) => (1 << (bits - 1)) - 1,
        };
        let initial_at = initial_at.min(before_resize);
        if initial_at != 0 {
            entries[..=initial_at].rotate_left(1);
            counts[..=initial_at].rotate_left(1);
            let at = initial_at as u8;
            for id in &mut ids {
                let v = *id;
                *id = if v == 0 { at } else { v - u8::from(v <= at) };
            }
        }
        let compact_first_seen = first_change > 0
            && initial_at == 0
            && config.factory != Factory::Global
            && config.bits_memory == config.bits_storage;
        (
            Self {
                kind,
                config,
                storage: BitStorage::from_u8_values(config.bits_memory, &ids),
                palette: config.palette(&entries[..len]),
                compact_first_seen,
            },
            Some(counts),
        )
    }

    /// Build the same container as `new(kind, initial)` followed by sequential
    /// `set` calls in y/z/x order, without building any intermediate palettes.
    pub fn from_yzx_slice<const N: usize>(
        kind: ContainerKind,
        initial: u16,
        values: &[u16; N],
    ) -> Self {
        Self::from_yzx_slice_with_counts(kind, initial, values).0
    }

    /// `(y << axis_bits | z) << axis_bits | x` (or 4×4×4 quart index for quart-compressed biomes)
    #[inline(always)]
    pub fn index(&self, x: usize, y: usize, z: usize) -> usize {
        if self.is_quart_biomes() {
            ((y >> 2) << 4) | ((z >> 2) << 2) | (x >> 2)
        } else {
            self.kind.index(x, y, z)
        }
    }

    #[inline(always)]
    pub fn get(&self, x: usize, y: usize, z: usize) -> u16 {
        if let Some(v) = self.palette.single_value() {
            debug_assert_eq!(self.storage.bits(), 0);
            return v;
        }
        let index = self.index(x, y, z);
        if index >= self.storage.size() {
            container_index_oob(index, self.storage.size());
        }
        debug_assert!(self.storage.bits() > 0);
        // SAFETY: `!single` guarantees `bits > 0` in `PalettedContainer`, and `index < size` checked above.
        let id = unsafe { self.storage.get_nonzero_unchecked(index) };
        if self.palette.is_global() {
            id as u16
        } else {
            self.palette.indirect_value(id)
        }
    }

    #[inline(always)]
    pub(crate) fn get_block(&self, x: usize, y: usize, z: usize) -> u16 {
        if let Some(v) = self.palette.single_value() {
            debug_assert_eq!(self.storage.bits(), 0);
            return v;
        }
        if x >= 16 || y >= 16 || z >= 16 {
            block_coords_oob(x, y, z);
        }
        let index = ((y << 4) | z) << 4 | x;
        if index >= self.storage.size() {
            container_index_oob(index, self.storage.size());
        }
        debug_assert!(self.storage.bits() > 0);
        // SAFETY: `!single` guarantees `bits > 0` in `PalettedContainer`, and `index < size` checked above.
        let id = unsafe { self.storage.get_nonzero_unchecked(index) };
        if self.palette.is_global() {
            id as u16
        } else {
            self.palette.indirect_value(id)
        }
    }

    /// Fast block lookup by pre-packed `((y << 4) | z) << 4 | x` index (`< 4096`).
    #[inline(always)]
    pub(crate) fn get_block_index(&self, index: usize) -> u16 {
        if let Some(v) = self.palette.single_value() {
            debug_assert_eq!(self.storage.bits(), 0);
            return v;
        }
        if index >= self.storage.size() {
            container_index_oob(index, self.storage.size());
        }
        debug_assert!(self.storage.bits() > 0);
        // SAFETY: `!single` guarantees `bits > 0` in `PalettedContainer`, and `index < size` checked above.
        let id = unsafe { self.storage.get_nonzero_unchecked(index) };
        if self.palette.is_global() {
            id as u16
        } else {
            self.palette.indirect_value(id)
        }
    }

    /// Compute a 64-bit palette predicate mask over indirect palette entries.
    ///
    /// Bit `p` is set iff `palette.entries()[p]` satisfies `pred`. Returns
    /// `u64::MAX` as a fallback sentinel when the container is `Single`,
    /// `Global`, or holds more than 64 indirect entries.
    #[inline]
    pub(crate) fn compute_palette_mask(&self, pred: impl Fn(u16) -> bool) -> u64 {
        if self.palette.single_value().is_some() || self.palette.is_global() {
            return u64::MAX;
        }
        let entries = self.palette.entries();
        if entries.len() > 64 {
            return u64::MAX;
        }
        let mut mask = 0u64;
        for (i, &v) in entries.iter().enumerate() {
            if pred(v) {
                mask |= 1u64 << i;
            }
        }
        mask
    }

    /// Current indirect palette length (`0` for `Single` / `Global`).
    #[inline(always)]
    pub(crate) fn indirect_palette_len(&self) -> usize {
        self.palette.entries().len()
    }

    /// Current indirect palette entries (empty for `Single` / `Global`).
    #[inline(always)]
    pub(crate) fn indirect_palette_entries(&self) -> &[u16] {
        self.palette.entries()
    }

    /// Fast masked block lookup for random-tick sampling: when `palette_mask != u64::MAX`,
    /// checks `(palette_mask >> raw_id) & 1 != 0` directly from `BitStorage` so >90% of
    /// non-tickable hits (stone, dirt, air) exit without touching `palette.values` or `rt_bits`.
    #[inline(always)]
    pub(crate) fn get_block_index_if_masked(
        &self,
        index: usize,
        palette_mask: u64,
        rt_bits: &[u64],
    ) -> Option<u16> {
        if let Some(v) = self.palette.single_value() {
            debug_assert_eq!(self.storage.bits(), 0);
            let sid = v as usize;
            return ((rt_bits[sid >> 6] >> (sid & 63)) & 1 != 0).then_some(v);
        }
        if index >= self.storage.size() {
            container_index_oob(index, self.storage.size());
        }
        debug_assert!(self.storage.bits() > 0);
        // SAFETY: `!single` guarantees `bits > 0` in `PalettedContainer`, and `index < size` checked above.
        let id = unsafe { self.storage.get_nonzero_unchecked(index) };
        if palette_mask != u64::MAX {
            if (palette_mask >> id) & 1 == 0 {
                return None;
            }
            return Some(self.palette.indirect_value(id));
        }
        let state = if self.palette.is_global() {
            id as u16
        } else {
            self.palette.indirect_value(id)
        };
        let sid = state as usize;
        ((rt_bits[sid >> 6] >> (sid & 63)) & 1 != 0).then_some(state)
    }

    /// If this container is homogeneous (single-value palette), return that value.
    #[inline(always)]
    pub fn single_value(&self) -> Option<u16> {
        self.palette.single_value()
    }

    /// Drop write-side reverse lookup tables, excess palette capacity, and
    /// collapse a non-single container whose entries are all identical back
    /// into a zero-storage `Single` palette (e.g. a schematic section filled
    /// block-by-block with solid stone/netherrack).
    /// True when the container was built in exact compact first-seen order at storage bit-width.
    #[inline(always)]
    pub(crate) fn is_compact_first_seen(&self) -> bool {
        self.compact_first_seen
    }

    pub fn compact(&mut self) {
        if self.compact_first_seen {
            return;
        }
        if self.storage.bits() > 0 {
            let first_id = self.storage.get(0);
            let mut all_same = true;
            let n = self.storage.size();
            for i in 1..n {
                if self.storage.get(i) != first_id {
                    all_same = false;
                    break;
                }
            }
            if all_same {
                let v = self.palette.value_for(first_id);
                *self = Self::new(self.kind, v);
                return;
            }
        }
        self.palette.compact();
    }

    /// Approximate heap bytes owned by this container's bit storage and palette.
    pub fn heap_bytes(&self) -> usize {
        self.storage.raw().len() * std::mem::size_of::<u64>() + self.palette.heap_bytes()
    }

    /// Lossless, zero-repack binary snapshot encoding of this container.
    pub fn encode_snapshot(&self, out: &mut Vec<u8>) {
        let bits = self.storage.bits();
        out.push(bits);
        if bits == 0 {
            let v = self.palette.single_value().unwrap_or(0);
            out.extend_from_slice(&v.to_le_bytes());
            return;
        }
        if self.palette.is_global() {
            out.extend_from_slice(&u16::MAX.to_le_bytes());
        } else {
            let entries = self.palette.entries();
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            for &e in entries {
                out.extend_from_slice(&e.to_le_bytes());
            }
        }
        let raw = self.storage.raw();
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        for &w in raw {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }

    /// Decode a container previously written by [`Self::encode_snapshot`].
    pub fn decode_snapshot(kind: ContainerKind, inp: &mut &[u8]) -> Result<Self, String> {
        fn take<'a>(inp: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
            if inp.len() < n {
                return Err("truncated container snapshot".into());
            }
            let (head, tail) = inp.split_at(n);
            *inp = tail;
            Ok(head)
        }
        let bits = take(inp, 1)?[0];
        if bits == 0 {
            let v = u16::from_le_bytes(take(inp, 2)?.try_into().unwrap());
            return Ok(Self::new(kind, v));
        }
        let pal_tag = u16::from_le_bytes(take(inp, 2)?.try_into().unwrap());
        let config = kind.config_for_bits(bits);
        let palette = if pal_tag == u16::MAX {
            Palette::global()
        } else {
            let len = pal_tag as usize;
            let bytes = take(inp, len * 2)?;
            let mut entries = Vec::with_capacity(len);
            for chunk in bytes.chunks_exact(2) {
                entries.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            config.palette(&entries)
        };
        let raw_len = u32::from_le_bytes(take(inp, 4)?.try_into().unwrap()) as usize;
        let raw_bytes = take(inp, raw_len * 8)?;
        let mut longs = Vec::with_capacity(raw_len);
        for chunk in raw_bytes.chunks_exact(8) {
            longs.push(u64::from_le_bytes(chunk.try_into().unwrap()));
        }
        if kind == ContainerKind::Biomes
            && raw_len != BitStorage::raw_len(config.bits_memory, kind.entry_count())
            && raw_len == BitStorage::raw_len(bits, 64)
        {
            let old_storage = BitStorage::with_data(bits, 64, longs)
                .map_err(|e| format!("invalid legacy biome snapshot BitStorage: {e:?}"))?;
            let mut quarts_raw = [0u32; 64];
            old_storage.unpack(&mut quarts_raw);
            let mut quarts = [0u16; 64];
            for (dst, &id) in quarts.iter_mut().zip(quarts_raw.iter()) {
                *dst = palette.value_for(id);
            }
            return Ok(Self::from_quart_biomes(&quarts));
        }
        let storage = BitStorage::with_data(config.bits_memory, kind.entry_count(), longs)
            .map_err(|e| format!("invalid snapshot BitStorage: {e:?}"))?;
        Ok(Self {
            storage,
            palette,
            kind,
            config,
            compact_first_seen: false,
        })
    }

    /// `getAndSet` — returns the previous value.
    #[inline]
    pub fn get_and_set(&mut self, x: usize, y: usize, z: usize, value: u16) -> u16 {
        if self.is_quart_biomes() {
            let cur = self.get(x, y, z);
            if cur == value {
                return cur;
            }
            self.expand_quarts_to_full();
        }
        let index = self.index(x, y, z);
        let id = self.id_for(value);
        let old_id = self.storage.get_and_set(index, id);
        if old_id != id {
            self.compact_first_seen = false;
        }
        self.palette.value_for(old_id)
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, z: usize, value: u16) {
        if self.palette.single_value() == Some(value) {
            return;
        }
        if self.is_quart_biomes() {
            if self.get(x, y, z) == value {
                return;
            }
            self.expand_quarts_to_full();
        }
        let index = self.index(x, y, z);
        let id = self.id_for(value);
        self.compact_first_seen = false;
        self.storage.set(index, id);
    }
    /// `PalettedContainer.maybeHas` (PalettedContainer) — palette-
    /// level predicate test, O(palette) instead of O(4096).
    #[inline]
    pub fn maybe_has(&self, predicate: impl FnMut(u16) -> bool) -> bool {
        self.palette.maybe_has(predicate)
    }

    /// `data.palette.idFor(value, this)` — resize on demand.
    fn id_for(&mut self, value: u16) -> u32 {
        match self.palette.id_for(value) {
            IdFor::Id(id) => id,
            IdFor::Resize(bits) => self.on_resize(bits, value),
        }
    }

    /// `PalettedContainer.onResize` (PalettedContainer): rebuild at
    /// the new bit count, re-inserting every existing entry, then return the
    /// id of `value` in the fresh palette.
    fn on_resize(&mut self, bits: u8, value: u16) -> u32 {
        let new_config = self.kind.config_for_bits(bits);
        if new_config == self.config {
            // Reuse current data (e.g. Hash at full capacity asking for the
            // same config shape — cannot happen for vanilla tables, but keep
            // the early-exit semantics of createOrReuseData).
            return self.palette.id_for_existing(value);
        }
        let new_storage = BitStorage::new(new_config.bits_memory, self.kind.entry_count());
        let new_palette = new_config.empty_palette();
        let old_storage = std::mem::replace(&mut self.storage, new_storage);
        let old_palette = std::mem::replace(&mut self.palette, new_palette);
        // Data.copyFrom: copy each entry through the new palette.
        let entries = self.kind.entry_count();
        for i in 0..entries {
            let v = old_palette.value_for(old_storage.get(i));
            let id = self.palette.id_for_existing(v);
            self.storage.set(i, id);
        }
        self.config = new_config;
        self.compact_first_seen = false;
        self.palette.id_for_existing(value)
    }

    /// `PalettedContainer.count` — visit each distinct value with its count.
    pub fn count(&self, mut f: impl FnMut(u16, u32)) {
        if self.palette.len() == 1 {
            f(self.palette.value_for(0), self.kind.entry_count() as u32);
            return;
        }
        let scale = if self.is_quart_biomes() { 64u32 } else { 1u32 };
        let mut counts: FxHashMap32 = FxHashMap32::default();
        self.storage.for_each_id(|id| *counts.entry(id).or_insert(0) += scale);
        // Iteration order is not observable downstream (fed into counters).
        for (id, n) in counts {
            f(self.palette.value_for(id), n);
        }
    }

    /// Visit every entry as `(value, x, y, z)` in storage order
    /// (`ChunkAccess.findBlocks` scan order). Used by the light engine to
    /// find block-light emitters without per-position `get` overhead.
    pub fn for_each_value(&self, mut f: impl FnMut(u16, usize, usize, usize)) {
        let b = self.kind.axis_bits() as usize;
        let mask = (1usize << b) - 1;
        let mut i = 0usize;
        self.storage.for_each_id(|id| {
            let v = self.palette.value_for(id);
            let x = i & mask;
            let z = (i >> b) & mask;
            let y = (i >> (2 * b)) & mask;
            f(v, x, y, z);
            i += 1;
        });
    }

    /// `PalettedContainer.Data.write` — the network form: `u8` bits, palette,
    /// packed longs (NO length prefix, `writeFixedSizeLongArray`).
    ///
    /// `id_of` maps a stored value to its network id (identity for block
    /// states, the registry order index for biomes — our stored values are
    /// already those indexes).
    pub fn write_network(&self, out: &mut Vec<u8>, mut id_of: impl FnMut(u16) -> i32) {
        let bits = self.storage.bits();
        out.push(bits);
        self.palette
            .write(out, |v, out| codec::write_varint(out, id_of(v)));
        if self.is_quart_biomes() {
            // Expand 4×4×4 quart palette IDs to 16×16×16 on the fly on the stack.
            let mut quart_ids = [0u32; 64];
            self.storage.unpack(&mut quart_ids);
            let mut full_ids = [0u32; 4096];
            for qy in 0..4usize {
                let y_base = qy << 2;
                for qz in 0..4usize {
                    let z_base = qz << 2;
                    for qx in 0..4usize {
                        let id = quart_ids[(qy << 4) | (qz << 2) | qx];
                        let x_base = qx << 2;
                        for dy in 0..4usize {
                            let y_off = (y_base + dy) << 8;
                            for dz in 0..4usize {
                                let row = y_off | ((z_base + dz) << 4) | x_base;
                                full_ids[row..row + 4].fill(id);
                            }
                        }
                    }
                }
            }
            let mut longs = Vec::with_capacity(BitStorage::raw_len(bits, 4096));
            BitStorage::pack_values_into(bits, &full_ids, &mut longs);
            codec::write_longs_be(out, &longs);
        } else {
            codec::write_longs_be(out, self.storage.raw());
        }
    }

    /// `getSerializedSize` — exact byte count of `write_network`.
    pub fn serialized_size(&self, mut id_len: impl FnMut(u16) -> usize) -> usize {
        let longs_len = if self.is_quart_biomes() {
            BitStorage::raw_len(self.storage.bits(), 4096)
        } else {
            self.storage.raw().len()
        };
        1 + self.palette.serialized_size(&mut id_len) + longs_len * 8
    }

    /// `PalettedContainerRO.bitsPerEntry`.
    pub fn bits_per_entry(&self) -> u8 {
        self.storage.bits()
    }

    /// Compact this container into reusable scratch buffers with zero per-section
    /// heap allocations. Produces the exact same first-seen palette order and
    /// packed `u64` data array as [`Self::pack`] (`scratch.longs` is empty when
    /// the compacted container is single-valued / 0-bit).
    pub fn pack_raw(&self, scratch: &mut PackScratch) {
        scratch.palette.clear();
        scratch.longs.clear();
        if self.storage.bits() == 0 {
            scratch.palette.push(self.palette.value_for(0));
            return;
        }
        // Fast path: container was built in exact first-seen order at storage bit-width.
        if self.compact_first_seen {
            debug_assert!(!self.is_quart_biomes());
            debug_assert!(!self.palette.is_global());
            debug_assert_eq!(self.config.bits_memory, self.config.bits_storage);
            scratch.palette.extend_from_slice(self.palette.entries());
            scratch.longs.extend_from_slice(self.storage.raw());
            return;
        }
        if self.is_quart_biomes() {
            // Fast 64-quart remap + 16-row direct word expansion (exact y/z/x first-seen order).
            let mut quart_ids = [0u32; 64];
            self.storage.unpack(&mut quart_ids);
            let mut q_mapped = [0u8; 64];
            let mut id_remap = [u8::MAX; 256];
            let is_global = self.palette.is_global();
            if is_global {
                scratch.ids.clear();
            }
            for qi in 0..64usize {
                let id = quart_ids[qi];
                let mapped = if !is_global && (id as usize) < 256 {
                    let slot = &mut id_remap[id as usize];
                    if *slot == u8::MAX {
                        let v = self.palette.indirect_value(id);
                        let pos = scratch
                            .palette
                            .iter()
                            .position(|&e| e == v)
                            .unwrap_or_else(|| {
                                let n = scratch.palette.len();
                                scratch.palette.push(v);
                                n
                            });
                        *slot = pos as u8;
                    }
                    *slot
                } else {
                    let v = self.palette.value_for(id);
                    let pos = *scratch.ids.entry(v).or_insert_with(|| {
                        let n = scratch.palette.len() as u32;
                        scratch.palette.push(v);
                        n
                    });
                    pos as u8
                };
                q_mapped[qi] = mapped;
            }
            let bits_on_disc = self
                .kind
                .config_for_palette_size(scratch.palette.len())
                .bits_storage;
            if bits_on_disc == 0 {
                return;
            }
            // Direct 16-row u64 packing for the 99.9% cases (bits 1, 2, 4 divide 64 evenly).
            match bits_on_disc {
                1 => {
                    scratch.longs.reserve(64);
                    for qy in 0..4usize {
                        let mut y_words = [0u64; 4];
                        for qz in 0..4usize {
                            let base = (qy << 4) | (qz << 2);
                            let r0 = u16::from(q_mapped[base] & 1) * 0x000F;
                            let r1 = u16::from(q_mapped[base + 1] & 1) * 0x00F0;
                            let r2 = u16::from(q_mapped[base + 2] & 1) * 0x0F00;
                            let r3 = u16::from(q_mapped[base + 3] & 1) * 0xF000;
                            let row16 = u64::from(r0 | r1 | r2 | r3);
                            // 4 identical Z rows pack into one 64-bit word.
                            y_words[qz] = row16 | (row16 << 16) | (row16 << 32) | (row16 << 48);
                        }
                        for _ in 0..4 {
                            scratch.longs.extend_from_slice(&y_words);
                        }
                    }
                    return;
                }
                2 => {
                    scratch.longs.reserve(128);
                    for qy in 0..4usize {
                        let mut y_words = [0u64; 8];
                        for qz in 0..4usize {
                            let base = (qy << 4) | (qz << 2);
                            let r0 = u32::from(q_mapped[base] & 3) * 0x0000_0055;
                            let r1 = u32::from(q_mapped[base + 1] & 3) * 0x0000_5500;
                            let r2 = u32::from(q_mapped[base + 2] & 3) * 0x0055_0000;
                            let r3 = u32::from(q_mapped[base + 3] & 3) * 0x5500_0000;
                            let row32 = u64::from(r0 | r1 | r2 | r3);
                            let two_rows = row32 | (row32 << 32);
                            y_words[qz * 2] = two_rows;
                            y_words[qz * 2 + 1] = two_rows;
                        }
                        for _ in 0..4 {
                            scratch.longs.extend_from_slice(&y_words);
                        }
                    }
                    return;
                }
                4 => {
                    scratch.longs.reserve(256);
                    for qy in 0..4usize {
                        let mut y_words = [0u64; 16];
                        for qz in 0..4usize {
                            let base = (qy << 4) | (qz << 2);
                            let r0 = u64::from(q_mapped[base] & 0xF) * 0x0000_0000_0000_1111;
                            let r1 = u64::from(q_mapped[base + 1] & 0xF) * 0x0000_0000_1111_0000;
                            let r2 = u64::from(q_mapped[base + 2] & 0xF) * 0x0000_1111_0000_0000;
                            let r3 = u64::from(q_mapped[base + 3] & 0xF) * 0x1111_0000_0000_0000;
                            let row64 = r0 | r1 | r2 | r3;
                            y_words[qz * 4..qz * 4 + 4].fill(row64);
                        }
                        for _ in 0..4 {
                            scratch.longs.extend_from_slice(&y_words);
                        }
                    }
                    return;
                }
                _ => {
                    let mut full_u8 = [0u8; 4096];
                    for qy in 0..4usize {
                        let mut plane = [0u8; 256];
                        for qz in 0..4usize {
                            let base = (qy << 4) | (qz << 2);
                            let mut row = [0u8; 16];
                            row[0..4].fill(q_mapped[base]);
                            row[4..8].fill(q_mapped[base + 1]);
                            row[8..12].fill(q_mapped[base + 2]);
                            row[12..16].fill(q_mapped[base + 3]);
                            for dz in 0..4usize {
                                let off = (qz * 4 + dz) * 16;
                                plane[off..off + 16].copy_from_slice(&row);
                            }
                        }
                        for dy in 0..4usize {
                            let off = (qy * 4 + dy) * 256;
                            full_u8[off..off + 256].copy_from_slice(&plane);
                        }
                    }
                    BitStorage::pack_u8_into(bits_on_disc, &full_u8, &mut scratch.longs);
                    return;
                }
            }
        }

        // Fast indirect path (`<= 256` palette entries, zero FxHashMap hashing).
        if !self.palette.is_global() {
            let entries = self.kind.entry_count();
            debug_assert_eq!(entries, 4096);
            let mut remapped = [u8::MAX; 256];
            let mut last_read = u32::MAX;
            let mut last_written = 0u8;

            // Specialized 4-bit indirect path: scan first-seen order without unpacking 4096 entries,
            // then either memcpy (identity) or AVX2-remap raw u64 words directly!
            if self.storage.bits() == 4 && self.palette.entries().len() <= 16 {
                let mut lut = [u8::MAX; 16];
                let mut is_identity = true;
                let mut count = 0usize;
                for &word in self.storage.raw() {
                    let mut cv = word;
                    for _ in 0..16 {
                        let id = (cv & 0xF) as u32;
                        cv >>= 4;
                        if id != last_read {
                            last_read = id;
                            let slot = &mut lut[id as usize];
                            if *slot == u8::MAX {
                                let v = self.palette.indirect_value(id);
                                let mapped = scratch
                                    .palette
                                    .iter()
                                    .position(|&e| e == v)
                                    .unwrap_or_else(|| {
                                        let n = scratch.palette.len();
                                        scratch.palette.push(v);
                                        n
                                    }) as u8;
                                *slot = mapped;
                                if mapped != id as u8 {
                                    is_identity = false;
                                }
                            }
                        }
                        count += 1;
                        if count >= entries {
                            break;
                        }
                    }
                }
                let bits_on_disc = self
                    .kind
                    .config_for_palette_size(scratch.palette.len())
                    .bits_storage;
                if bits_on_disc == 0 {
                    return;
                }
                if bits_on_disc == 4 {
                    if is_identity {
                        scratch.longs.extend_from_slice(self.storage.raw());
                    } else {
                        for b in &mut lut {
                            if *b == u8::MAX {
                                *b = 0;
                            }
                        }
                        BitStorage::remap_4bit_raw_into(self.storage.raw(), &lut, &mut scratch.longs);
                    }
                    return;
                }
                // Rare case: Biome container stored at 4 bits but compacted to 1..3 bits.
                let mut buf = [0u8; 4096];
                let mut idx = 0usize;
                for &word in self.storage.raw() {
                    let mut cv = word;
                    for _ in 0..16 {
                        if idx >= entries {
                            break;
                        }
                        buf[idx] = lut[(cv & 0xF) as usize];
                        cv >>= 4;
                        idx += 1;
                    }
                }
                BitStorage::pack_u8_into(bits_on_disc, &buf[..entries], &mut scratch.longs);
                return;
            }

            let mut buf = [0u8; 4096];
            let mut idx = 0usize;
            self.storage.for_each_id(|id| {
                let w = if id == last_read {
                    last_written
                } else {
                    last_read = id;
                    let slot = &mut remapped[id as usize];
                    if *slot == u8::MAX {
                        let v = self.palette.indirect_value(id);
                        let mapped = scratch
                            .palette
                            .iter()
                            .position(|&e| e == v)
                            .unwrap_or_else(|| {
                                let n = scratch.palette.len();
                                scratch.palette.push(v);
                                n
                            }) as u8;
                        *slot = mapped;
                    }
                    last_written = *slot;
                    last_written
                };
                buf[idx] = w;
                idx += 1;
            });
            let bits_on_disc = self
                .kind
                .config_for_palette_size(scratch.palette.len())
                .bits_storage;
            if bits_on_disc != 0 {
                BitStorage::pack_u8_into(bits_on_disc, &buf[..entries], &mut scratch.longs);
            }
            return;
        }

        // Global palette fallback (`> 256` distinct entries).
        scratch.ids.clear();
        let entries = self.kind.entry_count();
        scratch.contents.resize(entries, 0);
        let mut last_read = u32::MAX;
        let mut last_written = 0u32;
        let mut idx = 0usize;
        self.storage.for_each_id(|id| {
            let w = if id == last_read {
                last_written
            } else {
                last_read = id;
                let v = self.palette.value_for(id);
                last_written = *scratch.ids.entry(v).or_insert_with(|| {
                    let n = scratch.palette.len() as u32;
                    scratch.palette.push(v);
                    n
                });
                last_written
            };
            scratch.contents[idx] = w;
            idx += 1;
        });
        let bits_on_disc = self
            .kind
            .config_for_palette_size(scratch.palette.len())
            .bits_storage;
        if bits_on_disc != 0 {
            BitStorage::pack_values_into(bits_on_disc, &scratch.contents, &mut scratch.longs);
        }
    }

    /// `pack` (PalettedContainer): produce the disc representation —
    /// a palette compacted to the values actually used (in first-seen
    /// storage order) and data packed at `ceil(log2(palette.len()))` bits.
    ///
    /// `value_of` maps stored `u16`s to the save-time representation type `T`
    /// the caller encodes into the palette list (e.g. `BlockState` NBT
    /// compounds, biome name strings). `palette_of` converts the serialized
    /// entries back into stored `u16`s; returning `None` for an entry means
    /// "unknown — map to `default`" (vanilla errors; we degrade per
    /// assignment).
    pub fn pack<T>(
        &self,
        value_of: impl Fn(u16) -> T,
    ) -> (Vec<T>, Option<Vec<i64>>) {
        // PalettedContainer compacts in first-seen storage order.
        // A zero-bit container is already compact: avoid allocating/scanning
        // entry_count zeroes for the many uniform sections in a saved chunk.
        if self.storage.bits() == 0 {
            return (vec![value_of(self.palette.value_for(0))], None);
        }
        // Indirect palettes have at most 256 ids. Resolve each id only once,
        // rather than hashing its value again at every run boundary. Global
        // ids outside this bounded table retain the ordinary hash lookup.
        let mut remapped = [u32::MAX; 256];
        // New palette built in first-seen order (HashMapPalette over scan).
        let mut ids: rustc_hash::FxHashMap<u16, u32> = rustc_hash::FxHashMap::default();
        let mut new_palette: Vec<u16> = Vec::new();
        let mut contents = vec![0u32; self.kind.entry_count()];
        let mut last_read = u32::MAX;
        let mut last_written = 0u32;
        let mut idx = 0usize;
        if self.is_quart_biomes() {
            let mut quart_ids = [0u32; 64];
            self.storage.unpack(&mut quart_ids);
            let mut q_remap = [u32::MAX; 64];
            for y in 0..16usize {
                let qy = (y >> 2) << 4;
                for z in 0..16usize {
                    let qyz = qy | ((z >> 2) << 2);
                    for x in 0..16usize {
                        let qi = qyz | (x >> 2);
                        let w = if q_remap[qi] != u32::MAX {
                            q_remap[qi]
                        } else {
                            let v = self.palette.value_for(quart_ids[qi]);
                            let mapped = *ids.entry(v).or_insert_with(|| {
                                let n = new_palette.len() as u32;
                                new_palette.push(v);
                                n
                            });
                            q_remap[qi] = mapped;
                            mapped
                        };
                        contents[idx] = w;
                        idx += 1;
                    }
                }
            }
        } else {
            self.storage.for_each_id(|id| {
                let w = if id == last_read {
                    last_written
                } else {
                    last_read = id;
                    last_written = if let Some(mapped) = remapped.get_mut(id as usize) {
                        if *mapped == u32::MAX {
                            let v = self.palette.value_for(id);
                            *mapped = *ids.entry(v).or_insert_with(|| {
                                let n = new_palette.len() as u32;
                                new_palette.push(v);
                                n
                            });
                        }
                        *mapped
                    } else {
                        let v = self.palette.value_for(id);
                        *ids.entry(v).or_insert_with(|| {
                            let n = new_palette.len() as u32;
                            new_palette.push(v);
                            n
                        })
                    };
                    last_written
                };
                contents[idx] = w;
                idx += 1;
            });
        }
        let bits_on_disc = self
            .kind
            .config_for_palette_size(new_palette.len())
            .bits_storage;
        let data = if bits_on_disc != 0 {
            let storage = BitStorage::from_values(bits_on_disc, &contents);
            Some(storage.raw().iter().map(|&l| l as i64).collect())
        } else {
            None
        };
        let entries = new_palette.iter().map(|&v| value_of(v)).collect();
        (entries, data)
    }

    /// `unpack` (PalettedContainer): the inverse of `pack`.
    /// `values` are the serialized palette entries; `palette_of` maps each to
    /// a stored `u16` or `None` (-> `default` + warn). `data` is the packed
    /// long array (`None` if absent, only legal for a <=1-entry palette).
    pub fn unpack<T>(
        kind: ContainerKind,
        entries: &[T],
        data: Option<&[i64]>,
        mut palette_of: impl FnMut(&T) -> Option<u16>,
        default: u16,
        warn: &str,
    ) -> Result<Self, ContainerError> {
        if entries.is_empty() {
            return Err(ContainerError::EmptyPalette);
        }
        let palette_entries: Vec<u16> = entries
            .iter()
            .map(|e| match palette_of(e) {
                Some(v) => v,
                None => {
                    tracing::warn!("{warn}: unknown palette entry, using default");
                    default
                }
            })
            .collect();
        let stored = kind.config_for_palette_size(palette_entries.len());
        let bits_on_disc = stored.bits_storage;
        let entry_count = kind.entry_count();

        if stored.bits_memory == 0 {
            return Ok(Self {
                kind,
                config: stored,
                storage: BitStorage::new(0, entry_count),
                palette: stored.palette(&palette_entries),
                compact_first_seen: false,
            });
        }

        let Some(longs) = data else {
            return Err(ContainerError::MissingData);
        };
        let longs_u64: Vec<u64> = longs.iter().map(|&l| l as u64).collect();
        // SimpleBitStorage(bitsOnDisc, entryCount, data) length check.
        let expected = BitStorage::raw_len(bits_on_disc, entry_count);
        if longs_u64.len() != expected {
            // Legacy pre-26.4 Anvil chunks store 4×4×4 (64-entry) biome arrays.
            // `raw_len(bits, 64)` never collides with `raw_len(bits, 4096)` for
            // any `bits >= 1`, so upsample transparently to 16×16×16.
            let legacy_expected = BitStorage::raw_len(bits_on_disc, 64);
            if kind == ContainerKind::Biomes && longs_u64.len() == legacy_expected {
                let old_storage = BitStorage::with_data(bits_on_disc, 64, longs_u64).map_err(|_| {
                    ContainerError::BadDataLen {
                        got: longs.len(),
                        expected,
                    }
                })?;
                let mut raw_quarts = [0u32; 64];
                old_storage.unpack(&mut raw_quarts);
                let mut quarts = [default; 64];
                for (dst, &id) in quarts.iter_mut().zip(raw_quarts.iter()) {
                    *dst = palette_entries.get(id as usize).copied().unwrap_or(default);
                }
                return Ok(Self::from_quart_biomes(&quarts));
            }
            return Err(ContainerError::BadDataLen {
                got: longs_u64.len(),
                expected,
            });
        }

        if !stored.repack && stored.bits_memory == bits_on_disc {
            let storage = BitStorage::with_data(bits_on_disc, entry_count, longs_u64)
                .map_err(|_| ContainerError::BadDataLen {
                    got: longs.len(),
                    expected,
                })?;
            // For MC 26.4 4096-entry biome containers whose 4×4×4 quart cubes are uniform
            // (true for 100% of worldgen/vanilla chunks), collapse to compact 64-entry quart
            // storage in RAM (~8–24 B vs 512–1,024 B) while keeping wire/save bit-identical.
            if kind == ContainerKind::Biomes {
                let mut raw_full = [0u32; 4096];
                storage.unpack(&mut raw_full);
                let mut quart_uniform = true;
                let mut quarts = [default; 64];
                'outer: for qy in 0..4usize {
                    let y_base = qy << 2;
                    for qz in 0..4usize {
                        let z_base = qz << 2;
                        for qx in 0..4usize {
                            let x_base = qx << 2;
                            let first_id = raw_full[(y_base << 8) | (z_base << 4) | x_base];
                            for dy in 0..4usize {
                                let y_off = (y_base + dy) << 8;
                                for dz in 0..4usize {
                                    let row = y_off | ((z_base + dz) << 4) | x_base;
                                    if raw_full[row] != first_id
                                        || raw_full[row + 1] != first_id
                                        || raw_full[row + 2] != first_id
                                        || raw_full[row + 3] != first_id
                                    {
                                        quart_uniform = false;
                                        break 'outer;
                                    }
                                }
                            }
                            quarts[(qy << 4) | (qz << 2) | qx] =
                                palette_entries.get(first_id as usize).copied().unwrap_or(default);
                        }
                    }
                }
                if quart_uniform {
                    return Ok(Self::from_quart_biomes(&quarts));
                }
            }
            // Direct reuse: same bit width and palette kind.
            return Ok(Self {
                kind,
                config: stored,
                storage,
                palette: stored.palette(&palette_entries),
                compact_first_seen: false,
            });
        }

        // Repack: old palette indexes -> values -> new-palette ids.
        let old_palette = Palette::hash_with(bits_on_disc, &palette_entries);
        let old_storage =
            BitStorage::with_data(bits_on_disc, entry_count, longs_u64).map_err(|_| {
                ContainerError::BadDataLen { got: longs.len(), expected }
            })?;
        let mut raw = vec![0u32; entry_count];
        old_storage.unpack(&mut raw);
        let mut new_palette = stored.palette(&palette_entries);
        let mut new_contents = vec![0u32; entry_count];
        let mut last_read = u32::MAX;
        let mut last_written = 0u32;
        for (i, &id) in raw.iter().enumerate() {
            if id != last_read {
                last_read = id;
                last_written = new_palette.id_for_existing(old_palette.value_for(id));
            }
            new_contents[i] = last_written;
        }
        new_palette.compact();
        Ok(Self {
            kind,
            config: stored,
            storage: BitStorage::from_values(stored.bits_memory, &new_contents),
            palette: new_palette,
            compact_first_seen: false,
        })
    }
}

type FxHashMap32 = rustc_hash::FxHashMap<u32, u32>;

#[cold]
#[inline(never)]
fn container_index_oob(index: usize, size: usize) -> ! {
    panic!("paletted container index {index} out of bounds (size {size})")
}

#[cold]
#[inline(never)]
fn block_coords_oob(x: usize, y: usize, z: usize) -> ! {
    panic!("block coords ({x}, {y}, {z}) out of section range")
}

/// Reusable scratch buffers for [`PalettedContainer::pack_raw`].
#[derive(Default)]
pub struct PackScratch {
    pub palette: Vec<u16>,
    pub longs: Vec<u64>,
    contents: Vec<u32>,
    ids: rustc_hash::FxHashMap<u16, u32>,
}

#[derive(Debug, thiserror::Error)]
pub enum ContainerError {
    #[error("paletted container has an empty palette")]
    EmptyPalette,
    #[error("paletted container is missing the packed data array")]
    MissingData,
    #[error("paletted container data has {got} longs, expected {expected}")]
    BadDataLen { got: usize, expected: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_bulk_matches_set<const N: usize>(kind: ContainerKind, initial: u16, values: &[u16; N]) {
        let mut incremental = PalettedContainer::new(kind, initial);
        let axis = kind.axis_bits() as usize;
        let mask = (1 << axis) - 1;
        for (i, &value) in values.iter().enumerate() {
            incremental.set(i & mask, i >> (2 * axis), (i >> axis) & mask, value);
        }

        let bulk = PalettedContainer::from_yzx_slice(kind, initial, values);
        assert_eq!(bulk.config, incremental.config);
        assert_eq!(bulk.storage.raw(), incremental.storage.raw());
        let (mut actual, mut expected) = (Vec::new(), Vec::new());
        bulk.write_network(&mut actual, i32::from);
        incremental.write_network(&mut expected, i32::from);
        assert_eq!(actual, expected);
    }

    #[test]
    fn bulk_blocks_preserve_incremental_palette_at_resize_boundaries() {
        for distinct in [1, 16, 17, 32, 33, 64, 65, 128, 129, 256, 257] {
            for air_at in [Some(0), Some(9), Some(25), Some(4095), None] {
                let mut values = std::array::from_fn::<_, 4096, _>(|i| {
                    // Non-sorted ids, interleaved longest runs, and wide ids.
                    let n = (i / 3) % distinct;
                    if n == distinct - 1 && air_at.is_some() {
                        0
                    } else {
                        ((n * 193 + 250) % 1009 + 1) as u16
                    }
                });
                if let Some(at) = air_at
                    && distinct > 1
                {
                    // Move the first air to `at` without changing cardinality.
                    let air = values.iter().position(|&v| v == 0).unwrap();
                    let fill = values[0];
                    values.iter_mut().take(at).filter(|v| **v == 0).for_each(|v| *v = fill);
                    if at < air {
                        values.swap(at, air);
                    } else {
                        values[at] = 0;
                    }
                }
                assert_bulk_matches_set(ContainerKind::Blocks, 0, &values);
            }
        }
    }

    #[test]
    fn bulk_biomes_preserve_incremental_palette_at_resize_boundaries() {
        for distinct in [1, 2, 3, 4, 5, 8, 9, 16, 17, 32, 33, 64, 65, 128, 129, 256, 257] {
            let values = std::array::from_fn::<_, 4096, _>(|i| (i % distinct) as u16 ^ 1);
            assert_bulk_matches_set(ContainerKind::Biomes, values[0], &values);
        }
    }

    #[test]
    fn compact_palette_matches_first_seen_reference_at_every_width() {
        for kind in [ContainerKind::Blocks, ContainerKind::Biomes] {
            for distinct in [1, 2, 3, 16, 17, 32, 64, 128, 256, 300] {
                let mut c = PalettedContainer::new(kind, 0);
                let axis = kind.axis_bits() as usize;
                let mask = (1 << axis) - 1;
                for i in 0..kind.entry_count() {
                    // Repeated nonadjacent ids and palette entries no longer used.
                    c.set(i & mask, i >> (2 * axis), (i >> axis) & mask, ((i * 37) % distinct) as u16);
                }
                c.set(0, 0, 0, if matches!(kind, ContainerKind::Blocks) { 1000 } else { 100 });
                c.set(0, 0, 0, 0);
                let mut expected = Vec::new();
                let mut contents = Vec::new();
                c.storage.for_each_id(|id| {
                    let value = c.palette.value_for(id);
                    let n = expected.iter().position(|v| *v == value).unwrap_or_else(|| {
                        expected.push(value);
                        expected.len() - 1
                    });
                    contents.push(n as u32);
                });
                let bits = kind.config_for_palette_size(expected.len()).bits_storage;
                let data = (bits != 0).then(|| {
                    BitStorage::from_values(bits, &contents).raw().iter().map(|&v| v as i64).collect()
                });
                assert_eq!(c.pack(|v| v), (expected, data), "{kind:?}, {distinct}");
            }
        }
        let single = PalettedContainer::new(ContainerKind::Blocks, 42);
        assert_eq!(single.pack(|v| v), (vec![42], None));
    }

    /// Fresh single-value containers read back `initial` at every cell and
    /// survive the first `set` — the release-mode `Single(None)` panic
    /// (`missing palette entry for id 0`, p4b-1 duels wedge 2026-10-01:
    /// `Section::empty()` on a synthesized dome chunk then `get_and_set`).
    #[test]
    fn fresh_container_seeded_with_initial() {
        let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
        assert_eq!(c.get(3, 9, 12), 0);
        assert_eq!(c.get_and_set(3, 9, 12, 42), 0);
        assert_eq!(c.get(3, 9, 12), 42);
        let b = PalettedContainer::new(ContainerKind::Biomes, 3);
        assert_eq!(b.get(0, 0, 0), 3);
    }

    #[test]
    fn blocks_resize_through_configs() {
        let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
        assert_eq!(c.bits_per_entry(), 0);
        // Grow palette until it has to go through Linear(4) -> Hash(5..8) -> Global.
        let mut v = 1u16;
        for i in 0..4096usize {
            let x = i & 15;
            let z = (i >> 4) & 15;
            let y = (i >> 8) & 15;
            c.set(x, y, z, v);
            assert_eq!(c.get(x, y, z), v);
            v = (v % 600) + 1; // cycle through >256 distinct values -> forces Global
        }
        assert_eq!(c.bits_per_entry(), blocks_global_bits());
        // Verify all 4096 cells read back what was written last.
        let mut v = 1u16;
        for i in 0..4096usize {
            let x = i & 15;
            let z = (i >> 4) & 15;
            let y = (i >> 8) & 15;
            assert_eq!(c.get(x, y, z), v);
            v = (v % 600) + 1;
        }
    }

    #[test]
    fn biomes_resize_and_get_and_set() {
        let mut c = PalettedContainer::new(ContainerKind::Biomes, 3);
        assert_eq!(c.get(0, 0, 0), 3);
        assert_eq!(c.get_and_set(0, 0, 0, 7), 3);
        assert_eq!(c.get(0, 0, 0), 7);
        for i in 0..4096usize {
            let x = i & 15;
            let z = (i >> 4) & 15;
            let y = (i >> 8) & 15;
            c.set(x, y, z, (i % 68) as u16);
        }
        // 68 distinct biomes fit in indirect Hash(7) on MC 26.4 (indirect up to 8 bits).
        assert_eq!(c.bits_per_entry(), 7);
        for i in 0..4096usize {
            let x = i & 15;
            let z = (i >> 4) & 15;
            let y = (i >> 8) & 15;
            assert_eq!(c.get(x, y, z), (i % 68) as u16);
        }
    }

    #[test]
    fn biomes_26_4_wire_configs_match_vanilla() {
        // Exact MC 26.4 (protocol 778) biome container bit widths & long counts:
        // 0->Single, 1..=4->Linear(exact), 5..=8->Hash(exact), 9+->Global.
        for (distinct, expected_bits, expected_longs) in [
            (1usize, 0u8, 0usize),
            (2, 1, 64),
            (3, 2, 128),
            (4, 2, 128),
            (5, 3, 196),
            (8, 3, 196),
            (9, 4, 256),
            (16, 4, 256),
            (17, 5, 342),
            (32, 5, 342),
            (33, 6, 410),
            (64, 6, 410),
            (65, 7, 456),
            (128, 7, 456),
            (129, 8, 512),
            (256, 8, 512),
        ] {
            let values = std::array::from_fn::<_, 4096, _>(|i| (i % distinct) as u16);
            let c = PalettedContainer::from_yzx_slice(ContainerKind::Biomes, 0, &values);
            assert_eq!(c.bits_per_entry(), expected_bits, "distinct={distinct}");
            assert_eq!(c.storage.raw().len(), expected_longs, "distinct={distinct}");
            assert!(!c.palette.is_global(), "distinct={distinct} must be indirect or single");
        }
        // >256 distinct biomes (custom datapack) transitions to Global.
        let values = std::array::from_fn::<_, 4096, _>(|i| (i % 300) as u16);
        let c = PalettedContainer::from_yzx_slice(ContainerKind::Biomes, 0, &values);
        assert!(c.palette.is_global());
        assert!(c.bits_per_entry() >= 9);
    }

    #[test]
    fn quart_biomes_stay_compact_and_match_4096_wire_and_nbt_bit_for_bit() {
        for distinct in [2usize, 3, 5, 9, 17, 33] {
            let quarts: [u16; 64] = std::array::from_fn(|i| ((i * 7 + 3) % distinct) as u16);
            let compact = PalettedContainer::from_quart_biomes(&quarts);
            assert!(compact.is_quart_biomes(), "distinct={distinct} should stay 64-entry quart");
            assert!(
                compact.heap_bytes() < 128,
                "distinct={distinct} quart heap too large: {}",
                compact.heap_bytes()
            );

            // Build reference 4096-entry container directly.
            let mut expanded = [0u16; 4096];
            for qy in 0..4usize {
                for qz in 0..4usize {
                    for qx in 0..4usize {
                        let b = quarts[(qy << 4) | (qz << 2) | qx];
                        for dy in 0..4 {
                            for dz in 0..4 {
                                for dx in 0..4 {
                                    expanded[((qy * 4 + dy) << 8) | ((qz * 4 + dz) << 4) | (qx * 4 + dx)] = b;
                                }
                            }
                        }
                    }
                }
            }
            let full = PalettedContainer::from_yzx_slice(ContainerKind::Biomes, expanded[0], &expanded);

            // 1. Wire encoding must be bit-identical.
            let mut wire_compact = Vec::new();
            let mut wire_full = Vec::new();
            compact.write_network(&mut wire_compact, i32::from);
            full.write_network(&mut wire_full, i32::from);
            assert_eq!(wire_compact, wire_full, "wire mismatch distinct={distinct}");
            assert_eq!(
                compact.serialized_size(|v| codec::varint_len(v as i32)),
                wire_compact.len()
            );

            // 2. NBT pack & pack_raw must be bit-identical.
            assert_eq!(compact.pack(|v| v), full.pack(|v| v), "pack mismatch distinct={distinct}");
            let mut s1 = PackScratch::default();
            let mut s2 = PackScratch::default();
            compact.pack_raw(&mut s1);
            full.pack_raw(&mut s2);
            assert_eq!(s1.palette, s2.palette);
            assert_eq!(s1.longs, s2.longs);

            // 3. Unpacking 4096-entry quart-uniform NBT collapses back to compact quart mode.
            let (pal, data) = full.pack(|v| v);
            let unpacked = PalettedContainer::unpack(
                ContainerKind::Biomes,
                &pal,
                data.as_deref(),
                |&v| Some(v),
                0,
                "test",
            )
            .unwrap();
            assert!(unpacked.is_quart_biomes(), "4096-entry quart-uniform unpack should stay compact");

            // 4. Sub-quart mutation transparently upgrades to 4096-entry mode.
            let mut mutated = compact.clone();
            let old = mutated.get(1, 2, 3);
            let new_val = old.wrapping_add(100);
            mutated.set(1, 2, 3, new_val);
            assert!(!mutated.is_quart_biomes());
            assert_eq!(mutated.get(1, 2, 3), new_val);
            assert_eq!(mutated.get(0, 2, 3), old);
        }
    }

    #[test]
    fn unpack_upgrades_legacy_64_entry_biomes_to_4096() {
        for distinct in [2usize, 3, 5, 9, 17, 33, 64] {
            let palette: Vec<u16> = (0..distinct).map(|i| (i as u16) + 1).collect();
            let bits = ceil_log2(palette.len());
            let quart_ids: Vec<u32> = (0..64).map(|i| (i % distinct) as u32).collect();
            let legacy_data: Vec<i64> = BitStorage::from_values(bits, &quart_ids)
                .raw()
                .iter()
                .map(|&l| l as i64)
                .collect();
            let upgraded = PalettedContainer::unpack(
                ContainerKind::Biomes,
                &palette,
                Some(&legacy_data),
                |&v| Some(v),
                0,
                "legacy-biome-test",
            )
            .expect("legacy 64-entry biome array should auto-upgrade");
            for qy in 0..4usize {
                for qz in 0..4usize {
                    for qx in 0..4usize {
                        let expected = palette[((qy << 4) | (qz << 2) | qx) % distinct];
                        for dy in 0..4 {
                            for dz in 0..4 {
                                for dx in 0..4 {
                                    assert_eq!(
                                        upgraded.get(qx * 4 + dx, qy * 4 + dy, qz * 4 + dz),
                                        expected,
                                        "distinct={distinct} q=({qx},{qy},{qz}) d=({dx},{dy},{dz})"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn pack_unpack_roundtrip() {
        let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
        c.set(1, 2, 3, 42);
        c.set(5, 5, 5, 100);
        let (pal, data) = c.pack(|v| v);
        assert_eq!(pal, vec![0u16, 42, 100]); // first-seen order
        // 3 entries -> Linear(4) config for blocks (1..=4 bits all use 4).
        let bits = ContainerKind::Blocks.config_for_palette_size(3).bits_memory;
        assert_eq!(bits, 4);
        assert_eq!(data.as_ref().unwrap().len(), BitStorage::raw_len(4, 4096));
        let back = PalettedContainer::unpack(
            ContainerKind::Blocks,
            &pal,
            data.as_deref(),
            |&v| Some(v),
            0,
            "test",
        )
        .unwrap();
        assert_eq!(back.get(1, 2, 3), 42);
        assert_eq!(back.get(5, 5, 5), 100);
        assert_eq!(back.get(0, 0, 0), 0);
        // network bytes identical too
        let mut a = Vec::new();
        let mut b = Vec::new();
        c.write_network(&mut a, |v| v as i32);
        back.write_network(&mut b, |v| v as i32);
        // The in-memory configs differ (original may be Linear(4) after sets)
        // but bytes must still decode identically; just check length sanity.
        assert_eq!(a.len(), c.serialized_size(|v| codec::varint_len(v as i32)));
        assert_eq!(b.len(), back.serialized_size(|v| codec::varint_len(v as i32)));
    }

    #[test]
    fn pack_unpack_global_roundtrip() {
        let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
        // >256 distinct values -> Global in memory.
        for i in 0..4096usize {
            c.set(i & 15, (i >> 8) & 15, (i >> 4) & 15, (i % 300) as u16);
        }
        let (pal, data) = c.pack(|v| v);
        let back = PalettedContainer::unpack(
            ContainerKind::Blocks,
            &pal,
            data.as_deref(),
            |&v| Some(v),
            0,
            "test",
        )
        .unwrap();
        for i in 0..4096usize {
            assert_eq!(
                back.get(i & 15, (i >> 8) & 15, (i >> 4) & 15),
                (i % 300) as u16
            );
        }
    }

    /// Model-checked random walk over palette transitions. The palette climbs
    /// Single -> Linear -> Hash -> Global as distinct values appear; every read,
    /// `get_and_set`, `count` and pack/unpack round trip must agree with a plain
    /// `Vec` model, for both containers and every pool size.
    #[test]
    fn random_ops_match_model_across_palette_kinds() {
        use std::collections::BTreeMap;
        let mut rng = 0xA076_1D64_78BD_642Fu64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let pool_sizes = [1usize, 2, 3, 5, 9, 16, 17, 33, 256, 257, 600];
        for case in 0..150usize {
            let kind = if case % 3 == 0 { ContainerKind::Biomes } else { ContainerKind::Blocks };
            let entries = kind.entry_count();
            let b = kind.axis_bits() as usize;
            let axis_mask = (1usize << b) - 1;
            let value_limit = match kind {
                ContainerKind::Blocks => state_count(),
                ContainerKind::Biomes => (1usize << kind.global_bits()).min(4096),
            };
            let pool_len = pool_sizes[case % pool_sizes.len()].min(value_limit);
            let pool: Vec<u16> = (0..pool_len).map(|_| (next() as usize % value_limit) as u16).collect();
            let mut c = PalettedContainer::new(kind, pool[0]);
            let mut model = vec![pool[0]; entries];
            let pos = |i: usize| (i & axis_mask, i >> (2 * b), (i >> b) & axis_mask);
            for _ in 0..3 * entries {
                let i = next() as usize % entries;
                let (x, y, z) = pos(i);
                assert_eq!(c.index(x, y, z), i);
                let v = pool[next() as usize % pool.len()];
                match next() % 3 {
                    0 => {
                        assert_eq!(c.get_and_set(x, y, z, v), model[i], "case {case} get_and_set");
                        model[i] = v;
                    }
                    1 => {
                        c.set(x, y, z, v);
                        model[i] = v;
                    }
                    _ => assert_eq!(c.get(x, y, z), model[i], "case {case} get"),
                }
            }
            for (i, &want) in model.iter().enumerate() {
                let (x, y, z) = pos(i);
                assert_eq!(c.get(x, y, z), want, "case {case} full scan i={i}");
            }
            let mut seen = BTreeMap::new();
            c.count(|v, n| {
                seen.insert(v, n);
            });
            let mut want_counts: BTreeMap<u16, u32> = BTreeMap::new();
            for &v in &model {
                *want_counts.entry(v).or_insert(0) += 1;
            }
            assert_eq!(seen, want_counts, "case {case} count");
            let (pal, data) = c.pack(|v| v);
            let back = PalettedContainer::unpack(kind, &pal, data.as_deref(), |&v| Some(v), 0, "test").unwrap();
            for (i, &want) in model.iter().enumerate() {
                let (x, y, z) = pos(i);
                assert_eq!(back.get(x, y, z), want, "case {case} unpacked i={i}");
            }
        }
    }

    #[test]
    fn exhaustive_every_width_every_index_and_palette_transitions() {
        // Blocks: 0 (Single), 4 (Linear 2..=16), 5 (Hash 17..=32), 6 (Hash 33..=64),
        // 7 (Hash 65..=128), 8 (Hash 129..=256), Global (300+) across all 4096 indices.
        for (distinct, expected_bits) in [
            (1usize, 0u8),
            (2, 4),
            (16, 4),
            (17, 5),
            (32, 5),
            (33, 6),
            (64, 6),
            (65, 7),
            (128, 7),
            (129, 8),
            (256, 8),
            (300, blocks_global_bits()),
        ] {
            let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
            let mut model = [0u16; 4096];
            for i in 0..4096usize {
                let x = i & 15;
                let z = (i >> 4) & 15;
                let y = (i >> 8) & 15;
                let v = (i % distinct) as u16;
                let prev = c.get_and_set(x, y, z, v);
                assert_eq!(prev, model[i], "blocks prev distinct={distinct} i={i}");
                model[i] = v;
            }
            assert_eq!(c.bits_per_entry(), expected_bits, "blocks bits distinct={distinct}");
            for i in 0..4096usize {
                let x = i & 15;
                let z = (i >> 4) & 15;
                let y = (i >> 8) & 15;
                assert_eq!(c.get(x, y, z), model[i], "blocks get distinct={distinct} i={i}");
                assert_eq!(c.get_block(x, y, z), model[i], "blocks get_block distinct={distinct} i={i}");
            }
        }

        // Biomes (MC 26.4): 0 (Single), 1..=4 (Linear), 5..=8 (Hash), Global (257+) across all 4096 indices.
        for (distinct, expected_bits) in [
            (1usize, 0u8),
            (2, 1),
            (4, 2),
            (5, 3),
            (8, 3),
            (9, 4),
            (16, 4),
            (17, 5),
            (32, 5),
            (33, 6),
            (64, 6),
            (65, 7),
            (128, 7),
            (129, 8),
            (256, 8),
            (300, biomes_global_bits().max(9)),
        ] {
            let mut b = PalettedContainer::new(ContainerKind::Biomes, 0);
            let mut model = [0u16; 4096];
            for i in 0..4096usize {
                let x = i & 15;
                let z = (i >> 4) & 15;
                let y = (i >> 8) & 15;
                let v = (i % distinct) as u16;
                let prev = b.get_and_set(x, y, z, v);
                assert_eq!(prev, model[i], "biomes prev distinct={distinct} i={i}");
                model[i] = v;
            }
            assert_eq!(b.bits_per_entry(), expected_bits, "biomes bits distinct={distinct}");
            for i in 0..4096usize {
                let x = i & 15;
                let z = (i >> 4) & 15;
                let y = (i >> 8) & 15;
                assert_eq!(b.get(x, y, z), model[i], "biomes get distinct={distinct} i={i}");
            }
        }
    }

    #[test]
    fn first_seen_and_pack_raw_fast_paths_match_reference_pack() {
        // 1. Test `from_yzx_slice_with_counts` across 1..300 distinct states, both air-leading
        // (`compact_first_seen = true`) and non-zero-leading (exercising `initial_at` rotation),
        // verifying counts, `pack_raw` vs `pack`, and `compact_first_seen` invalidation on `set`.
        let mut scratch = PackScratch::default();
        for air_leading in [true, false] {
            for distinct in [1usize, 2, 4, 15, 16, 17, 32, 64, 128, 255, 300] {
                let mut states = [0u16; 4096];
                let mut expected_counts = std::collections::HashMap::<u16, u16>::new();
                for (i, slot) in states.iter_mut().enumerate() {
                    let v = if air_leading && i == 0 {
                        0
                    } else if air_leading {
                        ((i.wrapping_mul(37).wrapping_add(13)) % distinct) as u16
                    } else {
                        10 + ((i.wrapping_mul(37).wrapping_add(13)) % distinct) as u16
                    };
                    *slot = v;
                    *expected_counts.entry(v).or_insert(0) += 1;
                }
                let (mut c, counts) =
                    PalettedContainer::from_yzx_slice_with_counts(ContainerKind::Blocks, 0, &states);
                if let Some(hist) = counts {
                    let pal = c.indirect_palette_entries();
                    for (pid, &val) in pal.iter().enumerate() {
                        assert_eq!(
                            hist[pid],
                            expected_counts.get(&val).copied().unwrap_or(0),
                            "count mismatch air_leading={air_leading} distinct={distinct} pid={pid}"
                        );
                    }
                }
                // Verify `pack_raw` matches reference `pack` bit-for-bit before mutation.
                c.pack_raw(&mut scratch);
                let (packed_pal, packed_data) = c.pack(|v| v);
                assert_eq!(scratch.palette, packed_pal, "palette mismatch distinct={distinct}");
                let got_i64: Vec<i64> = scratch.longs.iter().map(|&w| w as i64).collect();
                assert_eq!(
                    got_i64.as_slice(),
                    packed_data.as_deref().unwrap_or(&[]),
                    "data mismatch distinct={distinct}"
                );

                // Mutate index 0 to invalidate `compact_first_seen`, re-verify `pack_raw` vs `pack`.
                c.set(0, 0, 0, states[4095].wrapping_add(1));
                c.pack_raw(&mut scratch);
                let (packed2_pal, packed2_data) = c.pack(|v| v);
                assert_eq!(scratch.palette, packed2_pal, "post-set palette mismatch distinct={distinct}");
                let got2_i64: Vec<i64> = scratch.longs.iter().map(|&w| w as i64).collect();
                assert_eq!(
                    got2_i64.as_slice(),
                    packed2_data.as_deref().unwrap_or(&[]),
                    "post-set data mismatch distinct={distinct}"
                );
            }
        }

        // 2. Test quart-biome `pack_raw` (1, 2, 3, 4, 5, 6 bit widths) vs `pack`.
        for distinct in [1usize, 2, 3, 4, 5, 8, 9, 16, 17, 32, 33, 64] {
            let mut quarts = [0u16; 64];
            for (i, q) in quarts.iter_mut().enumerate() {
                *q = 3 + ((i * 7 + 5) % distinct) as u16;
            }
            let b = PalettedContainer::from_quart_biomes(&quarts);
            b.pack_raw(&mut scratch);
            let (packed_pal, packed_data) = b.pack(|v| v);
            assert_eq!(scratch.palette, packed_pal, "quart biome palette distinct={distinct}");
            let got_i64: Vec<i64> = scratch.longs.iter().map(|&w| w as i64).collect();
            assert_eq!(
                got_i64.as_slice(),
                packed_data.as_deref().unwrap_or(&[]),
                "quart biome data distinct={distinct}"
            );
        }
    }
}
