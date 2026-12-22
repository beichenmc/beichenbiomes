//! The 26.3 `net.minecraft.world.level.levelgen.synth.*` noise stack.
//!
//! 26.3 rebuilt this package (`docs/26.3-upgrade-diff.md` §7, "Removed classes
//! we cite"): `ImprovedNoise` and `PerlinSimplexNoise` are gone,
//! `PerlinNoise`/`SimplexNoise` extend a shared `GradientNoise`,
//! `NormalNoise` is a record of `{base_amplitude, base_octave, octave_count,
//! normalize, amplitude_modifiers}` that hands out a `NoiseStack`, and
//! `BlendedNoise` is a record of five scales. Every sample is **`float`**
//! (`Noise.get` returns `float`, `Noise`), so this module works in
//! `f32` and the fixtures compare `f32` bit patterns.
//!
//! This module replaces the 26.2 `crate::synth` types; `crate::synth` re-exports
//! what the rest of the crate still needs so the call sites did not churn.

use mc_random::RandomSource;

use crate::mth;

/// `GradientNoise.GRADIENT` (`GradientNoise`).
pub const GRADIENT: [[i32; 3]; 16] = [
    [1, 1, 0],
    [-1, 1, 0],
    [1, -1, 0],
    [-1, -1, 0],
    [1, 0, 1],
    [-1, 0, 1],
    [1, 0, -1],
    [-1, 0, -1],
    [0, 1, 1],
    [0, -1, 1],
    [0, 1, -1],
    [0, -1, -1],
    [1, 1, 0],
    [0, -1, 1],
    [-1, 1, 0],
    [0, -1, -1],
];

/// [`GRADIENT`] as `f32`. Every component is -1, 0 or 1, so each conversion is exact and the table holds the same
/// bits as `g as f32` at each use; it saves the three integer-to-float converts per corner in the Perlin sampler.
const GRADIENT_F32: [[f32; 3]; 16] = {
    let mut out = [[0.0f32; 3]; 16];
    let mut i = 0;
    while i < 16 {
        out[i] = [GRADIENT[i][0] as f32, GRADIENT[i][1] as f32, GRADIENT[i][2] as f32];
        i += 1;
    }
    out
};

/// `Gradient.dot(double, double, double)` (`GradientNoise`).
#[inline]
pub fn grad_dot(g: [i32; 3], x: f64, y: f64, z: f64) -> f64 {
    g[0] as f64 * x + g[1] as f64 * y + g[2] as f64 * z
}

/// `GradientNoise.wrap` (`GradientNoise`). `DEBUG_ENABLE_FARLANDS`
/// is false in a normal build, so this is the farlands wrap.
///
/// `HALF_ROUND_OFF` is `Math.nextDown(1.6777216E7)` — `1.6777216E7` is exactly
/// 16777216.0 as a double, and its predecessor is 16777215.999999998, NOT
/// 16777215.0 (`GradientNoise`). The `wrap` boundary therefore sits
/// one ULP below 2^24 and a coordinate between the two rounds differently.
#[cold]
#[inline(never)]
fn wrap_farlands(x: f64) -> f64 {
    x - mth::floor(x / 3.3554432E7 + 0.5) as f64 * 3.3554432E7
}

#[inline(always)]
pub fn wrap(x: f64) -> f64 {
    const HALF_ROUND_OFF: f64 = 16777215.999999998;
    if x >= -HALF_ROUND_OFF && x < HALF_ROUND_OFF {
        x
    } else {
        wrap_farlands(x)
    }
}

// ---------------------------------------------------------------------------
// GradientNoise
// ---------------------------------------------------------------------------

/// The state every 26.3 gradient noise shares (`GradientNoise`): a
/// 256-entry permutation table plus a per-noise offset.
#[derive(Clone, Debug)]
pub struct GradientNoise {
    pub perms: [u8; 256],
    /// Doubled copy of `perms` (`perms2[i] == perms[i & 255]`) so `xy + z0` and
    /// `xy + z0 + 1` (for `xy <= 255`, `z0 <= 255`) index without `& 0xFF` masks.
    pub(crate) perms2: [u8; 512],
    pub offset_x: f64,
    pub offset_y: f64,
    pub offset_z: f64,
}

impl GradientNoise {
    /// `GradientNoise(RandomSource)` / `(RandomSource, double)`
    /// (`GradientNoise`).
    pub fn new(random: &mut RandomSource, noise_offset_scale: f64) -> Self {
        let offset_x = random.next_double() * noise_offset_scale;
        let offset_y = random.next_double() * noise_offset_scale;
        let offset_z = random.next_double() * noise_offset_scale;
        let mut perms = [0u8; 256];
        for (i, slot) in perms.iter_mut().enumerate() {
            *slot = i as u8;
        }
        for i in 0..256 {
            let offset = random.next_int_bound(256 - i as i32) as usize;
            perms.swap(i, offset + i);
        }
        let mut perms2 = [0u8; 512];
        perms2[..256].copy_from_slice(&perms);
        perms2[256..].copy_from_slice(&perms);
        Self {
            perms,
            perms2,
            offset_x,
            offset_y,
            offset_z,
        }
    }

    /// `GradientNoise.permute` (`GradientNoise`).
    #[inline]
    pub fn permute(&self, x: i32) -> i32 {
        (self.perms[(x as u32 as usize) & 0xFF] & 0xFF) as i32
    }

    /// `GradientNoise.permuteToGrad` (`GradientNoise`).
    #[inline]
    pub fn permute_to_grad(&self, x: i32) -> [i32; 3] {
        GRADIENT[(self.permute(x) & 15) as usize]
    }

    /// `GradientNoise.gradDot` (`GradientNoise`).
    #[inline]
    pub fn grad_dot(&self, hash: i32, x: f32, y: f32, z: f32) -> f32 {
        let g = GRADIENT_F32[(hash & 15) as usize];
        g[0] * x + g[1] * y + g[2] * z
    }
}

// ---------------------------------------------------------------------------
// PerlinNoise
// ---------------------------------------------------------------------------

/// `PerlinNoise` (`PerlinNoise`).
#[derive(Clone, Debug)]
pub struct PerlinNoise {
    pub base: GradientNoise,
}

impl PerlinNoise {
    /// `PerlinNoise.RANGE = Interval.ofSymmetric(2.0F)` (`PerlinNoise`).
    pub const RANGE: f32 = 2.0;

    /// Strict upper bound on `|PerlinNoise::get(x, y, z)|` in IEEE-754 `f32`.
    /// The exact analytical supremum over `(u, v, w) ∈ [0, 1]^3` with unit-axis
    /// gradient vectors `(±1, ±1, 0)` (and permutations) is `1.03635381…`;
    /// `1.037` adds >6e-4 margin above worst-case `f32` `smoothstep`/`lerp3`
    /// rounding. Note: applies strictly to `PerlinNoise` (NOT `SmearedPerlinNoise`,
    /// which can reach `1.50` due to decoupled `y_alpha`/`fudged`).
    pub const TIGHT_ABS_BOUND: f32 = 1.037;

    /// `PerlinNoise(RandomSource)` (`PerlinNoise`).
    pub fn new(random: &mut RandomSource) -> Self {
        Self {
            base: GradientNoise::new(random, 256.0),
        }
    }

    /// `PerlinNoise.get(double, double, double)` (`PerlinNoise`).
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.base.offset_x;
        let y = wrap(y) + self.base.offset_y;
        let z = wrap(z) + self.base.offset_z;
        let floor_x = mth::floor(x);
        let floor_y = mth::floor(y);
        let floor_z = mth::floor(z);
        let relative_x = (x - floor_x as f64) as f32;
        let relative_y = (y - floor_y as f64) as f32;
        let relative_z = (z - floor_z as f64) as f32;
        self.sample_and_lerp(
            floor_x, floor_y, floor_z, relative_x, relative_y, relative_z, relative_y,
        )
    }

    /// `PerlinNoise.get(double, double)`: `get(wrap(x), 0.0, wrap(y))`
    /// (`PerlinNoise`).
    pub fn get_2d(&self, x: f64, y: f64) -> f32 {
        self.get(wrap(x), 0.0, wrap(y))
    }

    /// `PerlinNoise.addToVolume` (`PerlinNoise`) for one volume
    /// sample. This is NOT `get(blockX*xzScale, blockY*yScale, blockZ*xzScale)`:
    /// the volume path wraps `block * scale` first and multiplies the *frequency*
    /// in afterwards (`wrap(volume.blockZ(indexZ) * xzScale)`), and it
    /// accumulates the eight gradients as `dotXz + gradY * relativeY` instead of
    /// a single `dot`. Both are f32, so the two paths round differently and a
    /// `NoiseStack` sampled through a volume must use this one.
    #[allow(clippy::too_many_arguments)]
    pub fn add_to_volume(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        xz_scale: f64,
        y_scale: f64,
        amplitude: f32,
    ) -> f32 {
        let base = &self.base;
        let z = wrap(block_z as f64 * xz_scale) + base.offset_z;
        let floor_z = mth::floor(z);
        let relative_z = (z - floor_z as f64) as f32;
        let alpha_z = mth::smoothstep_f32(relative_z);

        let x = wrap(block_x as f64 * xz_scale) + base.offset_x;
        let floor_x = mth::floor(x);
        let relative_x = (x - floor_x as f64) as f32;
        let x0 = base.permute(floor_x);
        let x1 = base.permute(floor_x + 1);
        let alpha_x = mth::smoothstep_f32(relative_x);

        let y = wrap(block_y as f64 * y_scale) + base.offset_y;
        let floor_y = mth::floor(y);
        let relative_y = (y - floor_y as f64) as f32;
        let alpha_y = mth::smoothstep_f32(relative_y);

        let xy00 = base.permute(x0 + floor_y);
        let xy01 = base.permute(x0 + floor_y + 1);
        let xy10 = base.permute(x1 + floor_y);
        let xy11 = base.permute(x1 + floor_y + 1);
        let g000 = base.permute_to_grad(xy00 + floor_z);
        let d000xz = g000[0] as f32 * relative_x + g000[2] as f32 * relative_z;
        let g000y = g000[1] as f32;
        let g100 = base.permute_to_grad(xy10 + floor_z);
        let d100xz = g100[0] as f32 * (relative_x - 1.0) + g100[2] as f32 * relative_z;
        let g100y = g100[1] as f32;
        let g010 = base.permute_to_grad(xy01 + floor_z);
        let d010xz = g010[0] as f32 * relative_x + g010[2] as f32 * relative_z;
        let g010y = g010[1] as f32;
        let g110 = base.permute_to_grad(xy11 + floor_z);
        let d110xz = g110[0] as f32 * (relative_x - 1.0) + g110[2] as f32 * relative_z;
        let g110y = g110[1] as f32;
        let g001 = base.permute_to_grad(xy00 + floor_z + 1);
        let d001xz = g001[0] as f32 * relative_x + g001[2] as f32 * (relative_z - 1.0);
        let g001y = g001[1] as f32;
        let g101 = base.permute_to_grad(xy10 + floor_z + 1);
        let d101xz = g101[0] as f32 * (relative_x - 1.0) + g101[2] as f32 * (relative_z - 1.0);
        let g101y = g101[1] as f32;
        let g011 = base.permute_to_grad(xy01 + floor_z + 1);
        let d011xz = g011[0] as f32 * relative_x + g011[2] as f32 * (relative_z - 1.0);
        let g011y = g011[1] as f32;
        let g111 = base.permute_to_grad(xy11 + floor_z + 1);
        let d111xz = g111[0] as f32 * (relative_x - 1.0) + g111[2] as f32 * (relative_z - 1.0);
        let g111y = g111[1] as f32;

        amplitude
            * mth::lerp3_f32(
                alpha_x,
                alpha_y,
                alpha_z,
                d000xz + g000y * relative_y,
                d100xz + g100y * relative_y,
                d010xz + g010y * (relative_y - 1.0),
                d110xz + g110y * (relative_y - 1.0),
                d001xz + g001y * relative_y,
                d101xz + g101y * relative_y,
                d011xz + g011y * (relative_y - 1.0),
                d111xz + g111y * (relative_y - 1.0),
            )
    }

    /// `PerlinNoise.sampleAndLerp` (`PerlinNoise`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_and_lerp(
        &self,
        x: i32,
        y: i32,
        z: i32,
        relative_x: f32,
        relative_y: f32,
        relative_z: f32,
        original_relative_y: f32,
    ) -> f32 {
        let base = &self.base;
        let x0 = base.permute(x);
        let x1 = base.permute(x + 1);
        let x_alpha = mth::smoothstep_f32(relative_x);
        let y_alpha = mth::smoothstep_f32(original_relative_y);
        let z_alpha = mth::smoothstep_f32(relative_z);
        self.sample_corners(
            x0, x1, y, z, relative_x, relative_y, relative_z, x_alpha, y_alpha, z_alpha,
        )
    }

    /// The eight corner gradients of one cell and their lerp (`PerlinNoise.sampleAndLerp`, `PerlinNoise`),
    /// from the x-plane permutations `x0`/`x1` on. The x and z terms are passed in so [`PerlinColumn`] can hoist them.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn sample_corners(
        &self,
        x0: i32,
        x1: i32,
        y: i32,
        z: i32,
        relative_x: f32,
        relative_y: f32,
        relative_z: f32,
        x_alpha: f32,
        y_alpha: f32,
        z_alpha: f32,
    ) -> f32 {
        let base = &self.base;
        let xy00 = base.permute(x0 + y);
        let xy01 = base.permute(x0 + y + 1);
        let xy10 = base.permute(x1 + y);
        let xy11 = base.permute(x1 + y + 1);
        let d000 = base.grad_dot(base.permute(xy00 + z), relative_x, relative_y, relative_z);
        let d100 = base.grad_dot(base.permute(xy10 + z), relative_x - 1.0, relative_y, relative_z);
        let d010 = base.grad_dot(base.permute(xy01 + z), relative_x, relative_y - 1.0, relative_z);
        let d110 = base.grad_dot(
            base.permute(xy11 + z),
            relative_x - 1.0,
            relative_y - 1.0,
            relative_z,
        );
        let d001 = base.grad_dot(
            base.permute(xy00 + z + 1),
            relative_x,
            relative_y,
            relative_z - 1.0,
        );
        let d101 = base.grad_dot(
            base.permute(xy10 + z + 1),
            relative_x - 1.0,
            relative_y,
            relative_z - 1.0,
        );
        let d011 = base.grad_dot(
            base.permute(xy01 + z + 1),
            relative_x,
            relative_y - 1.0,
            relative_z - 1.0,
        );
        let d111 = base.grad_dot(
            base.permute(xy11 + z + 1),
            relative_x - 1.0,
            relative_y - 1.0,
            relative_z - 1.0,
        );
        mth::lerp3_f32(
            x_alpha, y_alpha, z_alpha, d000, d100, d010, d110, d001, d101, d011, d111,
        )
    }

    /// The x and z terms of [`PerlinNoise::get`] at one `(x, z)`: the wrapped and floored coordinates, the relatives,
    /// the fades and the x-plane permutations. None of them depends on y, so a column of y samples computes them once.
    pub fn column(&self, x: f64, z: f64) -> PerlinColumn {
        let x = wrap(x) + self.base.offset_x;
        let z = wrap(z) + self.base.offset_z;
        let floor_x = mth::floor(x);
        let floor_z = mth::floor(z);
        let relative_x = (x - floor_x as f64) as f32;
        let relative_z = (z - floor_z as f64) as f32;
        PerlinColumn {
            floor_z,
            relative_x,
            relative_z,
            x_alpha: mth::smoothstep_f32(relative_x),
            z_alpha: mth::smoothstep_f32(relative_z),
            x0: self.base.permute(floor_x),
            x1: self.base.permute(floor_x + 1),
        }
    }

    /// [`PerlinNoise::get`] at `(x, y, z)` of the column built by [`PerlinNoise::column`] for `(x, z)`: the same
    /// operations in the same order as `get`, with the y terms computed here.
    #[inline]
    pub fn get_in_column(&self, column: &PerlinColumn, y: f64) -> f32 {
        let y = wrap(y) + self.base.offset_y;
        let floor_y = mth::floor(y);
        let relative_y = (y - floor_y as f64) as f32;
        let y_alpha = mth::smoothstep_f32(relative_y);
        self.sample_corners(
            column.x0,
            column.x1,
            floor_y,
            column.floor_z,
            column.relative_x,
            relative_y,
            column.relative_z,
            column.x_alpha,
            y_alpha,
            column.z_alpha,
        )
    }
}

/// The y-independent terms of one Perlin octave at an `(x, z)` column (see [`PerlinNoise::column`]).
#[derive(Clone, Copy, Debug)]
pub struct PerlinColumn {
    floor_z: i32,
    relative_x: f32,
    relative_z: f32,
    x_alpha: f32,
    z_alpha: f32,
    x0: i32,
    x1: i32,
}

impl PerlinColumn {
    const EMPTY: Self = Self {
        floor_z: 0,
        relative_x: 0.0,
        relative_z: 0.0,
        x_alpha: 0.0,
        z_alpha: 0.0,
        x0: 0,
        x1: 0,
    };
}

// ---------------------------------------------------------------------------
// SmearedPerlinNoise
// ---------------------------------------------------------------------------

/// `SmearedPerlinNoise` (`SmearedPerlinNoise`): the blended-noise
/// octave, which fudges Y toward a multiple of `fudgeYScale`.
#[derive(Clone, Debug)]
pub struct SmearedPerlinNoise {
    pub perlin: PerlinNoise,
    pub fudge_y_scale: f64,
}

impl SmearedPerlinNoise {
    pub fn new(random: &mut RandomSource, fudge_y_scale: f64) -> Self {
        Self {
            perlin: PerlinNoise::new(random),
            fudge_y_scale,
        }
    }

    /// `SmearedPerlinNoise.range(fudgeYScale)`
    /// (`SmearedPerlinNoise`).
    pub fn range(fudge_y_scale: f64) -> f32 {
        (fudge_y_scale.abs() + 2.0) as f32
    }

    /// `SmearedPerlinNoise.get(double, double, double)`
    /// (`SmearedPerlinNoise`).
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        let xx = wrap(x) + self.perlin.base.offset_x;
        let yy = wrap(y) + self.perlin.base.offset_y;
        let zz = wrap(z) + self.perlin.base.offset_z;
        let floor_x = mth::floor(xx);
        let floor_y = mth::floor(yy);
        let floor_z = mth::floor(zz);
        let relative_x = (xx - floor_x as f64) as f32;
        let relative_y = yy - floor_y as f64;
        let relative_z = (zz - floor_z as f64) as f32;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        self.perlin.sample_and_lerp(
            floor_x,
            floor_y,
            floor_z,
            relative_x,
            fudged,
            relative_z,
            relative_y as f32,
        )
    }

    /// Column-hoisted [`SmearedPerlinNoise::get`]: reuses `x`/`z` terms from [`PerlinNoise::column`].
    #[inline]
    pub fn get_in_column(&self, column: &PerlinColumn, y: f64) -> f32 {
        let yy = wrap(y) + self.perlin.base.offset_y;
        let floor_y = mth::floor(yy);
        let relative_y = yy - floor_y as f64;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        self.perlin.sample_corners(
            column.x0,
            column.x1,
            floor_y,
            column.floor_z,
            column.relative_x,
            fudged,
            column.relative_z,
            column.x_alpha,
            y_alpha,
            column.z_alpha,
        )
    }

    /// `SmearedPerlinNoise.computeFudgeY` (`SmearedPerlinNoise`).
    fn compute_fudge_y(&self, original_y: f64, relative_y: f64) -> f64 {
        let fudge_limit = if original_y >= 0.0 && original_y < relative_y {
            original_y
        } else {
            relative_y
        };
        mth::floor(fudge_limit / self.fudge_y_scale + 1.0000000116860974E-7) as f64
            * self.fudge_y_scale
    }
}

// ---------------------------------------------------------------------------
// FastHashPerlin & FastHashSmearedPerlin (beichen:vanilla_turbo)
// ---------------------------------------------------------------------------

const FAST_HASH_PX: u32 = 0x9E37_79B1;
const FAST_HASH_PY: u32 = 0x85EB_CA77;
const FAST_HASH_PZ: u32 = 0xC2B2_AE3D;
const FAST_HASH_MIX: u32 = 0x27D4_EB2F;

#[inline(always)]
fn fast_hash_finish(mut h: u32) -> u32 {
    h ^= h >> 15;
    h = h.wrapping_mul(FAST_HASH_MIX);
    h ^= h >> 13;
    h & 15
}

/// Branchless 12-direction Perlin gradient dot product matching [`GRADIENT`] 0..16
/// identically (same mean 0, exact same `STANDARD_DEVIATION = 0.27022478`, exact
/// same `TIGHT_ABS_BOUND = 1.037`) using zero multiplications and zero memory reads.
#[inline(always)]
fn fast_grad_dot(h: u32, x: f32, y: f32, z: f32) -> f32 {
    let u = if h < 8 { x } else { y };
    let v = if h < 4 {
        y
    } else if (h & 13) == 12 {
        x
    } else {
        z
    };
    let a = f32::from_bits(u.to_bits() ^ (h << 31));
    let b = f32::from_bits(v.to_bits() ^ ((h & 2) << 30));
    a + b
}

/// Permutation-table-free Perlin gradient noise used by `WorldgenMode::VanillaTurbo`.
///
/// Replaces the 512-byte `perms2` lookup table with pure-register 32-bit integer
/// lattice hashing and branchless sign-XOR gradient evaluation. Produces the exact
/// same gradient set, variance, smoothstep curve, and strict `TIGHT_ABS_BOUND` as
/// IEEE-754 fused multiply-add smoothstep (`t^3 * (t * (t * 6 - 15) + 10)`) used
/// exclusively by `beichen:vanilla_turbo`'s [`FastHashPerlin`] / [`FastHashSmearedPerlin`]
/// so scalar, AVX2+FMA (`_mm256_fmadd_ps`), AVX-512 (`_mm512_fmadd_ps`), and ARM64 NEON
/// remain bit-identical while cutting smoothstep latency in half.
/// Never used by bit-exact vanilla [`PerlinNoise`].
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
#[inline]
unsafe fn fast_smoothstep_x86_fma(t: f32) -> f32 {
    #[allow(unreachable_code)]
    let t3 = t * t * t;
    let poly = t.mul_add(t.mul_add(6.0, -15.0), 10.0);
    t3 * poly
}

#[inline(always)]
fn fast_smoothstep_fma(t: f32) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        #[cfg(target_feature = "fma")]
        {
            return unsafe { fast_smoothstep_x86_fma(t) };
        }
        #[cfg(not(target_feature = "fma"))]
        if std::arch::is_x86_feature_detected!("fma") {
            return unsafe { fast_smoothstep_x86_fma(t) };
        }
    }
    #[allow(unreachable_code)]
    let t3 = t * t * t;
    let poly = t.mul_add(t.mul_add(6.0, -15.0), 10.0);
    t3 * poly
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn fast_lerp3_x86_fma(
    ax: f32,
    ay: f32,
    az: f32,
    c000: f32,
    c100: f32,
    c010: f32,
    c110: f32,
    c001: f32,
    c101: f32,
    c011: f32,
    c111: f32,
) -> f32 {
    #[allow(unreachable_code)]
    let lx00 = ax.mul_add(c100 - c000, c000);
    let lx10 = ax.mul_add(c110 - c010, c010);
    let lx01 = ax.mul_add(c101 - c001, c001);
    let lx11 = ax.mul_add(c111 - c011, c011);
    let ly0 = ay.mul_add(lx10 - lx00, lx00);
    let ly1 = ay.mul_add(lx11 - lx01, lx01);
    az.mul_add(ly1 - ly0, ly0)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn fast_lerp3_fma(
    ax: f32,
    ay: f32,
    az: f32,
    c000: f32,
    c100: f32,
    c010: f32,
    c110: f32,
    c001: f32,
    c101: f32,
    c011: f32,
    c111: f32,
) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        #[cfg(target_feature = "fma")]
        {
            return unsafe {
                fast_lerp3_x86_fma(ax, ay, az, c000, c100, c010, c110, c001, c101, c011, c111)
            };
        }
        #[cfg(not(target_feature = "fma"))]
        if std::arch::is_x86_feature_detected!("fma") {
            return unsafe {
                fast_lerp3_x86_fma(ax, ay, az, c000, c100, c010, c110, c001, c101, c011, c111)
            };
        }
    }
    #[allow(unreachable_code)]
    let lx00 = ax.mul_add(c100 - c000, c000);
    let lx10 = ax.mul_add(c110 - c010, c010);
    let lx01 = ax.mul_add(c101 - c001, c001);
    let lx11 = ax.mul_add(c111 - c011, c011);
    let ly0 = ay.mul_add(lx10 - lx00, lx00);
    let ly1 = ay.mul_add(lx11 - lx01, lx01);
    az.mul_add(ly1 - ly0, ly0)
}

/// [`PerlinNoise`], while remaining bit-identical across scalar, AVX2+FMA, AVX-512,
/// and ARM64 NEON.
#[derive(Clone, Debug)]
pub struct FastHashPerlin {
    pub seed: u32,
    pub offset_x: f64,
    pub offset_y: f64,
    pub offset_z: f64,
}

impl FastHashPerlin {
    pub fn new(random: &mut RandomSource) -> Self {
        let offset_x = random.next_double() * 256.0;
        let offset_y = random.next_double() * 256.0;
        let offset_z = random.next_double() * 256.0;
        let s0 = random.next_long() as u64;
        let s1 = random.next_long() as u64;
        let mixed = s0 ^ s1.rotate_left(31) ^ 0x9E37_79B9_7F4A_7C15;
        let seed = ((mixed ^ (mixed >> 32)) as u32) | 1;
        Self {
            seed,
            offset_x,
            offset_y,
            offset_z,
        }
    }

