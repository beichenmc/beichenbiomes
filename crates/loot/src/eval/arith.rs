//! Arithmetic of the 26.3 `number/ints` and `number/floats` providers, one function per Java
//! `getIntUnsafe`/`getFloatUnsafe` body (cited per function).
//!
//! Java's `*Exact` helpers throw `ArithmeticException` on overflow, and integer division or
//! remainder by zero throws too. The loot evaluator has no error channel, so overflow saturates
//! and a zero divisor yields 0 (the `Quotient` float convention in `eval.rs`). No shipped table
//! reaches either case.

use crate::model::{AggregateOp, BinaryOp, UnaryOp};

/// `Math.absExact` (`ints/Absolute`).
pub fn int_abs(x: i32) -> i32 {
    x.checked_abs().unwrap_or(i32::MAX)
}

/// `Math.negateExact` (`ints/Negate`).
pub fn int_negate(x: i32) -> i32 {
    x.checked_neg().unwrap_or(i32::MAX)
}

/// `ContextIntProvider.longToIntSafe` (`ints/Sum`, `Product`, `Average`):
/// clamps a long to the int range.
pub fn long_to_int_safe(x: i64) -> i32 {
    x.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// `Math.round(float)` (`floats/Round`): `floor(x + 0.5)`, NaN to 0, saturating to int.
pub fn round_half_up(x: f32) -> i32 {
    ((x as f64) + 0.5).floor() as i32
}

/// `ContextIntProvider.floatToIntSafe` (`ints/FromFloat`): the `(int)` cast, NaN to 0,
/// saturating. Rust's `as` has the same semantics.
pub fn float_to_int(x: f32) -> i32 {
    x as i32
}

/// `Quotient.getIntUnsafe` (`ints/Quotient`): Java `/`, truncating toward zero.
pub fn int_div(left: i32, right: i32) -> i32 {
    if right == 0 {
        0
    } else {
        left.wrapping_div(right)
    }
}

/// `Modulus.getIntUnsafe` (`ints/Modulus`): Java `%`, taking the sign of the dividend.
pub fn int_mod(left: i32, right: i32) -> i32 {
    if right == 0 {
        0
    } else {
        left.wrapping_rem(right)
    }
}

/// `Math.floorMod(int, int)` (`ints/FloorModulus`).
pub fn int_floor_mod(left: i32, right: i32) -> i32 {
    if right == 0 {
        return 0;
    }
    let r = left.wrapping_rem(right);
    if r != 0 && ((r < 0) != (right < 0)) {
        r.wrapping_add(right)
    } else {
        r
    }
}

/// `Math.floorDivExact(int, int)` (`ints/FloorQuotient`).
pub fn int_floor_div(left: i32, right: i32) -> i32 {
    if right == 0 {
        return 0;
    }
    if left == i32::MIN && right == -1 {
        return i32::MAX;
    }
    let q = left / right;
    if left % right != 0 && ((left < 0) != (right < 0)) {
        q - 1
    } else {
        q
    }
}

/// `Power.getIntUnsafe` (`ints/Power`): 0^0 is an error in Java (0 here), and
/// `Math.powExact` otherwise. A negative exponent has no integer result: the reciprocal
/// truncates to 0 unless the base is 1 or -1. [INFERENCE: `Math.powExact`'s source is not read
/// in this tree.]
pub fn int_pow(base: i32, exponent: i32) -> i32 {
    if base == 0 && exponent == 0 {
        return 0;
    }
    if exponent < 0 {
        return match base {
            1 => 1,
            -1 if exponent % 2 == 0 => 1,
            -1 => -1,
            _ => 0,
        };
    }
    match base.checked_pow(exponent as u32) {
        Some(v) => v,
        None if base < 0 && exponent % 2 != 0 => i32::MIN,
        None => i32::MAX,
    }
}

/// `BinaryProvider` operators in int mode. `Difference.getIntUnsafe` (`ints/Difference`)
/// is `Math.subtractExact`, which saturates here.
pub fn int_binary(op: BinaryOp, left: i32, right: i32) -> i32 {
    match op {
        BinaryOp::Sub => left.saturating_sub(right),
        BinaryOp::Mod => int_mod(left, right),
        BinaryOp::FloorMod => int_floor_mod(left, right),
        BinaryOp::FloorDiv => int_floor_div(left, right),
        BinaryOp::Pow => int_pow(left, right),
    }
}

/// `Maximum`/`Minimum`/`Average` over the evaluated inputs in int mode
/// (`ints/Maximum`, `Minimum`, `Average`). Maximum starts at
/// `-2147483648` and minimum at `2147483647`, as in Java; an empty `Average` is 0.
pub fn int_aggregate(op: AggregateOp, values: &[i32]) -> i32 {
    match op {
        AggregateOp::Max => values.iter().fold(i32::MIN, |a, &v| a.max(v)),
        AggregateOp::Min => values.iter().fold(i32::MAX, |a, &v| a.min(v)),
        AggregateOp::Average => {
            let count = values.len() as i64;
            if count == 0 {
                return 0;
            }
            let sum: i64 = values.iter().map(|&v| v as i64).sum();
            long_to_int_safe(sum / count)
        }
    }
}

/// `Math.max(float, float)`: NaN propagates, and `-0.0` is less than `0.0`.
fn java_max(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { b } else { a };
    }
    if a >= b {
        a
    } else {
        b
    }
}

