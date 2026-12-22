//! `MultiNoiseBiomeSource` + `TheEndBiomeSource`

use serde_json::Value;

use crate::climate::{ParameterList, ParameterPoint, Sampler, TargetPoint};
use crate::density::FunctionContext;
use crate::overworld_biome_builder::{nether_parameter_list, overworld_parameter_list};
use crate::vanilla_assets::AssetTable;
use crate::worldgen_data::WorldgenData;

pub static MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST: AssetTable =
    AssetTable::new(|a| a.multi_noise_biome_source_parameter_list);
pub static WORLD_PRESET: AssetTable = AssetTable::new(|a| a.world_preset);
pub static DIMENSION: AssetTable = AssetTable::new(|a| a.dimension);
pub static CONFIGURED_CARVER: AssetTable = AssetTable::new(|a| a.configured_carver);
pub static BIOME: AssetTable = AssetTable::new(|a| a.biome);

fn lookup_asset(table: &'static [(&'static str, &'static str)], key: &str) -> &'static str {
    table
        .iter()
        .find(|(id, _)| *id == key)
        .map(|(_, body)| *body)
        .unwrap_or_else(|| panic!("unknown biome asset {key}"))
}

fn biome(name: &str) -> u16 {
    biome_id_for(name)
}
fn qualify(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}

/// Synced biome registry id for a `namespace:path` (or bare path) name
/// (`RegistryFileCodec` lookup of `minecraft:worldgen/biome`).
pub fn biome_id_for(name: &str) -> u16 {
    checked_biome_id(name).unwrap_or_else(|why| panic!("{why}"))
}

fn checked_biome_id(name: &str) -> Result<u16, String> {
    let id = qualify(name);
    mc_data::synced::biome_id(&id)
        .ok_or_else(|| format!("unknown biome {id} in minecraft:worldgen/biome"))
}

/// Embedded `dimension/<id>` JSON, `None` when absent.
pub fn dimension_json(id: &str) -> Option<&'static str> {
    let id = if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    };
    DIMENSION
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, body)| *body)
}

/// Embedded `worldgen/carver/<id>` JSON, `None` when absent.
pub fn configured_carver_json(id: &str) -> Option<&'static str> {
    let id = if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    };
    CONFIGURED_CARVER
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, body)| *body)
}

/// A biome's `carvers` id list from the embedded `worldgen/biome` JSON
/// the vanilla defaults a datapack may override (`BiomeGenerationSettings.
/// getCarvers`).
pub fn biome_carver_ids(name: &str) -> Vec<String> {
    let id = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    let json = lookup_asset(&BIOME, &id);
    let v: Value = serde_json::from_str(json).unwrap();
    // `BiomeGenerationSettings`'s carvers field is a `HolderSet`
    // codec (`ConfiguredWorldCarver.LIST_CODEC`): the JSON is either a
    // single id (the nether's `minecraft:nether_cave`, a direct
    // holder set of one) or a list of ids (the overworld biomes).
    match &v["carvers"] {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|c| c.as_str().map(str::to_string))
            .collect(),
        Value::String(s) => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// `Biome.ClimateSettings` subset used by `SurfaceSystem`/`SurfaceRules`:
/// `has_precipitation`, `temperature`, `temperature_modifier`
/// (`Biome.ClimateSettings.CODEC`).
#[derive(Clone, Copy, Debug)]
pub struct BiomeClimate {
    pub has_precipitation: bool,
    pub temperature: f32,
    /// `TemperatureModifier.FROZEN`.
    pub frozen: bool,
}

static BIOME_CLIMATES: std::sync::LazyLock<Box<[BiomeClimate]>> = std::sync::LazyLock::new(|| {
    let names = mc_data::synced::REGISTRIES
        .iter()
        .find(|(n, _)| *n == "minecraft:worldgen/biome")
        .map(|(_, entries)| *entries)
        .expect("synced minecraft:worldgen/biome missing");
    let mut out = vec![
        BiomeClimate {
            has_precipitation: true,
            temperature: 0.8,
            frozen: false,
        };
        names.len()
    ];
    for &(id, json) in BIOME {
        let Some(index) = mc_data::synced::biome_id(id) else {
            continue;
        };
        let v: Value = serde_json::from_str(json).unwrap();
        out[index as usize] = BiomeClimate {
            has_precipitation: v["has_precipitation"].as_bool().unwrap_or(true),
            temperature: v["temperature"].as_f64().unwrap_or(0.8) as f32,
            frozen: v["temperature_modifier"].as_str() == Some("frozen"),
        };
    }
    out.into_boxed_slice()
});

/// Per-biome climate by synced registry id.
pub fn biome_climates() -> &'static [BiomeClimate] {
    &BIOME_CLIMATES
}

