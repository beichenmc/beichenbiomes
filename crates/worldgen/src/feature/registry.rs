//! The `feature` / `placed_feature` registry built from the
//! embedded vanilla data packs (`data/minecraft/worldgen/{feature,
//! placed_feature}/*.json`), the biome `features` lists
//! (`BiomeGenerationSettings.features`) and
//! the per-`GenerationStep.Decoration` sorted feature order
//! (`ChunkGenerator.featuresPerStep`).

use rustc_hash::FxHashMap;
use std::sync::LazyLock;

use crate::biome_source::BiomeSource;
use crate::feature::config::ConfiguredFeature;
use crate::feature::placement::{parse_direct, PlacedFeature};
use crate::feature::sorter::build_features_per_step;
use crate::feature::validate;
use crate::vanilla_assets::AssetTable;
use serde_json::Value;

pub static CONFIGURED_FEATURE: AssetTable = AssetTable::new(|a| a.configured_feature);
pub static PLACED_FEATURE: AssetTable = AssetTable::new(|a| a.placed_feature);
pub static CONFIGURED_FEATURE_TAGS: AssetTable = AssetTable::new(|a| a.configured_feature_tags);
pub static BLOCK_STATE_PROVIDER: AssetTable = AssetTable::new(|a| a.block_state_provider);

/// One `worldgen/block_state_provider` document by id (26.3 turned the reusable
/// providers into a registry).
pub fn block_state_provider_json(id: &str) -> Option<&'static str> {
    let id = if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    };
    BLOCK_STATE_PROVIDER
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, body)| *body)
}

/// `GenerationStep.Decoration` — the step count
/// the decoration loop walks.
pub const DECORATION_STEPS: usize = 11;

/// `FeatureSorter.StepFeatureData`: the
/// step's features in sorted order plus the index lookup.
#[derive(Clone, Debug)]
pub struct StepFeatureData {
    /// Placed-feature registry indices in `FeatureSorter` order.
    pub features: Vec<u32>,
    /// `indexMapping` — placed index → position.
    pub index_mapping: FxHashMap<u32, u32>,
    /// Pre-resolved sorted positions in `features` per biome id (`biome as usize`).
    pub biome_positions: Vec<Vec<u32>>,
}

/// The feature registry (`Registry<ConfiguredFeature>` +
/// `Registry<PlacedFeature>` + the memoized `featuresPerStep`).
pub struct FeatureRegistry {
    configured: Vec<ConfiguredFeature>,
    configured_ids: FxHashMap<String, u32>,
    placed: Vec<PlacedFeature>,
    placed_ids: FxHashMap<String, u32>,
    /// Per-placed-index registry id (for `BiomeFilter.hasFeature`).
    placed_id_list: Vec<String>,
    /// `BiomeGenerationSettings.features()` per synced biome id: one list of
    /// placed-feature ids per decoration step.
    biome_features: Vec<Vec<Vec<String>>>,
    /// Flat per-biome bitset (`biome_id * biome_feature_stride + (placed_idx >> 6)`) for O(1) `biome_has_feature`.
    biome_feature_words: Vec<u64>,
    biome_feature_stride: usize,
    /// `ChunkGenerator.featuresPerStep` per preset (`overworld`/`nether`/`end`).
    step_data: FxHashMap<&'static str, Vec<StepFeatureData>>,
    /// Precomputed bitmask of `possible_biomes(&BiomeSource::from_preset(preset))` per preset.
    preset_biome_masks: FxHashMap<&'static str, Vec<u64>>,
    /// Pack entries a `DataResult::Error` skipped, as
    /// `"<layer> <id>: <codec message>"` — the equivalent of vanilla's
    /// `Couldn't parse element` log lines.
    /// Always empty for the embedded-assets registry.
    ///
    /// **Deliberate divergence:** vanilla 26.1.2 does not skip anything
    /// `RegistryDataLoader.logErrors` throws
    /// `ReportedException("Failed to load registries due to errors")`
    ///  and the server refuses to start.
    /// This port loads the documents it can and reports the rest loudly
    /// (the server logs one WARN per skipped document) so a pack built for
    /// a newer game version leaves a usable world minus the unloadable
    /// content instead of no world at all. Structural references (an
    /// unknown biome in a dimension / parameter-list document) still
    /// hard-fail at startup (`worldgen_data.rs`), matching vanilla's
    /// refusal. The divergence ends with the 26.2 upgrade wave, when the
    /// pinned terrain packs load natively.
    skipped: Vec<String>,
}

