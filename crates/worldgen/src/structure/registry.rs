//! Loaded structure registry: every embedded `worldgen/structure`,
//! `worldgen/structure_set`, `worldgen/template_pool` and
//! `worldgen/processor_list` JSON, parsed once (`LazyLock`), plus the
//! block-state and biome-holder helpers the JSON codecs need.

use std::cell::RefCell;
use std::sync::{Arc, LazyLock};

use mc_data::registry_set::RegistrySet;
use mc_data::tags;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::structure::assets;
use crate::structure::pool::StructureTemplatePool;
use crate::structure::processor::StructureProcessorList;
use crate::structure::set::StructureSet;
use crate::structure::template::StructureTemplateManager;
use crate::structure::{StructureBehavior, StructureSettings};

// The ambient registry overlay (W11 datapack packs). `None` on the
// vanilla path (the embedded tables); `StructureRegistry::load_from_set`
// installs the pack-merged set (an owned `Arc`, dropped by its guard) for
// the duration of its parse, so every nested `from_json` codec (structure
// settings, placement, …) resolves biome holders against the overlay.
thread_local! {
    static OVERLAY: RefCell<Option<Arc<RegistrySet>>> =
        const { RefCell::new(None) };
}

/// The compile-time registry set (the overlay's vanilla twin, cached so
/// the no-pack path builds the synced tables once).
static VANILLA_SET: LazyLock<RegistrySet> = LazyLock::new(RegistrySet::vanilla);

/// `RegistryCodecs.homogeneousList(Registries.BIOME)`:
/// a biome holder set is a tag (`#minecraft:has_structure/village_plains`), a
/// single id, a list of ids, or `{"id"|"tag"..., "required": bool}`.
///
/// Resolved to synced biome ids (`crate::biome_source::biome_id_for`), the same
/// id space `worldgen/biome` tags use (`crates/data/assets/tags.json`).
///
/// During [`StructureRegistry::load_from_set`] the ambient overlay
/// ([`OVERLAY`]) redirects every lookup to the pack-merged registry —
/// the datapack's biome ids and tags instead of the embedded tables.
pub fn resolve_biome_holder_set(v: &Value) -> Result<Vec<u16>, String> {
    match OVERLAY.with(|o| o.borrow().clone()) {
        Some(set) => resolve_biome_holder_set_in(v, &set),
        None => resolve_biome_holder_set_in(v, &VANILLA_SET),
    }
}

