//! Runtime-overridable registry set (W11 datapack terrain packs).
//!
//! The compile-time tables (`synced::ALL`, `tags::ALL`, the embedded
//! worldgen JSON under `crates/worldgen/assets`) stay the default.
//! A profile's `[world] datapacks` or `beichen-pregen --datapack <dir>`
//! builds a `RegistrySet` that overlays the packs'
//! `data/<ns>/**` documents on top of the vanilla base — the
//! `RegistryDataLoader`/`RegistryFileCodec` semantics the vanilla
//! server applies when datapacks are installed:
//!
//! * entries the pack replaces keep their registry *slot* — the id
//!   list is the sorted union of vanilla and pack ids, ordered by
//!   `Identifier.compareTo` (path, then namespace;
//!   `vanilla-reference`),
//!   which is the order `RegistryLoadTask.registerElements`
//!   (`ResourceManagerRegistryLoadTask`) registers in;
//! * `worldgen/**`, `dimension`, `dimension_type` and `tags/**`
//!   documents from every pack are merged in pack order (later
//!   packs win per id);
//! * `structure` documents carry `.nbt` template files, collected
//!   separately ([`RegistrySet::template_nbt`]);
//! * biome tags are merged (`TagLoader` semantics: entries append
//!   unless the tag says `"replace": true`, `#ns:tag` references
//!   expand transitively) and resolved to the overlaid biome ids so
//!   generation and the client `UpdateTags` packet agree;
//! * the *synced* overlay ([`RegistrySet::synced`]) covers
//!   `minecraft:worldgen/biome` and `minecraft:dimension_type`:
//!   entries unchanged from vanilla keep their SNBT verbatim;
//!   pack-new or pack-replaced entries are encoded from the pack
//!   JSON with the registry's *network* codec shape
//!   (`Biome.NETWORK_CODEC`, `DimensionType.NETWORK_CODEC` —
//!   `vanilla-reference:46`,
//!   `dimension/DimensionType`), the same NBT the vanilla
//!   server puts in `ClientboundRegistryDataPacket` for an entry
//!   whose pack the client did not acknowledge
//!   (`RegistrySynchronization.packRegistry` →
//!   `PackedRegistryEntry.data`).
//!
//! The base (vanilla) JSON for the worldgen layers comes from the
//!
//! [`RegistrySet::load`] takes a `base` callback
//! `(layer) -> Vec<(id, json)>` instead of depending on the worldgen
//! crate. [`RegistrySet::vanilla`] needs no base: it is the pure
//! static-table copy for the default (no datapacks) path.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mc_nbt::snbt::to_snbt;
use mc_nbt::{Compound, List, Tag};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use crate::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};

/// A JSON layer merged from the packs. Keyed by the document's
/// registry-relative path inside `data/<ns>/` (e.g. `"worldgen/biome"`,
/// `"dimension"`, `"dimension_type"`); the inner map is id → document.
pub type LayerMap = BTreeMap<String, FxHashMap<String, String>>;

/// `.nbt` structure templates: id → bytes (pack order: later packs
/// replace earlier ones per id).
pub type NbtMap = FxHashMap<String, Vec<u8>>;

/// A merged biome tag: ordered element id list plus the `replace`
/// flag (`TagLoader` semantics — `data/<ns>/tags/<registry>/<tag>.json`).
#[derive(Clone, Debug, Default)]
pub struct MergedTag {
    /// `"replace": true` — the pack's list *replaces* the base
    /// instead of appending to it.
    pub replace: bool,
    /// Resolved element ids, in file order (the order vanilla
    /// `TagLoader` binds them in).
    pub ids: Vec<u16>,
}

/// The runtime-overridable registry set.
pub struct RegistrySet {
    /// Merged JSON layers (pack-applied on top of the vanilla base
    /// supplied by the caller of [`Self::load`]).
    layers: LayerMap,
    /// Pack `.nbt` structure templates (`data/<ns>/structure/*.nbt`).
    nbt: NbtMap,
    /// Biome tags merged across packs, keyed `"<ns>:<tag>"`.
    biome_tags: FxHashMap<String, MergedTag>,
    /// The synced registry overlay (biome + dimension_type), in
    /// configuration-phase send order — the sorted-by-`Identifier`
    /// union of vanilla and pack entries.
    synced: Vec<OwnedSyncedRegistry>,
    /// `synced` index by registry name.
    synced_by_name: FxHashMap<&'static str, usize>,
    /// Biome id ↔ name over the overlaid registry.
    biome_names: Vec<String>,
    /// Pack ids that were applied, in order (diagnostics).
    packs: Vec<String>,
}