/// The process-wide registry (all assets embedded at build time).
static REGISTRY: LazyLock<FeatureRegistry> = LazyLock::new(|| FeatureRegistry::build(None));

/// The registry built from embedded assets only.
pub fn registry() -> &'static FeatureRegistry {
    &REGISTRY
}

impl FeatureRegistry {
    /// Pack entries that failed codec validation, in load order
    /// (`RegistryDataLoader` log-and-skip).
    pub fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// Build the registry, applying datapack overrides by id
    /// (`RegistryDataLoader` semantics: a pack `feature`/
    /// `placed_feature`/`biome` JSON replaces the embedded entry with the
    /// same id — in place, keeping its registry index — while ids the
    /// embedded data lacks are appended in sorted-id order, the
    /// `RegistryFileCodec` file walk).  `pack` is the pack directory (the
    /// `worldgen_ref.json` `datapack` path); `None` = embedded assets only.
    fn build(pack: Option<&std::path::Path>) -> FeatureRegistry {
        // 1. `feature/*.json` (`Registry<ConfiguredFeature>`).
        let mut configured = Vec::with_capacity(CONFIGURED_FEATURE.len());
        let mut configured_ids = FxHashMap::default();
        for (id, json) in CONFIGURED_FEATURE {
            let value: serde_json::Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            let feature = ConfiguredFeature::parse(&value);
            configured_ids.insert((*id).to_string(), configured.len() as u32);
            configured.push(feature);
        }
        // 2. `placed_feature/*.json` (`Registry<PlacedFeature>`); `feature`
        //    references resolve lazily by id (`RegistryFileCodec`).
        let mut placed = Vec::with_capacity(PLACED_FEATURE.len());
        let mut placed_ids = FxHashMap::default();
        let mut placed_id_list = Vec::with_capacity(PLACED_FEATURE.len());
        for (id, json) in PLACED_FEATURE {
            let value: serde_json::Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            let mut feature = parse_direct(&value);
            feature.index = placed.len() as u32;
            placed_ids.insert((*id).to_string(), feature.index);
            placed_id_list.push((*id).to_string());
            placed.push(feature);
        }
        // 3. Biome `features` lists (`BIOME` assets, synced biome ids).
        let synced = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced minecraft:worldgen/biome missing");
        let mut biome_features: Vec<Vec<Vec<String>>> = vec![Vec::new(); synced.len()];
        for (id, json) in crate::biome_source::BIOME {
            let value: serde_json::Value = serde_json::from_str(json).unwrap();
            let steps = parse_biome_features(&value);
            if let Some(index) = mc_data::synced::biome_id(id) {
                biome_features[index as usize] = steps;
            }
        }
        // 3b. Datapack overrides by id, when a pack directory is given:
        // `data/<ns>/worldgen/{feature,placed_feature,biome}`.
        // Existing ids replace their entry in place (the registry index is
        // kept — that is what `RegistryDataLoader` does, and the placed
        // index is part of `PlacedFeature.index`); unknown ids append,
        // sorted by id within the pack like the file-walk order
        // skipped pack entries are recorded, then dropped from the
        // registries — the `Couldn't parse element` log-and-skip semantic
        let mut skipped = Vec::new();
        if let Some(pack) = pack {
            apply_pack_overrides(
                pack,
                &mut configured,
                &mut configured_ids,
                &mut placed,
                &mut placed_ids,
                &mut placed_id_list,
                &mut biome_features,
                &mut skipped,
            );
        }
        let mut registry = FeatureRegistry {
            configured,
            configured_ids,
            placed,
            placed_ids,
            placed_id_list,
            biome_features,
            biome_feature_words: Vec::new(),
            biome_feature_stride: 0,
            step_data: FxHashMap::default(),
            preset_biome_masks: FxHashMap::default(),
            skipped,
        };
        registry.rebuild_biome_feature_bits();
        // 4. `ChunkGenerator.featuresPerStep` for the three presets
        // A biome reference to a placed
        //    feature a skipped pack entry never registered is dropped and
        //    reported (the feature the document meant is simply absent).
        let dangling: std::cell::RefCell<Vec<String>> =
            std::cell::RefCell::new(Vec::new());
        for preset in ["overworld", "nether", "end"] {
            let source = BiomeSource::from_preset(preset);
            let possible = possible_biomes(&source);
            let biome_features = &registry.biome_features;
            let steps = build_features_per_step(
                &possible,
                |biome| {
                    let ids = &biome_features[biome as usize];
                    ids.iter()
                        .map(|step| {
                            step.iter()
                                .filter_map(|id| match registry.placed_ids.get(id) {
                                    Some(index) => Some(*index),
                                    None => {
                                        dangling.borrow_mut().push(format!(
                                            "worldgen/biome: unregistered placed feature {id}"
                                        ));
                                        None
                                    }
                                })
                                .collect()
                        })
                        .collect()
                },
                true,
            );
            let step_data = steps
                .into_iter()
                .enumerate()
                .map(|(step_idx, features)| {
                    let index_mapping: FxHashMap<u32, u32> = features
                        .iter()
                        .enumerate()
                        .map(|(index, feature)| (*feature, index as u32))
                        .collect();
                    let biome_positions = build_biome_step_positions(
                        biome_features,
                        &registry.placed_ids,
                        &index_mapping,
                        step_idx,
                    );
                    StepFeatureData {
                        features,
                        index_mapping,
                        biome_positions,
                    }
                })
                .collect();
            registry.step_data.insert(preset, step_data);
            registry.preset_biome_masks.insert(preset, biomes_to_mask(&possible));
        }
        registry.skipped.extend(dangling.take());
        registry
    }