/// The overlay-aware [`resolve_biome_holder_set`]: `#tag` references
/// resolve through `RegistrySet::biome_tag` (falling back to the embedded
/// `mc_data::tags` table when the set carries no merged tag), and single
/// ids through `RegistrySet::biome_id` — an unknown id is an error here,
/// matching `biome_id_for`'s panic semantics without panicking.
pub fn resolve_biome_holder_set_in(v: &Value, set: &RegistrySet) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::new();
    match v {
        Value::String(s) => resolve_biome_str_in(s, set, &mut out)?,
        Value::Array(items) => {
            for item in items {
                let ids = resolve_biome_holder_set_in(item, set)?;
                for id in ids {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
        Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(Value::as_str) {
                resolve_biome_str_in(&format!("#{id}"), set, &mut out).or_else(|_| {
                    resolve_biome_str_in(id, set, &mut out)
                })?;
            }
            if let Some(tag) = map.get("tag").and_then(Value::as_str) {
                resolve_biome_str_in(&format!("#{tag}"), set, &mut out)?;
            }
            if map.get("id").is_none() && map.get("tag").is_none() {
                return Err(format!("unsupported biome holder set {v}"));
            }
        }
        other => return Err(format!("unsupported biome holder set {other}")),
    }
    Ok(out)
}

/// One biome holder (`#tag` or `namespace:path`) against `set`.
///
/// `#tag`: `TagKey.create(Registries.BIOME, ...)` → the merged
/// `worldgen/biome` tag table — the overlay's merged tag
/// (`RegistrySet::biome_tag`) when the packs carry one, else the
/// embedded `mc_data::tags` copy. Ids keep the vanilla dedup-and-
/// preserve-order semantics (`RegistryLoadTask` binds tags in file
/// order).
///
/// Bare/qualified id: `RegistryFileCodec` lookup of
/// `minecraft:worldgen/biome` over the overlaid registry — an unknown
/// biome errors (the vanilla path panics via `biome_id_for`; the
/// overlay must not panic on a pack's stale reference).
fn resolve_biome_str_in(s: &str, set: &RegistrySet, out: &mut Vec<u16>) -> Result<(), String> {
    if let Some(tag) = s.strip_prefix('#') {
        let ids = match set.biome_tag(tag) {
            Some(ids) => ids.to_vec(),
            None => tags::get("minecraft:worldgen/biome", tag)
                .ok_or_else(|| format!("unknown biome tag {s}"))?
                .iter()
                .map(|id| *id as u16)
                .collect(),
        };
        for id in ids {
            if !out.contains(&id) {
                out.push(id);
            }
        }
        Ok(())
    } else {
        let id = set.biome_id(s).ok_or_else(|| format!("unknown biome {s}"))?;
        if !out.contains(&id) {
            out.push(id);
        }
        Ok(())
    }
}

/// A parsed `worldgen/structure/<id>` entry: shared settings plus the
/// type-specific behavior.
pub struct StructureEntry {
    pub id: String,
    pub settings: StructureSettings,
    pub behavior: Box<dyn StructureBehavior>,
}

impl StructureEntry {
    /// `Structure.adjustBoundingBox` helper: the terrain adaptation of the
    /// settings.
    pub fn terrain_adaptation(&self) -> crate::structure::TerrainAdjustment {
        self.settings.terrain_adaptation
    }

    /// `Structure.biomes()::contains`.
    pub fn biome_set(&self) -> &[u16] {
        &self.settings.biomes
    }
}

/// Every embedded structure asset, parsed once.
pub struct StructureRegistry {
    structures: Vec<StructureEntry>,
    structure_index: FxHashMap<String, usize>,
    pub sets: Vec<StructureSet>,
    pub pools: Vec<(String, StructureTemplatePool)>,
    pub processor_lists: Vec<(String, StructureProcessorList)>,
    pub templates: StructureTemplateManager,
}

/// One layer's `(id, json)` documents from the overlay, falling back to the
/// embedded table when no pack provides the layer at all.
///
/// `RegistrySet::load` merges a layer's vanilla base only when a pack
/// actually provides that layer, but vanilla's datapack semantics keep every
/// vanilla document a pack does not override (`RegistryDataLoader.load`,
/// the loader
/// binds the packs' documents over the vanilla data), so an absent layer is
/// the embedded one. A pack that overrides only `worldgen/structure_set`
/// (like `stage-full-static`) therefore still gets every vanilla
/// `worldgen/structure` entry.
fn layer_documents(
    set: &RegistrySet,
    layer: &str,
    embedded: impl AsRef<[(&'static str, &'static str)]>,
) -> Vec<(String, String)> {
    let ids = set.layer_ids(layer);
    if ids.is_empty() {
        return embedded
            .as_ref()
            .iter()
            .map(|(id, json)| ((*id).to_string(), (*json).to_string()))
            .collect();
    }
    ids.into_iter()
        .map(|id| {
            let json = set.json(layer, &id).expect("id from layer_ids").to_string();
            (id, json)
        })
        .collect()
}

impl StructureRegistry {
    /// Parse every embedded structure/StructureSet/pool/processor-list JSON.
    /// Any malformed asset is an error — the test suite calls this on all of
    /// them.
    pub fn load_from_assets() -> Result<Self, String> {
        let mut structures = Vec::new();
        for id in assets::ids(assets::STRUCTURE) {
            let json = assets::structure_json(id).expect("id from table");
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            let settings = StructureSettings::from_json(&v).map_err(|e| format!("{id}: {e}"))?;
            let behavior = crate::structure::structures::make_behavior(&v)
                .map_err(|e| format!("{id}: {e}"))?;
            structures.push(StructureEntry {
                id: id.to_string(),
                settings,
                behavior,
            });
        }
        structures.sort_by(|a, b| a.id.cmp(&b.id));
        let structure_index = structures
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i))
            .collect();

        let mut sets = Vec::new();
        for id in assets::ids(assets::STRUCTURE_SET) {
            let json = assets::structure_set_json(id).expect("id from table");
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            sets.push(StructureSet::from_json(id, &v).map_err(|e| format!("{id}: {e}"))?);
        }
        sets.sort_by(|a, b| a.id.cmp(&b.id));

        let mut pools = Vec::new();
        for id in assets::ids(assets::TEMPLATE_POOL) {
            let json = assets::template_pool_json(id).expect("id from table");
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            pools.push((
                id.to_string(),
                StructureTemplatePool::from_json(id, &v).map_err(|e| format!("{id}: {e}"))?,
            ));
        }
        pools.sort_by(|a, b| a.0.cmp(&b.0));

        let mut processor_lists = Vec::new();
        for id in assets::ids(assets::PROCESSOR_LIST) {
            let json = assets::processor_list_json(id).expect("id from table");
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            processor_lists.push((
                id.to_string(),
                StructureProcessorList::from_json(&v).map_err(|e| format!("{id}: {e}"))?,
            ));
        }
        processor_lists.sort_by(|a, b| a.0.cmp(&b.0));

        Ok(Self {
            structures,
            structure_index,
            sets,
            pools,
            processor_lists,
            templates: StructureTemplateManager::new(),
        })
    }

    /// Parse the four structure registries from a runtime overlay
    /// ([`RegistrySet`]) — the datapack `data/<ns>/**` documents merged
    /// over the embedded assets (`RegistryDataLoader` semantics), the same
    /// layers [`StructureRegistry::load_from_assets`] reads.
    ///
    /// Every document comes from `set`: ids are `set.layer_ids(layer)`
    /// (already sorted by `Identifier` — path, then namespace — the same
    /// order the asset tables keep, so the `sort_by` calls mirror
    /// `load_from_assets`), and each document is `set.json(layer, id)`.
    /// Biome holders resolve through the overlay (`#tag` via
    /// `RegistrySet::biome_tag`, ids via `RegistrySet::biome_id`), and the
    /// template manager answers `.nbt` lookups from `set.template_nbt`
    /// first, falling back to the embedded templates for vanilla ids.
    pub fn load_from_set(set: Arc<RegistrySet>) -> Result<Self, String> {
        // Route every nested biome-holder resolution (structure settings,
        // placement `preferred_biomes`, …) through the overlay for the
        // duration of the parse. The guard owns the `Arc` in the ambient
        // slot (no lifetime extension, dropped on unwind too); `None`
        // restores the embedded path.
        struct OverlayGuard;
        impl OverlayGuard {
            fn install(set: Arc<RegistrySet>) -> Self {
                OVERLAY.with(|o| *o.borrow_mut() = Some(set));
                OverlayGuard
            }
        }
        impl Drop for OverlayGuard {
            fn drop(&mut self) {
                OVERLAY.with(|o| *o.borrow_mut() = None);
            }
        }
        let _guard = OverlayGuard::install(set.clone());

        let mut structures = Vec::new();
        for (id, json) in layer_documents(&set, "worldgen/structure", assets::STRUCTURE) {
            let json = json.strip_prefix('\u{FEFF}').unwrap_or(&json);
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            let settings = StructureSettings::from_json(&v).map_err(|e| format!("{id}: {e}"))?;
            let behavior = crate::structure::structures::make_behavior(&v)
                .map_err(|e| format!("{id}: {e}"))?;
            structures.push(StructureEntry {
                id: id.clone(),
                settings,
                behavior,
            });
        }
        structures.sort_by(|a, b| a.id.cmp(&b.id));
        let structure_index = structures
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i))
            .collect();

        let mut sets = Vec::new();
        for (id, json) in layer_documents(&set, "worldgen/structure_set", assets::STRUCTURE_SET) {
            let json = json.strip_prefix('\u{FEFF}').unwrap_or(&json);
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            sets.push(StructureSet::from_json(&id, &v).map_err(|e| format!("{id}: {e}"))?);
        }
        sets.sort_by(|a, b| a.id.cmp(&b.id));

        let mut pools = Vec::new();
        for (id, json) in layer_documents(&set, "worldgen/template_pool", assets::TEMPLATE_POOL) {
            let json = json.strip_prefix('\u{FEFF}').unwrap_or(&json);
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            pools.push((
                id.clone(),
                StructureTemplatePool::from_json(&id, &v).map_err(|e| format!("{id}: {e}"))?,
            ));
        }
        pools.sort_by(|a, b| a.0.cmp(&b.0));

        let mut processor_lists = Vec::new();
        for (id, json) in layer_documents(&set, "worldgen/processor_list", assets::PROCESSOR_LIST) {
            let json = json.strip_prefix('\u{FEFF}').unwrap_or(&json);
            let v: Value = serde_json::from_str(json).map_err(|e| format!("{id}: {e}"))?;
            processor_lists.push((
                id.clone(),
                StructureProcessorList::from_json(&v).map_err(|e| format!("{id}: {e}"))?,
            ));
        }
        processor_lists.sort_by(|a, b| a.0.cmp(&b.0));

        drop(_guard);

        Ok(Self {
            structures,
            structure_index,
            sets,
            pools,
            processor_lists,
            templates: StructureTemplateManager::with_set(&set)?,
        })
    }

    pub fn structures(&self) -> &[StructureEntry] {
        &self.structures
    }

    pub fn structure(&self, id: &str) -> Option<&StructureEntry> {
        self.structure_index.get(id).map(|i| &self.structures[*i])
    }

    /// The biome id set of a structure (`Structure.biomes()`).
    pub fn structure_biomes(&self, id: &str) -> Option<Vec<u16>> {
        self.structure(id).map(|e| e.settings.biomes.clone())
    }

    pub fn pool(&self, id: &str) -> Option<&StructureTemplatePool> {
        self.pools
            .iter()
            .find(|(pool_id, _)| pool_id == id)
            .map(|(_, pool)| pool)
    }

    pub fn processor_list(&self, id: &str) -> Option<&StructureProcessorList> {
        self.processor_lists
            .iter()
            .find(|(list_id, _)| list_id == id)
            .map(|(_, list)| list)
    }

    /// The set with `id`, if it is a possible set for a normal world.
    pub fn set(&self, id: &str) -> Option<&StructureSet> {
        self.sets.iter().find(|s| s.id == id)
    }
}