/// One owned synced registry (the overlay's dynamic twin of
/// `synced::SyncedRegistry`, whose fields are `'static` slices).
pub struct OwnedSyncedRegistry {
    /// Registry key, e.g. `"minecraft:worldgen/biome"`.
    pub name: &'static str,
    /// Entry names in the exact order sent on the wire.
    pub entries: Vec<String>,
    /// Per-entry element data (parallel to `entries`): SNBT of the
    /// encoded element as sent in `ClientboundRegistryDataPacket`,
    /// or `""` for entries whose data vanilla omits.
    pub data: Vec<String>,
    /// Parallel to `entries`: `true` iff this entry is byte-identical to
    /// the vanilla core pack (safe to omit `data` when the client acknowledged
    /// `minecraft:core`). Pack-new and pack-replaced entries are `false` and
    /// must ALWAYS carry their `data` payload on the wire.
    pub from_vanilla_core: Vec<bool>,
}

impl RegistrySet {
    /// The compile-time default: the static synced registries and
    /// tags, empty worldgen layers (callers fall back to the
    /// embedded assets when a layer is absent). Every lookup behaves
    /// exactly like the pre-W11 statics.
    pub fn vanilla() -> Self {
        let mut synced_by_name = FxHashMap::default();
        for (i, reg) in crate::synced::ALL.iter().enumerate() {
            synced_by_name.insert(reg.name, i);
        }
        let synced: Vec<OwnedSyncedRegistry> = crate::synced::ALL
            .iter()
            .map(|r| OwnedSyncedRegistry {
                name: r.name,
                entries: r.entries.iter().map(|s| s.to_string()).collect(),
                data: r.data.iter().map(|s| s.to_string()).collect(),
                from_vanilla_core: vec![true; r.entries.len()],
            })
            .collect();
        let biome_names = biome_names_of(&synced);
        Self {
            layers: LayerMap::default(),
            nbt: NbtMap::default(),
            biome_tags: FxHashMap::default(),
            synced,
            synced_by_name,
            biome_names,
            packs: Vec::new(),
        }
    }

    /// Build the overlay from `packs` (directories or `.zip` archives, applied
    /// in order — later packs win per id, like datapack priority). `base(layer)`
    /// supplies the vanilla JSON documents of each worldgen layer the packs may
    /// touch (`"worldgen/biome"`, `"dimension"`, …).
    ///
    /// Layers outside [`PACK_LAYERS`] are ignored — a terrain pack's
    /// loot tables and advancements do not belong to the worldgen
    /// registry space.
    pub fn load(
        packs: &[PathBuf],
        base: impl Fn(&str) -> Vec<(String, String)>,
    ) -> Result<Self, String> {
        let stack = PackStack::open_strict(packs)?;
        Self::load_from_stack(&stack, base)
    }

    /// Build the overlay from an already-opened [`PackStack`] (supporting both
    /// unpacked directories and `.zip` archives, `pack.mcmeta` overlays, and
    /// `pack.mcmeta` filters).
    pub fn load_from_stack(
        stack: &PackStack,
        base: impl Fn(&str) -> Vec<(String, String)>,
    ) -> Result<Self, String> {
        let mut this = Self::vanilla();
        this.packs = stack.pack_ids();
        for pack in stack.packs() {
            if !pack.has_data_root() {
                return Err(format!(
                    "datapack {}: no data/ directory",
                    pack.display_path().display()
                ));
            }
        }
        // Collect `.nbt` structure templates (`data/<ns>/structure/*.nbt`).
        this.nbt = stack
            .collect_latest("structure", "nbt", MAX_ENTRY_BYTES)?
            .entries;

        // Merge each worldgen layer over its vanilla base (pack order: later
        // packs replace earlier entries per id, and `filter.block` masks
        // matching vanilla entries unless a pack re-adds them). Track which
        // ids were actually provided by a pack so `build_synced` keeps
        // untouched vanilla entries verbatim instead of re-encoding them.
        let mut pack_touched: FxHashMap<&'static str, FxHashSet<String>> = FxHashMap::default();
        for &layer in PACK_LAYERS {
            let collected = stack.collect_latest(layer, "json", MAX_ENTRY_BYTES)?;
            let mut merged: FxHashMap<String, String> = FxHashMap::default();
            for (id, json) in base(layer) {
                if !stack.is_vanilla_filtered(layer, &id, "json") {
                    merged.insert(id, json);
                }
            }
            let mut touched: FxHashSet<String> = FxHashSet::default();
            for (id, bytes) in collected.entries {
                let text = utf8_strip_bom(bytes)
                    .map_err(|e| format!("{layer}/{id}.json: invalid UTF-8: {e}"))?;
                touched.insert(id.clone());
                merged.insert(id, text);
            }
            pack_touched.insert(layer, touched);
            this.layers.insert(layer.to_string(), merged);
        }
        // The synced overlay (biome + dimension_type) over the
        // merged worldgen/biome + dimension_type layers — built
        // before the biome tags so tag resolution sees the
        // overlaid biome ids (pack biomes included).
        this.build_synced(stack, &pack_touched)?;
        // Biome tags: base from the static table, then pack merges.
        this.merge_biome_tags(stack)?;
        Ok(this)
    }

