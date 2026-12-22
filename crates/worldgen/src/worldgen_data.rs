//! Runtime worldgen data: the datapack-overridable view of the embedded
//! worldgen registries (W11 terrain packs).
//!
//! [`WorldgenData::Vanilla`] delegates every lookup to the compile-time
//! statics (`crate::biome_source`, `crate::random_state`,
//! `crate::structure::registry`, `crate::feature::registry`, …), so a world
//! without datapacks takes exactly the pre-W11 code path — byte-identical
//! output. [`WorldgenData::Overlaid`] builds the same tables from a
//! [`RegistrySet`] — the datapack `data/<ns>/**` documents merged over the
//! embedded assets (`RegistryDataLoader` semantics) — and answers the same
//! lookups from those tables:
//!
//! * biome ids in the overlay's registry order (pack ids interleave into the
//!   sorted-by-`Identifier` union, so vanilla ids shift when packs add
//!   entries — the same order the client receives via the synced
//!   `minecraft:worldgen/biome` registry);
//! * biome climates and per-biome configured carvers;
//! * `noise_settings` / `noise` / `density_function` documents;
//! * biome tags, and the structure/feature registries (built over the
//!   overlay by `StructureRegistry::load_from_set` /
//!   `FeatureRegistry::build_from_set`).
//!
//! The overlay is built once per world (`beichen-pregen --datapack`, the
//! server's `[world] datapacks`) and threaded down to every construction
//! site, so hot loops index pre-resolved ids/tables, never string maps.

use std::path::PathBuf;
use std::sync::Arc;

use mc_data::registry_set::RegistrySet;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::biome_source::BiomeClimate;
use crate::carver::{ConfiguredCarver, parse_configured_carver};
use crate::feature::registry::FeatureRegistry;
use crate::structure::registry::StructureRegistry;
use crate::synth263::NoiseParameters;

/// The runtime worldgen data a chunk generator runs against.
pub enum WorldgenData {
    /// No datapacks: every lookup delegates to the embedded statics.
    Vanilla,
    /// A datapack overlay (`minecraft:worldgen/*` documents merged over the
    /// embedded assets).
    Overlaid(Arc<Overlay>),
}

/// The prebuilt overlay tables (one per world; shared by every generator
/// thread).
pub struct Overlay {
    set: Arc<RegistrySet>,
    /// Biome names in registry (overlaid network) order.
    biome_names: Vec<String>,
    /// Biome id ↔ name over the overlaid registry.
    biome_ids: FxHashMap<String, u16>,
    /// `Biome.ClimateSettings` per overlaid biome id.
    climates: Box<[BiomeClimate]>,
    /// `Biome.getCarvers` per overlaid biome id, dense in registry order —
    /// the carvers loop indexes it directly, no clone per source chunk.
    carvers: Vec<Vec<ConfiguredCarver>>,
    /// `worldgen/noise` parameters by id.
    noise_params: Arc<FxHashMap<String, NoiseParameters>>,
    /// `worldgen/density_function` documents by id.
    density_json: Arc<FxHashMap<String, Value>>,
    /// The structure registry over the overlay.
    structures: StructureRegistry,
    /// The feature registry over the overlay.
    features: FeatureRegistry,
}

impl WorldgenData {
    /// The no-datapack default.
    pub fn vanilla() -> Self {
        WorldgenData::Vanilla
    }

    /// Build the overlay from datapack directories or `.zip` archives (applied
    /// in order, later packs win per id). The embedded assets back every
    /// document the packs do not carry, exactly like the vanilla datapack stack.
    pub fn load(packs: &[PathBuf]) -> Result<Self, String> {
        let set = RegistrySet::load(packs, embedded_layer)?;
        Self::from_set(Arc::new(set))
    }

    /// Build the overlay from an already-opened [`mc_data::pack::PackStack`].
    pub fn load_from_stack(stack: &mc_data::pack::PackStack) -> Result<Self, String> {
        let set = RegistrySet::load_from_stack(stack, embedded_layer)?;
        Self::from_set(Arc::new(set))
    }

    /// Build the overlay over an already-loaded registry set (the server
    /// shares one set between worldgen and the client registry sync).
    pub fn from_set(set: Arc<RegistrySet>) -> Result<Self, String> {
        Ok(WorldgenData::Overlaid(Arc::new(Overlay::from_set(set)?)))
    }

    pub fn is_vanilla(&self) -> bool {
        matches!(self, WorldgenData::Vanilla)
    }

    /// The overlaid registry set, `None` for the vanilla variant.
    pub fn set(&self) -> Option<&RegistrySet> {
        match self {
            WorldgenData::Vanilla => None,
            WorldgenData::Overlaid(o) => Some(&o.set),
        }
    }

    /// Synced biome registry id for a `namespace:path` (or bare path) name.
    pub fn biome_id(&self, name: &str) -> u16 {
        match self {
            WorldgenData::Vanilla => crate::biome_source::biome_id_for(name),
            WorldgenData::Overlaid(o) => o.biome_id(name).unwrap_or_else(|| {
                panic!("biome {name} is not in the overlaid minecraft:worldgen/biome registry")
            }),
        }
    }

