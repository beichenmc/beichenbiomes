//! Vanilla `Mth` helpers used by worldgen (`Mth`).
//! Transcendentals go through `libm` (ARCHITECTURE.md). `floor` and `sqrt`
//! are exempt: they are correctly-rounded IEEE-754 operations — hardware
//! `sqrtsd`/`roundsd` and the `as`-cast truncation give exactly the correctly
//! rounded result on every platform, so the determinism argument that sends
//! `sin`/`pow`/`log` through `libm` does not apply, and the software routine
//! was ~6% of a pregen profile on its own.

/// Java `(int)Math.floor(v)` (`Mth`). `v as i32` truncates toward
/// zero, saturates at `i32::MIN`/`MAX` and maps NaN to 0 — exactly Java's
/// narrowing conversion — so the only fix a floor needs is `v < i` → `i - 1`
/// (skipped at `i32::MIN`, where `floor(v)` casts to `i32::MIN` anyway).
#[inline(always)]
pub fn floor(v: f64) -> i32 {
    let i = v as i32;
    if i != i32::MIN && (i as f64) > v {
        i - 1
    } else {
        i
    }
}

/// Java `(int)Math.floor(v)` for f32 (`Mth`).
#[inline(always)]
pub fn floor_f32(v: f32) -> i32 {
    let i = v as i32;
    if i != i32::MIN && (i as f32) > v {
        i - 1
    } else {
        i
    }
}

/// Java `(long)Math.floor(v)` (`Mth`).
#[inline]
pub fn lfloor(v: f64) -> i64 {
    let i = v as i64;
    if i != i64::MIN && (i as f64) > v {
        i - 1
    } else {
        i
    }
}


/// `Mth.lerp` (`Mth`).
#[inline(always)]
pub fn lerp(alpha: f64, p0: f64, p1: f64) -> f64 {
    p0 + alpha * (p1 - p0)
}

/// `Mth.lerp` float (`Mth`).
#[inline(always)]
pub fn lerp_f32(alpha: f32, p0: f32, p1: f32) -> f32 {
    p0 + alpha * (p1 - p0)
}

/// `Mth.lerp2` (`Mth`).
#[inline(always)]
pub fn lerp2(a1: f64, a2: f64, x00: f64, x10: f64, x01: f64, x11: f64) -> f64 {
    lerp(a2, lerp(a1, x00, x10), lerp(a1, x01, x11))
}

/// `Mth.lerp3` (`Mth`).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn lerp3(
    a1: f64,
    a2: f64,
    a3: f64,
    x000: f64,
    x100: f64,
    x010: f64,
    x110: f64,
    x001: f64,
    x101: f64,
    x011: f64,
    x111: f64,
) -> f64 {
    lerp(a3, lerp2(a1, a2, x000, x100, x010, x110), lerp2(a1, a2, x001, x101, x011, x111))
}

/// `Mth.smoothstep` (`Mth`).
#[inline(always)]
pub fn smoothstep(x: f64) -> f64 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// `Mth.smoothstep` float (`Mth`): 26.3's noise stack samples in
/// `float`, so the octave fade is f32.
#[inline(always)]
pub fn smoothstep_f32(x: f32) -> f32 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// `Mth.lerp2` float (`Mth`).
#[inline(always)]
pub fn lerp2_f32(a1: f32, a2: f32, x00: f32, x10: f32, x01: f32, x11: f32) -> f32 {
    lerp_f32(a2, lerp_f32(a1, x00, x10), lerp_f32(a1, x01, x11))
}

/// `Mth.lerp3` float (`Mth`).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn lerp3_f32(
    a1: f32,
    a2: f32,
    a3: f32,
    x000: f32,
    x100: f32,
    x010: f32,
    x110: f32,
    x001: f32,
    x101: f32,
    x011: f32,
    x111: f32,
) -> f32 {
    lerp_f32(
        a3,
        lerp2_f32(a1, a2, x000, x100, x010, x110),
        lerp2_f32(a1, a2, x001, x101, x011, x111),
    )
}