    #[inline]
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.offset_x;
        let y = wrap(y) + self.offset_y;
        let z = wrap(z) + self.offset_z;
        let floor_x = mth::floor(x);
        let floor_y = mth::floor(y);
        let floor_z = mth::floor(z);
        let rx = (x - floor_x as f64) as f32;
        let ry = (y - floor_y as f64) as f32;
        let rz = (z - floor_z as f64) as f32;
        let hx0 = self.seed.wrapping_add((floor_x as u32).wrapping_mul(FAST_HASH_PX));
        let hx1 = hx0.wrapping_add(FAST_HASH_PX);
        Self::sample_corners(
            hx0,
            hx1,
            floor_y,
            floor_z,
            rx,
            ry,
            rz,
            fast_smoothstep_fma(rx),
            fast_smoothstep_fma(ry),
            fast_smoothstep_fma(rz),
        )
    }

    #[inline]
    pub fn get_2d(&self, x: f64, y: f64) -> f32 {
        self.get(wrap(x), 0.0, wrap(y))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn add_to_volume(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        xz_scale: f64,
        y_scale: f64,
        amplitude: f32,
    ) -> f32 {
        amplitude
            * self.get(
                block_x as f64 * xz_scale,
                block_y as f64 * y_scale,
                block_z as f64 * xz_scale,
            )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn sample_corners(
        hx0: u32,
        hx1: u32,
        y: i32,
        z: i32,
        rx: f32,
        ry: f32,
        rz: f32,
        x_alpha: f32,
        y_alpha: f32,
        z_alpha: f32,
    ) -> f32 {
        let hy0 = (y as u32).wrapping_mul(FAST_HASH_PY);
        let hy1 = hy0.wrapping_add(FAST_HASH_PY);
        let hz0 = (z as u32).wrapping_mul(FAST_HASH_PZ);
        let hz1 = hz0.wrapping_add(FAST_HASH_PZ);
        let h00 = hx0.wrapping_add(hz0);
        let h10 = hx1.wrapping_add(hz0);
        let h01 = hx0.wrapping_add(hz1);
        let h11 = hx1.wrapping_add(hz1);

        let rx1 = rx - 1.0;
        let ry1 = ry - 1.0;
        let rz1 = rz - 1.0;

        let d000 = fast_grad_dot(fast_hash_finish(h00.wrapping_add(hy0)), rx, ry, rz);
        let d100 = fast_grad_dot(fast_hash_finish(h10.wrapping_add(hy0)), rx1, ry, rz);
        let d010 = fast_grad_dot(fast_hash_finish(h00.wrapping_add(hy1)), rx, ry1, rz);
        let d110 = fast_grad_dot(fast_hash_finish(h10.wrapping_add(hy1)), rx1, ry1, rz);
        let d001 = fast_grad_dot(fast_hash_finish(h01.wrapping_add(hy0)), rx, ry, rz1);
        let d101 = fast_grad_dot(fast_hash_finish(h11.wrapping_add(hy0)), rx1, ry, rz1);
        let d011 = fast_grad_dot(fast_hash_finish(h01.wrapping_add(hy1)), rx, ry1, rz1);
        let d111 = fast_grad_dot(fast_hash_finish(h11.wrapping_add(hy1)), rx1, ry1, rz1);

        fast_lerp3_fma(
            x_alpha, y_alpha, z_alpha, d000, d100, d010, d110, d001, d101, d011, d111,
        )
    }

    #[inline]
    pub fn column(&self, x: f64, z: f64) -> PerlinColumn {
        let x = wrap(x) + self.offset_x;
        let z = wrap(z) + self.offset_z;
        let floor_x = mth::floor(x);
        let floor_z = mth::floor(z);
        let relative_x = (x - floor_x as f64) as f32;
        let relative_z = (z - floor_z as f64) as f32;
        let hx0 = self.seed.wrapping_add((floor_x as u32).wrapping_mul(FAST_HASH_PX));
        let hx1 = hx0.wrapping_add(FAST_HASH_PX);
        PerlinColumn {
            floor_z,
            relative_x,
            relative_z,
            x_alpha: fast_smoothstep_fma(relative_x),
            z_alpha: fast_smoothstep_fma(relative_z),
            x0: hx0 as i32,
            x1: hx1 as i32,
        }
    }

    #[inline]
    pub fn get_in_column(&self, col: &PerlinColumn, y: f64) -> f32 {
        let y = wrap(y) + self.offset_y;
        let floor_y = mth::floor(y);
        let ry = (y - floor_y as f64) as f32;
        let y_alpha = fast_smoothstep_fma(ry);
        Self::sample_corners(
            col.x0 as u32,
            col.x1 as u32,
            floor_y,
            col.floor_z,
            col.relative_x,
            ry,
            col.relative_z,
            col.x_alpha,
            y_alpha,
            col.z_alpha,
        )
    }
}

/// Smeared Y-fudge variant of [`FastHashPerlin`] for `BlendedNoise` overhangs in
/// `WorldgenMode::VanillaTurbo`.
#[derive(Clone, Debug)]
pub struct FastHashSmearedPerlin {
    pub perlin: FastHashPerlin,
    pub fudge_y_scale: f64,
}

impl FastHashSmearedPerlin {
    pub fn new(random: &mut RandomSource, fudge_y_scale: f64) -> Self {
        Self {
            perlin: FastHashPerlin::new(random),
            fudge_y_scale,
        }
    }

    #[inline]
    fn compute_fudge_y(&self, original_y: f64, relative_y: f64) -> f64 {
        let fudge_limit = if original_y >= 0.0 && original_y < relative_y {
            original_y
        } else {
            relative_y
        };
        mth::floor(fudge_limit / self.fudge_y_scale + 1.0000000116860974E-7) as f64
            * self.fudge_y_scale
    }

    #[inline]
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        let xx = wrap(x) + self.perlin.offset_x;
        let yy = wrap(y) + self.perlin.offset_y;
        let zz = wrap(z) + self.perlin.offset_z;
        let floor_x = mth::floor(xx);
        let floor_y = mth::floor(yy);
        let floor_z = mth::floor(zz);
        let rx = (xx - floor_x as f64) as f32;
        let relative_y = yy - floor_y as f64;
        let rz = (zz - floor_z as f64) as f32;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let hx0 = self.perlin.seed.wrapping_add((floor_x as u32).wrapping_mul(FAST_HASH_PX));
        let hx1 = hx0.wrapping_add(FAST_HASH_PX);
        FastHashPerlin::sample_corners(
            hx0,
            hx1,
            floor_y,
            floor_z,
            rx,
            fudged,
            rz,
            fast_smoothstep_fma(rx),
            fast_smoothstep_fma(relative_y as f32),
            fast_smoothstep_fma(rz),
        )
    }

    #[inline]
    pub fn get_in_column(&self, col: &PerlinColumn, y: f64) -> f32 {
        let yy = wrap(y) + self.perlin.offset_y;
        let floor_y = mth::floor(yy);
        let relative_y = yy - floor_y as f64;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let y_alpha = fast_smoothstep_fma(relative_y as f32);
        FastHashPerlin::sample_corners(
            col.x0 as u32,
            col.x1 as u32,
            floor_y,
            col.floor_z,
            col.relative_x,
            fudged,
            col.relative_z,
            col.x_alpha,
            y_alpha,
            col.z_alpha,
        )
    }
}

// ---------------------------------------------------------------------------
// SimplexNoise
// ---------------------------------------------------------------------------

/// `SimplexNoise` (`SimplexNoise`).
#[derive(Clone, Debug)]
pub struct SimplexNoise {
    pub base: GradientNoise,
}

impl SimplexNoise {
    /// `SimplexNoise.RANGE = Interval.ofSymmetric(2.0F)` (`SimplexNoise`).
    pub const RANGE: f32 = 2.0;

    /// `SimplexNoise(RandomSource)` (`SimplexNoise`).
    pub fn new(random: &mut RandomSource) -> Self {
        Self {
            base: GradientNoise::new(random, 256.0),
        }
    }

    /// `SimplexNoise(RandomSource, boolean discardNoiseOffset)`
    /// (`SimplexNoise`).
    pub fn with_offset(random: &mut RandomSource, discard_noise_offset: bool) -> Self {
        Self {
            base: GradientNoise::new(random, if discard_noise_offset { 0.0 } else { 256.0 }),
        }
    }

    /// `SimplexNoise.getCornerNoise3D` (`SimplexNoise`).
    fn corner_noise_3d(index: usize, x: f64, y: f64, z: f64, base: f64) -> f64 {
        let mut t0 = base - x * x - y * y - z * z;
        if t0 < 0.0 {
            0.0
        } else {
            t0 *= t0;
            t0 * t0 * grad_dot(GRADIENT[index], x, y, z)
        }
    }

    /// `SimplexNoise.get(double, double)` (`SimplexNoise`).
    pub fn get_2d(&self, xin: f64, yin: f64) -> f32 {
        let xin = xin + self.base.offset_x;
        let yin = yin + self.base.offset_y;
        const SQRT_3: f64 = 1.7320508075688772;
        let f2 = 0.5 * (SQRT_3 - 1.0);
        let g2 = (3.0 - SQRT_3) / 6.0;
        let s = (xin + yin) * f2;
        let i = mth::floor(xin + s);
        let j = mth::floor(yin + s);
        let t = (i + j) as f64 * g2;
        let x0 = xin - (i as f64 - t);
        let y0 = yin - (j as f64 - t);
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - i1 as f64 + g2;
        let y1 = y0 - j1 as f64 + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let y2 = y0 - 1.0 + 2.0 * g2;
        let ii = i & 0xFF;
        let jj = j & 0xFF;
        let gi0 = (self.base.permute(ii + self.base.permute(jj)) % 12) as usize;
        let gi1 = (self.base.permute(ii + i1 + self.base.permute(jj + j1)) % 12) as usize;
        let gi2 = (self.base.permute(ii + 1 + self.base.permute(jj + 1)) % 12) as usize;
        let n0 = Self::corner_noise_3d(gi0, x0, y0, 0.0, 0.5);
        let n1 = Self::corner_noise_3d(gi1, x1, y1, 0.0, 0.5);
        let n2 = Self::corner_noise_3d(gi2, x2, y2, 0.0, 0.5);
        (70.0 * (n0 + n1 + n2)) as f32
    }

    /// `SimplexNoise.get(double, double, double)` (`SimplexNoise`).
    pub fn get_3d(&self, xin: f64, yin: f64, zin: f64) -> f32 {
        let xin = xin + self.base.offset_x;
        let yin = yin + self.base.offset_y;
        let zin = zin + self.base.offset_z;
        let s = (xin + yin + zin) * 0.3333333333333333;
        let i = mth::floor(xin + s);
        let j = mth::floor(yin + s);
        let k = mth::floor(zin + s);
        let t = (i + j + k) as f64 * 0.16666666666666666;
        let x0 = xin - (i as f64 - t);
        let y0 = yin - (j as f64 - t);
        let z0 = zin - (k as f64 - t);
        let (i1, j1, k1, i2, j2, k2) = if x0 >= y0 {
            if y0 >= z0 {
                (1, 0, 0, 1, 1, 0)
            } else if x0 >= z0 {
                (1, 0, 0, 1, 0, 1)
            } else {
                (0, 0, 1, 1, 0, 1)
            }
        } else if y0 < z0 {
            (0, 0, 1, 0, 1, 1)
        } else if x0 < z0 {
            (0, 1, 0, 0, 1, 1)
        } else {
            (0, 1, 0, 1, 1, 0)
        };
        let x1 = x0 - i1 as f64 + 0.16666666666666666;
        let y1 = y0 - j1 as f64 + 0.16666666666666666;
        let z1 = z0 - k1 as f64 + 0.16666666666666666;
        let x2 = x0 - i2 as f64 + 0.3333333333333333;
        let y2 = y0 - j2 as f64 + 0.3333333333333333;
        let z2 = z0 - k2 as f64 + 0.3333333333333333;
        let x3 = x0 - 1.0 + 0.5;
        let y3 = y0 - 1.0 + 0.5;
        let z3 = z0 - 1.0 + 0.5;
        let ii = i & 0xFF;
        let jj = j & 0xFF;
        let kk = k & 0xFF;
        let gi0 = (self
            .base
            .permute(ii + self.base.permute(jj + self.base.permute(kk)))
            % 12) as usize;
        let gi1 = (self.base.permute(
            ii + i1 + self.base.permute(jj + j1 + self.base.permute(kk + k1)),
        ) % 12) as usize;
        let gi2 = (self.base.permute(
            ii + i2 + self.base.permute(jj + j2 + self.base.permute(kk + k2)),
        ) % 12) as usize;
        let gi3 = (self.base.permute(
            ii + 1 + self.base.permute(jj + 1 + self.base.permute(kk + 1)),
        ) % 12) as usize;
        let n0 = Self::corner_noise_3d(gi0, x0, y0, z0, 0.6);
        let n1 = Self::corner_noise_3d(gi1, x1, y1, z1, 0.6);
        let n2 = Self::corner_noise_3d(gi2, x2, y2, z2, 0.6);
        let n3 = Self::corner_noise_3d(gi3, x3, y3, z3, 0.6);
        (32.0 * (n0 + n1 + n2 + n3)) as f32
    }
}

// ---------------------------------------------------------------------------
// NoiseStack
// ---------------------------------------------------------------------------

/// One `NoiseStack.Layer` (`NoiseStack`).
#[derive(Clone, Debug)]
pub struct Layer {
    pub noise: Noise,
    pub frequency: f64,
    pub amplitude: f32,
}

/// The `Noise` kinds a stack layer holds. Vanilla has three `NoiseStack`
/// subclasses as a volume fast path only; they compute the same sum
/// (`NoiseStack`), so one variant per noise kind is enough here.
#[derive(Clone, Debug)]
pub enum Noise {
    Perlin(PerlinNoise),
    SmearedPerlin(SmearedPerlinNoise),
    Simplex(SimplexNoise),
    FastHash(FastHashPerlin),
    FastHashSmeared(FastHashSmearedPerlin),
}

impl Noise {
    /// `Noise.get(double, double, double)` (`Noise`).
    #[inline]
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        match self {
            Noise::Perlin(p) => p.get(x, y, z),
            Noise::SmearedPerlin(p) => p.get(x, y, z),
            Noise::Simplex(s) => s.get_3d(x, y, z),
            Noise::FastHash(p) => p.get(x, y, z),
            Noise::FastHashSmeared(p) => p.get(x, y, z),
        }
    }

    /// `Noise.get(double, double)` (`Noise`).
    #[inline]
    pub fn get_2d(&self, x: f64, y: f64) -> f32 {
        match self {
            Noise::Perlin(p) => p.get_2d(x, y),
            Noise::SmearedPerlin(p) => p.get(x, 0.0, y),
            Noise::Simplex(s) => s.get_2d(x, y),
            Noise::FastHash(p) => p.get_2d(x, y),
            Noise::FastHashSmeared(p) => p.get(x, 0.0, y),
        }
    }

    /// `Noise.addToVolume` (`Noise`, `PerlinNoise`,
    /// `NoiseStack`): one volume sample, which rounds differently
    /// from `get` because the scale is applied to the block coordinate first.
    #[allow(clippy::too_many_arguments)]
    pub fn add_to_volume(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        xz_scale: f64,
        y_scale: f64,
        amplitude: f32,
    ) -> f32 {
        match self {
            Noise::Perlin(p) => p.add_to_volume(block_x, block_y, block_z, xz_scale, y_scale, amplitude),
            // `SmearedPerlinNoise.addToVolume` overrides only the Y fudge; the
            // callers that need a volume are the aquifer/terrain noises, which
            // are plain Perlin stacks, so the point sample is the fallback here.
            Noise::SmearedPerlin(p) => amplitude * p.get(
                block_x as f64 * xz_scale,
                block_y as f64 * y_scale,
                block_z as f64 * xz_scale,
            ),
            Noise::Simplex(s) => {
                amplitude * s.get_3d(block_x as f64 * xz_scale, block_y as f64 * y_scale, block_z as f64 * xz_scale)
            }
            Noise::FastHash(p) => p.add_to_volume(block_x, block_y, block_z, xz_scale, y_scale, amplitude),
            Noise::FastHashSmeared(p) => amplitude * p.get(
                block_x as f64 * xz_scale,
                block_y as f64 * y_scale,
                block_z as f64 * xz_scale,
            ),
        }
    }

    /// The symmetric bound of this noise's `Interval`.
    pub fn range_max(&self) -> f32 {
        match self {
            Noise::Perlin(_) | Noise::FastHash(_) => PerlinNoise::RANGE,
            Noise::SmearedPerlin(p) => SmearedPerlinNoise::range(p.fudge_y_scale),
            Noise::FastHashSmeared(p) => SmearedPerlinNoise::range(p.fudge_y_scale),
            Noise::Simplex(_) => SimplexNoise::RANGE,
        }
    }
}

/// `NoiseStack` (`NoiseStack`).
#[derive(Clone, Debug, Default)]
pub struct NoiseStack {
    pub layers: Vec<Layer>,
}

/// Stack-allocated column cache for up to 16 layers of a [`NoiseStack`].
#[derive(Clone, Copy, Debug)]
pub struct NoiseStackColumn {
    cols: [PerlinColumn; 16],
    x: f64,
    z: f64,
}

impl NoiseStack {
    pub fn builder() -> NoiseStackBuilder {
        NoiseStackBuilder::default()
    }

    /// Strict finite IEEE-754 upper bound on `|self.get(x, y, z)|` when every
    /// layer is a plain `Noise::Perlin` with finite frequency and amplitude.
    /// Returns `None` if any layer is non-Perlin (`SmearedPerlin`/`Simplex`) or
    /// non-finite, or if the accumulated bound overflows to infinity.
    pub fn tight_perlin_abs_bound(&self) -> Option<f32> {
        let mut bound = 0.0f32;
        for layer in &self.layers {
            if !matches!(layer.noise, Noise::Perlin(_) | Noise::FastHash(_))
                || !layer.frequency.is_finite()
                || !layer.amplitude.is_finite()
            {
                return None;
            }
            let term = (layer.amplitude.abs() * PerlinNoise::TIGHT_ABS_BOUND).next_up();
            bound = (bound + term).next_up();
        }
        bound.is_finite().then_some(bound)
    }