/// The embedded registry, parsed once per process.
pub fn global() -> &'static StructureRegistry {
    static REGISTRY: LazyLock<StructureRegistry> = LazyLock::new(|| {
        StructureRegistry::load_from_assets().unwrap_or_else(|e| panic!("structure assets: {e}"))
    });
    &REGISTRY
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pack that overrides one worldgen layer (e.g. only
    /// `worldgen/structure_set`, like `stage-full-static`) must not empty
    /// the layers it does not touch: vanilla keeps every vanilla document a
    /// pack does not override (
    /// binds the packs' documents over the vanilla data), so `load_from_set`
    /// falls back to the embedded tables for absent layers.
    #[test]
    fn absent_layers_fall_back_to_embedded() {
        let assets = StructureRegistry::load_from_assets().expect("assets parse");
        let overlay =
            StructureRegistry::load_from_set(Arc::new(RegistrySet::vanilla())).expect("vanilla set");
        assert!(!assets.structures().is_empty());
        assert_eq!(overlay.structures().len(), assets.structures().len());
        assert_eq!(overlay.sets.len(), assets.sets.len());
        assert_eq!(overlay.pools.len(), assets.pools.len());
        assert_eq!(overlay.processor_lists.len(), assets.processor_lists.len());
        // And the structures resolve their biome sets like the assets.
        for entry in assets.structures() {
            assert_eq!(
                overlay.structure_biomes(&entry.id),
                assets.structure_biomes(&entry.id),
                "biomes of {}",
                entry.id
            );
        }
    }
}
