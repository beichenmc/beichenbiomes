//! Synchronized registries — the registries sent to the client in the
//! configuration phase (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`), in the
//! exact order and entry order vanilla sends them.
//!
//! Entry order was produced by actually running the vanilla datapack load
//! (`RegistryDataLoader.load` over the vanilla pack) inside `tools/extractor`;
//! per `ResourceManagerRegistryLoadTask` elements are registered sorted
//! by their `Identifier` (path, then namespace).
//!
//! `data` payloads are SNBT strings of the NBT the server would put in
//! `ClientboundRegistryDataPacket` entries (network codec output); when the
//! client knows the `minecraft:core` pack, vanilla sends `Optional.empty` data
//! for these entries — the ids/names still must match.

/// `(registry key, entry names in vanilla network order)` for every
/// synchronized registry, in `SYNCHRONIZED_REGISTRIES` order. `LazyLock` —
/// derefs to `[(&str, &[&str])]`, so `REGISTRIES.iter()` keeps working.
pub use crate::blob::SYNCED_REGISTRIES as REGISTRIES;

/// A synchronized registry's full network payload.
#[derive(Clone, Copy, Debug)]
pub struct SyncedRegistry {
    /// Registry key, e.g. "minecraft:worldgen/biome".
    pub name: &'static str,
    /// Entry names in the exact order sent on the wire.
    pub entries: &'static [&'static str],
    /// Per-entry element data (parallel to `entries`): SNBT of the encoded
    /// element as sent in `ClientboundRegistryDataPacket`, or `""` for entries
    /// whose data vanilla omits (known-pack negotiation; rare in practice).
    pub data: &'static [&'static str],
}

/// All synchronized registries in send order. `LazyLock` — derefs to
/// `[SyncedRegistry]`, so `ALL.iter()` keeps working.
pub use crate::blob::SYNCED_ALL as ALL;

use crate::blob::SYNCED_BY_NAME as BY_NAME;

/// Index of an entry inside a synchronized registry's entry list
/// (e.g. `biome_id("minecraft:plains")` — the biome id used in chunk palettes).
#[inline]
pub fn entry_id(registry: &str, entry: &str) -> Option<u16> {
    ENTRY_INDEX.get(registry)?.get(entry).copied()
}

/// Registry key → (entry name → entry id), built once from `BY_NAME`.
static ENTRY_INDEX: std::sync::LazyLock<rustc_hash::FxHashMap<&'static str, rustc_hash::FxHashMap<&'static str, u16>>> =
    std::sync::LazyLock::new(|| {
        BY_NAME
            .iter()
            .map(|reg| (reg.name, reg.entries_by_name.iter().copied().collect()))
            .collect()
    });

/// `biome_id` convenience: index in the `minecraft:worldgen/biome` entry list.
#[inline]
pub fn biome_id(name: &str) -> Option<u16> {
    entry_id("minecraft:worldgen/biome", name)
}

/// Internal lookup row for `entry_id` (sorted by registry name, then entry name).
#[derive(Clone)]
pub(crate) struct SyncedLookup {
    pub name: &'static str,
    pub entries_by_name: &'static [(&'static str, u16)],
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The binary search `entry_id` that `ENTRY_INDEX` replaced (oracle).
    fn entry_id_by_search(registry: &str, entry: &str) -> Option<u16> {
        let all: &[SyncedLookup] = &BY_NAME;
        let reg = all.binary_search_by(|r| r.name.cmp(registry)).ok().map(|i| &all[i])?;
        reg.entries_by_name
            .binary_search_by(|(n, _)| n.cmp(&entry))
            .ok()
            .map(|i| reg.entries_by_name[i].1)
    }

    #[test]
    fn index_agrees_with_binary_search() {
        for reg in BY_NAME.iter() {
            assert!(reg.entries_by_name.windows(2).all(|w| w[0].0 < w[1].0), "{} entries not strictly sorted", reg.name);
            for &(name, id) in reg.entries_by_name {
                assert_eq!(entry_id(reg.name, name), Some(id), "{} {name}", reg.name);
                assert_eq!(entry_id(reg.name, name), entry_id_by_search(reg.name, name), "{} {name}", reg.name);
            }
            for q in ["", "no_such_entry", "minecraft:no_such_entry"] {
                assert_eq!(entry_id(reg.name, q), entry_id_by_search(reg.name, q), "{} {q}", reg.name);
            }
        }
        assert_eq!(entry_id("minecraft:no_such_registry", "minecraft:plains"), None);
    }
}
