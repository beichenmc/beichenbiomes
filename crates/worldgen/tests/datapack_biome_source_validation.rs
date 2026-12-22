//! Biome-source and `spawn_target` datapack documents decode exactly what
//! vanilla 26.3 accepts, and a malformed one is a LOAD error naming the
//! document and field, never a panic on the boot path (round-3 audit
//! BMC-58 follow-up).
//!
//! Vanilla's codecs are the reference:
//! * `BiomeSources.bootstrap` registers `fixed`, `multi_noise`, `checkerboard`
//!   and `the_end` (`BiomeSources`); only `multi_noise`/`the_end`
//!   are implemented here. A custom dimension's source is not generation
//!   input (`preset_for` maps every dimension to a preset domain,
//!   `server.rs:73-79`) and is skipped; the three preset-domain documents are
//!   re-read by `BiomeSource::from_data`, so an unimplemented source there is
//!   a load error instead of a boot panic.
//! * `MultiNoiseBiomeSource.CODEC` is `Codec.mapEither(DIRECT_CODEC,
//!   PRESET_CODEC)` (`MultiNoiseBiomeSource`): the first
//!   successful side wins.
//! * `PRESET_CODEC` is a `RegistryCodecs.holder` with `allowInline = true`
//!   (`RegistryCodecs`, `RegistryFileCodec`).
//! * `Preset.CODEC` resolves a bare `preset` name through `BY_NAME`
//!   (`Identifier`,
//!   `MultiNoiseBiomeSourceParameterList`).
//! * `spawn_target` is required and is a list of density-function ->
//!   `Climate.Parameter` maps (`NoiseGeneratorSettings`,
//!   `SpawnTargetPoint`).

use std::path::{Path, PathBuf};

use mc_worldgen::worldgen_data::WorldgenData;
use serde_json::{Value, json};

/// Write a pack with `pack.mcmeta` and the given `data/...` documents; the
/// directory is recreated so a rerun never sees stale files.
fn pack(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("datapack_biome_source_validation")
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
        std::fs::write(&path, body).expect("document");
    }
    dir
}

