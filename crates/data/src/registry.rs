//! Protocol ids for every registry in vanilla `reports/registries.json`
//! (copied to `assets/registries.json`).

/// All registries sorted by registry name. `ALL` is a `LazyLock`
/// (blob-decoded) — it derefs to `[RegistryTable]`, so `ALL.iter()`/`ALL[i]`/
/// `ALL.binary_search_by(..)` keep working.
pub use crate::blob::REGISTRIES as ALL;

/// `protocol_id("minecraft:item", "minecraft:stone")` etc.
/// Registry and entry names are the full namespaced strings. Two hash probes
/// into `PROTOCOL_INDEX` (the sorted binary search it replaced is the oracle in
/// the tests).
#[inline]
pub fn protocol_id(registry: &str, entry: &str) -> Option<i32> {
    PROTOCOL_INDEX.get(registry)?.get(entry).copied()
}

/// Call `f` with `"minecraft:{name}"` built in a stack buffer, so a lookup keyed by the namespaced form does not
/// allocate per call (the `format!("minecraft:{name}")` it replaces was a heap allocation on every item
/// component read). A name too long for the buffer falls back to the heap.
#[inline]
pub fn with_minecraft_prefix<R>(name: &str, f: impl FnOnce(&str) -> R) -> R {
    const PREFIX: &str = "minecraft:";
    let mut buf = [0u8; 96];
    let total = PREFIX.len() + name.len();
    if total <= buf.len() {
        buf[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
        buf[PREFIX.len()..total].copy_from_slice(name.as_bytes());
        if let Ok(full) = std::str::from_utf8(&buf[..total]) {
            return f(full);
        }
    }
    f(&format!("{PREFIX}{name}"))
}

/// Registry key → (entry name → protocol id), built once from `ALL`.
static PROTOCOL_INDEX: std::sync::LazyLock<rustc_hash::FxHashMap<&'static str, rustc_hash::FxHashMap<&'static str, i32>>> =
    std::sync::LazyLock::new(|| {
        ALL.iter()
            .map(|reg| (reg.name, reg.entries_by_name.iter().copied().collect()))
            .collect()
    });

/// `entry_name("minecraft:item", 1)` — reverse lookup by protocol id.
/// Registry entry ids are dense 0..n (asserted in build.rs).
#[inline]
pub fn entry_name(registry: &str, id: i32) -> Option<&'static str> {
    registry_table(registry)?.entry_name(id)
}

/// The table of one registry by key: one binary search over `ALL`. Hot
/// callers resolve it once (a `LazyLock`) and then use
/// [`RegistryTable::entry_name`], which does no string compares.
pub fn registry_table(registry: &str) -> Option<&'static RegistryTable> {
    let all: &[RegistryTable] = &ALL;
    all.binary_search_by(|r| r.name.cmp(registry)).ok().map(|i| &all[i])
}

impl RegistryTable {
    /// `entry_name` for an already-resolved registry.
    #[inline]
    pub fn entry_name(&self, id: i32) -> Option<&'static str> {
        if id < 0 {
            return None;
        }
        self.entries_by_id.get(id as usize).copied()
    }
}

/// One registry's tables.
#[derive(Clone, Copy, Debug)]
pub struct RegistryTable {
    /// Registry key, e.g. "minecraft:worldgen/biome".
    pub name: &'static str,
    /// Entry names indexed by protocol id (dense).
    pub entries_by_id: &'static [&'static str],
    /// `(name, protocol_id)` sorted by name for binary search.
    pub entries_by_name: &'static [(&'static str, i32)],
    /// Default entry name for defaulted registries (e.g. block → "minecraft:air").
    pub default: Option<&'static str>,
}


#[cfg(test)]
mod tests {
    use super::*;

    /// The binary search `protocol_id` that `PROTOCOL_INDEX` replaced (oracle).
    fn protocol_id_by_search(registry: &str, entry: &str) -> Option<i32> {
        let all: &[RegistryTable] = &ALL;
        let reg = all.binary_search_by(|r| r.name.cmp(registry)).ok().map(|i| &all[i])?;
        reg.entries_by_name
            .binary_search_by(|(n, _)| n.cmp(&entry))
            .ok()
            .map(|i| reg.entries_by_name[i].1)
    }

    #[test]
    fn index_agrees_with_binary_search() {
        for reg in ALL.iter() {
            assert!(reg.entries_by_name.windows(2).all(|w| w[0].0 < w[1].0), "{} entries not strictly sorted", reg.name);
            for &(name, id) in reg.entries_by_name {
                assert_eq!(protocol_id(reg.name, name), Some(id), "{} {name}", reg.name);
                assert_eq!(protocol_id(reg.name, name), protocol_id_by_search(reg.name, name), "{} {name}", reg.name);
            }
            for q in ["", "no_such_entry", "minecraft:no_such_entry"] {
                assert_eq!(protocol_id(reg.name, q), protocol_id_by_search(reg.name, q), "{} {q}", reg.name);
            }
        }
        assert_eq!(protocol_id("minecraft:no_such_registry", "minecraft:stone"), None);
    }
}
