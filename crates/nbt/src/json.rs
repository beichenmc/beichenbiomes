//! `json_to_nbt` — vanilla `Dynamic.convert(JsonOps, NbtOps)` semantics
//! (`JsonOps.convertTo`, reference from datafixerupper 9.0.19), the conversion
//! used when JSON text components serialize to NBT on the wire
//! (`ComponentSerialization` under `RegistryOps<NbtOps>`).
//!
//! Mapping:
//! - object → `Compound` (keys in JSON order — requires `serde_json`'s
//!   `preserve_order` feature, enabled in this crate's manifest)
//! - array → `List`. Heterogeneous element types are legal in our `List`; the
//!   binary codec emits vanilla's `{"": v}` wrapper elements when ids differ
//!   (`ListTag.wrapIfNeeded`), so the wire form matches `NbtOps.createList`.
//! - `null` → `Tag::End` (`ops.empty()` — `EndTag.INSTANCE`)
//! - string → `String`, bool → `Byte` (`createBoolean`)
//! - number → *smallest fitting type* via `BigDecimal` semantics:
//!   `longValueExact` succeeds → `Byte`/`Short`/`Int`/`Long` (first that
//!   round-trips), else `doubleValue` → `Float` if the f64→f32 cast is exact,
//!   else `Double`. So `500.0` → `Int`, `0.5` → `Float`, `0.1` → `Double`,
//!   `1e40` → `Double`, `5e2` → `Int` (500).
//!
//! Requires `serde_json` `arbitrary_precision` so the raw JSON literal survives
//! into conversion — without it a u64-range integer or `1e40` literal has
//! already lost precision before we see it.

use crate::{Compound, List, Tag};
use serde_json::Value;

/// Convert a JSON value to a [`Tag`] exactly as `JsonOps.convertTo(NbtOps, v)`.
pub fn json_to_nbt(v: &Value) -> Tag {
    match v {
        Value::Object(map) => {
            let mut c = Compound::new();
            for (k, val) in map {
                c.insert(k.clone(), json_to_nbt(val));
            }
            Tag::Compound(c)
        }
        Value::Array(items) => {
            // DynamicOps.convertList → NbtOps.createList → new ListTag(elements).
            Tag::List(List(items.iter().map(json_to_nbt).collect()))
        }
        Value::Null => Tag::End, // ops.empty()
        Value::Bool(b) => Tag::Byte(i8::from(*b)), // createBoolean → ByteTag
        Value::String(s) => Tag::String(s.clone()),
        Value::Number(n) => json_number_to_nbt(n),
    }
}

/// `Dynamic.convert(NbtOps, JsonOps)`: an NBT [`Tag`] as the JSON tree the
/// JSON-driven codecs read. The inverse of [`json_to_nbt`] over the types JSON
/// can hold (`End` → `null`, arrays → JSON arrays, every number by value).
pub fn nbt_to_json(tag: &Tag) -> Value {
    match tag {
        Tag::End => Value::Null,
        Tag::Byte(v) => Value::from(*v),
        Tag::Short(v) => Value::from(*v),
        Tag::Int(v) => Value::from(*v),
        Tag::Long(v) => Value::from(*v),
        Tag::Float(v) => Value::from(f64::from(*v)),
        Tag::Double(v) => Value::from(*v),
        Tag::ByteArray(v) => Value::Array(v.iter().map(|b| Value::from(*b)).collect()),
        Tag::String(s) => Value::String(s.clone()),
        Tag::List(list) => Value::Array(list.0.iter().map(nbt_to_json).collect()),
        Tag::Compound(c) => Value::Object(c.iter().map(|(k, v)| (k.to_string(), nbt_to_json(v))).collect()),
        Tag::IntArray(v) => Value::Array(v.iter().map(|i| Value::from(*i)).collect()),
        Tag::LongArray(v) => Value::Array(v.iter().map(|i| Value::from(*i)).collect()),
    }
}