    /// `NoiseStack.get(double, double, double)` (`NoiseStack`).
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        #[cfg(target_arch = "x86_64")]
        {
            if crate::has_fast_avx512() {
                return unsafe { self.get_avx512(x, y, z) };
            }
            #[cfg(target_feature = "avx2")]
            {
                return unsafe { self.get_avx2(x, y, z) };
            }
            #[cfg(not(target_feature = "avx2"))]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    return unsafe { self.get_avx2(x, y, z) };
                }
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            return self.get_neon(x, y, z);
        }
        #[allow(unreachable_code)]
        let mut value = 0.0f32;
        for layer in &self.layers {
            let frequency = layer.frequency;
            value += layer.amplitude * layer.noise.get(x * frequency, y * frequency, z * frequency);
        }
        value
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn get_avx2(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut value = 0.0f32;
        for layer in &self.layers {
            let frequency = layer.frequency;
            let xf = x * frequency;
            let yf = y * frequency;
            let zf = z * frequency;
            let sample = match &layer.noise {
                Noise::Perlin(p) => unsafe { p.get_avx2(xf, yf, zf) },
                Noise::SmearedPerlin(p) => unsafe { p.get_avx2(xf, yf, zf) },
                Noise::Simplex(s) => s.get_3d(xf, yf, zf),
                Noise::FastHash(p) => unsafe { p.get_avx2(xf, yf, zf) },
                Noise::FastHashSmeared(p) => unsafe { p.get_avx2(xf, yf, zf) },
            };
            value += layer.amplitude * sample;
        }
        value
    }

    /// Convenience wrapper over [`Self::get_column`] taking a pre-scaled Y slice.
    #[inline]
    pub fn get_column_ys(&self, x: f64, z: f64, ys: &[f64], out: &mut [f32]) {
        debug_assert_eq!(ys.len(), out.len());
        self.get_column(x, z, |i| ys[i], out);
    }

    /// Batch-evaluate [`NoiseStack::get`] at `(xs[i], y, zs[i])` for constant `y`
    /// into `out[i]` (bit-exact IEEE-754 parity with scalar `self.get`).
    /// Uses 16-wide AVX-512 / 8-wide AVX2 cross-sample SoA kernels across `(x, z)`
    /// while hoisting the layer-constant `y` floor/relative/smoothstep terms once.
    pub fn get_xz_batch(&self, xs: &[f64], y: f64, zs: &[f64], out: &mut [f32]) {
        debug_assert_eq!(xs.len(), out.len());
        debug_assert_eq!(zs.len(), out.len());
        if out.is_empty() {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            if crate::has_fast_avx512() {
                unsafe { self.get_xz_batch_avx512(xs, y, zs, out) };
                return;
            }
            #[cfg(target_feature = "avx2")]
            {
                unsafe { self.get_xz_batch_avx2(xs, y, zs, out) };
                return;
            }
            #[cfg(not(target_feature = "avx2"))]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    unsafe { self.get_xz_batch_avx2(xs, y, zs, out) };
                    return;
                }
            }
        }
        #[allow(unreachable_code)]
        out.fill(0.0);
        for layer in &self.layers {
            let frequency = layer.frequency;
            let amp = layer.amplitude;
            let yf = y * frequency;
            match &layer.noise {
                Noise::Perlin(p) => {
                    let yy = wrap(yf) + p.base.offset_y;
                    let fy = mth::floor(yy);
                    let ry = (yy - fy as f64) as f32;
                    let ay = mth::smoothstep_f32(ry);
                    for i in 0..out.len() {
                        let xx = wrap(xs[i] * frequency) + p.base.offset_x;
                        let zz = wrap(zs[i] * frequency) + p.base.offset_z;
                        let fx = mth::floor(xx);
                        let fz = mth::floor(zz);
                        let rx = (xx - fx as f64) as f32;
                        let rz = (zz - fz as f64) as f32;
                        let x0 = p.base.permute(fx);
                        let x1 = p.base.permute(fx + 1);
                        let sample = p.sample_corners(
                            x0,
                            x1,
                            fy,
                            fz,
                            rx,
                            ry,
                            rz,
                            mth::smoothstep_f32(rx),
                            ay,
                            mth::smoothstep_f32(rz),
                        );
                        out[i] += amp * sample;
                    }
                }
                noise => {
                    for i in 0..out.len() {
                        out[i] += amp * noise.get(xs[i] * frequency, yf, zs[i] * frequency);
                    }
                }
            }
        }
    }

    /// [`NoiseStack::get`] at `(x, ys(i), z)` into `out[i]` for every `i`, `ys` already scaled. Each point gets the same
    /// layer sums in the same order as `get` (`value += amplitude * noise`, layers ascending from 0.0), so the bits
    /// match; a Perlin layer's x and z terms are computed once per column instead of once per point.
    pub fn get_column(&self, x: f64, z: f64, ys: impl Fn(usize) -> f64, out: &mut [f32]) {
        #[cfg(target_arch = "x86_64")]
        {
            if crate::has_fast_avx512() {
                unsafe { self.get_column_avx512(x, z, ys, out) };
                return;
            }
            #[cfg(target_feature = "avx2")]
            {
                unsafe { self.get_column_avx2(x, z, ys, out) };
                return;
            }
            #[cfg(not(target_feature = "avx2"))]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    unsafe { self.get_column_avx2(x, z, ys, out) };
                    return;
                }
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            self.get_column_neon(x, z, ys, out);
            return;
        }
        #[allow(unreachable_code)]
        out.fill(0.0);
        for layer in &self.layers {
            let frequency = layer.frequency;
            let (xf, zf) = (x * frequency, z * frequency);
            match &layer.noise {
                Noise::Perlin(p) => {
                    let column = p.column(xf, zf);
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += layer.amplitude * p.get_in_column(&column, ys(i) * frequency);
                    }
                }
                Noise::FastHash(p) => {
                    let column = p.column(xf, zf);
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += layer.amplitude * p.get_in_column(&column, ys(i) * frequency);
                    }
                }
                Noise::FastHashSmeared(p) => {
                    let column = p.perlin.column(xf, zf);
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += layer.amplitude * p.get_in_column(&column, ys(i) * frequency);
                    }
                }
                noise => {
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += layer.amplitude * noise.get(xf, ys(i) * frequency, zf);
                    }
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn get_xz_batch_avx2(&self, xs: &[f64], y: f64, zs: &[f64], out: &mut [f32]) {
        out.fill(0.0);
        let n = out.len();
        for layer in &self.layers {
            let frequency = layer.frequency;
            let amp = layer.amplitude;
            let yf = y * frequency;
            match &layer.noise {
                Noise::Perlin(p) => {
                    let yy = wrap(yf) + p.base.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let ry = (yy - fy as f64) as f32;
                    let ay = mth::smoothstep_f32(ry);
                    let mut i = 0usize;
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_soa_avx2(
                                &p.base,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    let rem = n - i;
                    if rem >= 3 {
                        let mut pxs = [0.0f64; 8];
                        let mut pzs = [0.0f64; 8];
                        let mut tmp = [0.0f32; 8];
                        for k in 0..rem {
                            pxs[k] = xs[i + k];
                            pzs[k] = zs[i + k];
                            tmp[k] = out[i + k];
                        }
                        for k in rem..8 {
                            pxs[k] = pxs[rem - 1];
                            pzs[k] = pzs[rem - 1];
                        }
                        unsafe {
                            add_xz_8_soa_avx2(
                                &p.base,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &pxs,
                                &pzs,
                                &mut tmp,
                            );
                        }
                        out[i..n].copy_from_slice(&tmp[..rem]);
                        i = n;
                    }
                    while i < n {
                        let xx = wrap(xs[i] * frequency) + p.base.offset_x;
                        let zz = wrap(zs[i] * frequency) + p.base.offset_z;
                        let fx = unsafe { floor_wrapped_avx2(xx) };
                        let fz = unsafe { floor_wrapped_avx2(zz) };
                        let rx = (xx - fx as f64) as f32;
                        let rz = (zz - fz as f64) as f32;
                        let x0 = p.base.permute(fx);
                        let x1 = p.base.permute(fx + 1);
                        let sample = unsafe {
                            sample_corners_avx2(
                                &p.base.perms2,
                                x0,
                                x1,
                                fy,
                                fz,
                                rx,
                                ry,
                                rz,
                                mth::smoothstep_f32(rx),
                                ay,
                                mth::smoothstep_f32(rz),
                            )
                        };
                        out[i] += amp * sample;
                        i += 1;
                    }
                }
                Noise::SmearedPerlin(p) => {
                    let yy = wrap(yf) + p.perlin.base.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let rel_y = yy - fy as f64;
                    let fudged = (rel_y - p.compute_fudge_y(yf, rel_y)) as f32;
                    let ay = mth::smoothstep_f32(rel_y as f32);
                    let mut i = 0usize;
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_soa_avx2(
                                &p.perlin.base,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    let rem = n - i;
                    if rem >= 3 {
                        let mut pxs = [0.0f64; 8];
                        let mut pzs = [0.0f64; 8];
                        let mut tmp = [0.0f32; 8];
                        for k in 0..rem {
                            pxs[k] = xs[i + k];
                            pzs[k] = zs[i + k];
                            tmp[k] = out[i + k];
                        }
                        for k in rem..8 {
                            pxs[k] = pxs[rem - 1];
                            pzs[k] = pzs[rem - 1];
                        }
                        unsafe {
                            add_xz_8_soa_avx2(
                                &p.perlin.base,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &pxs,
                                &pzs,
                                &mut tmp,
                            );
                        }
                        out[i..n].copy_from_slice(&tmp[..rem]);
                        i = n;
                    }
                    while i < n {
                        out[i] += amp * unsafe { p.get_avx2(xs[i] * frequency, yf, zs[i] * frequency) };
                        i += 1;
                    }
                }
                Noise::Simplex(s) => {
                    for i in 0..n {
                        out[i] += amp * s.get_3d(xs[i] * frequency, yf, zs[i] * frequency);
                    }
                }
                Noise::FastHash(p) => {
                    let yy = wrap(yf) + p.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let ry = (yy - fy as f64) as f32;
                    let ay = fast_smoothstep_fma(ry);
                    let mut i = 0usize;
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_fast_avx2(
                                p,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    while i < n {
                        out[i] += amp * unsafe { p.get_avx2(xs[i] * frequency, yf, zs[i] * frequency) };
                        i += 1;
                    }
                }
                Noise::FastHashSmeared(p) => {
                    let yy = wrap(yf) + p.perlin.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let rel_y = yy - fy as f64;
                    let fudged = (rel_y - p.compute_fudge_y(yf, rel_y)) as f32;
                    let ay = fast_smoothstep_fma(rel_y as f32);
                    let mut i = 0usize;
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_fast_avx2(
                                &p.perlin,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    while i < n {
                        out[i] += amp * unsafe { p.get_avx2(xs[i] * frequency, yf, zs[i] * frequency) };
                        i += 1;
                    }
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn get_column_avx2(&self, x: f64, z: f64, ys: impl Fn(usize) -> f64, out: &mut [f32]) {
        out.fill(0.0);
        for layer in &self.layers {
            let frequency = layer.frequency;
            let (xf, zf) = (x * frequency, z * frequency);
            match &layer.noise {
                Noise::Perlin(p) => {
                    let column = p.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx2(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::SmearedPerlin(p) => {
                    let column = p.perlin.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx2(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::FastHash(p) => {
                    let column = p.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx2(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::FastHashSmeared(p) => {
                    let column = p.perlin.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx2(&column, frequency, amp, &ys, out);
                    }
                }
                noise => {
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += layer.amplitude * noise.get(xf, ys(i) * frequency, zf);
                    }
                }
            }
        }
    }

    /// Precompute per-layer [`PerlinColumn`]s for fixed scaled `(x, z)` so repeated Y samples in
    /// the same column skip all X/Z wrap, floor, smoothstep, and permutation work.
    #[inline]
    pub fn column(&self, x: f64, z: f64) -> NoiseStackColumn {
        let mut cols = [PerlinColumn::EMPTY; 16];
        let n = self.layers.len().min(16);
        for (i, layer) in self.layers.iter().take(n).enumerate() {
            let frequency = layer.frequency;
            let (xf, zf) = (x * frequency, z * frequency);
            match &layer.noise {
                Noise::Perlin(p) => cols[i] = p.column(xf, zf),
                Noise::SmearedPerlin(p) => cols[i] = p.perlin.column(xf, zf),
                Noise::FastHash(p) => cols[i] = p.column(xf, zf),
                Noise::FastHashSmeared(p) => cols[i] = p.perlin.column(xf, zf),
                Noise::Simplex(_) => {}
            }
        }
        NoiseStackColumn { cols, x, z }
    }

    /// Bit-identical to [`NoiseStack::get`] at `(col.x, y, col.z)`.
    #[inline]
    pub fn get_in_column(&self, col: &NoiseStackColumn, y: f64) -> f32 {
        #[cfg(target_arch = "x86_64")]
        {
            if crate::has_fast_avx512() {
                return unsafe { self.get_in_column_avx512(col, y) };
            }
            #[cfg(target_feature = "avx2")]
            {
                return unsafe { self.get_in_column_avx2(col, y) };
            }
            #[cfg(not(target_feature = "avx2"))]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    return unsafe { self.get_in_column_avx2(col, y) };
                }
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            return self.get_in_column_neon(col, y);
        }
        #[allow(unreachable_code)]
        let mut value = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            let frequency = layer.frequency;
            let yf = y * frequency;
            let sample = if i < 16 {
                match &layer.noise {
                    Noise::Perlin(p) => p.get_in_column(&col.cols[i], yf),
                    Noise::SmearedPerlin(p) => p.get_in_column(&col.cols[i], yf),
                    Noise::FastHash(p) => p.get_in_column(&col.cols[i], yf),
                    Noise::FastHashSmeared(p) => p.get_in_column(&col.cols[i], yf),
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            } else {
                layer.noise.get(col.x * frequency, yf, col.z * frequency)
            };
            value += layer.amplitude * sample;
        }
        value
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(crate) unsafe fn get_in_column_avx2(&self, col: &NoiseStackColumn, y: f64) -> f32 {
        let mut value = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            let frequency = layer.frequency;
            let yf = y * frequency;
            let sample = if i < 16 {
                match &layer.noise {
                    Noise::Perlin(p) => unsafe { p.get_in_column_avx2(&col.cols[i], yf) },
                    Noise::SmearedPerlin(p) => unsafe { p.get_in_column_avx2(&col.cols[i], yf) },
                    Noise::FastHash(p) => unsafe { p.get_in_column_avx2(&col.cols[i], yf) },
                    Noise::FastHashSmeared(p) => unsafe { p.get_in_column_avx2(&col.cols[i], yf) },
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            } else {
                match &layer.noise {
                    Noise::Perlin(p) => unsafe { p.get_avx2(col.x * frequency, yf, col.z * frequency) },
                    Noise::SmearedPerlin(p) => unsafe { p.get_avx2(col.x * frequency, yf, col.z * frequency) },
                    Noise::FastHash(p) => unsafe { p.get_avx2(col.x * frequency, yf, col.z * frequency) },
                    Noise::FastHashSmeared(p) => unsafe { p.get_avx2(col.x * frequency, yf, col.z * frequency) },
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            };
            value += layer.amplitude * sample;
        }
        value
    }

    /// `NoiseStack.get(double, double)` (`NoiseStack`).
    pub fn get_2d(&self, x: f64, y: f64) -> f32 {
        let mut value = 0.0f32;
        for layer in &self.layers {
            let frequency = layer.frequency;
            value += layer.amplitude * layer.noise.get_2d(x * frequency, y * frequency);
        }
        value
    }

    /// `NoiseStack.addToVolume` (`NoiseStack`): every layer's
    /// frequency is folded into the scale before the wrap.
    #[allow(clippy::too_many_arguments)]
    pub fn add_to_volume(
        &self,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        xz_scale: f64,
        y_scale: f64,
        amplitude: f32,
    ) -> f32 {
        let mut value = 0.0f32;
        for layer in &self.layers {
            let frequency = layer.frequency;
            value += layer.noise.add_to_volume(
                block_x,
                block_y,
                block_z,
                xz_scale * frequency,
                y_scale * frequency,
                amplitude * layer.amplitude,
            );
        }
        value
    }

    /// `NoiseStack`'s symmetric range (`NoiseStack`).
    pub fn range_max(&self) -> f32 {
        let mut total = 0.0f32;
        for layer in &self.layers {
            total += layer.noise.range_max() * layer.amplitude.abs();
        }
        total
    }
}

/// `NoiseStack.Builder` (`NoiseStack`).
#[derive(Default)]
pub struct NoiseStackBuilder {
    layers: Vec<Layer>,
}

impl NoiseStackBuilder {
    pub fn add(mut self, noise: Noise, frequency: f64, amplitude: f32) -> Self {
        self.layers.push(Layer {
            noise,
            frequency,
            amplitude,
        });
        self
    }

    /// `NoiseStack.Builder.addStack` (`NoiseStack`).
    pub fn add_stack(mut self, stack: &NoiseStack, frequency: f64, amplitude: f32) -> Self {
        for layer in &stack.layers {
            self.layers.push(Layer {
                noise: layer.noise.clone(),
                frequency: layer.frequency * frequency,
                amplitude: layer.amplitude * amplitude,
            });
        }
        self
    }

    pub fn build(self) -> NoiseStack {
        NoiseStack {
            layers: self.layers,
        }
    }
}

// ---------------------------------------------------------------------------
// NormalNoise
// ---------------------------------------------------------------------------

/// `NormalNoise.Normalization` (`NormalNoise`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Normalization {
    Disabled,
    Enabled,
    Legacy,
}

impl Normalization {
    /// `NormalNoise.Normalization.CODEC`: a bool (`true` = enabled) or the
    /// string `"legacy"`; absent means enabled
    /// (`NormalNoise`).
    pub fn from_json(v: Option<&serde_json::Value>) -> Self {
        Self::try_from_json(v).unwrap_or_else(|why| panic!("{why}"))
    }

    /// The codec of [`Normalization::from_json`] as a fallible decode, for pack documents.
    pub fn try_from_json(v: Option<&serde_json::Value>) -> Result<Self, String> {
        match v {
            None => Ok(Normalization::Enabled),
            Some(serde_json::Value::Bool(true)) => Ok(Normalization::Enabled),
            Some(serde_json::Value::Bool(false)) => Ok(Normalization::Disabled),
            Some(serde_json::Value::String(s)) if s == "legacy" => Ok(Normalization::Legacy),
            Some(other) => Err(format!("bad NormalNoise normalization {other}")),
        }
    }
}

/// `NormalNoise.Parameters` (`NormalNoise`) — the `worldgen/noise`
/// document. 26.3 replaced `{firstOctave, amplitudes}` with
/// `{base_amplitude, base_octave, octave_count, normalize,
/// amplitude_modifiers}` (`docs/26.3-upgrade-diff.md` §5).
#[derive(Clone, Debug, PartialEq)]
pub struct NoiseParameters {
    pub base_amplitude: f64,
    pub base_octave: i32,
    pub octave_count: i32,
    pub normalize: Normalization,
    pub amplitude_modifiers: Vec<f64>,
}

impl NoiseParameters {
    /// `NormalNoise.Parameters.CODEC` (`NormalNoise`) for an embedded 26.3 document.
    pub fn from_json(v: &serde_json::Value) -> Self {
        Self::try_from_json(v).unwrap_or_else(|why| panic!("{why}"))
    }

    /// `NormalNoise.Parameters.CODEC` as a fallible decode: a pack document in the 26.2 shape
    /// (`firstOctave`, `amplitudes`) has no `base_octave` and is an `Err`, never a panic.
    pub fn try_from_json(v: &serde_json::Value) -> Result<Self, String> {
        let base_octave = v["base_octave"]
            .as_i64()
            .ok_or_else(|| format!("NormalNoise.Parameters needs an integer base_octave: {v}"))?;
        let amplitude_modifiers = match v.get("amplitude_modifiers") {
            None => Vec::new(),
            Some(m) => m
                .as_array()
                .and_then(|a| a.iter().map(serde_json::Value::as_f64).collect::<Option<Vec<f64>>>())
                .ok_or_else(|| format!("amplitude_modifiers must be an array of numbers: {m}"))?,
        };
        Ok(Self {
            base_amplitude: v["base_amplitude"].as_f64().unwrap_or(1.0),
            base_octave: base_octave as i32,
            octave_count: v["octave_count"].as_i64().unwrap_or(1) as i32,
            normalize: Normalization::try_from_json(v.get("normalize"))?,
            amplitude_modifiers,
        })
    }
}

/// One `NormalNoise.OctaveInfo` (`NormalNoise`).
#[derive(Clone, Debug)]
pub struct OctaveInfo {
    pub octave_index: i32,
    pub frequency: f64,
    pub amplitude: f64,
}

impl OctaveInfo {
    /// `OctaveInfo.seed` (`NormalNoise`).
    pub fn seed(&self) -> String {
        format!("octave_{}", self.octave_index)
    }

    /// `OctaveInfo.absAmplitude` (`NormalNoise`).
    pub fn abs_amplitude(&self) -> f64 {
        self.amplitude.abs()
    }
}

/// `NormalNoise` (`NormalNoise`).
#[derive(Clone, Debug)]
pub struct NormalNoise {
    pub parameters: NoiseParameters,
    pub octaves: Vec<OctaveInfo>,
    pub normalization_factor: f64,
    /// `Interval.ofSymmetric(targetAmplitude * 0.3333333333333333 * 6.0)`
    /// (`NormalNoise`).
    pub max_value: f32,
}

impl NormalNoise {
    /// `NormalNoise(NormalNoise.Parameters)` (`NormalNoise`).
    pub fn new(parameters: NoiseParameters) -> Self {
        let octaves = Self::build_octaves(
            parameters.base_octave,
            parameters.base_amplitude,
            parameters.octave_count,
            parameters.normalize != Normalization::Disabled,
            &parameters.amplitude_modifiers,
        );
        let mut target_amplitude: f64 = octaves.iter().map(|o| o.abs_amplitude()).sum();
        let mut normalization_factor = Self::compute_normalization_factor(target_amplitude, &octaves);
        if parameters.normalize == Normalization::Legacy && normalization_factor != 0.0 {
            let parity = Self::compute_parity_normalization_factor(
                parameters.base_amplitude,
                parameters.octave_count,
                &parameters.amplitude_modifiers,
            );
            target_amplitude *= parity / normalization_factor;
            normalization_factor = parity;
        }
        let max_value = (target_amplitude * 0.3333333333333333 * 6.0) as f32;
        Self {
            parameters,
            octaves,
            normalization_factor,
            max_value,
        }
    }

    /// `NormalNoise.createParity(firstOctave, amplitudes)` (`NormalNoise`): the
    /// parameters of a parity-normalized noise. Its base amplitude comes from
    /// `computeParityBaseAmplitude` (`NormalNoise`); modifiers that equal 1.0 are
    /// the builder's default, so the full list is kept as is.
    pub fn parity_parameters(first_octave: i32, amplitudes: &[f64]) -> NoiseParameters {
        assert!(!amplitudes.is_empty(), "Need at least 1 amplitude");
        let octave_count = amplitudes.len() as i32;
        let octaves = Self::build_octaves(first_octave, 1.0, octave_count, true, amplitudes);
        let target_amplitude: f64 = octaves.iter().map(|o| o.abs_amplitude()).sum();
        let new_normalization_factor = Self::compute_normalization_factor(target_amplitude, &octaves);
        let base_amplitude = if new_normalization_factor == 0.0 {
            1.0
        } else {
            let old_normalization_factor =
                Self::compute_parity_normalization_factor(1.0, octave_count, amplitudes);
            old_normalization_factor / new_normalization_factor
        };
        NoiseParameters {
            base_amplitude,
            base_octave: first_octave,
            octave_count,
            normalize: Normalization::Enabled,
            amplitude_modifiers: amplitudes.to_vec(),
        }
    }

    /// `NormalNoise.buildOctaves` (`NormalNoise`).
    fn build_octaves(
        base_octave: i32,
        base_amplitude: f64,
        octave_count: i32,
        normalize: bool,
        amplitude_modifiers: &[f64],
    ) -> Vec<OctaveInfo> {
        let mut frequency = mth::pow(2.0, base_octave as f64);
        let mut amplitude = base_amplitude;
        if normalize {
            amplitude *= mth::pow(0.5, -(octave_count as f64 - 1.0))
                / (mth::pow(0.5, -(octave_count as f64)) - 1.0);
        }
        let mut octaves = Vec::with_capacity(octave_count.max(0) as usize);
        for i in 0..octave_count {
            let modifier = Self::get_amplitude_modifier(amplitude_modifiers, i);
            if modifier != 0.0 {
                octaves.push(OctaveInfo {
                    octave_index: base_octave + i,
                    frequency,
                    amplitude: amplitude * modifier,
                });
            }
            frequency *= 2.0;
            amplitude *= 0.5;
        }
        octaves
    }

    /// `NormalNoise.getAmplitudeModifier` (`NormalNoise`).
    fn get_amplitude_modifier(amplitude_modifiers: &[f64], index: i32) -> f64 {
        if amplitude_modifiers.is_empty() {
            1.0
        } else {
            amplitude_modifiers[index as usize]
        }
    }

    /// `NormalNoise.computeNormalizationFactor` (`NormalNoise`).
    fn compute_normalization_factor(target_amplitude: f64, octaves: &[OctaveInfo]) -> f64 {
        let input_deviation = Self::estimate_deviation(octaves);
        if input_deviation == 0.0 {
            return 0.0;
        }
        let input_sum_deviation = input_deviation * 2.0f64.sqrt();
        let target_deviation = target_amplitude * 0.3333333333333333;
        target_deviation / input_sum_deviation
    }

    /// `NormalNoise.estimateDeviation` (`NormalNoise`): each
    /// octave deviates by `PerlinNoise.STANDARD_DEVIATION`
    /// (`PerlinNoise`, 0.2702247831245211) times its amplitude.
    fn estimate_deviation(octaves: &[OctaveInfo]) -> f64 {
        const PERLIN_STANDARD_DEVIATION: f64 = 0.2702247831245211;
        let mut variance = 0.0;
        for octave in octaves {
            let layer_deviation = PERLIN_STANDARD_DEVIATION * octave.abs_amplitude();
            variance += layer_deviation * layer_deviation;
        }
        variance.sqrt()
    }

    /// `NormalNoise.computeParityNormalizationFactor`
    /// (`NormalNoise`).
    fn compute_parity_normalization_factor(
        base_amplitude: f64,
        octave_count: i32,
        amplitude_modifiers: &[f64],
    ) -> f64 {
        let mut min_octave = i32::MAX;
        let mut max_octave = i32::MIN;
        for i in 0..octave_count {
            let modifier = Self::get_amplitude_modifier(amplitude_modifiers, i);
            if modifier != 0.0 {
                min_octave = min_octave.min(i);
                max_octave = max_octave.max(i);
            }
        }
        base_amplitude * 0.5 * 0.3333333333333333
            / Self::parity_expected_deviation(max_octave.wrapping_sub(min_octave))
    }

    /// `NormalNoise.parityExpectedDeviation` (`NormalNoise`).
    fn parity_expected_deviation(octave_span: i32) -> f64 {
        0.1 * (1.0 + 1.0 / (octave_span as f64 + 1.0))
    }

    /// `NormalNoise.create(RandomSource)` (`NormalNoise`): two
    /// `PerlinNoise` per octave, the second sampled with the
    /// `1.0181268882175227` input factor folded into its frequency.
    pub fn create(&self, random: &mut RandomSource) -> NoiseStack {
        let first_random = random.fork_positional();
        let second_random = random.fork_positional();
        let mut stack = NoiseStack::builder();
        for octave in &self.octaves {
            let seed = octave.seed();
            let first = PerlinNoise::new(&mut first_random.from_hash_of(&seed));
            let second = PerlinNoise::new(&mut second_random.from_hash_of(&seed));
            let value_factor = (self.normalization_factor * octave.amplitude) as f32;
            stack = stack.add(Noise::Perlin(first), octave.frequency, value_factor);
            stack = stack.add(
                Noise::Perlin(second),
                octave.frequency * 1.0181268882175227,
                value_factor,
            );
        }
        stack.build()
    }

    /// `WorldgenMode::VanillaTurbo` counterpart to [`Self::create`]: emits one
    /// register-hashed [`FastHashPerlin`] layer per octave scaled by `SQRT_2`,
    /// preserving exact mean (`0`), variance (`2·a²·σ²`), octave power spectrum,
    /// and a tighter `tight_perlin_abs_bound` while halving octave count and
    /// eliminating all permutation-table memory gathers.
    pub fn create_turbo(&self, random: &mut RandomSource) -> NoiseStack {
        let first_random = random.fork_positional();
        let mut stack = NoiseStack::builder();
        for octave in &self.octaves {
            let seed = octave.seed();
            let noise = FastHashPerlin::new(&mut first_random.from_hash_of(&seed));
            let value_factor =
                (self.normalization_factor * octave.amplitude * std::f64::consts::SQRT_2) as f32;
            stack = stack.add(Noise::FastHash(noise), octave.frequency, value_factor);
        }
        stack.build()
    }

    /// `NormalNoise.createForLegacyNetherBiome` (`NormalNoise`):
    /// both halves are `LegacyFbmInitializer` stacks.
    pub fn create_for_legacy_nether_biome(&self, random: &mut RandomSource) -> NoiseStack {
        let mut amplitudes = self.parameters.amplitude_modifiers.clone();
        if amplitudes.is_empty() {
            amplitudes = vec![1.0; self.parameters.octave_count.max(0) as usize];
        }
        let first = legacy_fbm_initializer(random, self.parameters.base_octave, &amplitudes);
        let second = legacy_fbm_initializer(random, self.parameters.base_octave, &amplitudes);
        let value_factor = (self.normalization_factor * self.parameters.base_amplitude) as f32;
        NoiseStack::builder()
            .add_stack(&first, 1.0, value_factor)
            .add_stack(&second, 1.0181268882175227, value_factor)
            .build()
    }

    pub fn max_value(&self) -> f64 {
        self.max_value as f64
    }
}

/// `LegacyFbmInitializer.createForLegacyNetherBiome`
/// (`LegacyFbmInitializer`).
fn legacy_fbm_initializer(
    random: &mut RandomSource,
    first_octave: i32,
    amplitudes: &[f64],
) -> NoiseStack {
    let octaves = amplitudes.len() as i32;
    let zero_octave_index = -first_octave;
    let mut noise_levels: Vec<Option<PerlinNoise>> = (0..octaves.max(0)).map(|_| None).collect();
    let zero_octave = PerlinNoise::new(random);
    if zero_octave_index >= 0 && zero_octave_index < octaves {
        let amplitude = amplitudes[zero_octave_index as usize];
        if amplitude != 0.0 {
            noise_levels[zero_octave_index as usize] = Some(zero_octave);
        }
    }
    let mut i = zero_octave_index - 1;
    while i >= 0 {
        if i < octaves {
            let amplitude = amplitudes[i as usize];
            if amplitude != 0.0 {
                noise_levels[i as usize] = Some(PerlinNoise::new(random));
            } else {
                // `LegacyFbmInitializer.skipOctave`.
                random.consume_count(262);
            }
        } else {
            random.consume_count(262);
        }
        i -= 1;
    }
    if zero_octave_index < octaves - 1 {
        panic!("Positive octaves are temporarily disabled");
    }
    let mut factor = mth::pow(2.0, -zero_octave_index as f64);
    let mut value_factor =
        mth::pow(2.0, (octaves - 1) as f64) / (mth::pow(2.0, octaves as f64) - 1.0);
    let mut stack = NoiseStack::builder();
    for (i, level) in noise_levels.into_iter().enumerate() {
        if let Some(noise) = level {
            stack = stack.add(
                Noise::Perlin(noise),
                factor,
                (value_factor * amplitudes[i]) as f32,
            );
        }
        factor *= 2.0;
        value_factor /= 2.0;
    }
    stack.build()
}

// ---------------------------------------------------------------------------
// BlendedNoise
// ---------------------------------------------------------------------------

/// `BlendedNoise.FbmSet` (`BlendedNoise`).
#[derive(Clone, Debug)]
pub struct FbmSet {
    pub min_limit_noise: NoiseStack,
    pub max_limit_noise: NoiseStack,
    pub main_noise: NoiseStack,
}

/// `BlendedNoise` (`BlendedNoise`): the `old_blended_noise` density
/// function, now a record of five scales.
#[derive(Clone, Debug)]
pub struct BlendedNoise {
    pub xz_scale: f64,
    pub y_scale: f64,
    pub xz_factor: f64,
    pub y_factor: f64,
    pub smear_scale_multiplier: f64,
}

impl BlendedNoise {
    pub fn new(
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        Self {
            xz_scale,
            y_scale,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
        }
    }

    /// `BlendedNoise.CODEC` (`BlendedNoise`) for an embedded 26.3 document.
    pub fn from_json(v: &serde_json::Value) -> Self {
        Self::try_from_json(v).unwrap_or_else(|why| panic!("{why}"))
    }

    /// `BlendedNoise.CODEC` as a fallible decode: all five scales must be numbers. A pack document that
    /// omits one is an `Err`, never a panic.
    pub fn try_from_json(v: &serde_json::Value) -> Result<Self, String> {
        let number = |key: &str| {
            v[key]
                .as_f64()
                .ok_or_else(|| format!("old_blended_noise needs a numeric {key}: {v}"))
        };
        Ok(Self::new(
            number("xz_scale")?,
            number("y_scale")?,
            number("xz_factor")?,
            number("y_factor")?,
            number("smear_scale_multiplier")?,
        ))
    }

    /// `BlendedNoise.xzMultiplier` (`BlendedNoise`).
    pub fn xz_multiplier(&self) -> f64 {
        684.412 * self.xz_scale
    }

    /// `BlendedNoise.yMultiplier` (`BlendedNoise`).
    pub fn y_multiplier(&self) -> f64 {
        684.412 * self.y_scale
    }

    /// `BlendedNoise.createFbmSet` (`BlendedNoise`).
    pub fn create_fbm_set(&self, random: &mut RandomSource) -> FbmSet {
        let limit_smear_scale_y = self.y_multiplier() * self.smear_scale_multiplier;
        let main_smear_scale_y = limit_smear_scale_y / self.y_factor;
        FbmSet {
            min_limit_noise: create_fbm(random, -15, limit_smear_scale_y, 0.9999847412109375),
            max_limit_noise: create_fbm(random, -15, limit_smear_scale_y, 0.9999847412109375),
            main_noise: create_fbm(random, -7, main_smear_scale_y, 12.75),
        }
    }

    /// `WorldgenMode::VanillaTurbo` counterpart to [`Self::create_fbm_set`]:
    /// uses [`FastHashSmearedPerlin`] (preserving exact Y-fudge overhangs) on the
    /// top 7 macro octaves of `min_limit`/`max_limit` (99.994% variance) and top
    /// 5 macro octaves of `main_noise` (99.904% variance), RMS-renormalized.
    pub fn create_fbm_set_turbo(&self, random: &mut RandomSource) -> FbmSet {
        let limit_smear_scale_y = self.y_multiplier() * self.smear_scale_multiplier;
        let main_smear_scale_y = limit_smear_scale_y / self.y_factor;
        FbmSet {
            min_limit_noise: create_fbm_turbo(random, -15, limit_smear_scale_y, 0.9999847412109375, 7),
            max_limit_noise: create_fbm_turbo(random, -15, limit_smear_scale_y, 0.9999847412109375, 7),
            main_noise: create_fbm_turbo(random, -7, main_smear_scale_y, 12.75, 5),
        }
    }

    /// `BlendedNoise.range` (`BlendedNoise`).
    pub fn range_max(&self) -> f32 {
        compute_fbm_range(
            -15,
            self.y_multiplier() * self.smear_scale_multiplier,
            0.9999847412109375,
        )
    }

    /// `BlendedNoise.compileSampler` (`BlendedNoise`):
    /// `lerp(clamp(main + 0.5, 0, 1), minLimit, maxLimit)`.
    pub fn compute(&self, fbm: &FbmSet, x: i32, y: i32, z: i32) -> f32 {
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        // `BlendedNoise.compileSampler` (`BlendedNoise`) builds
        // three `NoiseFunction.Sampler`s whose scales are computed ONCE:
        //   min/maxLimit: xzMultiplier,            yMultiplier
        //   main:         xzMultiplier / xzFactor, yMultiplier / yFactor
        // and `NoiseFunction.Sampler.sampleValue` then does `blockX * scale`
        // (`NoiseFunction`). Dividing the *scale* and multiplying the
        // block is not the same double as multiplying the block and dividing
        // afterwards, and the difference survives into the f32 sample.
        let main_xz_scale = xz_multiplier / self.xz_factor;
        let main_y_scale = y_multiplier / self.y_factor;
        let min_limit = || fbm.min_limit_noise.get(
            x as f64 * xz_multiplier,
            y as f64 * y_multiplier,
            z as f64 * xz_multiplier,
        );
        let max_limit = || fbm.max_limit_noise.get(
            x as f64 * xz_multiplier,
            y as f64 * y_multiplier,
            z as f64 * xz_multiplier,
        );
        let main = fbm.main_noise.get(
            x as f64 * main_xz_scale,
            y as f64 * main_y_scale,
            z as f64 * main_xz_scale,
        );
        // `BlendedNoise.compileSampler` builds
        // `LerpFunction.Sampler(clamp(main + 0.5, 0, 1), minLimit, maxLimit)`
        // (`BlendedNoise`), and `LerpFunction.Sampler.sampleValue`
        // returns a branch untouched when alpha is exactly 0 or 1
        // (`LerpFunction`). Evaluate the choice first and never
        // sample the unused 16-octave limit stack.
        let choice = mth::clamp_f32(main + 0.5, 0.0, 1.0);
        if choice == 0.0 {
            return min_limit();
        }
        if choice == 1.0 {
            return max_limit();
        }
        mth::lerp_f32(choice, min_limit(), max_limit())
    }

    /// Batch-evaluate `old_blended_noise` across a Y column, compacting active
    /// `choice < 1.0` (`min_limit`) and `choice > 0.0` (`max_limit`) subsets so
    /// saturated entries skip the unused 16-octave limit stack while keeping
    /// 16-wide AVX-512 / 8-wide AVX2 SoA execution. Bit-identical to [`Self::compute`].
    pub fn compute_column(&self, fbm: &FbmSet, x: i32, z: i32, ys: impl Fn(usize) -> i32, out: &mut [f32]) {
        let n = out.len();
        if n == 0 {
            return;
        }
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_xz_scale = xz_multiplier / self.xz_factor;
        let main_y_scale = y_multiplier / self.y_factor;

        let mut main_stack = [0.0f32; 64];
        let mut main_heap: Vec<f32>;
        let main_buf: &mut [f32] = if n <= main_stack.len() {
            &mut main_stack[..n]
        } else {
            main_heap = vec![0.0f32; n];
            &mut main_heap
        };
        fbm.main_noise.get_column(
            x as f64 * main_xz_scale,
            z as f64 * main_xz_scale,
            |i| ys(i) as f64 * main_y_scale,
            main_buf,
        );

        let mut min_idx_stack = [0u16; 64];
        let mut max_idx_stack = [0u16; 64];
        let mut min_idx_heap: Vec<u16>;
        let mut max_idx_heap: Vec<u16>;
        let (min_indices, max_indices): (&mut [u16], &mut [u16]) = if n <= 64 {
            (&mut min_idx_stack[..n], &mut max_idx_stack[..n])
        } else {
            min_idx_heap = vec![0u16; n];
            max_idx_heap = vec![0u16; n];
            (&mut min_idx_heap, &mut max_idx_heap)
        };
        let mut min_len = 0usize;
        let mut max_len = 0usize;
        for i in 0..n {
            let c = mth::clamp_f32(main_buf[i] + 0.5, 0.0, 1.0);
            main_buf[i] = c;
            if c < 1.0 {
                min_indices[min_len] = i as u16;
                min_len += 1;
            }
            if c > 0.0 {
                max_indices[max_len] = i as u16;
                max_len += 1;
            }
        }

        let lim_x = x as f64 * xz_multiplier;
        let lim_z = z as f64 * xz_multiplier;

        let mut min_stack = [0.0f32; 64];
        let mut min_heap: Vec<f32>;
        let min_buf: &mut [f32] = if min_len > 0 {
            let buf: &mut [f32] = if min_len <= min_stack.len() {
                &mut min_stack[..min_len]
            } else {
                min_heap = vec![0.0f32; min_len];
                &mut min_heap
            };
            if min_len == n {
                fbm.min_limit_noise
                    .get_column(lim_x, lim_z, |i| ys(i) as f64 * y_multiplier, buf);
            } else {
                let idx = &min_indices[..min_len];
                fbm.min_limit_noise
                    .get_column(lim_x, lim_z, |k| ys(idx[k] as usize) as f64 * y_multiplier, buf);
            }
            buf
        } else {
            &mut []
        };

        let mut max_stack = [0.0f32; 64];
        let mut max_heap: Vec<f32>;
        let max_buf: &mut [f32] = if max_len > 0 {
            let buf: &mut [f32] = if max_len <= max_stack.len() {
                &mut max_stack[..max_len]
            } else {
                max_heap = vec![0.0f32; max_len];
                &mut max_heap
            };
            if max_len == n {
                fbm.max_limit_noise
                    .get_column(lim_x, lim_z, |i| ys(i) as f64 * y_multiplier, buf);
            } else {
                let idx = &max_indices[..max_len];
                fbm.max_limit_noise
                    .get_column(lim_x, lim_z, |k| ys(idx[k] as usize) as f64 * y_multiplier, buf);
            }
            buf
        } else {
            &mut []
        };

        let mut mi = 0usize;
        let mut xi = 0usize;
        for i in 0..n {
            let choice = main_buf[i];
            out[i] = if choice == 0.0 {
                let v = min_buf[mi];
                mi += 1;
                v
            } else if choice == 1.0 {
                let v = max_buf[xi];
                xi += 1;
                v
            } else {
                let lo = min_buf[mi];
                let hi = max_buf[xi];
                mi += 1;
                xi += 1;
                mth::lerp_f32(choice, lo, hi)
            };
        }
    }

    /// Convenience wrapper over [`Self::compute_column`] for an arbitrary slice of Y coordinates.
    #[inline]
    pub fn compute_ys(&self, fbm: &FbmSet, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        debug_assert_eq!(ys.len(), out.len());
        self.compute_column(fbm, x, z, |i| ys[i], out);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[allow(dead_code)]
    #[inline]
    pub(crate) unsafe fn compute_ys_avx2(&self, fbm: &FbmSet, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        let n = out.len();
        if n == 0 {
            return;
        }
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_xz_scale = xz_multiplier / self.xz_factor;
        let main_y_scale = y_multiplier / self.y_factor;

        let mut main_stack = [0.0f32; 64];
        let mut main_heap: Vec<f32>;
        let main_buf: &mut [f32] = if n <= main_stack.len() {
            &mut main_stack[..n]
        } else {
            main_heap = vec![0.0f32; n];
            &mut main_heap
        };
        unsafe {
            fbm.main_noise.get_column_avx2(
                x as f64 * main_xz_scale,
                z as f64 * main_xz_scale,
                |i| ys[i] as f64 * main_y_scale,
                main_buf,
            );
        }

        let mut min_idx_stack = [0u16; 64];
        let mut max_idx_stack = [0u16; 64];
        let mut min_idx_heap: Vec<u16>;
        let mut max_idx_heap: Vec<u16>;
        let (min_indices, max_indices): (&mut [u16], &mut [u16]) = if n <= 64 {
            (&mut min_idx_stack[..n], &mut max_idx_stack[..n])
        } else {
            min_idx_heap = vec![0u16; n];
            max_idx_heap = vec![0u16; n];
            (&mut min_idx_heap, &mut max_idx_heap)
        };
        let mut min_len = 0usize;
        let mut max_len = 0usize;
        for i in 0..n {
            let c = mth::clamp_f32(main_buf[i] + 0.5, 0.0, 1.0);
            main_buf[i] = c;
            if c < 1.0 {
                min_indices[min_len] = i as u16;
                min_len += 1;
            }
            if c > 0.0 {
                max_indices[max_len] = i as u16;
                max_len += 1;
            }
        }

        let lim_x = x as f64 * xz_multiplier;
        let lim_z = z as f64 * xz_multiplier;

        let mut min_stack = [0.0f32; 64];
        let mut min_heap: Vec<f32>;
        let min_buf: &mut [f32] = if min_len > 0 {
            let buf: &mut [f32] = if min_len <= min_stack.len() {
                &mut min_stack[..min_len]
            } else {
                min_heap = vec![0.0f32; min_len];
                &mut min_heap
            };
            if min_len == n {
                unsafe {
                    fbm.min_limit_noise.get_column_avx2(lim_x, lim_z, |i| ys[i] as f64 * y_multiplier, buf);
                }
            } else {
                let idx = &min_indices[..min_len];
                unsafe {
                    fbm.min_limit_noise.get_column_avx2(
                        lim_x,
                        lim_z,
                        |k| ys[idx[k] as usize] as f64 * y_multiplier,
                        buf,
                    );
                }
            }
            buf
        } else {
            &mut []
        };

        let mut max_stack = [0.0f32; 64];
        let mut max_heap: Vec<f32>;
        let max_buf: &mut [f32] = if max_len > 0 {
            let buf: &mut [f32] = if max_len <= max_stack.len() {
                &mut max_stack[..max_len]
            } else {
                max_heap = vec![0.0f32; max_len];
                &mut max_heap
            };
            if max_len == n {
                unsafe {
                    fbm.max_limit_noise.get_column_avx2(lim_x, lim_z, |i| ys[i] as f64 * y_multiplier, buf);
                }
            } else {
                let idx = &max_indices[..max_len];
                unsafe {
                    fbm.max_limit_noise.get_column_avx2(
                        lim_x,
                        lim_z,
                        |k| ys[idx[k] as usize] as f64 * y_multiplier,
                        buf,
                    );
                }
            }
            buf
        } else {
            &mut []
        };

        let mut mi = 0usize;
        let mut xi = 0usize;
        for i in 0..n {
            let choice = main_buf[i];
            out[i] = if choice == 0.0 {
                let v = min_buf[mi];
                mi += 1;
                v
            } else if choice == 1.0 {
                let v = max_buf[xi];
                xi += 1;
                v
            } else {
                let lo = min_buf[mi];
                let hi = max_buf[xi];
                mi += 1;
                xi += 1;
                mth::lerp_f32(choice, lo, hi)
            };
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[allow(dead_code)]
    #[inline]
    pub(crate) unsafe fn compute_ys_avx512(&self, fbm: &FbmSet, x: i32, z: i32, ys: &[i32], out: &mut [f32]) {
        let n = out.len();
        if n == 0 {
            return;
        }
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_xz_scale = xz_multiplier / self.xz_factor;
        let main_y_scale = y_multiplier / self.y_factor;

        let mut main_stack = [0.0f32; 64];
        let mut main_heap: Vec<f32>;
        let main_buf: &mut [f32] = if n <= main_stack.len() {
            &mut main_stack[..n]
        } else {
            main_heap = vec![0.0f32; n];
            &mut main_heap
        };
        unsafe {
            fbm.main_noise.get_column_avx512(
                x as f64 * main_xz_scale,
                z as f64 * main_xz_scale,
                |i| ys[i] as f64 * main_y_scale,
                main_buf,
            );
        }

        let mut min_idx_stack = [0u16; 64];
        let mut max_idx_stack = [0u16; 64];
        let mut min_idx_heap: Vec<u16>;
        let mut max_idx_heap: Vec<u16>;
        let (min_indices, max_indices): (&mut [u16], &mut [u16]) = if n <= 64 {
            (&mut min_idx_stack[..n], &mut max_idx_stack[..n])
        } else {
            min_idx_heap = vec![0u16; n];
            max_idx_heap = vec![0u16; n];
            (&mut min_idx_heap, &mut max_idx_heap)
        };
        let mut min_len = 0usize;
        let mut max_len = 0usize;
        for i in 0..n {
            let c = mth::clamp_f32(main_buf[i] + 0.5, 0.0, 1.0);
            main_buf[i] = c;
            if c < 1.0 {
                min_indices[min_len] = i as u16;
                min_len += 1;
            }
            if c > 0.0 {
                max_indices[max_len] = i as u16;
                max_len += 1;
            }
        }

        let lim_x = x as f64 * xz_multiplier;
        let lim_z = z as f64 * xz_multiplier;

        let mut min_stack = [0.0f32; 64];
        let mut min_heap: Vec<f32>;
        let min_buf: &mut [f32] = if min_len > 0 {
            let buf: &mut [f32] = if min_len <= min_stack.len() {
                &mut min_stack[..min_len]
            } else {
                min_heap = vec![0.0f32; min_len];
                &mut min_heap
            };
            if min_len == n {
                unsafe {
                    fbm.min_limit_noise.get_column_avx512(lim_x, lim_z, |i| ys[i] as f64 * y_multiplier, buf);
                }
            } else {
                let idx = &min_indices[..min_len];
                unsafe {
                    fbm.min_limit_noise.get_column_avx512(
                        lim_x,
                        lim_z,
                        |k| ys[idx[k] as usize] as f64 * y_multiplier,
                        buf,
                    );
                }
            }
            buf
        } else {
            &mut []
        };

        let mut max_stack = [0.0f32; 64];
        let mut max_heap: Vec<f32>;
        let max_buf: &mut [f32] = if max_len > 0 {
            let buf: &mut [f32] = if max_len <= max_stack.len() {
                &mut max_stack[..max_len]
            } else {
                max_heap = vec![0.0f32; max_len];
                &mut max_heap
            };
            if max_len == n {
                unsafe {
                    fbm.max_limit_noise.get_column_avx512(lim_x, lim_z, |i| ys[i] as f64 * y_multiplier, buf);
                }
            } else {
                let idx = &max_indices[..max_len];
                unsafe {
                    fbm.max_limit_noise.get_column_avx512(
                        lim_x,
                        lim_z,
                        |k| ys[idx[k] as usize] as f64 * y_multiplier,
                        buf,
                    );
                }
            }
            buf
        } else {
            &mut []
        };

        let mut mi = 0usize;
        let mut xi = 0usize;
        for i in 0..n {
            let choice = main_buf[i];
            out[i] = if choice == 0.0 {
                let v = min_buf[mi];
                mi += 1;
                v
            } else if choice == 1.0 {
                let v = max_buf[xi];
                xi += 1;
                v
            } else {
                let lo = min_buf[mi];
                let hi = max_buf[xi];
                mi += 1;
                xi += 1;
                mth::lerp_f32(choice, lo, hi)
            };
        }
    }

    /// Prepare column-hoisted Perlin state for `old_blended_noise` at `(x, z)`.
    /// `min_limit` and `max_limit` columns are initialized lazily on first use.
    #[inline]
    pub fn column(&self, fbm: &FbmSet, x: i32, z: i32) -> BlendedNoiseColumn {
        let xz_multiplier = self.xz_multiplier();
        let main_xz_scale = xz_multiplier / self.xz_factor;
        let main = fbm.main_noise.column(x as f64 * main_xz_scale, z as f64 * main_xz_scale);
        BlendedNoiseColumn {
            x,
            z,
            main,
            min_limit: None,
            max_limit: None,
        }
    }

    /// Bit-identical to [`BlendedNoise::compute`] at `(col.x, y, col.z)`.
    #[inline]
    pub fn compute_in_column(&self, fbm: &FbmSet, col: &mut BlendedNoiseColumn, y: i32) -> f32 {
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_y_scale = y_multiplier / self.y_factor;
        let main = fbm.main_noise.get_in_column(&col.main, y as f64 * main_y_scale);
        let choice = mth::clamp_f32(main + 0.5, 0.0, 1.0);
        if choice == 0.0 {
            let mc = col.min_limit.get_or_insert_with(|| {
                fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return fbm.min_limit_noise.get_in_column(mc, y as f64 * y_multiplier);
        }
        if choice == 1.0 {
            let mc = col.max_limit.get_or_insert_with(|| {
                fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return fbm.max_limit_noise.get_in_column(mc, y as f64 * y_multiplier);
        }
        let min_c = col.min_limit.get_or_insert_with(|| {
            fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let min_v = fbm.min_limit_noise.get_in_column(min_c, y as f64 * y_multiplier);
        let max_c = col.max_limit.get_or_insert_with(|| {
            fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let max_v = fbm.max_limit_noise.get_in_column(max_c, y as f64 * y_multiplier);
        mth::lerp_f32(choice, min_v, max_v)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline]
    #[allow(dead_code)]
    pub(crate) unsafe fn compute_in_column_avx2(&self, fbm: &FbmSet, col: &mut BlendedNoiseColumn, y: i32) -> f32 {
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_y_scale = y_multiplier / self.y_factor;
        let main = unsafe { fbm.main_noise.get_in_column_avx2(&col.main, y as f64 * main_y_scale) };
        let choice = mth::clamp_f32(main + 0.5, 0.0, 1.0);
        if choice == 0.0 {
            let mc = col.min_limit.get_or_insert_with(|| {
                fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return unsafe { fbm.min_limit_noise.get_in_column_avx2(mc, y as f64 * y_multiplier) };
        }
        if choice == 1.0 {
            let mc = col.max_limit.get_or_insert_with(|| {
                fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return unsafe { fbm.max_limit_noise.get_in_column_avx2(mc, y as f64 * y_multiplier) };
        }
        let min_c = col.min_limit.get_or_insert_with(|| {
            fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let min_v = unsafe { fbm.min_limit_noise.get_in_column_avx2(min_c, y as f64 * y_multiplier) };
        let max_c = col.max_limit.get_or_insert_with(|| {
            fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let max_v = unsafe { fbm.max_limit_noise.get_in_column_avx2(max_c, y as f64 * y_multiplier) };
        mth::lerp_f32(choice, min_v, max_v)
    }
}

/// Column-hoisted Perlin state for [`BlendedNoise::compute_in_column`].
#[derive(Clone, Copy, Debug)]
pub struct BlendedNoiseColumn {
    x: i32,
    z: i32,
    main: NoiseStackColumn,
    min_limit: Option<NoiseStackColumn>,
    max_limit: Option<NoiseStackColumn>,
}

/// `BlendedNoise.createFbm` (`BlendedNoise`).
pub fn create_fbm(
    random: &mut RandomSource,
    first_octave: i32,
    smear_scale_y: f64,
    mut value_factor: f64,
) -> NoiseStack {
    if first_octave > 0 {
        panic!("firstOctave>0");
    }
    let octaves = -first_octave + 1;
    let mut factor = 1.0;
    value_factor /= mth::pow(2.0, octaves as f64) - 1.0;
    let mut stack = NoiseStack::builder();
    let mut i = octaves - 1;
    while i >= 0 {
        stack = stack.add(
            Noise::SmearedPerlin(SmearedPerlinNoise::new(random, smear_scale_y * factor)),
            factor,
            value_factor as f32,
        );
        factor /= 2.0;
        value_factor *= 2.0;
        i -= 1;
    }
    stack.build()
}

/// Variance-preserving macro-octave [`FastHashSmearedPerlin`] FBM stack for `VanillaTurbo`.
pub fn create_fbm_turbo(
    random: &mut RandomSource,
    first_octave: i32,
    smear_scale_y: f64,
    mut value_factor: f64,
    keep_coarsest: i32,
) -> NoiseStack {
    if first_octave > 0 {
        panic!("firstOctave>0");
    }
    let octaves = -first_octave + 1;
    let keep = keep_coarsest.clamp(1, octaves);
    let skip = octaves - keep;
    value_factor /= mth::pow(2.0, octaves as f64) - 1.0;
    let all_var = mth::pow(4.0, octaves as f64) - 1.0;
    let kept_var = mth::pow(4.0, octaves as f64) - mth::pow(4.0, skip as f64);
    let renorm = (all_var / kept_var).sqrt();

    let mut factor = mth::pow(0.5, skip as f64);
    value_factor *= mth::pow(2.0, skip as f64) * renorm;
    let mut stack = NoiseStack::builder();
    let mut i = keep - 1;
    while i >= 0 {
        stack = stack.add(
            Noise::FastHashSmeared(FastHashSmearedPerlin::new(random, smear_scale_y * factor)),
            factor,
            value_factor as f32,
        );
        factor /= 2.0;
        value_factor *= 2.0;
        i -= 1;
    }
    stack.build()
}

/// `BlendedNoise.computeFbmRange` (`BlendedNoise`).
fn compute_fbm_range(first_octave: i32, smear_scale_y: f64, mut value_factor: f64) -> f32 {
    let octaves = -first_octave + 1;
    let mut factor = 1.0;
    value_factor /= mth::pow(2.0, octaves as f64) - 1.0;
    let mut range = 0.0f32;
    let mut i = octaves - 1;
    while i >= 0 {
        let layer_range = SmearedPerlinNoise::range(smear_scale_y * factor) * value_factor as f32;
        range += layer_range.abs();
        factor /= 2.0;
        value_factor *= 2.0;
        i -= 1;
    }
    range
}

/// `Biome`'s temperature noises: `new SimplexNoise(new WorldgenRandom(new
/// LegacyRandomSource(seed)), true)` (`Biome`).
pub fn worldgen_simplex_noise(seed: i64, discard_noise_offset: bool) -> SimplexNoise {
    // `new SimplexNoise(new WorldgenRandom(new LegacyRandomSource(seed)), true)`
    // — `WorldgenRandom` is a `BitRandomSource` over the legacy source, so the
    // legacy source itself produces the same draws.
    let mut random = RandomSource::create(seed);
    SimplexNoise::with_offset(&mut random, discard_noise_offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_blended_noise_preserves_eager_sample_bits() {
        let noise = BlendedNoise::new(0.25, 0.125, 80.0, 160.0, 8.0);
        let mut saturated = 0;
        for seed in [0, -1, 20260930, 332303982] {
            let fbm = noise.create_fbm_set(&mut RandomSource::create(seed));
            for (x, y, z) in crate::sample_points(500) {
                let (x, y, z) = (x as i32, y as i32, z as i32);
                let main = fbm.main_noise.get(
                    x as f64 * (noise.xz_multiplier() / noise.xz_factor),
                    y as f64 * (noise.y_multiplier() / noise.y_factor),
                    z as f64 * (noise.xz_multiplier() / noise.xz_factor),
                );
                let min = fbm.min_limit_noise.get(
                    x as f64 * noise.xz_multiplier(),
                    y as f64 * noise.y_multiplier(),
                    z as f64 * noise.xz_multiplier(),
                );
                let max = fbm.max_limit_noise.get(
                    x as f64 * noise.xz_multiplier(),
                    y as f64 * noise.y_multiplier(),
                    z as f64 * noise.xz_multiplier(),
                );
                let choice = mth::clamp_f32(main + 0.5, 0.0, 1.0);
                let expected = if choice == 0.0 {
                    saturated += 1;
                    min
                } else if choice == 1.0 {
                    saturated += 1;
                    max
                } else {
                    mth::lerp_f32(choice, min, max)
                };
                assert_eq!(noise.compute(&fbm, x, y, z).to_bits(), expected.to_bits(), "@{seed} {x}/{y}/{z}");
            }
        }
        assert!(saturated > 0, "exercise the skipped limit stack");
    }

    /// The sampler of 26.3 `PerlinNoise.sampleAndLerp` with the gradient read as `i32` and converted at each corner, as
    /// before [`GRADIENT_F32`]; the reference the table must match bit for bit.
    fn reference_get(p: &PerlinNoise, x: f64, y: f64, z: f64) -> f32 {
        let base = &p.base;
        let x = wrap(x) + base.offset_x;
        let y = wrap(y) + base.offset_y;
        let z = wrap(z) + base.offset_z;
        let (fx, fy, fz) = (mth::floor(x), mth::floor(y), mth::floor(z));
        let (rx, ry, rz) = ((x - fx as f64) as f32, (y - fy as f64) as f32, (z - fz as f64) as f32);
        let x0 = base.permute(fx);
        let x1 = base.permute(fx + 1);
        let corner = |xy: i32, zz: i32, dx: f32, dy: f32, dz: f32| {
            let g = GRADIENT[(base.permute(xy + zz) & 15) as usize];
            g[0] as f32 * (rx + dx) + g[1] as f32 * (ry + dy) + g[2] as f32 * (rz + dz)
        };
        let xy00 = base.permute(x0 + fy);
        let xy01 = base.permute(x0 + fy + 1);
        let xy10 = base.permute(x1 + fy);
        let xy11 = base.permute(x1 + fy + 1);
        let d000 = corner(xy00, fz, 0.0, 0.0, 0.0);
        let d100 = corner(xy10, fz, -1.0, 0.0, 0.0);
        let d010 = corner(xy01, fz, 0.0, -1.0, 0.0);
        let d110 = corner(xy11, fz, -1.0, -1.0, 0.0);
        let d001 = corner(xy00, fz + 1, 0.0, 0.0, -1.0);
        let d101 = corner(xy10, fz + 1, -1.0, 0.0, -1.0);
        let d011 = corner(xy01, fz + 1, 0.0, -1.0, -1.0);
        let d111 = corner(xy11, fz + 1, -1.0, -1.0, -1.0);
        mth::lerp3_f32(
            mth::smoothstep_f32(rx),
            mth::smoothstep_f32(ry),
            mth::smoothstep_f32(rz),
            d000, d100, d010, d110, d001, d101, d011, d111,
        )
    }

    #[test]
    fn perlin_gradient_table_matches_reference_bits() {
        for seed in [0i64, -1, 20260930, 332303982] {
            let noise = PerlinNoise::new(&mut RandomSource::create(seed));
            for k in -4..=8 {
                let freq = 2f64.powi(k);
                for (x, y, z) in crate::sample_points(64) {
                    let (x, y, z) = (x * freq, y * freq, z * freq);
                    assert_eq!(noise.get(x, y, z).to_bits(), reference_get(&noise, x, y, z).to_bits(), "@{seed} f{k} {x}/{y}/{z}");
                    let column = noise.column(x, z);
                    assert_eq!(noise.get_in_column(&column, y).to_bits(), reference_get(&noise, x, y, z).to_bits());
                }
            }
        }
    }

    #[test]
    fn noise_column_matches_point_bits() {
        for seed in [0, -1, 20260930, 332303982] {
            let stack = NormalNoise::new(NormalNoise::parity_parameters(-4, &[1.0, 0.5, 0.0, 0.25, 1.0]))
                .create(&mut RandomSource::create(seed));
            let mut out = vec![0.0f32; 49];
            for (x, y, z) in crate::sample_points(200) {
                let (x, y, z) = (x * 1.0e-3 + 0.25, y * 1.0e-3 - 3.5, z * 1.0e-3);
                let ys: Vec<f64> = (0..out.len()).map(|i| (i as f64 - 8.0) * 8.0 + y).collect();
                stack.get_column(x, z, |i| ys[i], &mut out);
                for (i, &v) in out.iter().enumerate() {
                    assert_eq!(v.to_bits(), stack.get(x, ys[i], z).to_bits());
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn floor_wrapped_avx2(v: f64) -> i32 {
    use std::arch::x86_64::*;
    // `wrap(coord) + offset` is in `[-16777216, 16777472]` for every finite input,
    // so hardware `vroundsd` + `vcvtsd2si` is exact and branchless.
    let x = _mm_set_sd(v);
    _mm_cvtsd_si32(_mm_floor_sd(x, x))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn sample_corners_avx2(
    perms2: &[u8; 512],
    x0: i32,
    x1: i32,
    y: i32,
    z: i32,
    rx: f32,
    ry: f32,
    rz: f32,
    x_alpha: f32,
    y_alpha: f32,
    z_alpha: f32,
) -> f32 {
    use std::arch::x86_64::*;

    let ix0 = (x0.wrapping_add(y) as usize) & 0xFF;
    let ix1 = (x1.wrapping_add(y) as usize) & 0xFF;
    let xy00 = perms2[ix0] as usize;
    let xy01 = perms2[ix0 + 1] as usize;
    let xy10 = perms2[ix1] as usize;
    let xy11 = perms2[ix1 + 1] as usize;
    let z0 = (z as usize) & 0xFF;
    let z1 = z0 + 1;
    let packed = (perms2[xy00 + z0] as u64)
        | ((perms2[xy01 + z0] as u64) << 8)
        | ((perms2[xy00 + z1] as u64) << 16)
        | ((perms2[xy01 + z1] as u64) << 24)
        | ((perms2[xy10 + z0] as u64) << 32)
        | ((perms2[xy11 + z0] as u64) << 40)
        | ((perms2[xy10 + z1] as u64) << 48)
        | ((perms2[xy11 + z1] as u64) << 56);

    let gx_tbl = _mm_setr_epi8(1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0);
    let gy_tbl = _mm_setr_epi8(1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1);
    let gz_tbl = _mm_setr_epi8(0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1);

    let h = _mm_and_si128(_mm_cvtsi64_si128(packed as i64), _mm_set1_epi8(0x0F));
    let gx = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gx_tbl, h)));
    let gy = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gy_tbl, h)));
    let gz = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gz_tbl, h)));

    let rx1 = rx - 1.0;
    let ry1 = ry - 1.0;
    let rz1 = rz - 1.0;
    let vx = _mm256_setr_ps(rx, rx, rx, rx, rx1, rx1, rx1, rx1);
    let vy = _mm256_setr_ps(ry, ry1, ry, ry1, ry, ry1, ry, ry1);
    let vz = _mm256_setr_ps(rz, rz, rz1, rz1, rz, rz, rz1, rz1);

    // Exact IEEE-754 order `(gx * vx + gy * vy) + gz * vz`, no FMA contraction.
    let d = _mm256_add_ps(
        _mm256_add_ps(_mm256_mul_ps(gx, vx), _mm256_mul_ps(gy, vy)),
        _mm256_mul_ps(gz, vz),
    );

    let lo = _mm256_castps256_ps128(d);
    let hi = _mm256_extractf128_ps(d, 1);
    let ax4 = _mm_set1_ps(x_alpha);
    let lx = _mm_add_ps(lo, _mm_mul_ps(ax4, _mm_sub_ps(hi, lo)));

    let y_lo = _mm_shuffle_ps(lx, lx, 0b10_00_10_00);
    let y_hi = _mm_shuffle_ps(lx, lx, 0b11_01_11_01);
    let ay4 = _mm_set1_ps(y_alpha);
    let ly = _mm_add_ps(y_lo, _mm_mul_ps(ay4, _mm_sub_ps(y_hi, y_lo)));

    let ly0 = _mm_cvtss_f32(ly);
    let ly1 = _mm_cvtss_f32(_mm_shuffle_ps(ly, ly, 0b01_01_01_01));
    ly0 + z_alpha * (ly1 - ly0)
}

#[cfg(target_arch = "x86_64")]
impl PerlinNoise {
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_avx2(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.base.offset_x;
        let y = wrap(y) + self.base.offset_y;
        let z = wrap(z) + self.base.offset_z;
        let floor_x = unsafe { floor_wrapped_avx2(x) };
        let floor_y = unsafe { floor_wrapped_avx2(y) };
        let floor_z = unsafe { floor_wrapped_avx2(z) };
        let rx = (x - floor_x as f64) as f32;
        let ry = (y - floor_y as f64) as f32;
        let rz = (z - floor_z as f64) as f32;
        let x0 = self.base.permute(floor_x);
        let x1 = self.base.permute(floor_x + 1);
        let x_alpha = mth::smoothstep_f32(rx);
        let y_alpha = mth::smoothstep_f32(ry);
        let z_alpha = mth::smoothstep_f32(rz);
        unsafe {
            sample_corners_avx2(
                &self.base.perms2,
                x0,
                x1,
                floor_y,
                floor_z,
                rx,
                ry,
                rz,
                x_alpha,
                y_alpha,
                z_alpha,
            )
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_in_column_avx2(&self, col: &PerlinColumn, y: f64) -> f32 {
        let y = wrap(y) + self.base.offset_y;
        let floor_y = unsafe { floor_wrapped_avx2(y) };
        let ry = (y - floor_y as f64) as f32;
        let y_alpha = mth::smoothstep_f32(ry);
        unsafe {
            sample_corners_avx2(
                &self.base.perms2,
                col.x0,
                col.x1,
                floor_y,
                col.floor_z,
                col.relative_x,
                ry,
                col.relative_z,
                col.x_alpha,
                y_alpha,
                col.z_alpha,
            )
        }
    }

    /// 8-wide cross-sample SoA AVX2 column accumulator: processes 8 Y-samples simultaneously
    /// with zero horizontal shuffles and explicit non-FMA `mul` + `add` (100% IEEE-754 bit-exact).
    #[target_feature(enable = "avx2")]
    unsafe fn add_column_avx2(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let perms2 = &self.base.perms2;
        let offset_y = self.base.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut rys = [0.0f32; 8];
            for k in 0..8 {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &rys, &rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        let rem = n - i;
        if rem >= 3 {
            let mut floor_ys = [0i32; 8];
            let mut rys = [0.0f32; 8];
            let mut tmp = [0.0f32; 8];
            for k in 0..rem {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
                tmp[k] = out[i + k];
            }
            for k in rem..8 {
                floor_ys[k] = floor_ys[rem - 1];
                rys[k] = rys[rem - 1];
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &rys, &rys, amplitude, &mut tmp);
            }
            out[i..n].copy_from_slice(&tmp[..rem]);
            return;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx2(col, ys(i) * frequency) };
            i += 1;
        }
    }
}

/// Evaluate 8 Y-samples in parallel (SoA layout: one `__m256` per lattice corner, zero horizontal
/// shuffles) and accumulate `out[k] += amplitude * sample[k]`.
/// Strictly non-FMA (`_mm256_mul_ps` + `_mm256_add_ps`) for bit-exact vanilla parity.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_8corners_soa_avx2(
    perms2: &[u8; 512],
    col: &PerlinColumn,
    floor_ys: &[i32; 8],
    rys: &[f32; 8],
    alpha_rys: &[f32; 8],
    amplitude: f32,
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let x0 = col.x0;
    let x1 = col.x1;
    let z0 = (col.floor_z as usize) & 0xFF;
    let z1 = z0 + 1;

    let mut h000 = [0u8; 8];
    let mut h100 = [0u8; 8];
    let mut h010 = [0u8; 8];
    let mut h110 = [0u8; 8];
    let mut h001 = [0u8; 8];
    let mut h101 = [0u8; 8];
    let mut h011 = [0u8; 8];
    let mut h111 = [0u8; 8];
    for k in 0..8 {
        let fy = floor_ys[k];
        let ix0 = (x0.wrapping_add(fy) as usize) & 0xFF;
        let ix1 = (x1.wrapping_add(fy) as usize) & 0xFF;
        let xy00 = perms2[ix0] as usize;
        let xy01 = perms2[ix0 + 1] as usize;
        let xy10 = perms2[ix1] as usize;
        let xy11 = perms2[ix1 + 1] as usize;
        h000[k] = perms2[xy00 + z0];
        h010[k] = perms2[xy01 + z0];
        h001[k] = perms2[xy00 + z1];
        h011[k] = perms2[xy01 + z1];
        h100[k] = perms2[xy10 + z0];
        h110[k] = perms2[xy11 + z0];
        h101[k] = perms2[xy10 + z1];
        h111[k] = perms2[xy11 + z1];
    }

    let gx_tbl = _mm_setr_epi8(1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0);
    let gy_tbl = _mm_setr_epi8(1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1);
    let gz_tbl = _mm_setr_epi8(0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1);
    let mask_0f = _mm_set1_epi8(0x0F);

    let vrx0 = _mm256_set1_ps(col.relative_x);
    let vrx1 = _mm256_set1_ps(col.relative_x - 1.0);
    let vrz0 = _mm256_set1_ps(col.relative_z);
    let vrz1 = _mm256_set1_ps(col.relative_z - 1.0);
    let vry0 = unsafe { _mm256_loadu_ps(rys.as_ptr()) };
    let vry1 = _mm256_sub_ps(vry0, _mm256_set1_ps(1.0));

    macro_rules! grad_dot_8 {
        ($h_arr:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let packed = i64::from_le_bytes($h_arr);
            let h = _mm_and_si128(_mm_cvtsi64_si128(packed), mask_0f);
            let gx = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gx_tbl, h)));
            let gy = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gy_tbl, h)));
            let gz = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gz_tbl, h)));
            _mm256_add_ps(
                _mm256_add_ps(_mm256_mul_ps(gx, $vx), _mm256_mul_ps(gy, $vy)),
                _mm256_mul_ps(gz, $vz),
            )
        }};
    }

    let c000 = grad_dot_8!(h000, vrx0, vry0, vrz0);
    let c100 = grad_dot_8!(h100, vrx1, vry0, vrz0);
    let c010 = grad_dot_8!(h010, vrx0, vry1, vrz0);
    let c110 = grad_dot_8!(h110, vrx1, vry1, vrz0);
    let c001 = grad_dot_8!(h001, vrx0, vry0, vrz1);
    let c101 = grad_dot_8!(h101, vrx1, vry0, vrz1);
    let c011 = grad_dot_8!(h011, vrx0, vry1, vrz1);
    let c111 = grad_dot_8!(h111, vrx1, vry1, vrz1);

    let ax = _mm256_set1_ps(col.x_alpha);
    let az = _mm256_set1_ps(col.z_alpha);
    // Exact `mth::smoothstep_f32(x) = ((x * x) * x) * (x * (x * 6.0 - 15.0) + 10.0)`
    let t = unsafe { _mm256_loadu_ps(alpha_rys.as_ptr()) };
    let t3 = _mm256_mul_ps(_mm256_mul_ps(t, t), t);
    let poly = _mm256_add_ps(
        _mm256_mul_ps(t, _mm256_sub_ps(_mm256_mul_ps(t, _mm256_set1_ps(6.0)), _mm256_set1_ps(15.0))),
        _mm256_set1_ps(10.0),
    );
    let ay = _mm256_mul_ps(t3, poly);

    let lx00 = _mm256_add_ps(c000, _mm256_mul_ps(ax, _mm256_sub_ps(c100, c000)));
    let lx10 = _mm256_add_ps(c010, _mm256_mul_ps(ax, _mm256_sub_ps(c110, c010)));
    let lx01 = _mm256_add_ps(c001, _mm256_mul_ps(ax, _mm256_sub_ps(c101, c001)));
    let lx11 = _mm256_add_ps(c011, _mm256_mul_ps(ax, _mm256_sub_ps(c111, c011)));

    let ly0 = _mm256_add_ps(lx00, _mm256_mul_ps(ay, _mm256_sub_ps(lx10, lx00)));
    let ly1 = _mm256_add_ps(lx01, _mm256_mul_ps(ay, _mm256_sub_ps(lx11, lx01)));

    let res = _mm256_add_ps(ly0, _mm256_mul_ps(az, _mm256_sub_ps(ly1, ly0)));
    let cur = unsafe { _mm256_loadu_ps(out.as_ptr()) };
    let next = _mm256_add_ps(cur, _mm256_mul_ps(_mm256_set1_ps(amplitude), res));
    unsafe { _mm256_storeu_ps(out.as_mut_ptr(), next) };
}

/// Evaluate 8 `(xs[k], y_const, zs[k])` samples in parallel (SoA 256-bit AVX2)
/// and accumulate `out[k] += amplitude * sample[k]`. Strictly non-FMA.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_xz_8_soa_avx2(
    base: &GradientNoise,
    frequency: f64,
    floor_y: i32,
    ry: f32,
    y_alpha: f32,
    amplitude: f32,
    xs: &[f64],
    zs: &[f64],
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let perms2 = &base.perms2;
    let offset_x = base.offset_x;
    let offset_z = base.offset_z;

    let mut rxs = [0.0f32; 8];
    let mut rzs = [0.0f32; 8];
    let mut h000 = [0u8; 8];
    let mut h100 = [0u8; 8];
    let mut h010 = [0u8; 8];
    let mut h110 = [0u8; 8];
    let mut h001 = [0u8; 8];
    let mut h101 = [0u8; 8];
    let mut h011 = [0u8; 8];
    let mut h111 = [0u8; 8];

    for k in 0..8 {
        let xx = wrap(xs[k] * frequency) + offset_x;
        let zz = wrap(zs[k] * frequency) + offset_z;
        let fx = unsafe { floor_wrapped_avx2(xx) };
        let fz = unsafe { floor_wrapped_avx2(zz) };
        rxs[k] = (xx - fx as f64) as f32;
        rzs[k] = (zz - fz as f64) as f32;
        let fx0 = (fx as usize) & 0xFF;
        let x0 = perms2[fx0] as i32;
        let x1 = perms2[fx0 + 1] as i32;
        let ix0 = (x0.wrapping_add(floor_y) as usize) & 0xFF;
        let ix1 = (x1.wrapping_add(floor_y) as usize) & 0xFF;
        let xy00 = perms2[ix0] as usize;
        let xy01 = perms2[ix0 + 1] as usize;
        let xy10 = perms2[ix1] as usize;
        let xy11 = perms2[ix1 + 1] as usize;
        let z0 = (fz as usize) & 0xFF;
        let z1 = z0 + 1;
        h000[k] = perms2[xy00 + z0];
        h010[k] = perms2[xy01 + z0];
        h001[k] = perms2[xy00 + z1];
        h011[k] = perms2[xy01 + z1];
        h100[k] = perms2[xy10 + z0];
        h110[k] = perms2[xy11 + z0];
        h101[k] = perms2[xy10 + z1];
        h111[k] = perms2[xy11 + z1];
    }

    let gx_tbl = _mm_setr_epi8(1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0);
    let gy_tbl = _mm_setr_epi8(1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1);
    let gz_tbl = _mm_setr_epi8(0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1);
    let mask_0f = _mm_set1_epi8(0x0F);

    let one = _mm256_set1_ps(1.0);
    let vrx0 = unsafe { _mm256_loadu_ps(rxs.as_ptr()) };
    let vrx1 = _mm256_sub_ps(vrx0, one);
    let vrz0 = unsafe { _mm256_loadu_ps(rzs.as_ptr()) };
    let vrz1 = _mm256_sub_ps(vrz0, one);
    let vry0 = _mm256_set1_ps(ry);
    let vry1 = _mm256_set1_ps(ry - 1.0);

    macro_rules! grad_dot_8 {
        ($h_arr:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let packed = i64::from_le_bytes($h_arr);
            let h = _mm_and_si128(_mm_cvtsi64_si128(packed), mask_0f);
            let gx = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gx_tbl, h)));
            let gy = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gy_tbl, h)));
            let gz = _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_shuffle_epi8(gz_tbl, h)));
            _mm256_add_ps(
                _mm256_add_ps(_mm256_mul_ps(gx, $vx), _mm256_mul_ps(gy, $vy)),
                _mm256_mul_ps(gz, $vz),
            )
        }};
    }

    let c000 = grad_dot_8!(h000, vrx0, vry0, vrz0);
    let c100 = grad_dot_8!(h100, vrx1, vry0, vrz0);
    let c010 = grad_dot_8!(h010, vrx0, vry1, vrz0);
    let c110 = grad_dot_8!(h110, vrx1, vry1, vrz0);
    let c001 = grad_dot_8!(h001, vrx0, vry0, vrz1);
    let c101 = grad_dot_8!(h101, vrx1, vry0, vrz1);
    let c011 = grad_dot_8!(h011, vrx0, vry1, vrz1);
    let c111 = grad_dot_8!(h111, vrx1, vry1, vrz1);

    let c6 = _mm256_set1_ps(6.0);
    let c15 = _mm256_set1_ps(15.0);
    let c10 = _mm256_set1_ps(10.0);
    let ax = _mm256_mul_ps(
        _mm256_mul_ps(_mm256_mul_ps(vrx0, vrx0), vrx0),
        _mm256_add_ps(_mm256_mul_ps(vrx0, _mm256_sub_ps(_mm256_mul_ps(vrx0, c6), c15)), c10),
    );
    let az = _mm256_mul_ps(
        _mm256_mul_ps(_mm256_mul_ps(vrz0, vrz0), vrz0),
        _mm256_add_ps(_mm256_mul_ps(vrz0, _mm256_sub_ps(_mm256_mul_ps(vrz0, c6), c15)), c10),
    );
    let ay = _mm256_set1_ps(y_alpha);

    let lx00 = _mm256_add_ps(c000, _mm256_mul_ps(ax, _mm256_sub_ps(c100, c000)));
    let lx10 = _mm256_add_ps(c010, _mm256_mul_ps(ax, _mm256_sub_ps(c110, c010)));
    let lx01 = _mm256_add_ps(c001, _mm256_mul_ps(ax, _mm256_sub_ps(c101, c001)));
    let lx11 = _mm256_add_ps(c011, _mm256_mul_ps(ax, _mm256_sub_ps(c111, c011)));

    let ly0 = _mm256_add_ps(lx00, _mm256_mul_ps(ay, _mm256_sub_ps(lx10, lx00)));
    let ly1 = _mm256_add_ps(lx01, _mm256_mul_ps(ay, _mm256_sub_ps(lx11, lx01)));

    let res = _mm256_add_ps(ly0, _mm256_mul_ps(az, _mm256_sub_ps(ly1, ly0)));
    let cur = unsafe { _mm256_loadu_ps(out.as_ptr()) };
    let next = _mm256_add_ps(cur, _mm256_mul_ps(_mm256_set1_ps(amplitude), res));
    unsafe { _mm256_storeu_ps(out.as_mut_ptr(), next) };
}

#[cfg(target_arch = "x86_64")]
impl SmearedPerlinNoise {
    /// 8-wide cross-sample SoA AVX2 column accumulator for `SmearedPerlinNoise`.
    #[target_feature(enable = "avx2")]
    unsafe fn add_column_avx2(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let perms2 = &self.perlin.base.perms2;
        let offset_y = self.perlin.base.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut fudged_ys = [0.0f32; 8];
            let mut alpha_rys = [0.0f32; 8];
            for k in 0..8 {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        let rem = n - i;
        if rem >= 3 {
            let mut floor_ys = [0i32; 8];
            let mut fudged_ys = [0.0f32; 8];
            let mut alpha_rys = [0.0f32; 8];
            let mut tmp = [0.0f32; 8];
            for k in 0..rem {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
                tmp[k] = out[i + k];
            }
            for k in rem..8 {
                floor_ys[k] = floor_ys[rem - 1];
                fudged_ys[k] = fudged_ys[rem - 1];
                alpha_rys[k] = alpha_rys[rem - 1];
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut tmp);
            }
            out[i..n].copy_from_slice(&tmp[..rem]);
            return;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx2(col, ys(i) * frequency) };
            i += 1;
        }
    }
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_avx2(&self, x: f64, y: f64, z: f64) -> f32 {
        let xx = wrap(x) + self.perlin.base.offset_x;
        let yy = wrap(y) + self.perlin.base.offset_y;
        let zz = wrap(z) + self.perlin.base.offset_z;
        let floor_x = unsafe { floor_wrapped_avx2(xx) };
        let floor_y = unsafe { floor_wrapped_avx2(yy) };
        let floor_z = unsafe { floor_wrapped_avx2(zz) };
        let rx = (xx - floor_x as f64) as f32;
        let relative_y = yy - floor_y as f64;
        let rz = (zz - floor_z as f64) as f32;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let x0 = self.perlin.base.permute(floor_x);
        let x1 = self.perlin.base.permute(floor_x + 1);
        let x_alpha = mth::smoothstep_f32(rx);
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        let z_alpha = mth::smoothstep_f32(rz);
        unsafe {
            sample_corners_avx2(
                &self.perlin.base.perms2,
                x0,
                x1,
                floor_y,
                floor_z,
                rx,
                fudged,
                rz,
                x_alpha,
                y_alpha,
                z_alpha,
            )
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_in_column_avx2(&self, col: &PerlinColumn, y: f64) -> f32 {
        let yy = wrap(y) + self.perlin.base.offset_y;
        let floor_y = unsafe { floor_wrapped_avx2(yy) };
        let relative_y = yy - floor_y as f64;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        unsafe {
            sample_corners_avx2(
                &self.perlin.base.perms2,
                col.x0,
                col.x1,
                floor_y,
                col.floor_z,
                col.relative_x,
                fudged,
                col.relative_z,
                col.x_alpha,
                y_alpha,
                col.z_alpha,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// AVX2 pure-register FastHashPerlin / FastHashSmearedPerlin kernels
// Zero memory gathers, zero multiplies in gradient dot, strictly non-FMA
// so scalar, AVX2, AVX-512, and NEON are 100% bit-identical.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn sample_corners_fast_avx2_fma(
    hx0: u32,
    hx1: u32,
    y: i32,
    z: i32,
    rx: f32,
    ry: f32,
    rz: f32,
    x_alpha: f32,
    y_alpha: f32,
    z_alpha: f32,
) -> f32 {
    use std::arch::x86_64::*;

    let hy0 = (y as u32).wrapping_mul(FAST_HASH_PY);
    let hy1 = hy0.wrapping_add(FAST_HASH_PY);
    let hz0 = (z as u32).wrapping_mul(FAST_HASH_PZ);
    let hz1 = hz0.wrapping_add(FAST_HASH_PZ);
    let h00 = hx0.wrapping_add(hz0);
    let h01 = hx0.wrapping_add(hz1);
    let h10 = hx1.wrapping_add(hz0);
    let h11 = hx1.wrapping_add(hz1);

    let h_in = _mm256_setr_epi32(
        h00.wrapping_add(hy0) as i32,
        h00.wrapping_add(hy1) as i32,
        h01.wrapping_add(hy0) as i32,
        h01.wrapping_add(hy1) as i32,
        h10.wrapping_add(hy0) as i32,
        h10.wrapping_add(hy1) as i32,
        h11.wrapping_add(hy0) as i32,
        h11.wrapping_add(hy1) as i32,
    );

    let v_mix = _mm256_set1_epi32(FAST_HASH_MIX as i32);
    let v_zero = _mm256_setzero_si256();
    let v_12 = _mm256_set1_epi32(12);
    let v_13 = _mm256_set1_epi32(13);
    let v_sign = _mm256_set1_epi32(i32::MIN);

    let mut h = _mm256_xor_si256(h_in, _mm256_srli_epi32(h_in, 15));
    h = _mm256_mullo_epi32(h, v_mix);
    h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 13));

    let rx1 = rx - 1.0;
    let ry1 = ry - 1.0;
    let rz1 = rz - 1.0;
    let vx = _mm256_setr_ps(rx, rx, rx, rx, rx1, rx1, rx1, rx1);
    let vy = _mm256_setr_ps(ry, ry1, ry, ry1, ry, ry1, ry, ry1);
    let vz = _mm256_setr_ps(rz, rz, rz1, rz1, rz, rz, rz1, rz1);

    let m_ge8 = _mm256_castsi256_ps(_mm256_slli_epi32(h, 28));
    let u = _mm256_blendv_ps(vx, vy, m_ge8);
    let m_lt4 = _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(h, v_12), v_zero));
    let m_12_14 = _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(h, v_13), v_12));
    let v_hi = _mm256_blendv_ps(vz, vx, m_12_14);
    let v = _mm256_blendv_ps(v_hi, vy, m_lt4);
    let sign_a = _mm256_castsi256_ps(_mm256_slli_epi32(h, 31));
    let sign_b = _mm256_castsi256_ps(_mm256_and_si256(_mm256_slli_epi32(h, 30), v_sign));
    let d = _mm256_add_ps(_mm256_xor_ps(u, sign_a), _mm256_xor_ps(v, sign_b));

    let lo = _mm256_castps256_ps128(d);
    let hi = _mm256_extractf128_ps(d, 1);
    let ax4 = _mm_set1_ps(x_alpha);
    let lx = _mm_fmadd_ps(ax4, _mm_sub_ps(hi, lo), lo);

    let y_lo = _mm_shuffle_ps(lx, lx, 0b10_00_10_00);
    let y_hi = _mm_shuffle_ps(lx, lx, 0b11_01_11_01);
    let ay4 = _mm_set1_ps(y_alpha);
    let ly = _mm_fmadd_ps(ay4, _mm_sub_ps(y_hi, y_lo), y_lo);

    let ly0 = _mm_cvtss_f32(ly);
    let ly1 = _mm_cvtss_f32(_mm_shuffle_ps(ly, ly, 0b01_01_01_01));
    z_alpha.mul_add(ly1 - ly0, ly0)
}

#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
#[target_feature(enable = "avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn sample_corners_fast_avx2(
    hx0: u32,
    hx1: u32,
    y: i32,
    z: i32,
    rx: f32,
    ry: f32,
    rz: f32,
    x_alpha: f32,
    y_alpha: f32,
    z_alpha: f32,
) -> f32 {
    if std::arch::is_x86_feature_detected!("fma") {
        return unsafe {
            sample_corners_fast_avx2_fma(hx0, hx1, y, z, rx, ry, rz, x_alpha, y_alpha, z_alpha)
        };
    }
    FastHashPerlin::sample_corners(hx0, hx1, y, z, rx, ry, rz, x_alpha, y_alpha, z_alpha)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_8corners_fast_soa_avx2_fma(
    col: &PerlinColumn,
    floor_ys: &[i32; 8],
    rys: &[f32; 8],
    alpha_rys: &[f32; 8],
    amplitude: f32,
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let hx0 = col.x0 as u32;
    let hx1 = col.x1 as u32;
    let hz0 = (col.floor_z as u32).wrapping_mul(FAST_HASH_PZ);
    let hz1 = hz0.wrapping_add(FAST_HASH_PZ);
    let vh00 = _mm256_set1_epi32(hx0.wrapping_add(hz0) as i32);
    let vh10 = _mm256_set1_epi32(hx1.wrapping_add(hz0) as i32);
    let vh01 = _mm256_set1_epi32(hx0.wrapping_add(hz1) as i32);
    let vh11 = _mm256_set1_epi32(hx1.wrapping_add(hz1) as i32);

    let v_py = _mm256_set1_epi32(FAST_HASH_PY as i32);
    let v_mix = _mm256_set1_epi32(FAST_HASH_MIX as i32);
    let v_zero = _mm256_setzero_si256();
    let v_12 = _mm256_set1_epi32(12);
    let v_13 = _mm256_set1_epi32(13);
    let v_sign = _mm256_set1_epi32(i32::MIN);

    let vfy = unsafe { _mm256_loadu_si256(floor_ys.as_ptr() as *const __m256i) };
    let vhy0 = _mm256_mullo_epi32(vfy, v_py);
    let vhy1 = _mm256_add_epi32(vhy0, v_py);

    let vrx0 = _mm256_set1_ps(col.relative_x);
    let vrx1 = _mm256_set1_ps(col.relative_x - 1.0);
    let vrz0 = _mm256_set1_ps(col.relative_z);
    let vrz1 = _mm256_set1_ps(col.relative_z - 1.0);
    let vry0 = unsafe { _mm256_loadu_ps(rys.as_ptr()) };
    let vry1 = _mm256_sub_ps(vry0, _mm256_set1_ps(1.0));

    macro_rules! fast_dot_8 {
        ($h_in:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let mut h = _mm256_xor_si256($h_in, _mm256_srli_epi32($h_in, 15));
            h = _mm256_mullo_epi32(h, v_mix);
            h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 13));
            let m_ge8 = _mm256_castsi256_ps(_mm256_slli_epi32(h, 28));
            let u = _mm256_blendv_ps($vx, $vy, m_ge8);
            let m_lt4 = _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(h, v_12), v_zero));
            let m_12_14 = _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(h, v_13), v_12));
            let v_hi = _mm256_blendv_ps($vz, $vx, m_12_14);
            let v = _mm256_blendv_ps(v_hi, $vy, m_lt4);
            let sign_a = _mm256_castsi256_ps(_mm256_slli_epi32(h, 31));
            let sign_b = _mm256_castsi256_ps(_mm256_and_si256(_mm256_slli_epi32(h, 30), v_sign));
            _mm256_add_ps(_mm256_xor_ps(u, sign_a), _mm256_xor_ps(v, sign_b))
        }};
    }

    let c000 = fast_dot_8!(_mm256_add_epi32(vh00, vhy0), vrx0, vry0, vrz0);
    let c100 = fast_dot_8!(_mm256_add_epi32(vh10, vhy0), vrx1, vry0, vrz0);
    let c010 = fast_dot_8!(_mm256_add_epi32(vh00, vhy1), vrx0, vry1, vrz0);
    let c110 = fast_dot_8!(_mm256_add_epi32(vh10, vhy1), vrx1, vry1, vrz0);
    let c001 = fast_dot_8!(_mm256_add_epi32(vh01, vhy0), vrx0, vry0, vrz1);
    let c101 = fast_dot_8!(_mm256_add_epi32(vh11, vhy0), vrx1, vry0, vrz1);
    let c011 = fast_dot_8!(_mm256_add_epi32(vh01, vhy1), vrx0, vry1, vrz1);
    let c111 = fast_dot_8!(_mm256_add_epi32(vh11, vhy1), vrx1, vry1, vrz1);

    let ax = _mm256_set1_ps(col.x_alpha);
    let az = _mm256_set1_ps(col.z_alpha);
    let t = unsafe { _mm256_loadu_ps(alpha_rys.as_ptr()) };
    let t3 = _mm256_mul_ps(_mm256_mul_ps(t, t), t);
    let poly = _mm256_fmadd_ps(
        t,
        _mm256_fmadd_ps(t, _mm256_set1_ps(6.0), _mm256_set1_ps(-15.0)),
        _mm256_set1_ps(10.0),
    );
    let ay = _mm256_mul_ps(t3, poly);

    let lx00 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c100, c000), c000);
    let lx10 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c110, c010), c010);
    let lx01 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c101, c001), c001);
    let lx11 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c111, c011), c011);

    let ly0 = _mm256_fmadd_ps(ay, _mm256_sub_ps(lx10, lx00), lx00);
    let ly1 = _mm256_fmadd_ps(ay, _mm256_sub_ps(lx11, lx01), lx01);

    let res = _mm256_fmadd_ps(az, _mm256_sub_ps(ly1, ly0), ly0);
    let cur = unsafe { _mm256_loadu_ps(out.as_ptr()) };
    let next = _mm256_add_ps(cur, _mm256_mul_ps(_mm256_set1_ps(amplitude), res));
    unsafe { _mm256_storeu_ps(out.as_mut_ptr(), next) };
}