    /// The registry as a datapack-overridden server sees it: embedded assets
    /// plus `data/<ns>/worldgen/{feature,placed_feature,biome}`
    /// entries under `pack` (overrides by id).  Used by `worldgen-diff` so the
    /// port consumes the exact pack the reference world was generated with
    /// (the `worldgen_ref.json` `datapack` path), matching how carvers are
    /// already resolved from the manifest.
    pub fn from_pack(pack: &std::path::Path) -> FeatureRegistry {
        FeatureRegistry::build(Some(pack))
    }

    /// The registry over a runtime registry set (W11 terrain packs): the
    /// embedded assets as the base, the set's merged
    /// `worldgen/{feature,placed_feature}` layer applied over
    /// it (base ids replace their entry in place — the registry index is
    /// part of `PlacedFeature.index` — while ids the base lacks append in
    /// the layer's sorted order, the same in-place/appended-sorted
    /// semantics [`Self::build`] applies to a pack directory), and the
    /// biome `features` lists indexed by the set's overlaid biome
    /// registry (`set.biome_names()` order — the sorted-by-`Identifier`
    /// union the packs produce, so ids differ from `mc_data::synced` when
    /// packs add biomes).
    pub fn build_from_set(set: &mc_data::registry_set::RegistrySet) -> FeatureRegistry {
        // 1. `feature/*.json` (`Registry<ConfiguredFeature>`)
        //    from the embedded base.
        let mut configured = Vec::with_capacity(CONFIGURED_FEATURE.len());
        let mut configured_ids = FxHashMap::default();
        for (id, json) in CONFIGURED_FEATURE {
            let value: serde_json::Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            let feature = ConfiguredFeature::parse(&value);
            configured_ids.insert((*id).to_string(), configured.len() as u32);
            configured.push(feature);
        }
        // 1b. The set's merged layer over the base — each entry
        //     passes codec-shape validation first; a failure is
        //     logged-and-skipped (`RegistryDataLoader`), the entry
        //     never reaches the panic-based parser.
        let mut skipped: Vec<String> = Vec::new();
        for id in set.layer_ids("worldgen/feature") {
            let json = set
                .json("worldgen/feature", &id)
                .expect("id from layer_ids");
            let value: serde_json::Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            let feature = match validate::validate_configured_feature(&value) {
                Ok(()) => ConfiguredFeature::parse(&value),
                Err(why) => {
                    skipped.push(format!("worldgen/feature {id}: {why}"));
                    continue;
                }
            };
            match configured_ids.get(&id) {
                Some(&index) => configured[index as usize] = feature,
                None => {
                    configured_ids.insert(id.clone(), configured.len() as u32);
                    configured.push(feature);
                }
            }
        }
        // 2. `placed_feature/*.json` (`Registry<PlacedFeature>`); `feature`
        //    references resolve lazily by id (`RegistryFileCodec`).
        let mut placed = Vec::with_capacity(PLACED_FEATURE.len());
        let mut placed_ids = FxHashMap::default();
        let mut placed_id_list = Vec::with_capacity(PLACED_FEATURE.len());
        for (id, json) in PLACED_FEATURE {
            let value: serde_json::Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            let mut feature = parse_direct(&value);
            feature.index = placed.len() as u32;
            placed_ids.insert((*id).to_string(), feature.index);
            placed_id_list.push((*id).to_string());
            placed.push(feature);
        }
        // 2b. The set's merged layer over the base — validated
        //     first, log-and-skip on codec failure.
        for id in set.layer_ids("worldgen/placed_feature") {
            let json = set
                .json("worldgen/placed_feature", &id)
                .expect("id from layer_ids");
            let value: serde_json::Value =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            // A placed feature whose `feature` reference (or the
            // document itself) did not validate is skipped, the
            // same log-and-skip the `RegistryFileCodec` decode
            // applies — a dangling `Holder` would otherwise panic
            // at decoration time (`ConfiguredRef::get`).
            if let Err(why) = validate::validate_placed_feature(&value) {
                skipped.push(format!("worldgen/placed_feature {id}: {why}"));
                continue;
            }
            if let Value::String(feature_id) = &value["feature"] {
                if !configured_ids.contains_key(feature_id) {
                    skipped.push(format!(
                        "worldgen/placed_feature {id}: unknown configured feature {feature_id}"
                    ));
                    continue;
                }
            }
            let mut feature = parse_direct(&value);
            match placed_ids.get(&id) {
                Some(&index) => {
                    feature.index = index;
                    placed[index as usize] = feature;
                }
                None => {
                    feature.index = placed.len() as u32;
                    placed_ids.insert(id.clone(), feature.index);
                    placed_id_list.push(id);
                    placed.push(feature);
                }
            }
        }
        // 3. Biome `features` lists (`BiomeGenerationSettings.features`),
        //    one list of placed-feature ids per decoration step, indexed
        //    by the set's overlaid biome registry — the order the synced
        //    `minecraft:worldgen/biome` registry sends with the packs
        //    installed.
        let biome_names = set.biome_names();
        let mut biome_features: Vec<Vec<Vec<String>>> =
            vec![Vec::new(); biome_names.len()];
        for (index, name) in biome_names.iter().enumerate() {
            let Some(json) = set.json("worldgen/biome", name) else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_str(json).unwrap();
            biome_features[index] = parse_biome_features(&value);
        }
        let mut registry = FeatureRegistry {
            configured,
            configured_ids,
            placed,
            placed_ids,
            placed_id_list,
            biome_features,
            biome_feature_words: Vec::new(),
            biome_feature_stride: 0,
            step_data: FxHashMap::default(),
            preset_biome_masks: FxHashMap::default(),
            skipped,
        };
        registry.rebuild_biome_feature_bits();
        // 4. `ChunkGenerator.featuresPerStep` for the three presets
        // The presets' parameter lists
        //    carry `mc_data::synced` biome ids; translate each to the
        //    overlaid registry's id (synced name → `set.biome_id`) so
        //    `features_of` indexes the overlaid `biome_features`. A
        //    biome reference to a placed feature a skipped pack entry
        //    never registered is dropped and reported (the feature the
        //    document meant is simply absent).
        let dangling: std::cell::RefCell<Vec<String>> =
            std::cell::RefCell::new(Vec::new());
        let synced = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced minecraft:worldgen/biome missing");
        for preset in ["overworld", "nether", "end"] {
            let source = BiomeSource::from_preset(preset);
            let possible: Vec<u16> = possible_biomes(&source)
                .into_iter()
                .map(|synced_id| {
                    let name = synced[synced_id as usize];
                    set.biome_id(name)
                        .unwrap_or_else(|| panic!("overlay biome registry lacks {name}"))
                })
                .collect();
            registry.rebuild_steps_for_preset_inner(preset, possible, &dangling);
        }
        registry.skipped.extend(dangling.take());
        registry
    }