/// `JsonOps.convertTo` number branch: `getAsBigDecimal()` then
/// `longValueExact` → smallest int type, else `doubleValue` → Float iff the
/// f64→f32→f64 round-trip is exact, else Double.
fn json_number_to_nbt(n: &serde_json::Number) -> Tag {
    // The raw literal: with arbitrary_precision this is the exact JSON text;
    // without it, `to_string` still reproduces the parsed i64/u64/f64 value.
    let lit = n.to_string();
    if let Some(v) = big_decimal_long_value_exact(&lit) {
        // Java: (byte)(int)l == l ? byte : (short)(int)l == l ? short :
        //       (int)l == l ? int : long
        if (v as i8) as i64 == v {
            return Tag::Byte(v as i8);
        }
        if (v as i16) as i64 == v {
            return Tag::Short(v as i16);
        }
        if (v as i32) as i64 == v {
            return Tag::Int(v as i32);
        }
        return Tag::Long(v);
    }
    // Non-integral path: BigDecimal.doubleValue() ≈ f64 parse.
    let d: f64 = lit.parse().unwrap_or(f64::NAN);
    if (d as f32) as f64 == d {
        return Tag::Float(d as f32);
    }
    Tag::Double(d)
}

/// `BigDecimal(s).longValueExact()`: the exact integer value of the literal if
/// it is integral and fits in `i64`, else `None` (the `ArithmeticException`
/// path). Handles `E/e` exponents, decimal points, leading signs.
fn big_decimal_long_value_exact(lit: &str) -> Option<i64> {
    let s = lit.trim();
    if s.is_empty() {
        return None;
    }
    let s = s.strip_prefix('+').unwrap_or(s);
    let neg = s.starts_with('-');
    let s = s.strip_prefix('-').unwrap_or(s);
    // split exponent
    let (mantissa, exp10) = match s.find(['e', 'E']) {
        Some(i) => {
            let e: i64 = s[i + 1..].parse().ok()?;
            (&s[..i], e)
        }
        None => (s, 0),
    };
    // split decimal point
    let (int_part, frac_part) = match mantissa.find('.') {
        Some(i) => (&mantissa[..i], &mantissa[i + 1..]),
        None => (mantissa, ""),
    };
    if frac_part.contains('.') {
        return None;
    }
    let digits_str = format!("{int_part}{frac_part}");
    if digits_str.is_empty() || !digits_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // value = digits * 10^(exp10 - frac_len); scale = frac_len - exp10
    let frac_len = i64::try_from(frac_part.len()).ok()?;
    let scale = frac_len.checked_sub(exp10)?;
    let digits: i128 = digits_str.parse().ok()?; // >38 digits → None → double path
    if digits == 0 {
        return Some(0);
    }
    let unscaled: i128 = if scale <= 0 {
        // multiply by 10^-scale — guard u32 conversion against truncation (e.g. 1e4294967296)
        let exp_u32 = scale.checked_neg().and_then(|v| u32::try_from(v).ok())?;
        let pow = 10i128.checked_pow(exp_u32)?;
        digits.checked_mul(pow)?
    } else {
        // An i128 has at most 39 decimal digits; non-zero digits cannot have >38 trailing zeros.
        if scale > 38 {
            return None;
        }
        // need `scale` trailing zeros for an exact integer
        let mut d = digits;
        for _ in 0..scale {
            if d % 10 != 0 {
                return None; // not integral
            }
            d /= 10;
        }
        d
    };
    let signed = if neg { -unscaled } else { unscaled };
    if signed >= i64::MIN as i128 && signed <= i64::MAX as i128 {
        Some(signed as i64)
    } else {
        None
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn extreme_scientific_exponents_do_not_truncate_or_spin() {
        // 1e4294967296 previously truncated (-scale) as u32 to 0, returning Some(1).
        assert_eq!(big_decimal_long_value_exact("1e4294967296"), None);
        assert_eq!(big_decimal_long_value_exact("1e-999999999"), None);
        assert_eq!(big_decimal_long_value_exact("1e-9223372036854775807"), None);
        assert_eq!(big_decimal_long_value_exact("1e9223372036854775807"), None);
        assert_eq!(big_decimal_long_value_exact("0e4294967296"), Some(0));
        assert_eq!(big_decimal_long_value_exact("1200e-2"), Some(12));
        assert_eq!(big_decimal_long_value_exact("12e2"), Some(1200));
    }
}