    /// [`Self::biome_id`] without the panic: `None` for a name neither the
    /// embedded table nor the overlay registry has. Datapack documents (surface
    /// rules, `biome_is` conditions) resolve through this so an unknown biome
    /// is a load error, not a panic.
    pub fn biome_id_checked(&self, name: &str) -> Option<u16> {
        match self {
            WorldgenData::Vanilla => mc_data::synced::biome_id(&normalize(name)),
            WorldgenData::Overlaid(o) => o.biome_id(name),
        }
    }

    /// Registry name of an overlaid biome index.
    pub fn biome_name(&self, id: u16) -> &str {
        match self {
            WorldgenData::Vanilla => crate::biome_source::biome_name(id),
            WorldgenData::Overlaid(o) => o
                .biome_names
                .get(id as usize)
                .map(String::as_str)
                .unwrap_or_else(|| panic!("unknown biome id {id}")),
        }
    }

    /// Per-biome `Biome.ClimateSettings`, indexed by
    /// the (overlaid) synced biome id.
    pub fn climates(&self) -> &[BiomeClimate] {
        match self {
            WorldgenData::Vanilla => crate::biome_source::biome_climates(),
            WorldgenData::Overlaid(o) => &o.climates,
        }
    }

    /// `Biome.getCarvers` as a dense table indexed by (overlaid) biome id:
    /// `NoiseBasedChunkGenerator.applyCarvers` reads the source biome's list
    /// for every chunk of the 17×17 neighborhood, so the table is indexed,
    /// never re-cloned (the pre-dense form cloned the whole `Vec` per
    /// lookup).
    pub fn carvers_table(&self) -> &[Vec<ConfiguredCarver>] {
        match self {
            WorldgenData::Vanilla => crate::carver::embedded_carver_table(),
            WorldgenData::Overlaid(o) => &o.carvers,
        }
    }

    /// `noise_settings/<id>` JSON as a string (overlay document or embedded
    /// asset).
    pub fn noise_settings_json(&self, id: &str) -> Option<String> {
        let id = normalize(id);
        match self {
            WorldgenData::Vanilla => {
                crate::random_state::noise_settings_json(&id).map(str::to_string)
            }
            WorldgenData::Overlaid(o) => o
                .set
                .json("worldgen/noise_settings", &id)
                .map(str::to_string)
                .or_else(|| crate::random_state::noise_settings_json(&id).map(str::to_string)),
        }
    }

    /// `dimension/<id>` JSON (overlay document or embedded asset).
    pub fn dimension_json(&self, id: &str) -> Option<String> {
        let id = normalize(id);
        match self {
            WorldgenData::Vanilla => crate::biome_source::dimension_json(&id).map(str::to_string),
            WorldgenData::Overlaid(o) => o
                .set
                .json("dimension", &id)
                .map(str::to_string)
                .or_else(|| crate::biome_source::dimension_json(&id).map(str::to_string)),
        }
    }

    /// The noise settings id (per overlay) for a biome-source preset
    /// (`"overworld"`, `"the_nether"`, `"the_end"`): the dimension document's
    /// `generator.settings`. `Overlay::from_set` validates the field on the
    /// three preset-domain documents (`validate_preset_dimension_settings`),
    /// so the panics below are only reachable for hand-built data.
    pub fn settings_for_preset(&self, preset: &str) -> String {
        match self {
            WorldgenData::Vanilla => {
                crate::biome_source::noise_settings_for_preset(preset).to_string()
            }
            WorldgenData::Overlaid(_) => {
                let dim = preset_domain(preset);
                let doc = self
                    .dimension_json(dim)
                    .unwrap_or_else(|| panic!("no dimension document for {dim}"));
                let v: Value = serde_json::from_str(&doc).expect("dimension JSON");
                v["generator"]["settings"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| panic!("dimension {dim} has no generator.settings"))
            }
        }
    }

    /// The structure registry: embedded statics or the overlay build.
    pub fn structure_registry(&self) -> &StructureRegistry {
        match self {
            WorldgenData::Vanilla => crate::structure::registry::global(),
            WorldgenData::Overlaid(o) => &o.structures,
        }
    }

    /// The feature registry: embedded statics or the overlay build.
    pub fn feature_registry(&self) -> &FeatureRegistry {
        match self {
            WorldgenData::Vanilla => crate::feature::registry::registry(),
            WorldgenData::Overlaid(o) => &o.features,
        }
    }

    /// `worldgen/noise` parameters by id, when overlaid (`None` = the caller
    /// should use the static embedded table).
    pub fn noise_params(&self) -> Option<Arc<FxHashMap<String, NoiseParameters>>> {
        match self {
            WorldgenData::Vanilla => None,
            WorldgenData::Overlaid(o) => Some(o.noise_params.clone()),
        }
    }