    /// Rebuild `step_data` and `preset_biome_masks` for `preset` from the
    /// overlaid biome source's possible biomes (already in overlay biome id
    /// space), so decoration features unique to pack-added biomes are placed.
    pub(crate) fn rebuild_steps_for_preset(&mut self, preset: &'static str, possible: Vec<u16>) {
        let dangling: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        self.rebuild_steps_for_preset_inner(preset, possible, &dangling);
        for msg in dangling.into_inner() {
            if !self.skipped.contains(&msg) {
                self.skipped.push(msg);
            }
        }
    }

    fn rebuild_steps_for_preset_inner(
        &mut self,
        preset: &'static str,
        possible: Vec<u16>,
        dangling: &std::cell::RefCell<Vec<String>>,
    ) {
        let biome_features = &self.biome_features;
        let placed_ids = &self.placed_ids;
        let steps = build_features_per_step(
            &possible,
            |biome| {
                let ids = &biome_features[biome as usize];
                ids.iter()
                    .map(|step| {
                        step.iter()
                            .filter_map(|id| match placed_ids.get(id) {
                                Some(index) => Some(*index),
                                None => {
                                    dangling.borrow_mut().push(format!(
                                        "worldgen/biome: unregistered placed feature {id}"
                                    ));
                                    None
                                }
                            })
                            .collect()
                    })
                    .collect()
            },
            true,
        );
        let step_data = steps
            .into_iter()
            .enumerate()
            .map(|(step_idx, features)| {
                let index_mapping: FxHashMap<u32, u32> = features
                    .iter()
                    .enumerate()
                    .map(|(index, feature)| (*feature, index as u32))
                    .collect();
                let biome_positions = build_biome_step_positions(
                    biome_features,
                    placed_ids,
                    &index_mapping,
                    step_idx,
                );
                StepFeatureData {
                    features,
                    index_mapping,
                    biome_positions,
                }
            })
            .collect();
        self.step_data.insert(preset, step_data);
        self.preset_biome_masks
            .insert(preset, biomes_to_mask(&possible));
    }

