//! Tag tables for the Update Tags packet (`ClientboundUpdateTagsPacket`) and
//! gameplay tag membership checks (`state.is(tag)`).
//!
//! Source: vanilla `TagLoader` load of the vanilla pack inside `tools/extractor`
//! over exactly the registries `TagNetworkSerialization.serializeTagsToNetwork`
//! covers (static + synchronized registries with non-empty tags).
//!
//! Two forms per tag:
//! - network order (`all()`/`get()`): element order as bound by TagLoader —
//!   what vanilla puts on the wire.
//! - sorted (`*_sorted`/`*_contains`): for binary-search membership checks.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use crate::blob::TAGS_SORTED as SORTED;
use crate::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};

/// All registries that have tags, in extraction order. `LazyLock` — derefs to
/// `[TagRegistry]`, so `ALL.iter()` keeps working.
pub use crate::blob::TAGS_ALL as ALL;

/// One registry's tags for the Update Tags packet.
#[derive(Clone, Copy, Debug)]
pub struct TagRegistry {
    /// Registry key, e.g. "minecraft:block".
    pub name: &'static str,
    /// `(tag name, element ids in vanilla tag order)`.
    pub tags: &'static [(&'static str, &'static [i32])],
}

/// All tags of a registry (`name` = registry key). Network order.
#[inline]
pub fn registry(registry_name: &str) -> Option<&'static [(&'static str, &'static [i32])]> {
    let all: &[TagRegistry] = &ALL;
    all.binary_search_by(|r| r.name.cmp(registry_name))
        .ok()
        .map(|i| all[i].tags)
}

/// Registries accepting pack tags. An unmodified release has no effect tags,
/// so the extractor can omit this registry entirely. Keep one shared list for
/// pack loading and UpdateTags, without adding an empty record to the wire.
pub fn pack_registries() -> impl Iterator<Item = TagRegistry> {
    let effects = "minecraft:mob_effect";
    ALL.iter().copied().chain(
        registry(effects).is_none().then_some(TagRegistry { name: effects, tags: &[] })
    )
}

/// Names offered to command senders, including custom tags and excluding
/// filtered entries. The overlay has the same lifetime as `get`'s slices.
pub fn tag_names(registry_name: &str) -> Vec<&'static str> {
    if has_overlay()
        && let Some(tags) = active_overlay_ref().and_then(|overlay| overlay.registry_tags(registry_name))
    {
        return tags.iter().map(|(name, _)| name.as_str()).collect();
    }
    registry(registry_name).unwrap_or_default().iter().map(|(name, _)| *name).collect()
}

/// True iff a datapack tag overlay is currently active.
#[inline]
pub fn has_overlay() -> bool {
    HAS_TAG_OVERLAY.load(Ordering::Relaxed)
}

/// Ids in `registry_name/tag_name`, in vanilla/overlaid tag order (for Update Tags).
/// Accepts names with or without the "minecraft:" prefix.
#[inline]
pub fn get(registry_name: &str, tag_name: &str) -> Option<&'static [i32]> {
    if HAS_TAG_OVERLAY.load(Ordering::Relaxed)
        && let Some(ov) = active_overlay_ref()
        && let Some(reg) = ov.registries.get(registry_name)
    {
        return reg.get_wire(tag_name);
    }
    let tags = registry(registry_name)?;
    tags.iter().find(|(n, _)| tag_eq(n, tag_name)).map(|(_, ids)| *ids)
}

#[inline]
fn tag_eq(stored: &str, query: &str) -> bool {
    stored == query
        || (!query.contains(':') && stored.strip_prefix("minecraft:") == Some(query))
}

/// Sorted element ids for membership tests: `tags::sorted("minecraft:block", "mineable/axe")`.
/// Bare tag names are treated as "minecraft:<name>". Allocation-free.
///
/// One hash probe into `TAG_INDEX` (the binary-search form it replaced compared
/// dozens of strings per call; `sorted_by_search` in the tests is that oracle).
#[inline]
pub fn sorted(registry_name: &str, tag_name: &str) -> Option<&'static [u16]> {
    if HAS_TAG_OVERLAY.load(Ordering::Relaxed)
        && let Some(ov) = active_overlay_ref()
        && let Some(reg) = ov.registries.get(registry_name)
    {
        return reg.get_sorted(tag_name);
    }
    let reg = TAG_INDEX.registries.get(registry_name)?;
    if tag_name.contains(':') {
        reg.full.get(tag_name).copied()
    } else {
        reg.bare.get(tag_name).copied()
    }
}