    /// `worldgen/density_function` documents by id, when overlaid.
    pub fn density_json(&self) -> Option<Arc<FxHashMap<String, Value>>> {
        match self {
            WorldgenData::Vanilla => None,
            WorldgenData::Overlaid(o) => Some(o.density_json.clone()),
        }
    }

    /// One merged layer document by id (overlay; the embedded base is
    /// already merged into the set's layers).
    pub fn layer_json(&self, layer: &str, id: &str) -> Option<String> {
        match self {
            WorldgenData::Vanilla => embedded_layer(layer)
                .into_iter()
                .find(|(k, _)| k == id)
                .map(|(_, v)| v),
            WorldgenData::Overlaid(o) => o.set.json(layer, id).map(str::to_string),
        }
    }

    /// Merged biome tag over the overlay, when overlaid.
    pub fn biome_tag(&self, tag: &str) -> Option<Vec<u16>> {
        match self {
            WorldgenData::Vanilla => None,
            WorldgenData::Overlaid(o) => o.set.biome_tag(tag).map(<[u16]>::to_vec),
        }
    }
}

/// `TagKey<Biome>` membership of one biome id (`Registries.BIOME` tag `tag`, e.g.
/// `minecraft:mineshaft_blocking`): the overlay's merged tag when the level carries
/// one (`WorldgenData::biome_tag`), else the embedded `worldgen/biome` table, the
/// same two-step lookup as `structure/registry.rs` `resolve_biome_str_in`. Borrows
/// the overlay's ids, so the check allocates nothing.
pub fn biome_in_tag(data: Option<&WorldgenData>, biome: u16, tag: &str) -> bool {
    let overlaid = match data {
        Some(WorldgenData::Overlaid(o)) => o.set.biome_tag(tag),
        _ => None,
    };
    match overlaid {
        Some(ids) => ids.contains(&biome),
        None => mc_data::tags::get("minecraft:worldgen/biome", tag)
            .is_some_and(|ids| ids.iter().any(|id| *id as u16 == biome)),
    }
}

/// `minecraft:`-default a bare name.
fn normalize(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

/// The dimension id a biome-source preset maps to
/// (`world_preset/normal.json`).
pub(crate) fn preset_domain(preset: &str) -> &'static str {
    let p = preset.strip_prefix("minecraft:").unwrap_or(preset);
    match p {
        "overworld" | "normal" => "minecraft:overworld",
        "nether" | "the_nether" => "minecraft:the_nether",
        "end" | "the_end" => "minecraft:the_end",
        other => panic!("unknown biome preset {other}"),
    }
}

/// Every `minecraft:fossil` feature of the overlay must parse, and every processor
/// list it names must exist: `FossilFeature` resolves them by id while placing
/// and vanilla's registry load rejects an unknown holder
/// Checking here keeps the placer infallible.
fn validate_fossil_features(
    set: &RegistrySet,
    structures: &StructureRegistry,
) -> Result<(), String> {
    for id in set.layer_ids("worldgen/feature") {
        let json = set
            .json("worldgen/feature", &id)
            .expect("id from layer_ids");
        let v: Value =
            serde_json::from_str(json).map_err(|e| format!("worldgen/feature {id}: {e}"))?;
        if v["type"].as_str() != Some("minecraft:fossil") {
            continue;
        }
        let fossil = crate::feature::config::FossilConfiguration::try_parse(&v)
            .map_err(|why| format!("worldgen/feature {id}: {why}"))?;
        for list in fossil
            .fossil_processors
            .iter()
            .chain(&fossil.overlay_processors)
        {
            if structures.processor_list(list).is_none() {
                return Err(format!(
                    "worldgen/feature {id}: processor list {list} is not in the overlaid minecraft:worldgen/processor_list registry"
                ));
            }
        }
    }
    Ok(())
}

