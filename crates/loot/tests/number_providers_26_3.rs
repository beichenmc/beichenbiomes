//! 26.3 `number/ints` and `number/floats` providers (`ContextIntProviderTypes`,
//! `ContextFloatProviderTypes`): each arithmetic type parses, and each operator
//! evaluates as its Java body does. Expected values are derived from the Java sources, so these
//! are regression guards, not a comparison against a vanilla run (rule 20).

use mc_loot::{number_get_float, number_get_int, parse_context_provider};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::{json, Value};

fn c(value: f64) -> Value {
    json!({"type": "minecraft:constant", "value": value})
}

fn int(v: Value) -> i32 {
    let np = parse_context_provider(&v).unwrap_or_else(|e| panic!("parse {v}: {e:?}"));
    number_get_int(&np, 0, &mut StdRng::seed_from_u64(1))
}

fn float(v: Value) -> f32 {
    let np = parse_context_provider(&v).unwrap_or_else(|e| panic!("parse {v}: {e:?}"));
    number_get_float(&np, 0, &mut StdRng::seed_from_u64(1))
}

fn unary(ty: &str, input: Value) -> Value {
    json!({"type": format!("minecraft:{ty}"), "input": input})
}

fn binary(ty: &str, left: Value, right: Value) -> Value {
    json!({"type": format!("minecraft:{ty}"), "left": left, "right": right})
}

fn power(base: Value, exponent: Value) -> Value {
    json!({"type": "minecraft:pow", "base": base, "exponent": exponent})
}

fn agg(ty: &str, inputs: Vec<Value>) -> Value {
    json!({"type": format!("minecraft:{ty}"), "inputs": inputs})
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-5
}

#[test]
fn every_arithmetic_registry_type_parses() {
    // The 26.3 registries, restricted to the arithmetic operators (state-backed types excluded).
    let ints = ["abs", "avg", "sub", "from_float", "max", "min", "floor_mod", "floor_div", "mod", "negate", "pow"];
    let floats = [
        "abs", "avg", "ceil", "cos", "sub", "floor", "from_int", "length", "max", "min", "mod", "negate", "pow",
        "round", "sin", "sqrt", "truncate",
    ];
    for ty in ints.iter().chain(floats.iter()) {
        let v = json!({
            "type": format!("minecraft:{ty}"),
            "input": c(1.0),
            "left": c(1.0),
            "right": c(1.0),
            "base": c(1.0),
            "exponent": c(1.0),
            "inputs": [c(1.0), c(2.0)],
        });
        assert!(parse_context_provider(&v).is_ok(), "`{ty}` must parse");
    }
}

#[test]
fn server_state_registry_types_stay_unmodelled() {
    for ty in ["score", "storage", "environment_attribute"] {
        let v = json!({"type": format!("minecraft:{ty}")});
        assert!(parse_context_provider(&v).is_err(), "`{ty}` reads server state");
    }
}

#[test]
fn int_operators_follow_the_java_int_bodies() {
    assert_eq!(int(unary("abs", c(-7.0))), 7);
    assert_eq!(int(unary("negate", c(5.0))), -5);
    assert_eq!(int(binary("sub", c(10.0), c(4.0))), 6);
    // `Modulus` is Java `%` (the sign of the dividend); `FloorModulus` is `Math.floorMod`.
    assert_eq!(int(binary("mod", c(-7.0), c(3.0))), -1);
    assert_eq!(int(binary("floor_mod", c(-7.0), c(3.0))), 2);
    // `Quotient` truncates toward zero: -7 / 2 is -3, where the rounded float would give -4.
    // `FloorQuotient` rounds down: -4.
    assert_eq!(int(binary("div", c(-7.0), c(2.0))), -3);
    assert_eq!(int(binary("floor_div", c(-7.0), c(2.0))), -4);
    assert_eq!(int(power(c(2.0), c(10.0))), 1024);
    assert_eq!(int(agg("max", vec![c(3.0), c(9.0), c(4.0)])), 9);
    assert_eq!(int(agg("min", vec![c(3.0), c(9.0), c(4.0)])), 3);
    // `Average` divides the long sum by the count: (1 + 2 + 4) / 3 = 2.
    assert_eq!(int(agg("avg", vec![c(1.0), c(2.0), c(4.0)])), 2);
    assert_eq!(int(agg("mul", vec![c(3.0), c(-4.0)])), -12);
    // `from_float` is the `(int)` cast of its float input.
    assert_eq!(int(unary("from_float", c(3.9))), 3);
}

#[test]
fn float_operators_follow_the_java_float_bodies() {
    // `Mth.sin`/`Mth.cos` read a table indexed by `(long)(i * 10430.378…) & 65535`: index 0 is
    // sin(0), and cos(0) reads index 16384, which is sin(pi/2).
    assert!(close(float(unary("sin", c(0.0))), 0.0));
    assert!(close(float(unary("cos", c(0.0))), 1.0));
    assert!(close(float(unary("sqrt", c(16.0))), 4.0));
    assert!(close(float(unary("abs", c(-2.5))), 2.5));
    assert!(close(float(unary("negate", c(2.5))), -2.5));
    assert!(close(float(unary("floor", c(-2.1))), -3.0));
    // `Mth.ceil` is `(int)Math.ceil`, widened to float.
    assert!(close(float(unary("ceil", c(2.1))), 3.0));
    // `Math.round` rounds half up: round(-2.5) is -2, where Rust's `f32::round` gives -3.
    assert!(close(float(unary("round", c(2.5))), 3.0));
    assert!(close(float(unary("round", c(-2.5))), -2.0));
    assert!(close(float(unary("truncate", c(-2.7))), -2.0));
    assert!(close(float(binary("mod", c(7.5), c(2.0))), 1.5));
    // `Modulus` with a zero divisor is NaN (`floats/Modulus`).
    assert!(float(binary("mod", c(1.0), c(0.0))).is_nan());
    assert!(close(float(power(c(2.0), c(3.0))), 8.0));
    // `Power` of 0^0 is NaN (`floats/Power`).
    assert!(float(power(c(0.0), c(0.0))).is_nan());
    assert!(close(float(agg("max", vec![c(1.5), c(-2.0), c(0.5)])), 1.5));
    assert!(close(float(agg("min", vec![c(1.5), c(-2.0), c(0.5)])), -2.0));
    assert!(close(float(agg("avg", vec![c(1.0), c(2.0), c(4.0)])), 7.0 / 3.0));
    // `Length` is the Euclidean norm (`floats/Length`).
    assert!(close(float(agg("length", vec![c(3.0), c(4.0)])), 5.0));
    // `from_int` reads its input in int mode.
    assert!(close(float(unary("from_int", c(7.0))), 7.0));
}