/// `element_id ∈ registry_name/tag_name`.
#[inline]
pub fn contains(registry_name: &str, tag_name: &str, element_id: u16) -> bool {
    sorted(registry_name, tag_name).is_some_and(|ids| ids.binary_search(&element_id).is_ok())
}

/// Block-tag membership by block id (`state.is(tag)` is a block-level check).
/// One hash probe plus one bit read; hot loops hoist the probe with
/// [`block_bitset`].
#[inline]
pub fn block_contains(tag_name: &str, block_id: u16) -> bool {
    block_bitset(tag_name).is_some_and(|bits| bitset_contains(bits, block_id))
}

/// Dense bitsets of the `minecraft:block` tags, indexed by block id — built
/// once on first use (the tables are static extraction data; the registry
/// never mutates). A membership test against one of these is a single bit
/// read instead of the sorted table's binary search.
/// The bitsets live in `table` once each; `full` and `bare` are only indexes
/// into it (a bare key aliases the same `minecraft:`-namespaced tag's row, so
/// storing the rows under both key forms duplicated every bitset).
struct BlockBitsets {
    table: Vec<Box<[u64]>>,
    full: FxHashMap<&'static str, u32>,
    bare: FxHashMap<&'static str, u32>,
}

static BLOCK_BITSETS: LazyLock<BlockBitsets> = LazyLock::new(|| {
    let words = crate::block::Block::count().div_ceil(64);
    let mut idx = BlockBitsets { table: Vec::new(), full: FxHashMap::default(), bare: FxHashMap::default() };
    let Some(reg) = SORTED.iter().find(|r| r.name == "minecraft:block") else {
        return idx;
    };
    for &(name, ids) in reg.tags {
        let mut bits = vec![0u64; words].into_boxed_slice();
        for &id in ids {
            let id = id as usize;
            bits[id / 64] |= 1u64 << (id % 64);
        }
        let row = idx.table.len() as u32;
        idx.table.push(bits);
        if let Some(path) = name.strip_prefix("minecraft:") {
            idx.bare.entry(path).or_insert(row);
        }
        idx.full.entry(name).or_insert(row);
    }
    idx
});

/// The dense block-id bitset of a `minecraft:block` tag (`tag_name` like
/// "minecraft:leaves" or "leaves"), for hot loops that hoist the lookup:
/// [`bitset_contains`]`(bits, id)` iff block `id` is in the tag. The slice is
/// shared out of the static index (or active datapack tag overlay) and never mutated.
#[inline]
pub fn block_bitset(tag_name: &str) -> Option<&'static [u64]> {
    if HAS_TAG_OVERLAY.load(Ordering::Relaxed)
        && let Some(ov) = active_overlay_ref()
        && let Some(bitsets) = &ov.block_bitsets
    {
        return bitsets.get(tag_name);
    }
    let row = if tag_name.contains(':') {
        BLOCK_BITSETS.full.get(tag_name)
    } else {
        BLOCK_BITSETS.bare.get(tag_name)
    }?;
    // `BLOCK_BITSETS` is a static `LazyLock` whose table never mutates after
    // initialization, so the row slice outlives the probe as `'static`.
    Some(&BLOCK_BITSETS.table[*row as usize][..])
}

/// `bitset` membership test for a block id ([`block_bitset`] rows).
#[inline]
pub fn bitset_contains(bitset: &[u64], id: u16) -> bool {
    bitset.get(id as usize / 64).is_some_and(|word| word & (1u64 << (id % 64)) != 0)
}

/// Item-tag membership by item id.
#[inline]
pub fn item_contains(tag_name: &str, item_id: u16) -> bool {
    contains("minecraft:item", tag_name, item_id)
}

/// Internal sorted-lookup row for `sorted()`.
#[derive(Clone)]
pub(crate) struct SortedTagRegistry {
    pub name: &'static str,
    /// `(tag name, sorted element ids)`.
    pub tags: &'static [(&'static str, &'static [u16])],
}

/// `sorted()`'s lookup tables, built once from `SORTED`: per registry, full
/// tag names and the `minecraft:`-namespace tags keyed by path.
struct TagIndex {
    registries: FxHashMap<&'static str, RegistryTags>,
}