impl Overlay {
    fn from_set(set: Arc<RegistrySet>) -> Result<Self, String> {
        let biome_names: Vec<String> = set.biome_names().to_vec();
        let mut biome_ids: FxHashMap<String, u16> = FxHashMap::default();
        for (i, name) in biome_names.iter().enumerate() {
            biome_ids.insert(name.clone(), i as u16);
        }
        // Biomes' climates + carver lists, from the merged biome documents.
        let mut climates: Vec<BiomeClimate> = vec![
            BiomeClimate {
                has_precipitation: true,
                temperature: 0.8,
                frozen: false,
            };
            biome_names.len()
        ];
        let mut carvers: Vec<Vec<ConfiguredCarver>> = vec![Vec::new(); biome_names.len()];
        for (i, name) in biome_names.iter().enumerate() {
            let Some(doc) = set.json("worldgen/biome", name) else {
                continue;
            };
            let v: Value =
                serde_json::from_str(doc).map_err(|e| format!("worldgen/biome {name}: {e}"))?;
            climates[i] = BiomeClimate {
                has_precipitation: v["has_precipitation"].as_bool().unwrap_or(true),
                temperature: v["temperature"].as_f64().unwrap_or(0.8) as f32,
                frozen: v["temperature_modifier"].as_str() == Some("frozen"),
            };
            // `carvers` is a `HolderSet` codec
            // (`ConfiguredWorldCarver.LIST_CODEC`): a single id
            // (the nether's direct holder set of one) or a list.
            let carver_ids: Vec<String> = match &v["carvers"] {
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|c| c.as_str().map(str::to_string))
                    .collect(),
                Value::String(s) => vec![s.clone()],
                _ => Vec::new(),
            };
            let mut list: Vec<ConfiguredCarver> = Vec::with_capacity(carver_ids.len());
            for id in &carver_ids {
                // `RegistrySet::load` merges a layer's embedded
                // base only when a pack actually provides that
                // layer, so a pack that overrides biomes but not
                // carvers leaves `worldgen/carver`
                // absent; the embedded vanilla documents are the
                // fallback (a pack that does carry the layer, or
                // that defines a custom carver, still wins).
                let Some(json) = set
                    .json("worldgen/carver", id)
                    .or_else(|| crate::biome_source::configured_carver_json(id))
                else {
                    return Err(format!("worldgen/biome {name}: unknown carver {id}"));
                };
                let v: Value =
                    serde_json::from_str(json).map_err(|e| format!("worldgen/carver {id}: {e}"))?;
                list.push(
                    parse_configured_carver(&v)
                        .map_err(|why| format!("worldgen/carver {id}: {why}"))?,
                );
            }
            carvers[i] = list;
        }
        // Noise + density documents.
        let mut noise_params: FxHashMap<String, NoiseParameters> = FxHashMap::default();
        for id in set.layer_ids("worldgen/noise") {
            let json = set.json("worldgen/noise", &id).expect("id from layer_ids");
            let v: Value =
                serde_json::from_str(json).map_err(|e| format!("worldgen/noise {id}: {e}"))?;
            let params = NoiseParameters::try_from_json(&v)
                .map_err(|why| format!("worldgen/noise {id}: {why}"))?;
            noise_params.insert(id, params);
        }
        let mut density_json: FxHashMap<String, Value> = FxHashMap::default();
        for id in set.layer_ids("worldgen/density_function") {
            let json = set
                .json("worldgen/density_function", &id)
                .expect("id from layer_ids");
            let v: Value = serde_json::from_str(json)
                .map_err(|e| format!("worldgen/density_function {id}: {e}"))?;
            crate::density::validate_density_document_with(&v, &|noise| {
                noise_params.contains_key(noise)
            })
            .map_err(|why| format!("worldgen/density_function {id}: {why}"))?;
            density_json.insert(id, v);
        }
        // 26.3 `noise_settings` documents: the inline density trees
        // (`noise_router`, `aquifers`), the `material_rule` surface rule tree
        // and the `spawn_target` climate list are datapack input too. Vanilla
        // decodes all of them at load (`RegistryDataLoader`
        // `NoiseGeneratorSettings.DIRECT_CODEC`) and refuses to start on an
        // error; without this pass the
        // first panic would come from a chunkgen worker, the tick thread's
        // surface pass, or `set_initial_spawn`.
        for id in set.layer_ids("worldgen/noise_settings") {
            let json = set
                .json("worldgen/noise_settings", &id)
                .ok_or_else(|| format!("worldgen/noise_settings {id}: missing document"))?;
            let v: Value = serde_json::from_str(json)
                .map_err(|e| format!("worldgen/noise_settings {id}: {e}"))?;
            let noise_known = |noise: &str| noise_params.contains_key(noise);
            crate::density::validate_density_document_with(&v["noise_router"], &noise_known)
                .map_err(|why| format!("worldgen/noise_settings {id}: noise_router: {why}"))?;
            if !v["aquifers"].is_null() {
                crate::density::validate_density_document_with(&v["aquifers"], &noise_known)
                    .map_err(|why| format!("worldgen/noise_settings {id}: aquifers: {why}"))?;
            }
            crate::surface_rules::parse_rule_source_in_set(&set, &biome_ids, &v["material_rule"])
                .map_err(|why| format!("worldgen/noise_settings {id}: material_rule: {why}"))?;
            // `spawn_target` is required:
            // `SpawnTargetPoint.CODEC` maps density-function references to
            // `Climate.Parameter.CODEC` intervals, so a bad interval is a load
            // error here instead of a panic in `RandomState::spawn_target`
            // (`set_initial_spawn` at `server.rs:897`).
            crate::climate::ParameterPoint::try_from_spawn_target_list_json(
                &v["spawn_target"],
                &|density| density_json.contains_key(density),
            )
            .map_err(|why| format!("worldgen/noise_settings {id}: spawn_target: {why}"))?;
        }
        // The surface-rule registry itself: every `worldgen/material_rule`
        // and `worldgen/material_condition` document decodes at load in
        // vanilla (both are registry entries), so a malformed one is an error
        // even when no settings document references it yet.
        for id in set.layer_ids("worldgen/material_rule") {
            let json = set
                .json("worldgen/material_rule", &id)
                .ok_or_else(|| format!("worldgen/material_rule {id}: missing document"))?;
            let v: Value = serde_json::from_str(json)
                .map_err(|e| format!("worldgen/material_rule {id}: {e}"))?;
            crate::surface_rules::parse_rule_source_in_set(&set, &biome_ids, &v)
                .map_err(|why| format!("worldgen/material_rule {id}: {why}"))?;
        }
        for id in set.layer_ids("worldgen/material_condition") {
            let json = set
                .json("worldgen/material_condition", &id)
                .ok_or_else(|| format!("worldgen/material_condition {id}: missing document"))?;
            let v: Value = serde_json::from_str(json)
                .map_err(|e| format!("worldgen/material_condition {id}: {e}"))?;
            crate::surface_rules::parse_condition_source_in_set(&set, &biome_ids, &v)
                .map_err(|why| format!("worldgen/material_condition {id}: {why}"))?;
        }
        // Every `worldgen/carver` entry decodes at load in vanilla
        // (`RegistryDataLoader`), referenced by a biome or not; the loop above
        // only parses the ones a biome names.
        for id in set.layer_ids("worldgen/carver") {
            let json = set
                .json("worldgen/carver", &id)
                .ok_or_else(|| format!("worldgen/carver {id}: missing document"))?;
            let v: Value =
                serde_json::from_str(json).map_err(|e| format!("worldgen/carver {id}: {e}"))?;
            parse_configured_carver(&v).map_err(|why| format!("worldgen/carver {id}: {why}"))?;
        }
        let structures = StructureRegistry::load_from_set(set.clone())?;
        validate_fossil_features(&set, &structures)?;
        let features = FeatureRegistry::build_from_set(&set);
        let overlay = Self {
            set,
            biome_names,
            biome_ids,
            climates: climates.into_boxed_slice(),
            carvers,
            noise_params: Arc::new(noise_params),
            density_json: Arc::new(density_json),
            structures,
            features,
        };
        // Vanilla decodes every biome-source document at registry load
        // (`Climate.Parameter.CODEC` at, `Climate.ParameterList.codec` at, `MultiNoiseBiomeSource.CODEC` at
        // ). A malformed document used to
        // reach a chunkgen-worker `unwrap()`/`panic!`; reject it at boot with
        // the document and field instead.
        let data = WorldgenData::Overlaid(Arc::new(overlay));
        validate_biome_sources(&data)?;
        // P1-05: rebuild per-preset decoration `step_data` and `preset_biome_masks`
        // from the overlaid biome sources (already in overlay biome id space) so
        // placed features referenced only by pack-new biomes actually generate.
        let mut preset_possible: Vec<(&'static str, Vec<u16>)> = Vec::with_capacity(3);
        for preset in ["overworld", "nether", "end"] {
            let source = crate::biome_source::BiomeSource::from_data(&data, preset);
            let possible = crate::feature::registry::possible_biomes_with(&data, &source);
            preset_possible.push((preset, possible));
        }
        let mut overlay = match data {
            WorldgenData::Overlaid(overlay) => Arc::try_unwrap(overlay)
                .map_err(|_| "overlay validation retained a reference".to_string())?,
            WorldgenData::Vanilla => unreachable!("constructed as an overlay"),
        };
        for (preset, possible) in preset_possible {
            overlay.features.rebuild_steps_for_preset(preset, possible);
        }
        Ok(overlay)
    }