/// Reverse lookup for a synced biome registry id.
pub fn biome_name(id: u16) -> &'static str {
    let names = mc_data::synced::REGISTRIES
        .iter()
        .find(|(n, _)| *n == "minecraft:worldgen/biome")
        .map(|(_, entries)| *entries)
        .expect("synced minecraft:worldgen/biome missing");
    names
        .get(id as usize)
        .copied()
        .unwrap_or_else(|| panic!("unknown biome id {id}"))
}

/// Noise-settings id used by each biome-source preset (`world_preset/normal.json`).
pub fn noise_settings_for_preset(preset: &str) -> &'static str {
    match normalize_preset(preset).expect("valid embedded preset") {
        "overworld" => "minecraft:overworld",
        "nether" => "minecraft:nether",
        "end" => "minecraft:end",
        other => panic!("unknown biome preset {other}"),
    }
}

fn normalize_preset(preset: &str) -> Result<&'static str, String> {
    let p = preset.strip_prefix("minecraft:").unwrap_or(preset);
    match p {
        "overworld" => Ok("overworld"),
        "nether" | "the_nether" => Ok("nether"),
        "end" | "the_end" => Ok("end"),
        _ => Err(format!("unknown biome preset {preset}")),
    }
}

/// `MultiNoiseBiomeSource`.
pub struct MultiNoiseBiomeSource {
    parameters: ParameterList<u16>,
    /// Verified only for the immutable vanilla registry. Overlays can give
    /// identically named biomes different lists and must never consult this.
    pub(crate) embedded_carver_row: std::cell::OnceCell<Option<u16>>,
}

impl MultiNoiseBiomeSource {
    /// `createFromList`.
    pub fn create_from_list(parameters: ParameterList<u16>) -> Self {
        Self { parameters, embedded_carver_row: std::cell::OnceCell::new() }
    }

    /// `createFromPreset` via
    /// `multi_noise_biome_source_parameter_list` (`Preset.OVERWORLD` / `NETHER`).
    pub fn create_from_preset(preset: &str) -> Result<Self, String> {
        let key = qualify(preset);
        let json = MULTI_NOISE_BIOME_SOURCE_PARAMETER_LIST
            .iter()
            .find(|(id, _)| *id == key)
            .map(|(_, body)| *body)
            .ok_or_else(|| {
                format!("worldgen/multi_noise_biome_source_parameter_list {key}: missing document")
            })?;
        let v: Value = serde_json::from_str(json).map_err(|e| {
            format!("worldgen/multi_noise_biome_source_parameter_list {key}: invalid JSON: {e}")
        })?;
        let inner = v
            .get("preset")
            .and_then(Value::as_str)
            .filter(|preset| !preset.is_empty())
            .ok_or_else(|| {
                format!("worldgen/multi_noise_biome_source_parameter_list {key}: preset: expected a non-empty string")
            })?;
        Ok(Self::create_from_list(parameter_list_for_preset(inner)?))
    }

    /// Direct `biomes` list form (`DIRECT_CODEC`).
    pub fn create_from_biomes_json(biomes: &Value) -> Result<Self, String> {
        Ok(Self::create_from_list(parse_biome_values(biomes, checked_biome_id)?))
    }

    /// `createFromList` with the overlay's biome ids (W11).
    pub fn create_from_biomes_json_with(
        data: &WorldgenData,
        biomes: &Value,
    ) -> Result<Self, String> {
        Ok(Self::create_from_list(parse_biome_values(biomes, |name| {
            data.biome_id_checked(name)
                .ok_or_else(|| format!("unknown biome {name} in minecraft:worldgen/biome"))
        })?))
    }