    /// `Registry.get(id)` for `feature`.
    pub fn configured_by_id(&self, id: &str) -> Option<&ConfiguredFeature> {
        self.configured_ids.get(id).map(|index| &self.configured[*index as usize])
    }

    /// `Registry.get(id)` for `placed_feature`.
    pub fn placed_by_id(&self, id: &str) -> Option<&PlacedFeature> {
        self.placed_ids.get(id).map(|index| &self.placed[*index as usize])
    }

    /// `Registry.getValue(index)` for `placed_feature`.
    pub fn placed(&self, index: u32) -> &PlacedFeature {
        &self.placed[index as usize]
    }

    /// The registry id of a placed feature (`Registry.getKey(value)`), used by
    /// the feature trace (`trace.rs`).
    pub fn placed_id(&self, index: u32) -> &str {
        &self.placed_id_list[index as usize]
    }

    /// `BiomeGenerationSettings.features()`.
    pub fn biome_steps(&self, biome: u16) -> &[Vec<String>] {
        &self.biome_features[biome as usize]
    }

    fn rebuild_biome_feature_bits(&mut self) {
        let stride = self.placed.len().div_ceil(64).max(1);
        let mut words = vec![0u64; self.biome_features.len() * stride];
        for (biome_idx, steps) in self.biome_features.iter().enumerate() {
            let base = biome_idx * stride;
            for step in steps {
                for id in step {
                    if let Some(&placed_idx) = self.placed_ids.get(id) {
                        let pi = placed_idx as usize;
                        words[base + (pi >> 6)] |= 1u64 << (pi & 63);
                    }
                }
            }
        }
        self.biome_feature_stride = stride;
        self.biome_feature_words = words;
    }