    fn biome_id(&self, name: &str) -> Option<u16> {
        let id = normalize(name);
        self.biome_ids.get(&id).copied()
    }
}

/// Decode every overlaid biome-source document while the registry loads:
/// each `worldgen/multi_noise_biome_source_parameter_list` entry (including
/// inline `biomes`) and each noise dimension's `generator.biome_source`.
/// `fixed`/`checkerboard` sources are skipped for custom dimensions (not
/// generation input) but are a load error on the three preset-domain ids the
/// generator re-reads regardless of `generator.type` (`minecraft:overworld`,
/// `minecraft:the_nether`, `minecraft:the_end`), where they have no
/// implementation.
///
/// The same three preset-domain documents also name their noise settings, which
/// the generator re-reads: [`validate_preset_dimension_settings`] refuses the
/// values `settings_for_preset`/`RandomState::from_data` would panic on.
fn validate_biome_sources(data: &WorldgenData) -> Result<(), String> {
    let set = data.set().expect("overlaid registry set");
    for id in set.layer_ids("worldgen/multi_noise_biome_source_parameter_list") {
        crate::biome_source::MultiNoiseBiomeSource::create_from_preset_with(data, &id).map_err(
            |why| format!("worldgen/multi_noise_biome_source_parameter_list {id}: {why}"),
        )?;
    }
    for id in set.layer_ids("dimension") {
        let json = set.json("dimension", &id).expect("id from layer_ids");
        let v: Value =
            serde_json::from_str(json).map_err(|e| format!("dimension {id}: invalid JSON: {e}"))?;
        let generator = v
            .get("generator")
            .filter(|generator| generator.is_object())
            .ok_or_else(|| format!("dimension {id}: generator: expected an object"))?;
        let generator_type = generator["type"]
            .as_str()
            .ok_or_else(|| format!("dimension {id}: generator.type: expected a string"))?;
        // `NoiseChunkGenerator::from_data` (`structure/column.rs`) reads
        // `generator.biome_source` for the three preset-domain ids regardless
        // of `generator.type`, so such a document is boot input. A custom
        // dimension is not generation input (`preset_for` maps every
        // dimension to a preset domain, `server.rs:73-79`): its biome source
        // keeps the document-unread behaviour, and a non-noise generator is
        // not inspected.
        let preset_domain = matches!(
            id.as_str(),
            "minecraft:overworld" | "minecraft:the_nether" | "minecraft:the_end"
        );
        if !preset_domain && !generator_type.ends_with("noise") {
            continue;
        }
        let source = generator
            .get("biome_source")
            .ok_or_else(|| format!("dimension {id}: generator.biome_source: missing"))?;
        // `fixed` and `checkerboard` are valid vanilla sources
        // (`FixedBiomeSource.CODEC` is
        // `Biome.CODEC.fieldOf("biome")`,;
        // `CheckerboardColumnBiomeSource.CODEC` is
        // `Biome.LIST_CODEC.fieldOf("biomes")`) but only
        // `multi_noise` and `the_end` are implemented. On a preset-domain
        // document an unimplemented source would reach the generator and
        // panic at boot; report it at load instead.
        match source.get("type").and_then(Value::as_str) {
            Some(kind) if !kind.ends_with("multi_noise") && !kind.ends_with("the_end") => {
                if preset_domain {
                    return Err(format!(
                        "dimension {id}: generator.biome_source: biome source type {kind} is not \
                         implemented for a generated dimension (only multi_noise and the_end are)"
                    ));
                }
                continue;
            }
            _ => {}
        }
        crate::biome_source::BiomeSource::from_biome_source_json_with(data, source)
            .map_err(|why| format!("dimension {id}: generator.biome_source: {why}"))?;
        // `NoiseBasedChunkGenerator.CODEC` decodes `biome_source` before
        // `settings`, so vanilla
        // reports a settings error second; keep the same order.
        if preset_domain {
            validate_preset_dimension_settings(set, &id, generator)?;
        }
    }
    Ok(())
}