    /// `createFromPreset` under the overlay (W11): the
    /// `multi_noise_biome_source_parameter_list` document's inline `biomes`,
    /// or the vanilla list remapped to the overlay's biome ids.
    ///
    /// A document's `preset` names the next parameter-list entry (a bare name
    /// defaults to `minecraft:`, `Identifier.CODEC` at
    /// with `withDefaultNamespace` at;
    /// `Preset.CODEC` resolves it through `BY_NAME`), so the self-redirect
    /// check compares the qualified id — `overworld.json` shipping
    /// `{"preset": "overworld"}` is vanilla's own shape, not a cycle.
    pub fn create_from_preset_with(data: &WorldgenData, preset: &str) -> Result<Self, String> {
        let mut inner = qualify(preset);
        let mut visited = Vec::new();
        // Follow `preset` redirects (bounded); an inline `biomes` list wins.
        for _ in 0..8 {
            if visited.contains(&inner) {
                return Err(format!("preset: redirect cycle at {inner}"));
            }
            visited.push(inner.clone());
            let doc = format!("worldgen/multi_noise_biome_source_parameter_list {inner}");
            let Some(json) =
                data.layer_json("worldgen/multi_noise_biome_source_parameter_list", &inner)
            else {
                break;
            };
            let v: Value =
                serde_json::from_str(&json).map_err(|e| format!("{doc}: invalid JSON: {e}"))?;
            if let Some(biomes) = v.get("biomes") {
                let parameters = parse_biome_values(biomes, |name| {
                    data.biome_id_checked(name)
                        .ok_or_else(|| format!("unknown biome {name} in minecraft:worldgen/biome"))
                })
                .map_err(|why| format!("{doc}: {why}"))?;
                return Ok(Self::create_from_list(parameters));
            }
            let next = qualify(
                v.get("preset")
                    .and_then(Value::as_str)
                    .filter(|preset| !preset.is_empty())
                    .ok_or_else(|| format!("{doc}: preset: expected a non-empty string"))?,
            );
            if next == inner {
                if matches!(normalize_preset(&inner), Ok("overworld" | "nether")) {
                    break;
                }
                return Err(format!("{doc}: preset: redirect cycle at {inner}"));
            }
            inner = next;
        }
        // Vanilla list: build with the static ids, remap to the overlay.
        let list =
            parameter_list_for_preset(&inner).map_err(|why| format!("preset {inner}: {why}"))?;
        Ok(Self::create_from_list(remap_parameter_list(data, list)?))
    }

    pub fn parameters(&self) -> &ParameterList<u16> {
        &self.parameters
    }

    /// `getNoiseBiome(TargetPoint)`.
    pub fn get_noise_biome_target(&self, target: TargetPoint) -> u16 {
        self.parameters.find_value(target)
    }

    /// `getNoiseBiome(quartX, quartY, quartZ, sampler)`.
    pub fn get_noise_biome(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
        sampler: &Sampler,
    ) -> u16 {
        self.get_noise_biome_target(sampler.sample(quart_x, quart_y, quart_z))
    }
}

/// `Climate.ParameterList.codec`: a non-empty list
/// of `{parameters, biome}` records, with both fields decoded at load.
fn parse_biome_values(
    biomes: &Value,
    resolve: impl Fn(&str) -> Result<u16, String>,
) -> Result<ParameterList<u16>, String> {
    let arr = biomes
        .as_array()
        .ok_or_else(|| format!("biomes: expected an array, got {biomes}"))?;
    if arr.is_empty() {
        return Err("biomes: list must have contents".to_string());
    }
    let mut values = Vec::with_capacity(arr.len());
    for (i, entry) in arr.iter().enumerate() {
        if !entry.is_object() {
            return Err(format!("biomes[{i}]: expected an object, got {entry}"));
        }
        let point = ParameterPoint::from_json(&entry["parameters"])
            .map_err(|why| format!("biomes[{i}].{why}"))?;
        let name = entry["biome"]
            .as_str()
            .ok_or_else(|| format!("biomes[{i}].biome: expected a string"))?;
        let id = resolve(name).map_err(|why| format!("biomes[{i}].biome: {why}"))?;
        values.push((point, id));
    }
    Ok(ParameterList::new(values))
}

