//! Malformed datapack worldgen documents are LOAD errors naming the file and
//! field, never panics (round-2 audit BMC-28/39 class).
//!
//! Vanilla decodes every `worldgen/*` registry document while loading the
//! datapack stack and refuses to start on an error — `RegistryDataLoader
//! .logErrors` throws `ReportedException("Failed to load registries due to
//! errors")` (`RegistryDataLoader`). The port validates the same
//! documents in `Overlay::from_set` (density fields, surface rules, carvers,
//! `noise_settings` inline trees) and, for feature documents, through the
//! `RegistryDataLoader` log-and-skip of `FeatureRegistry::skipped()`.
//!
//! Each test writes a one-document pack; the assertion is that the load
//! reports the document, i.e. the parse path returns an error instead of
//! reaching a `panic!`/`unwrap()` on a chunkgen worker.

use std::path::{Path, PathBuf};

use mc_worldgen::worldgen_data::WorldgenData;

/// Write a pack with `pack.mcmeta` and the given `data/...` documents; the
/// directory is recreated so a rerun never sees stale files.
fn pack(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("datapack_load_errors")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).expect("pack data dir");
    std::fs::write(
        dir.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"load-error test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("document parent")).expect("document dir");
        std::fs::write(&path, body).expect("document");
    }
    dir
}

/// `WorldgenData` carries no `Debug`; report the load error text.
fn load_err(packs: &[PathBuf], why: &str) -> String {
    match WorldgenData::load(packs) {
        Ok(_) => panic!("expected a load error: {why}"),
        Err(err) => err,
    }
}

/// The embedded documents all pass the new field checks: an overlay whose
/// layers merge the vanilla base validates every shipped density node,
/// surface rule, material condition and carver. A false rejection here would
/// make every terrain pack unloadable.
#[test]
fn the_vanilla_documents_pass_the_overlay_validation() {
    let data = WorldgenData::load(&[pack("empty", &[])]).expect("the vanilla documents validate");
    let skipped = data.feature_registry().skipped();
    assert!(skipped.is_empty(), "vanilla feature documents skip: {skipped:#?}");
    // The overlay really did build the tables (not the vanilla fallback).
    assert!(data.noise_params().is_some(), "overlaid noise table");
    assert!(data.density_json().is_some(), "overlaid density table");
}

/// A known-type density node with a mistyped scalar is a load error naming the
/// document and the field (`NoiseFunction.CODEC`'s `xz_scale`,
/// `NoiseFunction`); before this check `Compiler::compile_typed`
/// `unwrap()`ed it on a chunkgen worker.
#[test]
fn bad_density_node_field_is_a_load_error() {
    let dir = pack(
        "density_xz_scale",
        &[(
            "data/minecraft/worldgen/density_function/test/bad_scale.json",
            r#"{"type":"minecraft:noise","noise":"minecraft:temperature","xz_scale":"nope","y_scale":1.0}"#,
        )],
    );
    let err = load_err(&[dir], "a mistyped xz_scale is a load error");
    assert!(
        err.contains("worldgen/density_function minecraft:test/bad_scale"),
        "reason names the document: {err}"
    );
    assert!(err.contains("xz_scale"), "reason names the field: {err}");
}

/// `distance_to_point`'s `point` is `Vec3i.CODEC` — exactly three integers
/// (`DistanceToPointFunction`); a short list used to panic at
/// `point[2].as_i64().unwrap()`.
#[test]
fn short_distance_to_point_is_a_load_error() {
    let dir = pack(
        "density_short_point",
        &[(
            "data/minecraft/worldgen/density_function/test/bad_point.json",
            r#"{"type":"minecraft:distance_to_point","point":[1,2],"metric":"euclidean"}"#,
        )],
    );
    let err = load_err(&[dir], "a two-element point is a load error");
    assert!(
        err.contains("worldgen/density_function minecraft:test/bad_point"),
        "reason names the document: {err}"
    );
    assert!(err.contains("point"), "reason names the field: {err}");
}