#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
#[target_feature(enable = "avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_8corners_fast_soa_avx2(
    col: &PerlinColumn,
    floor_ys: &[i32; 8],
    rys: &[f32; 8],
    alpha_rys: &[f32; 8],
    amplitude: f32,
    out: &mut [f32],
) {
    if std::arch::is_x86_feature_detected!("fma") {
        unsafe { add_8corners_fast_soa_avx2_fma(col, floor_ys, rys, alpha_rys, amplitude, out) };
        return;
    }
    for k in 0..8 {
        let s = FastHashPerlin::sample_corners(
            col.x0 as u32,
            col.x1 as u32,
            floor_ys[k],
            col.floor_z,
            col.relative_x,
            rys[k],
            col.relative_z,
            col.x_alpha,
            fast_smoothstep_fma(alpha_rys[k]),
            col.z_alpha,
        );
        out[k] += amplitude * s;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_xz_8_fast_avx2_fma(
    p: &FastHashPerlin,
    frequency: f64,
    floor_y: i32,
    ry: f32,
    y_alpha: f32,
    amplitude: f32,
    xs: &[f64],
    zs: &[f64],
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let mut fxs = [0i32; 8];
    let mut fzs = [0i32; 8];
    let mut rxs = [0.0f32; 8];
    let mut rzs = [0.0f32; 8];
    for k in 0..8 {
        let xx = wrap(xs[k] * frequency) + p.offset_x;
        let zz = wrap(zs[k] * frequency) + p.offset_z;
        let fx = unsafe { floor_wrapped_avx2(xx) };
        let fz = unsafe { floor_wrapped_avx2(zz) };
        fxs[k] = fx;
        fzs[k] = fz;
        rxs[k] = (xx - fx as f64) as f32;
        rzs[k] = (zz - fz as f64) as f32;
    }

    let v_px = _mm256_set1_epi32(FAST_HASH_PX as i32);
    let v_pz = _mm256_set1_epi32(FAST_HASH_PZ as i32);
    let v_seed = _mm256_set1_epi32(p.seed as i32);
    let v_mix = _mm256_set1_epi32(FAST_HASH_MIX as i32);
    let v_zero = _mm256_setzero_si256();
    let v_12 = _mm256_set1_epi32(12);
    let v_13 = _mm256_set1_epi32(13);
    let v_sign = _mm256_set1_epi32(i32::MIN);

    let vfx = unsafe { _mm256_loadu_si256(fxs.as_ptr() as *const __m256i) };
    let vfz = unsafe { _mm256_loadu_si256(fzs.as_ptr() as *const __m256i) };
    let vhx0 = _mm256_add_epi32(v_seed, _mm256_mullo_epi32(vfx, v_px));
    let vhx1 = _mm256_add_epi32(vhx0, v_px);
    let vhz0 = _mm256_mullo_epi32(vfz, v_pz);
    let vhz1 = _mm256_add_epi32(vhz0, v_pz);

    let hy0 = (floor_y as u32).wrapping_mul(FAST_HASH_PY);
    let hy1 = hy0.wrapping_add(FAST_HASH_PY);
    let vhy0 = _mm256_set1_epi32(hy0 as i32);
    let vhy1 = _mm256_set1_epi32(hy1 as i32);

    let vh00 = _mm256_add_epi32(vhx0, vhz0);
    let vh10 = _mm256_add_epi32(vhx1, vhz0);
    let vh01 = _mm256_add_epi32(vhx0, vhz1);
    let vh11 = _mm256_add_epi32(vhx1, vhz1);

    let one = _mm256_set1_ps(1.0);
    let vrx0 = unsafe { _mm256_loadu_ps(rxs.as_ptr()) };
    let vrx1 = _mm256_sub_ps(vrx0, one);
    let vrz0 = unsafe { _mm256_loadu_ps(rzs.as_ptr()) };
    let vrz1 = _mm256_sub_ps(vrz0, one);
    let vry0 = _mm256_set1_ps(ry);
    let vry1 = _mm256_set1_ps(ry - 1.0);

    macro_rules! fast_dot_8 {
        ($h_in:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let mut h = _mm256_xor_si256($h_in, _mm256_srli_epi32($h_in, 15));
            h = _mm256_mullo_epi32(h, v_mix);
            h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 13));
            let m_ge8 = _mm256_castsi256_ps(_mm256_slli_epi32(h, 28));
            let u = _mm256_blendv_ps($vx, $vy, m_ge8);
            let m_lt4 = _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(h, v_12), v_zero));
            let m_12_14 = _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(h, v_13), v_12));
            let v_hi = _mm256_blendv_ps($vz, $vx, m_12_14);
            let v = _mm256_blendv_ps(v_hi, $vy, m_lt4);
            let sign_a = _mm256_castsi256_ps(_mm256_slli_epi32(h, 31));
            let sign_b = _mm256_castsi256_ps(_mm256_and_si256(_mm256_slli_epi32(h, 30), v_sign));
            _mm256_add_ps(_mm256_xor_ps(u, sign_a), _mm256_xor_ps(v, sign_b))
        }};
    }

    let c000 = fast_dot_8!(_mm256_add_epi32(vh00, vhy0), vrx0, vry0, vrz0);
    let c100 = fast_dot_8!(_mm256_add_epi32(vh10, vhy0), vrx1, vry0, vrz0);
    let c010 = fast_dot_8!(_mm256_add_epi32(vh00, vhy1), vrx0, vry1, vrz0);
    let c110 = fast_dot_8!(_mm256_add_epi32(vh10, vhy1), vrx1, vry1, vrz0);
    let c001 = fast_dot_8!(_mm256_add_epi32(vh01, vhy0), vrx0, vry0, vrz1);
    let c101 = fast_dot_8!(_mm256_add_epi32(vh11, vhy0), vrx1, vry0, vrz1);
    let c011 = fast_dot_8!(_mm256_add_epi32(vh01, vhy1), vrx0, vry1, vrz1);
    let c111 = fast_dot_8!(_mm256_add_epi32(vh11, vhy1), vrx1, vry1, vrz1);

    let c6 = _mm256_set1_ps(6.0);
    let c_neg15 = _mm256_set1_ps(-15.0);
    let c10 = _mm256_set1_ps(10.0);
    let ax = _mm256_mul_ps(
        _mm256_mul_ps(_mm256_mul_ps(vrx0, vrx0), vrx0),
        _mm256_fmadd_ps(vrx0, _mm256_fmadd_ps(vrx0, c6, c_neg15), c10),
    );
    let az = _mm256_mul_ps(
        _mm256_mul_ps(_mm256_mul_ps(vrz0, vrz0), vrz0),
        _mm256_fmadd_ps(vrz0, _mm256_fmadd_ps(vrz0, c6, c_neg15), c10),
    );
    let ay = _mm256_set1_ps(y_alpha);

    let lx00 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c100, c000), c000);
    let lx10 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c110, c010), c010);
    let lx01 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c101, c001), c001);
    let lx11 = _mm256_fmadd_ps(ax, _mm256_sub_ps(c111, c011), c011);

    let ly0 = _mm256_fmadd_ps(ay, _mm256_sub_ps(lx10, lx00), lx00);
    let ly1 = _mm256_fmadd_ps(ay, _mm256_sub_ps(lx11, lx01), lx01);

    let res = _mm256_fmadd_ps(az, _mm256_sub_ps(ly1, ly0), ly0);
    let cur = unsafe { _mm256_loadu_ps(out.as_ptr()) };
    let next = _mm256_add_ps(cur, _mm256_mul_ps(_mm256_set1_ps(amplitude), res));
    unsafe { _mm256_storeu_ps(out.as_mut_ptr(), next) };
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_xz_8_fast_avx2(
    p: &FastHashPerlin,
    frequency: f64,
    floor_y: i32,
    ry: f32,
    y_alpha: f32,
    amplitude: f32,
    xs: &[f64],
    zs: &[f64],
    out: &mut [f32],
) {
    if std::arch::is_x86_feature_detected!("fma") {
        unsafe { add_xz_8_fast_avx2_fma(p, frequency, floor_y, ry, y_alpha, amplitude, xs, zs, out) };
        return;
    }
    for k in 0..8 {
        let xx = wrap(xs[k] * frequency) + p.offset_x;
        let zz = wrap(zs[k] * frequency) + p.offset_z;
        let fx = unsafe { floor_wrapped_avx2(xx) };
        let fz = unsafe { floor_wrapped_avx2(zz) };
        let rx = (xx - fx as f64) as f32;
        let rz = (zz - fz as f64) as f32;
        let hx0 = p.seed.wrapping_add((fx as u32).wrapping_mul(FAST_HASH_PX));
        let hx1 = hx0.wrapping_add(FAST_HASH_PX);
        let s = FastHashPerlin::sample_corners(
            hx0,
            hx1,
            floor_y,
            fz,
            rx,
            ry,
            rz,
            fast_smoothstep_fma(rx),
            y_alpha,
            fast_smoothstep_fma(rz),
        );
        out[k] += amplitude * s;
    }
}