/// Remap a vanilla-id parameter list to the overlay's biome ids (by name).
fn remap_parameter_list(
    data: &WorldgenData,
    list: ParameterList<u16>,
) -> Result<ParameterList<u16>, String> {
    let mut values = Vec::with_capacity(list.values().len());
    for &(point, id) in list.values() {
        let name = crate::biome_source::biome_name(id);
        let id = data
            .biome_id_checked(name)
            .ok_or_else(|| format!("biomes: unknown biome {name} in minecraft:worldgen/biome"))?;
        values.push((point, id));
    }
    Ok(ParameterList::new(values))
}

fn parameter_list_for_preset(preset: &str) -> Result<ParameterList<u16>, String> {
    use crate::climate::ParameterIndex;
    use std::sync::{Arc, LazyLock};

    // Never share inline lists or remapped datapack IDs across worlds.
    static OVERWORLD: LazyLock<Arc<ParameterIndex<u16>>> =
        LazyLock::new(|| overworld_parameter_list().into_index());
    static NETHER: LazyLock<Arc<ParameterIndex<u16>>> =
        LazyLock::new(|| nether_parameter_list().into_index());
    match normalize_preset(preset)? {
        "overworld" => Ok(ParameterList::from_index(&OVERWORLD)),
        "nether" => Ok(ParameterList::from_index(&NETHER)),
        other => Err(format!("multi-noise preset {other} is not a ParameterList")),
    }
}

/// `TheEndBiomeSource`.
pub struct TheEndBiomeSource {
    end: u16,
    highlands: u16,
    midlands: u16,
    islands: u16,
    barrens: u16,
}

impl TheEndBiomeSource {
    pub fn create() -> Self {
        Self {
            end: biome("minecraft:the_end"),
            highlands: biome("minecraft:end_highlands"),
            midlands: biome("minecraft:end_midlands"),
            islands: biome("minecraft:small_end_islands"),
            barrens: biome("minecraft:end_barrens"),
        }
    }

    /// `TheEndBiomeSource.create` with the overlay's biome ids (W11).
    pub fn create_with(data: &WorldgenData) -> Self {
        Self {
            end: data.biome_id("minecraft:the_end"),
            highlands: data.biome_id("minecraft:end_highlands"),
            midlands: data.biome_id("minecraft:end_midlands"),
            islands: data.biome_id("minecraft:small_end_islands"),
            barrens: data.biome_id("minecraft:end_barrens"),
        }
    }

    /// `TheEndBiomeSource.getNoiseBiome`.
    pub fn get_noise_biome(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
        sampler: &Sampler,
    ) -> u16 {
        let block_x = quart_x << 2;
        let block_y = quart_y << 2;
        let block_z = quart_z << 2;
        let chunk_x = block_x >> 4;
        let chunk_z = block_z >> 4;
        // `(long)chunkX * chunkX`.
        if (chunk_x as i64) * (chunk_x as i64) + (chunk_z as i64) * (chunk_z as i64) <= 4096 {
            return self.end;
        }
        let weird_block_x = ((block_x >> 4) * 2 + 1) * 8;
        let weird_block_z = ((block_z >> 4) * 2 + 1) * 8;
        let height_value =
            sampler
                .erosion
                .compute(FunctionContext::new(weird_block_x, block_y, weird_block_z));
        if height_value > 0.25 {
            self.highlands
        } else if height_value >= -0.0625 {
            self.midlands
        } else if height_value < -0.21875 {
            self.islands
        } else {
            self.barrens
        }
    }
}

/// Either multi-noise (overworld/nether) or The End.
pub enum BiomeSource {
    MultiNoise(MultiNoiseBiomeSource),
    TheEnd(TheEndBiomeSource),
}

impl BiomeSource {
    /// Preset form: `minecraft:overworld` / `minecraft:nether` / `minecraft:end`.
    pub fn from_preset(preset: &str) -> Self {
        match normalize_preset(preset).expect("valid embedded preset") {
            "end" => BiomeSource::TheEnd(TheEndBiomeSource::create()),
            _ => BiomeSource::MultiNoise(
                MultiNoiseBiomeSource::create_from_preset(preset)
                    .expect("valid embedded parameter list"),
            ),
        }
    }