/// A `worldgen/material_rule` with an unknown anchor shape is a load error
/// naming the document, not a `VerticalAnchor::from_json` panic. Surface rules
/// were compiled outside the overlay validation before this pass
/// (`y_above` → `VerticalAnchor.CODEC`, `VerticalAnchor`).
#[test]
fn bad_surface_rule_anchor_is_a_load_error() {
    let dir = pack(
        "material_rule_anchor",
        &[(
            "data/minecraft/worldgen/material_rule/test/bad_anchor.json",
            r#"{"type":"minecraft:condition",
                "if_true":{"type":"minecraft:y_above","anchor":{"absolute_typo":5},
                           "surface_depth_multiplier":0,"add_stone_depth":false},
                "then_run":{"type":"minecraft:bandlands"}}"#,
        )],
    );
    let err = load_err(&[dir], "an unknown anchor shape is a load error");
    assert!(
        err.contains("worldgen/material_rule minecraft:test/bad_anchor"),
        "reason names the document: {err}"
    );
    assert!(err.contains("vertical anchor"), "reason names the field: {err}");
}

/// The same for a `worldgen/material_condition` (`vertical_gradient`'s two
/// anchors, `VerticalGradientCondition`).
#[test]
fn bad_material_condition_anchor_is_a_load_error() {
    let dir = pack(
        "material_condition_anchor",
        &[(
            "data/minecraft/worldgen/material_condition/test/bad_anchor.json",
            r#"{"type":"minecraft:vertical_gradient","random_name":"minecraft:test",
                "true_at_and_below":{"nope":1},"false_at_and_above":{"absolute":0}}"#,
        )],
    );
    let err = load_err(&[dir], "an unknown anchor shape is a load error");
    assert!(
        err.contains("worldgen/material_condition minecraft:test/bad_anchor"),
        "reason names the document: {err}"
    );
    assert!(err.contains("vertical anchor"), "reason names the field: {err}");
}

/// A `worldgen/carver` with an unknown anchor shape is a load error naming the
/// document (`WorldCarver.CODEC`'s `y`, `CarverConfiguration`), even when
/// no biome references it: every carver registry entry decodes at load.
#[test]
fn bad_carver_anchor_is_a_load_error() {
    let dir = pack(
        "carver_anchor",
        &[(
            "data/minecraft/worldgen/carver/test/bad_y.json",
            r#"{"type":"minecraft:cave","probability":0.15,"y":{"bogus_anchor":5},
                "count":2,"thickness":1.0,"room_vertical_radius_multiplier":1.0,
                "horizontal_radius_multiplier":1.0,"vertical_radius_multiplier":1.0,
                "floor_level":0.7}"#,
        )],
    );
    let err = load_err(&[dir], "an unknown anchor shape is a load error");
    assert!(
        err.contains("worldgen/carver minecraft:test/bad_y"),
        "reason names the document: {err}"
    );
    assert!(err.contains("vertical anchor"), "reason names the field: {err}");
}

/// A `noise_settings` document that inlines a bad density node in its
/// `noise_router` is a load error too: vanilla decodes the settings document
/// at load (`NoiseGeneratorSettings.DIRECT_CODEC`), and the router used to be
/// compiled lazily on the chunkgen worker.
#[test]
fn bad_inline_router_node_is_a_load_error() {
    // Only the router's `final_density` is malformed; every other field is
    // present so the failure can only come from the node check.
    let dir = pack(
        "noise_settings_router",
        &[(
            "data/minecraft/worldgen/noise_settings/test/bad_router.json",
            r#"{"sea_level":63,"disable_mob_generation":false,
                "default_block":{"id":"minecraft:stone"},"default_fluid":{"id":"minecraft:water"},
                "noise":{"min_y":-64,"height":384},
                "noise_router":{"final_density":{"type":"minecraft:noise",
                                    "noise":"minecraft:temperature",
                                    "xz_scale":"nope","y_scale":1.0}},
                "material_rule":{"type":"minecraft:bandlands"}}"#,
        )],
    );
    let err = load_err(&[dir], "a bad inline router node is a load error");
    assert!(
        err.contains("worldgen/noise_settings minecraft:test/bad_router"),
        "reason names the document: {err}"
    );
    assert!(err.contains("xz_scale"), "reason names the field: {err}");
}

