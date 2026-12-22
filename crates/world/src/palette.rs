//! Palettes for paletted containers.
//!
//! Port of `{Palette,SingleValuePalette,
//! LinearPalette,HashMapPalette,GlobalPalette} Java` specialized to `u16`
//! values (global ids are u16-sized for both block states and the synced
//! biome list). Equality is by value — vanilla uses identity equality, which
//! coincides because all palette values are canonical registry objects.
//!
//! - `Single`  — `SingleValuePalette` (bits 0)
//! - `Linear`  — `LinearPalette` (blocks bits<=4, biomes bits<=3)
//! - `Hash`    — `HashMapPalette` (blocks bits 5..=8; also used as the
//!               transient palette in `pack`/`unpack` re-encode paths)
//! - `Global`  — `GlobalPalette` (value IS the global id, identity mapping)

use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum PaletteKind {
    SingleEmpty = 0,
    Single = 1,
    Linear = 2,
    Hash = 3,
    Global = 4,
}

#[repr(C)]
#[derive(Clone, Debug)]
pub struct Palette {
    single: u16,
    kind: PaletteKind,
    bits: u8,
    /// Indirect entry table shared by `Linear` and `Hash` so hot reads have
    /// zero branch between indirect modes (empty for `Single`/`Global`).
    values: Vec<u16>,
    /// Boxed to keep `Palette` (and `Section`) small when `Hash` is unused.
    ids: Option<Box<FxHashMap<u16, u32>>>,
}

/// Result of `id_for`: either the palette id, or a resize request carrying
/// the bit count passed to `PaletteResize.onResize` (vanilla `bits + 1` for
/// indirect palettes).
pub enum IdFor {
    Id(u32),
    /// Palette is full; container must resize to this bit count.
    Resize(u8),
}

#[cold]
#[inline(never)]
fn missing_entry(id: u32) -> ! {
    panic!("missing palette entry for id {id}")
}

impl Palette {
    /// `Strategy`-equivalent palette construction for a configuration.
    pub fn single() -> Self {
        Self {
            values: Vec::new(),
            ids: None,
            single: 0,
            bits: 0,
            kind: PaletteKind::SingleEmpty,
        }
    }

    /// Pre-populated palette for `unpack`/`pack` (vanilla
    /// `factory.create(bits, paletteEntries)`).
    pub fn single_with(entries: &[u16]) -> Self {
        debug_assert!(entries.len() <= 1);
        match entries.first().copied() {
            Some(v) => Self {
                values: Vec::new(),
                ids: None,
                single: v,
                bits: 0,
                kind: PaletteKind::Single,
            },
            None => Self::single(),
        }
    }

    pub fn linear_with(bits: u8, entries: &[u16]) -> Self {
        debug_assert!(entries.len() <= 1 << bits);
        Self {
            values: entries.to_vec(),
            ids: None,
            single: 0,
            bits,
            kind: PaletteKind::Linear,
        }
    }

    pub fn hash_with(bits: u8, entries: &[u16]) -> Self {
        debug_assert!(entries.len() <= 1 << bits);
        Self {
            values: entries.to_vec(),
            // Built lazily on the first `id_for` write so read-only / loaded
            // chunks and immutable snapshots pay zero HashMap memory or CPU.
            ids: None,
            single: 0,
            bits,
            kind: PaletteKind::Hash,
        }
    }

    /// Drop transient write-side reverse lookup tables and excess vector
    /// capacity on read-only or snapshot palettes. Subsequent writes rebuild
    /// `ids` lazily on demand.
    pub fn compact(&mut self) {
        self.ids = None;
        self.values.shrink_to_fit();
    }

    pub fn global() -> Self {
        Self {
            values: Vec::new(),
            ids: None,
            single: 0,
            bits: 0,
            kind: PaletteKind::Global,
        }
    }