    /// Shallow clone sharing immutable RTree parameter data with a fresh `None` tie-break cursor.
    pub(crate) fn clone_fresh_cursor(&self) -> Self {
        match self {
            BiomeSource::MultiNoise(m) => BiomeSource::MultiNoise(MultiNoiseBiomeSource {
                parameters: m.parameters.clone_fresh(),
                embedded_carver_row: std::cell::OnceCell::new(),
            }),
            BiomeSource::TheEnd(e) => BiomeSource::TheEnd(TheEndBiomeSource {
                end: e.end,
                highlands: e.highlands,
                midlands: e.midlands,
                islands: e.islands,
                barrens: e.barrens,
            }),
        }
    }

    /// Load the biome source embedded for a dimension (`assets/dimension/*.json`).
    pub fn from_dimension(dimension: &str) -> Self {
        let key = qualify(dimension);
        let v: Value = serde_json::from_str(lookup_asset(&DIMENSION, &key))
            .expect("valid embedded dimension JSON");
        Self::from_biome_source_json(&v["generator"]["biome_source"])
            .expect("valid embedded biome source")
    }

    /// Same sources via `world_preset/normal.json` (`assets/worldgen/world_preset`).
    pub fn from_world_preset(dimension: &str) -> Self {
        let key = qualify(dimension);
        let v: Value = serde_json::from_str(lookup_asset(&WORLD_PRESET, "minecraft:normal"))
            .expect("valid embedded world preset JSON");
        Self::from_biome_source_json(&v["dimensions"][key]["generator"]["biome_source"])
            .expect("valid embedded biome source")
    }

    /// `BiomeSource.CODEC` dispatch and the
    /// multi-noise source's direct/preset codecs.
    pub fn from_biome_source_json(v: &Value) -> Result<Self, String> {
        let ty = v["type"].as_str().unwrap_or("");
        if ty.ends_with("the_end") {
            return Ok(BiomeSource::TheEnd(TheEndBiomeSource::create()));
        }
        if let Some(preset) = v.get("preset") {
            let preset = preset
                .as_str()
                .ok_or_else(|| "preset: expected a string".to_string())?;
            return Ok(BiomeSource::MultiNoise(
                MultiNoiseBiomeSource::create_from_preset(preset)?,
            ));
        }
        if let Some(biomes) = v.get("biomes") {
            return Ok(BiomeSource::MultiNoise(
                MultiNoiseBiomeSource::create_from_biomes_json(biomes)?,
            ));
        }
        Err(format!("expected a preset string or biomes array, got {v}"))
    }

    /// The biome source of a dimension under the runtime data (W11): the
    /// merged `dimension/<preset>` document's `generator.biome_source`.
    /// Vanilla delegates to [`Self::from_preset`]. Overlaid documents have
    /// already been decoded by `Overlay::from_set`, so this constructor keeps
    /// its infallible signature for generator assembly.
    pub fn from_data(data: &WorldgenData, preset: &str) -> Self {
        match data {
            WorldgenData::Vanilla => Self::from_preset(preset),
            WorldgenData::Overlaid(_) => {
                let dim = crate::worldgen_data::preset_domain(preset);
                let doc = data
                    .dimension_json(dim)
                    .unwrap_or_else(|| panic!("no dimension document for {dim}"));
                let v: Value = serde_json::from_str(&doc).expect("validated dimension JSON");
                Self::from_biome_source_json_with(data, &v["generator"]["biome_source"])
                    .unwrap_or_else(|why| panic!("dimension {dim}: {why}"))
            }
        }
    }