#[cfg(target_arch = "x86_64")]
impl FastHashPerlin {
    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn get_avx2_fma(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.offset_x;
        let y = wrap(y) + self.offset_y;
        let z = wrap(z) + self.offset_z;
        let floor_x = unsafe { floor_wrapped_avx2(x) };
        let floor_y = unsafe { floor_wrapped_avx2(y) };
        let floor_z = unsafe { floor_wrapped_avx2(z) };
        let rx = (x - floor_x as f64) as f32;
        let ry = (y - floor_y as f64) as f32;
        let rz = (z - floor_z as f64) as f32;
        let hx0 = self.seed.wrapping_add((floor_x as u32).wrapping_mul(FAST_HASH_PX));
        let hx1 = hx0.wrapping_add(FAST_HASH_PX);
        unsafe {
            sample_corners_fast_avx2_fma(
                hx0,
                hx1,
                floor_y,
                floor_z,
                rx,
                ry,
                rz,
                fast_smoothstep_x86_fma(rx),
                fast_smoothstep_x86_fma(ry),
                fast_smoothstep_x86_fma(rz),
            )
        }
    }

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn get_in_column_avx2_fma(&self, col: &PerlinColumn, y: f64) -> f32 {
        let y = wrap(y) + self.offset_y;
        let floor_y = unsafe { floor_wrapped_avx2(y) };
        let ry = (y - floor_y as f64) as f32;
        unsafe {
            sample_corners_fast_avx2_fma(
                col.x0 as u32,
                col.x1 as u32,
                floor_y,
                col.floor_z,
                col.relative_x,
                ry,
                col.relative_z,
                col.x_alpha,
                fast_smoothstep_x86_fma(ry),
                col.z_alpha,
            )
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_avx2(&self, x: f64, y: f64, z: f64) -> f32 {
        if std::arch::is_x86_feature_detected!("fma") {
            return unsafe { self.get_avx2_fma(x, y, z) };
        }
        self.get(x, y, z)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_in_column_avx2(&self, col: &PerlinColumn, y: f64) -> f32 {
        if std::arch::is_x86_feature_detected!("fma") {
            return unsafe { self.get_in_column_avx2_fma(col, y) };
        }
        self.get_in_column(col, y)
    }

    #[target_feature(enable = "avx2")]
    unsafe fn add_column_avx2(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let offset_y = self.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut rys = [0.0f32; 8];
            for k in 0..8 {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
            }
            unsafe {
                add_8corners_fast_soa_avx2_fma(col, &floor_ys, &rys, &rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx2(col, ys(i) * frequency) };
            i += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl FastHashSmearedPerlin {
    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn get_avx2_fma(&self, x: f64, y: f64, z: f64) -> f32 {
        let xx = wrap(x) + self.perlin.offset_x;
        let yy = wrap(y) + self.perlin.offset_y;
        let zz = wrap(z) + self.perlin.offset_z;
        let floor_x = unsafe { floor_wrapped_avx2(xx) };
        let floor_y = unsafe { floor_wrapped_avx2(yy) };
        let floor_z = unsafe { floor_wrapped_avx2(zz) };
        let rx = (xx - floor_x as f64) as f32;
        let relative_y = yy - floor_y as f64;
        let rz = (zz - floor_z as f64) as f32;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let hx0 = self.perlin.seed.wrapping_add((floor_x as u32).wrapping_mul(FAST_HASH_PX));
        let hx1 = hx0.wrapping_add(FAST_HASH_PX);
        unsafe {
            sample_corners_fast_avx2_fma(
                hx0,
                hx1,
                floor_y,
                floor_z,
                rx,
                fudged,
                rz,
                fast_smoothstep_x86_fma(rx),
                fast_smoothstep_x86_fma(relative_y as f32),
                fast_smoothstep_x86_fma(rz),
            )
        }
    }

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn get_in_column_avx2_fma(&self, col: &PerlinColumn, y: f64) -> f32 {
        let yy = wrap(y) + self.perlin.offset_y;
        let floor_y = unsafe { floor_wrapped_avx2(yy) };
        let relative_y = yy - floor_y as f64;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let y_alpha = unsafe { fast_smoothstep_x86_fma(relative_y as f32) };
        unsafe {
            sample_corners_fast_avx2_fma(
                col.x0 as u32,
                col.x1 as u32,
                floor_y,
                col.floor_z,
                col.relative_x,
                fudged,
                col.relative_z,
                col.x_alpha,
                y_alpha,
                col.z_alpha,
            )
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_avx2(&self, x: f64, y: f64, z: f64) -> f32 {
        if std::arch::is_x86_feature_detected!("fma") {
            return unsafe { self.get_avx2_fma(x, y, z) };
        }
        self.get(x, y, z)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn get_in_column_avx2(&self, col: &PerlinColumn, y: f64) -> f32 {
        if std::arch::is_x86_feature_detected!("fma") {
            return unsafe { self.get_in_column_avx2_fma(col, y) };
        }
        self.get_in_column(col, y)
    }

    #[target_feature(enable = "avx2")]
    unsafe fn add_column_avx2(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let offset_y = self.perlin.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut fudged_ys = [0.0f32; 8];
            let mut alpha_rys = [0.0f32; 8];
            for k in 0..8 {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
            }
            unsafe {
                add_8corners_fast_soa_avx2_fma(col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx2(col, ys(i) * frequency) };
            i += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// AVX-512 (x86_64) bit-exact Perlin/Smeared/NoiseStack/BlendedNoise kernels
// Strictly non-FMA (`mul` + `add`) for 100% IEEE-754 vanilla parity.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn sample_corners_avx512(
    perms2: &[u8; 512],
    x0: i32,
    x1: i32,
    y: i32,
    z: i32,
    rx: f32,
    ry: f32,
    rz: f32,
    x_alpha: f32,
    y_alpha: f32,
    z_alpha: f32,
) -> f32 {
    // EVEX-encoded 256-bit path benefits from 32 vector registers inside AVX-512 AOT regions.
    unsafe { sample_corners_avx2(perms2, x0, x1, y, z, rx, ry, rz, x_alpha, y_alpha, z_alpha) }
}

#[cfg(target_arch = "x86_64")]
impl PerlinNoise {
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    unsafe fn get_avx512(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.base.offset_x;
        let y = wrap(y) + self.base.offset_y;
        let z = wrap(z) + self.base.offset_z;
        let floor_x = unsafe { floor_wrapped_avx2(x) };
        let floor_y = unsafe { floor_wrapped_avx2(y) };
        let floor_z = unsafe { floor_wrapped_avx2(z) };
        let rx = (x - floor_x as f64) as f32;
        let ry = (y - floor_y as f64) as f32;
        let rz = (z - floor_z as f64) as f32;
        let x0 = self.base.permute(floor_x);
        let x1 = self.base.permute(floor_x + 1);
        let x_alpha = mth::smoothstep_f32(rx);
        let y_alpha = mth::smoothstep_f32(ry);
        let z_alpha = mth::smoothstep_f32(rz);
        unsafe {
            sample_corners_avx512(
                &self.base.perms2,
                x0,
                x1,
                floor_y,
                floor_z,
                rx,
                ry,
                rz,
                x_alpha,
                y_alpha,
                z_alpha,
            )
        }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    unsafe fn get_in_column_avx512(&self, col: &PerlinColumn, y: f64) -> f32 {
        let y = wrap(y) + self.base.offset_y;
        let floor_y = unsafe { floor_wrapped_avx2(y) };
        let ry = (y - floor_y as f64) as f32;
        let y_alpha = mth::smoothstep_f32(ry);
        unsafe {
            sample_corners_avx512(
                &self.base.perms2,
                col.x0,
                col.x1,
                floor_y,
                col.floor_z,
                col.relative_x,
                ry,
                col.relative_z,
                col.x_alpha,
                y_alpha,
                col.z_alpha,
            )
        }
    }

    /// 16-wide cross-sample SoA 512-bit column accumulator: processes 16 Y-samples
    /// simultaneously with zero horizontal shuffles and explicit non-FMA `mul` + `add`.
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    unsafe fn add_column_avx512(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let perms2 = &self.base.perms2;
        let offset_y = self.base.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 16 <= n {
            let mut floor_ys = [0i32; 16];
            let mut rys = [0.0f32; 16];
            for k in 0..16 {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
            }
            unsafe {
                add_8corners_soa_avx512(perms2, col, &floor_ys, &rys, &rys, amplitude, &mut out[i..i + 16]);
            }
            i += 16;
        }
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut rys = [0.0f32; 8];
            for k in 0..8 {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &rys, &rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        let rem = n - i;
        if rem >= 3 {
            let mut floor_ys = [0i32; 8];
            let mut rys = [0.0f32; 8];
            let mut tmp = [0.0f32; 8];
            for k in 0..rem {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
                tmp[k] = out[i + k];
            }
            for k in rem..8 {
                floor_ys[k] = floor_ys[rem - 1];
                rys[k] = rys[rem - 1];
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &rys, &rys, amplitude, &mut tmp);
            }
            out[i..n].copy_from_slice(&tmp[..rem]);
            return;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx512(col, ys(i) * frequency) };
            i += 1;
        }
    }
}

/// Evaluate 16 Y-samples in parallel (SoA 512-bit ZMM layout: one `__m512` per lattice corner,
/// zero horizontal shuffles) and accumulate `out[k] += amplitude * sample[k]`.
/// Strictly non-FMA (`_mm512_mul_ps` + `_mm512_add_ps`) for bit-exact vanilla parity.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_8corners_soa_avx512(
    perms2: &[u8; 512],
    col: &PerlinColumn,
    floor_ys: &[i32; 16],
    rys: &[f32; 16],
    alpha_rys: &[f32; 16],
    amplitude: f32,
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let x0 = col.x0;
    let x1 = col.x1;
    let z0 = (col.floor_z as usize) & 0xFF;
    let z1 = z0 + 1;

    let mut h000 = [0u8; 16];
    let mut h100 = [0u8; 16];
    let mut h010 = [0u8; 16];
    let mut h110 = [0u8; 16];
    let mut h001 = [0u8; 16];
    let mut h101 = [0u8; 16];
    let mut h011 = [0u8; 16];
    let mut h111 = [0u8; 16];
    for k in 0..16 {
        let fy = floor_ys[k];
        let ix0 = (x0.wrapping_add(fy) as usize) & 0xFF;
        let ix1 = (x1.wrapping_add(fy) as usize) & 0xFF;
        let xy00 = perms2[ix0] as usize;
        let xy01 = perms2[ix0 + 1] as usize;
        let xy10 = perms2[ix1] as usize;
        let xy11 = perms2[ix1 + 1] as usize;
        h000[k] = perms2[xy00 + z0];
        h010[k] = perms2[xy01 + z0];
        h001[k] = perms2[xy00 + z1];
        h011[k] = perms2[xy01 + z1];
        h100[k] = perms2[xy10 + z0];
        h110[k] = perms2[xy11 + z0];
        h101[k] = perms2[xy10 + z1];
        h111[k] = perms2[xy11 + z1];
    }

    let gx_tbl = _mm_setr_epi8(1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0);
    let gy_tbl = _mm_setr_epi8(1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1);
    let gz_tbl = _mm_setr_epi8(0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1);
    let mask_0f = _mm_set1_epi8(0x0F);

    let vrx0 = _mm512_set1_ps(col.relative_x);
    let vrx1 = _mm512_set1_ps(col.relative_x - 1.0);
    let vrz0 = _mm512_set1_ps(col.relative_z);
    let vrz1 = _mm512_set1_ps(col.relative_z - 1.0);
    let vry0 = unsafe { _mm512_loadu_ps(rys.as_ptr()) };
    let vry1 = _mm512_sub_ps(vry0, _mm512_set1_ps(1.0));

    macro_rules! grad_dot_16 {
        ($h_arr:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let raw = unsafe { _mm_loadu_si128($h_arr.as_ptr() as *const __m128i) };
            let h = _mm_and_si128(raw, mask_0f);
            let gx = _mm512_cvtepi32_ps(_mm512_cvtepi8_epi32(_mm_shuffle_epi8(gx_tbl, h)));
            let gy = _mm512_cvtepi32_ps(_mm512_cvtepi8_epi32(_mm_shuffle_epi8(gy_tbl, h)));
            let gz = _mm512_cvtepi32_ps(_mm512_cvtepi8_epi32(_mm_shuffle_epi8(gz_tbl, h)));
            _mm512_add_ps(
                _mm512_add_ps(_mm512_mul_ps(gx, $vx), _mm512_mul_ps(gy, $vy)),
                _mm512_mul_ps(gz, $vz),
            )
        }};
    }

    let c000 = grad_dot_16!(h000, vrx0, vry0, vrz0);
    let c100 = grad_dot_16!(h100, vrx1, vry0, vrz0);
    let c010 = grad_dot_16!(h010, vrx0, vry1, vrz0);
    let c110 = grad_dot_16!(h110, vrx1, vry1, vrz0);
    let c001 = grad_dot_16!(h001, vrx0, vry0, vrz1);
    let c101 = grad_dot_16!(h101, vrx1, vry0, vrz1);
    let c011 = grad_dot_16!(h011, vrx0, vry1, vrz1);
    let c111 = grad_dot_16!(h111, vrx1, vry1, vrz1);

    let ax = _mm512_set1_ps(col.x_alpha);
    let az = _mm512_set1_ps(col.z_alpha);
    let t = unsafe { _mm512_loadu_ps(alpha_rys.as_ptr()) };
    let t3 = _mm512_mul_ps(_mm512_mul_ps(t, t), t);
    let poly = _mm512_add_ps(
        _mm512_mul_ps(t, _mm512_sub_ps(_mm512_mul_ps(t, _mm512_set1_ps(6.0)), _mm512_set1_ps(15.0))),
        _mm512_set1_ps(10.0),
    );
    let ay = _mm512_mul_ps(t3, poly);

    let lx00 = _mm512_add_ps(c000, _mm512_mul_ps(ax, _mm512_sub_ps(c100, c000)));
    let lx10 = _mm512_add_ps(c010, _mm512_mul_ps(ax, _mm512_sub_ps(c110, c010)));
    let lx01 = _mm512_add_ps(c001, _mm512_mul_ps(ax, _mm512_sub_ps(c101, c001)));
    let lx11 = _mm512_add_ps(c011, _mm512_mul_ps(ax, _mm512_sub_ps(c111, c011)));

    let ly0 = _mm512_add_ps(lx00, _mm512_mul_ps(ay, _mm512_sub_ps(lx10, lx00)));
    let ly1 = _mm512_add_ps(lx01, _mm512_mul_ps(ay, _mm512_sub_ps(lx11, lx01)));

    let res = _mm512_add_ps(ly0, _mm512_mul_ps(az, _mm512_sub_ps(ly1, ly0)));
    let cur = unsafe { _mm512_loadu_ps(out.as_ptr()) };
    let next = _mm512_add_ps(cur, _mm512_mul_ps(_mm512_set1_ps(amplitude), res));
    unsafe { _mm512_storeu_ps(out.as_mut_ptr(), next) };
}

#[cfg(target_arch = "x86_64")]
impl SmearedPerlinNoise {
    /// 16-wide cross-sample SoA AVX-512 column accumulator for `SmearedPerlinNoise`.
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    unsafe fn add_column_avx512(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let perms2 = &self.perlin.base.perms2;
        let offset_y = self.perlin.base.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 16 <= n {
            let mut floor_ys = [0i32; 16];
            let mut fudged_ys = [0.0f32; 16];
            let mut alpha_rys = [0.0f32; 16];
            for k in 0..16 {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
            }
            unsafe {
                add_8corners_soa_avx512(perms2, col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut out[i..i + 16]);
            }
            i += 16;
        }
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut fudged_ys = [0.0f32; 8];
            let mut alpha_rys = [0.0f32; 8];
            for k in 0..8 {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        let rem = n - i;
        if rem >= 3 {
            let mut floor_ys = [0i32; 8];
            let mut fudged_ys = [0.0f32; 8];
            let mut alpha_rys = [0.0f32; 8];
            let mut tmp = [0.0f32; 8];
            for k in 0..rem {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
                tmp[k] = out[i + k];
            }
            for k in rem..8 {
                floor_ys[k] = floor_ys[rem - 1];
                fudged_ys[k] = fudged_ys[rem - 1];
                alpha_rys[k] = alpha_rys[rem - 1];
            }
            unsafe {
                add_8corners_soa_avx2(perms2, col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut tmp);
            }
            out[i..n].copy_from_slice(&tmp[..rem]);
            return;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx512(col, ys(i) * frequency) };
            i += 1;
        }
    }
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    unsafe fn get_avx512(&self, x: f64, y: f64, z: f64) -> f32 {
        let xx = wrap(x) + self.perlin.base.offset_x;
        let yy = wrap(y) + self.perlin.base.offset_y;
        let zz = wrap(z) + self.perlin.base.offset_z;
        let floor_x = unsafe { floor_wrapped_avx2(xx) };
        let floor_y = unsafe { floor_wrapped_avx2(yy) };
        let floor_z = unsafe { floor_wrapped_avx2(zz) };
        let rx = (xx - floor_x as f64) as f32;
        let relative_y = yy - floor_y as f64;
        let rz = (zz - floor_z as f64) as f32;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let x0 = self.perlin.base.permute(floor_x);
        let x1 = self.perlin.base.permute(floor_x + 1);
        let x_alpha = mth::smoothstep_f32(rx);
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        let z_alpha = mth::smoothstep_f32(rz);
        unsafe {
            sample_corners_avx512(
                &self.perlin.base.perms2,
                x0,
                x1,
                floor_y,
                floor_z,
                rx,
                fudged,
                rz,
                x_alpha,
                y_alpha,
                z_alpha,
            )
        }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    unsafe fn get_in_column_avx512(&self, col: &PerlinColumn, y: f64) -> f32 {
        let yy = wrap(y) + self.perlin.base.offset_y;
        let floor_y = unsafe { floor_wrapped_avx2(yy) };
        let relative_y = yy - floor_y as f64;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        unsafe {
            sample_corners_avx512(
                &self.perlin.base.perms2,
                col.x0,
                col.x1,
                floor_y,
                col.floor_z,
                col.relative_x,
                fudged,
                col.relative_z,
                col.x_alpha,
                y_alpha,
                col.z_alpha,
            )
        }
    }
}

/// Evaluate 16 `(xs[k], y_const, zs[k])` samples in parallel (SoA 512-bit AVX-512)
/// and accumulate `out[k] += amplitude * sample[k]`. Strictly non-FMA.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_xz_16_soa_avx512(
    base: &GradientNoise,
    frequency: f64,
    floor_y: i32,
    ry: f32,
    y_alpha: f32,
    amplitude: f32,
    xs: &[f64],
    zs: &[f64],
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let perms2 = &base.perms2;
    let offset_x = base.offset_x;
    let offset_z = base.offset_z;

    let mut rxs = [0.0f32; 16];
    let mut rzs = [0.0f32; 16];
    let mut h000 = [0u8; 16];
    let mut h100 = [0u8; 16];
    let mut h010 = [0u8; 16];
    let mut h110 = [0u8; 16];
    let mut h001 = [0u8; 16];
    let mut h101 = [0u8; 16];
    let mut h011 = [0u8; 16];
    let mut h111 = [0u8; 16];

    for k in 0..16 {
        let xx = wrap(xs[k] * frequency) + offset_x;
        let zz = wrap(zs[k] * frequency) + offset_z;
        let fx = unsafe { floor_wrapped_avx2(xx) };
        let fz = unsafe { floor_wrapped_avx2(zz) };
        rxs[k] = (xx - fx as f64) as f32;
        rzs[k] = (zz - fz as f64) as f32;
        let fx0 = (fx as usize) & 0xFF;
        let x0 = perms2[fx0] as i32;
        let x1 = perms2[fx0 + 1] as i32;
        let ix0 = (x0.wrapping_add(floor_y) as usize) & 0xFF;
        let ix1 = (x1.wrapping_add(floor_y) as usize) & 0xFF;
        let xy00 = perms2[ix0] as usize;
        let xy01 = perms2[ix0 + 1] as usize;
        let xy10 = perms2[ix1] as usize;
        let xy11 = perms2[ix1 + 1] as usize;
        let z0 = (fz as usize) & 0xFF;
        let z1 = z0 + 1;
        h000[k] = perms2[xy00 + z0];
        h010[k] = perms2[xy01 + z0];
        h001[k] = perms2[xy00 + z1];
        h011[k] = perms2[xy01 + z1];
        h100[k] = perms2[xy10 + z0];
        h110[k] = perms2[xy11 + z0];
        h101[k] = perms2[xy10 + z1];
        h111[k] = perms2[xy11 + z1];
    }

    let gx_tbl = _mm_setr_epi8(1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0);
    let gy_tbl = _mm_setr_epi8(1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1);
    let gz_tbl = _mm_setr_epi8(0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1);
    let mask_0f = _mm_set1_epi8(0x0F);

    let one = _mm512_set1_ps(1.0);
    let vrx0 = unsafe { _mm512_loadu_ps(rxs.as_ptr()) };
    let vrx1 = _mm512_sub_ps(vrx0, one);
    let vrz0 = unsafe { _mm512_loadu_ps(rzs.as_ptr()) };
    let vrz1 = _mm512_sub_ps(vrz0, one);
    let vry0 = _mm512_set1_ps(ry);
    let vry1 = _mm512_set1_ps(ry - 1.0);

    macro_rules! grad_dot_16 {
        ($h_arr:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let raw = unsafe { _mm_loadu_si128($h_arr.as_ptr() as *const __m128i) };
            let h = _mm_and_si128(raw, mask_0f);
            let gx = _mm512_cvtepi32_ps(_mm512_cvtepi8_epi32(_mm_shuffle_epi8(gx_tbl, h)));
            let gy = _mm512_cvtepi32_ps(_mm512_cvtepi8_epi32(_mm_shuffle_epi8(gy_tbl, h)));
            let gz = _mm512_cvtepi32_ps(_mm512_cvtepi8_epi32(_mm_shuffle_epi8(gz_tbl, h)));
            _mm512_add_ps(
                _mm512_add_ps(_mm512_mul_ps(gx, $vx), _mm512_mul_ps(gy, $vy)),
                _mm512_mul_ps(gz, $vz),
            )
        }};
    }

    let c000 = grad_dot_16!(h000, vrx0, vry0, vrz0);
    let c100 = grad_dot_16!(h100, vrx1, vry0, vrz0);
    let c010 = grad_dot_16!(h010, vrx0, vry1, vrz0);
    let c110 = grad_dot_16!(h110, vrx1, vry1, vrz0);
    let c001 = grad_dot_16!(h001, vrx0, vry0, vrz1);
    let c101 = grad_dot_16!(h101, vrx1, vry0, vrz1);
    let c011 = grad_dot_16!(h011, vrx0, vry1, vrz1);
    let c111 = grad_dot_16!(h111, vrx1, vry1, vrz1);

    let c6 = _mm512_set1_ps(6.0);
    let c15 = _mm512_set1_ps(15.0);
    let c10 = _mm512_set1_ps(10.0);
    let ax = _mm512_mul_ps(
        _mm512_mul_ps(_mm512_mul_ps(vrx0, vrx0), vrx0),
        _mm512_add_ps(_mm512_mul_ps(vrx0, _mm512_sub_ps(_mm512_mul_ps(vrx0, c6), c15)), c10),
    );
    let az = _mm512_mul_ps(
        _mm512_mul_ps(_mm512_mul_ps(vrz0, vrz0), vrz0),
        _mm512_add_ps(_mm512_mul_ps(vrz0, _mm512_sub_ps(_mm512_mul_ps(vrz0, c6), c15)), c10),
    );
    let ay = _mm512_set1_ps(y_alpha);

    let lx00 = _mm512_add_ps(c000, _mm512_mul_ps(ax, _mm512_sub_ps(c100, c000)));
    let lx10 = _mm512_add_ps(c010, _mm512_mul_ps(ax, _mm512_sub_ps(c110, c010)));
    let lx01 = _mm512_add_ps(c001, _mm512_mul_ps(ax, _mm512_sub_ps(c101, c001)));
    let lx11 = _mm512_add_ps(c011, _mm512_mul_ps(ax, _mm512_sub_ps(c111, c011)));

    let ly0 = _mm512_add_ps(lx00, _mm512_mul_ps(ay, _mm512_sub_ps(lx10, lx00)));
    let ly1 = _mm512_add_ps(lx01, _mm512_mul_ps(ay, _mm512_sub_ps(lx11, lx01)));

    let res = _mm512_add_ps(ly0, _mm512_mul_ps(az, _mm512_sub_ps(ly1, ly0)));
    let cur = unsafe { _mm512_loadu_ps(out.as_ptr()) };
    let next = _mm512_add_ps(cur, _mm512_mul_ps(_mm512_set1_ps(amplitude), res));
    unsafe { _mm512_storeu_ps(out.as_mut_ptr(), next) };
}

// ---------------------------------------------------------------------------
// AVX-512 pure-register 16-wide FastHashPerlin / FastHashSmearedPerlin kernels
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_16corners_fast_soa_avx512(
    col: &PerlinColumn,
    floor_ys: &[i32; 16],
    rys: &[f32; 16],
    alpha_rys: &[f32; 16],
    amplitude: f32,
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let hx0 = col.x0 as u32;
    let hx1 = col.x1 as u32;
    let hz0 = (col.floor_z as u32).wrapping_mul(FAST_HASH_PZ);
    let hz1 = hz0.wrapping_add(FAST_HASH_PZ);
    let vh00 = _mm512_set1_epi32(hx0.wrapping_add(hz0) as i32);
    let vh10 = _mm512_set1_epi32(hx1.wrapping_add(hz0) as i32);
    let vh01 = _mm512_set1_epi32(hx0.wrapping_add(hz1) as i32);
    let vh11 = _mm512_set1_epi32(hx1.wrapping_add(hz1) as i32);

    let v_py = _mm512_set1_epi32(FAST_HASH_PY as i32);
    let v_mix = _mm512_set1_epi32(FAST_HASH_MIX as i32);
    let v_8 = _mm512_set1_epi32(8);
    let v_12 = _mm512_set1_epi32(12);
    let v_13 = _mm512_set1_epi32(13);
    let v_sign = _mm512_set1_epi32(i32::MIN);

    let vfy = unsafe { _mm512_loadu_si512(floor_ys.as_ptr() as *const __m512i) };
    let vhy0 = _mm512_mullo_epi32(vfy, v_py);
    let vhy1 = _mm512_add_epi32(vhy0, v_py);

    let vrx0 = _mm512_set1_ps(col.relative_x);
    let vrx1 = _mm512_set1_ps(col.relative_x - 1.0);
    let vrz0 = _mm512_set1_ps(col.relative_z);
    let vrz1 = _mm512_set1_ps(col.relative_z - 1.0);
    let vry0 = unsafe { _mm512_loadu_ps(rys.as_ptr()) };
    let vry1 = _mm512_sub_ps(vry0, _mm512_set1_ps(1.0));

    macro_rules! fast_dot_16 {
        ($h_in:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let mut h = _mm512_xor_si512($h_in, _mm512_srli_epi32::<15>($h_in));
            h = _mm512_mullo_epi32(h, v_mix);
            h = _mm512_xor_si512(h, _mm512_srli_epi32::<13>(h));
            let k_ge8 = _mm512_test_epi32_mask(h, v_8);
            let u = _mm512_mask_blend_ps(k_ge8, $vx, $vy);
            let k_lt4 = _mm512_testn_epi32_mask(h, v_12);
            let k_12_14 = _mm512_cmpeq_epi32_mask(_mm512_and_si512(h, v_13), v_12);
            let v_hi = _mm512_mask_blend_ps(k_12_14, $vz, $vx);
            let v = _mm512_mask_blend_ps(k_lt4, v_hi, $vy);
            let sign_a = _mm512_slli_epi32::<31>(h);
            let sign_b = _mm512_and_si512(_mm512_slli_epi32::<30>(h), v_sign);
            let a = _mm512_castsi512_ps(_mm512_xor_si512(_mm512_castps_si512(u), sign_a));
            let b = _mm512_castsi512_ps(_mm512_xor_si512(_mm512_castps_si512(v), sign_b));
            _mm512_add_ps(a, b)
        }};
    }

    let c000 = fast_dot_16!(_mm512_add_epi32(vh00, vhy0), vrx0, vry0, vrz0);
    let c100 = fast_dot_16!(_mm512_add_epi32(vh10, vhy0), vrx1, vry0, vrz0);
    let c010 = fast_dot_16!(_mm512_add_epi32(vh00, vhy1), vrx0, vry1, vrz0);
    let c110 = fast_dot_16!(_mm512_add_epi32(vh10, vhy1), vrx1, vry1, vrz0);
    let c001 = fast_dot_16!(_mm512_add_epi32(vh01, vhy0), vrx0, vry0, vrz1);
    let c101 = fast_dot_16!(_mm512_add_epi32(vh11, vhy0), vrx1, vry0, vrz1);
    let c011 = fast_dot_16!(_mm512_add_epi32(vh01, vhy1), vrx0, vry1, vrz1);
    let c111 = fast_dot_16!(_mm512_add_epi32(vh11, vhy1), vrx1, vry1, vrz1);

    let ax = _mm512_set1_ps(col.x_alpha);
    let az = _mm512_set1_ps(col.z_alpha);
    let t = unsafe { _mm512_loadu_ps(alpha_rys.as_ptr()) };
    let t3 = _mm512_mul_ps(_mm512_mul_ps(t, t), t);
    let poly = _mm512_fmadd_ps(
        t,
        _mm512_fmadd_ps(t, _mm512_set1_ps(6.0), _mm512_set1_ps(-15.0)),
        _mm512_set1_ps(10.0),
    );
    let ay = _mm512_mul_ps(t3, poly);

    let lx00 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c100, c000), c000);
    let lx10 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c110, c010), c010);
    let lx01 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c101, c001), c001);
    let lx11 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c111, c011), c011);

    let ly0 = _mm512_fmadd_ps(ay, _mm512_sub_ps(lx10, lx00), lx00);
    let ly1 = _mm512_fmadd_ps(ay, _mm512_sub_ps(lx11, lx01), lx01);

    let res = _mm512_fmadd_ps(az, _mm512_sub_ps(ly1, ly0), ly0);
    let cur = unsafe { _mm512_loadu_ps(out.as_ptr()) };
    let next = _mm512_add_ps(cur, _mm512_mul_ps(_mm512_set1_ps(amplitude), res));
    unsafe { _mm512_storeu_ps(out.as_mut_ptr(), next) };
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn add_xz_16_fast_avx512(
    p: &FastHashPerlin,
    frequency: f64,
    floor_y: i32,
    ry: f32,
    y_alpha: f32,
    amplitude: f32,
    xs: &[f64],
    zs: &[f64],
    out: &mut [f32],
) {
    use std::arch::x86_64::*;

    let mut fxs = [0i32; 16];
    let mut fzs = [0i32; 16];
    let mut rxs = [0.0f32; 16];
    let mut rzs = [0.0f32; 16];
    for k in 0..16 {
        let xx = wrap(xs[k] * frequency) + p.offset_x;
        let zz = wrap(zs[k] * frequency) + p.offset_z;
        let fx = unsafe { floor_wrapped_avx2(xx) };
        let fz = unsafe { floor_wrapped_avx2(zz) };
        fxs[k] = fx;
        fzs[k] = fz;
        rxs[k] = (xx - fx as f64) as f32;
        rzs[k] = (zz - fz as f64) as f32;
    }

    let v_px = _mm512_set1_epi32(FAST_HASH_PX as i32);
    let v_pz = _mm512_set1_epi32(FAST_HASH_PZ as i32);
    let v_seed = _mm512_set1_epi32(p.seed as i32);
    let v_mix = _mm512_set1_epi32(FAST_HASH_MIX as i32);
    let v_8 = _mm512_set1_epi32(8);
    let v_12 = _mm512_set1_epi32(12);
    let v_13 = _mm512_set1_epi32(13);
    let v_sign = _mm512_set1_epi32(i32::MIN);

    let vfx = unsafe { _mm512_loadu_si512(fxs.as_ptr() as *const __m512i) };
    let vfz = unsafe { _mm512_loadu_si512(fzs.as_ptr() as *const __m512i) };
    let vhx0 = _mm512_add_epi32(v_seed, _mm512_mullo_epi32(vfx, v_px));
    let vhx1 = _mm512_add_epi32(vhx0, v_px);
    let vhz0 = _mm512_mullo_epi32(vfz, v_pz);
    let vhz1 = _mm512_add_epi32(vhz0, v_pz);

    let hy0 = (floor_y as u32).wrapping_mul(FAST_HASH_PY);
    let hy1 = hy0.wrapping_add(FAST_HASH_PY);
    let vhy0 = _mm512_set1_epi32(hy0 as i32);
    let vhy1 = _mm512_set1_epi32(hy1 as i32);

    let vh00 = _mm512_add_epi32(vhx0, vhz0);
    let vh10 = _mm512_add_epi32(vhx1, vhz0);
    let vh01 = _mm512_add_epi32(vhx0, vhz1);
    let vh11 = _mm512_add_epi32(vhx1, vhz1);

    let one = _mm512_set1_ps(1.0);
    let vrx0 = unsafe { _mm512_loadu_ps(rxs.as_ptr()) };
    let vrx1 = _mm512_sub_ps(vrx0, one);
    let vrz0 = unsafe { _mm512_loadu_ps(rzs.as_ptr()) };
    let vrz1 = _mm512_sub_ps(vrz0, one);
    let vry0 = _mm512_set1_ps(ry);
    let vry1 = _mm512_set1_ps(ry - 1.0);

    macro_rules! fast_dot_16 {
        ($h_in:expr, $vx:expr, $vy:expr, $vz:expr) => {{
            let mut h = _mm512_xor_si512($h_in, _mm512_srli_epi32::<15>($h_in));
            h = _mm512_mullo_epi32(h, v_mix);
            h = _mm512_xor_si512(h, _mm512_srli_epi32::<13>(h));
            let k_ge8 = _mm512_test_epi32_mask(h, v_8);
            let u = _mm512_mask_blend_ps(k_ge8, $vx, $vy);
            let k_lt4 = _mm512_testn_epi32_mask(h, v_12);
            let k_12_14 = _mm512_cmpeq_epi32_mask(_mm512_and_si512(h, v_13), v_12);
            let v_hi = _mm512_mask_blend_ps(k_12_14, $vz, $vx);
            let v = _mm512_mask_blend_ps(k_lt4, v_hi, $vy);
            let sign_a = _mm512_slli_epi32::<31>(h);
            let sign_b = _mm512_and_si512(_mm512_slli_epi32::<30>(h), v_sign);
            let a = _mm512_castsi512_ps(_mm512_xor_si512(_mm512_castps_si512(u), sign_a));
            let b = _mm512_castsi512_ps(_mm512_xor_si512(_mm512_castps_si512(v), sign_b));
            _mm512_add_ps(a, b)
        }};
    }

    let c000 = fast_dot_16!(_mm512_add_epi32(vh00, vhy0), vrx0, vry0, vrz0);
    let c100 = fast_dot_16!(_mm512_add_epi32(vh10, vhy0), vrx1, vry0, vrz0);
    let c010 = fast_dot_16!(_mm512_add_epi32(vh00, vhy1), vrx0, vry1, vrz0);
    let c110 = fast_dot_16!(_mm512_add_epi32(vh10, vhy1), vrx1, vry1, vrz0);
    let c001 = fast_dot_16!(_mm512_add_epi32(vh01, vhy0), vrx0, vry0, vrz1);
    let c101 = fast_dot_16!(_mm512_add_epi32(vh11, vhy0), vrx1, vry0, vrz1);
    let c011 = fast_dot_16!(_mm512_add_epi32(vh01, vhy1), vrx0, vry1, vrz1);
    let c111 = fast_dot_16!(_mm512_add_epi32(vh11, vhy1), vrx1, vry1, vrz1);

    let c6 = _mm512_set1_ps(6.0);
    let c_neg15 = _mm512_set1_ps(-15.0);
    let c10 = _mm512_set1_ps(10.0);
    let ax = _mm512_mul_ps(
        _mm512_mul_ps(_mm512_mul_ps(vrx0, vrx0), vrx0),
        _mm512_fmadd_ps(vrx0, _mm512_fmadd_ps(vrx0, c6, c_neg15), c10),
    );
    let az = _mm512_mul_ps(
        _mm512_mul_ps(_mm512_mul_ps(vrz0, vrz0), vrz0),
        _mm512_fmadd_ps(vrz0, _mm512_fmadd_ps(vrz0, c6, c_neg15), c10),
    );
    let ay = _mm512_set1_ps(y_alpha);

    let lx00 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c100, c000), c000);
    let lx10 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c110, c010), c010);
    let lx01 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c101, c001), c001);
    let lx11 = _mm512_fmadd_ps(ax, _mm512_sub_ps(c111, c011), c011);

    let ly0 = _mm512_fmadd_ps(ay, _mm512_sub_ps(lx10, lx00), lx00);
    let ly1 = _mm512_fmadd_ps(ay, _mm512_sub_ps(lx11, lx01), lx01);

    let res = _mm512_fmadd_ps(az, _mm512_sub_ps(ly1, ly0), ly0);
    let cur = unsafe { _mm512_loadu_ps(out.as_ptr()) };
    let next = _mm512_add_ps(cur, _mm512_mul_ps(_mm512_set1_ps(amplitude), res));
    unsafe { _mm512_storeu_ps(out.as_mut_ptr(), next) };
}