fn dimension(source: Value) -> String {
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

fn parameters() -> Value {
    json!({
        "temperature": 0.0,
        "humidity": 0.0,
        "continentalness": 0.0,
        "erosion": 0.0,
        "depth": 0.0,
        "weirdness": 0.0,
        "offset": 0.0
    })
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

/// Decode a pack dimension's `generator.biome_source` and return the
/// multi-noise parameter count.
fn decoded_multi_noise_entries(data: &WorldgenData, id: &str) -> usize {
    let json = data.dimension_json(id).expect("dimension document");
    let v: Value = serde_json::from_str(&json).expect("dimension JSON");
    match mc_worldgen::biome_source::BiomeSource::from_biome_source_json_with(
        data,
        &v["generator"]["biome_source"],
    )
    .expect("biome source decodes")
    {
        mc_worldgen::biome_source::BiomeSource::MultiNoise(source) => {
            source.parameters().values().len()
        }
        mc_worldgen::biome_source::BiomeSource::TheEnd(_) => {
            panic!("expected a multi-noise source")
        }
    }
}

fn overworld_noise_settings() -> Value {
    let base = mc_worldgen::random_state::noise_settings_json("minecraft:overworld")
        .expect("embedded overworld noise settings");
    serde_json::from_str(base).expect("embedded noise settings JSON")
}

/// A pack dimension with a vanilla `fixed`/`checkerboard` biome source
/// (`BiomeSources`) is not generation input — `preset_for` maps
/// every dimension to a preset domain (`server.rs:73-79`) — so the load
/// accepts it, exactly like vanilla's registry load.
#[test]
fn unsupported_biome_source_types_do_not_fail_the_load() {
    let fixed = json!({
        "type": "minecraft:overworld",
        "generator": {
            "type": "minecraft:noise",
            "biome_source": {"type": "minecraft:fixed", "biome": "minecraft:plains"},
            "settings": "minecraft:overworld"
        }
    })
    .to_string();
    let checkerboard = json!({
        "type": "minecraft:overworld",
        "generator": {
            "type": "minecraft:noise",
            "biome_source": {
                "type": "minecraft:checkerboard",
                "biomes": ["minecraft:plains", "minecraft:desert"]
            },
            "settings": "minecraft:overworld"
        }
    })
    .to_string();
    let dir = pack(
        "unsupported_sources",
        &[
            ("data/mypack/dimension/sky.json", fixed.as_str()),
            ("data/mypack/dimension/board.json", checkerboard.as_str()),
        ],
    );
    let data = WorldgenData::load(&[dir])
        .expect("vanilla accepts a fixed/checkerboard source in a dimension document");
    // Generation still reads the preset domains, never those documents.
    assert!(matches!(
        mc_worldgen::biome_source::BiomeSource::from_data(&data, "overworld"),
        mc_worldgen::biome_source::BiomeSource::MultiNoise(_)
    ));
}

/// The three preset-domain dimension documents are live generation input
/// (`BiomeSource::from_data` re-reads `dimension/<preset>`), so a vanilla
/// `fixed`/`checkerboard` source there has no implementation: the load
/// reports the document and field instead of letting
/// `NoiseChunkGenerator::from_data` panic at boot.
#[test]
fn preset_domain_dimension_with_an_unimplemented_source_is_a_load_error() {
    let fixed = json!({
        "type": "minecraft:overworld",
        "generator": {
            "type": "minecraft:noise",
            "biome_source": {"type": "minecraft:fixed", "biome": "minecraft:plains"},
            "settings": "minecraft:overworld"
        }
    })
    .to_string();
    let err = load_error(
        "preset_domain_fixed",
        &[("data/minecraft/dimension/overworld.json", fixed.as_str())],
        "dimension minecraft:overworld",
        "generator.biome_source",
    );
    assert!(
        err.contains("minecraft:fixed"),
        "error names the source type: {err}"
    );
    let checkerboard = json!({
        "type": "minecraft:the_end",
        "generator": {
            "type": "minecraft:noise",
            "biome_source": {
                "type": "minecraft:checkerboard",
                "biomes": ["minecraft:plains", "minecraft:desert"]
            },
            "settings": "minecraft:the_end"
        }
    })
    .to_string();
    let err = load_error(
        "preset_domain_checkerboard",
        &[(
            "data/minecraft/dimension/the_end.json",
            checkerboard.as_str(),
        )],
        "dimension minecraft:the_end",
        "generator.biome_source",
    );
    assert!(
        err.contains("minecraft:checkerboard"),
        "error names the source type: {err}"
    );
    // `NoiseChunkGenerator::from_data` reads the source even when the
    // document's generator type is not a noise generator.
    let flat = json!({
        "type": "minecraft:the_nether",
        "generator": {
            "type": "minecraft:flat",
            "biome_source": {"type": "minecraft:fixed", "biome": "minecraft:nether_wastes"}
        }
    })
    .to_string();
    let err = load_error(
        "preset_domain_flat",
        &[("data/minecraft/dimension/the_nether.json", flat.as_str())],
        "dimension minecraft:the_nether",
        "generator.biome_source",
    );
    assert!(
        err.contains("minecraft:fixed"),
        "error names the source type: {err}"
    );
}

/// `overworld.json` shipping `{"preset": "overworld"}` is vanilla's own
/// shape (`Identifier.CODEC` fills the namespace,
/// `Identifier`): the self-redirect check compares qualified
/// ids, so it is not a cycle.
#[test]
fn parameter_list_bare_preset_naming_itself_is_not_a_cycle() {
    let dir = pack(
        "bare_preset_override",
        &[(
            "data/minecraft/worldgen/multi_noise_biome_source_parameter_list/overworld.json",
            r#"{"preset": "overworld"}"#,
        )],
    );
    let data = WorldgenData::load(&[dir])
        .expect("a bare `preset` naming the document's own id is vanilla's overworld.json");
    let source = mc_worldgen::biome_source::MultiNoiseBiomeSource::create_from_preset_with(
        &data,
        "overworld",
    )
    .expect("the built-in overworld list decodes");
    assert!(
        source.parameters().values().len() > 1,
        "the overworld parameter list, not an empty list"
    );
}

/// `MultiNoiseBiomeSource.CODEC` is `Codec.mapEither(DIRECT_CODEC,
/// PRESET_CODEC)` (`MultiNoiseBiomeSource`): a valid `biomes`
/// list wins even when `preset` is present but not a string.
#[test]
fn dimension_biomes_win_over_a_poisoned_preset() {
    let doc = dimension(json!({
        "type": "minecraft:multi_noise",
        "preset": null,
        "biomes": [{"parameters": parameters(), "biome": "minecraft:plains"}]
    }));
    let dir = pack(
        "biomes_win_null_preset",
        &[(
            "data/minecraft/dimension/test/biomes_win_null_preset.json",
            doc.as_str(),
        )],
    );
    let data =
        WorldgenData::load(&[dir]).expect("the direct `biomes` codec wins over a null preset");
    assert_eq!(
        decoded_multi_noise_entries(&data, "minecraft:test/biomes_win_null_preset"),
        1
    );
}

/// The either-map order also decides semantics for valid fields: the direct
/// `biomes` list wins over a valid preset string.
#[test]
fn dimension_biomes_win_over_a_valid_preset_string() {
    let doc = dimension(json!({
        "type": "minecraft:multi_noise",
        "preset": "minecraft:nether",
        "biomes": [{"parameters": parameters(), "biome": "minecraft:plains"}]
    }));
    let dir = pack(
        "biomes_win_valid_preset",
        &[(
            "data/minecraft/dimension/test/biomes_win_valid_preset.json",
            doc.as_str(),
        )],
    );
    let data = WorldgenData::load(&[dir]).expect("both sides decode");
    assert_eq!(
        decoded_multi_noise_entries(&data, "minecraft:test/biomes_win_valid_preset"),
        1,
        "the direct list (1 entry) wins over the 5-entry nether preset"
    );
}

/// `PRESET_CODEC` is `RegistryCodecs.holder` with `allowInline = true`
/// (`RegistryCodecs`, `RegistryFileCodec`), so an
/// inline `MultiNoiseBiomeSourceParameterList` document is a valid `preset`
/// value.
#[test]
fn dimension_inline_preset_parameter_list_is_accepted() {
    let doc = dimension(json!({
        "type": "minecraft:multi_noise",
        "preset": {"preset": "minecraft:overworld"}
    }));
    let dir = pack(
        "inline_preset",
        &[(
            "data/minecraft/dimension/test/inline_preset.json",
            doc.as_str(),
        )],
    );
    let data = WorldgenData::load(&[dir])
        .expect("an inline parameter-list document decodes (allowInline)");
    assert!(
        decoded_multi_noise_entries(&data, "minecraft:test/inline_preset") > 1,
        "the built-in overworld list"
    );
}

/// `spawn_target` is required and decodes at load
/// (`NoiseGeneratorSettings`): an out-of-range interval is a datapack
/// error naming the document and field, not a panic inside `Server::new`.
#[test]
fn spawn_target_out_of_range_is_a_load_error() {
    let mut doc = overworld_noise_settings();
    doc["spawn_target"] = json!([{"minecraft:overworld/temperature": [3.0, 4.0]}]);
    let body = doc.to_string();
    let err = load_error(
        "spawn_target_range",
        &[(
            "data/minecraft/worldgen/noise_settings/overworld.json",
            body.as_str(),
        )],
        "worldgen/noise_settings minecraft:overworld",
        "spawn_target",
    );
    assert!(err.contains("temperature"), "error names the axis: {err}");
    assert!(
        err.contains("[-2, 2]"),
        "error names the codec range: {err}"
    );
}

/// A valid override is consumed by the runtime `RandomState` (no panic on
/// the `set_initial_spawn` path).
#[test]
fn spawn_target_override_loads_and_decodes() {
    let mut doc = overworld_noise_settings();
    doc["spawn_target"] = json!([{
        "minecraft:overworld/continents": [-0.11, 1.0],
        "minecraft:overworld/erosion": [-1.0, 1.0],
        "minecraft:overworld/ridges": [-1.0, -0.16],
        "minecraft:overworld/temperature": [-1.0, 1.0],
        "minecraft:overworld/vegetation": [-1.0, 1.0]
    }]);
    let body = doc.to_string();
    let dir = pack(
        "spawn_target_valid",
        &[(
            "data/minecraft/worldgen/noise_settings/overworld.json",
            body.as_str(),
        )],
    );
    let data = WorldgenData::load(&[dir]).expect("a valid spawn_target decodes at load");
    let rs = mc_worldgen::random_state::RandomState::from_data(&data, "minecraft:overworld", 0);
    assert_eq!(rs.spawn_target().len(), 1, "the pack spawn_target is live");
}
