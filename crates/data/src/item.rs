//! Item registry table.

use std::fmt;

use crate::blob;

/// An item (registry id). Vanilla `Item`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Item(pub u16);

/// Generated item row.
#[derive(Clone, Copy)]
pub struct ItemRecord {
    /// Item registry id.
    pub id: u16,
    /// Registry name, e.g. "minecraft:diamond_sword".
    pub name: &'static str,
    /// `Item.getDefaultMaxStackSize()` (from the `max_stack_size` component; 1..=99).
    pub max_stack_size: u16,
}

impl ItemRecord {
    /// Default components encoded as an SNBT string of a `DataComponentPatch`
    /// (identical encoding to vanilla's `RegistryComponentsReport`, emitted via
    /// `DataComponentPatch.CODEC.encodeStart(NbtOps)`). `None` = empty patch.
    /// Parse with `mc_nbt::snbt::parse`. Decoded from its own blob section on first use,
    /// so a guest that only looks items up by name never links it.
    #[inline]
    pub fn components_snbt(&self) -> Option<&'static str> {
        blob::store().item_components[self.id as usize]
    }
}

// `Debug` prints the same field list as the derived impl did when the components were
// a row field: `tests/blob_equivalence.rs` hashes this text against a golden.
impl fmt::Debug for ItemRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ItemRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("max_stack_size", &self.max_stack_size)
            .field("components_snbt", &self.components_snbt())
            .finish()
    }
}

impl Item {
    /// `minecraft:air` item id.
    pub const AIR: Item = Item(0);

    /// Total number of registered items.
    #[inline]
    pub fn count() -> usize {
        blob::store().item_count
    }

    #[inline]
    pub fn record(self) -> &'static ItemRecord {
        &blob::store().item_tables.items[self.0 as usize]
    }

    /// Registry name.
    #[inline]
    pub fn name(self) -> &'static str {
        self.record().name
    }

    /// Look up by registry name.
    #[inline]
    pub fn from_name(name: &str) -> Option<Item> {
        let by_name = blob::store().item_tables.by_name;
        // `ResourceLocation` codec default: a bare path is `minecraft:<path>`.
        let normalized;
        let key = if name.contains(':') {
            name
        } else {
            normalized = format!("minecraft:{name}");
            normalized.as_str()
        };
        by_name
            .binary_search_by(|(n, _)| (*n).cmp(key))
            .ok()
            .map(|i| Item(by_name[i].1))
    }

    /// `Item.getDefaultMaxStackSize()`.
    #[inline]
    pub fn max_stack_size(self) -> u16 {
        self.record().max_stack_size
    }

    /// Default components as SNBT of a `DataComponentPatch` (see `ItemRecord::components_snbt`).
    #[inline]
    pub fn components_snbt(self) -> Option<&'static str> {
        self.record().components_snbt()
    }
}