/// `NoiseBasedChunkGenerator.CODEC`'s `settings` field
/// `NoiseGeneratorSettings.CODEC`, a
/// `RegistryCodecs.holder(Registries.NOISE_SETTINGS, DIRECT_CODEC)`
/// A missing
/// field is a decode error, and an id no registry entry carries is "Failed to
/// get element" — both refuse the load.
///
/// The three preset-domain documents are not merely registry input here:
/// `settings_for_preset` re-reads `generator.settings` and
/// `RandomState::from_data` resolves it by id, so a missing, non-string or
/// unknown value panicked at boot (`GenDriver::new` → `settings_for_preset`'s
/// `panic!`) instead of failing the load. The inline (direct-holder) form is a
/// valid vanilla document but has no implementation behind
/// `settings_for_preset`'s id return; it is rejected like the unimplemented
/// `fixed`/`checkerboard` sources above, never panicked on.
fn validate_preset_dimension_settings(
    set: &RegistrySet,
    dimension: &str,
    generator: &Value,
) -> Result<(), String> {
    let Some(field) = generator.get("settings") else {
        return Err(format!(
            "dimension {dimension}: generator.settings: missing (a preset dimension is \
             generated from its worldgen/noise_settings document)"
        ));
    };
    let Some(id) = field.as_str() else {
        return Err(format!(
            "dimension {dimension}: generator.settings: expected a worldgen/noise_settings id, \
             got {field} (inline settings are not implemented)"
        ));
    };
    let qualified = normalize(id);
    if set.json("worldgen/noise_settings", &qualified).is_some()
        || crate::random_state::noise_settings_json(&qualified).is_some()
    {
        Ok(())
    } else {
        Err(format!(
            "dimension {dimension}: generator.settings: unknown worldgen/noise_settings \
             {qualified} (vanilla rejects an unresolvable registry reference at load)"
        ))
    }
}