/// A placed feature whose `height_range` modifier carries an unknown anchor
/// shape is reported (log-and-skip, `FeatureRegistry::skipped()`), so the
/// panic-based `PlacementModifier::parse` never sees it.
#[test]
fn bad_placed_feature_height_range_is_reported() {
    let dir = pack(
        "placed_feature_height_range",
        &[(
            "data/minecraft/worldgen/placed_feature/test/bad_height.json",
            r#"{"feature":"minecraft:no_op",
                "placement":[{"type":"minecraft:height_range",
                              "height":{"type":"minecraft:uniform",
                                        "min_inclusive":{"bogus_anchor":1},
                                        "max_inclusive":{"absolute":0}}}]}"#,
        )],
    );
    let data = WorldgenData::load(&[dir]).expect("the overlay loads, the entry is skipped");
    let skipped = data.feature_registry().skipped();
    assert!(
        skipped.iter().any(|line| {
            line.contains("worldgen/placed_feature minecraft:test/bad_height")
                && line.contains("vertical anchor")
        }),
        "skipped entries: {skipped:#?}"
    );
}

/// `material_rule` documents reference each other through
/// `MaterialRule.CODEC`'s holder form (`MaterialRule`), and a
/// reference cycle is expressible: decode keeps the holder lazy
/// (`MaterialRule.HolderHolder`, `MaterialRule`), so vanilla loads
/// the registry and only overflows the stack at `compile` time
/// (`MaterialRule`). The port inlines references at load
/// (`parse_rule_source_with_resolver`), so the same graph must be a load
/// error naming the cycle instead of an unbounded recursion that aborts the
/// boot.
#[test]
fn cyclic_material_rule_reference_is_a_load_error() {
    let dir = pack(
        "material_rule_cycle",
        &[
            (
                "data/minecraft/worldgen/material_rule/test/a.json",
                r#""minecraft:test/b""#,
            ),
            (
                "data/minecraft/worldgen/material_rule/test/b.json",
                r#""minecraft:test/a""#,
            ),
        ],
    );
    let err = load_err(&[dir], "a material_rule reference cycle is a load error");
    assert!(
        err.contains("worldgen/material_rule"),
        "reason names the registry layer: {err}"
    );
    assert!(err.contains("reference cycle"), "reason names the cycle: {err}");
    assert!(
        err.contains("minecraft:test/a") && err.contains("minecraft:test/b"),
        "reason shows both documents: {err}"
    );
}

/// The same for `worldgen/material_condition` documents
/// (`MaterialCondition.CODEC`'s holder form, `MaterialCondition`;
/// `not` recurses through `invert`, `NotCondition`).
#[test]
fn cyclic_material_condition_reference_is_a_load_error() {
    let dir = pack(
        "material_condition_cycle",
        &[
            (
                "data/minecraft/worldgen/material_condition/test/not_a.json",
                r#"{"type":"minecraft:not","invert":"minecraft:test/not_b"}"#,
            ),
            (
                "data/minecraft/worldgen/material_condition/test/not_b.json",
                r#"{"type":"minecraft:not","invert":"minecraft:test/not_a"}"#,
            ),
        ],
    );
    let err = load_err(
        &[dir],
        "a material_condition reference cycle is a load error",
    );
    assert!(
        err.contains("worldgen/material_condition"),
        "reason names the registry layer: {err}"
    );
    assert!(err.contains("reference cycle"), "reason names the cycle: {err}");
    assert!(
        err.contains("minecraft:test/not_a") && err.contains("minecraft:test/not_b"),
        "reason shows both documents: {err}"
    );
}