#[cfg(target_arch = "x86_64")]
impl FastHashPerlin {
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
    #[inline]
    unsafe fn get_avx512(&self, x: f64, y: f64, z: f64) -> f32 {
        unsafe { self.get_avx2_fma(x, y, z) }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
    #[inline]
    unsafe fn get_in_column_avx512(&self, col: &PerlinColumn, y: f64) -> f32 {
        unsafe { self.get_in_column_avx2_fma(col, y) }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
    #[inline]
    unsafe fn add_column_avx512(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let offset_y = self.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 16 <= n {
            let mut floor_ys = [0i32; 16];
            let mut rys = [0.0f32; 16];
            for k in 0..16 {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
            }
            unsafe {
                add_16corners_fast_soa_avx512(col, &floor_ys, &rys, &rys, amplitude, &mut out[i..i + 16]);
            }
            i += 16;
        }
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut rys = [0.0f32; 8];
            for k in 0..8 {
                let y = wrap(ys(i + k) * frequency) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(y) };
                floor_ys[k] = fy;
                rys[k] = (y - fy as f64) as f32;
            }
            unsafe {
                add_8corners_fast_soa_avx2_fma(col, &floor_ys, &rys, &rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx512(col, ys(i) * frequency) };
            i += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl FastHashSmearedPerlin {
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
    #[inline]
    unsafe fn get_avx512(&self, x: f64, y: f64, z: f64) -> f32 {
        unsafe { self.get_avx2_fma(x, y, z) }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
    #[inline]
    unsafe fn get_in_column_avx512(&self, col: &PerlinColumn, y: f64) -> f32 {
        unsafe { self.get_in_column_avx2_fma(col, y) }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2,fma")]
    #[inline]
    unsafe fn add_column_avx512(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        let offset_y = self.perlin.offset_y;
        let n = out.len();
        let mut i = 0usize;
        while i + 16 <= n {
            let mut floor_ys = [0i32; 16];
            let mut fudged_ys = [0.0f32; 16];
            let mut alpha_rys = [0.0f32; 16];
            for k in 0..16 {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
            }
            unsafe {
                add_16corners_fast_soa_avx512(col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut out[i..i + 16]);
            }
            i += 16;
        }
        while i + 8 <= n {
            let mut floor_ys = [0i32; 8];
            let mut fudged_ys = [0.0f32; 8];
            let mut alpha_rys = [0.0f32; 8];
            for k in 0..8 {
                let raw_y = ys(i + k) * frequency;
                let yy = wrap(raw_y) + offset_y;
                let fy = unsafe { floor_wrapped_avx2(yy) };
                let rel_y = yy - fy as f64;
                floor_ys[k] = fy;
                fudged_ys[k] = (rel_y - self.compute_fudge_y(raw_y, rel_y)) as f32;
                alpha_rys[k] = rel_y as f32;
            }
            unsafe {
                add_8corners_fast_soa_avx2_fma(col, &floor_ys, &fudged_ys, &alpha_rys, amplitude, &mut out[i..i + 8]);
            }
            i += 8;
        }
        while i < n {
            out[i] += amplitude * unsafe { self.get_in_column_avx512(col, ys(i) * frequency) };
            i += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl NoiseStack {
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    pub(crate) unsafe fn get_xz_batch_avx512(&self, xs: &[f64], y: f64, zs: &[f64], out: &mut [f32]) {
        out.fill(0.0);
        let n = out.len();
        for layer in &self.layers {
            let frequency = layer.frequency;
            let amp = layer.amplitude;
            let yf = y * frequency;
            match &layer.noise {
                Noise::Perlin(p) => {
                    let yy = wrap(yf) + p.base.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let ry = (yy - fy as f64) as f32;
                    let ay = mth::smoothstep_f32(ry);
                    let mut i = 0usize;
                    while i + 16 <= n {
                        unsafe {
                            add_xz_16_soa_avx512(
                                &p.base,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &xs[i..i + 16],
                                &zs[i..i + 16],
                                &mut out[i..i + 16],
                            );
                        }
                        i += 16;
                    }
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_soa_avx2(
                                &p.base,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    while i < n {
                        let xx = wrap(xs[i] * frequency) + p.base.offset_x;
                        let zz = wrap(zs[i] * frequency) + p.base.offset_z;
                        let fx = unsafe { floor_wrapped_avx2(xx) };
                        let fz = unsafe { floor_wrapped_avx2(zz) };
                        let rx = (xx - fx as f64) as f32;
                        let rz = (zz - fz as f64) as f32;
                        let x0 = p.base.permute(fx);
                        let x1 = p.base.permute(fx + 1);
                        let sample = unsafe {
                            sample_corners_avx512(
                                &p.base.perms2,
                                x0,
                                x1,
                                fy,
                                fz,
                                rx,
                                ry,
                                rz,
                                mth::smoothstep_f32(rx),
                                ay,
                                mth::smoothstep_f32(rz),
                            )
                        };
                        out[i] += amp * sample;
                        i += 1;
                    }
                }
                Noise::SmearedPerlin(p) => {
                    let yy = wrap(yf) + p.perlin.base.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let rel_y = yy - fy as f64;
                    let fudged = (rel_y - p.compute_fudge_y(yf, rel_y)) as f32;
                    let ay = mth::smoothstep_f32(rel_y as f32);
                    let mut i = 0usize;
                    while i + 16 <= n {
                        unsafe {
                            add_xz_16_soa_avx512(
                                &p.perlin.base,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &xs[i..i + 16],
                                &zs[i..i + 16],
                                &mut out[i..i + 16],
                            );
                        }
                        i += 16;
                    }
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_soa_avx2(
                                &p.perlin.base,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    while i < n {
                        out[i] += amp * unsafe { p.get_avx512(xs[i] * frequency, yf, zs[i] * frequency) };
                        i += 1;
                    }
                }
                Noise::Simplex(s) => {
                    for i in 0..n {
                        out[i] += amp * s.get_3d(xs[i] * frequency, yf, zs[i] * frequency);
                    }
                }
                Noise::FastHash(p) => {
                    let yy = wrap(yf) + p.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let ry = (yy - fy as f64) as f32;
                    let ay = fast_smoothstep_fma(ry);
                    let mut i = 0usize;
                    while i + 16 <= n {
                        unsafe {
                            add_xz_16_fast_avx512(
                                p,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &xs[i..i + 16],
                                &zs[i..i + 16],
                                &mut out[i..i + 16],
                            );
                        }
                        i += 16;
                    }
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_fast_avx2(
                                p,
                                frequency,
                                fy,
                                ry,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    while i < n {
                        out[i] += amp * unsafe { p.get_avx512(xs[i] * frequency, yf, zs[i] * frequency) };
                        i += 1;
                    }
                }
                Noise::FastHashSmeared(p) => {
                    let yy = wrap(yf) + p.perlin.offset_y;
                    let fy = unsafe { floor_wrapped_avx2(yy) };
                    let rel_y = yy - fy as f64;
                    let fudged = (rel_y - p.compute_fudge_y(yf, rel_y)) as f32;
                    let ay = fast_smoothstep_fma(rel_y as f32);
                    let mut i = 0usize;
                    while i + 16 <= n {
                        unsafe {
                            add_xz_16_fast_avx512(
                                &p.perlin,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &xs[i..i + 16],
                                &zs[i..i + 16],
                                &mut out[i..i + 16],
                            );
                        }
                        i += 16;
                    }
                    while i + 8 <= n {
                        unsafe {
                            add_xz_8_fast_avx2(
                                &p.perlin,
                                frequency,
                                fy,
                                fudged,
                                ay,
                                amp,
                                &xs[i..i + 8],
                                &zs[i..i + 8],
                                &mut out[i..i + 8],
                            );
                        }
                        i += 8;
                    }
                    while i < n {
                        out[i] += amp * unsafe { p.get_avx512(xs[i] * frequency, yf, zs[i] * frequency) };
                        i += 1;
                    }
                }
            }
        }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    pub(crate) unsafe fn get_avx512(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut value = 0.0f32;
        for layer in &self.layers {
            let frequency = layer.frequency;
            let xf = x * frequency;
            let yf = y * frequency;
            let zf = z * frequency;
            let sample = match &layer.noise {
                Noise::Perlin(p) => unsafe { p.get_avx512(xf, yf, zf) },
                Noise::SmearedPerlin(p) => unsafe { p.get_avx512(xf, yf, zf) },
                Noise::FastHash(p) => unsafe { p.get_avx512(xf, yf, zf) },
                Noise::FastHashSmeared(p) => unsafe { p.get_avx512(xf, yf, zf) },
                Noise::Simplex(s) => s.get_3d(xf, yf, zf),
            };
            value += layer.amplitude * sample;
        }
        value
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    pub(crate) unsafe fn get_column_avx512(
        &self,
        x: f64,
        z: f64,
        ys: impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        out.fill(0.0);
        for layer in &self.layers {
            let frequency = layer.frequency;
            let (xf, zf) = (x * frequency, z * frequency);
            match &layer.noise {
                Noise::Perlin(p) => {
                    let column = p.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx512(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::SmearedPerlin(p) => {
                    let column = p.perlin.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx512(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::FastHash(p) => {
                    let column = p.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx512(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::FastHashSmeared(p) => {
                    let column = p.perlin.column(xf, zf);
                    let amp = layer.amplitude;
                    unsafe {
                        p.add_column_avx512(&column, frequency, amp, &ys, out);
                    }
                }
                Noise::Simplex(s) => {
                    let amp = layer.amplitude;
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += amp * s.get_3d(xf, ys(i) * frequency, zf);
                    }
                }
            }
        }
    }

    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    pub(crate) unsafe fn get_in_column_avx512(&self, col: &NoiseStackColumn, y: f64) -> f32 {
        let mut value = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            let frequency = layer.frequency;
            let yf = y * frequency;
            let sample = if i < 16 {
                match &layer.noise {
                    Noise::Perlin(p) => unsafe { p.get_in_column_avx512(&col.cols[i], yf) },
                    Noise::SmearedPerlin(p) => unsafe { p.get_in_column_avx512(&col.cols[i], yf) },
                    Noise::FastHash(p) => unsafe { p.get_in_column_avx512(&col.cols[i], yf) },
                    Noise::FastHashSmeared(p) => unsafe { p.get_in_column_avx512(&col.cols[i], yf) },
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            } else {
                match &layer.noise {
                    Noise::Perlin(p) => unsafe { p.get_avx512(col.x * frequency, yf, col.z * frequency) },
                    Noise::SmearedPerlin(p) => unsafe { p.get_avx512(col.x * frequency, yf, col.z * frequency) },
                    Noise::FastHash(p) => unsafe { p.get_avx512(col.x * frequency, yf, col.z * frequency) },
                    Noise::FastHashSmeared(p) => unsafe { p.get_avx512(col.x * frequency, yf, col.z * frequency) },
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            };
            value += layer.amplitude * sample;
        }
        value
    }
}

#[cfg(target_arch = "x86_64")]
impl BlendedNoise {
    #[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
    #[inline]
    #[allow(dead_code)]
    pub(crate) unsafe fn compute_in_column_avx512(
        &self,
        fbm: &FbmSet,
        col: &mut BlendedNoiseColumn,
        y: i32,
    ) -> f32 {
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_y_scale = y_multiplier / self.y_factor;
        let main = unsafe { fbm.main_noise.get_in_column_avx512(&col.main, y as f64 * main_y_scale) };
        let choice = mth::clamp_f32(main + 0.5, 0.0, 1.0);
        if choice == 0.0 {
            let mc = col.min_limit.get_or_insert_with(|| {
                fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return unsafe { fbm.min_limit_noise.get_in_column_avx512(mc, y as f64 * y_multiplier) };
        }
        if choice == 1.0 {
            let mc = col.max_limit.get_or_insert_with(|| {
                fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return unsafe { fbm.max_limit_noise.get_in_column_avx512(mc, y as f64 * y_multiplier) };
        }
        let min_c = col.min_limit.get_or_insert_with(|| {
            fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let min_v = unsafe { fbm.min_limit_noise.get_in_column_avx512(min_c, y as f64 * y_multiplier) };
        let max_c = col.max_limit.get_or_insert_with(|| {
            fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let max_v = unsafe { fbm.max_limit_noise.get_in_column_avx512(max_c, y as f64 * y_multiplier) };
        mth::lerp_f32(choice, min_v, max_v)
    }
}

// ---------------------------------------------------------------------------
// ARM64 NEON (aarch64) bit-exact Perlin/Smeared/NoiseStack/BlendedNoise kernels
// Strictly non-FMA (`vmulq_f32` + `vaddq_f32`, never `vfmaq_f32`) for 100%
// IEEE-754 parity with x86_64 and vanilla Java.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn floor_wrapped_neon(v: f64) -> i32 {
    // Hardware `frintm` + `fcvtzs` on aarch64; exact for wrapped range [-16777216, 16777472].
    v.floor() as i32
}

#[cfg(target_arch = "aarch64")]
#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_corners_neon(
    perms2: &[u8; 512],
    x0: i32,
    x1: i32,
    y: i32,
    z: i32,
    rx: f32,
    ry: f32,
    rz: f32,
    x_alpha: f32,
    y_alpha: f32,
    z_alpha: f32,
) -> f32 {
    use std::arch::aarch64::*;

    const GX_TBL: [i8; 16] = [1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0];
    const GY_TBL: [i8; 16] = [1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1];
    const GZ_TBL: [i8; 16] = [0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1];

    let ix0 = (x0.wrapping_add(y) as usize) & 0xFF;
    let ix1 = (x1.wrapping_add(y) as usize) & 0xFF;
    let xy00 = perms2[ix0] as usize;
    let xy01 = perms2[ix0 + 1] as usize;
    let xy10 = perms2[ix1] as usize;
    let xy11 = perms2[ix1 + 1] as usize;
    let z0 = (z as usize) & 0xFF;
    let z1 = z0 + 1;
    let idx: [u8; 8] = [
        perms2[xy00 + z0] & 0x0F,
        perms2[xy01 + z0] & 0x0F,
        perms2[xy00 + z1] & 0x0F,
        perms2[xy01 + z1] & 0x0F,
        perms2[xy10 + z0] & 0x0F,
        perms2[xy11 + z0] & 0x0F,
        perms2[xy10 + z1] & 0x0F,
        perms2[xy11 + z1] & 0x0F,
    ];

    let rx1 = rx - 1.0;
    let ry1 = ry - 1.0;
    let rz1 = rz - 1.0;
    let vy_arr = [ry, ry1, ry, ry1];
    let vz_arr = [rz, rz, rz1, rz1];

    // SAFETY: NEON is mandatory on aarch64; all arrays match exact lane counts.
    unsafe {
        let gx_tbl = vld1q_s8(GX_TBL.as_ptr());
        let gy_tbl = vld1q_s8(GY_TBL.as_ptr());
        let gz_tbl = vld1q_s8(GZ_TBL.as_ptr());
        let h = vld1_u8(idx.as_ptr());

        let gx_w = vmovl_s8(vqtbl1_s8(gx_tbl, h));
        let gy_w = vmovl_s8(vqtbl1_s8(gy_tbl, h));
        let gz_w = vmovl_s8(vqtbl1_s8(gz_tbl, h));

        let gx_lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(gx_w)));
        let gx_hi = vcvtq_f32_s32(vmovl_high_s16(gx_w));
        let gy_lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(gy_w)));
        let gy_hi = vcvtq_f32_s32(vmovl_high_s16(gy_w));
        let gz_lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(gz_w)));
        let gz_hi = vcvtq_f32_s32(vmovl_high_s16(gz_w));

        let vx_lo = vdupq_n_f32(rx);
        let vx_hi = vdupq_n_f32(rx1);
        let vy = vld1q_f32(vy_arr.as_ptr());
        let vz = vld1q_f32(vz_arr.as_ptr());

        // Exact IEEE-754 order `(gx * vx + gy * vy) + gz * vz`, NO `vfmaq_f32`.
        let d_lo = vaddq_f32(
            vaddq_f32(vmulq_f32(gx_lo, vx_lo), vmulq_f32(gy_lo, vy)),
            vmulq_f32(gz_lo, vz),
        );
        let d_hi = vaddq_f32(
            vaddq_f32(vmulq_f32(gx_hi, vx_hi), vmulq_f32(gy_hi, vy)),
            vmulq_f32(gz_hi, vz),
        );

        let ax4 = vdupq_n_f32(x_alpha);
        let lx = vaddq_f32(d_lo, vmulq_f32(ax4, vsubq_f32(d_hi, d_lo)));

        let y_lo = vuzp1q_f32(lx, lx);
        let y_hi = vuzp2q_f32(lx, lx);
        let ay4 = vdupq_n_f32(y_alpha);
        let ly = vaddq_f32(y_lo, vmulq_f32(ay4, vsubq_f32(y_hi, y_lo)));

        let ly0 = vgetq_lane_f32::<0>(ly);
        let ly1 = vgetq_lane_f32::<1>(ly);
        ly0 + z_alpha * (ly1 - ly0)
    }
}

#[cfg(target_arch = "aarch64")]
impl PerlinNoise {
    #[inline]
    fn get_neon(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.base.offset_x;
        let y = wrap(y) + self.base.offset_y;
        let z = wrap(z) + self.base.offset_z;
        let floor_x = floor_wrapped_neon(x);
        let floor_y = floor_wrapped_neon(y);
        let floor_z = floor_wrapped_neon(z);
        let rx = (x - floor_x as f64) as f32;
        let ry = (y - floor_y as f64) as f32;
        let rz = (z - floor_z as f64) as f32;
        let x0 = self.base.permute(floor_x);
        let x1 = self.base.permute(floor_x + 1);
        let x_alpha = mth::smoothstep_f32(rx);
        let y_alpha = mth::smoothstep_f32(ry);
        let z_alpha = mth::smoothstep_f32(rz);
        sample_corners_neon(
            &self.base.perms2,
            x0,
            x1,
            floor_y,
            floor_z,
            rx,
            ry,
            rz,
            x_alpha,
            y_alpha,
            z_alpha,
        )
    }

    #[inline]
    fn get_in_column_neon(&self, col: &PerlinColumn, y: f64) -> f32 {
        let y = wrap(y) + self.base.offset_y;
        let floor_y = floor_wrapped_neon(y);
        let ry = (y - floor_y as f64) as f32;
        let y_alpha = mth::smoothstep_f32(ry);
        sample_corners_neon(
            &self.base.perms2,
            col.x0,
            col.x1,
            floor_y,
            col.floor_z,
            col.relative_x,
            ry,
            col.relative_z,
            col.x_alpha,
            y_alpha,
            col.z_alpha,
        )
    }

    #[inline]
    fn add_column_neon(
        &self,
        col: &PerlinColumn,
        frequency: f64,
        amplitude: f32,
        ys: &impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        use std::arch::aarch64::*;

        const GX_TBL: [i8; 16] = [1, -1, 1, -1, 1, -1, 1, -1, 0, 0, 0, 0, 1, 0, -1, 0];
        const GY_TBL: [i8; 16] = [1, 1, -1, -1, 0, 0, 0, 0, 1, -1, 1, -1, 1, -1, 1, -1];
        const GZ_TBL: [i8; 16] = [0, 0, 0, 0, 1, 1, -1, -1, 1, 1, -1, -1, 0, 1, 0, -1];

        let perms2 = &self.base.perms2;
        let offset_y = self.base.offset_y;
        let x0 = col.x0;
        let x1 = col.x1;
        let z0 = (col.floor_z as usize) & 0xFF;
        let z1 = z0 + 1;
        let rx = col.relative_x;
        let rz = col.relative_z;
        let rx1 = rx - 1.0;
        let rz1 = rz - 1.0;
        let vz_arr = [rz, rz, rz1, rz1];
        let z_alpha = col.z_alpha;

        // SAFETY: NEON is mandatory on aarch64.
        unsafe {
            let gx_tbl = vld1q_s8(GX_TBL.as_ptr());
            let gy_tbl = vld1q_s8(GY_TBL.as_ptr());
            let gz_tbl = vld1q_s8(GZ_TBL.as_ptr());
            let vx_lo = vdupq_n_f32(rx);
            let vx_hi = vdupq_n_f32(rx1);
            let vz = vld1q_f32(vz_arr.as_ptr());
            let ax4 = vdupq_n_f32(col.x_alpha);

            for (i, dst) in out.iter_mut().enumerate() {
                let y = wrap(ys(i) * frequency) + offset_y;
                let floor_y = floor_wrapped_neon(y);
                let ry = (y - floor_y as f64) as f32;
                let ry1 = ry - 1.0;
                let y_alpha = mth::smoothstep_f32(ry);
                let vy_arr = [ry, ry1, ry, ry1];

                let ix0 = (x0.wrapping_add(floor_y) as usize) & 0xFF;
                let ix1 = (x1.wrapping_add(floor_y) as usize) & 0xFF;
                let xy00 = perms2[ix0] as usize;
                let xy01 = perms2[ix0 + 1] as usize;
                let xy10 = perms2[ix1] as usize;
                let xy11 = perms2[ix1 + 1] as usize;
                let idx: [u8; 8] = [
                    perms2[xy00 + z0] & 0x0F,
                    perms2[xy01 + z0] & 0x0F,
                    perms2[xy00 + z1] & 0x0F,
                    perms2[xy01 + z1] & 0x0F,
                    perms2[xy10 + z0] & 0x0F,
                    perms2[xy11 + z0] & 0x0F,
                    perms2[xy10 + z1] & 0x0F,
                    perms2[xy11 + z1] & 0x0F,
                ];
                let h = vld1_u8(idx.as_ptr());
                let gx_w = vmovl_s8(vqtbl1_s8(gx_tbl, h));
                let gy_w = vmovl_s8(vqtbl1_s8(gy_tbl, h));
                let gz_w = vmovl_s8(vqtbl1_s8(gz_tbl, h));

                let gx_lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(gx_w)));
                let gx_hi = vcvtq_f32_s32(vmovl_high_s16(gx_w));
                let gy_lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(gy_w)));
                let gy_hi = vcvtq_f32_s32(vmovl_high_s16(gy_w));
                let gz_lo = vcvtq_f32_s32(vmovl_s16(vget_low_s16(gz_w)));
                let gz_hi = vcvtq_f32_s32(vmovl_high_s16(gz_w));

                let vy = vld1q_f32(vy_arr.as_ptr());
                let d_lo = vaddq_f32(
                    vaddq_f32(vmulq_f32(gx_lo, vx_lo), vmulq_f32(gy_lo, vy)),
                    vmulq_f32(gz_lo, vz),
                );
                let d_hi = vaddq_f32(
                    vaddq_f32(vmulq_f32(gx_hi, vx_hi), vmulq_f32(gy_hi, vy)),
                    vmulq_f32(gz_hi, vz),
                );
                let lx = vaddq_f32(d_lo, vmulq_f32(ax4, vsubq_f32(d_hi, d_lo)));
                let y_lo = vuzp1q_f32(lx, lx);
                let y_hi = vuzp2q_f32(lx, lx);
                let ay4 = vdupq_n_f32(y_alpha);
                let ly = vaddq_f32(y_lo, vmulq_f32(ay4, vsubq_f32(y_hi, y_lo)));
                let ly0 = vgetq_lane_f32::<0>(ly);
                let ly1 = vgetq_lane_f32::<1>(ly);
                *dst += amplitude * (ly0 + z_alpha * (ly1 - ly0));
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl SmearedPerlinNoise {
    #[inline]
    fn get_neon(&self, x: f64, y: f64, z: f64) -> f32 {
        let xx = wrap(x) + self.perlin.base.offset_x;
        let yy = wrap(y) + self.perlin.base.offset_y;
        let zz = wrap(z) + self.perlin.base.offset_z;
        let floor_x = floor_wrapped_neon(xx);
        let floor_y = floor_wrapped_neon(yy);
        let floor_z = floor_wrapped_neon(zz);
        let rx = (xx - floor_x as f64) as f32;
        let relative_y = yy - floor_y as f64;
        let rz = (zz - floor_z as f64) as f32;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let x0 = self.perlin.base.permute(floor_x);
        let x1 = self.perlin.base.permute(floor_x + 1);
        let x_alpha = mth::smoothstep_f32(rx);
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        let z_alpha = mth::smoothstep_f32(rz);
        sample_corners_neon(
            &self.perlin.base.perms2,
            x0,
            x1,
            floor_y,
            floor_z,
            rx,
            fudged,
            rz,
            x_alpha,
            y_alpha,
            z_alpha,
        )
    }

    #[inline]
    fn get_in_column_neon(&self, col: &PerlinColumn, y: f64) -> f32 {
        let yy = wrap(y) + self.perlin.base.offset_y;
        let floor_y = floor_wrapped_neon(yy);
        let relative_y = yy - floor_y as f64;
        let fudged = (relative_y - self.compute_fudge_y(y, relative_y)) as f32;
        let y_alpha = mth::smoothstep_f32(relative_y as f32);
        sample_corners_neon(
            &self.perlin.base.perms2,
            col.x0,
            col.x1,
            floor_y,
            col.floor_z,
            col.relative_x,
            fudged,
            col.relative_z,
            col.x_alpha,
            y_alpha,
            col.z_alpha,
        )
    }
}

#[cfg(target_arch = "aarch64")]
impl NoiseStack {
    #[inline]
    pub(crate) fn get_neon(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut value = 0.0f32;
        for layer in &self.layers {
            let frequency = layer.frequency;
            let xf = x * frequency;
            let yf = y * frequency;
            let zf = z * frequency;
            let sample = match &layer.noise {
                Noise::Perlin(p) => p.get_neon(xf, yf, zf),
                Noise::SmearedPerlin(p) => p.get_neon(xf, yf, zf),
                Noise::FastHash(p) => p.get(xf, yf, zf),
                Noise::FastHashSmeared(p) => p.get(xf, yf, zf),
                Noise::Simplex(s) => s.get_3d(xf, yf, zf),
            };
            value += layer.amplitude * sample;
        }
        value
    }

    #[inline]
    pub(crate) fn get_column_neon(
        &self,
        x: f64,
        z: f64,
        ys: impl Fn(usize) -> f64,
        out: &mut [f32],
    ) {
        out.fill(0.0);
        for layer in &self.layers {
            let frequency = layer.frequency;
            let (xf, zf) = (x * frequency, z * frequency);
            match &layer.noise {
                Noise::Perlin(p) => {
                    let column = p.column(xf, zf);
                    p.add_column_neon(&column, frequency, layer.amplitude, &ys, out);
                }
                Noise::SmearedPerlin(p) => {
                    let column = p.perlin.column(xf, zf);
                    let amp = layer.amplitude;
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += amp * p.get_in_column_neon(&column, ys(i) * frequency);
                    }
                }
                Noise::FastHash(p) => {
                    let column = p.column(xf, zf);
                    let amp = layer.amplitude;
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += amp * p.get_in_column(&column, ys(i) * frequency);
                    }
                }
                Noise::FastHashSmeared(p) => {
                    let column = p.perlin.column(xf, zf);
                    let amp = layer.amplitude;
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += amp * p.get_in_column(&column, ys(i) * frequency);
                    }
                }
                Noise::Simplex(s) => {
                    let amp = layer.amplitude;
                    for (i, value) in out.iter_mut().enumerate() {
                        *value += amp * s.get_3d(xf, ys(i) * frequency, zf);
                    }
                }
            }
        }
    }

    #[inline]
    pub(crate) fn get_in_column_neon(&self, col: &NoiseStackColumn, y: f64) -> f32 {
        let mut value = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            let frequency = layer.frequency;
            let yf = y * frequency;
            let sample = if i < 16 {
                match &layer.noise {
                    Noise::Perlin(p) => p.get_in_column_neon(&col.cols[i], yf),
                    Noise::SmearedPerlin(p) => p.get_in_column_neon(&col.cols[i], yf),
                    Noise::FastHash(p) => p.get_in_column(&col.cols[i], yf),
                    Noise::FastHashSmeared(p) => p.get_in_column(&col.cols[i], yf),
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            } else {
                match &layer.noise {
                    Noise::Perlin(p) => p.get_neon(col.x * frequency, yf, col.z * frequency),
                    Noise::SmearedPerlin(p) => p.get_neon(col.x * frequency, yf, col.z * frequency),
                    Noise::FastHash(p) => p.get(col.x * frequency, yf, col.z * frequency),
                    Noise::FastHashSmeared(p) => p.get(col.x * frequency, yf, col.z * frequency),
                    Noise::Simplex(s) => s.get_3d(col.x * frequency, yf, col.z * frequency),
                }
            };
            value += layer.amplitude * sample;
        }
        value
    }
}

#[cfg(target_arch = "aarch64")]
impl BlendedNoise {
    #[inline]
    pub(crate) fn compute_in_column_neon(
        &self,
        fbm: &FbmSet,
        col: &mut BlendedNoiseColumn,
        y: i32,
    ) -> f32 {
        let xz_multiplier = self.xz_multiplier();
        let y_multiplier = self.y_multiplier();
        let main_y_scale = y_multiplier / self.y_factor;
        let main = fbm.main_noise.get_in_column_neon(&col.main, y as f64 * main_y_scale);
        let choice = mth::clamp_f32(main + 0.5, 0.0, 1.0);
        if choice == 0.0 {
            let mc = col.min_limit.get_or_insert_with(|| {
                fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return fbm.min_limit_noise.get_in_column_neon(mc, y as f64 * y_multiplier);
        }
        if choice == 1.0 {
            let mc = col.max_limit.get_or_insert_with(|| {
                fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
            });
            return fbm.max_limit_noise.get_in_column_neon(mc, y as f64 * y_multiplier);
        }
        let min_c = col.min_limit.get_or_insert_with(|| {
            fbm.min_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let min_v = fbm.min_limit_noise.get_in_column_neon(min_c, y as f64 * y_multiplier);
        let max_c = col.max_limit.get_or_insert_with(|| {
            fbm.max_limit_noise.column(col.x as f64 * xz_multiplier, col.z as f64 * xz_multiplier)
        });
        let max_v = fbm.max_limit_noise.get_in_column_neon(max_c, y as f64 * y_multiplier);
        mth::lerp_f32(choice, min_v, max_v)
    }
}

#[cfg(test)]
mod simd_parity_tests {
    use super::*;
    use mc_random::RandomSource;

    #[test]
    fn synth263_simd_column_matches_scalar() {
        let mut rng = RandomSource::xoroshiro(332303982);
        let noise = PerlinNoise::new(&mut rng);
        let freq = 0.25f64;
        let amp = 0.5f32;
        for &(x, z) in &[(0.0, 0.0), (123.456, -987.654), (16_777_215.25, -33_554_430.75)] {
            let col = noise.column(x, z);
            for yi in -8..=16 {
                let y = yi as f64 * 1.375;
                let scalar = noise.get_in_column(&col, y);
                #[cfg(target_arch = "x86_64")]
                {
                    if std::arch::is_x86_feature_detected!("avx2") {
                        let v = unsafe { noise.get_in_column_avx2(&col, y) };
                        assert_eq!(v.to_bits(), scalar.to_bits(), "avx2 mismatch at ({x},{y},{z})");
                    }
                    if crate::has_fast_avx512() {
                        let v = unsafe { noise.get_in_column_avx512(&col, y) };
                        assert_eq!(v.to_bits(), scalar.to_bits(), "avx512 mismatch at ({x},{y},{z})");
                    }
                }
                #[cfg(target_arch = "aarch64")]
                {
                    let v = noise.get_in_column_neon(&col, y);
                    assert_eq!(v.to_bits(), scalar.to_bits(), "neon mismatch at ({x},{y},{z})");
                }
            }
            let ys: Vec<f64> = (-4..20).map(|i| i as f64 * 0.875).collect();
            let mut out_scalar = vec![0.25f32; ys.len()];
            for i in 0..ys.len() {
                out_scalar[i] += noise.get_in_column(&col, ys[i] * freq) * amp;
            }
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut out_avx2 = vec![0.25f32; ys.len()];
                    unsafe { noise.add_column_avx2(&col, freq, amp, &|i| ys[i], &mut out_avx2) };
                    assert_eq!(
                        out_avx2.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "add_column_avx2 mismatch"
                    );
                }
                if crate::has_fast_avx512() {
                    let mut out_512 = vec![0.25f32; ys.len()];
                    unsafe { noise.add_column_avx512(&col, freq, amp, &|i| ys[i], &mut out_512) };
                    assert_eq!(
                        out_512.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "add_column_avx512 mismatch"
                    );
                }
            }
            #[cfg(target_arch = "aarch64")]
            {
                let mut out_neon = vec![0.25f32; ys.len()];
                noise.add_column_neon(&col, freq, amp, &|i| ys[i], &mut out_neon);
                assert_eq!(
                    out_neon.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "add_column_neon mismatch"
                );
            }
        }
    }

    #[test]
    fn smeared_perlin_and_blended_column_simd_bit_exact() {
        let mut rng = RandomSource::xoroshiro(332303982);
        let smeared = SmearedPerlinNoise::new(&mut rng, 0.5);
        let freq = 0.125f64;
        let amp = 0.75f32;
        for &(x, z) in &[(0.0, 0.0), (123.456, -987.654), (16_777_215.25, -33_554_430.75)] {
            let col = smeared.perlin.column(x, z);
            let ys: Vec<f64> = (-8..41).map(|i| i as f64 * 8.0 + 0.375).collect();
            let mut out_scalar = vec![0.125f32; ys.len()];
            for i in 0..ys.len() {
                out_scalar[i] += amp * smeared.get_in_column(&col, ys[i] * freq);
            }
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut out_avx2 = vec![0.125f32; ys.len()];
                    unsafe { smeared.add_column_avx2(&col, freq, amp, &|i| ys[i], &mut out_avx2) };
                    assert_eq!(
                        out_avx2.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "smeared add_column_avx2 mismatch"
                    );
                }
                if crate::has_fast_avx512() {
                    let mut out_512 = vec![0.125f32; ys.len()];
                    unsafe { smeared.add_column_avx512(&col, freq, amp, &|i| ys[i], &mut out_512) };
                    assert_eq!(
                        out_512.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "smeared add_column_avx512 mismatch"
                    );
                }
            }
        }
        let blended = BlendedNoise::new(0.25, 0.125, 80.0, 160.0, 8.0);
        let fbm = blended.create_fbm_set(&mut RandomSource::xoroshiro(20260930));
        let mut out = vec![0.0f32; 49];
        for &(x, z) in &[(0, 0), (-64, 128), (512, -304)] {
            blended.compute_column(&fbm, x, z, |i| -64 + i as i32 * 8, &mut out);
            for (i, &v) in out.iter().enumerate() {
                let expected = blended.compute(&fbm, x, -64 + i as i32 * 8, z);
                assert_eq!(v.to_bits(), expected.to_bits(), "blended compute_column mismatch at ({x},{i},{z})");
            }
        }
    }

    #[test]
    fn noise_stack_xz_batch_matches_scalar_bits() {
        let stack = NormalNoise::new(NormalNoise::parity_parameters(-5, &[1.0, 0.5, 0.25, 1.0]))
            .create(&mut RandomSource::xoroshiro(20260930));
        for len in [1usize, 7, 16, 25, 49, 256] {
            let xs: Vec<f64> = (0..len).map(|i| (i as f64 - 11.0) * 3.125 + 17.5).collect();
            let zs: Vec<f64> = (0..len).map(|i| (i as f64 * 1.75) - 42.25).collect();
            for &y in &[0.0f64, 12.75, -63.5] {
                let mut got = vec![0.0f32; len];
                stack.get_xz_batch(&xs, y, &zs, &mut got);
                for i in 0..len {
                    let expected = stack.get(xs[i], y, zs[i]);
                    assert_eq!(
                        got[i].to_bits(),
                        expected.to_bits(),
                        "xz_batch mismatch len={len} y={y} i={i}"
                    );
                }
            }
        }
    }

    #[test]
    fn fast_hash_perlin_simd_and_statistical_parity() {
        // 1. Verify fast_grad_dot matches GRADIENT_F32 for every h in 0..16.
        for h in 0..16u32 {
            let g = GRADIENT_F32[h as usize];
            for &(x, y, z) in &[(0.25f32, -0.75, 0.5), (-0.125, 0.625, -0.875), (0.0, 0.0, 0.0)] {
                let expected = g[0] * x + g[1] * y + g[2] * z;
                let got = fast_grad_dot(h, x, y, z);
                assert!((got - expected).abs() < 1e-6, "h={h} expected={expected} got={got}");
            }
        }

        // 2. Verify bit-exact parity across scalar, AVX2, and AVX-512 for FastHashPerlin & FastHashSmearedPerlin.
        let mut rng = RandomSource::xoroshiro(20260930);
        let fast = FastHashPerlin::new(&mut rng);
        let smeared = FastHashSmearedPerlin::new(&mut rng, 0.5);
        let freq = 0.25f64;
        let amp = 0.625f32;
        for &(x, z) in &[(0.0, 0.0), (123.456, -987.654), (16_777_215.25, -33_554_430.75)] {
            let col = fast.column(x, z);
            let ys: Vec<f64> = (-8..41).map(|i| i as f64 * 0.875 + 0.125).collect();
            let mut out_scalar = vec![0.125f32; ys.len()];
            for i in 0..ys.len() {
                let s = fast.get_in_column(&col, ys[i] * freq);
                assert_eq!(s.to_bits(), fast.get(x, ys[i] * freq, z).to_bits());
                out_scalar[i] += amp * s;
            }
            let scol = smeared.perlin.column(x, z);
            let mut sout_scalar = vec![-0.25f32; ys.len()];
            for i in 0..ys.len() {
                let s = smeared.get_in_column(&scol, ys[i] * freq);
                assert_eq!(s.to_bits(), smeared.get(x, ys[i] * freq, z).to_bits());
                sout_scalar[i] += amp * s;
            }
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut out_avx2 = vec![0.125f32; ys.len()];
                    unsafe { fast.add_column_avx2(&col, freq, amp, &|i| ys[i], &mut out_avx2) };
                    assert_eq!(
                        out_avx2.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "fast add_column_avx2 mismatch"
                    );
                    let mut sout_avx2 = vec![-0.25f32; ys.len()];
                    unsafe { smeared.add_column_avx2(&scol, freq, amp, &|i| ys[i], &mut sout_avx2) };
                    assert_eq!(
                        sout_avx2.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        sout_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "fast smeared add_column_avx2 mismatch"
                    );
                }
                if crate::has_fast_avx512() {
                    let mut out_512 = vec![0.125f32; ys.len()];
                    unsafe { fast.add_column_avx512(&col, freq, amp, &|i| ys[i], &mut out_512) };
                    assert_eq!(
                        out_512.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        out_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "fast add_column_avx512 mismatch"
                    );
                    let mut sout_512 = vec![-0.25f32; ys.len()];
                    unsafe { smeared.add_column_avx512(&scol, freq, amp, &|i| ys[i], &mut sout_512) };
                    assert_eq!(
                        sout_512.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        sout_scalar.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "fast smeared add_column_avx512 mismatch"
                    );
                }
            }
        }

        // 3. Verify NormalNoise::create_turbo xz_batch bit-exactness, tight_perlin_abs_bound, and variance parity.
        let params = NormalNoise::parity_parameters(-7, &[1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 1.0]);
        let normal = NormalNoise::new(params);
        let vanilla_stack = normal.create(&mut RandomSource::xoroshiro(20260930));
        let turbo_stack = normal.create_turbo(&mut RandomSource::xoroshiro(20260930));
        let bound = turbo_stack.tight_perlin_abs_bound().expect("turbo stack must have tight bound");

        let xs: Vec<f64> = (0..37).map(|i| (i as f64 - 18.0) * 19.375).collect();
        let zs: Vec<f64> = (0..37).map(|i| (i as f64 * 11.25) - 103.5).collect();
        let mut got = vec![0.0f32; xs.len()];
        turbo_stack.get_xz_batch(&xs, 17.5, &zs, &mut got);
        for i in 0..xs.len() {
            let expected = turbo_stack.get(xs[i], 17.5, zs[i]);
            assert_eq!(got[i].to_bits(), expected.to_bits(), "turbo xz_batch mismatch at {i}");
            assert!(expected.abs() <= bound, "|{expected}| exceeded tight bound {bound}");
        }

        // Variance parity check across 4096 well-spaced samples.
        let mut sum_v = 0.0f64;
        let mut sq_v = 0.0f64;
        let mut sum_t = 0.0f64;
        let mut sq_t = 0.0f64;
        let n = 4096usize;
        for i in 0..n {
            let x = (i as f64) * 37.3;
            let y = ((i % 64) as f64) * 7.1;
            let z = (i as f64) * -53.7;
            let v = vanilla_stack.get(x, y, z) as f64;
            let t = turbo_stack.get(x, y, z) as f64;
            sum_v += v;
            sq_v += v * v;
            sum_t += t;
            sq_t += t * t;
        }
        let std_v = (sq_v / n as f64 - (sum_v / n as f64).powi(2)).sqrt();
        let std_t = (sq_t / n as f64 - (sum_t / n as f64).powi(2)).sqrt();
        let ratio = std_t / std_v;
        assert!(
            (0.90..=1.10).contains(&ratio),
            "VanillaTurbo std_dev {std_t:.4} drifted from Vanilla {std_v:.4} (ratio {ratio:.4})"
        );

        // 4. Verify BlendedNoise::create_fbm_set_turbo column vs point bit-exactness.
        let blended = BlendedNoise::new(0.25, 0.125, 80.0, 160.0, 8.0);
        let fbm_t = blended.create_fbm_set_turbo(&mut RandomSource::xoroshiro(20260930));
        assert_eq!(fbm_t.min_limit_noise.layers.len(), 7);
        assert_eq!(fbm_t.main_noise.layers.len(), 5);
        let mut out = vec![0.0f32; 49];
        for &(x, z) in &[(0, 0), (-64, 128), (512, -304)] {
            blended.compute_column(&fbm_t, x, z, |i| -64 + i as i32 * 8, &mut out);
            for (i, &v) in out.iter().enumerate() {
                let expected = blended.compute(&fbm_t, x, -64 + i as i32 * 8, z);
                assert_eq!(v.to_bits(), expected.to_bits(), "turbo blended mismatch ({x},{i},{z})");
            }
        }
    }
}