/// `Mth.smoothstepDerivative` (`Mth`).
#[inline]
pub fn smoothstep_derivative(x: f64) -> f64 {
    30.0 * x * x * (x - 1.0) * (x - 1.0)
}

/// `Mth.clampedLerp` (`Mth`).
#[inline]
pub fn clamped_lerp(factor: f64, min: f64, max: f64) -> f64 {
    if factor < 0.0 {
        min
    } else if factor > 1.0 {
        max
    } else {
        lerp(factor, min, max)
    }
}

/// `Mth.inverseLerp` (`Mth`).
#[inline]
pub fn inverse_lerp(value: f64, min: f64, max: f64) -> f64 {
    (value - min) / (max - min)
}

/// `Mth.clampedMap` (`Mth`).
#[inline]
pub fn clamped_map(value: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    clamped_lerp(inverse_lerp(value, from_min, from_max), to_min, to_max)
}

/// `Mth.clamp` double (`Mth`). NaN-preserving: Java `Math.min`
/// returns NaN if either argument is NaN, unlike IEEE `f64::min`.
#[inline(always)]
pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// `Mth.clamp` float (`Mth`).
#[inline(always)]
pub fn clamp_f32(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Java `Math.min(double, double)` (`Ap2` min, signed-zero + NaN).
#[inline]
pub fn java_min(a: f64, b: f64) -> f64 {
    if a != a {
        a
    } else if a == 0.0 && b == 0.0 && b.to_bits() == (-0.0f64).to_bits() {
        b
    } else if a <= b {
        a
    } else {
        b
    }
}

/// Java `Math.max(double, double)`.
#[inline]
pub fn java_max(a: f64, b: f64) -> f64 {
    if a != a {
        a
    } else if a == 0.0 && b == 0.0 && a.to_bits() == (-0.0f64).to_bits() {
        b
    } else if a >= b {
        a
    } else {
        b
    }
}

/// Java `Math.max(float, float)` (`EndIslandDensityFunction`).
#[inline]
pub fn java_max_f32(a: f32, b: f32) -> f32 {
    if a != a {
        a
    } else if a == 0.0 && b == 0.0 && a.to_bits() == (-0.0f32).to_bits() {
        b
    } else if a >= b {
        a
    } else {
        b
    }
}

/// `PerlinNoise.wrap` (`PerlinNoise`).
#[inline]
pub fn wrap(x: f64) -> f64 {
    x - (lfloor(x / 3.3554432E7 + 0.5) as f64) * 3.3554432E7
}

/// `Mth.sqrt(float)` (`Mth`). `f32::sqrt` lowers to `llvm.sqrt`
/// → `sqrtss`, correctly rounded — the same bits `libm::sqrtf` computes.
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    x.sqrt()
}

/// `Mth.abs(float)`.
#[inline]
pub fn abs_f32(x: f32) -> f32 {
    x.abs()
}

/// `Mth.binarySearch` (`Mth`).
pub fn binary_search(mut from: i32, to: i32, mut pred: impl FnMut(i32) -> bool) -> i32 {
    let mut len = to - from;
    while len > 0 {
        let half = len / 2;
        let middle = from + half;
        if pred(middle) {
            len = half;
        } else {
            from = middle + 1;
            len -= half + 1;
        }
    }
    from
}

/// `Math.pow` via libm.
#[inline]
pub fn pow(a: f64, b: f64) -> f64 {
    libm::pow(a, b)
}

/// `Math.sqrt`: `f64::sqrt` lowers to `sqrtsd`, correctly rounded — the same
/// bits `libm::sqrt` computes (correctly-rounded IEEE ops are exempt from the
/// `libm` rule, like `floor` above).
#[inline]
pub fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

/// Java `Math.floorDiv`.
#[inline]
pub fn floor_div(x: i32, y: i32) -> i32 {
    x.div_euclid(y)
}

/// `Mth.square(int)` (`Mth`).
#[inline]
pub fn square_i32(x: i32) -> i32 {
    x.wrapping_mul(x)
}