/// `NoiseBasedChunkGenerator.CODEC` requires `settings`
/// (`NoiseBasedChunkGenerator`), a
/// `RegistryCodecs.holder(Registries.NOISE_SETTINGS, DIRECT_CODEC)`
/// (`NoiseGeneratorSettings`, `RegistryCodecs`): a missing
/// field is a decode error, and an id no registry entry carries is "Failed to
/// get element" (`RegistryFileCodec`). The port re-reads the three
/// preset-domain documents for generation (`settings_for_preset`), and a
/// missing/non-string/unknown value panicked there at boot (`GenDriver::new`)
/// instead of failing the load.
#[test]
fn preset_dimension_without_a_settings_id_is_a_load_error() {
    let source = r#"{"type":"minecraft:multi_noise","preset":"minecraft:overworld"}"#;
    let missing = format!(
        r#"{{"type":"minecraft:overworld","generator":{{"type":"minecraft:noise",
            "biome_source":{source}}}}}"#
    );
    let err = load_err(
        &[pack(
            "preset_settings_missing",
            &[(
                "data/minecraft/dimension/overworld.json",
                missing.as_str(),
            )],
        )],
        "a preset dimension without generator.settings is a load error",
    );
    assert!(
        err.contains("dimension minecraft:overworld"),
        "reason names the document: {err}"
    );
    assert!(
        err.contains("generator.settings") && err.contains("missing"),
        "reason names the field: {err}"
    );

    // The inline (direct holder) form is valid vanilla but has no
    // implementation behind `settings_for_preset`'s id return, so it is
    // rejected like an unimplemented biome source, not panicked on.
    let inline = format!(
        r#"{{"type":"minecraft:overworld","generator":{{"type":"minecraft:noise",
            "biome_source":{source},"settings":{{"sea_level":63}}}}}}"#
    );
    let err = load_err(
        &[pack(
            "preset_settings_inline",
            &[("data/minecraft/dimension/overworld.json", inline.as_str())],
        )],
        "an inline generator.settings object is not implemented",
    );
    assert!(
        err.contains("generator.settings"),
        "reason names the field: {err}"
    );

    // A string naming a `worldgen/noise_settings` entry the registry does not
    // have is vanilla's "Failed to get element" (`RegistryFileCodec`).
    let unknown = format!(
        r#"{{"type":"minecraft:overworld","generator":{{"type":"minecraft:noise",
            "biome_source":{source},"settings":"minecraft:test/nope"}}}}"#
    );
    let err = load_err(
        &[pack(
            "preset_settings_unknown",
            &[("data/minecraft/dimension/overworld.json", unknown.as_str())],
        )],
        "an unknown generator.settings id is a load error",
    );
    assert!(
        err.contains("generator.settings") && err.contains("minecraft:test/nope"),
        "reason names the field and the id: {err}"
    );

    // A valid preset-domain document still loads: the check must not reject
    // the documents every existing pack (Terralith/Incendium/Nullscape) ships.
    let valid = mc_worldgen::biome_source::dimension_json("minecraft:the_end")
        .expect("embedded the_end dimension");
    let dir = pack(
        "preset_settings_valid",
        &[("data/minecraft/dimension/the_end.json", valid)],
    );
    WorldgenData::load(&[dir]).expect("a valid preset-domain dimension still loads");
}

/// A DAG is not a cycle: the same document referenced twice in one
/// `sequence` (and a self-referencing *biome preset*, which the biome-source
/// validation already allows) must still load. Only a document that is
/// already open above the reference is a cycle.
#[test]
fn repeated_material_rule_reference_is_not_a_cycle() {
    let dir = pack(
        "material_rule_diamond",
        &[
            (
                "data/minecraft/worldgen/material_rule/test/diamond.json",
                r#"{"type":"minecraft:sequence","sequence":["minecraft:test/leaf","minecraft:test/leaf"]}"#,
            ),
            (
                "data/minecraft/worldgen/material_rule/test/leaf.json",
                r#"{"type":"minecraft:bandlands"}"#,
            ),
        ],
    );
    WorldgenData::load(&[dir]).expect("a repeated reference is a DAG, not a cycle");
}

/// `material_rule` and `material_condition` are separate registries, and a
/// rule document may hold a condition whose id happens to equal an open rule
/// id (`minecraft:test/x` here on both sides): each registry opens its own
/// reference chain, so the shared spelling is not a cycle
/// (`MaterialCondition.CODEC`, `MaterialCondition`).
#[test]
fn rule_and_condition_ids_may_collide_without_a_cycle() {
    let dir = pack(
        "material_rule_condition_same_id",
        &[
            (
                "data/minecraft/worldgen/material_rule/test/entry.json",
                r#""minecraft:test/x""#,
            ),
            (
                "data/minecraft/worldgen/material_rule/test/x.json",
                r#"{"type":"minecraft:condition","if_true":"minecraft:test/x",
                    "then_run":{"type":"minecraft:bandlands"}}"#,
            ),
            (
                "data/minecraft/worldgen/material_condition/test/x.json",
                r#"{"type":"minecraft:temperature"}"#,
            ),
        ],
    );
    WorldgenData::load(&[dir]).expect("a rule and a condition may share an id");
}
