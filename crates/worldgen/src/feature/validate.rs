//! Codec-shape validation for datapack worldgen documents
//! (`RegistryDataLoader`/`RegistryData` element decode).
//!
//! The parsers in [`super`] are panic-on-error by porting convention (the
//! embedded vanilla assets are always well-formed, so a panic means a bad
//! port, not bad data).  A datapack is user-supplied data, and vanilla
//! 26.1.2 does **not** tolerate a bad element: `RegistryDataLoader` records
//! every element error and then throws
//! `ReportedException("Failed to load registries due to errors")`
//! (`RegistryDataLoader`), so the server refuses to start
//! ("Failed to load datapacks, can't proceed with server load").
//!
//! **Deliberate divergence:** instead of refusing to start, a pack document
//! that fails these checks is skipped and reported
//! (`FeatureRegistry::skipped()`), because the pinned terrain packs are
//! built for a newer game version and a server that runs with the loadable
//! subset beats a server that does not run — while the WARN log keeps the
//! loss visible.  Structural references (an unknown biome in a dimension /
//! parameter-list document) still hard-fail at startup
//! (`worldgen_data.rs`), which is parity with vanilla's refusal.  The
//! divergence ends with the 26.2 upgrade wave, when the packs load
//! natively and nothing is skipped.
//!
//! Because the workspace release profile sets `panic = "abort"`, a panic
//! inside a pack document parse would kill the whole server — so pack
//! entries go through a `Result`-based pre-check that mirrors the
//! *acceptance criteria* of the same codec fields the parsers read,
//! before the panic-based parser runs.  Validation is intentionally
//! conservative: it rejects only documents it can prove the codec rejects
//! (unsupported dispatch types, unresolvable block names, properties the
//! block does not have, a geode crack offset that is not an integer in
//! `[0,10]`).  Anything ambiguous is let through to the parser, which
//! stays the authority.

use mc_data::block::Block;
use serde_json::Value;
/// `Feature.DIRECT_CODEC` dispatch types with a `ConfiguredFeature::parse`
/// arm — the mirror of the `match` in
/// `crate::feature::config::ConfiguredFeature::parse`.  A pack `type`
/// outside this set is exactly the `unimplemented configured_feature type`
/// reject the parser would panic on.
///
/// **Maintain in sync with that match.**
pub const CONFIGURED_FEATURE_TYPES: &[&str] = &[
    "minecraft:bamboo",
    "minecraft:basalt_columns",
    "minecraft:basalt_pillar",
    "minecraft:block_blob",
    "minecraft:block_column",
    "minecraft:block_pile",
    "minecraft:blue_ice",
    "minecraft:bonus_chest",
    "minecraft:chorus_plant",
    "minecraft:coral_claw",
    "minecraft:coral_mushroom",
    "minecraft:coral_tree",
    "minecraft:crevasse",
    "minecraft:delta_feature",
    "minecraft:desert_well",
    "minecraft:disk",
    "minecraft:end_gateway",
    "minecraft:end_island",
    "minecraft:end_platform",
    "minecraft:end_podium",
    "minecraft:end_spike",
    "minecraft:fallen_tree",
    "minecraft:fill_layer",
    "minecraft:fossil",
    "minecraft:freeze_top_layer",
    "minecraft:geode",
    "minecraft:glowstone_blob",
    "minecraft:huge_brown_mushroom",
    "minecraft:huge_fungus",
    "minecraft:huge_red_mushroom",
    "minecraft:iceberg",
    "minecraft:kelp",
    "minecraft:lake",
    "minecraft:large_dripstone",
    "minecraft:large_speleothem",
    "minecraft:monster_room",
    "minecraft:multiface_growth",
    "minecraft:nether_forest_vegetation",
    "minecraft:netherrack_replace_blobs",
    "minecraft:no_op",
    "minecraft:ore",
    "minecraft:overlay",
    "minecraft:projected_random_patchy_square",
    "minecraft:random_boolean_selector",
    "minecraft:random_neighbor_spread",
    "minecraft:random_selector",
    "minecraft:replace_single_block",
    "minecraft:root_system",
    "minecraft:scattered_ore",
    "minecraft:sculk_patch",
    "minecraft:sea_pickle",
    "minecraft:seagrass",
    "minecraft:sequence",
    "minecraft:simple_block",
    "minecraft:simple_random_selector",
    "minecraft:single_block_pillar",
    "minecraft:speleothem",
    "minecraft:speleothem_cluster",
    "minecraft:spike",
    "minecraft:spring_feature",
    "minecraft:stepped_column_cluster",
    "minecraft:template",
    "minecraft:tree",
    "minecraft:twisting_vines",
    "minecraft:underwater_magma",
    "minecraft:vegetation_patch",
    "minecraft:vines",
    "minecraft:void_start_platform",
    "minecraft:waterlogged_vegetation_patch",
    "minecraft:weeping_vines",
    "minecraft:weighted_random_selector",
];