/// `Mth.quantize` (`Mth`).
#[inline]
pub fn quantize(value: f64, quantize_resolution: i32) -> i32 {
    floor(value / quantize_resolution as f64) * quantize_resolution
}

/// `Mth.map` double (`Mth`).
#[inline]
pub fn map(value: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    lerp(inverse_lerp(value, from_min, from_max), to_min, to_max)
}

// `Mth.sin` / `Mth.cos` (`Mth`): one 65536-entry table, owned by `mc_rules::mth` and checked there against
// the 26.3 JVM digest. Re-exported so worldgen and the gameplay crates read the same entries.
pub use mc_rules::mth::{cos, sin};

#[cfg(test)]
mod floor_verify {
    use super::*;

    /// The cast-based `floor`/`lfloor`/`floor_f32` must agree with
    /// `(int|long)libm::floor(v)` at every edge the cast semantics bend:
    /// ±0, halves, NaN, ±inf, subnormals, integers near ±2^31/±2^63, and
    /// values past the integer range (where Java's cast saturates).
    #[test]
    fn floor_edges_match_libm_cast() {
        let vals64 = [
            0.0, -0.0, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5,
            f64::MIN_POSITIVE, -f64::MIN_POSITIVE,          // subnormal
            f64::NAN, f64::INFINITY, f64::NEG_INFINITY,
            2147483647.0, 2147483647.9999998, 2147483648.0, 2147483649.0,
            -2147483648.0, -2147483648.5, -2147483649.0, -2147483650.0,
            9223372036854775807.0, -9223372036854775808.0,  // ±2^63 exact f64s
            9223372036854775808.0, -9223372036854775809.0,
            9.0e18, -9.0e18, 1.0e30, -1.0e30,
            4503599627370495.5, 4503599627370496.0, -4503599627370496.0, // 2^53
            5.0e-324, -5.0e-324,
        ];
        for &v in &vals64 {
            assert_eq!(floor(v), libm::floor(v) as i32, "floor({v:?})");
            assert_eq!(lfloor(v), libm::floor(v) as i64, "lfloor({v:?})");
        }
        let vals32: Vec<f32> = vals64
            .iter()
            .map(|&v| v as f32)
            .chain([0.5f32, -0.5, 2147483647.0, 2147483520.0, -2147483648.0, -2147483904.0])
            .collect();
        for &v in &vals32 {
            assert_eq!(floor_f32(v), libm::floorf(v) as i32, "floor_f32({v:?})");
        }
        // Dense sweep around integers and half-boundaries.
        for i in -70..=70 {
            for d in [-1.5, -1.0, -0.75, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75, 1.0, 1.5] {
                let v = i as f64 + d;
                assert_eq!(floor(v), libm::floor(v) as i32, "floor({v:?})");
                assert_eq!(lfloor(v), libm::floor(v) as i64, "lfloor({v:?})");
                let f = v as f32;
                assert_eq!(floor_f32(f), libm::floorf(f) as i32, "floor_f32({f:?})");
            }
        }
        // Random bit patterns.
        let mut state = 0x9E3779B97F4A7C15u64;
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let v = f64::from_bits(state);
            assert_eq!(floor(v), libm::floor(v) as i32, "floor({v:?})");
            assert_eq!(lfloor(v), libm::floor(v) as i64, "lfloor({v:?})");
            let f = f32::from_bits((state >> 32) as u32);
            assert_eq!(floor_f32(f), libm::floorf(f) as i32, "floor_f32({f:?})");
        }
    }

    /// `sqrt`/`sqrtf` are correctly-rounded on hardware and libm alike.
    #[test]
    fn sqrt_edges_match_libm() {
        for i in 0..200_000u64 {
            let v = f64::from_bits(i.wrapping_mul(0x9E3779B97F4A7C15));
            if v.is_finite() {
                assert_eq!(sqrt(v).to_bits(), libm::sqrt(v).to_bits(), "sqrt({v:?})");
            }
            let f = f32::from_bits(i as u32);
            assert_eq!(sqrt_f32(f).to_bits(), libm::sqrtf(f).to_bits(), "sqrt_f32({f:?})");
        }
    }
}