#[derive(Default)]
struct RegistryTags {
    full: FxHashMap<&'static str, &'static [u16]>,
    bare: FxHashMap<&'static str, &'static [u16]>,
}

static TAG_INDEX: LazyLock<TagIndex> = LazyLock::new(|| {
    let mut registries = FxHashMap::default();
    for reg in SORTED.iter() {
        let mut idx = RegistryTags::default();
        for &(name, ids) in reg.tags {
            idx.full.entry(name).or_insert(ids);
            if let Some(path) = name.strip_prefix("minecraft:") {
                idx.bare.entry(path).or_insert(ids);
            }
        }
        registries.insert(reg.name, idx);
    }
    TagIndex { registries }
});

// ---------------------------------------------------------------------------
// Runtime datapack tag overlay (non-biome registries: block, item, entity_type,
// fluid, game_event, enchantment, damage_type, timeline, dialog, …)
// ---------------------------------------------------------------------------

struct OverlayRegistry {
    wire_order: Vec<(String, &'static [i32])>,
    wire_full: FxHashMap<String, &'static [i32]>,
    wire_bare: FxHashMap<String, &'static [i32]>,
    sorted_full: FxHashMap<String, &'static [u16]>,
    sorted_bare: FxHashMap<String, &'static [u16]>,
}

impl OverlayRegistry {
    #[inline]
    fn get_wire(&self, tag_name: &str) -> Option<&'static [i32]> {
        if tag_name.contains(':') {
            self.wire_full.get(tag_name).copied()
        } else {
            self.wire_bare.get(tag_name).copied()
        }
    }

    #[inline]
    fn get_sorted(&self, tag_name: &str) -> Option<&'static [u16]> {
        if tag_name.contains(':') {
            self.sorted_full.get(tag_name).copied()
        } else {
            self.sorted_bare.get(tag_name).copied()
        }
    }
}

struct OverlayBlockBitsets {
    full: FxHashMap<String, &'static [u64]>,
    bare: FxHashMap<String, &'static [u64]>,
}

impl OverlayBlockBitsets {
    #[inline]
    fn get(&self, tag_name: &str) -> Option<&'static [u64]> {
        if tag_name.contains(':') {
            self.full.get(tag_name).copied()
        } else {
            self.bare.get(tag_name).copied()
        }
    }
}

/// Merged runtime datapack tags for all non-biome registries (loaded on boot
/// and `/reload`). Only registries modified by packs or `filter.block` appear
/// in `registries`; unmodified registries continue using the zero-copy static
/// tables verbatim.
pub struct TagOverlay {
    registries: FxHashMap<&'static str, OverlayRegistry>,
    block_bitsets: Option<OverlayBlockBitsets>,
}

static HAS_TAG_OVERLAY: AtomicBool = AtomicBool::new(false);
static ACTIVE_TAG_OVERLAY: RwLock<Option<&'static TagOverlay>> = RwLock::new(None);

#[inline]
fn active_overlay_ref() -> Option<&'static TagOverlay> {
    *ACTIVE_TAG_OVERLAY.read().unwrap_or_else(|e| e.into_inner())
}

/// Install (or clear) the process-wide runtime tag overlay used by `tags::*`
/// membership queries. Passing `None` restores the pure lock-free static path.
pub fn install_overlay(overlay: Option<Arc<TagOverlay>>) {
    let mut guard = ACTIVE_TAG_OVERLAY.write().unwrap_or_else(|e| e.into_inner());
    match overlay {
        Some(ov) => {
            // Retain a `'static` reference for lock-free slice returns in hot paths;
            // overlays are only replaced on rare `/reload` invocations.
            let leaked: &'static TagOverlay = match Arc::try_unwrap(ov) {
                Ok(owned) => Box::leak(Box::new(owned)),
                Err(shared) => {
                    // Keep the `Arc` alive forever via leak and return its inner ref.
                    let leaked_arc: &'static Arc<TagOverlay> = Box::leak(Box::new(shared));
                    leaked_arc.as_ref()
                }
            };
            *guard = Some(leaked);
            HAS_TAG_OVERLAY.store(true, Ordering::Release);
        }
        None => {
            *guard = None;
            HAS_TAG_OVERLAY.store(false, Ordering::Release);
        }
    }
}