    /// Precomputed bitmask of `possible_biomes` for `preset` (empty-overlay / vanilla path).
    #[inline]
    pub fn preset_possible_mask(&self, preset: &str) -> Option<&[u64]> {
        self.preset_biome_masks.get(preset).map(Vec::as_slice)
    }

    /// `BiomeGenerationSettings.hasFeature`:
    /// the placed feature appears in any step of the biome's lists.
    #[inline]
    pub fn biome_has_feature(&self, biome: u16, placed_index: u32) -> bool {
        let b = biome as usize;
        let pi = placed_index as usize;
        let word_idx = b * self.biome_feature_stride + (pi >> 6);
        self.biome_feature_words
            .get(word_idx)
            .is_some_and(|w| (*w & (1u64 << (pi & 63))) != 0)
    }

    /// `BiomeGenerationSettings.getBoneMealFeatures`
    /// every configured feature
    /// behind the biome's placed-feature lists (`PlacedFeature.getFeatures`,
    /// the configured feature plus its
    /// `getSubFeatures` chain) that carries
    /// `FeatureTags.CAN_SPAWN_FROM_BONE_MEAL`, in traversal order with
    /// duplicates kept (`Util.getRandom` weights them). Not memoized
    /// vanilla caches the list per `BiomeGenerationSettings`; the live
    /// growth paths call this once per bone-meal event.
    pub fn bone_meal_features(&self, biome: u16) -> Vec<&ConfiguredFeature> {
        // `feature.is(FeatureTags.CAN_SPAWN_FROM_BONE_MEAL)` — the tagged
        // entries as registry pointers (`ConfiguredRef::Id` resolves through
        // `configured_by_id`, so `PlacedFeature.getFeatures` refs compare by
        // identity against this small set).
        let tagged: Vec<&ConfiguredFeature> = configured_feature_tag("can_spawn_from_bone_meal")
            .iter()
            .filter_map(|id| self.configured_by_id(id))
            .collect();
        let mut out = Vec::new();
        for step in self.biome_steps(biome) {
            for placed_id in step {
                let Some(placed) = self.placed_by_id(placed_id) else {
                    continue;
                };
                for feature in placed.get_features(self) {
                    if tagged.iter().any(|t| std::ptr::eq(*t, feature)) {
                        out.push(feature);
                    }
                }
            }
        }
        out
    }

    /// `ChunkGenerator.featuresPerStep`.
    pub fn step_features(&self, preset: &str) -> &[StepFeatureData] {
        self.step_data
            .get(preset)
            .unwrap_or_else(|| panic!("no feature step data for preset {preset}"))
    }
}

