//! Pack density documents are checked before the compiler reads them (`density::validate_density_document`):
//! an `old_blended_noise` node without its scales is an error with the field named, never a panic in
//! `BlendedNoise::from_json`. A complete node validates, and so does a node nested in a tree.

use mc_worldgen::density::validate_density_document;
use serde_json::json;

#[test]
fn old_blended_noise_missing_a_scale_is_reported() {
    let node = json!({
        "type": "minecraft:old_blended_noise",
        "xz_scale": 1.0, "y_scale": 1.0, "xz_factor": 80.0, "y_factor": 160.0
    });
    let err = validate_density_document(&node).expect_err("missing smear_scale_multiplier is reported");
    assert!(err.contains("smear_scale_multiplier"), "reason names the field: {err}");
}

#[test]
fn complete_old_blended_noise_validates_inside_a_tree() {
    let tree = json!({
        "type": "minecraft:add",
        "left": {
            "type": "minecraft:old_blended_noise",
            "xz_scale": 1.0, "y_scale": 1.0, "xz_factor": 80.0, "y_factor": 160.0,
            "smear_scale_multiplier": 8.0
        },
        "right": 0.5
    });
    assert!(validate_density_document(&tree).is_ok());
}

#[test]
fn a_bad_node_deep_in_a_tree_is_found() {
    let tree = json!({"type": "minecraft:mul", "left": 1.0, "right": {"type": "minecraft:old_blended_noise", "xz_scale": "x"}});
    assert!(validate_density_document(&tree).is_err());
}

/// BMC-39 round 2: a known node's field the compiler `unwrap()`s (`left`/`right`
/// on `add`, `BinaryFunction`) must be present; before this check a
/// pack node without them panicked on a chunkgen worker.
#[test]
fn a_missing_binary_operand_is_a_load_error() {
    let tree = json!({"type": "minecraft:add", "left": 0.5});
    let why = validate_density_document(&tree).expect_err("a missing `right` is an error");
    assert!(why.contains("right"), "reason names the field: {why}");
}

/// BMC-39: a pack density type the compiler does not know reached `compile_typed` and panicked
/// ("unknown density type") on a chunkgen worker. Vanilla rejects it when the registries load.
#[test]
fn unknown_density_type_is_a_load_error() {
    let node = json!({"type": "minecraft:not_a_density_function", "argument": 1.0});
    let err = validate_density_document(&node).expect_err("unknown density type is reported");
    assert!(err.contains("not_a_density_function"), "reason names the type: {err}");
}

/// BMC-39: inline noise parameters on a noise node panicked in `instantiate_noise`. Vanilla
/// resolves a noise holder by its registry key (`RandomState`), so the pack document is refused.
#[test]
fn inline_noise_parameters_are_a_load_error() {
    let node = json!({
        "type": "minecraft:noise",
        "noise": {"firstOctave": -2, "amplitudes": [1.0]},
        "xz_scale": 1.0, "y_scale": 1.0
    });
    let err = validate_density_document(&node).expect_err("inline noise is reported");
    assert!(err.contains("inline noise"), "reason says inline noise: {err}");
}

/// BMC-39: a noise reference that is not in the overlay's `worldgen/noise` panicked with
/// "unknown noise"; the overlay loader now checks it against its own table.
#[test]
fn unknown_noise_reference_is_a_load_error() {
    let node = json!({"type": "minecraft:noise", "noise": "minecraft:not_a_noise", "xz_scale": 1.0, "y_scale": 1.0});
    assert!(validate_density_document(&node).is_ok(), "the one-argument check has no noise table");
    let err = mc_worldgen::density::validate_density_document_with(&node, &|_| false)
        .expect_err("unknown noise id is reported");
    assert!(err.contains("not_a_noise"), "reason names the noise: {err}");
}