    /// The packs applied, in order (diagnostics).
    pub fn packs(&self) -> &[String] {
        &self.packs
    }

    /// Whether any pack in `stack` carries worldgen/dimension/structure/biome-tag
    /// documents (used at boot so pure function/loot packs in `<world>/datapacks`
    /// do not force a full worldgen overlay).
    pub fn stack_has_worldgen(stack: &PackStack) -> bool {
        let target = crate::pack::PackFormatVersion::current_data();
        for pack in stack.packs() {
            let overlays = pack.meta().active_overlays(target);
            match pack {
                crate::pack::PackSource::Dir { root, .. } => {
                    let mut roots = vec![root.join("data")];
                    for ov in overlays {
                        roots.push(root.join(ov).join("data"));
                    }
                    for data_dir in roots {
                        let Ok(nss) = std::fs::read_dir(&data_dir) else {
                            continue;
                        };
                        for ns in nss.flatten() {
                            let ns_path = ns.path();
                            if PACK_LAYERS.iter().any(|l| ns_path.join(l).is_dir())
                                || ns_path.join("structure").is_dir()
                                || ns_path.join("tags").join("worldgen").join("biome").is_dir()
                            {
                                return true;
                            }
                        }
                    }
                }
                crate::pack::PackSource::Zip { archive, .. } => {
                    let mut prefixes = vec!["data/".to_string()];
                    for ov in overlays {
                        prefixes.push(format!("{ov}/data/"));
                    }
                    for entry in archive.entries() {
                        for prefix in &prefixes {
                            let Some(after) = entry.name.strip_prefix(prefix) else {
                                continue;
                            };
                            let Some((_, rel)) = after.split_once('/') else {
                                continue;
                            };
                            if rel.starts_with("worldgen/")
                                || rel.starts_with("dimension/")
                                || rel.starts_with("dimension_type/")
                                || rel.starts_with("structure/")
                                || rel.starts_with("tags/worldgen/biome/")
                            {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// One merged JSON document by layer + id (`"worldgen/biome"`,
    /// `"terralith:sakura_valley"`), `None` when neither the packs
    /// nor the vanilla base provide it.
    pub fn json(&self, layer: &str, id: &str) -> Option<&str> {
        self.layers.get(layer).and_then(|m| m.get(id)).map(|s| s.as_str())
    }

    /// Every id of `layer` (sorted by path-then-namespace, the
    /// registry file-walk order).
    pub fn layer_ids(&self, layer: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .layers
            .get(layer)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| compare_identifier(a, b));
        out
    }

    /// Pack `.nbt` structure template by id
    /// (`"minecraft:village/plains/town_centers"`), `None` when no
    /// pack carries it (embedded assets cover vanilla).
    pub fn template_nbt(&self, id: &str) -> Option<&[u8]> {
        self.nbt.get(id).map(Vec::as_slice)
    }

    /// Every pack `.nbt` structure template id, sorted (`Identifier` order).
    pub fn template_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = self.nbt.keys().cloned().collect();
        out.sort_by(|a, b| compare_identifier(a, b));
        out
    }

    /// Merged biome tag by `"<ns>:<tag>"` (bare names are
    /// `minecraft:<tag>`), ids over the overlaid biome registry.
    pub fn biome_tag(&self, tag: &str) -> Option<&[u16]> {
        let key = if tag.contains(':') {
            tag.to_string()
        } else {
            format!("minecraft:{tag}")
        };
        self.biome_tags.get(&key).map(|t| t.ids.as_slice())
    }

    /// Every merged biome tag (`"<ns>:<tag>"` → overlaid ids), name-sorted —
    /// the `UpdateTags` payload for the `minecraft:worldgen/biome` registry
    /// when packs are applied.
    pub fn biome_tags(&self) -> Vec<(String, Vec<u16>)> {
        let mut out: Vec<(String, Vec<u16>)> = self
            .biome_tags
            .iter()
            .map(|(name, tag)| (name.clone(), tag.ids.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The synced registries in configuration-phase send order —
    /// the runtime replacement for `mc_data::synced::ALL`.
    pub fn synced(&self) -> &[OwnedSyncedRegistry] {
        &self.synced
    }

    /// The synced registry by name (`"minecraft:worldgen/biome"`),
    /// `None` when the overlay dropped it (never for the two
    /// terrain registries).
    pub fn synced_registry(&self, name: &str) -> Option<&OwnedSyncedRegistry> {
        self.synced_by_name.get(name).map(|&i| &self.synced[i])
    }

    /// Index of `entry` in the overlaid `minecraft:worldgen/biome`
    /// registry (`synced::biome_id` over the overlay).
    pub fn biome_id(&self, name: &str) -> Option<u16> {
        let name = if name.contains(':') {
            name.to_string()
        } else {
            format!("minecraft:{name}")
        };
        self.synced_registry("minecraft:worldgen/biome")
            .and_then(|r| r.entries.iter().position(|e| *e == name))
            .map(|i| i as u16)
    }

    /// Registry name of an overlaid biome index (`synced` reverse
    /// lookup); out-of-range returns `None`.
    pub fn biome_name(&self, id: u16) -> Option<&str> {
        self.biome_names.get(id as usize).map(|s| s.as_str())
    }

    /// Every overlaid biome name, in registry (network) order.
    pub fn biome_names(&self) -> &[String] {
        &self.biome_names
    }

    /// Build the synced overlay: the sorted union of vanilla and
    /// pack entries for the two terrain registries, keeping untouched
    /// vanilla entries verbatim (`from_vanilla_core = true`) and encoding
    /// only pack-new / pack-replaced entries with the 26.4 network codec
    /// shape (`from_vanilla_core = false`).
    fn build_synced(
        &mut self,
        stack: &PackStack,
        pack_touched: &FxHashMap<&'static str, FxHashSet<String>>,
    ) -> Result<(), String> {
        for name in SYNCED_OVERLAY_REGISTRIES {
            let Some(vanilla) = crate::synced::ALL.iter().find(|r| r.name == *name) else {
                continue;
            };
            // Pack documents for this registry (from its layer).
            let layer = synced_layer(name);
            let Some(pack_docs) = self.layers.get(layer) else {
                continue;
            };
            let empty_touched = FxHashSet::default();
            let touched = pack_touched.get(layer).unwrap_or(&empty_touched);
            // Sorted union by Identifier order (path, then namespace),
            // respecting `filter.block` masks on untouched vanilla entries.
            let mut union: Vec<String> = vanilla
                .entries
                .iter()
                .filter(|s| touched.contains(**s) || !stack.is_vanilla_filtered(layer, s, "json"))
                .map(|s| s.to_string())
                .chain(touched.iter().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            union.sort_by(|a, b| compare_identifier(a, b));
            let mut entries: Vec<String> = Vec::with_capacity(union.len());
            let mut data: Vec<String> = Vec::with_capacity(union.len());
            let mut from_vanilla_core: Vec<bool> = Vec::with_capacity(union.len());
            for id in union {
                let vanilla_idx = vanilla.entries.iter().position(|e| *e == id);
                let is_pack_modified = touched.contains(&id) || vanilla_idx.is_none();
                let snbt = if !is_pack_modified {
                    // Untouched vanilla entry: keep extracted 26.4 network SNBT verbatim.
                    vanilla_idx
                        .and_then(|i| vanilla.data.get(i))
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                } else {
                    let doc = pack_docs
                        .get(&id)
                        .ok_or_else(|| format!("{layer}/{id}: missing pack document"))?;
                    encode_network_snbt(name, &id, doc)?
                };
                entries.push(id);
                data.push(snbt);
                from_vanilla_core.push(!is_pack_modified);
            }
            let pos = self
                .synced
                .iter()
                .position(|r| r.name == *name)
                .expect("synced overlay registry missing");
            self.synced[pos] = OwnedSyncedRegistry {
                name: vanilla.name,
                entries,
                data,
                from_vanilla_core,
            };
            self.synced_by_name.insert(vanilla.name, pos);
        }
        self.biome_names = biome_names_of(&self.synced);
        Ok(())
    }

    /// Merge biome tags from every pack over the static base.
    fn merge_biome_tags(&mut self, stack: &PackStack) -> Result<(), String> {
        // `(replace, ids)` per tag, in file order: the static table
        // first, then every pack's `data/<ns>/tags/worldgen/biome/*.json`.
        let mut raw: FxHashMap<String, (bool, Vec<String>)> = FxHashMap::default();
        // The static table's ids are biome ids in the *static* id space;
        // the overlaid registry renumbers (pack biomes join the union), so
        // rebind them by NAME and let `biome_id` below map them to the
        // overlaid ids (element names resolve there; a raw numeric id
        // would fail that lookup and drop the tag's entries).
        let static_biome_names: &[&str] = crate::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:worldgen/biome")
            .map(|r| r.entries)
            .unwrap_or(&[]);
        if let Some(base) = crate::tags::registry("minecraft:worldgen/biome") {
            for (tag, ids) in base {
                if stack.is_vanilla_filtered("tags/worldgen/biome", tag, "json") {
                    continue;
                }
                let mut names: Vec<String> = Vec::with_capacity(ids.len());
                for id in ids.iter() {
                    let index = usize::try_from(*id)
                        .map_err(|_| format!("static biome tag {tag}: negative id {id}"))?;
                    let name = static_biome_names.get(index).ok_or_else(|| {
                        format!("static biome tag {tag}: biome id {id} out of range")
                    })?;
                    names.push(name.to_string());
                }
                raw.insert(tag.to_string(), (false, names));
            }
        }
        let layered = stack.collect_layered("tags/worldgen/biome", "json", MAX_ENTRY_BYTES)?;
        let mut tag_keys: Vec<String> = layered.keys().cloned().collect();
        tag_keys.sort();
        for tag_key in tag_keys {
            let Some(docs) = layered.get(&tag_key) else {
                continue;
            };
            for bytes in docs {
                let text = utf8_strip_bom(bytes.clone())
                    .map_err(|e| format!("biome tag {tag_key}: invalid UTF-8: {e}"))?;
                let v: Value = serde_json::from_str(&text)
                    .map_err(|e| format!("biome tag {tag_key}: {e}"))?;
                let replace = v["replace"].as_bool().unwrap_or(false);
                let mut ids: Vec<String> = Vec::new();
                if let Some(arr) = v["values"].as_array() {
                    for item in arr {
                        let s = match item {
                            Value::String(s) => s.clone(),
                            // Optional/object entry wrapper: `{"id": ..., "required": bool}`.
                            // Keep optional entries through resolution so present pack/vanilla
                            // biomes are included and only unresolved targets are skipped.
                            Value::Object(map) => match map.get("id").and_then(Value::as_str) {
                                Some(id) => id.to_string(),
                                None => continue,
                            },
                            _ => continue,
                        };
                        ids.push(s);
                    }
                }
                match raw.entry(tag_key.clone()) {
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        if replace {
                            slot.get_mut().1 = ids;
                        } else {
                            slot.get_mut().1.extend(ids);
                        }
                        slot.get_mut().0 |= replace;
                    }
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert((replace, ids));
                    }
                }
            }
        }
        // Expand `#ns:tag` references transitively, then resolve every
        // element name to an overlaid biome id.
        let mut resolved: FxHashMap<String, MergedTag> = FxHashMap::default();
        for (tag, (replace, ids)) in &raw {
            let mut out: Vec<u16> = Vec::new();
            // FIFO queue — vanilla `TagLoader` binds elements
            // in file order, so resolve in that order (a LIFO
            // stack would reverse it).
            let mut queue: std::collections::VecDeque<String> =
                ids.iter().cloned().collect();
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::default();
            while let Some(next) = queue.pop_front() {
                if !seen.insert(next.clone()) {
                    continue;
                }
                if let Some(reference) = next.strip_prefix('#') {
                    if let Some((_, nested)) = raw.get(reference) {
                        for id in nested {
                            queue.push_back(id.clone());
                        }
                    }
                    continue;
                }
                if let Some(id) = self.biome_id(&next) {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
            resolved.insert(
                tag.clone(),
                MergedTag {
                    replace: *replace,
                    ids: out,
                },
            );
        }
        self.biome_tags = resolved;
        Ok(())
    }
}

/// The worldgen-relevant layers a terrain pack may provide.
const PACK_LAYERS: &[&str] = &[
    "worldgen/biome",
    "worldgen/carver",
    "worldgen/feature",
    "worldgen/block_state_provider",
    "worldgen/material_rule",
    "worldgen/material_condition",
    "worldgen/placed_feature",
    "worldgen/density_function",
    "worldgen/noise",
    "worldgen/noise_settings",
    "worldgen/multi_noise_biome_source_parameter_list",
    "worldgen/world_preset",
    "worldgen/structure",
    "worldgen/structure_set",
    "worldgen/template_pool",
    "worldgen/processor_list",
    "dimension",
    "dimension_type",
];

/// Synced registries the overlay covers (the terrain-relevant ones —
/// the task contract: biomes and dimension types with consistent ids).
const SYNCED_OVERLAY_REGISTRIES: &[&str] = &["minecraft:worldgen/biome", "minecraft:dimension_type"];

/// The worldgen layer that backs a synced registry.
fn synced_layer(registry: &str) -> &'static str {
    match registry {
        "minecraft:dimension_type" => "dimension_type",
        _ => "worldgen/biome",
    }
}

/// `Identifier.compareTo` — path first, then namespace
/// (`vanilla-reference`).
fn compare_identifier(a: &str, b: &str) -> std::cmp::Ordering {
    let (a_ns, a_path) = a.split_once(':').unwrap_or(("minecraft", a));
    let (b_ns, b_path) = b.split_once(':').unwrap_or(("minecraft", b));
    a_path.cmp(b_path).then_with(|| a_ns.cmp(b_ns))
}

/// The synced registry's biome names, in network order.
fn biome_names_of(synced: &[OwnedSyncedRegistry]) -> Vec<String> {
    synced
        .iter()
        .find(|r| r.name == "minecraft:worldgen/biome")
        .map(|r| r.entries.clone())
        .unwrap_or_default()
}

/// Encode a pack JSON document of `registry` into the SNBT its
/// *network* codec produces (`Biome.NETWORK_CODEC` /
/// `DimensionType.NETWORK_CODEC`): the subset of fields the 26.4 client
/// receives, with vanilla's exact NBT types, serialized with
/// `mc_nbt::snbt::to_snbt` (vanilla `Tag::toString` form).
fn encode_network_snbt(registry: &str, id: &str, doc: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(doc)
        .map_err(|e| format!("{registry} {id}: invalid JSON: {e}"))?;
    let tag = match registry {
        "minecraft:worldgen/biome" => biome_network_tag(&v)
            .map_err(|e| format!("{registry} {id}: {e}"))?,
        "minecraft:dimension_type" => dimension_type_network_tag(&v)
            .map_err(|e| format!("{registry} {id}: {e}"))?,
        _ => return Err(format!("unsupported synced overlay registry {registry}")),
    };
    Ok(to_snbt(&tag))
}

/// 26.4 `Biome.NETWORK_CODEC` (flat root):
/// `{ attributes?, downfall: Float, effects: {water_color: "#rrggbb",
///   foliage_color?, dry_foliage_color?, grass_color?, grass_color_modifier?},
///   has_precipitation: Byte, temperature: Float, temperature_modifier? }`.
fn biome_network_tag(v: &Value) -> Result<Tag, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "biome document must be a JSON object".to_string())?;
    let mut root = Compound::new();
    root.insert(
        "has_precipitation",
        Tag::Byte(if obj.get("has_precipitation").and_then(Value::as_bool).unwrap_or(false) {
            1
        } else {
            0
        }),
    );
    let temperature = obj
        .get("temperature")
        .and_then(Value::as_f64)
        .ok_or_else(|| "biome missing numeric `temperature`".to_string())?;
    let downfall = obj
        .get("downfall")
        .and_then(Value::as_f64)
        .ok_or_else(|| "biome missing numeric `downfall`".to_string())?;
    root.insert("temperature", Tag::Float(temperature as f32));
    root.insert("downfall", Tag::Float(downfall as f32));
    if let Some(m) = obj.get("temperature_modifier").and_then(Value::as_str) {
        root.insert("temperature_modifier", Tag::String(m.to_string()));
    }

    let effects_src = obj
        .get("effects")
        .ok_or_else(|| "biome missing `effects` object".to_string())?;
    let mut effects = Compound::new();
    effects.insert(
        "water_color",
        Tag::String(
            color_hex_opt(effects_src, "water_color")
                .ok_or_else(|| "biome `effects.water_color` missing or invalid".to_string())?,
        ),
    );
    for key in ["foliage_color", "dry_foliage_color", "grass_color"] {
        if let Some(c) = color_hex_opt(effects_src, key) {
            effects.insert(key, Tag::String(c));
        }
    }
    if let Some(m) = effects_src.get("grass_color_modifier").and_then(Value::as_str) {
        effects.insert("grass_color_modifier", Tag::String(m.to_string()));
    }
    root.insert("effects", Tag::Compound(effects));

    if let Some(attrs) = obj.get("attributes").and_then(Value::as_object) {
        if !attrs.is_empty() {
            root.insert(
                "attributes",
                Tag::Compound(encode_environment_attributes_nbt(attrs)),
            );
        }
    }
    Ok(Tag::Compound(root))
}

/// 26.4 `DimensionType.NETWORK_CODEC` (flat root):
/// `{ ambient_light: Float, attributes?, cardinal_light?: String,
///   coordinate_scale: Double, default_clock?: String, has_ceiling: Byte,
///   has_ender_dragon_fight: Byte, has_fixed_time?: Byte, has_skylight: Byte,
///   height: Int, infiniburn: String, logical_height: Int, min_y: Int,
///   monster_spawn_block_light_limit: Int, monster_spawn_light_level: Int|Compound,
///   skybox?: String, timelines?: String|List }`.
fn dimension_type_network_tag(v: &Value) -> Result<Tag, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "dimension_type document must be a JSON object".to_string())?;
    let mut root = Compound::new();
    if let Some(fixed) = obj.get("has_fixed_time").and_then(Value::as_bool) {
        if fixed {
            root.insert("has_fixed_time", Tag::Byte(1));
        }
    }
    root.insert(
        "has_skylight",
        Tag::Byte(if obj.get("has_skylight").and_then(Value::as_bool).unwrap_or(false) {
            1
        } else {
            0
        }),
    );
    root.insert(
        "has_ceiling",
        Tag::Byte(if obj.get("has_ceiling").and_then(Value::as_bool).unwrap_or(false) {
            1
        } else {
            0
        }),
    );
    root.insert(
        "has_ender_dragon_fight",
        Tag::Byte(
            if obj
                .get("has_ender_dragon_fight")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                1
            } else {
                0
            },
        ),
    );
    root.insert(
        "coordinate_scale",
        Tag::Double(
            obj.get("coordinate_scale")
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
        ),
    );
    root.insert(
        "min_y",
        Tag::Int(obj.get("min_y").and_then(Value::as_i64).unwrap_or(0) as i32),
    );
    root.insert(
        "height",
        Tag::Int(obj.get("height").and_then(Value::as_i64).unwrap_or(256) as i32),
    );
    root.insert(
        "logical_height",
        Tag::Int(
            obj.get("logical_height")
                .and_then(Value::as_i64)
                .unwrap_or(256) as i32,
        ),
    );
    let infiniburn = obj
        .get("infiniburn")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "#minecraft:infiniburn_overworld".to_string());
    root.insert("infiniburn", Tag::String(infiniburn));
    root.insert(
        "ambient_light",
        Tag::Float(
            obj.get("ambient_light")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32,
        ),
    );

    let ms_obj = obj.get("monster_settings").and_then(Value::as_object);
    let block_light_limit = obj
        .get("monster_spawn_block_light_limit")
        .or_else(|| ms_obj.and_then(|m| m.get("monster_spawn_block_light_limit")))
        .and_then(Value::as_i64)
        .unwrap_or(0) as i32;
    root.insert(
        "monster_spawn_block_light_limit",
        Tag::Int(block_light_limit),
    );

    let spawn_light = obj
        .get("monster_spawn_light_level")
        .or_else(|| ms_obj.and_then(|m| m.get("monster_spawn_light_level")));
    root.insert(
        "monster_spawn_light_level",
        match spawn_light {
            Some(val) => encode_int_provider_nbt(val)?,
            None => Tag::Int(0),
        },
    );

    if let Some(clock) = obj.get("default_clock").and_then(Value::as_str) {
        root.insert("default_clock", Tag::String(clock.to_string()));
    }
    if let Some(sb) = obj.get("skybox").and_then(Value::as_str) {
        root.insert("skybox", Tag::String(sb.to_string()));
    }
    if let Some(cl) = obj.get("cardinal_light").and_then(Value::as_str) {
        root.insert("cardinal_light", Tag::String(cl.to_string()));
    }
    if let Some(tl) = obj.get("timelines") {
        match tl {
            Value::String(s) => {
                root.insert("timelines", Tag::String(s.clone()));
            }
            Value::Array(arr) => {
                let strs: Vec<Tag> = arr
                    .iter()
                    .filter_map(|e| e.as_str().map(|s| Tag::String(s.to_string())))
                    .collect();
                root.insert("timelines", Tag::List(List::from_vec(strs)));
            }
            _ => {}
        }
    }
    if let Some(attrs) = obj.get("attributes").and_then(Value::as_object) {
        if !attrs.is_empty() {
            root.insert(
                "attributes",
                Tag::Compound(encode_environment_attributes_nbt(attrs)),
            );
        }
    }
    Ok(Tag::Compound(root))
}

fn encode_int_provider_nbt(v: &Value) -> Result<Tag, String> {
    if let Some(n) = v.as_i64() {
        return Ok(Tag::Int(n as i32));
    }
    if let Some(map) = v.as_object() {
        let mut c = Compound::new();
        for (k, val) in map {
            match val {
                Value::String(s) => {
                    c.insert(k.clone(), Tag::String(s.clone()));
                }
                Value::Number(n) if n.is_i64() || n.is_u64() => {
                    c.insert(k.clone(), Tag::Int(n.as_i64().unwrap_or(0) as i32));
                }
                Value::Object(_) => {
                    c.insert(k.clone(), encode_int_provider_nbt(val)?);
                }
                _ => {}
            }
        }
        return Ok(Tag::Compound(c));
    }
    Err("invalid monster_spawn_light_level IntProvider".to_string())
}

fn encode_environment_attributes_nbt(attrs: &serde_json::Map<String, Value>) -> Compound {
    let mut out = Compound::new();
    for (k, v) in attrs {
        if let Some(tag) = encode_env_attr_value(k, v) {
            out.insert(k.clone(), tag);
        }
    }
    out
}

fn encode_env_attr_value(key: &str, v: &Value) -> Option<Tag> {
    let bare = key.rsplit('/').next().unwrap_or(key);
    match v {
        Value::Bool(b) => Some(Tag::Byte(if *b { 1 } else { 0 })),
        Value::String(s) => Some(Tag::String(s.clone())),
        Value::Number(n) => {
            if bare.ends_with("_color") {
                if let Some(raw) = n.as_i64() {
                    let u = raw as u32;
                    return Some(Tag::String(if bare == "cloud_color" && (u >> 24) != 0 {
                        format!("#{u:08x}")
                    } else {
                        format!("#{:06x}", u & 0x00ff_ffff)
                    }));
                }
            }
            if matches!(
                bare,
                "cloud_height"
                    | "sky_light_level"
                    | "sky_light_factor"
                    | "fog_start_distance"
                    | "fog_end_distance"
                    | "water_fog_end_distance"
                    | "music_volume"
                    | "probability"
            ) {
                return n.as_f64().map(|f| Tag::Float(f as f32));
            }
            if matches!(bare, "offset" | "tick_chance") {
                return n.as_f64().map(Tag::Double);
            }
            if let Some(i) = n.as_i64() {
                if let Ok(i32_v) = i32::try_from(i) {
                    return Some(Tag::Int(i32_v));
                }
                return Some(Tag::Long(i));
            }
            n.as_f64().map(|f| Tag::Float(f as f32))
        }
        Value::Object(map) => {
            let mut c = Compound::new();
            for (ck, cv) in map {
                if let Some(tag) = encode_env_attr_value(ck, cv) {
                    c.insert(ck.clone(), tag);
                }
            }
            Some(Tag::Compound(c))
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return Some(Tag::List(List::new()));
            }
            let mut tags: Vec<Tag> = Vec::with_capacity(arr.len());
            for elem in arr {
                if let Some(t) = encode_env_attr_value(bare, elem) {
                    tags.push(t);
                }
            }
            Some(Tag::List(List::from_vec(tags)))
        }
        Value::Null => None,
    }
}

/// Format a `STRING_RGB_COLOR` field (`ExtraCodecs.STRING_RGB_COLOR`):
/// accepts a JSON integer RGB value or a `"#RRGGBB"` string and emits
/// vanilla 26.4's canonical lowercase `"#rrggbb"` wire string.
fn color_hex_opt(v: &Value, key: &str) -> Option<String> {
    let raw = v.get(key)?;
    match raw {
        Value::Number(n) => {
            let i = n.as_i64()?;
            Some(format!("#{:06x}", (i as u32) & 0x00ff_ffff))
        }
        Value::String(s) => {
            let hex = s.trim().trim_start_matches('#');
            if hex.len() == 6 || hex.len() == 8 {
                let parsed = u32::from_str_radix(hex, 16).ok()?;
                if hex.len() == 6 {
                    Some(format!("#{:06x}", parsed & 0x00ff_ffff))
                } else {
                    Some(format!("#{parsed:08x}"))
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

impl Default for RegistrySet {
    fn default() -> Self {
        Self::vanilla()
    }
}

#[cfg(test)]
mod datapack_tests {
    use super::*;

    #[test]
    fn collect_layer_skips_cyclic_symlinks_and_strips_utf8_bom() {
        let base = std::env::temp_dir().join(format!(
            "beichen-datapack-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let layer_dir = base.join("data/testns/worldgen/biome");
        std::fs::create_dir_all(&layer_dir).unwrap();
        // Write a UTF-8 BOM-prefixed JSON document.
        std::fs::write(layer_dir.join("bom_biome.json"), "\u{FEFF}{\"temperature\":0.5}").unwrap();
        // Add a self-referential symlink loop inside the layer directory.
        #[cfg(unix)]
        std::os::unix::fs::symlink(&layer_dir, layer_dir.join("loop_back")).unwrap();

        let stack = PackStack::open_strict(std::slice::from_ref(&base))
            .expect("pack opens");
        let collected = stack
            .collect_latest("worldgen/biome", "json", MAX_ENTRY_BYTES)
            .expect("cyclic symlink must not loop or error");
        let raw = collected
            .entries
            .get("testns:bom_biome")
            .expect("bom_biome present");
        let text = utf8_strip_bom(raw.clone()).expect("valid utf8");
        assert_eq!(text, "{\"temperature\":0.5}", "leading UTF-8 BOM must be stripped");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn registry_set_loads_zip_datapack_with_templates_and_overlays() {
        let zip_bytes = crate::pack::zip::build_zip(&[
            (
                "pack.mcmeta",
                br#"{"pack":{"description":"zip worldgen","min_format":1,"max_format":200},"overlays":{"entries":[{"directory":"ov","min_format":100,"max_format":200}]}}"#,
                true,
            ),
            (
                "data/zipns/worldgen/noise/custom.json",
                br#"{"firstOctave":-4,"amplitudes":[1.0]}"#,
                true,
            ),
            (
                "ov/data/zipns/worldgen/noise/custom.json",
                br#"{"firstOctave":-5,"amplitudes":[2.0]}"#,
                true,
            ),
            ("data/zipns/structure/hut.nbt", b"\x0a\x00\x00", false),
        ]);
        let stack = PackStack::from_sources(vec![
            crate::pack::PackSource::from_zip_bytes("wg.zip", zip_bytes).unwrap(),
        ]);
        let set = RegistrySet::load_from_stack(&stack, |_| Vec::new()).expect("load zip registry set");
        assert_eq!(set.packs(), ["wg.zip"]);
        assert_eq!(
            set.json("worldgen/noise", "zipns:custom"),
            Some(r#"{"firstOctave":-5,"amplitudes":[2.0]}"#)
        );
        assert_eq!(set.template_nbt("zipns:hut"), Some(&b"\x0a\x00\x00"[..]));
    }
}