/// One layer's embedded `(id, json)` documents — `RegistrySet::load`'s
/// `base` callback. Layers the embedded assets do not carry (for example
/// `dimension_type`, whose vanilla entries stay in the synced registry
/// table) return an empty list.
pub fn embedded_layer(layer: &str) -> Vec<(String, String)> {
    fn collect(out: &mut Vec<(String, String)>, table: impl AsRef<[(&'static str, &'static str)]>) {
        out.extend(
            table
                .as_ref()
                .iter()
                .map(|(id, json)| ((*id).to_string(), (*json).to_string())),
        );
    }
    let mut out: Vec<(String, String)> = Vec::new();
    match layer {
        "worldgen/biome" => collect(&mut out, crate::biome_source::BIOME),
        "worldgen/carver" => collect(&mut out, crate::biome_source::CONFIGURED_CARVER),
        "worldgen/multi_noise_biome_source_parameter_list" => collect(
            &mut out,
            crate::biome_source::MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST,
        ),
        "worldgen/world_preset" => collect(&mut out, crate::biome_source::WORLD_PRESET),
        "dimension" => collect(&mut out, crate::biome_source::DIMENSION),
        "worldgen/noise" => collect(&mut out, crate::random_state::NOISE),
        "worldgen/density_function" => collect(&mut out, crate::random_state::DENSITY_FUNCTION),
        "worldgen/noise_settings" => collect(&mut out, crate::random_state::NOISE_SETTINGS),
        // 26.3's surface system: `noise_settings.material_rule` names one of
        // these, and rules reference each other by id
        "worldgen/material_rule" => collect(&mut out, crate::random_state::MATERIAL_RULE),
        // 26.3 moved the reusable state providers into their own registry
        // (`BlockStateProvider.CODEC`'s holder form); tree features name them by id.
        "worldgen/block_state_provider" => {
            collect(&mut out, crate::feature::registry::BLOCK_STATE_PROVIDER)
        }
        "worldgen/material_condition" => collect(&mut out, crate::random_state::MATERIAL_CONDITION),
        "worldgen/feature" => collect(&mut out, crate::feature::registry::CONFIGURED_FEATURE),
        "worldgen/placed_feature" => collect(&mut out, crate::feature::registry::PLACED_FEATURE),
        "worldgen/structure" => collect(&mut out, crate::structure::assets::STRUCTURE),
        "worldgen/structure_set" => collect(&mut out, crate::structure::assets::STRUCTURE_SET),
        "worldgen/template_pool" => collect(&mut out, crate::structure::assets::TEMPLATE_POOL),
        "worldgen/processor_list" => collect(&mut out, crate::structure::assets::PROCESSOR_LIST),
        _ => {}
    }
    out
}

#[cfg(test)]
mod biome_tag_tests {
    use super::biome_in_tag;
    use crate::biome_source::biome_id_for;

    /// `BiomeTags.MINESHAFT_BLOCKING` is `[minecraft:deep_dark]` only
    /// (`data/minecraft/tags/worldgen/biome/mineshaft_blocking.json`); the
    /// embedded table path (`None`) must agree with it.
    #[test]
    fn mineshaft_blocking_is_the_deep_dark_only() {
        let tag = "minecraft:mineshaft_blocking";
        assert!(biome_in_tag(None, biome_id_for("minecraft:deep_dark"), tag));
        assert!(!biome_in_tag(None, biome_id_for("minecraft:plains"), tag));
        assert!(!biome_in_tag(None, biome_id_for("minecraft:desert"), tag));
    }
}

