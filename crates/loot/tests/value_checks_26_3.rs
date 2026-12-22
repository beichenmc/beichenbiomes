//! 26.3 `int_value_check` / `float_value_check` conditions (`IntValueCheck`,
//! `FloatValueCheck`) over `IntRangePredicate` / `FloatRangePredicate`
//! (`IntRangePredicate`, `FloatRangePredicate`). Expectations are derived
//! from the Java sources, so these are regression guards, not a vanilla oracle comparison (rule 20).

use mc_loot::{conditions_match, parse_condition, LootContext};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::{json, Value};

fn c(value: f64) -> Value {
    json!({"type": "minecraft:constant", "value": value})
}

fn passes(condition: Value) -> bool {
    let cond = parse_condition(&condition).unwrap_or_else(|e| panic!("parse {condition}: {e:?}"));
    conditions_match(&[cond], &LootContext::default(), &mut StdRng::seed_from_u64(1))
}

#[test]
fn int_point_checks_equality() {
    assert!(passes(json!({"condition": "minecraft:int_value_check", "value": c(3.0), "test": c(3.0)})));
    assert!(!passes(json!({"condition": "minecraft:int_value_check", "value": c(3.0), "test": c(4.0)})));
}

#[test]
fn int_line_is_inclusive_on_both_bounds() {
    let check = |value: f64| {
        passes(json!({
            "condition": "minecraft:int_value_check",
            "value": c(value),
            "test": {"min": c(2.0), "max": c(5.0)},
        }))
    };
    assert!(check(2.0));
    assert!(check(5.0));
    assert!(!check(1.0));
    assert!(!check(6.0));
}

#[test]
fn float_lower_bound_is_inclusive() {
    let check = |value: f64| {
        passes(json!({
            "condition": "minecraft:float_value_check",
            "value": c(value),
            "test": {"min": c(0.5)},
        }))
    };
    assert!(check(0.5));
    assert!(!check(0.4));
}

#[test]
fn line_without_bounds_accepts_everything() {
    assert!(passes(json!({"condition": "minecraft:int_value_check", "value": c(9.0), "test": {}})));
}

/// A `conditional` provider whose embedded `random_chance` is constant: `chance` 1.0 always passes,
/// 0.0 never does, so the branch is fixed without touching the RNG stream.
fn chance_provider(chance: f64, on_true: f64, on_false: f64) -> Value {
    json!({
        "type": "minecraft:conditional",
        "condition": {"condition": "minecraft:random_chance", "chance": c(chance)},
        "on_true": c(on_true),
        "on_false": c(on_false),
    })
}

#[test]
fn embedded_condition_in_an_int_bound_sees_the_live_context() {
    // The min bound is 3 when the embedded chance passes and 10 when it fails; the value is 5.
    let check = |chance: f64| {
        passes(json!({
            "condition": "minecraft:int_value_check",
            "value": c(5.0),
            "test": {"min": chance_provider(chance, 3.0, 10.0)},
        }))
    };
    assert!(check(1.0));
    assert!(!check(0.0));
}

#[test]
fn embedded_condition_in_the_value_sees_the_live_context() {
    let check = |chance: f64| {
        passes(json!({
            "condition": "minecraft:int_value_check",
            "value": chance_provider(chance, 5.0, 0.0),
            "test": c(5.0),
        }))
    };
    assert!(check(1.0));
    assert!(!check(0.0));
}

#[test]
fn embedded_condition_in_a_float_bound_sees_the_live_context() {
    // The min bound is 0.25 when the chance passes and 0.75 when it fails; the value is 0.5.
    let check = |chance: f64| {
        passes(json!({
            "condition": "minecraft:float_value_check",
            "value": c(0.5),
            "test": {"min": chance_provider(chance, 0.25, 0.75)},
        }))
    };
    assert!(check(1.0));
    assert!(!check(0.0));
}