/// `PlacementModifierType` dispatch types with a `PlacementModifier::parse`
/// arm (`crate::feature::placement::PlacementModifier::parse`).
///
/// **Maintain in sync with that match.**
pub const PLACEMENT_MODIFIER_TYPES: &[&str] = &[
    // `PlacementModifierTypes.bootstrap` (`PlacementModifierTypes`), 26.3.
    "minecraft:block_predicate_filter",
    "minecraft:rarity_filter",
    "minecraft:random_chance",
    "minecraft:surface_relative_threshold_filter",
    "minecraft:surface_water_depth_filter",
    "minecraft:biome",
    "minecraft:count",
    "minecraft:noise_based_count",
    "minecraft:noise_threshold_count",
    "minecraft:count_on_every_layer",
    "minecraft:cuboid",
    "minecraft:environment_scan",
    "minecraft:heightmap",
    "minecraft:height_range",
    "minecraft:in_square",
    "minecraft:offset",
    "minecraft:randomly_selected",
    "minecraft:fixed_placement",
];

/// `ResourceLocation` codec default: a bare `name` means `minecraft:name`.
fn namespaced(s: &str) -> String {
    if s.contains(':') {
        s.to_string()
    } else {
        format!("minecraft:{s}")
    }
}

/// One step of the JSON tree position for error messages (`/config.state`).
fn field(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

/// Validate a `worldgen/feature` document
/// (`ConfiguredFeature.DIRECT_CODEC` = feature `type` + `config`).
pub fn validate_configured_feature(v: &Value) -> Result<(), String> {
    validate_noise_providers(v, "")?;
    validate_height_range_predicates(v, "")?;
    validate_feature_body(v, "")
}

/// `HeightRangePredicate.CODEC` (`HeightRangePredicate`) reads two
/// `VerticalAnchor.CODEC` values; they reach `BlockPredicate::parse`, whose
/// anchor read panics, so a pack entry is checked here first. A placement
/// modifier of the same `type` carries `height` instead
/// (`HeightRangePlacement`), so only the predicate shape is looked at.
fn validate_height_range_predicates(v: &Value, path: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            let is_predicate = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|ty| namespaced(ty) == "minecraft:height_range")
                && (map.contains_key("min_inclusive") || map.contains_key("max_inclusive"));
            if is_predicate {
                for key in ["min_inclusive", "max_inclusive"] {
                    if map.contains_key(key) {
                        crate::surface_rules::VerticalAnchor::from_json(&map[key])
                            .map_err(|why| format!("{}: {why}", field(path, key)))?;
                    }
                }
            }
            for (k, child) in map {
                validate_height_range_predicates(child, &field(path, k))?;
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                validate_height_range_predicates(child, &format!("{path}/{i}"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Validate a `worldgen/placed_feature` document
/// (`PlacedFeature.DIRECT_CODEC` = `feature` + `placement` list).
pub fn validate_placed_feature(v: &Value) -> Result<(), String> {
    match &v["feature"] {
        // An inline configured feature is validated like a
        // `configured_feature` document; a string is a registry reference
        // resolved by the caller against the configured ids it accepted.
        Value::Object(_) => validate_feature_body(&v["feature"], "/feature")?,
        Value::String(_) => {}
        _ => return Err("/feature: must be a registry id or inline feature".to_string()),
    }
    if let Some(placements) = v["placement"].as_array() {
        validate_placement_list(placements, "/placement")?;
    }
    validate_noise_providers(v, "")?;
    validate_height_range_predicates(v, "")?;
    validate_states(v, "")
}

/// Every noise provider reachable from a feature document (`noise_provider` and `dual_noise_provider`,
/// `NoiseBasedStateProvider`) must carry the fields its codec reads, in the 26.3 shape: the
/// `NormalNoise.Parameters` (`base_octave`), `scale` and `seed`, and for the dual provider `slow_noise`,
/// `slow_scale` and `states`. A 26.2 document (`firstOctave`, `amplitudes`) is reported as skipped; it must
/// not reach `NoiseParameters::from_json` (the panic this check replaces).
fn validate_noise_providers(v: &Value, path: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            if let Some(ty) = map.get("type").and_then(Value::as_str) {
                match namespaced(ty).as_str() {
                    "minecraft:noise_provider" => validate_noise_provider(v, path, false)?,
                    "minecraft:dual_noise_provider" => validate_noise_provider(v, path, true)?,
                    _ => {}
                }
            }
            for (k, child) in map {
                validate_noise_providers(child, &field(path, k))?;
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                validate_noise_providers(child, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_noise_provider(v: &Value, path: &str, dual: bool) -> Result<(), String> {
    if v["scale"].as_f64().is_none() {
        return Err(format!("{}: noise provider needs a numeric scale", field(path, "scale")));
    }
    if v["seed"].as_i64().is_none() {
        return Err(format!("{}: noise provider needs an integer seed", field(path, "seed")));
    }
    validate_normal_noise(&v["noise"], &field(path, "noise"))?;
    if dual {
        validate_normal_noise(&v["slow_noise"], &field(path, "slow_noise"))?;
        if v["slow_scale"].as_f64().is_none() {
            return Err(format!("{}: dual noise provider needs a numeric slow_scale", field(path, "slow_scale")));
        }
        if !v["states"].is_array() {
            return Err(format!("{}: dual noise provider needs a states list", field(path, "states")));
        }
    }
    Ok(())
}

/// `NormalNoise.Parameters` as `NoiseParameters::try_from_json` reads it (`NormalNoise`).
fn validate_normal_noise(v: &Value, path: &str) -> Result<(), String> {
    if !v.is_object() {
        return Err(format!("{path}: expected a NormalNoise.Parameters object"));
    }
    if v["base_octave"].as_i64().is_none() {
        return Err(format!(
            "{}: NormalNoise.Parameters needs an integer base_octave (a 26.2 firstOctave/amplitudes document is not a 26.3 noise)",
            field(path, "base_octave")
        ));
    }
    if let Some(m) = v.get("amplitude_modifiers") {
        if !m.as_array().is_some_and(|a| a.iter().all(Value::is_number)) {
            return Err(format!("{}: amplitude_modifiers must be an array of numbers", field(path, "amplitude_modifiers")));
        }
    }
    match v.get("normalize") {
        None | Some(Value::Bool(_)) => {}
        Some(Value::String(s)) if s == "legacy" => {}
        Some(other) => return Err(format!("{}: bad normalize {other}", field(path, "normalize"))),
    }
    Ok(())
}

/// Every placement list reachable from a feature's config (inline placed features, and
/// `randomly_selected` lists inside them) must name only modifier types that
/// `PlacementModifier::parse` implements. A pack entry with another type is reported as
/// skipped; it must not reach the parser's panic.
fn validate_nested_placements(v: &Value, path: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            if let Some(list) = map.get("placement").and_then(Value::as_array) {
                validate_placement_list(list, &format!("{path}/placement"))?;
            }
            for (key, child) in map {
                if key != "placement" {
                    validate_nested_placements(child, &format!("{path}/{key}"))?;
                }
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                validate_nested_placements(child, &format!("{path}/{i}"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// One placement list: each `type` is supported, and `randomly_selected` recurses into its
/// own `placements` list.
fn validate_placement_list(list: &[Value], path: &str) -> Result<(), String> {
    for (i, placement) in list.iter().enumerate() {
        let here = format!("{path}[{i}]");
        let Some(ty) = placement["type"].as_str() else {
            return Err(format!("{here}.type: missing 'type'"));
        };
        let ty = namespaced(ty);
        if !PLACEMENT_MODIFIER_TYPES.contains(&ty.as_str()) {
            return Err(format!("{here}: unsupported placement modifier type {ty}"));
        }
        if ty == "minecraft:randomly_selected" {
            if let Some(nested) = placement["placements"].as_array() {
                validate_placement_list(nested, &format!("{here}/placements"))?;
            }
        }
        // `HeightRangePlacement` (`HeightRangePlacement`): both its
        // `VerticalAnchor`s come from the same `HeightProvider.CODEC`, so the
        // real parser is the check — one schema, no drift. An unknown anchor
        // shape is reported here instead of panicking in
        // `HeightProvider::parse` (`RegistryDataLoader`).
        if ty == "minecraft:height_range" {
            crate::feature::providers::HeightProvider::parse(&placement["height"])
                .map_err(|why| format!("{here}.height: {why}"))?;
        }
    }
    Ok(())
}

/// `Feature.<type>` dispatch on one `{"type", "config"}`-shaped object.
fn validate_feature_body(v: &Value, path: &str) -> Result<(), String> {
    let ty = v["type"]
        .as_str()
        .ok_or_else(|| format!("{path}: missing 'type'"))?;
    let ty = namespaced(ty);
    if !CONFIGURED_FEATURE_TYPES.contains(&ty.as_str()) {
        return Err(format!("{path}: unsupported configured_feature type {ty}"));
    }
    // 26.3 configured features are flat records (`type` beside the record fields); 26.2 nested
    // them under `config`. Both shapes are checked.
    let config = if v["config"].is_null() { v } else { &v["config"] };
    validate_nested_placements(config, &format!("{path}/config"))?;
    // `SpringFeature` (`SpringConfiguration`): `state` is a
    // `FluidState.CODEC` literal, not a block one — its registry is the
    // *fluid* one and its property set the fluid's (`falling` only on the
    // source type, `level` (1..=8) + `falling` on the flowing types,
    // `FlowingFluid`, `LavaFluid`).  The generic
    // block-literal walk below must not see it, so it is validated here
    // and then removed from the copy the walk runs over (a pack that pins
    // the nether springs to `minecraft:empty` is exactly this shape).
    if ty == "minecraft:spring_feature" {
        validate_fluid_state(&config["state"], &format!("{path}/config/state"))?;
        let mut rest = v.clone();
        if let Value::Object(map) = &mut rest {
            if let Some(Value::Object(cfg)) = map.get_mut("config") {
                cfg.remove("state");
            } else {
                map.remove("state");
            }
        }
        return validate_states(&rest, path);
    }
    // `GeodeFeature` (`GeodeConfiguration`): `layers` and `crack` are
    // required records, but every field inside them is optional with a codec
    // default (`GeodeLayerSettings`, `GeodeCrackSettings`), and
    // 26.2 omits defaulted values. A present value must have the codec's type;
    // `crack_point_offset` is `Codec.intRange(0, 10)` (`GeodeCrackSettings`).
    if ty == "minecraft:geode" {
        for key in ["layers", "crack"] {
            if !config[key].is_object() {
                return Err(format!("{path}/config/{key}: expected an object"));
            }
        }
        for name in ["filling", "inner_layer", "middle_layer", "outer_layer"] {
            let value = &config["layers"][name];
            if !value.is_null() && !value.is_number() {
                return Err(format!("{path}/config/layers/{name}: expected a number"));
            }
        }
        for name in ["generate_crack_chance", "base_crack_size"] {
            let value = &config["crack"][name];
            if !value.is_null() && !value.is_number() {
                return Err(format!("{path}/config/crack/{name}: expected a number"));
            }
        }
        let offset = &config["crack"]["crack_point_offset"];
        if !offset.is_null() && !matches!(offset.as_i64(), Some(0..=10)) {
            return Err(format!(
                "{path}/config/crack/crack_point_offset: expected an int in [0,10], got {offset}"
            ));
        }
    }
    validate_states(v, path)
}

/// Fluid registry ids (`BuiltInRegistries.FLUID`) a `FluidState.CODEC`
/// literal can name (`FluidState`; the four vanilla fluid types plus
/// the empty fluid, `EmptyFluid`).
const FLUID_IDS: &[&str] = &[
    "minecraft:empty",
    "minecraft:water",
    "minecraft:flowing_water",
    "minecraft:lava",
    "minecraft:flowing_lava",
];

/// `FluidState.CODEC` (`FluidState` = `StateHolder.codec` over the
/// *fluid* registry) on one `{"Name", "Properties"}` literal: the name must
/// be a fluid and the properties the fluid's — `falling` (boolean, both
/// types) and `level` (`IntegerProperty(1, 8)` on the flowing types,
/// `FlowingFluid`; the source types carry `falling` only,
/// `LavaFluid`).  Unknown property names are accepted: vanilla's
/// state codec logs and skips them.
fn validate_fluid_state(v: &Value, path: &str) -> Result<(), String> {
    // `FluidState.CODEC` (26.2 `{Name, Properties}`, 26.3 `{id, properties}`, StateHolder.codec).
    let (name, props) = match v["id"].as_str() {
        Some(id) => (id, &v["properties"]),
        None => match v["Name"].as_str() {
            Some(name) => (name, &v["Properties"]),
            None => return Err(format!("{path}/id: expected a fluid name string")),
        },
    };
    let name = namespaced(name);
    if !FLUID_IDS.contains(&name.as_str()) {
        return Err(format!("{path}/id: unknown fluid {name}"));
    }
    if let Some(props) = props.as_object() {
        for (k, val) in props {
            let text = val
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| val.to_string());
            match k.as_str() {
                "falling" | "source" => {
                    if text != "true" && text != "false" {
                        return Err(format!(
                            "{path}/Properties/{k}: expected a boolean, got {text}"
                        ));
                    }
                }
                "level" => {
                    if !text.parse::<i32>().is_ok_and(|l| (1..=8).contains(&l)) {
                        return Err(format!(
                            "{path}/Properties/level: expected an int in [1,8], got {text}"
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Recursive walk for embedded block references, wherever they appear
/// (`BlockState.CODEC` literals, `HolderSet<Block>` lists, nested
/// providers/configs) — none of these shapes is positional, so a shape
/// that looks like a block state literal is always one.
fn validate_states(v: &Value, path: &str) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            // `BlockState.CODEC`: {"Name": <block>, "Properties": {...}} (26.2), or
            // {"id": <block>, "properties": {...}} (26.3, `StateHolder.codec`). The `id` form
            // is taken as a state only when it names a block, so other `id` keys stay unchecked.
            let state_form = map.get("Name").map(|n| ("Name", "Properties", n)).or_else(|| {
                map.get("id")
                    .filter(|id| id.as_str().is_some_and(|s| Block::from_name(&namespaced(s)).is_some()))
                    .map(|id| ("id", "properties", id))
            });
            if let Some((name_key, props_key, name)) = state_form {
                let state_path = field(path, name_key);
                let Some(name) = name.as_str() else {
                    return Err(format!("{state_path}: expected a block name string"));
                };
                let name = namespaced(name);
                let Some(block) = Block::from_name(&name) else {
                    return Err(format!("{state_path}: unknown block {name}"));
                };
                let state = block.default_state();
                if let Some(props) = map.get(props_key).and_then(Value::as_object) {
                    for (k, val) in props {
                        let value = val
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| val.to_string());
                        let prop_path = field(&state_path, k);
                        if state.with_property(k, &value).is_some() {
                            continue;
                        }
                        // `FluidState.CODEC` (`FluidState`) shares the
                        // `{"Name", "Properties"}` shape but its property set is
                        // the fluid's — `falling` exists only there (`level` is
                        // on both).  A state literal naming a fluid block is
                        // accepted for those two keys, the way the fluid codec
                        // would (e.g. `spring_feature`'s `state`).
                        let fluid_like = matches!(name.as_str(), "minecraft:water" | "minecraft:lava");
                        let fluid_prop = matches!(k.as_str(), "falling" | "level" | "source");
                        if fluid_like && fluid_prop {
                            continue;
                        }
                        return Err(format!(
                            "{prop_path}: {name} has no property {k}={value}"
                        ));
                    }
                }
            }
            // `HolderSet<Block>` (a string id / `#tag`, or a string list):
            // every non-tag entry must resolve to a block.
            for key in ["blocks", "block"] {
                if let Some(set) = map.get(key as &str) {
                    validate_block_set(set, &field(path, key))?;
                }
            }
            for (k, child) in map {
                validate_states(child, &field(path, k))?;
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                validate_states(child, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `HolderSet<Block>` acceptance: a single id / `#tag` string, or an
/// array of those (`RegistryCodecs.homogeneousList`).
fn validate_block_set(v: &Value, path: &str) -> Result<(), String> {
    let check_one = |s: &str| -> Result<(), String> {
        if s.starts_with('#') {
            return Ok(()); // tag reference; resolved lazily
        }
        let name = namespaced(s);
        if Block::from_name(&name).is_none() {
            return Err(format!("{path}: unknown block {name}"));
        }
        Ok(())
    };
    match v {
        Value::String(s) => check_one(s),
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    check_one(s)?;
                } else {
                    return Err(format!("{path}: expected block id strings"));
                }
            }
            Ok(())
        }
        _ => Ok(()), // not a block set (e.g. a number/bool field named "block")
    }
}