#[cfg(test)]
mod validation_tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::WorldgenData;

    fn pack(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("worldgen_biome_source_validation")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).expect("pack data dir");
        std::fs::write(
            dir.join("pack.mcmeta"),
            r#"{"pack":{"min_format":1,"max_format":200,"description":"biome-source validation test"}}"#,
        )
        .expect("pack.mcmeta");
        for (rel, body) in files {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().expect("document parent")).expect("document dir");
            std::fs::write(path, body).expect("document");
        }
        dir
    }

    fn load_error(name: &str, files: &[(&str, &str)], document: &str, field: &str) -> String {
        let dir = pack(name, files);
        let err = match WorldgenData::load(&[dir]) {
            Ok(_) => panic!("expected a load error for {document}: {field}"),
            Err(err) => err,
        };
        assert!(err.contains(document), "error names the document: {err}");
        assert!(err.contains(field), "error names the field: {err}");
        err
    }

    fn dimension(source: serde_json::Value) -> String {
        json!({
            "type": "minecraft:overworld",
            "generator": {
                "type": "minecraft:noise",
                "biome_source": source,
                "settings": "minecraft:overworld"
            }
        })
        .to_string()
    }

    fn biomes_document(source: serde_json::Value) -> String {
        dimension(json!({"type": "minecraft:multi_noise", "biomes": source}))
    }

    fn parameters(temperature: impl Into<serde_json::Value>) -> serde_json::Value {
        let temperature = temperature.into();
        json!({
            "temperature": temperature,
            "humidity": 0.0,
            "continentalness": 0.0,
            "erosion": 0.0,
            "depth": 0.0,
            "weirdness": 0.0,
            "offset": 0.0
        })
    }

    #[test]
    fn malformed_parameter_list_json_is_a_load_error() {
        load_error(
            "malformed_parameter_list",
            &[(
                "data/minecraft/worldgen/multi_noise_biome_source_parameter_list/test/broken.json",
                "{",
            )],
            "worldgen/multi_noise_biome_source_parameter_list minecraft:test/broken",
            "JSON",
        );
    }

    #[test]
    fn malformed_dimension_json_is_a_load_error() {
        load_error(
            "malformed_dimension",
            &[("data/minecraft/dimension/test/broken.json", "{")],
            "dimension minecraft:test/broken",
            "JSON",
        );
    }

    #[test]
    fn biomes_must_be_an_array() {
        load_error(
            "biomes_object",
            &[(
                "data/minecraft/dimension/test/biomes_object.json",
                &biomes_document(json!({"temperature": 0.0})),
            )],
            "dimension minecraft:test/biomes_object",
            "biomes",
        );
    }

    #[test]
    fn empty_biomes_list_is_a_load_error() {
        load_error(
            "empty_biomes",
            &[(
                "data/minecraft/dimension/test/empty_biomes.json",
                &biomes_document(json!([])),
            )],
            "dimension minecraft:test/empty_biomes",
            "biomes",
        );
    }

    #[test]
    fn biome_entries_require_a_biome_name() {
        load_error(
            "missing_biome_name",
            &[(
                "data/minecraft/dimension/test/missing_biome_name.json",
                &biomes_document(json!([{"parameters": parameters(0.0)}])),
            )],
            "dimension minecraft:test/missing_biome_name",
            "biome",
        );
    }

    #[test]
    fn parameter_rejects_a_mistyped_scalar() {
        load_error(
            "mistyped_parameter",
            &[(
                "data/minecraft/dimension/test/mistyped_parameter.json",
                &biomes_document(json!([{
                    "parameters": parameters("hot"),
                    "biome": "minecraft:plains"
                }])),
            )],
            "dimension minecraft:test/mistyped_parameter",
            "temperature",
        );
    }

    #[test]
    fn parameter_interval_requires_two_numbers() {
        load_error(
            "short_parameter_interval",
            &[(
                "data/minecraft/dimension/test/short_parameter_interval.json",
                &biomes_document(json!([{
                    "parameters": parameters(json!([0.0])),
                    "biome": "minecraft:plains"
                }])),
            )],
            "dimension minecraft:test/short_parameter_interval",
            "temperature",
        );
    }

    #[test]
    fn parameter_object_requires_numeric_min_and_max() {
        load_error(
            "mistyped_parameter_object",
            &[(
                "data/minecraft/dimension/test/mistyped_parameter_object.json",
                &biomes_document(json!([{
                    "parameters": parameters(json!({"min": "cold", "max": 1.0})),
                    "biome": "minecraft:plains"
                }])),
            )],
            "dimension minecraft:test/mistyped_parameter_object",
            "temperature",
        );
    }

    #[test]
    fn parameter_interval_rejects_reversed_bounds() {
        load_error(
            "reversed_parameter_interval",
            &[(
                "data/minecraft/dimension/test/reversed_parameter_interval.json",
                &biomes_document(json!([{
                    "parameters": parameters(json!([1.0, 0.0])),
                    "biome": "minecraft:plains"
                }])),
            )],
            "dimension minecraft:test/reversed_parameter_interval",
            "temperature",
        );
    }

    #[test]
    fn parameter_list_preset_must_be_a_string() {
        load_error(
            "preset_array",
            &[(
                "data/minecraft/worldgen/multi_noise_biome_source_parameter_list/test/preset_array.json",
                r#"{"preset":["minecraft:overworld"]}"#,
            )],
            "worldgen/multi_noise_biome_source_parameter_list minecraft:test/preset_array",
            "preset",
        );
    }

    #[test]
    fn dimension_biome_source_preset_must_be_a_string() {
        load_error(
            "dimension_preset_array",
            &[(
                "data/minecraft/dimension/test/preset_array.json",
                &dimension(json!({
                    "type": "minecraft:multi_noise",
                    "preset": ["minecraft:overworld"]
                })),
            )],
            "dimension minecraft:test/preset_array",
            "preset",
        );
    }

    #[test]
    fn unknown_biome_in_biomes_list_is_a_load_error() {
        load_error(
            "unknown_biome",
            &[(
                "data/minecraft/dimension/test/unknown_biome.json",
                &biomes_document(json!([{
                    "parameters": parameters(0.0),
                    "biome": "minecraft:test_not_a_biome"
                }])),
            )],
            "dimension minecraft:test/unknown_biome",
            "biome",
        );
    }

    #[test]
    fn parameter_coordinate_outside_the_codec_range_is_a_load_error() {
        load_error(
            "out_of_range_parameter",
            &[(
                "data/minecraft/dimension/test/out_of_range_parameter.json",
                &biomes_document(json!([{
                    "parameters": parameters(2.5),
                    "biome": "minecraft:plains"
                }])),
            )],
            "dimension minecraft:test/out_of_range_parameter",
            "temperature",
        );
    }

    #[test]
    fn parameter_offset_outside_the_codec_range_is_a_load_error() {
        let mut point = parameters(0.0);
        point["offset"] = json!(1.5);
        load_error(
            "out_of_range_offset",
            &[(
                "data/minecraft/dimension/test/out_of_range_offset.json",
                &biomes_document(json!([{
                    "parameters": point,
                    "biome": "minecraft:plains"
                }])),
            )],
            "dimension minecraft:test/out_of_range_offset",
            "offset",
        );
    }
}