/// The embedded `tags/worldgen/feature/<tag>` document
/// (`TagLoader` load of the vanilla pack; `worldgen/feature` is a
/// dynamic registry, so the synced `mc-data` tag tables do not cover it).
/// `tag` is the bare path (`"can_spawn_from_bone_meal"`). Values are plain
/// registry ids — the vanilla documents carry no nested `#tag` references.
pub fn configured_feature_tag(tag: &str) -> &'static [String] {
    static TAGS: LazyLock<FxHashMap<String, Vec<String>>> = LazyLock::new(|| {
        let mut out: FxHashMap<String, Vec<String>> = FxHashMap::default();
        for (id, json) in CONFIGURED_FEATURE_TAGS {
            let value: Value = serde_json::from_str(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            let ids = value["values"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            out.insert((*id).to_string(), ids);
        }
        out
    });
    let full = if tag.contains(':') {
        tag.to_string()
    } else {
        format!("minecraft:{tag}")
    };
    TAGS
        .get(&full)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// A biome document's `features` lists (`BiomeGenerationSettings.
/// features`): one list of
/// placed-feature ids per `GenerationStep.Decoration` step.
fn parse_biome_features(value: &serde_json::Value) -> Vec<Vec<String>> {
    value["features"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|step| {
                    step.as_array()
                        .map(|entries| {
                            entries
                                .iter()
                                .map(|e| e.as_str().unwrap().to_string())
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `RegistryDataLoader`-style pack override: read
/// `data/<ns>/worldgen/{feature,placed_feature,biome}` under
/// `pack` and apply each document to the in-memory registries built from
/// the embedded assets.  Entries whose id already exists replace it **in
/// place** (the registry index is part of `PlacedFeature.index`, and vanilla
/// keeps indices for replaced entries); ids not in the embedded data are
/// appended afterwards, sorted by id — the order `RegistryFileCodec` would
/// register them in.
#[allow(clippy::too_many_arguments)]
fn apply_pack_overrides(
    pack: &std::path::Path,
    configured: &mut Vec<ConfiguredFeature>,
    configured_ids: &mut FxHashMap<String, u32>,
    placed: &mut Vec<PlacedFeature>,
    placed_ids: &mut FxHashMap<String, u32>,
    placed_id_list: &mut Vec<String>,
    biome_features: &mut Vec<Vec<Vec<String>>>,
    skipped: &mut Vec<String>,
) {
    /// `(id, document)` pairs under `data/<ns>/worldgen/<dir>` across all
    /// namespaces in the pack; sorted by id (the registry file walk order).
    fn pack_entries(
        pack: &std::path::Path,
        dir: &str,
    ) -> Vec<(String, serde_json::Value)> {
        let mut out = Vec::new();
        let Ok(namespaces) = std::fs::read_dir(pack.join("data")) else {
            return out;
        };
        for ns in namespaces.flatten() {
            let ns_dir = ns.path().join("worldgen").join(dir);
            let Ok(entries) = std::fs::read_dir(&ns_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(text) = std::fs::read_to_string(&path) else { continue };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                out.push((
                    format!("{}:{stem}", ns.file_name().to_string_lossy()),
                    value,
                ));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    for (id, value) in pack_entries(pack, "feature") {
        // `RegistryDataLoader`: a `DataResult::Error` from the
        // element codec logs `Couldn't parse element` and the
        // entry is skipped — it must not reach the panic-based
        // parser (a pack is user data, not a porting invariant).
        let feature = match validate::validate_configured_feature(&value) {
            Ok(()) => ConfiguredFeature::parse(&value),
            Err(why) => {
                skipped.push(format!("worldgen/feature {id}: {why}"));
                continue;
            }
        };
        match configured_ids.get(&id) {
            Some(&index) => configured[index as usize] = feature,
            None => {
                configured_ids.insert(id, configured.len() as u32);
                configured.push(feature);
            }
        }
    }
    for (id, value) in pack_entries(pack, "placed_feature") {
        // Same log-and-skip for the placed layer, plus the
        // dangling-`Holder` guard: a placed feature whose
        // `feature` id was skipped above would panic at
        // decoration time (`ConfiguredRef::get`), so it is
        // dropped and reported instead.
        if let Err(why) = validate::validate_placed_feature(&value) {
            skipped.push(format!("worldgen/placed_feature {id}: {why}"));
            continue;
        }
        if let Value::String(feature_id) = &value["feature"] {
            if !configured_ids.contains_key(feature_id) {
                skipped.push(format!(
                    "worldgen/placed_feature {id}: unknown configured feature {feature_id}"
                ));
                continue;
            }
        }
        let mut feature = parse_direct(&value);
        match placed_ids.get(&id) {
            Some(&index) => {
                feature.index = index;
                placed[index as usize] = feature;
            }
            None => {
                feature.index = placed.len() as u32;
                placed_ids.insert(id.clone(), feature.index);
                placed_id_list.push(id);
                placed.push(feature);
            }
        }
    }
    // A pack `biome` document replaces the whole biome — for this registry
    // only the `features` lists matter; unknown biome ids (not in the synced
    // set) are ignored, the same as for embedded assets.
    for (id, value) in pack_entries(pack, "biome") {
        let Some(index) = mc_data::synced::biome_id(&id) else {
            continue;
        };
        let steps = parse_biome_features(&value);
        biome_features[index as usize] = steps;
    }
}

/// `BiomeSource.possibleBiomes()` — order matters
/// for `FeatureSorter`'s feature-index assignment:
/// * `MultiNoiseBiomeSource.collectPossibleBiomes` streams the parameter list
///   values in order, deduplicated;
/// * `TheEndBiomeSource` streams `end, highlands, midlands, islands, barrens`
fn build_biome_step_positions(
    biome_features: &[Vec<Vec<String>>],
    placed_ids: &FxHashMap<String, u32>,
    index_mapping: &FxHashMap<u32, u32>,
    step_idx: usize,
) -> Vec<Vec<u32>> {
    biome_features
        .iter()
        .map(|steps| {
            let Some(step) = steps.get(step_idx) else {
                return Vec::new();
            };
            let mut pos_list: Vec<u32> = step
                .iter()
                .filter_map(|id| {
                    let placed_idx = placed_ids.get(id)?;
                    index_mapping.get(placed_idx).copied()
                })
                .collect();
            pos_list.sort_unstable();
            pos_list.dedup();
            pos_list
        })
        .collect()
}

fn biomes_to_mask(biomes: &[u16]) -> Vec<u64> {
    let max_b = biomes.iter().copied().max().unwrap_or(0) as usize;
    let mut mask = vec![0u64; (max_b >> 6) + 1];
    for &b in biomes {
        let bi = b as usize;
        mask[bi >> 6] |= 1u64 << (bi & 63);
    }
    mask
}

pub fn possible_biomes(source: &BiomeSource) -> Vec<u16> {
    possible_biomes_with(&crate::worldgen_data::WorldgenData::Vanilla, source)
}

/// Same as [`possible_biomes`], resolving `TheEnd` biome names in `data`'s
/// overlaid biome id space (whereas `MultiNoise` built via `from_data` already
/// carries overlaid biome ids).
pub fn possible_biomes_with(
    data: &crate::worldgen_data::WorldgenData,
    source: &BiomeSource,
) -> Vec<u16> {
    match source {
        BiomeSource::MultiNoise(s) => {
            let mut seen = [0u64; 4];
            let mut overflow: Vec<u16> = Vec::new();
            let mut out = Vec::new();
            for (_, biome) in s.parameters().values() {
                let b = *biome as usize;
                let w = b >> 6;
                if w < seen.len() {
                    let bit = 1u64 << (b & 63);
                    if (seen[w] & bit) == 0 {
                        seen[w] |= bit;
                        out.push(*biome);
                    }
                } else if !overflow.contains(biome) {
                    overflow.push(*biome);
                    out.push(*biome);
                }
            }
            out
        }
        BiomeSource::TheEnd(_) => [
            "minecraft:the_end",
            "minecraft:end_highlands",
            "minecraft:end_midlands",
            "minecraft:small_end_islands",
            "minecraft:end_barrens",
        ]
        .into_iter()
        .filter_map(|name| data.biome_id_checked(name))
        .collect(),
    }
}