/// `Math.min(float, float)`: NaN propagates, and `-0.0` is less than `0.0`.
fn java_min(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    if a <= b {
        a
    } else {
        b
    }
}

/// `UnaryProvider` operators in float mode (`floats/* Java`). `FromInt`/`FromFloat` change the
/// mode and are resolved by the evaluator, so they pass the value through here.
pub fn float_unary(op: UnaryOp, x: f32) -> f32 {
    match op {
        // `Mth.abs` (`floats/Absolute`).
        UnaryOp::Abs => x.abs(),
        // `floats/Negate`.
        UnaryOp::Negate => -x,
        // `(float)Math.floor` (`floats/Floor`).
        UnaryOp::Floor => x.floor(),
        // `Mth.ceil(float)` is `(int)Math.ceil(v)` (`Mth`), widened to float.
        UnaryOp::Ceil => (x.ceil() as i32) as f32,
        // `Math.round(float)` returns an int (`floats/Round`).
        UnaryOp::Round => round_half_up(x) as f32,
        // `floats/Truncate`: floor above zero, ceil otherwise.
        UnaryOp::Truncate => x.trunc(),
        // `Mth.sin`/`Mth.cos` (`floats/Sine`, `Cosine`).
        UnaryOp::Sin => mc_rules::mth::sin(x as f64),
        UnaryOp::Cos => mc_rules::mth::cos(x as f64),
        // `Mth.sqrt(float)` = `(float)Math.sqrt(x)` (`Mth`).
        UnaryOp::SquareRoot => x.sqrt(),
        UnaryOp::FromInt | UnaryOp::FromFloat => x,
    }
}

/// `BinaryProvider`/`PowerProvider` operators in float mode. `Modulus.getFloatUnsafe`
/// (`floats/Modulus`) gives NaN for a zero divisor; `Power.getFloatUnsafe`
/// (`floats/Power`) gives NaN for 0^0. `floor_mod`/`floor_div` have no float registry
/// entry, so they run on the rounded operands.
pub fn float_binary(op: BinaryOp, left: f32, right: f32) -> f32 {
    match op {
        BinaryOp::Sub => left - right,
        BinaryOp::Mod => {
            if right == 0.0 {
                f32::NAN
            } else {
                left % right
            }
        }
        BinaryOp::Pow => {
            if left == 0.0 && right == 0.0 {
                f32::NAN
            } else {
                (left as f64).powf(right as f64) as f32
            }
        }
        BinaryOp::FloorMod => int_floor_mod(round_half_up(left), round_half_up(right)) as f32,
        BinaryOp::FloorDiv => int_floor_div(round_half_up(left), round_half_up(right)) as f32,
    }
}

/// `Maximum`/`Minimum`/`Average` over the evaluated inputs in float mode
/// (`floats/Maximum`, `Minimum`, `Average`). Maximum starts at
/// `-3.4028235E38` and minimum at `3.4028235E38`.
pub fn float_aggregate(op: AggregateOp, values: &[f32]) -> f32 {
    match op {
        AggregateOp::Max => values.iter().fold(-3.4028235E38_f32, |a, &v| java_max(a, v)),
        AggregateOp::Min => values.iter().fold(3.4028235E38_f32, |a, &v| java_min(a, v)),
        AggregateOp::Average => {
            let mut sum = 0.0_f32;
            for &v in values {
                sum += v;
            }
            sum / values.len() as f32
        }
    }
}

/// `Length.getFloatUnsafe` (`floats/Length`): `Mth.sqrt` of the float sum of squares.
pub fn float_length(values: &[f32]) -> f32 {
    let mut sum_of_squares = 0.0_f32;
    for &v in values {
        sum_of_squares += v * v;
    }
    sum_of_squares.sqrt()
}