    /// `from_biome_source_json` with the overlay's biome ids (W11).
    ///
    /// `MultiNoiseBiomeSource.CODEC` is `Codec.mapEither(DIRECT_CODEC,
    /// PRESET_CODEC)`: either-map
    /// decoding keeps the first successful side, so a valid `biomes` list
    /// wins even when the `preset` field is present (the old field order let
    /// a poisoned `preset` reject the document). `PRESET_CODEC` is a
    /// `RegistryCodecs.holder` with `allowInline = true`
    /// so
    /// `preset` is an id string or an inline
    /// `MultiNoiseBiomeSourceParameterList` document
    pub fn from_biome_source_json_with(data: &WorldgenData, v: &Value) -> Result<Self, String> {
        let ty = v["type"].as_str().unwrap_or("");
        if ty.ends_with("the_end") {
            return Ok(BiomeSource::TheEnd(TheEndBiomeSource::create_with(data)));
        }
        let mut biomes_error = None;
        if let Some(biomes) = v.get("biomes") {
            match MultiNoiseBiomeSource::create_from_biomes_json_with(data, biomes) {
                Ok(source) => return Ok(BiomeSource::MultiNoise(source)),
                Err(why) => biomes_error = Some(why),
            }
        }
        match v.get("preset") {
            Some(Value::String(preset)) => Ok(BiomeSource::MultiNoise(
                MultiNoiseBiomeSource::create_from_preset_with(data, preset)?,
            )),
            Some(preset @ Value::Object(_)) => {
                // Inline `MultiNoiseBiomeSourceParameterList.DIRECT_CODEC`
                // the
                // `preset` names a built-in list, whose biome entries are the
                // built-in ones (not a registry document lookup).
                let preset = preset
                    .get("preset")
                    .and_then(Value::as_str)
                    .filter(|preset| !preset.is_empty())
                    .ok_or_else(|| {
                        "preset: inline parameter list: expected a non-empty preset string"
                            .to_string()
                    })?;
                let list = parameter_list_for_preset(preset)
                    .map_err(|why| format!("preset: inline parameter list: {why}"))?;
                Ok(BiomeSource::MultiNoise(MultiNoiseBiomeSource::create_from_list(
                    remap_parameter_list(data, list)?,
                )))
            }
            Some(_) => Err("preset: expected a string or inline parameter list".to_string()),
            None => Err(biomes_error
                .unwrap_or_else(|| format!("expected a preset string or biomes array, got {v}"))),
        }
    }

    /// `BiomeResolver.getNoiseBiome`.
    pub fn get_noise_biome(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
        sampler: &Sampler,
    ) -> u16 {
        match self {
            BiomeSource::MultiNoise(s) => s.get_noise_biome(quart_x, quart_y, quart_z, sampler),
            BiomeSource::TheEnd(s) => s.get_noise_biome(quart_x, quart_y, quart_z, sampler),
        }
    }

    /// `getNoiseBiome(TargetPoint)` over either source flavour. The
    /// multi-noise arm is the only one with a sampled target meaning;
    /// The End probes never take the parallel sampled-target path (they
    /// stay on the serial scalar fallback), so they have no target here.
    pub(crate) fn get_noise_biome_target(&self, target: TargetPoint) -> u16 {
        match self {
            BiomeSource::MultiNoise(s) => s.get_noise_biome_target(target),
            BiomeSource::TheEnd(_) => {
                unreachable!("The End has no sampled TargetPoint biome lookup")
            }
        }
    }

    /// Segment form of [`Self::get_noise_biome`] over one quart row at a
    /// fixed `quart_y` (`probes.len() <= 16`): `out[i]` is exactly
    /// `get_noise_biome(probes[i].0, quart_y, probes[i].1, sampler)`.
    /// Only a full 16-probe multi-noise segment takes the batched climate
    /// path (its targets resolve through the parameter list in probe
    /// order, so the RTree warm-start sees the scalar lookup sequence);
    /// The End probes, short segments and any sampler graph the batch
    /// evaluator declines go through the original scalar
    /// [`Self::get_noise_biome`] (direct scalar `Sampler::sample` inside
    /// [`Sampler::sample_segment`] for declined multi-noise graphs).
    pub(crate) fn get_noise_biomes_segment(
        &self,
        sampler: &Sampler,
        quart_y: i32,
        probes: &[(i32, i32)],
        out: &mut [u16],
    ) {
        debug_assert!(!probes.is_empty() && probes.len() <= 16);
        debug_assert_eq!(out.len(), probes.len());
        if probes.len() == 16 {
            if let BiomeSource::MultiNoise(s) = self {
                let zero = TargetPoint {
                    temperature: 0,
                    humidity: 0,
                    continentalness: 0,
                    erosion: 0,
                    depth: 0,
                    weirdness: 0,
                };
                let mut targets = [zero; 16];
                sampler.sample_segment(quart_y, probes, &mut targets);
                for (lane, target) in targets.iter().enumerate() {
                    out[lane] = s.get_noise_biome_target(*target);
                }
                return;
            }
        }
        for (lane, &(quart_x, quart_z)) in probes.iter().enumerate() {
            out[lane] = self.get_noise_biome(quart_x, quart_y, quart_z, sampler);
        }
    }