    #[inline(always)]
    pub fn single_value(&self) -> Option<u16> {
        if self.kind == PaletteKind::Single {
            Some(self.single)
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn is_global(&self) -> bool {
        self.kind == PaletteKind::Global
    }

    /// Indirect palette entries (`Linear` / `Hash`); empty for `Single` / `Global`.
    #[inline(always)]
    pub fn entries(&self) -> &[u16] {
        &self.values
    }

    /// Approximate heap bytes owned by this palette (excluding `size_of::<Self>()`).
    pub fn heap_bytes(&self) -> usize {
        let vec_bytes = self.values.capacity() * std::mem::size_of::<u16>();
        let map_bytes = self
            .ids
            .as_ref()
            .map_or(0, |m| std::mem::size_of::<FxHashMap<u16, u32>>() + m.capacity() * 12);
        vec_bytes + map_bytes
    }

    #[inline(always)]
    pub fn indirect_value(&self, id: u32) -> u16 {
        match self.values.get(id as usize) {
            Some(&v) => v,
            None => missing_entry(id),
        }
    }

    /// `Palette.idFor` with resize passthrough. When the palette cannot take
    /// the value, returns the bit count vanilla hands to
    /// `PaletteResize.onResize`.
    #[inline]
    pub fn id_for(&mut self, value: u16) -> IdFor {
        match self.kind {
            PaletteKind::Single => {
                if self.single == value {
                    IdFor::Id(0)
                } else {
                    IdFor::Resize(1)
                }
            }
            PaletteKind::SingleEmpty => {
                self.single = value;
                self.kind = PaletteKind::Single;
                IdFor::Id(0)
            }
            PaletteKind::Linear => {
                for (i, &v) in self.values.iter().enumerate() {
                    if v == value {
                        return IdFor::Id(i as u32);
                    }
                }
                let index = self.values.len();
                if index < 1 << self.bits {
                    self.values.push(value);
                    IdFor::Id(index as u32)
                } else {
                    IdFor::Resize(self.bits + 1)
                }
            }
            PaletteKind::Hash => {
                let values = &mut self.values;
                let ids = self.ids.get_or_insert_with(|| {
                    let mut map =
                        FxHashMap::with_capacity_and_hasher(values.len(), Default::default());
                    for (i, &v) in values.iter().enumerate() {
                        map.entry(v).or_insert(i as u32);
                    }
                    Box::new(map)
                });
                if let Some(&id) = ids.get(&value) {
                    return IdFor::Id(id);
                }
                let id = values.len() as u32;
                // Vanilla inserts first, then resizes if the id overflows;
                // the container rebuilds from storage anyway so the stray
                // insert is harmless either way.
                values.push(value);
                ids.insert(value, id);
                if id >= 1 << self.bits {
                    IdFor::Resize(self.bits + 1)
                } else {
                    IdFor::Id(id)
                }
            }
            PaletteKind::Global => IdFor::Id(value as u32),
        }
    }

    /// `idFor` with `PaletteResize.noResizeExpected()` — used when copying
    /// into a palette that provably contains (or can hold) every value.
    /// Panics if a resize would be required, like vanilla's dummy resizer.
    #[inline]
    pub fn id_for_existing(&mut self, value: u16) -> u32 {
        match self.id_for(value) {
            IdFor::Id(id) => id,
            IdFor::Resize(_) => panic!("unexpected palette resize for value {value}"),
        }
    }

    /// `Palette.valueFor` — reverse mapping. The miss path is out of line so the
    /// hot read stays a short compare-and-load.
    #[inline(always)]
    pub fn value_for(&self, id: u32) -> u16 {
        match self.kind {
            PaletteKind::Single if id == 0 => self.single,
            PaletteKind::Single | PaletteKind::SingleEmpty => missing_entry(id),
            PaletteKind::Linear | PaletteKind::Hash => self.indirect_value(id),
            PaletteKind::Global => id as u16,
        }
    }

    pub fn len(&self) -> usize {
        match self.kind {
            PaletteKind::Single | PaletteKind::SingleEmpty => 1, // SingleValuePalette.getSize() is always 1
            PaletteKind::Linear | PaletteKind::Hash => self.values.len(),
            PaletteKind::Global => usize::MAX, // registry size; never serialized
        }
    }

    /// `Palette.maybeHas` (Palette) — does any palette entry satisfy
    /// `predicate`? `Global` always answers true (GlobalPalette).
    /// Lets the light engine skip emitter scans of whole sections
    /// (`ChunkAccess.findBlockLightSources` → `findBlocks` → `maybeHas`,
    /// ChunkAccess).
    #[inline]
    pub fn maybe_has(&self, mut predicate: impl FnMut(u16) -> bool) -> bool {
        match self.kind {
            PaletteKind::Single => predicate(self.single),
            PaletteKind::SingleEmpty => false,
            PaletteKind::Linear | PaletteKind::Hash => {
                self.values.iter().copied().any(predicate)
            }
            PaletteKind::Global => true,
        }
    }

    /// Serialized form on the network (`Palette.write`):
    /// `Single`/`Global` write a lone VarInt / nothing; `Linear`/`Hash` write
    /// VarInt size + VarInt per entry. `encode_id` maps stored values to
    /// network ids (identity for both blocks and biome indexes).
    pub fn write(&self, out: &mut Vec<u8>, mut encode_id: impl FnMut(u16, &mut Vec<u8>)) {
        match self.kind {
            PaletteKind::Single => encode_id(self.single, out),
            PaletteKind::SingleEmpty => panic!("write of uninitialized single palette"),
            PaletteKind::Global => {}
            PaletteKind::Linear | PaletteKind::Hash => {
                crate::codec::write_varint(out, self.values.len() as i32);
                for &v in &self.values {
                    encode_id(v, out);
                }
            }
        }
    }

    /// `Palette.getSerializedSize`.
    pub fn serialized_size(&self, mut id_len: impl FnMut(u16) -> usize) -> usize {
        match self.kind {
            PaletteKind::Single => id_len(self.single),
            PaletteKind::SingleEmpty => panic!("size of uninitialized single palette"),
            PaletteKind::Global => 0,
            PaletteKind::Linear | PaletteKind::Hash => {
                crate::codec::varint_len(self.values.len() as i32)
                    + self.values.iter().map(|&v| id_len(v)).sum::<usize>()
            }
        }
    }
}