impl TagOverlay {
    /// Merged wire-order tags for `registry_name` if overridden by datapacks.
    pub fn registry_tags(&self, registry_name: &str) -> Option<&[(String, &'static [i32])]> {
        self.registries
            .get(registry_name)
            .map(|r| r.wire_order.as_slice())
    }

    /// Number of registries modified by this overlay.
    pub fn registry_count(&self) -> usize {
        self.registries.len()
    }

    /// Collect and merge non-biome datapack tags (`data/<ns>/tags/<reg>/**/*.json`)
    /// from `stack` over the static vanilla tables, respecting `filter.block`,
    /// `"replace": true`, `#ns:tag` references, and optional entries.
    ///
    /// Returns `None` if no non-biome tag registry was modified by any pack.
    pub fn load_from_stack(
        stack: &PackStack,
        extra_enchantment_ids: Option<&[String]>,
    ) -> Option<Self> {
        if stack.is_empty() {
            return None;
        }
        let mut registries: FxHashMap<&'static str, OverlayRegistry> = FxHashMap::default();
        let mut block_bitsets: Option<OverlayBlockBitsets> = None;

        for static_reg in pack_registries() {
            let reg_name = static_reg.name;
            // `minecraft:worldgen/biome` tags are merged by `RegistrySet` in the
            // overlaid biome id space.
            if reg_name == "minecraft:worldgen/biome" {
                continue;
            }
            let Some(tag_subpath) = reg_name.strip_prefix("minecraft:") else {
                continue;
            };
            let layer = format!("tags/{tag_subpath}");
            let layered = stack.collect_layered_lenient(&layer, "json", MAX_ENTRY_BYTES);

            // Check whether any vanilla tag in this registry is blocked by `filter.block`.
            let any_filtered = static_reg
                .tags
                .iter()
                .any(|(tag, _)| stack.is_vanilla_filtered(&layer, tag, "json"));
            if layered.is_empty() && !any_filtered {
                continue;
            }

            // Build forward (name -> id) and reverse (id -> name) resolvers for this registry.
            let (id_to_name, name_to_id) = build_registry_lookup(reg_name, extra_enchantment_ids);

            // Seed from vanilla tags (skipping filtered ones).
            let mut raw: FxHashMap<String, Vec<String>> = FxHashMap::default();
            let mut tag_order: Vec<String> = Vec::with_capacity(static_reg.tags.len() + layered.len());
            for &(tag, ids) in static_reg.tags {
                if stack.is_vanilla_filtered(&layer, tag, "json") {
                    continue;
                }
                let mut elems = Vec::with_capacity(ids.len());
                for &id in ids {
                    if let Some(name) = id_to_name.get(&id) {
                        elems.push(name.clone());
                    }
                }
                tag_order.push(tag.to_string());
                raw.insert(tag.to_string(), elems);
            }

            // Apply pack tag documents in sorted key order, pack priority order.
            let mut pack_keys: Vec<String> = layered.keys().cloned().collect();
            pack_keys.sort();
            for tag_key in pack_keys {
                let Some(docs) = layered.get(&tag_key) else {
                    continue;
                };
                for bytes in docs {
                    let Ok(text) = utf8_strip_bom(bytes.clone()) else {
                        tracing::error!("tag {layer}/{tag_key}: invalid UTF-8");
                        continue;
                    };
                    let Ok(v) = serde_json::from_str::<Value>(&text) else {
                        tracing::error!("tag {layer}/{tag_key}: invalid JSON");
                        continue;
                    };
                    let replace = v["replace"].as_bool().unwrap_or(false);
                    let mut parsed_ids: Vec<String> = Vec::new();
                    if let Some(arr) = v["values"].as_array() {
                        for item in arr {
                            let s = match item {
                                Value::String(s) => s.clone(),
                                Value::Object(map) => match map.get("id").and_then(Value::as_str) {
                                    Some(id) => id.to_string(),
                                    None => continue,
                                },
                                _ => continue,
                            };
                            parsed_ids.push(s);
                        }
                    }
                    match raw.entry(tag_key.clone()) {
                        std::collections::hash_map::Entry::Occupied(mut slot) => {
                            if replace {
                                *slot.get_mut() = parsed_ids;
                            } else {
                                slot.get_mut().extend(parsed_ids);
                            }
                        }
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            tag_order.push(tag_key.clone());
                            slot.insert(parsed_ids);
                        }
                    }
                }
            }

            // Expand `#ns:tag` references in FIFO order and bind element names -> protocol ids.
            let mut wire_order: Vec<(String, &'static [i32])> = Vec::with_capacity(tag_order.len());
            let mut wire_full: FxHashMap<String, &'static [i32]> = FxHashMap::default();
            let mut wire_bare: FxHashMap<String, &'static [i32]> = FxHashMap::default();
            let mut sorted_full: FxHashMap<String, &'static [u16]> = FxHashMap::default();
            let mut sorted_bare: FxHashMap<String, &'static [u16]> = FxHashMap::default();
            let mut blk_full: FxHashMap<String, &'static [u64]> = FxHashMap::default();
            let mut blk_bare: FxHashMap<String, &'static [u64]> = FxHashMap::default();
            let block_words = if reg_name == "minecraft:block" {
                crate::block::Block::count().div_ceil(64)
            } else {
                0
            };

            let mut seen_tag_order: FxHashSet<String> = FxHashSet::default();
            for tag_key in tag_order {
                if !seen_tag_order.insert(tag_key.clone()) {
                    continue;
                }
                let Some(entries) = raw.get(&tag_key) else {
                    continue;
                };
                let mut wire_ids: Vec<i32> = Vec::new();
                let mut seen_ids: FxHashSet<i32> = FxHashSet::default();
                let mut queue: VecDeque<String> = entries.iter().cloned().collect();
                let mut visited_tokens: FxHashSet<String> = FxHashSet::default();
                while let Some(tok) = queue.pop_front() {
                    if !visited_tokens.insert(tok.clone()) {
                        continue;
                    }
                    if let Some(ref_raw) = tok.strip_prefix('#') {
                        let ref_full = normalize_id(ref_raw);
                        if let Some(nested) = raw.get(&ref_full) {
                            for item in nested {
                                queue.push_back(item.clone());
                            }
                        }
                        continue;
                    }
                    let elem_full = normalize_id(&tok);
                    if let Some(&id) = name_to_id.get(&elem_full)
                        && seen_ids.insert(id)
                    {
                        wire_ids.push(id);
                    }
                }
                let wire_slice: &'static [i32] = Box::leak(wire_ids.clone().into_boxed_slice());
                let mut u16_ids: Vec<u16> = wire_ids
                    .iter()
                    .filter_map(|&i| u16::try_from(i).ok())
                    .collect();
                u16_ids.sort_unstable();
                let sorted_slice: &'static [u16] = Box::leak(u16_ids.clone().into_boxed_slice());

                wire_order.push((tag_key.clone(), wire_slice));
                wire_full.insert(tag_key.clone(), wire_slice);
                sorted_full.insert(tag_key.clone(), sorted_slice);
                if let Some(bare) = tag_key.strip_prefix("minecraft:") {
                    wire_bare.insert(bare.to_string(), wire_slice);
                    sorted_bare.insert(bare.to_string(), sorted_slice);
                }

                if block_words > 0 {
                    let mut bits = vec![0u64; block_words].into_boxed_slice();
                    for &id in &u16_ids {
                        let idx = id as usize;
                        if idx / 64 < bits.len() {
                            bits[idx / 64] |= 1u64 << (idx % 64);
                        }
                    }
                    let bit_slice: &'static [u64] = Box::leak(bits);
                    blk_full.insert(tag_key.clone(), bit_slice);
                    if let Some(bare) = tag_key.strip_prefix("minecraft:") {
                        blk_bare.insert(bare.to_string(), bit_slice);
                    }
                }
            }

            if reg_name == "minecraft:block" {
                block_bitsets = Some(OverlayBlockBitsets {
                    full: blk_full,
                    bare: blk_bare,
                });
            }
            registries.insert(
                reg_name,
                OverlayRegistry {
                    wire_order,
                    wire_full,
                    wire_bare,
                    sorted_full,
                    sorted_bare,
                },
            );
        }

        if registries.is_empty() {
            None
        } else {
            Some(Self {
                registries,
                block_bitsets,
            })
        }
    }
}

fn normalize_id(raw: &str) -> String {
    if raw.contains(':') {
        raw.to_string()
    } else {
        format!("minecraft:{raw}")
    }
}

fn build_registry_lookup(
    reg_name: &str,
    extra_enchantment_ids: Option<&[String]>,
) -> (FxHashMap<i32, String>, FxHashMap<String, i32>) {
    let mut id_to_name = FxHashMap::default();
    let mut name_to_id = FxHashMap::default();

    if reg_name == "minecraft:enchantment"
        && let Some(ids) = extra_enchantment_ids
    {
        for (i, name) in ids.iter().enumerate() {
            id_to_name.insert(i as i32, name.clone());
            name_to_id.insert(name.clone(), i as i32);
        }
        return (id_to_name, name_to_id);
    }

    if let Some(tbl) = crate::registry::registry_table(reg_name) {
        for (i, &name) in tbl.entries_by_id.iter().enumerate() {
            id_to_name.insert(i as i32, name.to_string());
            name_to_id.insert(name.to_string(), i as i32);
        }
        return (id_to_name, name_to_id);
    }

    if let Some(synced) = crate::synced::ALL.iter().find(|r| r.name == reg_name) {
        for (i, &name) in synced.entries.iter().enumerate() {
            id_to_name.insert(i as i32, name.to_string());
            name_to_id.insert(name.to_string(), i as i32);
        }
    }

    (id_to_name, name_to_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The binary-search `sorted` that `TAG_INDEX` replaced; the oracle for
    /// the equivalence test below.
    fn sorted_by_search(registry_name: &str, tag_name: &str) -> Option<&'static [u16]> {
        let all: &[SortedTagRegistry] = &SORTED;
        let reg = all
            .binary_search_by(|r| r.name.cmp(registry_name))
            .ok()
            .map(|i| &all[i])?;
        if tag_name.contains(':') {
            return reg
                .tags
                .binary_search_by(|(n, _)| n.cmp(&tag_name))
                .ok()
                .map(|i| reg.tags[i].1);
        }
        let lo = reg.tags.partition_point(|(n, _)| *n < "minecraft:");
        let hi = lo + reg.tags[lo..].partition_point(|(n, _)| n.starts_with("minecraft:"));
        reg.tags[lo..hi]
            .binary_search_by(|(n, _)| n["minecraft:".len()..].cmp(tag_name))
            .ok()
            .map(|i| reg.tags[lo + i].1)
    }

    #[test]
    fn index_agrees_with_binary_search_for_every_tag() {
        let mut probes: Vec<String> = ["", "minecraft:", "no_such_tag", "minecraft:no_such", "x:y", "#minecraft:walls"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for reg in SORTED.iter() {
            // Tag names are unique and sorted: the binary-search oracle relies on it.
            assert!(reg.tags.windows(2).all(|w| w[0].0 < w[1].0), "{} tags not strictly sorted", reg.name);
            for &(name, ids) in reg.tags {
                assert_eq!(sorted(reg.name, name), Some(ids), "{} {name}", reg.name);
                assert_eq!(sorted(reg.name, name), sorted_by_search(reg.name, name), "{} {name}", reg.name);
                if let Some(path) = name.strip_prefix("minecraft:") {
                    assert_eq!(sorted(reg.name, path), sorted_by_search(reg.name, path), "{} {path}", reg.name);
                    probes.push(path.to_string());
                }
                probes.push(name.to_string());
            }
            for q in &probes {
                assert_eq!(sorted(reg.name, q), sorted_by_search(reg.name, q), "{} {q}", reg.name);
            }
        }
        assert_eq!(
            sorted("minecraft:no_such_registry", "walls"),
            sorted_by_search("minecraft:no_such_registry", "walls")
        );
    }
    /// The dense bitset answers exactly what the sorted-table binary search
    /// answers, for every block id and every block tag (plus unknown probes).
    #[test]
    fn block_bitset_agrees_with_sorted_membership() {
        let reg = SORTED.iter().find(|r| r.name == "minecraft:block").expect("block tags");
        let count = crate::block::Block::count() as u16;
        for &(name, ids) in reg.tags {
            let bits = block_bitset(name).unwrap_or_else(|| panic!("bitset for {name}"));
            for id in 0..count {
                assert_eq!(
                    bitset_contains(bits, id),
                    ids.binary_search(&id).is_ok(),
                    "{name} block {id}"
                );
            }
            if let Some(path) = name.strip_prefix("minecraft:") {
                // The bare key aliases the one shared row — same backing memory, not a copy.
                assert_eq!(block_bitset(path).map(<[u64]>::as_ptr), Some(bits.as_ptr()), "{path} bare alias");
            }
        }
        assert!(block_bitset("minecraft:no_such_tag").is_none());
        assert!(block_bitset("no_such_tag").is_none());
    }
}