    /// `BiomeSource.findClosestBiome3d`: the first noise sample, in the
    /// order of `BlockPos.spiralAround(ZERO, r, EAST, SOUTH)` over a `sample_h` column grid out to
    /// `search_radius`, and within a column in `Mth.outFromOrigin` Y order over `sample_v`, whose
    /// biome `allowed` accepts. `min_y`/`max_y` are the level's `getMinY()`/`getMaxY()`
    /// (`getMaxY()` inclusive). Returns the sampled block position and the biome id.
    #[allow(clippy::too_many_arguments)]
    pub fn find_closest_biome_3d(
        &self,
        origin: (i32, i32, i32),
        search_radius: i32,
        sample_h: i32,
        sample_v: i32,
        min_y: i32,
        max_y: i32,
        allowed: &dyn Fn(u16) -> bool,
        sampler: &Sampler,
    ) -> Option<((i32, i32, i32), u16)> {
        // `Math.floorDiv(searchRadius, sampleResolutionHorizontal)` (positive divisor).
        let sample_radius = search_radius.div_euclid(sample_h);
        let sample_ys = out_from_origin(origin.1, min_y + 1, max_y + 1, sample_v);
        // `BlockPos.spiralAround`: the centre, then rings walked east,
        // south, west, north with leg lengths 1,1,2,2,…,r,r (the same walk as `forcer.rs`).
        const DIRS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];
        let legs = 4 * sample_radius;
        let (mut col_x, mut col_z) = (0i32, 1i32);
        let (mut leg, mut leg_size, mut leg_index) = (-1i32, 0i32, 0i32);
        loop {
            let (dx, dz) = DIRS[((leg + 4) % 4) as usize];
            col_x += dx;
            col_z += dz;
            if leg_index >= leg_size {
                if leg >= legs {
                    break;
                }
                leg += 1;
                leg_index = 0;
                leg_size = leg / 2 + 1;
            }
            leg_index += 1;
            let block_x = origin.0 + col_x * sample_h;
            let block_z = origin.2 + col_z * sample_h;
            let (qx, qz) = (block_x >> 2, block_z >> 2); // `QuartPos.fromBlock`
            for &block_y in &sample_ys {
                let biome = self.get_noise_biome(qx, block_y >> 2, qz, sampler);
                if allowed(biome) {
                    return Some(((block_x, block_y, block_z), biome));
                }
            }
        }
        None
    }

    pub fn get_noise_biome_name(
        &self,
        quart_x: i32,
        quart_y: i32,
        quart_z: i32,
        sampler: &Sampler,
    ) -> &'static str {
        biome_name(self.get_noise_biome(quart_x, quart_y, quart_z, sampler))
    }
}

/// `Mth.outFromOrigin(origin, lower, upper, step)`: the origin (clamped to
/// `[lower, upper]`), then alternately below and above it in `step` strides while in range.
fn out_from_origin(origin: i32, lower: i32, upper: i32, step: i32) -> Vec<i32> {
    let origin = origin.clamp(lower, upper);
    let mut out = Vec::new();
    let mut cursor = origin;
    loop {
        let dist = (origin - cursor).abs();
        if !(origin - dist >= lower || origin + dist <= upper) {
            break;
        }
        out.push(cursor);
        let prev_negative = cursor <= origin;
        let can_move_positive = origin + dist + step <= upper;
        let mut next = origin + dist + step;
        if !prev_negative || !can_move_positive {
            let attempted = origin - dist - if prev_negative { step } else { 0 };
            if attempted >= lower {
                next = attempted;
            }
        }
        cursor = next;
    }
    out
}

/// Every embedded `worldgen/biome` id (`minecraft:<path>`).
pub fn biome_ids() -> Vec<&'static str> {
    BIOME.iter().map(|(id, _)| *id).collect()
}
